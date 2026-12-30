//! Commands for hosting platforms, accounts and SSH keys. Whatever other people would see is shown first and needs
//! `--yes`; `--plan` ties it to what was shown.

use std::{fmt::Write as _, io::Read as _};

use clap::{Subcommand, ValueEnum};
use gitxium_core::{
    ErrorCode, GitError, Repository, Result,
    ai::{KeyStore, Keychain},
    config,
    diagnose::Cause,
    handover::plain,
    hosting::{
        self, Account, Accounts, Caution, CheckState, Client, Filter, GitLogin, Hosted, Issue, LineComment,
        MergeMethod, NewPull, Platform, Project, Pull, PullCheckout, PullState, Remark, Token, Verdict,
        WebPage, Write, WritePreview,
    },
    proxy::Proxy,
    runner::Cancel,
    ssh::Ssh,
};
use serde_json::{Value, json};

use crate::{
    args::Cli,
    commands::{Outcome, Reply, reply},
    execute::Failure,
    output,
};

/// A token for one service, for computers without a keychain. It is only used for the address in `TOKEN_URL_ENV`.
const TOKEN_ENV: &str = "GITXIUM_HOSTING_TOKEN";
const TOKEN_URL_ENV: &str = "GITXIUM_HOSTING_URL";
pub const PLAN: &str = "gxh1.";

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum State {
    Open,
    Merged,
    Closed,
    All,
}

impl State {
    fn wanted(self) -> Option<PullState> {
        match self {
            Self::Open => Some(PullState::Open),
            Self::Merged => Some(PullState::Merged),
            Self::Closed => Some(PullState::Closed),
            Self::All => None,
        }
    }
}

#[derive(Debug, Clone, clap::Args)]
pub struct Listing {
    #[arg(long, value_enum, default_value_t = State::Open)]
    pub state: State,
    /// Login of the author.
    #[arg(long)]
    pub author: Option<String>,
    #[arg(long, value_name = "TEXT")]
    pub search: Option<String>,
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..))]
    pub page: u32,
}

impl Listing {
    fn filter(&self) -> Filter {
        Filter {
            state: self.state.wanted(),
            author: self.author.clone(),
            text: self.search.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Method {
    Merge,
    Squash,
    Rebase,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Judgement {
    Comment,
    Approve,
    RequestChanges,
}

#[derive(Debug, Subcommand)]
pub enum PrCommand {
    List(Listing),
    /// Description, checks and conversation.
    Show {
        number: u64,
    },
    /// Changed files with their patches.
    Diff {
        number: u64,
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..))]
        page: u32,
    },
    /// Its commits.
    Commits {
        number: u64,
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..))]
        page: u32,
    },
    /// The conversation, page by page; `show` has the first one.
    Remarks {
        number: u64,
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..))]
        page: u32,
    },
    /// Download it and switch to a local branch with it.
    Checkout {
        number: u64,
        /// Name of the local branch.
        #[arg(long)]
        branch: Option<String>,
    },
    /// Open a pull request from a branch that has been pushed; needs --yes.
    Create {
        #[arg(long)]
        title: String,
        /// `-` reads standard input.
        #[arg(long, default_value = "")]
        body: String,
        /// The branch it should go into.
        #[arg(long)]
        base: String,
        /// The branch with the changes; the current one by default.
        #[arg(long)]
        head: Option<String>,
        /// The fork the branch is in, such as `me/app`.
        #[arg(long, value_name = "PROJECT")]
        fork: Option<String>,
        #[arg(long)]
        draft: bool,
    },
    /// Add a comment; needs --yes.
    Comment {
        number: u64,
        /// `-` reads standard input.
        #[arg(long)]
        body: String,
    },
    /// Send a review; needs --yes.
    Review {
        number: u64,
        #[arg(long, value_enum)]
        verdict: Judgement,
        /// `-` reads standard input.
        #[arg(long, default_value = "")]
        body: String,
        /// Comment on one changed line, as `PATH:LINE=TEXT`, or `PATH:-LINE=TEXT` for a line of the version before;
        /// repeatable. Only on GitHub and Gitea.
        #[arg(long = "on-line", value_name = "PLACE=TEXT", value_parser = parse_comment)]
        lines: Vec<LineComment>,
    },
    /// Merge it on the platform; needs --yes.
    Merge {
        number: u64,
        #[arg(long, value_enum)]
        method: Method,
    },
}

#[derive(Debug, Subcommand)]
pub enum IssueCommand {
    List(Listing),
    Show {
        id: String,
    },
    /// Create a local branch named after the issue and switch to it.
    Branch {
        id: String,
        #[arg(long)]
        name: Option<String>,
    },
    /// Add a comment; needs --yes.
    Comment {
        id: String,
        /// `-` reads standard input.
        #[arg(long)]
        body: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum AccountCommand {
    List,
    /// Check a token from standard input and keep it in the system keychain.
    Login {
        /// github, gitlab, gitee or gitea.
        platform: String,
        /// Address of a private server.
        #[arg(long, default_value = "")]
        url: String,
    },
    /// Forget the token on this computer. It stays valid on the platform.
    Logout {
        host: String,
        login: Option<String>,
    },
    /// Repositories the account can reach.
    Repositories {
        host: String,
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..))]
        page: u32,
    },
}

#[derive(Debug, Subcommand)]
pub enum SshCommand {
    List,
    /// Make an Ed25519 key without a passphrase. Existing files are never replaced.
    Generate {
        name: String,
        #[arg(long, default_value = "")]
        comment: String,
    },
    /// Check whether a server accepts one of the keys.
    Test {
        /// Such as `git@github.com`.
        address: String,
        /// Trust a server this computer does not know yet, but only with this key: the `SHA256:...` that the test
        /// without this option shows, once it was compared with the one the platform publishes.
        #[arg(long, value_name = "FINGERPRINT")]
        trust: Option<String>,
    },
}

fn parse_comment(text: &str) -> std::result::Result<LineComment, String> {
    let read = || {
        let (place, body) = text.split_once('=')?;
        let (path, line) = place.rsplit_once(':')?;
        let old = line.starts_with('-');
        let line = line
            .trim_start_matches('-')
            .parse()
            .ok()
            .filter(|line| *line > 0)?;
        (!path.is_empty() && !body.trim().is_empty()).then(|| LineComment {
            path: path.to_owned(),
            line,
            old,
            body: body.to_owned(),
        })
    };
    read().ok_or_else(|| "expected <path>:<line>=<text>".to_owned())
}

/// What to print the web address of; the project itself by default.
#[derive(Debug, Default, clap::Args)]
pub struct WebTarget {
    #[arg(long, group = "target", value_name = "REVISION")]
    pub commit: Option<String>,
    #[arg(long, group = "target")]
    pub branch: Option<String>,
    /// A file as of the current commit.
    #[arg(long, group = "target", value_name = "PATH")]
    pub file: Option<String>,
    #[arg(long, requires = "file")]
    pub line: Option<u32>,
    /// The remote it is on.
    #[arg(long)]
    pub remote: Option<String>,
}

/// The system keychain, unless the environment has a token for this very address.
struct Keys;

impl KeyStore for Keys {
    fn get(&self, account: &str) -> Result<Option<String>> {
        let set = |name| {
            std::env::var(name)
                .ok()
                .filter(|value: &String| !value.is_empty())
        };
        if let (Some(token), Some(url)) = (set(TOKEN_ENV), set(TOKEN_URL_ENV))
            && account.contains(&format!("@{}@", url.trim_end_matches('/')))
        {
            return Ok(Some(token));
        }
        hosting::account::KEYS.get(account)
    }

    fn set(&self, account: &str, key: &str) -> Result<()> {
        Keychain::set(&hosting::account::KEYS, account, key)
    }

    fn delete(&self, account: &str) -> Result<()> {
        Keychain::delete(&hosting::account::KEYS, account)
    }
}

fn from_input(text: &str) -> Result<String> {
    if text != "-" {
        return Ok(text.to_owned());
    }
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    Ok(input)
}

/// These commands have no stored results, so pretending to honor the option would be dangerous.
fn refuse(cli: &Cli, plans: bool) -> Result<()> {
    if cli.request_id.is_some() {
        return Err(GitError::invalid(
            "--request-id is not available for this command",
        ));
    }
    if cli.plan.is_some() && !plans {
        return Err(GitError::invalid("--plan is not available for this command"));
    }
    Ok(())
}

/// With `ask` a server nobody knows is asked what it runs.
fn hosted(repo: &Repository, remote: Option<&str>, ask: bool) -> Result<Hosted> {
    let dir = config::dir();
    let mut all = if ask {
        repo.find_hosted(&dir, remote, &Cancel::new())?
    } else {
        repo.hosted(&Accounts::load(&dir)?)?
    };
    all.retain(|hosted| remote.is_none_or(|remote| hosted.remote == remote));
    if all.is_empty() {
        return Err(
            GitError::new(ErrorCode::NotFound, "no remote is on a known hosting platform").with_hint(
                "For a private server, sign in with `gitxium account login` first; this tells what it runs.",
            ),
        );
    }
    Ok(all.remove(0))
}

/// A project on a platform and the way to it.
pub struct Place {
    pub hosted: Hosted,
    pub client: Client,
}

impl Place {
    pub fn open(repo: &Repository, remote: Option<&str>) -> Result<Self> {
        let hosted = hosted(repo, remote, true)?;
        let client = Client::for_remote(repo, &hosted, &config::dir(), &Keys)?;
        Ok(Self { hosted, client })
    }

    pub fn project(&self) -> &Project {
        &self.hosted.project
    }

    /// What to check out for a pull request, as it is now.
    pub fn checkout(&self, number: u64, branch: Option<&str>, cancel: &Cancel) -> Result<PullCheckout> {
        let pull = self.client.pull(number, cancel)?.pull;
        let same = pull.source_project.as_deref() == Some(self.project().path.as_str());
        let source_branch = same.then(|| pull.source_branch.clone());
        Ok(PullCheckout {
            remote: self.hosted.remote.clone(),
            platform: self.project().platform,
            number,
            head: pull.head,
            branch: branch
                .map(str::to_owned)
                .or_else(|| source_branch.clone())
                .unwrap_or_else(|| format!("pr/{number}")),
            source_branch,
        })
    }

    /// The login git needs to download from there.
    pub fn login(&self) -> Result<Option<GitLogin>> {
        let accounts = Accounts::load(&config::dir())?;
        Ok(match accounts.for_project(self.project()) {
            Some(account) => Some(GitLogin::new(account, account.token(&Keys)?)),
            None => None,
        })
    }

    /// A review of the commits as they are now.
    pub fn review(
        &self,
        number: u64,
        verdict: Verdict,
        body: String,
        lines: Vec<LineComment>,
        cancel: &Cancel,
    ) -> Result<Write> {
        Ok(Write::Review {
            number,
            verdict,
            body,
            head: self.client.pull(number, cancel)?.pull.head,
            lines,
        })
    }
}

/// Everything on a platform was written by strangers. In a terminal their text must not move the cursor or pretend
/// to be something else; JSON escapes it by itself and stays complete.
fn for_terminal(cli: &Cli, outcome: Outcome) -> Outcome {
    if cli.json {
        return outcome;
    }
    match outcome {
        Ok(reply) => Ok(Reply {
            text: plain(&reply.text),
            ..reply
        }),
        Err(mut failure) => {
            failure.error.message = plain(&failure.error.message);
            failure.error.hint = failure.error.hint.map(|hint| plain(&hint));
            Err(failure)
        }
    }
}

pub fn pr(cli: &Cli, repo: &Repository, remote: Option<&str>, command: &PrCommand) -> Outcome {
    for_terminal(cli, run_pr(cli, repo, remote, command))
}

fn run_pr(cli: &Cli, repo: &Repository, remote: Option<&str>, command: &PrCommand) -> Outcome {
    let place = Place::open(repo, remote)?;
    let (client, cancel) = (&place.client, &Cancel::new());
    match command {
        PrCommand::List(list) => {
            let found = client.pulls(&list.filter(), list.page, cancel)?;
            let mut text: String = found.items.iter().map(pull_line).collect();
            more(&mut text, found.next);
            reply(
                &json!({ "project": place.project(), "pulls": found.items, "next_page": found.next }),
                text,
            )
        }
        PrCommand::Show { number } => {
            let detail = client.pull(*number, cancel)?;
            let checks = client.checks(&detail.pull.head, cancel)?;
            let remarks = client.remarks(*number, 1, cancel)?;
            let page = place.project().page(&WebPage::Pull(*number));
            let mut text = pull_line(&detail.pull);
            if !detail.body.trim().is_empty() {
                let _ = writeln!(text, "\n{}\n", detail.body.trim());
            }
            for check in &checks {
                let mark = match check.state {
                    CheckState::Passed => "ok",
                    CheckState::Failed => "FAILED",
                    CheckState::Pending => "pending",
                    CheckState::Skipped => "skipped",
                };
                let _ = writeln!(text, "  check {mark}: {}", check.name);
            }
            text.extend(remarks.items.iter().map(remark_text));
            more(&mut text, remarks.next);
            if let Some(page) = &page {
                let _ = writeln!(text, "{page}");
            }
            reply(
                &json!({ "pull": detail, "checks": checks, "remarks": remarks.items, "more_remarks": remarks.next.is_some(), "page": page }),
                text,
            )
        }
        PrCommand::Diff { number, page } => {
            let found = client.files(*number, *page, cancel)?;
            let mut text = String::new();
            for file in &found.items {
                let old = file.change.old_path.as_deref().unwrap_or(&file.change.path);
                let _ = writeln!(text, "--- a/{old}\n+++ b/{}", file.change.path);
                match &file.patch {
                    Some(patch) => {
                        let _ = writeln!(text, "{}", patch.trim_end_matches('\n'));
                    }
                    None => text.push_str("(no text: binary, empty or too large)\n"),
                }
            }
            more(&mut text, found.next);
            reply(&json!({ "files": found.items, "next_page": found.next }), text)
        }
        PrCommand::Commits { number, page } => {
            let found = client.commits(*number, *page, cancel)?;
            let mut text = String::new();
            for commit in &found.items {
                let _ = writeln!(
                    text,
                    "{} {} UTC {}  {}",
                    output::short(&commit.id),
                    output::date(commit.time),
                    commit.author,
                    commit.subject
                );
            }
            more(&mut text, found.next);
            reply(&json!({ "commits": found.items, "next_page": found.next }), text)
        }
        PrCommand::Remarks { number, page } => {
            let found = client.remarks(*number, *page, cancel)?;
            let mut text: String = found.items.iter().map(remark_text).collect();
            more(&mut text, found.next);
            reply(&json!({ "remarks": found.items, "next_page": found.next }), text)
        }
        PrCommand::Checkout { number, branch } => checkout(cli, repo, &place, *number, branch.as_deref()),
        PrCommand::Create {
            title,
            body,
            base,
            head,
            fork,
            draft,
        } => {
            let source_branch = match head {
                Some(head) => head.clone(),
                None => repo.status()?.branch.ok_or_else(|| {
                    GitError::invalid("no branch is checked out").with_hint("Name the branch with --head.")
                })?,
            };
            let new = NewPull {
                title: title.trim().to_owned(),
                body: from_input(body)?,
                source_branch,
                source_project: fork.clone(),
                target_branch: base.clone(),
                draft: *draft,
            };
            send(cli, &place, &Write::CreatePull(new))
        }
        PrCommand::Comment { number, body } => send(
            cli,
            &place,
            &Write::CommentPull {
                number: *number,
                body: from_input(body)?,
            },
        ),
        PrCommand::Review {
            number,
            verdict,
            body,
            lines,
        } => {
            let verdict = match verdict {
                Judgement::Comment => Verdict::Comment,
                Judgement::Approve => Verdict::Approve,
                Judgement::RequestChanges => Verdict::RequestChanges,
            };
            let body = from_input(body)?;
            let review = place.review(*number, verdict, body, lines.clone(), cancel)?;
            send(cli, &place, &review)
        }
        PrCommand::Merge { number, method } => {
            let head = client.pull(*number, cancel)?.pull.head;
            let method = match method {
                Method::Merge => MergeMethod::Merge,
                Method::Squash => MergeMethod::Squash,
                Method::Rebase => MergeMethod::Rebase,
            };
            send(
                cli,
                &place,
                &Write::Merge {
                    number: *number,
                    method,
                    head,
                },
            )
        }
    }
}

pub fn issue(cli: &Cli, repo: &Repository, remote: Option<&str>, command: &IssueCommand) -> Outcome {
    for_terminal(cli, run_issue(cli, repo, remote, command))
}

fn run_issue(cli: &Cli, repo: &Repository, remote: Option<&str>, command: &IssueCommand) -> Outcome {
    let place = Place::open(repo, remote)?;
    let (client, cancel) = (&place.client, &Cancel::new());
    match command {
        IssueCommand::List(list) => {
            let found = client.issues(&list.filter(), list.page, cancel)?;
            let mut text: String = found.items.iter().map(issue_line).collect();
            more(&mut text, found.next);
            reply(
                &json!({ "project": place.project(), "issues": found.items, "next_page": found.next }),
                text,
            )
        }
        IssueCommand::Show { id } => {
            let issue = client.issue(id, cancel)?;
            let remarks = client.issue_remarks(id, 1, cancel)?;
            let page = place.project().page(&WebPage::Issue(&issue.id));
            let mut text = format!("{}\n{}\n", issue_line(&issue), issue.body.trim());
            text.extend(remarks.items.iter().map(remark_text));
            more(&mut text, remarks.next);
            reply(
                &json!({ "issue": issue, "remarks": remarks.items, "more_remarks": remarks.next.is_some(), "page": page }),
                text,
            )
        }
        IssueCommand::Branch { id, name } => {
            refuse(cli, false)?;
            let issue = client.issue(id, cancel)?;
            let name = name.clone().unwrap_or_else(|| issue.branch_name());
            if !cli.dry_run {
                repo.create_branch(&name, None, true)?;
            }
            let word = if cli.dry_run { "would create" } else { "created" };
            reply(
                &json!({ "dry_run": cli.dry_run, "branch": name, "issue": issue.id }),
                format!("{word} {name}\n"),
            )
        }
        IssueCommand::Comment { id, body } => send(
            cli,
            &place,
            &Write::CommentIssue {
                id: id.clone(),
                body: from_input(body)?,
            },
        ),
    }
}

fn checkout(cli: &Cli, repo: &Repository, place: &Place, number: u64, branch: Option<&str>) -> Outcome {
    refuse(cli, false)?;
    let cancel = Cancel::new();
    let wanted = place.checkout(number, branch, &cancel)?;
    if !cli.dry_run {
        repo.check_out_pull(&wanted, place.login()?.as_ref(), &cancel, &mut |_| {})?;
    }
    let word = if cli.dry_run {
        "would check out"
    } else {
        "checked out"
    };
    reply(
        &json!({ "dry_run": cli.dry_run, "branch": wanted.branch, "head": wanted.head, "remote": wanted.remote }),
        format!("{word} #{number} as {}\n", wanted.branch),
    )
}

/// The one way anything reaches a platform.
fn send(cli: &Cli, place: &Place, write: &Write) -> Outcome {
    refuse(cli, true)?;
    let cancel = Cancel::new();
    let preview = place.client.preview(write, &cancel)?;
    let plan = format!("{PLAN}{}", preview.state);
    let data = json!({ "dry_run": true, "plan_id": plan, "preview": preview });
    if cli.dry_run {
        return Ok(Reply {
            text: preview_text(&preview, &plan),
            data,
        });
    }
    if let Some(shown) = &cli.plan
        && *shown != plan
    {
        return Err(GitError::stale(&preview.target).into());
    }
    if !cli.yes {
        return Err(Failure {
            error: GitError::new(
                ErrorCode::ConfirmationRequired,
                format!(
                    "{} needs explicit confirmation\n{}",
                    preview.action,
                    preview_text(&preview, &plan)
                ),
            )
            .with_hint("Show this to the user, then repeat the call with --yes and --plan."),
            preview: None,
            details: Box::new(json!({ "plan_id": plan, "write": preview })),
        });
    }
    let done = place.client.perform(write, &preview.state, &cancel)?;
    let text = format!(
        "{} done{}\n",
        done.action,
        done.page
            .as_ref()
            .map_or_else(String::new, |page| format!(": {page}"))
    );
    reply(&done, text)
}

fn preview_text(preview: &WritePreview, plan: &str) -> String {
    let mut text = format!(
        "preview: {} [{:?}]\n  {} as {} in {}\n  {}\n",
        preview.action, preview.risk, preview.host, preview.login, preview.project, preview.target
    );
    if let Some(verdict) = preview.verdict {
        let word = match verdict {
            Verdict::Comment => "comment",
            Verdict::Approve => "approve",
            Verdict::RequestChanges => "request changes",
        };
        let _ = writeln!(text, "  verdict: {word}");
    }
    if let Some(draft) = preview.draft {
        let _ = writeln!(text, "  draft: {}", if draft { "yes" } else { "no" });
    }
    for line in preview.content.lines() {
        let _ = writeln!(text, "  | {line}");
    }
    for comment in &preview.lines {
        let side = if comment.old { "-" } else { "" };
        let _ = writeln!(
            text,
            "  {}:{side}{}: {}",
            comment.path, comment.line, comment.body
        );
    }
    for caution in &preview.cautions {
        let _ = writeln!(text, "  note: {}", caution_text(caution));
    }
    let _ = writeln!(text, "  plan: {plan}");
    text
}

pub fn caution_text(caution: &Caution) -> String {
    let said = match caution {
        Caution::Published => "others see this at once; it cannot be undone from here".to_owned(),
        Caution::FailedChecks { count } => format!("{count} check(s) failed"),
        Caution::PendingChecks { count } => format!("{count} check(s) have not finished"),
        Caution::UnknownChecks => "the state of the checks is not known".into(),
        Caution::Draft => "it is a draft".into(),
        Caution::NotMergeable { reason } => format!("the platform says it cannot be merged now {reason}"),
        Caution::Unguarded => "commits pushed at the last moment would be included".into(),
    };
    said.trim().to_owned()
}

fn more(text: &mut String, next: Option<u32>) {
    if let Some(next) = next {
        let _ = writeln!(text, "more: page {next}");
    }
}

fn pull_line(pull: &Pull) -> String {
    format!(
        "#{} {}{} [{}] {} → {}  {}\n",
        pull.number,
        if pull.draft { "(draft) " } else { "" },
        pull.title,
        match pull.state {
            PullState::Open => "open",
            PullState::Merged => "merged",
            PullState::Closed => "closed",
        },
        pull.source_branch,
        pull.target_branch,
        pull.author
    )
}

fn issue_line(issue: &Issue) -> String {
    let state = if issue.open { "open" } else { "closed" };
    format!("#{} {} [{state}] {}\n", issue.id, issue.title, issue.author)
}

fn remark_text(remark: &Remark) -> String {
    let place = match (&remark.path, remark.line) {
        (Some(path), Some(line)) => format!(" {path}:{line}"),
        (Some(path), None) => format!(" {path}"),
        _ => String::new(),
    };
    let mut text = format!(
        "\n{} {} UTC {:?}{place}\n",
        remark.author,
        output::date(remark.time),
        remark.kind
    );
    for line in remark.body.lines() {
        let _ = writeln!(text, "  {line}");
    }
    text
}

pub fn account(cli: &Cli, command: &AccountCommand) -> Outcome {
    for_terminal(cli, run_account(cli, command))
}

fn run_account(cli: &Cli, command: &AccountCommand) -> Outcome {
    refuse(cli, false)?;
    let dir = config::dir();
    let cancel = Cancel::new();
    let find = |host: &str, login: Option<&str>| -> Result<Account> {
        let all = Accounts::load(&dir)?.accounts;
        let mut found: Vec<Account> = all
            .into_iter()
            .filter(|account| account.host() == host && login.is_none_or(|login| account.login == login))
            .collect();
        match found.len() {
            1 => Ok(found.remove(0)),
            0 => Err(
                GitError::new(ErrorCode::NotFound, format!("no account on {host}"))
                    .with_hint("See `gitxium account list`."),
            ),
            _ => Err(GitError::invalid(format!("there are several accounts on {host}"))
                .with_hint("Name the login as well.")),
        }
    };
    match command {
        AccountCommand::List => {
            let all = Accounts::load(&dir)?.accounts;
            let text = all
                .iter()
                .map(|account| {
                    format!(
                        "{}  {}  {}\n",
                        account.host(),
                        account.login,
                        account.platform.name()
                    )
                })
                .collect();
            reply(&json!({ "accounts": all }), text)
        }
        AccountCommand::Login { platform, url } => {
            let platform = Platform::from_id(platform).ok_or_else(|| {
                GitError::invalid(format!("unknown platform {platform:?}"))
                    .with_hint("Use github, gitlab, gitee or gitea.")
            })?;
            hosting::account::login_base(platform, url)?;
            let token = Token::new(&from_input("-")?)?;
            let account = Client::sign_in(platform, url, &token, Proxy::Inherit, &cancel)?;
            if !cli.dry_run {
                Accounts::add(&dir, &Keys, account.clone(), &token)?;
            }
            let text = format!("signed in to {} as {}\n", account.host(), account.login);
            reply(&json!({ "dry_run": cli.dry_run, "account": account }), text)
        }
        AccountCommand::Logout { host, login } => {
            let account = find(host, login.as_deref())?;
            if !cli.dry_run {
                Accounts::remove(&dir, &Keys, &account)?;
            }
            let page = hosting::address::token_page(account.platform, &account.base);
            let mut text = format!("forgot {} on {}\n", account.login, account.host());
            if let Some(page) = &page {
                let _ = writeln!(text, "the token itself is still valid; revoke it at {page}");
            }
            reply(
                &json!({ "dry_run": cli.dry_run, "account": account, "revoke_at": page }),
                text,
            )
        }
        AccountCommand::Repositories { host, page } => {
            let client = Client::for_account(&find(host, None)?, &Keys, Proxy::Inherit)?;
            let found = client.repositories(*page, &cancel)?;
            let mut text = String::new();
            for repository in &found.items {
                let _ = writeln!(
                    text,
                    "{}  {}",
                    repository.path,
                    repository.https_url.as_deref().unwrap_or("-")
                );
            }
            more(&mut text, found.next);
            reply(
                &json!({ "repositories": found.items, "next_page": found.next }),
                text,
            )
        }
    }
}

pub fn ssh(cli: &Cli, command: &SshCommand) -> Outcome {
    for_terminal(cli, run_ssh(cli, command))
}

fn run_ssh(cli: &Cli, command: &SshCommand) -> Outcome {
    refuse(cli, false)?;
    let ssh = Ssh::of_user()?;
    match command {
        SshCommand::List => {
            let keys = ssh.keys()?;
            let text = keys
                .iter()
                .map(|key| {
                    format!(
                        "{}  {}  {}  {}\n",
                        key.name, key.kind, key.fingerprint, key.comment
                    )
                })
                .collect();
            reply(&json!({ "keys": keys }), text)
        }
        SshCommand::Generate { .. } if cli.dry_run => {
            Err(GitError::invalid("--dry-run is not available for this command").into())
        }
        SshCommand::Generate { name, comment } => {
            let key = ssh.generate(name, comment, "")?;
            let text = format!("{}\n", key.public);
            reply(&key, text)
        }
        SshCommand::Test { address, trust } => {
            let mut test = ssh.test(address, &Cancel::new())?;
            if let Some(agreed) = trust.as_ref().filter(|_| !test.accepted) {
                if test.cause != Some(Cause::HostKeyUnknown) {
                    return Err(GitError::invalid(
                        "the key of the server is not what keeps it from connecting",
                    )
                    .with_hint("Test it without --trust to see why.")
                    .into());
                }
                let shown = test.host_key.as_deref().unwrap_or_default();
                if !shown.split_whitespace().any(|word| word == agreed) {
                    return Err(
                        GitError::invalid("the server does not show this key, so it is not trusted")
                            .with_hint("Test it without --trust to see its key.")
                            .into(),
                    );
                }
                test = ssh.trust(&test, &Cancel::new())?;
            }
            let word = if test.accepted { "accepted" } else { "not accepted" };
            let mut text = format!("{}: {word}\n{}\n", test.host, test.message);
            if let Some(key) = test.host_key.as_ref().filter(|_| !test.accepted) {
                let _ = writeln!(text, "key of the server: {key}");
            }
            reply(&test, text)
        }
    }
}

pub fn web(repo: &Repository, target: &WebTarget, ask: bool) -> Outcome {
    let hosted = hosted(repo, target.remote.as_deref(), ask)?;
    let head;
    let page = if let Some(commit) = &target.commit {
        head = repo.resolve(commit)?;
        WebPage::Commit(&head)
    } else if let Some(branch) = &target.branch {
        gitxium_core::repo::check_revision(branch)?;
        WebPage::Branch(branch)
    } else if let Some(path) = &target.file {
        crate::ops::check_path(path)?;
        head = repo.resolve("HEAD")?;
        WebPage::File {
            revision: &head,
            path,
            line: target.line,
        }
    } else {
        WebPage::Home
    };
    let url = hosted
        .project
        .page(&page)
        .ok_or_else(|| GitError::new(ErrorCode::NotFound, "the platform has no such page"))?;
    let text = format!("{url}\n");
    reply(
        &json!({ "url": url, "remote": hosted.remote, "project": hosted.project }),
        text,
    )
}

/// Shows or changes the proxy of one remote.
pub fn proxy(cli: &Cli, repo: &Repository, remote: &str, value: Option<&str>) -> Outcome {
    refuse(cli, false)?;
    let proxy = match value {
        None => repo.remote_proxy(remote)?,
        Some(value) => {
            let proxy = match value {
                "inherit" => Proxy::Inherit,
                "direct" => Proxy::Direct,
                url => Proxy::parse(url)?,
            };
            if !cli.dry_run {
                repo.set_remote_proxy(remote, &proxy)?;
            }
            proxy
        }
    };
    let text = match (&proxy, proxy.address()) {
        (_, Some(address)) => address,
        (Proxy::Direct, _) => "direct".into(),
        _ => "inherit".into(),
    };
    let shown: Value = match &proxy {
        Proxy::Custom(_) => json!({ "kind": "custom", "url": text }),
        other => json!(other),
    };
    reply(
        &json!({ "dry_run": cli.dry_run && value.is_some(), "remote": remote, "proxy": shown }),
        format!("{text}\n"),
    )
}
