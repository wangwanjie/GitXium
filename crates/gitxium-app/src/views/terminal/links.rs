//! Links in the output. They count only while Cmd or Ctrl is held, what they lead to is shown before the click, and
//! the click opens exactly what was shown.

use std::path::PathBuf;

use gitxium_terminal::{Link, Spot, Target, existing};
use gpui_kit::{AppContext as _, Context, SharedString, Window};
use url::Url;

use super::PaneView;
use crate::commands;

#[derive(Debug, Clone, PartialEq)]
enum Place {
    Web(Url),
    File(PathBuf),
}

impl Place {
    fn text(&self) -> SharedString {
        match self {
            Self::Web(url) => url.as_str().to_owned().into(),
            Self::File(path) => path.display().to_string().into(),
        }
    }
}

/// The link below the pointer.
pub(super) struct Hover {
    spot: Spot,
    pub link: Link,
    /// Unknown until the disk was asked, and for good when there is no such file.
    place: Option<Place>,
}

/// Written the way it is going to be opened, which also uncovers foreign letters in the name of a server.
fn web(address: &str) -> Option<Url> {
    let url = Url::parse(address).ok()?;
    (matches!(url.scheme(), "http" | "https") && url.has_host()).then_some(url)
}

impl PaneView {
    /// What is opened by a click now.
    pub(super) fn link_text(&self) -> Option<SharedString> {
        Some(self.hover.as_ref()?.place.as_ref()?.text())
    }

    /// The link to underline.
    pub(super) fn link(&self) -> Option<&Link> {
        let hover = self.hover.as_ref()?;
        hover.place.as_ref().map(|_| &hover.link)
    }

    /// The pointer is here, with the key for links held or not.
    pub(super) fn point_at(&mut self, spot: Option<Spot>, cx: &mut Context<Self>) {
        let found = spot.and_then(|spot| Some((spot, self.session(cx)?.link_at(spot)?)));
        let Some((spot, link)) = found else {
            if self.hover.take().is_some() {
                cx.notify();
            }
            return;
        };
        if let Some(hover) = self.hover.as_mut().filter(|hover| hover.link == link) {
            hover.spot = spot;
            return;
        }
        let place = match &link.target {
            Target::Web(address) => web(address).map(Place::Web),
            Target::File(names) => {
                self.ask_disk(link.clone(), names.clone(), cx);
                None
            }
        };
        self.hover = Some(Hover { spot, link, place });
        cx.notify();
    }

    /// Looks for a file from the folder where the shell is.
    fn ask_disk(&self, link: Link, names: Vec<String>, cx: &mut Context<Self>) {
        let Some(shell) = self.session(cx).map(|session| session.background()) else {
            return;
        };
        let otherwise = self.state.read(cx).folder().to_owned();
        let look = cx.background_spawn(async move {
            let folder = shell.folder().unwrap_or(otherwise);
            existing(&names, &folder)
        });
        cx.spawn(async move |this, cx| {
            let found = look.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(hover) = this.hover.as_mut().filter(|hover| hover.link == link) {
                    hover.place = found.map(Place::File);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Output may have replaced the text below the pointer.
    pub(super) fn check_link(&mut self, cx: &mut Context<Self>) {
        let Some((spot, known)) = self.hover.as_ref().map(|hover| (hover.spot, &hover.link)) else {
            return;
        };
        if self
            .session(cx)
            .and_then(|session| session.link_at(spot))
            .as_ref()
            != Some(known)
        {
            self.hover = None;
        }
    }

    /// Opens the link that is shown, if it still is there. Returns whether there was one.
    pub(super) fn follow_link(&mut self, spot: Spot, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.point_at(Some(spot), cx);
        let Some(place) = self.hover.as_ref().and_then(|hover| hover.place.clone()) else {
            return false;
        };
        match place {
            Place::Web(url) => cx.open_url(url.as_str()),
            // Never started, whatever kind of file it is
            Place::File(path) => commands::show_path(path, window, cx),
        }
        self.point_at(None, cx);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::web;

    #[test]
    fn addresses_are_shown_as_they_are_opened() {
        assert_eq!(
            web("https://a.example/x").unwrap().as_str(),
            "https://a.example/x"
        );
        // Looks like another name
        assert!(web("https://\u{430}pple.com/").unwrap().as_str().contains("xn--"));
        for wrong in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "https://",
            "ssh://a/b",
            "x",
        ] {
            assert_eq!(web(wrong), None, "{wrong}");
        }
    }
}
