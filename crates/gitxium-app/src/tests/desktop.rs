//! Fonts, colors, pinned tabs, links, crash reports, and finding places in the palette.

use gitxium_core::link::Link;
use gpui_kit::component::ActiveTheme as _;

use super::*;
use crate::{
    actions::registry, desktop::Motion, instance::Request, links, session::Session,
    views::settings_dialog::Section, windows,
};

fn link(repo: &TestRepo, commit: Option<&str>) -> Request {
    let link = Link {
        path: repo.path().to_owned(),
        commit: commit.map(str::to_owned),
    };
    Request {
        links: vec![link.to_url()],
        ..Request::default()
    }
}

impl Ui {
    fn paths(&self, cx: &mut TestAppContext) -> Vec<PathBuf> {
        cx.update(|cx| self.shell.read(cx).tab_paths())
    }

    async fn search(&self, cx: &mut TestAppContext, text: &str, wanted: &str) {
        // The one before may still fade out
        self.wait_gone(cx, "dialog").await;
        self.press(cx, primary!("k"));
        self.act(cx, |window, cx| window.input(text, cx));
        self.wait(cx, |window, _| {
            use gpui_kit::component::IndexPath;
            (0..8).any(|section| {
                (0..20).any(|row| {
                    let item = window.try_find(IndexPath::new(row).section(section));
                    item.and_then(|item| item.label().map(|label| label.starts_with(wanted)))
                        .unwrap_or(false)
                })
            })
        })
        .await;
    }
}

#[gpui_kit::test]
async fn sizes_fonts_and_code_colors_apply_at_once_and_go_back(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |_| {}).await;
    let look = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let theme = cx.theme();
            (
                theme.font_size,
                theme.mono_font_size,
                theme.mono_font_family.clone(),
                theme.highlight_theme.name.clone(),
            )
        })
    };
    let before = look(cx);
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| {
            settings.desktop.text_size = Some(20.);
            settings.desktop.code_size = Some(400.);
            settings.desktop.code_font = Some("Some Mono".into());
            settings.desktop.light_code = Some("GitXium Paper".into());
        });
    });
    let changed = look(cx);
    // Nonsense from an edited file stays within what can be used
    assert_eq!((changed.0, changed.1), (px(20.), px(24.)));
    assert_eq!(changed.2, "Some Mono");
    assert_eq!(changed.3, "GitXium Paper");
    assert_eq!(ui.act(cx, |window, _| window.rem_size()), px(20.));
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| settings.desktop = Default::default());
    });
    assert_eq!(look(cx), before);
}

#[gpui_kit::test]
async fn motion_follows_the_choice(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |settings| {
        settings.desktop.motion = Motion::Reduced
    })
    .await;
    assert!(cx.update(|cx| cx.reduce_motion()));
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| settings.desktop.motion = Motion::Full);
    });
    assert!(!cx.update(|cx| cx.reduce_motion()));
}

#[gpui_kit::test]
async fn every_setting_is_within_reach(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |_| {}).await;
    ui.perform(cx, &registry::SETTINGS);
    let sections: [(Section, &[&str]); 8] = [
        (
            Section::General,
            &[
                "setting-language",
                "setting-mode",
                "setting-updates",
                "check-updates",
            ],
        ),
        (
            Section::Appearance,
            &[
                "setting-appearance",
                "setting-light-theme",
                "setting-dark-theme",
                "setting-text-size",
                "setting-motion",
            ],
        ),
        (
            Section::Code,
            &[
                "setting-code-font",
                "setting-code-size",
                "setting-light-code",
                "setting-dark-code",
                "enter-font",
            ],
        ),
        (
            Section::Terminal,
            &[
                "setting-terminal-shell",
                "setting-terminal-size",
                "setting-terminal-cursor",
                "setting-terminal-history",
                "setting-terminal-paste",
                "setting-terminal-copy",
                "enter-shell",
            ],
        ),
        (Section::Keyboard, &["setting-double-shift", "open-shortcuts"]),
        (Section::Sync, &["setting-auto-fetch", "open-connections"]),
        (Section::Ai, &["setting-ai"]),
        (
            Section::Tools,
            &[
                "setting-terminal",
                "setting-editor",
                "setting-diff",
                "enter-diff",
                "open-actions",
            ],
        ),
    ];
    assert_eq!(sections.map(|(section, _)| section), Section::ALL);
    for (section, names) in sections {
        ui.wait_for(cx, section.id()).await;
        ui.click(cx, section.id());
        for name in names {
            ui.wait_for(cx, name).await;
        }
    }
}

#[gpui_kit::test]
async fn a_section_shows_only_its_own_settings(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |_| {}).await;
    ui.perform(cx, &registry::SETTINGS);
    // Opens at the first section
    ui.wait_for(cx, "setting-language").await;
    let shown = |ui: &Ui, cx: &mut TestAppContext, name: &'static str| {
        ui.act(cx, |window, _| window.try_find(id(name)).is_some())
    };
    assert!(!shown(&ui, cx, "setting-text-size"));
    assert!(!shown(&ui, cx, "setting-diff"));
    ui.click(cx, Section::Tools.id());
    ui.wait_for(cx, "setting-diff").await;
    assert!(!shown(&ui, cx, "setting-language"));
    assert!(!shown(&ui, cx, "enter-font"));
    ui.click(cx, Section::Keyboard.id());
    ui.wait_for(cx, "setting-double-shift").await;
    assert!(!shown(&ui, cx, "setting-diff"));
}

#[gpui_kit::test]
async fn shift_twice_opens_the_palette_unless_turned_off(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    ui.press(cx, "shift");
    ui.press(cx, "shift");
    ui.wait_for(cx, "dialog").await;
    ui.press(cx, "escape");
    ui.wait_gone(cx, "dialog").await;
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| settings.desktop.double_shift = false);
    });
    ui.press(cx, "shift");
    ui.press(cx, "shift");
    assert!(ui.act(cx, |window, _| window.try_find("dialog").is_none()));
}

#[gpui_kit::test]
async fn the_palette_leads_to_files_tags_and_commits(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let first = repo.commit("src/parser.rs", "fn parse() {}\n", "Teach the machine to read");
    repo.git(&["tag", "release-one"]);
    repo.commit("other.txt", "1\n", "Second");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.search(cx, "parser", "parser.rs").await;
    ui.press(cx, "enter");
    ui.wait_for(cx, "quick-preview").await;
    ui.press(cx, "escape");
    ui.wait_gone(cx, "quick-preview").await;
    ui.search(cx, "teach machine", "Teach the machine").await;
    ui.press(cx, "enter");
    ui.wait_for(cx, &first).await;
    assert_eq!(ui.page(cx), Page::History);
    ui.search(cx, "release-one", "release-one").await;
    ui.press(cx, "escape");
}

#[gpui_kit::test]
async fn pinned_tabs_stay_in_front_and_are_not_closed(cx: &mut TestAppContext) {
    let (a, b, c) = (changed_repo(), changed_repo(), changed_repo());
    let path = |repo: &TestRepo| repo.path().to_owned();
    let ui = Ui::open(cx, vec![path(&a), path(&b), path(&c)], |_| {}).await;
    ui.wait(cx, |_, cx| ui.shell.read(cx).tab_paths().len() == 3)
        .await;
    ui.wait_for(cx, "workspace").await;
    // The one in front
    ui.perform(cx, &registry::PIN_TAB);
    ui.wait(cx, |_, cx| ui.shell.read(cx).tab_paths()[0] == c.path())
        .await;
    assert_eq!(ui.paths(cx), [path(&c), path(&a), path(&b)]);
    ui.press(cx, primary!("w"));
    ui.wait(cx, |_, cx| cx.has_global::<crate::actions::LastRefusal>())
        .await;
    assert!(ui.refusal(cx).contains("pinned"));
    // The choice is kept for the next start
    let file = ui.config.path().join("session.json");
    ui.wait(cx, |_, _| {
        let saved: Option<Session> = std::fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
        saved.is_some_and(|saved| saved.windows[0].tabs.first().is_some_and(|tab| tab.pinned))
    })
    .await;
    ui.act(cx, |window, cx| {
        let shell = ui.shell.clone();
        shell.update(cx, |shell, cx| shell.close_others(a.path(), window, cx));
    });
    ui.wait(cx, |_, cx| ui.shell.read(cx).tab_paths().len() == 2)
        .await;
    assert_eq!(ui.paths(cx), [path(&c), path(&a)]);
}

#[gpui_kit::test]
async fn a_link_to_an_unknown_folder_asks_first(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let first = repo.git(&["rev-parse", "HEAD~"]);
    let ui = Ui::open(cx, Vec::new(), |settings| settings.simple = false).await;
    cx.update(|cx| links::handle(link(&repo, Some(&first[..10])), cx).detach());
    ui.wait_for(cx, "ok").await;
    assert!(ui.paths(cx).is_empty());
    ui.press(cx, "escape");
    ui.wait_gone(cx, "ok").await;
    assert!(ui.paths(cx).is_empty());

    cx.update(|cx| links::handle(link(&repo, Some(&first[..10])), cx).detach());
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "ok");
    ui.wait_for(cx, &first).await;
    assert_eq!(ui.page(cx), Page::History);
}

#[test]
fn a_link_from_a_browser_brings_nothing_else_along() {
    let requested = |arguments: &[&str]| crate::requested(arguments.iter().map(Into::into));
    let link = "gitxium://open?path=/a";
    let only = Request {
        links: vec![link.into()],
        ..Request::default()
    };
    assert_eq!(requested(&["--link", link]), only);
    for (arguments, wanted) in [
        // What is left when a link contains a quote
        (
            &["--link", link, r"\\host\share", "--compare", "/b"][..],
            only.clone(),
        ),
        (&["--link", link, "file:///b", link], only.clone()),
        (&["/b", "--link", link], only.clone()),
        (&["--link", r"\\host\share", link], Request::default()),
        (&["--link", "file:///b"], Request::default()),
        (&["--link", "--link", link], Request::default()),
        (&["--link"], Request::default()),
    ] {
        assert_eq!(requested(arguments), wanted, "{arguments:?}");
    }
    // As before without it
    let both = requested(&[link, "--option", "/b"]);
    assert_eq!((both.links.len(), both.folders.len()), (1, 1));
}

#[gpui_kit::test]
async fn links_only_show_and_never_create(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    // Known, so there is nothing to ask, and the tab is not opened twice
    cx.update(|cx| links::handle(link(&repo, Some(&"0".repeat(40))), cx).detach());
    ui.wait(cx, |_, cx| cx.has_global::<crate::actions::LastRefusal>())
        .await;
    assert!(ui.refusal(cx).contains("does not have the commit"));
    assert_eq!(ui.paths(cx).len(), 1);

    let folder = tempfile::tempdir().unwrap();
    let request = Request {
        links: vec![
            "gitxium://run?path=/tmp".into(),
            Link {
                path: folder.path().to_owned(),
                commit: None,
            }
            .to_url(),
        ],
        ..Request::default()
    };
    cx.update(|cx| links::handle(request, cx).detach());
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "ok");
    ui.wait_for(cx, "close-error").await;
    assert!(!folder.path().join(".git").exists());
    assert_eq!(cx.update(|cx| windows::all(cx).len()), 1);
}

#[gpui_kit::test]
async fn a_crash_is_mentioned_once(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |_| {}).await;
    let folder = ui.config.path().join("crashes");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("1700000000000-1.txt"), "Place: somewhere.rs:1").unwrap();
    cx.update(crate::views::crash_reports::mention);
    ui.wait_for(cx, "show-crash").await;
    ui.click(cx, "show-crash");
    ui.wait_for(cx, "crash-text").await;
    let text = ui.act(cx, |window, _| {
        window.find("crash-text").label().unwrap().to_string()
    });
    assert_eq!(text, "Place: somewhere.rs:1");
    ui.click(cx, "crash-copy");
    let copied = cx.update(|cx| cx.read_from_clipboard()).unwrap();
    assert_eq!(copied.text().unwrap(), text);
    let seen = cx.update(|cx| settings(cx).desktop.seen_crash.clone());
    assert_eq!(seen.as_deref(), Some("1700000000000-1"));
    ui.click(cx, "crash-remove");
    ui.wait(cx, |_, _| std::fs::read_dir(&folder).unwrap().count() == 0)
        .await;
}
