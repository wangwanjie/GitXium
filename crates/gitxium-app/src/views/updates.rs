//! The dialog and the notices about newer versions of GitXium. The work is done in `crate::updates`.
//!
//! The dialog follows Sparkle, which people know from other applications: what is new comes before the decision, and a
//! version can be put off or skipped.

use std::{
    cell::Cell,
    rc::Rc,
    sync::{Arc, LazyLock},
};

use gitxium_core::{
    ErrorCode, GitError,
    update::{self, Note, Release},
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, DragMoveEvent, Empty, Entity, FontWeight, Image, ImageFormat,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, ParentElement as _, Pixels, Point,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window, canvas,
    component::{
        ActiveTheme as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        notification::Notification,
        progress::Progress,
        scroll::ScrollableElement as _,
        spinner::Spinner,
        text::{TextView, TextViewStyle},
        v_flex,
    },
    div, img,
    prelude::FluentBuilder as _,
    px, rems,
};

use crate::{
    closing::{self, What},
    desktop::Updates,
    format,
    settings::{settings, update_settings},
    updates::{Stage, Updater, is_skipped, updater},
    windows,
};

const CURRENT: &str = env!("CARGO_PKG_VERSION");
const RELEASES: &str = "https://github.com/wangwanjie/GitXium/releases";

/// So that what the version in use brought can be read without a connection.
const CHANGELOG: &str = include_str!("../../../../CHANGELOG.md");

pub static ICON: LazyLock<Arc<Image>> = LazyLock::new(|| {
    let png = include_bytes!("../../../../assets/icon/png/256.png");
    Arc::new(Image::from_bytes(ImageFormat::Png, png.to_vec()))
});

/// Around the content of the dialog, in rems. The edges that can be dragged lie in it.
const PADDING: f32 = 1.;

/// How much of an edge can be grabbed.
const GRIP: Pixels = px(8.);

/// An edge or a corner by which the dialog is made larger or smaller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Edge {
    Left,
    Right,
    Bottom,
    BottomLeft,
    BottomRight,
}

impl Edge {
    fn name(self) -> &'static str {
        match self {
            Self::Left => "update-edge-left",
            Self::Right => "update-edge-right",
            Self::Bottom => "update-edge-bottom",
            Self::BottomLeft => "update-corner-left",
            Self::BottomRight => "update-corner-right",
        }
    }

    /// Which way the width grows with the pointer: 0 when this edge leaves it alone.
    fn across(self) -> f32 {
        match self {
            Self::Left | Self::BottomLeft => -1.,
            Self::Right | Self::BottomRight => 1.,
            Self::Bottom => 0.,
        }
    }

    fn is_low(self) -> bool {
        matches!(self, Self::Bottom | Self::BottomLeft | Self::BottomRight)
    }
}

/// How things were when an edge was grabbed.
struct Grab {
    from: Point<Pixels>,
    width: Pixels,
    height: Pixels,
}

/// The dialog is as wide as the user left it, as far as the window has room for it.
fn width(window: &Window, cx: &App) -> Pixels {
    let chosen = settings(cx).desktop.updates_width.map(px);
    let usual = rems(36.).to_pixels(window.rem_size());
    fit_width(chosen.unwrap_or(usual), window)
}

fn fit_width(width: Pixels, window: &Window) -> Pixels {
    let rem = window.rem_size();
    let least = rems(30.).to_pixels(rem);
    let most = window.viewport_size().width - rems(2.).to_pixels(rem);
    width.clamp(least, most.max(least))
}

/// In a low window the notes give way, so that the buttons below them stay in view.
fn fit_height(height: Pixels, window: &Window) -> Pixels {
    let rem = window.rem_size();
    let least = rems(6.).to_pixels(rem);
    // The dialog starts a tenth of the window below its top, and the rest of it takes the other part
    let most = window.viewport_size().height * 0.9 - rems(AROUND_NOTES).to_pixels(rem);
    height.clamp(least, most.max(least))
}

/// Room for everything in the dialog except the notes, in rems.
const AROUND_NOTES: f32 = 21.;

pub struct UpdateView {
    updater: Entity<Updater>,
    /// Whether this installation can update itself, which decides about offering to do so.
    able: bool,
    /// What the version in use brought.
    own: Option<News>,
    /// What the version on offer brings.
    offered: Option<(Release, Option<News>)>,
    grab: Option<Grab>,
    /// Height of the notes in the last frame, as short ones take less than they may.
    notes_height: Rc<Cell<Pixels>>,
}

/// Notes about one or more versions, ready to be shown.
#[derive(Clone)]
struct News {
    title: SharedString,
    markdown: SharedString,
}

impl News {
    fn new(notes: &[Note]) -> Option<Self> {
        let dated = |note: &Note| match &note.date {
            Some(date) => format!("{} · {date}", note.version),
            None => note.version.to_string(),
        };
        let (title, markdown) = match notes {
            [] => return None,
            [note] => (t!("update.news", version = note.version), note.text.clone()),
            [newest, ..] => {
                let sections = notes
                    .iter()
                    .map(|note| format!("## {}\n\n{}", dated(note), note.text));
                (
                    t!("update.news_since", version = newest.version, current = CURRENT),
                    sections.collect::<Vec<_>>().join("\n\n"),
                )
            }
        };
        Some(Self {
            title: title.into(),
            markdown: markdown.into(),
        })
    }
}

/// Opens the dialog and looks for a newer version, unless one is on its way already.
pub fn open(window: &mut Window, cx: &mut App) {
    let updater = updater(cx);
    let own = CURRENT.parse().ok();
    let own = own.and_then(|version| update::note_in(CHANGELOG, &version));
    let view = cx.new(|cx: &mut Context<UpdateView>| {
        cx.observe(&updater, |this, _, cx| {
            this.take_offer(cx);
            cx.notify();
        })
        .detach();
        let mut view = UpdateView {
            updater: updater.clone(),
            able: updater.read(cx).is_able(),
            own: own.and_then(|note| News::new(&[note])),
            offered: None,
            grab: None,
            notes_height: Rc::default(),
        };
        view.take_offer(cx);
        view
    });
    updater.update(cx, |updater, cx| {
        updater.dialog = Some(view.downgrade());
        updater.check(true, cx);
    });
    window.open_dialog(cx, move |dialog, window, cx| {
        dialog
            .entrance(crate::motion::DIALOG)
            .w(width(window, cx))
            // The view has it instead, as whatever is outside of the view is cut off, and its lower edge can be dragged
            .pb_0()
            .title(t!("update.title"))
            .child(view.clone())
    });
}

/// Tells about an update in the front window, with the next step one click away.
pub fn notify(stage: &Stage, cx: &mut App) {
    let front = cx.active_window().map(|window| window.window_id());
    let front = front.or_else(|| windows::all(cx).last().map(windows::OpenWindow::id));
    let Some(front) = front else {
        return;
    };
    let text = describe(stage);
    let (ready, failed) = (
        matches!(stage, Stage::Ready(..)),
        matches!(stage, Stage::Failed(..)),
    );
    windows::later(front, cx, move |_, window, cx| {
        struct NewVersion;
        let notice = if failed {
            Notification::error(text)
        } else {
            Notification::info(text)
        };
        // One click updates, but nobody has to agree without knowing to what
        let notice = notice.when(ready, |notice| {
            notice.content(|_, _, cx| {
                let news = Button::new("notice-news")
                    .small()
                    .link()
                    .label(t!("update.whats_new"));
                h_flex()
                    .child(news.on_click(cx.listener(|notice, _, window, cx| {
                        notice.dismiss(window, cx);
                        window.defer(cx, open);
                    })))
                    .into_any_element()
            })
        });
        let notice = notice.id::<NewVersion>().autohide(false).action(move |_, _, cx| {
            let button = if ready {
                Button::new("notice-update").label(t!("update.restart_and_install"))
            } else {
                Button::new("notice-update").label(t!("update.view"))
            };
            button.small().on_click(cx.listener(move |notice, _, window, cx| {
                notice.dismiss(window, cx);
                if ready {
                    closing::request(What::Update, cx);
                } else {
                    window.defer(cx, open);
                }
            }))
        });
        window.push_notification(notice, cx);
    });
}

fn describe(stage: &Stage) -> String {
    match stage {
        Stage::Idle => t!("update.idle"),
        Stage::Checking => t!("update.checking"),
        Stage::Current => t!("update.current"),
        Stage::Available(release) => t!("update.available", version = release.version),
        Stage::Downloading(release) => t!("update.downloading", version = release.version),
        Stage::Ready(release, _) => t!("update.ready", version = release.version),
        Stage::Installing(release) => t!("update.installing", version = release.version),
        Stage::Installed(release, _) => t!("update.installed", version = release.version),
        Stage::Failed(error, _) => explain(error),
    }
}

/// The first line of the dialog.
fn headline(stage: &Stage) -> String {
    match stage {
        Stage::Idle => t!("update.idle"),
        Stage::Checking => t!("update.checking"),
        Stage::Current => t!("update.headline.current"),
        Stage::Available(release) => t!("update.headline.available", version = release.version),
        Stage::Downloading(release) => t!("update.headline.downloading", version = release.version),
        Stage::Ready(release, _) => t!("update.headline.ready", version = release.version),
        Stage::Installing(release) => t!("update.headline.installing", version = release.version),
        Stage::Installed(release, _) => t!("update.headline.installed", version = release.version),
        Stage::Failed(_, None) => t!("update.headline.check_failed"),
        Stage::Failed(_, Some(_)) => t!("update.headline.failed"),
    }
}

/// What it means for the user.
fn explanation(stage: &Stage) -> String {
    match stage {
        Stage::Idle | Stage::Checking => t!("update.body.version", current = CURRENT),
        Stage::Current => t!("update.body.current", current = CURRENT),
        Stage::Available(release) if release.package.is_none() => {
            format!(
                "{} {}",
                t!("update.body.version", current = CURRENT),
                t!("update.manual")
            )
        }
        Stage::Available(_) => t!("update.body.available", current = CURRENT),
        Stage::Downloading(_) => t!("update.body.downloading"),
        Stage::Ready(..) => t!("update.body.ready", current = CURRENT),
        Stage::Installing(_) => t!("update.body.installing"),
        Stage::Installed(..) => t!("update.body.installed"),
        Stage::Failed(error, _) => explain(error),
    }
}

/// When releases were last looked at, if ever.
pub fn last_checked(cx: &App) -> Option<String> {
    let checked = settings(cx).desktop.updates_checked?;
    Some(t!("update.last_checked", time = format::relative(checked)))
}

/// The general texts for errors speak of Git, which has no part in this.
fn explain(error: &GitError) -> String {
    match error.code {
        ErrorCode::Network => format!("{} {}", format::error_title(error), format::error_hint(error)),
        ErrorCode::NotFound => t!("update.error.no_information"),
        ErrorCode::InvalidArgument => t!("update.error.untrusted"),
        ErrorCode::NotPermitted => t!("update.error.not_permitted"),
        ErrorCode::Cancelled => t!("update.error.declined"),
        _ => t!("update.error.failed"),
    }
}

impl UpdateView {
    /// Prepares the notes once per release, as a running download draws the dialog several times a second.
    fn take_offer(&mut self, cx: &App) {
        let release = self.updater.read(cx).stage.release();
        if release != self.offered.as_ref().map(|(release, _)| release) {
            self.offered = release.map(|release| (release.clone(), News::new(&release.notes)));
        }
    }

    /// Date and size of what is on offer, or when GitXium last looked for it.
    fn facts(&self, stage: &Stage, cx: &App) -> Option<String> {
        let release = match stage {
            Stage::Available(release) | Stage::Ready(release, _) => release,
            Stage::Idle | Stage::Current | Stage::Failed(_, None) => return last_checked(cx),
            _ => return None,
        };
        let newest = release
            .notes
            .first()
            .filter(|note| note.version == release.version);
        let date = newest.and_then(|note| note.date.as_ref());
        let facts = [
            date.map(|date| t!("update.released", date = date)),
            release
                .package
                .as_ref()
                .map(|package| format::bytes(package.size)),
            is_skipped(release, cx).then(|| t!("update.skipped")),
        ];
        let facts: Vec<String> = facts.into_iter().flatten().collect();
        (!facts.is_empty()).then(|| facts.join(" · "))
    }

    fn header(&self, stage: &Stage, cx: &App) -> impl IntoElement + use<> {
        let muted = cx.theme().muted_foreground;
        let busy = matches!(stage, Stage::Checking | Stage::Installing(_));
        let details = match stage {
            Stage::Failed(error, _) => Some(error.message.clone()),
            _ => self.facts(stage, cx),
        };
        h_flex()
            .items_start()
            .gap_4()
            .child(img(ICON.clone()).size(rems(4.)).flex_none())
            .child(
                v_flex()
                    .id("update-state")
                    .test_support()
                    .aria_label(describe(stage))
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(headline(stage))
                            .when(busy, |this| this.child(Spinner::new().small())),
                    )
                    .child(explanation(stage))
                    .children(details.map(|details| div().text_xs().text_color(muted).child(details))),
            )
    }

    fn progress(&self, release: &Release, cx: &App) -> impl IntoElement + use<> {
        let received = self.updater.read(cx).received();
        let size = release.package.as_ref().map_or(0, |package| package.size);
        let part = (received as f64 / size.max(1) as f64) as f32;
        let label = t!("update.downloading", version = release.version);
        v_flex()
            .gap_1()
            .child(
                Progress::new("update-progress")
                    .value(part * 100.)
                    .accessibility_label(label),
            )
            .child(div().text_xs().text_color(cx.theme().muted_foreground).child(t!(
                "update.progress",
                received = format::bytes(received),
                size = format::bytes(size)
            )))
    }

    /// What is new, in the version on offer or else in the one in use.
    fn news(&self, stage: &Stage, window: &Window, cx: &App) -> Option<AnyElement> {
        let (news, page) = match (stage, &self.offered) {
            (Stage::Failed(..), _) => return None,
            (_, Some((release, news))) => (news.clone(), release.page.clone()),
            (Stage::Current, None) => (self.own.clone(), format!("{RELEASES}/tag/v{CURRENT}")),
            _ => return None,
        };
        let theme = cx.theme();
        let chosen = settings(cx).desktop.updates_height.map(px);
        let usual = rems(18.).to_pixels(window.rem_size());
        let height = fit_height(chosen.unwrap_or(usual), window);
        let measured = self.notes_height.clone();
        let title = news
            .as_ref()
            .map_or_else(|| t!("update.whats_new").into(), |news| news.title.clone());
        let text = match news {
            Some(news) => TextView::markdown("update-notes-text", news.markdown)
                .style(TextViewStyle {
                    paragraph_gap: rems(0.5),
                    ..TextViewStyle::default()
                })
                .selectable(true)
                // The notes are signed, but nothing except web pages belongs in them
                .on_link_click(|url, _, _, cx| {
                    if url.starts_with("https://") {
                        cx.open_url(url);
                    }
                })
                .into_any_element(),
            None => div()
                .text_color(theme.muted_foreground)
                .child(t!("update.no_notes"))
                .into_any_element(),
        };
        let news = v_flex()
            .gap_2()
            .child(
                h_flex()
                    .justify_between()
                    .gap_2()
                    .child(div().font_weight(FontWeight::MEDIUM).child(title))
                    .child(
                        Button::new("update-news")
                            .link()
                            .small()
                            .label(t!("update.open_notes"))
                            .on_click(move |_, _, cx| cx.open_url(&page)),
                    ),
            )
            .child(
                div()
                    .id("update-notes")
                    .test_support()
                    .border_1()
                    .border_color(theme.border)
                    .rounded(theme.radius)
                    .child(
                        canvas(move |area, _, _| measured.set(area.size.height), |_, _, _, _| {})
                            .absolute()
                            .size_full(),
                    )
                    .child(
                        div()
                            .map(|this| match chosen {
                                Some(_) => this.h(height),
                                None => this.max_h(height),
                            })
                            .p_3()
                            .overflow_y_scrollbar()
                            .child(text),
                    ),
            );
        Some(news.into_any_element())
    }

    /// Whether newer versions are fetched without asking, which is also in the settings.
    fn automatic(&self, stage: &Stage, cx: &App) -> Option<impl IntoElement + use<>> {
        let applies = matches!(
            stage,
            Stage::Current | Stage::Available(_) | Stage::Downloading(_) | Stage::Ready(..)
        );
        (self.able && applies).then(|| {
            Checkbox::new("update-automatic")
                .label(t!("update.automatic"))
                .checked(settings(cx).desktop.updates == Updates::Download)
                .on_click(|checked: &bool, _, cx| {
                    let updates = if *checked {
                        Updates::Download
                    } else {
                        Updates::Notify
                    };
                    update_settings(cx, |settings| settings.desktop.updates = updates);
                })
        })
    }

    /// Skipping and putting off, for as long as there is something to decide.
    fn postponing(&self, stage: &Stage, cx: &App) -> Option<(Option<Button>, Button)> {
        let (Stage::Available(release) | Stage::Ready(release, _)) = stage else {
            return None;
        };
        let (skipping, waiting) = (self.updater.clone(), self.updater.clone());
        let skipped = is_skipped(release, cx);
        let skip = (!skipped).then(|| {
            Button::new("update-skip")
                .label(t!("update.skip"))
                .on_click(move |_, window, cx| {
                    skipping.update(cx, |updater, cx| updater.skip(cx));
                    window.close_dialog(cx);
                })
        });
        let later = Button::new("update-later").on_click(move |_, window, cx| {
            // Closing the dialog of a skipped version changes nothing about skipping it
            if !skipped {
                waiting.update(cx, |updater, cx| updater.remind_later(cx));
            }
            window.close_dialog(cx);
        });
        let label = if skipped {
            t!("app.common.close")
        } else {
            t!("update.later")
        };
        Some((skip, later.label(label)))
    }

    fn buttons(&self, stage: &Stage, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let check = |id: &'static str, label: String| {
            let updater = self.updater.clone();
            Button::new(id)
                .label(label)
                .on_click(move |_, _, cx| updater.update(cx, |updater, cx| updater.check(true, cx)))
        };
        let page = |release: Option<&Release>| {
            let page = release.map_or_else(|| format!("{RELEASES}/latest"), |release| release.page.clone());
            Button::new("update-page")
                .label(t!("update.open_page"))
                .on_click(move |_, _, cx| cx.open_url(&page))
        };
        let close_and = |id: &'static str, label: String, what: What| {
            Button::new(id)
                .primary()
                .label(label)
                .on_click(cx.listener(move |_, _, _, cx| closing::request(what.clone(), cx)))
        };
        let buttons = match stage {
            Stage::Checking | Stage::Installing(_) => Vec::new(),
            Stage::Idle | Stage::Current => vec![check("update-check", t!("update.check"))],
            Stage::Available(release) if release.package.is_none() => vec![page(Some(release)).primary()],
            Stage::Available(_) => {
                let updater = self.updater.clone();
                vec![
                    Button::new("update-download")
                        .primary()
                        .label(t!("update.download"))
                        .on_click(move |_, _, cx| updater.update(cx, |updater, cx| updater.download(cx))),
                ]
            }
            Stage::Downloading(_) => {
                let updater = self.updater.clone();
                vec![
                    Button::new("update-stop")
                        .label(t!("app.common.cancel"))
                        .on_click(move |_, _, cx| updater.update(cx, |updater, _| updater.stop())),
                ]
            }
            Stage::Ready(..) => vec![close_and(
                "update-install",
                t!("update.restart_and_install"),
                What::Update,
            )],
            Stage::Installed(_, path) => vec![close_and(
                "update-restart",
                t!("update.restart"),
                What::Restart(Some(path.clone())),
            )],
            Stage::Failed(_, release) => vec![
                page(release.as_ref()),
                check("update-check", t!("update.retry")).primary(),
            ],
        };
        buttons.into_iter().map(IntoElement::into_any_element).collect()
    }
}

impl UpdateView {
    /// An edge or a corner. Two clicks give the dialog its usual size again.
    fn edge(&self, edge: Edge, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let (lit, mark) = (theme.drag_border, theme.muted_foreground);
        let name = edge.name();
        let beside = rems(-PADDING);
        div()
            .id(name)
            .test_support()
            .group(name)
            .absolute()
            // Not the text or the scrollbar below it
            .occlude()
            .map(|this| match edge {
                Edge::Left | Edge::Right => {
                    this.top_0()
                        .bottom_0()
                        .w(GRIP)
                        .cursor_ew_resize()
                        .map(|this| match edge {
                            Edge::Left => this.left(beside),
                            _ => this.right(beside),
                        })
                }
                Edge::Bottom => this
                    .left(beside)
                    .right(beside)
                    .bottom_0()
                    .h(GRIP)
                    .cursor_ns_resize(),
                Edge::BottomLeft => this.left(beside).bottom_0().size(GRIP * 2.).cursor_nesw_resize(),
                Edge::BottomRight => this.right(beside).bottom_0().size(GRIP * 2.).cursor_nwse_resize(),
            })
            .map(|this| {
                let line = div().absolute().group_hover(name, move |this| this.bg(lit));
                match edge {
                    Edge::Left => this.child(line.left_0().top_0().h_full().w(px(2.))),
                    Edge::Right => this.child(line.right_0().top_0().h_full().w(px(2.))),
                    Edge::Bottom => this.child(line.left_0().bottom_0().w_full().h(px(2.))),
                    // Always there, so that one sees that the size can be changed
                    Edge::BottomRight => this.child(
                        div()
                            .absolute()
                            .right(px(5.))
                            .bottom(px(5.))
                            .size(px(7.))
                            .border_r_1()
                            .border_b_1()
                            .border_color(mark)
                            .group_hover(name, move |this| this.border_color(lit)),
                    ),
                    Edge::BottomLeft => this,
                }
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if event.click_count > 1 {
                        this.grab = None;
                        update_settings(cx, |settings| {
                            if edge.across() != 0. {
                                settings.desktop.updates_width = None;
                            }
                            if edge.is_low() {
                                settings.desktop.updates_height = None;
                            }
                        });
                        cx.notify();
                    } else {
                        this.grab = Some(Grab {
                            from: event.position,
                            width: width(window, cx),
                            height: this.notes_height.get(),
                        });
                    }
                }),
            )
            .on_drag(edge, |_, _, _, cx| cx.new(|_| Empty))
    }

    fn drag(&mut self, edge: Edge, to: Point<Pixels>, window: &Window, cx: &mut Context<Self>) {
        let Some(grab) = &self.grab else {
            return;
        };
        // The dialog stays in the middle, so that both sides move and the edge keeps up with the pointer
        let wider = (to.x - grab.from.x) * 2. * edge.across();
        let width = fit_width(grab.width + wider, window);
        let height = fit_height(grab.height + (to.y - grab.from.y), window);
        update_settings(cx, |settings| {
            if edge.across() != 0. {
                settings.desktop.updates_width = Some(width.into());
            }
            if edge.is_low() {
                settings.desktop.updates_height = Some(height.into());
            }
        });
        cx.notify();
    }
}

impl Render for UpdateView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let stage = self.updater.read(cx).stage.clone();
        let progress = match &stage {
            Stage::Downloading(release) => Some(self.progress(release, cx)),
            _ => None,
        };
        let (skip, later) = self.postponing(&stage, cx).unzip();
        let buttons = self.buttons(&stage, cx);
        let news = self.news(&stage, window, cx);
        // Without notes nothing in the dialog could make use of more height
        let edges: &[Edge] = if news.is_some() {
            &[
                Edge::Left,
                Edge::Right,
                Edge::Bottom,
                Edge::BottomLeft,
                Edge::BottomRight,
            ]
        } else {
            &[Edge::Left, Edge::Right]
        };
        let edges: Vec<_> = edges.iter().map(|edge| self.edge(*edge, cx)).collect();
        v_flex()
            .id("updates")
            .test_support()
            .relative()
            .pb(rems(PADDING))
            .gap_4()
            .text_sm()
            .on_drag_move(cx.listener(|this, event: &DragMoveEvent<Edge>, window, cx| {
                let edge = *event.drag(cx);
                this.drag(edge, event.event.position, window, cx);
            }))
            .child(self.header(&stage, cx))
            .children(progress)
            .children(news)
            .children(self.automatic(&stage, cx))
            .child(
                h_flex()
                    .justify_between()
                    .gap_2()
                    .child(div().children(skip.flatten()))
                    .child(h_flex().gap_2().children(later).children(buttons)),
            )
            .children(edges)
    }
}
