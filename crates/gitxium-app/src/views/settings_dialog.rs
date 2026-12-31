//! Settings: a list of sections on the left, the groups of the chosen one beside it. What is typed into the field
//! above the list is looked for in all sections. Every change applies at once.

mod git;
mod pages;
mod parts;
mod preview;
mod programs;
mod repository;
mod terminal;

use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, Render, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Icon, Sizable as _, StyledExt as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        notification::Notification,
        scroll::ScrollableElement as _,
        slider::{SliderEvent, SliderState},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

pub use self::pages::first_choices;
use self::{
    git::GitSettings, parts::Group, preview::Preview, programs::Installed, repository::RepositorySettings,
    terminal::Shells,
};
use super::{
    mark::{Look, Mark},
    wash::Wash,
};
use crate::{
    actions::keymap::list_end,
    icons::IconName,
    settings::{AppSettings, Settings, settings, update_settings},
};

/// What the settings are sorted into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    General,
    Appearance,
    Code,
    History,
    Commit,
    Sync,
    Keyboard,
    Terminal,
    Ai,
    Tools,
}

impl Section {
    pub const ALL: [Self; 10] = [
        Self::General,
        Self::Appearance,
        Self::Code,
        Self::History,
        Self::Commit,
        Self::Sync,
        Self::Keyboard,
        Self::Terminal,
        Self::Ai,
        Self::Tools,
    ];

    /// Title, and what is to be found there.
    fn texts(self) -> (String, String) {
        match self {
            Self::General => (
                t!("app.settings.section.general"),
                t!("app.settings.about.general"),
            ),
            Self::Appearance => (
                t!("app.settings.section.appearance"),
                t!("app.settings.about.appearance"),
            ),
            Self::Code => (t!("app.settings.section.code"), t!("app.settings.about.code")),
            Self::History => (
                t!("app.settings.section.history"),
                t!("app.settings.about.history"),
            ),
            Self::Commit => (t!("app.settings.section.commit"), t!("app.settings.about.commit")),
            Self::Sync => (t!("app.settings.section.sync"), t!("app.settings.about.sync")),
            Self::Keyboard => (
                t!("app.settings.section.keyboard"),
                t!("app.settings.about.keyboard"),
            ),
            Self::Terminal => (
                t!("app.settings.group.terminal"),
                t!("app.settings.about.terminal"),
            ),
            Self::Ai => (t!("app.ai.title"), t!("app.settings.about.ai")),
            Self::Tools => (t!("app.settings.section.tools"), t!("app.settings.about.tools")),
        }
    }

    /// Name of the entry in the list of sections.
    pub fn id(self) -> &'static str {
        match self {
            Self::General => "settings-general",
            Self::Appearance => "settings-appearance",
            Self::Code => "settings-code",
            Self::History => "settings-history",
            Self::Commit => "settings-commit",
            Self::Sync => "settings-sync",
            Self::Keyboard => "settings-keyboard",
            Self::Terminal => "settings-terminal",
            Self::Ai => "settings-ai",
            Self::Tools => "settings-tools",
        }
    }

    fn icon(self) -> IconName {
        match self {
            Self::General => IconName::Settings2,
            Self::Appearance => IconName::Palette,
            Self::Code => IconName::CodeXml,
            Self::History => IconName::GitCommitHorizontal,
            Self::Commit => IconName::GitBranch,
            Self::Sync => IconName::RefreshCw,
            Self::Keyboard => IconName::Keyboard,
            Self::Ai => IconName::Sparkles,
            Self::Terminal => IconName::SquareTerminal,
            Self::Tools => IconName::ExternalLink,
        }
    }
}

struct SettingsForm {
    section: Section,
    query: Entity<InputState>,
    installed: Entity<Installed>,
    shells: Entity<Shells>,
    git: Entity<GitSettings>,
    repository: Entity<RepositorySettings>,
    preview: Entity<Preview>,
    /// How much of the desktop shows, in percent.
    transparency: Entity<SliderState>,
    /// The fill of the chosen entry.
    mark: Mark,
    scroll: ScrollHandle,
    /// Scrolls the list of sections, where it does not fit with large text in a low window.
    sections: ScrollHandle,
    /// The entries of the list, in the order of `Section::ALL`.
    entries: [FocusHandle; Section::ALL.len()],
}

/// Opens the settings at one section.
pub fn open(section: Section, window: &mut Window, cx: &mut App) {
    let form = cx.new(|cx| SettingsForm::new(section, window, cx));
    let shown = form.clone();
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(58.).to_pixels(window.rem_size()))
            .margin_top(window.viewport_size().height * 0.07)
            // The list of sections reaches to the edges
            .p_0()
            .child(shown.clone())
    });
    // The dialog takes the keyboard when it opens; the arrow keys are to work without a click first
    window.defer(cx, move |window, cx| {
        let entry = form.read(cx).entries[section as usize].clone();
        entry.focus(window, cx);
    });
}

impl SettingsForm {
    fn new(section: Section, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder(t!("app.settings.search")));
        cx.subscribe(&query, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.scroll_up();
                cx.notify();
            }
        })
        .detach();
        let percent = settings(cx).desktop.transparency;
        let transparency = cx.new(|_| {
            SliderState::new()
                .min(0.)
                .max(100.)
                .step(1.)
                .default_value(percent)
        });
        cx.subscribe(&transparency, |_, _, event: &SliderEvent, cx| {
            if let SliderEvent::Change(value) = event {
                let percent = value.end();
                update_settings(cx, |settings| settings.desktop.transparency = percent);
            }
        })
        .detach();
        cx.observe_global_in::<AppSettings>(window, |this, window, cx| {
            // Going back to the defaults changes it as well
            let percent = settings(cx).desktop.transparency;
            if this.transparency.read(cx).value().end() != percent {
                this.transparency
                    .update(cx, |slider, cx| slider.set_value(percent, window, cx));
            }
            cx.notify();
        })
        .detach();
        let installed = cx.new(Installed::new);
        let shells = cx.new(Shells::new);
        let git = cx.new(GitSettings::new);
        let repository = cx.new(|cx| RepositorySettings::new(window, cx));
        // The installed programs and what Git says arrive later
        cx.observe(&installed, |_, _, cx| cx.notify()).detach();
        cx.observe(&shells, |_, _, cx| cx.notify()).detach();
        cx.observe(&git, |_, _, cx| cx.notify()).detach();
        cx.observe(&repository, |_, _, cx| cx.notify()).detach();
        let sections = ScrollHandle::new();
        sections.scroll_to_item(section as usize + 1);
        Self {
            section,
            query,
            installed,
            shells,
            git,
            repository,
            preview: cx.new(Preview::new),
            transparency,
            mark: Mark::default(),
            scroll: ScrollHandle::new(),
            sections,
            entries: Section::ALL.map(|_| cx.focus_handle()),
        }
    }

    fn scroll_up(&self) {
        self.scroll.set_offset(gpui_kit::Point::default());
    }

    fn show(&mut self, section: Section, window: &mut Window, cx: &mut Context<Self>) {
        self.section = section;
        // The fill behind the chosen one is the first child
        self.sections.scroll_to_item(section as usize + 1);
        self.query.update(cx, |query, cx| query.set_value("", window, cx));
        self.scroll_up();
        cx.notify();
    }

    /// The keys of a list, on one of the entries.
    fn press(&mut self, from: Section, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let end = list_end(&event.keystroke, settings(cx));
        if end.is_none() && event.keystroke.modifiers.modified() {
            return;
        }
        let (at, last) = (from as usize, Section::ALL.len() - 1);
        let next = match event.keystroke.key.as_str() {
            _ if end == Some(true) => last,
            _ if end == Some(false) => 0,
            "down" => (at + 1).min(last),
            "up" => at.saturating_sub(1),
            _ => return,
        };
        cx.stop_propagation();
        if next != at {
            self.entries[next].focus(window, cx);
            self.show(Section::ALL[next], window, cx);
        }
    }

    /// Goes back to the defaults of the section on show, and offers to take that back.
    fn reset(&self, window: &mut Window, cx: &mut Context<Self>) {
        let (section, before) = (self.section, settings(cx).clone());
        update_settings(cx, |settings| {
            pages::copy(section, &Settings::default(), settings)
        });
        struct ResetNotice;
        window.push_notification(
            Notification::info(t!("app.settings.reset_done", name = section.texts().0))
                .id::<ResetNotice>()
                .action(move |_, _, cx| {
                    let before = before.clone();
                    Button::new("undo-reset")
                        .small()
                        .label(t!("app.common.undo"))
                        .on_click(cx.listener(move |notice, _, window, cx| {
                            update_settings(cx, |settings| pages::copy(section, &before, settings));
                            notice.dismiss(window, cx);
                        }))
                }),
            cx,
        );
    }

    fn render_entry(&self, section: Section, selected: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let title = SharedString::from(section.texts().0);
        h_flex()
            .id(section.id())
            .test_support()
            .role(gpui_kit::Role::Tab)
            .aria_label(title.clone())
            .aria_selected(selected)
            .track_focus(&self.entries[section as usize])
            .tab_index(0)
            .relative()
            .flex_none()
            .h(rems(2.))
            .w_full()
            .px_2p5()
            .gap_2p5()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.transparent)
            .focus_visible(|this| this.border_color(theme.ring))
            .text_sm()
            .when(selected, |this| {
                this.child(self.mark.spot(section as usize))
                    .text_color(theme.sidebar_accent_foreground)
                    .font_medium()
            })
            .when(!selected, |this| {
                this.child(Wash::new(theme.sidebar_accent.opacity(0.5), theme.radius))
            })
            .child(Icon::new(section.icon()).small().text_color(if selected {
                theme.primary
            } else {
                theme.muted_foreground
            }))
            .child(div().flex_1().min_w_0().truncate().child(title))
            .on_key_down(cx.listener(move |this, event, window, cx| this.press(section, event, window, cx)))
            .on_click(cx.listener(move |this, _, window, cx| this.show(section, window, cx)))
            .into_any_element()
    }

    fn render_header(
        &self,
        title: String,
        about: String,
        resets: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        h_flex()
            .flex_none()
            .items_start()
            .gap_4()
            .pl_6()
            // Clear of the button that closes the dialog
            .pr_12()
            .pt_5()
            .pb_4()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(div().text_lg().font_semibold().child(title))
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(about),
                    ),
            )
            .when(resets, |this| {
                this.child(
                    Button::new("reset-section")
                        .small()
                        .ghost()
                        .icon(Icon::new(IconName::RotateCcw))
                        .label(t!("app.settings.reset"))
                        .on_click(cx.listener(|this, _, window, cx| this.reset(window, cx))),
                )
            })
            .into_any_element()
    }

    /// Everything that contains the words, under the names of the sections.
    fn render_found(&self, words: &[String], current: &Settings, cx: &App) -> Vec<AnyElement> {
        let mut found = Vec::new();
        for section in Section::ALL {
            let (title, _) = section.texts();
            let groups = self.groups(section, current, cx).into_iter();
            let groups: Vec<Group> = groups.filter_map(|group| group.matching(words, &title)).collect();
            if groups.is_empty() {
                continue;
            }
            found.push(
                h_flex()
                    .gap_2()
                    .text_sm()
                    .font_semibold()
                    .child(
                        Icon::new(section.icon())
                            .small()
                            .text_color(cx.theme().muted_foreground),
                    )
                    .child(title)
                    .into_any_element(),
            );
            found.extend(
                groups
                    .into_iter()
                    .map(|group| group.render(cx).into_any_element()),
            );
        }
        found
    }
}

impl Render for SettingsForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let current = settings(cx).clone();
        let query = self.query.read(cx).value().to_lowercase();
        let words: Vec<String> = query.split_whitespace().map(str::to_owned).collect();
        let searching = !words.is_empty();
        let (title, about, body) = if searching {
            let found = self.render_found(&words, &current, cx);
            let about = if found.is_empty() {
                t!("app.settings.nothing_found")
            } else {
                t!("app.settings.found")
            };
            (t!("app.settings.results"), about, found)
        } else {
            let (title, about) = self.section.texts();
            let groups = self.groups(self.section, &current, cx).into_iter();
            let preview = (self.section == Section::Code).then(|| self.preview.clone().into_any_element());
            let groups = groups.map(|group| group.render(cx).into_any_element());
            (title, about, preview.into_iter().chain(groups).collect())
        };
        let resets = !searching && {
            let mut usual = current.clone();
            pages::copy(self.section, &Settings::default(), &mut usual);
            usual != current
        };
        // The same for every section, so the dialog does not jump when another one is chosen
        let height = (window.viewport_size().height * 0.84).min(rems(44.).to_pixels(window.rem_size()));
        let entries: Vec<AnyElement> = Section::ALL
            .into_iter()
            .map(|section| self.render_entry(section, !searching && self.section == section, cx))
            .collect();
        let header = self.render_header(title, about, resets, cx);
        let theme = cx.theme();
        h_flex()
            .id("settings")
            .test_support()
            .role(gpui_kit::Role::Group)
            .aria_label(t!("app.command.settings"))
            .items_stretch()
            .h(height)
            .child(
                v_flex()
                    .flex_none()
                    .w(rems(13.))
                    .p_3()
                    .gap_3()
                    .rounded_l(theme.radius_lg)
                    .bg(theme.sidebar)
                    .border_r_1()
                    .border_color(theme.sidebar_border)
                    .child(
                        Input::new(&self.query)
                            .id("settings-search")
                            .small()
                            .cleanable(true)
                            .prefix(
                                Icon::new(IconName::Search)
                                    .small()
                                    .text_color(theme.muted_foreground),
                            ),
                    )
                    .child(
                        v_flex()
                            .id("settings-sections")
                            .role(gpui_kit::Role::TabList)
                            .aria_label(t!("app.settings.sections"))
                            .test_support()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.sections)
                            .gap_0p5()
                            .child(self.mark.layer(Look {
                                fill: theme.sidebar_accent,
                                border: None,
                                shadows: Vec::new(),
                                radius: theme.radius,
                            }))
                            .children(entries),
                    ),
            )
            .child(
                v_flex().flex_1().min_w_0().child(header).child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .child(
                            div()
                                .id("settings-page")
                                .test_support()
                                .size_full()
                                .track_scroll(&self.scroll)
                                .overflow_y_scroll()
                                .child(v_flex().px_6().pb_6().gap_5().children(body)),
                        )
                        .vertical_scrollbar(&self.scroll),
                ),
            )
    }
}
