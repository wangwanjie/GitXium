//! The content of one file: text with line numbers, images, and an explanation for everything else.

use std::{io::Cursor, sync::Arc};

use gitxium_core::{
    ErrorCode, GitError, Result,
    content::{Body, ContentSource, FileContent, MAX_LIMIT, TEXT_LIMIT, is_missing_object},
    model::DiffSource,
    runner::Cancel,
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, ListHorizontalSizingBehavior, ParentElement as _, Render, RenderImage, ScrollHandle,
    ScrollStrategy, SharedString, StatefulInteractiveElement as _, Styled as _, StyledImage as _,
    Subscription, TestSupportExt as _, UniformListScrollHandle, Window,
    component::{
        ActiveTheme as _, Sizable as _, WindowExt as _, button::Button, h_flex, notification::Notification,
        scroll::Scrollbar, v_flex,
    },
    div, img,
    prelude::FluentBuilder as _,
    px, rems, uniform_list,
};
use image::{DynamicImage, ImageDecoder as _, ImageReader, Limits};

use super::{
    common,
    find::{self, FindBar, FindEvent, Finder},
    markdown,
};
use crate::{
    actions::{perform, registry, target::Object},
    commands::submodule_target,
    format,
    icons::IconName,
    settings::settings,
    state::{Load, RepoState, repo::SLOW_AFTER},
};

/// How much more each "load more" reads.
const MORE: u64 = 8;
/// Characters shown of one line; laying out a minified file would stall every frame.
const MAX_COLUMNS: usize = 2_000;
/// Larger images are not decoded: a tiny file can unpack to gigabytes.
const MAX_PIXELS: u64 = 64_000_000;
/// Larger images are scaled down before they go to the graphics card.
const MAX_SIDE: u32 = 4_096;

/// Longer Markdown files are only shown as they were typed.
const MAX_FORMATTED: usize = 300_000;

/// Which file to show.
#[derive(Debug, Clone, PartialEq)]
pub enum ContentRequest {
    /// A file as it is in one place.
    At { source: ContentSource, path: String },
    /// What a change leaves behind, or the version before it if the change deletes the file.
    Change {
        source: DiffSource,
        path: String,
        old_path: Option<String>,
    },
    /// The version before a change.
    Before {
        source: DiffSource,
        path: String,
        old_path: Option<String>,
    },
}

impl ContentRequest {
    fn path(&self) -> &str {
        match self {
            Self::At { path, .. } | Self::Change { path, .. } | Self::Before { path, .. } => path,
        }
    }
}

enum Display {
    Text(TextLines),
    /// With its size in pixels before scaling it down.
    Image(Arc<RenderImage>, u32, u32),
    BrokenImage,
    /// Explained in words.
    Other,
}

/// Text with the start of each line, so that even very large files are cheap to scroll.
struct TextLines {
    text: String,
    starts: Vec<u32>,
    /// Longest line, which decides how far the list scrolls sideways.
    widest: usize,
    /// Some lines are too long to be shown whole.
    cut: bool,
}

impl TextLines {
    fn new(text: String) -> Self {
        let mut starts = Vec::new();
        let (mut widest, mut longest, mut start) = (0, 0, 0);
        for line in text.split_inclusive('\n') {
            if line.len() > longest {
                (widest, longest) = (starts.len(), line.len());
            }
            starts.push(start);
            start += line.len() as u32;
        }
        // Counting bytes instead of characters only errs on the side of the notice
        let cut = longest > MAX_COLUMNS;
        Self {
            text,
            starts,
            widest,
            cut,
        }
    }

    fn len(&self) -> usize {
        self.starts.len()
    }

    fn raw(&self, ix: usize) -> &str {
        let start = self.starts[ix] as usize;
        let end = self
            .starts
            .get(ix + 1)
            .map_or(self.text.len(), |end| *end as usize);
        self.text[start..end].trim_end_matches(['\n', '\r'])
    }

    fn line(&self, ix: usize) -> SharedString {
        let line = self.raw(ix);
        let mut shown = String::with_capacity(line.len().min(MAX_COLUMNS));
        for (column, character) in line.chars().enumerate() {
            if column == MAX_COLUMNS {
                shown.push('…');
                break;
            }
            match character {
                '\t' => shown.push_str("    "),
                // Visible instead of silently missing: the block of control pictures
                '\0'..='\u{1f}' => {
                    shown.push(char::from_u32(0x2400 + character as u32).unwrap_or(character));
                }
                _ => shown.push(character),
            }
        }
        shown.into()
    }
}

pub struct Shown {
    deleted: bool,
    /// The text and the bytes of images have moved to `display`.
    content: FileContent,
    display: Display,
}

impl Shown {
    fn new(deleted: bool, mut content: FileContent) -> Self {
        let display = match &mut content.body {
            Body::Text { text, .. } => Display::Text(TextLines::new(std::mem::take(text))),
            Body::Image { data, .. } if !data.is_empty() => match decode(&std::mem::take(data)) {
                Some((image, width, height)) => Display::Image(image, width, height),
                None => Display::BrokenImage,
            },
            _ => Display::Other,
        };
        Self {
            deleted,
            content,
            display,
        }
    }
}

/// The first frame, upright and in the byte order GPUI draws.
pub fn decode(data: &[u8]) -> Option<(Arc<RenderImage>, u32, u32)> {
    let mut reader = ImageReader::new(Cursor::new(data)).with_guessed_format().ok()?;
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_PIXELS * 8);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return None;
    }
    let orientation = decoder.orientation().ok();
    let mut image = DynamicImage::from_decoder(decoder).ok()?;
    if let Some(orientation) = orientation {
        image.apply_orientation(orientation);
    }
    let (width, height) = (image.width(), image.height());
    if width.max(height) > MAX_SIDE {
        image = image.thumbnail(MAX_SIDE, MAX_SIDE);
    }
    let mut pixels = image.into_rgba8();
    for pixel in pixels.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    let frame = image::Frame::new(pixels);
    Some((Arc::new(RenderImage::new(vec![frame])), width, height))
}

pub struct ContentPane {
    repo: Entity<RepoState>,
    request: Option<ContentRequest>,
    content: Load<Option<Arc<Shown>>>,
    limit: u64,
    cancel: Cancel,
    scroll: UniformListScrollHandle,
    find: Finder,
    /// The line of the match on show.
    found: Option<usize>,
    /// Lines selected with the mouse, from where it started to where it was extended.
    picked: Option<(usize, usize)>,
    /// Markdown as it was typed instead of formatted.
    source: bool,
    /// Of the formatted text.
    page_scroll: ScrollHandle,
    _release: Subscription,
}

impl ContentPane {
    pub fn new(repo: Entity<RepoState>, cx: &mut Context<Self>) -> Self {
        Self {
            repo,
            request: None,
            content: Load::default(),
            limit: TEXT_LIMIT,
            cancel: Cancel::new(),
            scroll: UniformListScrollHandle::new(),
            find: None,
            found: None,
            picked: None,
            source: false,
            page_scroll: ScrollHandle::new(),
            _release: cx.on_release(|this, cx| {
                this.cancel.cancel();
                this.drop_image(cx);
            }),
        }
    }

    /// Shows another file, or nothing. Whatever was on screen disappears at once.
    pub fn show(&mut self, request: Option<ContentRequest>, cx: &mut Context<Self>) {
        if self.request == request {
            return;
        }
        self.cancel.cancel();
        self.drop_image(cx);
        self.content.clear();
        self.request = request;
        self.limit = TEXT_LIMIT;
        self.found = None;
        self.picked = None;
        self.source = false;
        self.page_scroll.set_offset(gpui_kit::Point::default());
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.load(cx);
        cx.notify();
    }

    /// Reads the same file again, keeping the scroll position.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.load(cx);
    }

    fn shown(&self) -> Option<&Arc<Shown>> {
        self.content.value.as_ref()?.as_ref()
    }

    /// A click selects a line, or lets go of it; with Shift it extends the selection.
    fn pick(&mut self, ix: usize, extend: bool, cx: &mut Context<Self>) {
        self.picked = match self.picked {
            Some((from, _)) if extend => Some((from, ix)),
            Some(picked) if picked == (ix, ix) => None,
            _ => Some((ix, ix)),
        };
        cx.notify();
    }

    /// Where the content on screen really comes from.
    pub fn source(&self) -> Option<&ContentSource> {
        Some(&self.shown()?.content.source)
    }

    pub fn is_image(&self) -> bool {
        self.shown()
            .is_some_and(|shown| matches!(shown.content.body, Body::Image { .. }))
    }

    /// What scrolls the text the way it is shown.
    fn shown_scroll(&self) -> ScrollHandle {
        let formatted = !self.source && self.shown().is_some_and(|shown| Self::can_format(shown));
        if formatted {
            self.page_scroll.clone()
        } else {
            self.scroll.0.borrow().base_handle.clone()
        }
    }

    /// Shows the start of the text, or the end of what has been read.
    pub fn scroll_to_end(&self, last: bool, cx: &mut Context<Self>) {
        let handle = self.shown_scroll();
        let mut offset = handle.offset();
        offset.y = if last { -handle.max_offset().y } else { px(0.) };
        handle.set_offset(offset);
        cx.notify();
    }

    /// Moves the text by about a screenful.
    pub fn page(&self, forward: bool, window: &Window, cx: &mut Context<Self>) {
        let handle = self.shown_scroll();
        let step = handle.bounds().size.height - rems(1.35).to_pixels(window.rem_size());
        let mut offset = handle.offset();
        offset.y = if forward {
            (offset.y - step).max(-handle.max_offset().y)
        } else {
            (offset.y + step).min(px(0.))
        };
        handle.set_offset(offset);
        cx.notify();
    }

    /// Frees the graphics memory, which would otherwise be kept for the lifetime of the window.
    fn drop_image(&self, cx: &mut App) {
        if let Some(shown) = self.shown()
            && let Display::Image(image, ..) = &shown.display
        {
            cx.drop_image(image.clone(), None);
        }
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(request) = self.request.clone() else {
            return;
        };
        self.cancel.cancel();
        self.cancel = Cancel::new();
        let generation = self.content.begin();
        let (repo, cancel, limit) = (self.repo.read(cx).repo.clone(), self.cancel.clone(), self.limit);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let (deleted, content) = read(&repo, &request, limit, &cancel)?;
                    Ok(content.map(|content| Arc::new(Shown::new(deleted, content))))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let before = this.shown().cloned();
                if !this.content.finish(generation, result) {
                    return;
                }
                // An error must not be hidden behind what the file looked like before
                if this.content.error.is_some() {
                    this.drop_image(cx);
                    this.content.value = None;
                } else if let Some(before) = before
                    && let Display::Image(image, ..) = &before.display
                {
                    cx.drop_image(image.clone(), None);
                }
                if let Some((bar, _)) = &this.find {
                    bar.update(cx, |bar, cx| bar.refresh(cx));
                }
                cx.notify();
            });
        })
        .detach();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                if this.content.mark_slow(generation) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Finds text in what has been read. `back` gets the keyboard afterwards.
    pub fn search(&mut self, back: FocusHandle, window: &mut Window, cx: &mut Context<Self>) {
        // Matches are lines
        self.source = true;
        let on_find = move |this: &mut Self,
                            bar: Entity<FindBar>,
                            event: &FindEvent,
                            window: &mut Window,
                            cx: &mut Context<Self>| match event {
            FindEvent::Query(query) => {
                let (shown, query) = (this.shown().cloned(), query.clone());
                let work = move || match shown.as_deref().map(|shown| &shown.display) {
                    Some(Display::Text(lines)) => (0..lines.len())
                        .filter(|ix| find::contains(lines.raw(*ix), &query))
                        .collect(),
                    _ => Vec::new(),
                };
                let from = this.found.unwrap_or(0);
                bar.update(cx, |bar, cx| bar.search(from, work, cx));
            }
            FindEvent::Go(ix) => {
                this.found = Some(*ix);
                this.scroll.scroll_to_item(*ix, ScrollStrategy::Center);
            }
            FindEvent::Close => {
                this.found = None;
                back.focus(window, cx);
            }
        };
        find::show(|this: &mut Self| &mut this.find, self, on_find, window, cx);
    }

    /// Whether a file can be shown formatted.
    fn can_format(shown: &Shown) -> bool {
        matches!(&shown.display, Display::Text(lines) if !lines.text.trim().is_empty() && lines.text.len() <= MAX_FORMATTED)
            && !shown.content.truncated
            && markdown::is_markdown(&shown.content.path)
    }

    fn load_more(&mut self, cx: &mut Context<Self>) {
        self.limit = (self.limit * MORE).min(MAX_LIMIT);
        self.load(cx);
        cx.notify();
    }

    /// Copies the whole text, also when only a part of it is on screen.
    pub fn copy(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shown) = self.shown().cloned() else {
            return;
        };
        let (repo, cancel) = (self.repo.read(cx).repo.clone(), self.cancel.clone());
        cx.spawn_in(window, async move |_, cx| {
            let result = cx
                .background_spawn(async move {
                    if let (Display::Text(lines), false) = (&shown.display, shown.content.truncated) {
                        return Ok(Some(lines.text.clone()));
                    }
                    let whole =
                        repo.read_content(&shown.content.source, &shown.content.path, MAX_LIMIT, &cancel)?;
                    Ok::<_, GitError>(match whole.body {
                        Body::Text { text, .. } if !whole.truncated => Some(text),
                        _ => None,
                    })
                })
                .await;
            let _ = cx.update(|window, cx| match result {
                Ok(Some(text)) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    window.push_notification(t!("app.preview.copied"), cx);
                }
                Ok(None) => window.push_notification(
                    Notification::error(t!("app.preview.copy_too_large", size = format::size(MAX_LIMIT))),
                    cx,
                ),
                // Another file was opened in the meantime
                Err(error) if error.code == ErrorCode::Cancelled => {}
                Err(error) => crate::dialogs::show_error(error, window, cx),
            });
        })
        .detach();
    }

    fn render_facts(&self, shown: &Shown, cx: &mut Context<Self>) -> AnyElement {
        let content = &shown.content;
        let mut facts: Vec<String> = content.size.map(format::size).into_iter().collect();
        match (&shown.display, &content.body) {
            (Display::Text(lines), Body::Text { encoding, .. }) => {
                if !content.truncated {
                    facts.push(t!("app.preview.lines", count = lines.len()));
                }
                facts.push(t!("app.preview.encoding", name = encoding));
                if !content.truncated && !lines.text.is_empty() && !lines.text.ends_with('\n') {
                    facts.push(t!("app.preview.no_newline"));
                }
            }
            (Display::Image(_, width, height), _) => {
                facts.push(t!("app.preview.image_size", width = width, height = height));
            }
            _ => {}
        }
        let facts: SharedString = facts.join(" · ").into();
        h_flex()
            .h_8()
            .flex_none()
            .px_3()
            .gap_2()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(
                div()
                    .id("content-facts")
                    .test_support()
                    .aria_label(facts.clone())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(facts),
            )
            .when(Self::can_format(shown), |this| {
                let toggle = cx.listener(|this, _, _, cx| {
                    this.source ^= true;
                    cx.notify();
                });
                this.child(markdown::source_button("content-source", self.source, toggle))
            })
            .when(matches!(shown.display, Display::Text(_)), |this| {
                this.child(
                    common::icon_button("copy-content", IconName::Copy, t!("app.preview.copy"))
                        .xsmall()
                        .on_click(cx.listener(|this, _, window, cx| this.copy(window, cx))),
                )
            })
            .into_any_element()
    }

    fn render_notices(&self, shown: &Shown, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme();
        let bar = || {
            h_flex()
                .flex_none()
                .px_3()
                .py_1()
                .gap_2()
                .text_xs()
                .bg(theme.muted)
                .text_color(theme.muted_foreground)
        };
        let mut notices = Vec::new();
        if shown.deleted {
            notices.push(
                bar()
                    .id("content-deleted")
                    .test_support()
                    .child(t!("app.preview.deleted"))
                    .into_any_element(),
            );
        }
        let Display::Text(lines) = &shown.display else {
            return notices;
        };
        if shown.content.truncated {
            let total = shown.content.size.unwrap_or_default();
            let text = t!(
                "app.preview.truncated",
                shown = format::size(self.limit),
                total = format::size(total)
            );
            let more = self.limit < MAX_LIMIT;
            notices.push(
                bar()
                    .id("content-truncated")
                    .test_support()
                    .aria_label(text.clone())
                    .child(div().flex_1().min_w_0().child(text))
                    .when(more, |this| {
                        this.child(
                            Button::new("content-more")
                                .xsmall()
                                .label(t!("app.preview.load_more"))
                                .loading(self.content.is_loading())
                                .on_click(cx.listener(|this, _, _, cx| this.load_more(cx))),
                        )
                    })
                    .into_any_element(),
            );
        }
        if lines.cut {
            notices.push(bar().child(t!("app.preview.long_lines")).into_any_element());
        }
        notices
    }

    fn render_text(&self, shown: Arc<Shown>, cx: &mut Context<Self>) -> AnyElement {
        let Display::Text(lines) = &shown.display else {
            return div().into_any_element();
        };
        if lines.len() == 0 {
            return common::empty(IconName::File, t!("app.preview.empty"), "", cx);
        }
        let (count, widest, found) = (lines.len(), lines.widest, self.found);
        let picked = self.picked.map(|(from, to)| from.min(to)..=from.max(to));
        let owner = cx.entity().downgrade();
        let gutter = rems(0.6 * count.to_string().len() as f32 + 1.2);
        div()
            .relative()
            .size_full()
            .child(
                uniform_list("content-lines", count, move |range, _, cx| {
                    let theme = cx.theme();
                    let Display::Text(lines) = &shown.display else {
                        return Vec::new();
                    };
                    range
                        .map(|ix| {
                            let line = lines.line(ix);
                            let owner = owner.clone();
                            let marked = found == Some(ix)
                                || picked.as_ref().is_some_and(|picked| picked.contains(&ix));
                            h_flex()
                                .id(("content-line", ix))
                                .test_support()
                                .aria_label(line.clone())
                                .h(rems(1.35))
                                .min_w_full()
                                .aria_selected(marked)
                                .when(marked, |this| this.bg(common::selection(cx)))
                                .on_click(move |event, _, cx| {
                                    let extend = event.modifiers().shift;
                                    let _ = owner.update(cx, |this, cx| this.pick(ix, extend, cx));
                                })
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .child(
                                    div()
                                        .w(gutter)
                                        .flex_none()
                                        .pr_3()
                                        .text_right()
                                        .text_color(theme.muted_foreground)
                                        .child((ix + 1).to_string()),
                                )
                                .child(div().flex_none().pr_4().whitespace_nowrap().child(line))
                        })
                        .collect::<Vec<_>>()
                })
                .size_full()
                .with_width_from_item(Some(widest))
                .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
                .track_scroll(&self.scroll),
            )
            .child(Scrollbar::vertical(&self.scroll))
            .into_any_element()
    }

    fn render_other(&self, content: &FileContent, cx: &App) -> AnyElement {
        let (icon, title, hint) = match &content.body {
            Body::Binary { .. } => (
                IconName::File,
                t!("app.preview.binary_title"),
                t!("app.preview.binary_hint"),
            ),
            Body::Image { .. } => (
                IconName::File,
                t!("app.preview.image_large_title"),
                t!(
                    "app.preview.image_large_hint",
                    size = format::size(content.size.unwrap_or_default())
                ),
            ),
            Body::Symlink { target } => (
                IconName::ExternalLink,
                t!("app.preview.link_title", target = target),
                t!("app.preview.link_hint"),
            ),
            Body::Lfs { size, downloaded, .. } => (
                IconName::HardDrive,
                t!("app.preview.lfs_title"),
                if *downloaded {
                    t!("app.preview.lfs_present", size = format::size(*size))
                } else {
                    t!("app.preview.lfs_absent", size = format::size(*size))
                },
            ),
            Body::Submodule { commit } => (
                IconName::FolderGit2,
                t!("app.preview.submodule_title"),
                match commit {
                    Some(id) => t!("app.preview.submodule_hint", id = format::short_id(id)),
                    None => t!("app.preview.submodule_none"),
                },
            ),
            Body::Text { .. } | Body::Missing => return missing(cx),
        };
        let submodule = matches!(content.body, Body::Submodule { .. });
        common::empty_with(
            icon,
            title,
            hint,
            submodule.then(|| self.open_submodule(cx)).flatten(),
            cx,
        )
    }

    /// The way into a submodule that is in this folder now and has been downloaded.
    fn open_submodule(&self, cx: &App) -> Option<Button> {
        let target = submodule_target(&self.repo, self.request.as_ref()?.path(), cx)?;
        let downloaded = matches!(&target.object, Object::Submodule(module) if module.is_downloaded());
        (downloaded && !settings(cx).simple).then(|| {
            Button::new("submodule-open")
                .small()
                .label(t!("repo.submodule.open_it"))
                .on_click(move |_, window, cx| {
                    perform(&registry::OPEN_SUBMODULE, Some(target.clone()), window, cx);
                })
        })
    }

    fn render_body(&self, shown: &Arc<Shown>, cx: &mut Context<Self>) -> AnyElement {
        match &shown.display {
            Display::Text(lines) if !self.source && Self::can_format(shown) => div()
                .id("content-formatted")
                .test_support()
                .relative()
                .size_full()
                .child(
                    div()
                        .id("content-formatted-page")
                        .size_full()
                        .overflow_y_scroll()
                        .track_scroll(&self.page_scroll)
                        .child(
                            div()
                                .p_4()
                                .max_w(rems(52.))
                                .child(markdown::formatted("content-markdown", &lines.text)),
                        ),
                )
                .child(Scrollbar::vertical(&self.page_scroll))
                .into_any_element(),
            Display::Text(_) => self.render_text(shown.clone(), cx),
            Display::Image(image, ..) => div()
                .id("content-image")
                .test_support()
                .size_full()
                .p_4()
                .overflow_hidden()
                // Transparent areas would be invisible on a plain background
                .bg(gpui_kit::checkerboard(cx.theme().muted, 10.))
                .child(
                    img(image.clone())
                        .size_full()
                        .object_fit(gpui_kit::ObjectFit::ScaleDown),
                )
                .into_any_element(),
            Display::BrokenImage => common::empty(
                IconName::File,
                t!("app.preview.image_broken_title"),
                t!("app.preview.image_broken_hint"),
                cx,
            ),
            Display::Other => self.render_other(&shown.content, cx),
        }
    }
}

/// A partial clone left the object out.
pub fn missing(cx: &App) -> AnyElement {
    div()
        .id("content-missing")
        .test_support()
        .size_full()
        .child(common::empty(
            IconName::CloudDownload,
            t!("app.preview.missing_title"),
            t!("app.preview.missing_hint"),
            cx,
        ))
        .into_any_element()
}

/// Whether the change deletes the file, and the content; `None` when there was nothing before the change.
fn read(
    repo: &gitxium_core::Repository,
    request: &ContentRequest,
    limit: u64,
    cancel: &Cancel,
) -> Result<(bool, Option<FileContent>)> {
    Ok(match request {
        ContentRequest::At { source, path } => (false, Some(repo.read_content(source, path, limit, cancel)?)),
        ContentRequest::Change {
            source,
            path,
            old_path,
        } => {
            let change = repo.change_content(source, path, old_path.as_deref(), limit, cancel)?;
            (change.deleted, Some(change.content))
        }
        ContentRequest::Before {
            source,
            path,
            old_path,
        } => (
            false,
            repo.base_content(source, path, old_path.as_deref(), limit, cancel)?,
        ),
    })
}

impl Render for ContentPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pane = v_flex()
            .id("content-pane")
            .test_support()
            .size_full()
            .min_w_0()
            .min_h_0()
            // Also while the file is still being read: a field that is not on screen loses the keyboard
            .children(self.find.iter().map(|(bar, _)| bar.clone()));
        let body = match (&self.content.value, &self.content.error) {
            (Some(Some(shown)), _) => {
                let shown = shown.clone();
                return pane
                    .child(self.render_facts(&shown, cx))
                    .children(self.render_notices(&shown, cx))
                    .child(div().flex_1().min_h_0().child(self.render_body(&shown, cx)));
            }
            (Some(None), _) => common::empty(IconName::File, t!("app.preview.not_before"), "", cx),
            (None, Some(error)) if is_missing_object(error) => missing(cx),
            (None, Some(error)) if error.code == ErrorCode::NotFound => common::empty(
                IconName::File,
                t!("app.preview.gone_title"),
                t!("app.preview.gone_hint"),
                cx,
            ),
            (None, Some(error)) => {
                let (error, owner) = (error.clone(), cx.entity().downgrade());
                common::error(
                    "content-error",
                    &error,
                    move |_, cx| {
                        let _ = owner.update(cx, |this, cx| this.reload(cx));
                    },
                    window,
                    cx,
                )
            }
            _ if self.content.is_slow() => common::loading_rows(cx),
            _ => div().into_any_element(),
        };
        pane.child(div().flex_1().min_h_0().child(body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_split_and_long_ones_cut() {
        let lines = TextLines::new("a\tb\r\n\u{1}二\n\nlast".into());
        let shown: Vec<_> = (0..lines.len()).map(|ix| lines.line(ix).to_string()).collect();
        assert_eq!(shown, ["a    b", "␁二", "", "last"]);
        assert!(!lines.cut);
        let lines = TextLines::new(format!("short\n{}\n", "长".repeat(MAX_COLUMNS + 5)));
        assert_eq!((lines.len(), lines.widest, lines.cut), (2, 1, true));
        assert_eq!(lines.line(1).chars().count(), MAX_COLUMNS + 1);
        assert_eq!(TextLines::new(String::new()).len(), 0);
    }

    #[test]
    fn images_are_drawn_in_the_right_byte_order_and_broken_ones_refused() {
        let mut data = Vec::new();
        image::RgbaImage::from_pixel(3, 2, image::Rgba([1, 2, 3, 128]))
            .write_to(&mut Cursor::new(&mut data), image::ImageFormat::Png)
            .unwrap();
        let (image, width, height) = decode(&data).unwrap();
        assert_eq!((width, height), (3, 2));
        assert_eq!(&image.as_bytes(0).unwrap()[..4], [3, 2, 1, 128]);
        data.truncate(40);
        assert!(decode(&data).is_none());
    }
}
