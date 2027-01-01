//! What each section of the settings contains, and which preferences it is responsible for.

use gitxium_core::{ai::Provider, model::Whitespace, safety::CheckOptions, tools::ToolKind};
use gitxium_i18n::{Language, t};
use gpui_kit::{AnyElement, App, AppContext as _, IntoElement as _, Window};

use super::{
    Section, SettingsForm,
    parts::{Card, Choice, Group, Row, button, cards, segments, select, slider, switch},
    programs::{code_themes, sizes},
    terminal::terminal,
};
use crate::{
    actions::{
        keymap, perform, registry,
        schemes::{self, Scheme},
    },
    ai,
    desktop::{Motion, OpenFiles, Updates},
    dialogs::{self, Field, Prompt, prompt},
    settings::{AppSettings, Appearance, Emphasis, Settings, SpaceKey, settings, update_settings},
    state::history_layout::{Column, DetailPlace},
    surface,
    themes::{self, Swatch},
    views::{connections, crash_reports, diagnostics, shortcuts, updates},
};

/// Copies everything that `section` shows, to go back to the defaults and to take that back.
pub fn copy(section: Section, from: &Settings, to: &mut Settings) {
    let (old, new) = (&from.desktop, &mut to.desktop);
    match section {
        Section::General => {
            to.language.clone_from(&from.language);
            to.simple = from.simple;
            new.restore_windows = old.restore_windows;
            new.updates = old.updates;
        }
        Section::Appearance => {
            to.appearance = from.appearance;
            to.light_theme.clone_from(&from.light_theme);
            to.dark_theme.clone_from(&from.dark_theme);
            new.text_font.clone_from(&old.text_font);
            new.text_size = old.text_size;
            new.motion = old.motion;
            new.frosted = old.frosted;
            new.transparency = old.transparency;
            new.exact_time = old.exact_time;
        }
        Section::Code => {
            new.code_font.clone_from(&old.code_font);
            new.code_size = old.code_size;
            new.light_code.clone_from(&old.light_code);
            new.dark_code.clone_from(&old.dark_code);
            to.split_diff = from.split_diff;
            to.wrap_diff = from.wrap_diff;
            to.diff_context = from.diff_context;
            to.diff_emphasis = from.diff_emphasis;
            to.diff_whitespace = from.diff_whitespace;
            to.diff_overview = from.diff_overview;
            to.stacked_conflicts = from.stacked_conflicts;
        }
        Section::History => {
            // Widths and the order are arranged in the list itself
            for column in from.history.columns() {
                let shown = to
                    .history
                    .columns()
                    .iter()
                    .any(|own| own.column == column.column && own.shown == column.shown);
                if !shown {
                    to.history.toggle(column.column);
                }
            }
            to.history.compact = from.history.compact;
            to.history.dim = from.history.dim;
            to.history.detail = from.history.detail;
        }
        Section::Commit => {
            to.checks = from.checks;
            to.sign_off = from.sign_off;
        }
        Section::Sync => to.auto_fetch_minutes = from.auto_fetch_minutes,
        Section::Keyboard => {
            to.key_scheme.clone_from(&from.key_scheme);
            new.double_shift = old.double_shift;
            to.space = from.space;
        }
        Section::Terminal => new.terminal = old.terminal.clone(),
        Section::Ai => to.ai = from.ai.clone(),
        Section::Tools => {
            new.tools = old.tools.clone();
            new.open_files = old.open_files;
        }
    }
}

/// Options that are values of one kind, with the text for each.
pub(super) fn choices<T: Copy + PartialEq + 'static>(
    current: T,
    offered: impl IntoIterator<Item = (T, String)>,
    apply: fn(&mut Settings, T),
) -> Vec<Choice> {
    offered
        .into_iter()
        .map(|(value, label)| Choice::new(label, current == value, move |settings| apply(settings, value)))
        .collect()
}

/// The same for numbers. One from an edited file is shown as well.
pub(super) fn numbers<T: Copy + PartialEq + 'static>(
    current: T,
    offered: &[T],
    label: impl Fn(T) -> String,
    apply: fn(&mut Settings, T),
) -> Vec<Choice> {
    let own = Some(current).filter(|current| !offered.contains(current));
    let offered = offered.iter().copied().chain(own);
    choices(current, offered.map(|value| (value, label(value))), apply)
}

fn languages(current: Option<&str>) -> Vec<Choice> {
    let system = Choice::new(t!("app.settings.system"), current.is_none(), |settings| {
        settings.language = None;
    });
    let known = Language::ALL.into_iter().map(|language| {
        let selected = current == Some(language.code());
        Choice::new(language.native_name(), selected, move |settings| {
            settings.language = Some(language.code().into());
        })
    });
    std::iter::once(system).chain(known).collect()
}

/// Opens a folder of the settings, which may not be there yet.
fn open_folder(name: &'static str, cx: &mut App) {
    let folder = cx.global::<AppSettings>().dir().join(name);
    let made = cx.background_spawn(async move { std::fs::create_dir_all(&folder).map(|()| folder) });
    cx.spawn(async move |cx| {
        if let Ok(folder) = made.await {
            cx.update(|cx| cx.open_with_system(&folder));
        }
    })
    .detach();
}

fn language(current: &Settings) -> Row {
    select(
        "setting-language",
        t!("app.settings.language"),
        t!("app.settings.language_hint"),
        languages(current.language.as_deref()),
    )
}

fn mode(current: &Settings, cx: &App) -> Row {
    segments(
        "setting-mode",
        t!("app.settings.mode"),
        t!("app.settings.mode_hint"),
        choices(
            current.simple,
            [(true, t!("app.mode.simple")), (false, t!("app.mode.pro"))],
            |settings, simple| settings.simple = simple,
        ),
        cx,
    )
}

fn look(current: &Settings, cx: &App) -> Row {
    cards(
        "setting-appearance",
        t!("app.settings.appearance"),
        t!("app.settings.appearance_hint"),
        appearances(current, cx),
        cx,
    )
}

fn scheme(current: &Settings) -> Row {
    let chosen = Scheme::of(current);
    let schemes = schemes::ALL.iter().map(|scheme| {
        Choice::new(scheme.label(), scheme.id == chosen.id, |settings| {
            settings.key_scheme = Some(scheme.id.into());
        })
    });
    select(
        "setting-key-scheme",
        t!("app.scheme.title"),
        t!("app.scheme.hint"),
        schemes.collect(),
    )
}

/// What to decide before anything else, for whoever is new.
pub fn first_choices(cx: &App) -> AnyElement {
    let current = settings(cx);
    let rows = vec![
        language(current),
        mode(current, cx),
        look(current, cx),
        scheme(current),
    ];
    Group::new(t!("app.settings.group.basics"), rows)
        .render(cx)
        .into_any_element()
}

fn general(current: &Settings, cx: &App) -> Vec<Group> {
    vec![
        Group::new(
            t!("app.settings.group.basics"),
            vec![
                language(current),
                mode(current, cx),
                switch(
                    "setting-restore",
                    t!("app.settings.restore"),
                    t!("app.settings.restore_hint"),
                    current.desktop.restore_windows,
                    |settings, on| settings.desktop.restore_windows = on,
                ),
            ],
        ),
        Group::new(
            t!("update.title"),
            vec![
                select(
                    "setting-updates",
                    t!("app.settings.updates"),
                    t!("update.setting.hint"),
                    choices(
                        current.desktop.updates,
                        [
                            (Updates::Download, t!("update.setting.download")),
                            (Updates::Notify, t!("update.setting.notify")),
                            (Updates::Off, t!("update.setting.off")),
                        ],
                        |settings, updates| settings.desktop.updates = updates,
                    ),
                ),
                button(
                    "check-updates",
                    t!("app.settings.version", version = env!("CARGO_PKG_VERSION")),
                    updates::last_checked(cx).unwrap_or_default(),
                    t!("update.check"),
                    updates::open,
                ),
            ],
        ),
        Group::new(
            t!("app.settings.group.files"),
            vec![
                button(
                    "open-settings-folder",
                    t!("app.settings.folder"),
                    t!("app.settings.folder_hint"),
                    t!("app.settings.open_folder"),
                    |_, cx| open_folder("", cx),
                ),
                button(
                    "open-diagnostics",
                    t!("desktop.diagnostics.title"),
                    t!("desktop.diagnostics.hint"),
                    t!("app.settings.view"),
                    diagnostics::open,
                ),
                button(
                    "open-crash-reports",
                    t!("desktop.crash.title"),
                    t!("app.settings.crash_hint"),
                    t!("app.settings.view"),
                    crash_reports::open,
                ),
            ],
        ),
    ]
}

/// The appearances with the chosen themes in them.
fn appearances(current: &Settings, cx: &App) -> Vec<Card> {
    let picture = |name: &str, usual: &str, dark: bool| -> Option<Swatch> {
        themes::swatch(name, dark, cx).or_else(|| themes::swatch(usual, dark, cx))
    };
    let (Some(light), Some(dark)) = (
        picture(&current.light_theme, themes::DEFAULT_LIGHT, false),
        picture(&current.dark_theme, themes::DEFAULT_DARK, true),
    ) else {
        return Vec::new();
    };
    let offered = [
        (Appearance::System, t!("app.settings.system"), light, Some(dark)),
        (Appearance::Light, t!("app.settings.light"), light, None),
        (Appearance::Dark, t!("app.settings.dark"), dark, None),
    ];
    offered
        .into_iter()
        .enumerate()
        .map(|(ix, (value, label, left, right))| Card {
            id: format!("appearance-{ix}").into(),
            choice: Choice::new(label, current.appearance == value, move |settings| {
                settings.appearance = value;
            }),
            left,
            right,
        })
        .collect()
}

fn theme_cards(dark: bool, current: &Settings, cx: &App) -> Vec<Card> {
    let chosen = if dark {
        &current.dark_theme
    } else {
        &current.light_theme
    };
    themes::choices(cx)
        .into_iter()
        .filter(|theme| theme.dark == dark)
        .filter_map(|theme| {
            let left = themes::swatch(&theme.name, dark, cx)?;
            let selected = *theme.name == **chosen;
            Some(Card {
                id: format!("theme-{}", theme.name).into(),
                choice: Choice::new(theme.label, selected, move |settings| {
                    let name = theme.name.to_string();
                    if dark {
                        settings.dark_theme = name;
                    } else {
                        settings.light_theme = name;
                    }
                }),
                left,
                right: None,
            })
        })
        .collect()
}

fn appearance(form: &SettingsForm, current: &Settings, cx: &App) -> Vec<Group> {
    let desktop = &current.desktop;
    let mut theme = Group::new(
        t!("app.settings.group.theme"),
        vec![
            look(current, cx),
            cards(
                "setting-light-theme",
                t!("app.settings.light_theme"),
                t!("app.settings.light_theme_hint"),
                theme_cards(false, current, cx),
                cx,
            ),
            cards(
                "setting-dark-theme",
                t!("app.settings.dark_theme"),
                t!("app.settings.dark_theme_hint"),
                theme_cards(true, current, cx),
                cx,
            ),
        ],
    );
    if surface::CAN_BLUR {
        theme.push(switch(
            "setting-frosted",
            t!("desktop.settings.frosted"),
            t!("desktop.settings.frosted_hint"),
            desktop.frosted,
            |settings, frosted| settings.desktop.frosted = frosted,
        ));
        theme.push(slider(
            "setting-transparency",
            t!("desktop.settings.transparency"),
            t!("desktop.settings.transparency_hint"),
            &form.transparency,
            surface::is_frosted(cx),
            cx,
        ));
    }
    theme.push(button(
        "open-themes",
        t!("app.settings.own_themes"),
        t!("app.settings.user_themes"),
        t!("app.settings.open_folder"),
        |_, cx| open_folder("themes", cx),
    ));
    vec![
        theme,
        Group::new(
            t!("app.settings.group.text"),
            vec![
                form.installed.read(cx).text_font(current),
                select(
                    "setting-text-size",
                    t!("desktop.settings.text_size"),
                    t!("desktop.settings.text_size_hint"),
                    sizes(
                        desktop.text_size,
                        &[13., 14., 15., 17., 18., 20.],
                        |settings, size| settings.desktop.text_size = size,
                    ),
                ),
                segments(
                    "setting-time",
                    t!("app.settings.time"),
                    t!("app.settings.time_hint"),
                    choices(
                        desktop.exact_time,
                        [
                            (false, t!("app.settings.time_relative")),
                            (true, t!("app.settings.time_exact")),
                        ],
                        |settings, exact| settings.desktop.exact_time = exact,
                    ),
                    cx,
                ),
                segments(
                    "setting-motion",
                    t!("desktop.settings.motion"),
                    t!("desktop.settings.motion_hint"),
                    choices(
                        desktop.motion,
                        [
                            (Motion::System, t!("app.settings.system")),
                            (Motion::Reduced, t!("desktop.settings.motion_reduced")),
                            (Motion::Full, t!("desktop.settings.motion_full")),
                        ],
                        |settings, motion| settings.desktop.motion = motion,
                    ),
                    cx,
                ),
            ],
        ),
    ]
}

fn code(form: &SettingsForm, current: &Settings, cx: &App) -> Vec<Group> {
    let desktop = &current.desktop;
    vec![
        Group::new(
            t!("app.settings.group.code"),
            vec![
                form.installed.read(cx).code_font(current),
                select(
                    "setting-code-size",
                    t!("desktop.settings.code_size"),
                    t!("desktop.settings.code_size_hint"),
                    sizes(
                        desktop.code_size,
                        &[11., 12., 13., 14., 15., 16., 18.],
                        |settings, size| settings.desktop.code_size = size,
                    ),
                ),
                select(
                    "setting-light-code",
                    t!("desktop.settings.light_code"),
                    t!("desktop.settings.code_theme_hint"),
                    code_themes(false, current, cx),
                ),
                select(
                    "setting-dark-code",
                    t!("desktop.settings.dark_code"),
                    t!("desktop.settings.code_theme_hint"),
                    code_themes(true, current, cx),
                ),
            ],
        ),
        Group::new(
            t!("app.settings.group.diff"),
            vec![
                segments(
                    "setting-split",
                    t!("app.settings.diff_layout"),
                    t!("app.settings.diff_layout_hint"),
                    choices(
                        current.split_diff,
                        [
                            (false, t!("app.settings.diff_unified")),
                            (true, t!("app.settings.diff_split")),
                        ],
                        |settings, split| settings.split_diff = split,
                    ),
                    cx,
                ),
                segments(
                    "setting-context",
                    t!("app.settings.context"),
                    t!("app.settings.context_hint"),
                    numbers(
                        current.diff_context,
                        &[1, 3, 5, 10],
                        |lines| lines.to_string(),
                        |settings, lines| settings.diff_context = lines,
                    ),
                    cx,
                ),
                segments(
                    "setting-emphasis",
                    t!("diff.emphasis.title"),
                    t!("app.settings.emphasis_hint"),
                    choices(
                        current.diff_emphasis,
                        [
                            (Emphasis::Line, t!("diff.emphasis.line")),
                            (Emphasis::Word, t!("diff.emphasis.word")),
                            (Emphasis::Character, t!("diff.emphasis.character")),
                        ],
                        |settings, emphasis| settings.diff_emphasis = emphasis,
                    ),
                    cx,
                ),
                select(
                    "setting-whitespace",
                    t!("app.diff.ignore_whitespace"),
                    t!("app.settings.whitespace_hint"),
                    choices(
                        current.diff_whitespace,
                        [
                            (Whitespace::Exact, t!("diff.whitespace.exact")),
                            (Whitespace::AtLineEnd, t!("diff.whitespace.line_end")),
                            (Whitespace::Amount, t!("diff.whitespace.amount")),
                            (Whitespace::All, t!("diff.whitespace.all")),
                        ],
                        |settings, whitespace| settings.diff_whitespace = whitespace,
                    ),
                ),
                switch(
                    "setting-wrap",
                    t!("app.diff.wrap"),
                    t!("app.settings.wrap_hint"),
                    current.wrap_diff,
                    |settings, on| settings.wrap_diff = on,
                ),
                switch(
                    "setting-overview",
                    t!("diff.overview"),
                    t!("app.settings.overview_hint"),
                    current.diff_overview,
                    |settings, on| settings.diff_overview = on,
                ),
            ],
        ),
        Group::new(
            t!("app.settings.group.conflicts"),
            vec![segments(
                "setting-conflicts",
                t!("app.settings.conflicts"),
                t!("app.settings.conflicts_hint"),
                choices(
                    current.stacked_conflicts,
                    [
                        (false, t!("app.settings.conflicts_columns")),
                        (true, t!("app.settings.conflicts_stacked")),
                    ],
                    |settings, stacked| settings.stacked_conflicts = stacked,
                ),
                cx,
            )],
        ),
    ]
}

fn history(current: &Settings, cx: &App) -> Vec<Group> {
    let layout = &current.history;
    let shown = |column| layout.shown().iter().any(|shown| shown.column == column);
    vec![
        Group::new(
            t!("app.settings.group.list"),
            vec![
                segments(
                    "setting-rows",
                    t!("app.columns.rows"),
                    t!("app.settings.rows_hint"),
                    choices(
                        layout.compact,
                        [
                            (false, t!("app.columns.comfortable")),
                            (true, t!("app.columns.compact")),
                        ],
                        |settings, compact| settings.history.compact = compact,
                    ),
                    cx,
                ),
                switch(
                    "setting-column-graph",
                    t!("app.settings.column_graph"),
                    String::new(),
                    shown(Column::Graph),
                    |settings, _| settings.history.toggle(Column::Graph),
                ),
                switch(
                    "setting-column-author",
                    t!("app.settings.column_author"),
                    String::new(),
                    shown(Column::Author),
                    |settings, _| settings.history.toggle(Column::Author),
                ),
                switch(
                    "setting-column-date",
                    t!("app.settings.column_date"),
                    String::new(),
                    shown(Column::Date),
                    |settings, _| settings.history.toggle(Column::Date),
                ),
                switch(
                    "setting-column-id",
                    t!("app.settings.column_id"),
                    String::new(),
                    shown(Column::Id),
                    |settings, _| settings.history.toggle(Column::Id),
                ),
                switch(
                    "setting-dim",
                    t!("app.columns.dim"),
                    t!("app.settings.dim_hint"),
                    layout.dim,
                    |settings, on| settings.history.dim = on,
                ),
            ],
        ),
        Group::new(
            t!("app.columns.detail"),
            vec![segments(
                "setting-detail",
                t!("app.settings.detail"),
                t!("app.settings.detail_hint"),
                choices(
                    layout.detail,
                    [
                        (DetailPlace::Below, t!("app.columns.detail_below")),
                        (DetailPlace::Right, t!("app.columns.detail_right")),
                        (DetailPlace::Hidden, t!("app.columns.detail_hidden")),
                    ],
                    |settings, place| settings.history.detail = place,
                ),
                cx,
            )],
        )
        .note(t!("app.settings.history_note")),
    ]
}

fn commit(form: &SettingsForm, current: &Settings, cx: &App) -> Vec<Group> {
    let git = form.git.read(cx);
    let check = |id, title, hint, on, apply: fn(&mut Settings, bool)| switch(id, title, hint, on, apply);
    let CheckOptions {
        conflict_markers,
        large_files,
        whitespace,
        todos,
    } = current.checks;
    let repository = form.repository.read(cx).group(&form.repository, cx);
    let mut groups = vec![
        Group::new(
            t!("app.settings.group.git"),
            vec![
                git.person(&form.git),
                git.default_branch(&form.git),
                git.signing(&form.git),
            ],
        )
        .note(git.note()),
        Group::new(
            t!("commit.checks"),
            vec![
                check(
                    "setting-check-markers",
                    t!("app.settings.check_markers"),
                    t!("app.settings.check_markers_hint"),
                    conflict_markers,
                    |settings, on| settings.checks.conflict_markers = on,
                ),
                check(
                    "setting-check-large",
                    t!("commit.check_large"),
                    t!("app.settings.check_large_hint"),
                    large_files,
                    |settings, on| settings.checks.large_files = on,
                ),
                check(
                    "setting-check-whitespace",
                    t!("commit.whitespace"),
                    t!("app.settings.check_whitespace_hint"),
                    whitespace,
                    |settings, on| settings.checks.whitespace = on,
                ),
                check(
                    "setting-check-todos",
                    t!("commit.todo"),
                    t!("app.settings.check_todos_hint"),
                    todos,
                    |settings, on| settings.checks.todos = on,
                ),
            ],
        )
        .note(t!("commit.checks_always")),
        Group::new(
            t!("app.settings.group.message"),
            vec![switch(
                "setting-sign-off",
                t!("app.settings.sign_off"),
                t!("app.settings.sign_off_hint"),
                current.sign_off,
                |settings, on| settings.sign_off = on,
            )],
        ),
    ];
    if let Some(repository) = repository {
        // Next to the settings of Git for all repositories
        groups.insert(1, repository);
    }
    groups
}

fn sync(current: &Settings) -> Vec<Group> {
    let manage = |id, title, hint, section: fn() -> connections::Section| {
        button(id, title, hint, t!("app.settings.manage"), move |window, cx| {
            connections::open(section(), window, cx);
        })
    };
    vec![
        Group::new(
            t!("app.settings.group.background"),
            vec![select(
                "setting-auto-fetch",
                t!("repo.auto_fetch.title"),
                t!("repo.auto_fetch.hint"),
                numbers(
                    current.auto_fetch_minutes,
                    &[0, 5, 10, 30, 60],
                    |minutes| match minutes {
                        0 => t!("app.ai.off"),
                        _ => t!("repo.auto_fetch.every", count = minutes),
                    },
                    |settings, minutes| settings.auto_fetch_minutes = minutes,
                ),
            )],
        ),
        Group::new(
            t!("hosting.connections"),
            vec![
                manage(
                    "open-accounts",
                    t!("app.settings.accounts"),
                    t!("app.settings.accounts_hint"),
                    || connections::Section::Accounts,
                ),
                manage(
                    "open-ssh",
                    t!("hosting.ssh.title"),
                    t!("app.settings.ssh_hint"),
                    || connections::Section::Ssh,
                ),
                manage(
                    "open-proxy",
                    t!("hosting.proxy.title"),
                    t!("app.settings.proxy_hint"),
                    || connections::Section::Network,
                ),
            ],
        ),
    ]
}

fn keyboard(current: &Settings, cx: &App) -> Vec<Group> {
    let mut rows = vec![
        scheme(current),
        switch(
            "setting-double-shift",
            t!("desktop.settings.double_shift"),
            t!("desktop.settings.double_shift_hint"),
            current.desktop.double_shift,
            |settings, on| settings.desktop.double_shift = on,
        ),
    ];
    if keymap::has_space_choice() {
        rows.push(segments(
            "setting-space",
            t!("app.space.title"),
            t!("app.space.hint"),
            choices(
                current.space,
                [
                    (SpaceKey::Preview, t!("app.space.preview")),
                    (SpaceKey::Classic, t!("app.space.classic")),
                ],
                |settings, space| settings.space = space,
            ),
            cx,
        ));
    }
    let own = match current.keymap.len() {
        0 => t!("app.settings.shortcuts_hint"),
        count => t!("app.settings.shortcuts_own", count = count),
    };
    rows.push(button(
        "open-shortcuts",
        t!("app.command.shortcuts"),
        own,
        t!("app.settings.view"),
        shortcuts::open,
    ));
    vec![Group::new(t!("app.settings.group.keys"), rows)]
}

/// "Off" and the four providers. Choosing one is the consent to send changes there.
fn providers(current: &Settings) -> Vec<Choice> {
    let off = Choice::new(t!("app.ai.off"), !ai::is_ready(&current.ai), |settings| {
        settings.ai.enabled = false;
    });
    let providers = [
        Provider::ClaudeCode,
        Provider::Codex,
        Provider::Anthropic,
        Provider::OpenAiCompatible,
    ];
    let known = providers.into_iter().map(|provider| {
        let selected = current.ai.enabled && current.ai.provider == Some(provider);
        Choice::new(ai::provider_name(provider), selected, move |settings| {
            if settings.ai.provider != Some(provider) {
                // An address or model of one service means nothing to another
                settings.ai.base_url = None;
                settings.ai.model = None;
            }
            settings.ai.provider = Some(provider);
            settings.ai.enabled = true;
        })
    });
    std::iter::once(off).chain(known).collect()
}

fn assistant(current: &Settings) -> Vec<Group> {
    let service = select(
        "setting-ai",
        t!("app.settings.ai_service"),
        t!("app.ai.hint"),
        providers(current),
    );
    let mut groups = vec![Group::new(t!("app.settings.group.service"), vec![service])];
    if !ai::is_ready(&current.ai) {
        return groups;
    }
    let known = [&current.ai.model, &current.ai.base_url];
    let known: Vec<&str> = known.into_iter().flatten().map(String::as_str).collect();
    let hint = if known.is_empty() {
        t!("app.settings.ai_usual")
    } else {
        known.join(" · ")
    };
    groups[0].push(button(
        "configure-ai",
        t!("app.settings.ai_model"),
        hint,
        t!("app.ai.configure"),
        configure_ai,
    ));
    let limit = |bytes: usize| match bytes {
        0 => t!("desktop.settings.standard"),
        _ => format!("{} KB", bytes / 1000),
    };
    let time = |seconds: u64| match seconds {
        0 => t!("desktop.settings.standard"),
        _ if seconds.is_multiple_of(60) => t!("app.settings.minutes", count = seconds / 60),
        _ => t!("app.settings.seconds", count = seconds),
    };
    groups.push(Group::new(
        t!("app.settings.group.limits"),
        vec![
            select(
                "setting-ai-timeout",
                t!("app.settings.ai_timeout"),
                t!("app.settings.ai_timeout_hint"),
                numbers(
                    current.ai.timeout_secs,
                    &[0, 60, 300, 600],
                    time,
                    |settings, seconds| settings.ai.timeout_secs = seconds,
                ),
            ),
            select(
                "setting-ai-limit",
                t!("app.settings.ai_limit"),
                t!("app.settings.ai_limit_hint"),
                numbers(
                    current.ai.max_input_bytes,
                    &[0, 30_000, 120_000, 240_000],
                    limit,
                    |settings, bytes| settings.ai.max_input_bytes = bytes,
                ),
            ),
        ],
    ));
    groups
}

/// Model, address and key of the chosen provider. The key goes to the system keychain.
fn configure_ai(window: &mut Window, cx: &mut App) {
    let current = settings(cx).ai.clone();
    let Some(provider) = current.provider else {
        return;
    };
    let mut fields = vec![
        Field::new(t!("app.ai.model"))
            .value(current.model.unwrap_or_default())
            .optional(),
    ];
    if provider.needs_key() {
        fields.push(
            Field::new(t!("app.ai.base_url"))
                .value(current.base_url.unwrap_or_default())
                .placeholder("https://")
                .optional(),
        );
        fields.push(
            Field::new(t!("app.ai.key"))
                .placeholder(t!("app.ai.key_hint"))
                .secret()
                .optional(),
        );
    }
    prompt(
        Prompt {
            title: t!("app.ai.setup_title", name = ai::provider_name(provider)),
            note: None,
            fields,
            toggles: Vec::new(),
            submit: t!("app.common.save"),
        },
        window,
        cx,
        |answers, window, cx| {
            let model = answers.optional(0).map(str::to_owned);
            let base_url = answers.optional(1).map(str::to_owned);
            update_settings(cx, |settings| {
                settings.ai.model = model;
                settings.ai.base_url = base_url;
            });
            let Some(key) = answers.optional(2).map(str::to_owned) else {
                return;
            };
            let settings = settings(cx).ai.clone();
            // The system may ask the user for permission, so this must not block the window
            let stored = cx.background_spawn(async move { ai::store_key(&settings, &key) });
            window
                .spawn(cx, async move |cx| {
                    if let Err(error) = stored.await {
                        let _ = cx.update(|window, cx| dialogs::show_error(error, window, cx));
                    }
                })
                .detach();
        },
    );
}

fn tools(form: &SettingsForm, current: &Settings, cx: &App) -> Vec<Group> {
    let installed = form.installed.read(cx);
    let mut programs: Vec<Row> = [ToolKind::Editor, ToolKind::Terminal, ToolKind::Diff]
        .into_iter()
        .map(|kind| installed.tool(kind, current))
        .collect();
    // Next to the editor it may choose
    programs.insert(
        1,
        select(
            "setting-open-files",
            t!("desktop.settings.open_files"),
            t!("desktop.settings.open_files_hint"),
            choices(
                current.desktop.open_files,
                [
                    (OpenFiles::System, t!("desktop.settings.open_files_system")),
                    (OpenFiles::Editor, t!("desktop.settings.open_files_editor")),
                ],
                |settings, open_files| settings.desktop.open_files = open_files,
            ),
        ),
    );
    programs.push(button(
        "set-up-merge-tool",
        registry::MERGE_TOOL_SETUP.label(),
        t!("app.settings.merge_tool_hint"),
        t!("app.settings.view"),
        |window, cx| perform(&registry::MERGE_TOOL_SETUP, None, window, cx),
    ));
    programs.push(button(
        "open-actions",
        t!("desktop.custom.title"),
        t!("app.settings.actions_hint"),
        t!("app.settings.manage"),
        |window, cx| perform(&registry::EDIT_ACTIONS, None, window, cx),
    ));
    vec![Group::new(t!("app.settings.group.programs"), programs)]
}

impl SettingsForm {
    pub(super) fn groups(&self, section: Section, current: &Settings, cx: &App) -> Vec<Group> {
        match section {
            Section::General => general(current, cx),
            Section::Appearance => appearance(self, current, cx),
            Section::Code => code(self, current, cx),
            Section::History => history(current, cx),
            Section::Commit => commit(self, current, cx),
            Section::Sync => sync(current),
            Section::Keyboard => keyboard(current, cx),
            Section::Terminal => terminal(self.shells.read(cx), self.installed.read(cx), current, cx),
            Section::Ai => assistant(current),
            Section::Tools => tools(self, current, cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_section_goes_back_to_the_defaults_and_leaves_the_others_alone() {
        let mut changed = Settings {
            split_diff: true,
            diff_context: 10,
            sign_off: true,
            simple: false,
            ..Settings::default()
        };
        changed.desktop.exact_time = true;
        changed.desktop.open_files = OpenFiles::Editor;
        changed.desktop.terminal.text_size = Some(18.);
        changed.key_scheme = Some("jetbrains".into());
        changed.history.toggle(Column::Id);
        changed.history.resize(Column::Author, 20.);

        let usual = Settings::default();
        let mut settings = changed.clone();
        copy(Section::Code, &usual, &mut settings);
        assert!(!settings.split_diff && settings.diff_context == 3);
        assert!(settings.sign_off && settings.desktop.exact_time);
        // Taken back, everything is as before
        copy(Section::Code, &changed, &mut settings);
        assert_eq!(settings, changed);

        copy(Section::History, &usual, &mut settings);
        let columns = settings.history.columns();
        assert!(
            columns
                .iter()
                .all(|column| column.shown == (column.column != Column::Id))
        );
        assert!(columns.iter().any(|column| column.width == 20.), "widths stay");
        for section in Section::ALL {
            copy(section, &usual, &mut settings);
        }
        settings.history = usual.history.clone();
        assert_eq!(settings, usual);
    }
}
