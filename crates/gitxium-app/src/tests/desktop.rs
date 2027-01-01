//! Fonts, colors, pinned tabs, links, crash reports, and finding places in the palette.

use gitxium_core::link::Link;
use gpui_kit::component::ActiveTheme as _;

use super::*;
use crate::{
    actions::registry, desktop::Motion, instance::Request, links, session::Session, settings::Appearance,
    surface, views::settings_dialog::Section, windows,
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
async fn windows_are_frosted_unless_the_theme_or_the_user_objects(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |settings| settings.appearance = Appearance::Light).await;
    let is_frosted = |cx: &mut TestAppContext| cx.update(|cx| surface::is_frosted(cx));
    let choose = |cx: &mut TestAppContext, theme: &'static str, frosted: bool| {
        ui.act(cx, |_, cx| {
            update_settings(cx, |settings| {
                settings.light_theme = theme.into();
                settings.desktop.frosted = frosted;
            });
        });
    };
    assert_eq!(is_frosted(cx), surface::CAN_BLUR);
    choose(cx, "GitXium High Contrast Light", true);
    assert!(!is_frosted(cx));
    // The flat look must not stay behind
    choose(cx, "GitXium Sea Salt", true);
    assert_eq!(is_frosted(cx), surface::CAN_BLUR);
    choose(cx, "GitXium Sea Salt", false);
    assert!(!is_frosted(cx));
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
    let sections: [(Section, &[&str]); 10] = [
        (
            Section::General,
            &[
                "setting-language",
                "setting-mode",
                "setting-restore",
                "setting-updates",
                "check-updates",
                "open-settings-folder",
                "open-diagnostics",
                "open-crash-reports",
            ],
        ),
        (
            Section::Appearance,
            &[
                "setting-appearance",
                "setting-light-theme",
                "setting-dark-theme",
                #[cfg(target_os = "macos")]
                "setting-frosted",
                #[cfg(target_os = "macos")]
                "setting-transparency",
                "open-themes",
                "setting-text-font",
                "setting-text-size",
                "setting-time",
                "setting-motion",
            ],
        ),
        (
            Section::Code,
            &[
                "settings-preview",
                "setting-code-font",
                "setting-code-size",
                "setting-light-code",
                "setting-dark-code",
                "setting-split",
                "setting-context",
                "setting-emphasis",
                "setting-whitespace",
                "setting-wrap",
                "setting-overview",
                "setting-conflicts",
            ],
        ),
        (
            Section::History,
            &[
                "setting-rows",
                "setting-column-author",
                "setting-column-date",
                "setting-column-id",
                "setting-dim",
                "setting-detail",
            ],
        ),
        (
            Section::Commit,
            &[
                "setting-person",
                "setting-default-branch",
                "setting-sign",
                "setting-check-markers",
                "setting-check-large",
                "setting-check-whitespace",
                "setting-check-todos",
                "setting-sign-off",
            ],
        ),
        (
            Section::Sync,
            &["setting-auto-fetch", "open-accounts", "open-ssh", "open-proxy"],
        ),
        (
            Section::Keyboard,
            &["setting-key-scheme", "setting-double-shift", "open-shortcuts"],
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
            ],
        ),
        (Section::Ai, &["setting-ai"]),
        (
            Section::Tools,
            &[
                "setting-terminal",
                "setting-editor",
                "setting-open-files",
                "setting-diff",
                "open-actions",
                "set-up-merge-tool",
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
    assert!(!shown(&ui, cx, "setting-code-font"));
    ui.click(cx, Section::Keyboard.id());
    ui.wait_for(cx, "setting-double-shift").await;
    assert!(!shown(&ui, cx, "setting-diff"));
}

#[gpui_kit::test]
async fn settings_are_found_in_all_sections_and_changed_there(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |_| {}).await;
    ui.perform(cx, &registry::SETTINGS);
    ui.wait_for(cx, "setting-language").await;
    ui.click(cx, "settings-search");
    ui.act(cx, |window, cx| window.input("COMMIT  id", cx));
    ui.wait_for(cx, "setting-column-id").await;
    assert!(ui.act(cx, |window, _| window.try_find("setting-language").is_none()));
    ui.click(cx, "setting-column-id");
    let shown = |cx: &App| settings(cx).history.shown().len();
    assert_eq!(cx.update(|cx| shown(cx)), 5);
    // Choosing a section ends the search
    ui.click(cx, Section::General.id());
    ui.wait_for(cx, "setting-language").await;
    assert!(ui.act(cx, |window, _| window.try_find("setting-column-id").is_none()));
}

#[gpui_kit::test]
async fn defaults_are_restored_for_one_section_and_that_can_be_undone(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |settings| settings.sign_off = true).await;
    ui.perform(cx, &registry::SETTINGS);
    ui.wait_for(cx, Section::Code.id()).await;
    ui.click(cx, Section::Code.id());
    ui.wait_for(cx, "setting-context").await;
    // Nothing to restore yet
    assert!(ui.act(cx, |window, _| window.try_find("reset-section").is_none()));
    let context = |cx: &mut TestAppContext| cx.update(|cx| settings(cx).diff_context);
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| settings.diff_context = 10)
    });
    ui.wait_for(cx, "reset-section").await;
    ui.click(cx, "reset-section");
    assert_eq!(context(cx), 3);
    assert!(
        cx.update(|cx| settings(cx).sign_off),
        "another section is left alone"
    );
    // The notice slides in
    ui.wait(cx, |window, _| {
        window
            .try_find("undo-reset")
            .is_some_and(|button| button.visible())
    })
    .await;
    ui.click(cx, "undo-reset");
    assert_eq!(context(cx), 10);
}

#[gpui_kit::test]
async fn git_settings_are_written_for_all_repositories(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |_| {}).await;
    let file = ui.config.path().join("gitconfig");
    let written = || std::fs::read_to_string(&file).unwrap_or_default();
    ui.perform(cx, &registry::SETTINGS);
    ui.wait_for(cx, Section::Commit.id()).await;
    ui.click(cx, Section::Commit.id());
    ui.wait_for(cx, "setting-sign").await;
    let ready = |window: &mut Window, _: &mut App| window.find("setting-sign").disabled() != Some(true);
    ui.wait(cx, ready).await;
    ui.click(cx, "setting-sign");
    ui.wait(cx, |_, _| written().contains("gpgSign = true")).await;
    ui.wait(cx, ready).await;
    ui.click(cx, "setting-person");
    ui.act(cx, |window, cx| window.click(("prompt-field", 0usize), cx));
    ui.act(cx, |window, cx| window.input("Ada", cx));
    ui.act(cx, |window, cx| window.click(("prompt-field", 1usize), cx));
    ui.act(cx, |window, cx| window.input("ada@example.com", cx));
    ui.press(cx, "enter");
    ui.wait(cx, |_, _| written().contains("ada@example.com")).await;
    ui.wait(cx, |_, cx| {
        let known = settings(cx).identities.first();
        known.is_some_and(|known| known.name == "Ada")
    })
    .await;
}

#[gpui_kit::test]
async fn times_are_shown_as_the_user_wants_them(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |_| {}).await;
    let now = || jiff::Timestamp::now().as_second() - 120;
    let shown = || crate::format::relative(now());
    assert!(!shown().contains(':'), "{}", shown());
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| settings.desktop.exact_time = true)
    });
    assert!(shown().contains(':'), "{}", shown());
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| settings.desktop.exact_time = false)
    });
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

/// Goes through every part as the user would, and saves what was shown.
#[gpui_kit::test]
async fn a_diagnostic_package_is_shown_and_saved_without_names(cx: &mut TestAppContext) {
    let repo = changed_repo();
    repo.git(&["checkout", "-q", "-b", "quokka-branch"]);
    repo.git(&[
        "remote",
        "add",
        "quokka-remote",
        "https://me:pass@quokka.example.com/quokka.git",
    ]);
    repo.write("quokka-file.txt", "quokka-content");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:quokka-file.txt").await;
    let crashes = ui.config.path().join("crashes");
    std::fs::create_dir(&crashes).unwrap();
    std::fs::write(crashes.join("1700000000000-1.txt"), "Place: somewhere.rs:1").unwrap();
    let failure = gitxium_core::GitError::from_output(
        "push quokka-remote quokka-branch",
        "fatal: The current branch quokka-branch has no upstream branch.\nremote: quokka-policy",
    );
    ui.act(cx, |window, cx| crate::dialogs::show_error(failure, window, cx));
    ui.wait_for(cx, "error-diagnostics").await;
    ui.click(cx, "error-diagnostics");
    ui.wait_for(cx, "diagnostics-save").await;
    let mut whole = String::new();
    for (part, expected) in [
        ("environment", env!("CARGO_PKG_VERSION")),
        ("settings", "\"key_scheme\""),
        ("repository", "\"unstaged\": 4"),
        ("failures", "The current branch <name> has no upstream branch."),
        ("crashes", "somewhere.rs:1"),
    ] {
        ui.click(cx, &format!("diagnostics:{part}"));
        let text = ui.act(cx, |window, _| {
            window.find("diagnostics-text").label().unwrap().to_string()
        });
        assert!(text.contains(expected), "{part}: {text}");
        whole.push_str(&text);
    }
    let folder = repo.path().file_name().unwrap().to_string_lossy().into_owned();
    for secret in ["quokka", "me:pass", &folder] {
        assert!(!whole.contains(secret), "{secret} in {whole}");
    }

    ui.click(cx, "diagnostics-save");
    assert!(cx.did_prompt_for_new_path());
    let target = ui.config.path().join("package");
    cx.simulate_new_path_selection(|_| Some(target));
    ui.wait_for(cx, "show-diagnostics").await;
    let saved = std::fs::read(ui.config.path().join("package.zip")).unwrap();
    let saved = String::from_utf8_lossy(&saved);
    assert!(saved.contains("environment.txt") && saved.contains("somewhere.rs:1"));
    assert!(!saved.contains("quokka"));
}

#[gpui_kit::test]
async fn a_diagnostic_package_needs_no_repository(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |_| {}).await;
    ui.wait_for(cx, "home-open").await;
    ui.perform(cx, &registry::DIAGNOSTICS);
    ui.wait_for(cx, "diagnostics:environment").await;
    ui.act(cx, |window, _| {
        assert!(window.try_find("diagnostics:repository").is_none());
        assert!(window.try_find("diagnostics:failures").is_none());
    });
    // A place that cannot be written to is told, and nothing is lost
    ui.click(cx, "diagnostics-save");
    let target = ui.config.path().join("missing/package.zip");
    cx.simulate_new_path_selection(|_| Some(target));
    for _ in 0..3 {
        cx.run_until_parked();
        ui.act(cx, |_, _| {});
    }
    ui.act(cx, |window, _| {
        assert!(window.try_find("show-diagnostics").is_none());
        window.find("diagnostics-save");
    });
}
