//! Requests to a hosting platform: limits on time and size, rate limits, and errors that never contain a token.

use std::{
    collections::HashMap,
    error::Error as _,
    sync::{Mutex, OnceLock, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use reqwest::{
    Method,
    header::{HeaderMap, HeaderName, HeaderValue},
};
use serde_json::Value;

use crate::{
    error::{ErrorCode, GitError, Result, redact},
    handover::plain,
    net::block_on,
    proxy::Proxy,
    runner::Cancel,
};

const TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Answers larger than this are not read; no list or diff worth showing comes close.
const MAX_BODY: usize = 16 << 20;
/// Moved projects answer with a redirect.
const MAX_REDIRECTS: usize = 3;
/// How long a server may take to show what it runs, and how much of its answer is read for that.
const LOOK_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_LOOK: usize = 256 << 10;
/// Characters of the platform's own explanation that are shown.
const MAX_DETAIL: usize = 300;

/// A secret that does not show up when something containing it is printed.
#[derive(Clone, PartialEq, Eq)]
pub struct Token(String);

impl Token {
    pub fn new(text: &str) -> Result<Self> {
        let text = text.trim();
        // Anything else cannot be sent in a header
        if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(GitError::invalid("that does not look like an access token")
                .with_hint("Paste the token exactly as the platform showed it."));
        }
        Ok(Self(text.to_owned()))
    }

    pub(crate) fn reveal(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token(***)")
    }
}

#[derive(Debug)]
pub(super) struct Reply {
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn json(&self) -> Result<Value> {
        serde_json::from_slice(&self.body).map_err(|_| {
            GitError::new(ErrorCode::CommandFailed, "the platform did not answer with JSON")
                .with_hint("Check the address of the account; a sign-in page or a proxy may be in between.")
        })
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name)?.to_str().ok()
    }

    /// The number of the page after `page`, if the platform says that there is one.
    pub fn next_page(&self, page: u32) -> Option<u32> {
        if let Some(next) = self.header("x-next-page") {
            return next.trim().parse().ok();
        }
        if let Some(link) = self.header("link") {
            let next = link.contains("rel=\"next\"") || link.contains("rel='next'");
            return next.then_some(page + 1);
        }
        let total = self.header("total_page")?.trim().parse::<u32>().ok()?;
        (page < total).then_some(page + 1)
    }
}

#[derive(Debug, Clone)]
pub(super) struct Http {
    base: String,
    /// Name of the header that carries the token, and the word in front of it. The token itself stays in its wrapper.
    auth: (&'static str, &'static str),
    token: Option<Token>,
    proxy: Proxy,
    timeout: Duration,
}

fn cancelled() -> GitError {
    GitError::new(ErrorCode::Cancelled, "the request was cancelled")
}

fn timed_out() -> GitError {
    GitError::new(
        ErrorCode::Network,
        "the connection timed out: the platform did not answer",
    )
    .with_hint("Check your network or proxy settings and retry.")
}

/// Until when a service wants no more requests, by address and login.
fn limits() -> &'static Mutex<HashMap<String, SystemTime>> {
    static LIMITS: OnceLock<Mutex<HashMap<String, SystemTime>>> = OnceLock::new();
    LIMITS.get_or_init(Mutex::default)
}

fn rate_limited(until: SystemTime) -> GitError {
    let wait = until
        .duration_since(SystemTime::now())
        .unwrap_or_default()
        .as_secs()
        .max(1);
    GitError::new(
        ErrorCode::Network,
        format!("rate limit reached: the platform accepts no more requests for {wait} seconds"),
    )
    .with_hint("Wait, then try again. An account has a higher limit than none.")
}

impl Http {
    pub fn new(base: String, auth: (&'static str, &'static str), token: Option<Token>, proxy: Proxy) -> Self {
        Self {
            base,
            auth,
            token,
            proxy,
            timeout: TIMEOUT,
        }
    }

    #[cfg(test)]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    fn limit_key(&self) -> String {
        use std::hash::{DefaultHasher, Hash as _, Hasher as _};
        let mut hasher = DefaultHasher::new();
        self.token.as_ref().map(Token::reveal).hash(&mut hasher);
        format!("{} {:x}", self.base, hasher.finish())
    }

    fn client(&self) -> Result<reqwest::Client> {
        let failed = |error: reqwest::Error| {
            GitError::new(
                ErrorCode::Network,
                format!(
                    "cannot prepare the connection: {}",
                    self.clean(&error.without_url().to_string())
                ),
            )
        };
        let mut builder = reqwest::Client::builder()
            .user_agent(concat!("GitXium/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(CONNECT_TIMEOUT)
            // Followed by hand, because the token must not reach another host
            .redirect(reqwest::redirect::Policy::none());
        match &self.proxy {
            // A server on this computer may use plain HTTP, and a proxy would then see the token. It could not reach
            // the server anyway
            _ if crate::ai::is_loopback(&self.base) => builder = builder.no_proxy(),
            Proxy::Inherit => {}
            Proxy::Direct => builder = builder.no_proxy(),
            Proxy::Custom(url) => {
                let proxy = reqwest::Proxy::all(url).map_err(failed)?;
                builder = builder.no_proxy().proxy(proxy);
            }
        }
        builder.build().map_err(failed)
    }

    fn headers(&self) -> Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        if let Some(token) = &self.token {
            let (name, word) = self.auth;
            let mut value = HeaderValue::from_str(&format!("{word}{}", token.reveal()))
                .map_err(|_| GitError::invalid("the access token is damaged"))?;
            // Keeps it out of the debug output of the HTTP library
            value.set_sensitive(true);
            headers.insert(HeaderName::from_static(name), value);
        }
        Ok(headers)
    }

    /// Removes the token, addresses with logins and control characters from text that others wrote.
    fn clean(&self, text: &str) -> String {
        let text = match &self.token {
            Some(token) => text.replace(token.reveal(), "***"),
            None => text.to_owned(),
        };
        let text = redact(&plain(&text));
        match text.char_indices().nth(MAX_DETAIL) {
            Some((end, _)) => format!("{}…", &text[..end]),
            None => text,
        }
    }

    pub fn get(&self, path: &str, cancel: &Cancel) -> Result<Reply> {
        self.send(Method::GET, path, None, cancel)
    }

    /// Never repeated by itself: a request that got lost on the way back may have been carried out.
    pub fn write(&self, method: Method, path: &str, body: &Value, cancel: &Cancel) -> Result<Reply> {
        self.send(method, path, Some(body.to_string()), cancel)
    }

    /// Asks for a page only to see who answers: any status will do. The headers of redirects on the way are kept, since
    /// a sign-in page often follows the one that gives the platform away.
    pub fn look(&self, path: &str, cancel: &Cancel) -> Result<Reply> {
        let client = self.client()?;
        block_on(LOOK_TIMEOUT, cancel, timed_out, cancelled, async {
            let mut url = format!("{}{path}", self.base);
            let mut headers = HeaderMap::new();
            for _ in 0..=MAX_REDIRECTS {
                let request = client.get(&url).header("accept", "application/json, text/html");
                let mut response = request
                    .send()
                    .await
                    .map_err(|error| self.transport_error(&error))?;
                for (name, value) in response.headers() {
                    headers.append(name.clone(), value.clone());
                }
                let target = response.headers().get("location");
                let target = target.and_then(|target| target.to_str().ok());
                if let Some(next) = target.and_then(|target| self.redirected(target)) {
                    url = next;
                    continue;
                }
                let mut body = vec![];
                while body.len() < MAX_LOOK
                    && let Some(chunk) = response
                        .chunk()
                        .await
                        .map_err(|error| self.transport_error(&error))?
                {
                    body.extend_from_slice(&chunk);
                }
                return Ok(Reply { headers, body });
            }
            Ok(Reply {
                headers,
                body: vec![],
            })
        })
    }

    fn send(&self, method: Method, path: &str, body: Option<String>, cancel: &Cancel) -> Result<Reply> {
        let key = self.limit_key();
        let until = limits()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
            .copied();
        if let Some(until) = until.filter(|until| *until > SystemTime::now()) {
            return Err(rate_limited(until));
        }
        let writes = body.is_some();
        let client = self.client()?;
        let headers = self.headers()?;
        let sent = std::sync::atomic::AtomicBool::new(false);
        let result = block_on(self.timeout, cancel, timed_out, cancelled, async {
            let mut url = format!("{}{path}", self.base);
            for _ in 0..=MAX_REDIRECTS {
                let mut request = client
                    .request(method.clone(), &url)
                    .headers(headers.clone())
                    .header("accept", "application/json");
                if let Some(body) = &body {
                    request = request
                        .header("content-type", "application/json")
                        .body(body.clone());
                }
                sent.store(true, std::sync::atomic::Ordering::Relaxed);
                let mut response = request.send().await.map_err(|error| {
                    if error.is_connect() {
                        sent.store(false, std::sync::atomic::Ordering::Relaxed);
                    }
                    self.transport_error(&error)
                })?;
                let status = response.status().as_u16();
                if let (301 | 302 | 307 | 308, Some(target)) = (status, response.headers().get("location")) {
                    let target = target.to_str().unwrap_or_default();
                    let next = self.redirected(target).filter(|_| !writes);
                    match next {
                        Some(next) => url = next,
                        None => {
                            return Ok(Err(GitError::new(
                                ErrorCode::NotFound,
                                "the platform answers from another address now",
                            )
                            .with_hint(
                                "The project may have moved. Check the address of the remote or the account.",
                            )));
                        }
                    }
                    continue;
                }
                let mut data = vec![];
                while let Some(chunk) = response
                    .chunk()
                    .await
                    .map_err(|error| self.transport_error(&error))?
                {
                    if data.len() + chunk.len() > MAX_BODY {
                        return Err(GitError::new(
                            ErrorCode::CommandFailed,
                            "the answer of the platform is too large",
                        )
                        .with_hint("Open it in the browser instead."));
                    }
                    data.extend_from_slice(&chunk);
                }
                let reply = Reply {
                    headers: response.headers().clone(),
                    body: data,
                };
                if (200..300).contains(&status) {
                    return Ok(Ok(reply));
                }
                let error = self.status_error(status, &reply);
                // A refusal settles what happened. When the platform breaks down on the way, nobody knows
                return if status >= 500 { Err(error) } else { Ok(Err(error)) };
            }
            Err(GitError::new(ErrorCode::Network, "too many redirects"))
        });
        let error = match result {
            Ok(answer) => return answer,
            Err(error) => error,
        };
        if writes && sent.into_inner() {
            return Err(GitError::new(
                ErrorCode::OutcomeUnknown,
                format!(
                    "it is not known whether the platform carried this out: {}",
                    error.message
                ),
            )
            .with_hint(
                "Look at the page on the platform before trying again. Nothing is sent twice by itself.",
            ));
        }
        Err(error)
    }

    /// Follows only to the same service.
    fn redirected(&self, target: &str) -> Option<String> {
        if target.starts_with('/') && !target.starts_with("//") {
            let host = self.base.find("://").map(|at| at + 3)?;
            let end = self.base[host..]
                .find('/')
                .map_or(self.base.len(), |at| host + at);
            return Some(format!("{}{target}", &self.base[..end]));
        }
        let host = self.base.find("://").map(|at| at + 3)?;
        let end = self.base[host..]
            .find('/')
            .map_or(self.base.len(), |at| host + at);
        let rest = target.strip_prefix(&self.base[..end])?;
        rest.starts_with('/').then(|| target.to_owned())
    }

    fn transport_error(&self, error: &reqwest::Error) -> GitError {
        if error.is_timeout() {
            return timed_out();
        }
        let mut details = vec![];
        let mut source = error.source();
        let mut refused = false;
        while let Some(cause) = source {
            if let Some(io) = cause.downcast_ref::<std::io::Error>() {
                refused |= io.kind() == std::io::ErrorKind::ConnectionRefused;
            }
            details.push(cause.to_string());
            source = cause.source();
        }
        let detail = self.clean(&details.join(": "));
        let lower = detail.to_ascii_lowercase();
        let host = self.base.split("://").nth(1).unwrap_or(&self.base);
        let place = match &self.proxy {
            Proxy::Custom(url) => format!("the proxy {}", redact(url)),
            _ => host.to_owned(),
        };
        // The words are those `diagnose` knows, which are mostly those of Git
        let what = if lower.contains("proxy auth") || lower.contains("407") {
            "the proxy requires authentication (407)".to_owned()
        } else if lower.contains("dns") || lower.contains("lookup") {
            format!("could not resolve host: {place}")
        } else if refused {
            format!("connection refused by {place}")
        } else if lower.contains("certificate") || lower.contains("tls") || lower.contains("ssl") {
            format!("SSL certificate problem with {place}")
        } else {
            format!("failed to connect to {place}")
        };
        GitError::new(ErrorCode::Network, format!("{what}\n{detail}").trim().to_owned())
            .with_hint("Check your network or proxy settings and retry.")
    }

    /// What the platform says about a failure, in its own words.
    fn detail(&self, body: &[u8]) -> String {
        let Ok(value) = serde_json::from_slice::<Value>(body) else {
            return String::new();
        };
        let mut parts: Vec<String> = vec![];
        for name in ["message", "error_description", "error"] {
            match &value[name] {
                Value::String(text) => parts.push(text.clone()),
                Value::Null => {}
                // GitLab lists the problems by field
                other => parts.push(other.to_string()),
            }
        }
        for error in value["errors"].as_array().into_iter().flatten() {
            if let Some(text) = error["message"].as_str().or(error.as_str()) {
                parts.push(text.to_owned());
            } else if let Some(code) = error["code"].as_str() {
                parts.push(format!("{} {code}", error["field"].as_str().unwrap_or_default()));
            }
        }
        parts.dedup();
        self.clean(&parts.join("; "))
    }

    fn status_error(&self, status: u16, reply: &Reply) -> GitError {
        let detail = self.detail(&reply.body);
        let said = if detail.is_empty() {
            String::new()
        } else {
            format!(": {detail}")
        };
        let spent = ["x-ratelimit-remaining", "ratelimit-remaining"]
            .iter()
            .any(|name| reply.header(name).is_some_and(|left| left.trim() == "0"));
        let retry = reply
            .header("retry-after")
            .and_then(|seconds| seconds.trim().parse::<u64>().ok());
        let limited = status == 429
            || status == 403
                && (spent || retry.is_some() || detail.to_ascii_lowercase().contains("rate limit"));
        if limited {
            let now = SystemTime::now();
            let reset = ["x-ratelimit-reset", "ratelimit-reset"]
                .iter()
                .find_map(|name| reply.header(name)?.trim().parse::<u64>().ok())
                .map(|seconds| UNIX_EPOCH + Duration::from_secs(seconds));
            let until = retry
                .map(|seconds| now + Duration::from_secs(seconds.min(86_400)))
                .or(reset.filter(|reset| *reset > now && *reset < now + Duration::from_secs(86_400)))
                .unwrap_or(now + Duration::from_secs(60));
            limits()
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(self.limit_key(), until);
            rate_limited(until)
        } else {
            let (code, text, hint) = match status {
                401 => (
                    ErrorCode::AuthFailed,
                    "the platform rejected the access token (401)",
                    "The token may have expired or been revoked. Sign in again with a new one.",
                ),
                403 => (
                    ErrorCode::NotPermitted,
                    "the access token does not allow this (403)",
                    "Give the token the missing permission on the platform, or ask for access to the project.",
                ),
                404 => (
                    ErrorCode::NotFound,
                    "the platform does not know this, or the account may not see it (404)",
                    "Check the address of the remote and which account is signed in.",
                ),
                407 => (
                    ErrorCode::Network,
                    "the proxy requires authentication (407)",
                    "Check the proxy settings.",
                ),
                409 => (
                    ErrorCode::StalePlan,
                    "the platform refused this because something changed (409)",
                    "Load it again and look at the current state.",
                ),
                405 | 406 => (
                    ErrorCode::Conflict,
                    "the platform cannot do this in the current state",
                    "Look for conflicts, missing approvals or failed checks.",
                ),
                400 | 422 => (
                    ErrorCode::InvalidArgument,
                    "the platform did not accept this",
                    "Check what was entered.",
                ),
                500.. => (
                    ErrorCode::Network,
                    "the platform has a problem of its own",
                    "Try again later.",
                ),
                _ => (
                    ErrorCode::CommandFailed,
                    "the platform refused this",
                    "Read its answer for details.",
                ),
            };
            let text = if text.contains('(') {
                text.to_owned()
            } else {
                format!("{text} ({status})")
            };
            GitError::new(code, format!("{text}{said}")).with_hint(hint)
        }
    }
}
