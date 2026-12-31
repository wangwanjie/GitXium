//! Both versions of a file without text: images side by side, behind a slider or on top of each other, and the bytes
//! of everything.

use std::{ops::Range, sync::Arc};

use gitxium_core::{
    bytes::{RawContent, RawSides},
    content::{IMAGE_LIMIT, is_missing_object},
    runner::Cancel,
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, HighlightStyle, InteractiveElement as _, IntoElement,
    ListHorizontalSizingBehavior, ParentElement as _, Render, RenderImage, ScrollStrategy, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, StyledText, Subscription,
    TestSupportExt as _, UniformListScrollHandle, Window,
    component::{
        ActiveTheme as _, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        scroll::Scrollbar,
        slider::{Slider, SliderEvent, SliderState},
        v_flex,
    },
    div, img,
    prelude::FluentBuilder as _,
    relative, rems, uniform_list,
};

use super::Reader;
use crate::{
    format,
    icons::IconName,
    state::{Load, repo::SLOW_AFTER},
    views::{common, content_pane, halves::Halves},
};

/// Bytes in one line of the view.
const ROW: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Beside,
    Slide,
    Overlay,
    Bytes,
}

type Picture = (Arc<RenderImage>, u32, u32);

struct Sides {
    raw: RawSides,
    old: Option<Picture>,
    new: Option<Picture>,
    /// Lines of bytes in which the versions differ.
    differing: Vec<usize>,
}

impl Sides {
    fn new(raw: RawSides) -> Self {
        let picture = |side: &Option<RawContent>| {
            let side = side.as_ref().filter(|side| !side.is_truncated())?;
            content_pane::decode(&side.data)
        };
        Self {
            old: picture(&raw.old),
            new: picture(&raw.new),
            differing: differing(bytes(&raw.old), bytes(&raw.new)),
            raw,
        }
    }

    fn has_pictures(&self) -> bool {
        self.old.is_some() || self.new.is_some()
    }

    fn rows(&self) -> usize {
        bytes(&self.raw.old)
            .len()
            .max(bytes(&self.raw.new).len())
            .div_ceil(ROW)
    }
}

fn bytes(side: &Option<RawContent>) -> &[u8] {
    side.as_ref().map_or(&[], |side| &side.data)
}

fn row(data: &[u8], ix: usize) -> &[u8] {
    let start = (ix * ROW).min(data.len());
    &data[start..(start + ROW).min(data.len())]
}

/// The first line of each run of lines that differ. Bytes are compared where they are, without looking for moved ones.
fn differing(old: &[u8], new: &[u8]) -> Vec<usize> {
    let rows = old.len().max(new.len()).div_ceil(ROW);
    let mut found = vec![];
    let mut before = false;
    for ix in 0..rows {
        let differs = row(old, ix) != row(new, ix);
        if differs && !before {
            found.push(ix);
        }
        before = differs;
    }
    found
}

/// One line as hexadecimal and as text, with the places in it that differ from the other version.
fn describe(line: &[u8], other: &[u8]) -> (String, Vec<Range<usize>>) {
    let mut text = String::with_capacity(ROW * 4 + 2);
    let mut marks: Vec<Range<usize>> = vec![];
    let differs = |ix: usize| line.get(ix) != other.get(ix);
    for ix in 0..ROW {
        match line.get(ix) {
            Some(byte) => {
                if differs(ix) {
                    marks.push(text.len()..text.len() + 2);
                }
                text.push_str(&format!("{byte:02x} "));
            }
            None => text.push_str("   "),
        }
    }
    text.push(' ');
    for (ix, byte) in line.iter().enumerate() {
        let shown = if byte.is_ascii_graphic() || *byte == b' ' {
            char::from(*byte)
        } else {
            '.'
        };
        if differs(ix) {
            match marks.last_mut().filter(|last| last.end == text.len()) {
                Some(last) => last.end += 1,
                None => marks.push(text.len()..text.len() + 1),
            }
        }
        text.push(shown);
    }
    (text, marks)
}

pub struct SidesView {
    content: Load<Arc<Sides>>,
    mode: Mode,
    /// Place of the slider, or how much of the new image shows, from 0 to 100.
    blend: Entity<SliderState>,
    cancel: Cancel,
    scroll: UniformListScrollHandle,
    at: Option<usize>,
    _subscriptions: [Subscription; 2],
}

impl SidesView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let blend = cx.new(|_| SliderState::new().min(0.).max(100.).step(1.).default_value(50.));
        let subscriptions = [
            cx.subscribe(&blend, |_, _, _: &SliderEvent, cx| cx.notify()),
            cx.on_release(|this, cx| {
                this.cancel.cancel();
                this.drop_pictures(cx);
            }),
        ];
        Self {
            content: Load::default(),
            mode: Mode::Beside,
            blend,
            cancel: Cancel::new(),
            scroll: UniformListScrollHandle::new(),
            at: None,
            _subscriptions: subscriptions,
        }
    }

    /// Frees the graphics memory, which would otherwise be kept for the lifetime of the window.
    fn drop_pictures(&self, cx: &mut App) {
        let sides = self.content.value.iter();
        for (image, ..) in sides.flat_map(|sides| [&sides.old, &sides.new]).flatten() {
            cx.drop_image(image.clone(), None);
        }
    }

    pub fn load(&mut self, reader: Reader, old_path: Option<String>, cx: &mut Context<Self>) {
        self.cancel.cancel();
        self.cancel = Cancel::new();
        let (generation, cancel) = (self.content.begin(), self.cancel.clone());
        let shown = self.content.value.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let raw = match reader {
                        Reader::Pair(pair) => pair.raw_sides(IMAGE_LIMIT)?,
                        Reader::Repo(open, target) => open()?.raw_sides(
                            &target.source,
                            &target.path,
                            old_path.as_deref(),
                            IMAGE_LIMIT,
                            &cancel,
                        )?,
                        Reader::Nothing => RawSides::default(),
                    };
                    Ok(match shown {
                        Some(shown) if shown.raw == raw => shown,
                        _ => Arc::new(Sides::new(raw)),
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let same = match (&this.content.value, &result) {
                    (Some(shown), Ok(read)) => Arc::ptr_eq(shown, read),
                    _ => false,
                };
                if this.content.is_current(generation) && !same {
                    this.drop_pictures(cx);
                }
                if this.content.finish(generation, result) && !same {
                    this.at = None;
                    let pictures = this
                        .content
                        .value
                        .as_ref()
                        .is_some_and(|sides| sides.has_pictures());
                    if this.content.error.is_some() {
                        this.content.value = None;
                    } else if !pictures {
                        this.mode = Mode::Bytes;
                    }
                    cx.notify();
                }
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

    /// Goes to the next place where the bytes differ. Returns whether there was one.
    pub fn step(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        let Some(sides) = self.content.value.as_ref().filter(|_| self.mode == Mode::Bytes) else {
            return false;
        };
        let next = match self.at {
            None if forward => 0,
            None => return false,
            Some(at) if forward => at + 1,
            Some(0) => return false,
            Some(at) => at - 1,
        };
        let Some(row) = sides.differing.get(next) else {
            return false;
        };
        self.at = Some(next);
        self.scroll.scroll_to_item(*row, ScrollStrategy::Center);
        cx.notify();
        true
    }

    fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        self.mode = mode;
        cx.notify();
    }

    fn render_bar(&self, sides: &Sides, cx: &mut Context<Self>) -> AnyElement {
        let tab = |id: &'static str, label: String, mode: Mode| {
            Button::new(id)
                .xsmall()
                .ghost()
                .label(label)
                .selected(self.mode == mode)
                .on_click(cx.listener(move |this, _, _, cx| this.set_mode(mode, cx)))
        };
        let both = sides.old.is_some() && sides.new.is_some();
        let facts: SharedString = facts(sides).into();
        h_flex()
            .h_8()
            .flex_none()
            .px_3()
            .gap_1()
            .text_xs()
            .when(sides.has_pictures(), |this| {
                this.child(tab("sides-beside", t!("diff.sides.beside"), Mode::Beside))
            })
            .when(both, |this| {
                this.child(tab("sides-slide", t!("diff.sides.slide"), Mode::Slide))
                    .child(tab("sides-overlay", t!("diff.sides.overlay"), Mode::Overlay))
            })
            .child(tab("sides-bytes", t!("diff.sides.bytes"), Mode::Bytes))
            .child(
                div()
                    .id("sides-facts")
                    .test_support()
                    .aria_label(facts.clone())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_right()
                    .text_color(cx.theme().muted_foreground)
                    .child(facts),
            )
            .into_any_element()
    }

    fn render_beside(sides: &Sides, share: f32, cx: &App) -> AnyElement {
        let side = |label: String, picture: &Option<Picture>, raw: &Option<RawContent>| {
            v_flex()
                .min_w_0()
                .h_full()
                .child(
                    div()
                        .flex_none()
                        .px_3()
                        .py_1()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(label),
                )
                .child(div().flex_1().min_h_0().p_3().map(|this| match (picture, raw) {
                    (Some(picture), _) => this.bg(board(cx)).child(show(picture)),
                    (None, Some(_)) => this.child(common::empty(
                        IconName::File,
                        t!("app.preview.image_broken_title"),
                        t!("app.preview.image_broken_hint"),
                        cx,
                    )),
                    (None, None) => this.child(common::empty(IconName::File, t!("diff.sides.none"), "", cx)),
                }))
        };
        h_flex()
            .id("sides-images")
            .test_support()
            .size_full()
            .child(
                side(t!("app.preview.before"), &sides.old, &sides.raw.old)
                    .id("sides-old")
                    .test_support()
                    .flex_none()
                    .w(relative(share))
                    .border_r_1()
                    .border_color(cx.theme().border),
            )
            .child(side(t!("app.preview.after"), &sides.new, &sides.raw.new).flex_1())
            .into_any_element()
    }

    /// Both images in the same place. The slider moves the line between them, or fades the new one in.
    fn render_blend(&self, old: &Picture, new: &Picture, cx: &App) -> AnyElement {
        let amount = self.blend.read(cx).value().end() / 100.;
        let layer = || div().absolute().inset_0();
        let (below, above) = if self.mode == Mode::Overlay {
            (old, layer().opacity(amount).child(show(new)))
        } else {
            // Old on the left of the line, new on the right. The image keeps the size of the whole area while less of
            // it is uncovered
            let part = amount.max(0.001);
            let above = div()
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .w(relative(part))
                .overflow_hidden()
                .bg(cx.theme().background)
                .when(amount > 0., |this| {
                    this.border_r_1().border_color(cx.theme().primary)
                })
                .child(
                    div()
                        .h_full()
                        .w(relative(1. / part))
                        .bg(board(cx))
                        .child(show(old)),
                );
            (new, above)
        };
        v_flex()
            .id(if self.mode == Mode::Overlay {
                "sides-overlaid"
            } else {
                "sides-slid"
            })
            .test_support()
            .size_full()
            .child(
                div().flex_1().min_h_0().p_3().bg(board(cx)).child(
                    div()
                        .relative()
                        .size_full()
                        .child(layer().child(show(below)))
                        .child(above),
                ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .px_4()
                    .py_2()
                    .gap_3()
                    .text_xs()
                    .child(t!("app.preview.before"))
                    .child(
                        div()
                            .flex_1()
                            .child(Slider::new(&self.blend).accessibility_label(t!("diff.sides.blend"))),
                    )
                    .child(t!("app.preview.after")),
            )
            .into_any_element()
    }

    fn render_bytes(&self, sides: Arc<Sides>, cx: &App) -> AnyElement {
        let count = sides.rows();
        if count == 0 {
            return common::empty(IconName::File, t!("app.preview.empty"), "", cx);
        }
        let at = self.at.and_then(|at| sides.differing.get(at).copied());
        div()
            .id("sides-hex")
            .test_support()
            .relative()
            .size_full()
            .child(
                uniform_list("hex-lines", count, move |range, _, cx| {
                    let theme = cx.theme();
                    let (old, new) = (bytes(&sides.raw.old), bytes(&sides.raw.new));
                    let side = |line: &[u8], other: &[u8], color: gpui_kit::Hsla| {
                        let (text, marks) = describe(line, other);
                        let style = HighlightStyle {
                            background_color: Some(color.opacity(0.28)),
                            ..HighlightStyle::default()
                        };
                        let marks = marks.into_iter().map(|range| (range, style));
                        div()
                            .flex_none()
                            .w(rems(33.))
                            .whitespace_nowrap()
                            .child(StyledText::new(text).with_highlights(marks))
                    };
                    range
                        .map(|ix| {
                            let (one, other) = (row(old, ix), row(new, ix));
                            h_flex()
                                .id(("hex-line", ix))
                                .test_support()
                                .h(rems(1.35))
                                .min_w_full()
                                .px_3()
                                .gap_4()
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .when(at == Some(ix), |this| this.bg(common::selection(cx)))
                                .child(
                                    div()
                                        .flex_none()
                                        .text_color(theme.muted_foreground)
                                        .child(format!("{:08x}", ix * ROW)),
                                )
                                .child(side(one, other, theme.danger))
                                .child(side(other, one, theme.success))
                        })
                        .collect::<Vec<_>>()
                })
                .size_full()
                .with_width_from_item(Some(0))
                .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
                .track_scroll(&self.scroll),
            )
            .child(Scrollbar::vertical(&self.scroll))
            .into_any_element()
    }
}

/// Transparent areas would be invisible on a plain background.
fn board(cx: &App) -> gpui_kit::Background {
    gpui_kit::checkerboard(cx.theme().muted, 10.)
}

fn show(picture: &Picture) -> AnyElement {
    img(picture.0.clone())
        .size_full()
        .object_fit(gpui_kit::ObjectFit::ScaleDown)
        .into_any_element()
}

/// Sizes before and after, and what else has to be known to judge what is shown.
fn facts(sides: &Sides) -> String {
    let side = |raw: &Option<RawContent>, picture: &Option<Picture>| {
        let Some(raw) = raw else {
            return "—".to_owned();
        };
        let size = format::size(raw.size);
        match picture {
            Some((_, width, height)) => format!("{width} × {height}, {size}"),
            None => size,
        }
    };
    let mut facts = vec![format!(
        "{} → {}",
        side(&sides.raw.old, &sides.old),
        side(&sides.raw.new, &sides.new)
    )];
    let raw = [&sides.raw.old, &sides.raw.new];
    if raw
        .iter()
        .any(|side| side.as_ref().is_some_and(RawContent::is_truncated))
    {
        facts.push(t!("diff.sides.part", size = format::size(IMAGE_LIMIT)));
    }
    if raw
        .iter()
        .any(|side| side.as_ref().is_some_and(|side| side.lfs == Some(false)))
    {
        facts.push(t!("diff.sides.lfs"));
    }
    facts.join(" · ")
}

impl Render for SidesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(sides) = self.content.value.clone() else {
            return match &self.content.error {
                Some(error) if is_missing_object(error) => content_pane::missing(cx),
                Some(error) => {
                    let error = error.clone();
                    common::error("sides-error", &error, |window, _| window.refresh(), window, cx)
                }
                None if self.content.is_slow() => common::loading_rows(cx),
                None => div().into_any_element(),
            };
        };
        let body = match (self.mode, &sides.old, &sides.new) {
            (Mode::Slide | Mode::Overlay, Some(old), Some(new)) => self.render_blend(old, new, cx),
            (Mode::Bytes, ..) => self.render_bytes(sides.clone(), cx),
            _ if sides.has_pictures() => {
                let sides = sides.clone();
                Halves::new("diff-divider", common::Split::Diff, move |share, _, cx| {
                    Self::render_beside(&sides, share, cx)
                })
                .into_any_element()
            }
            _ => self.render_bytes(sides.clone(), cx),
        };
        v_flex()
            .size_full()
            .child(self.render_bar(&sides, cx))
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn differing_lines_are_found_and_marked() {
        let old: Vec<u8> = (0..80).collect();
        let mut new = old.clone();
        new[17] = 0xff;
        new[33] = 0xff;
        new.extend([1, 2]);
        assert_eq!(differing(&old, &new), [1, 5]);
        assert!(differing(&old, &old).is_empty());
        let (text, marks) = describe(b"AB\0", b"AC");
        assert!(text.starts_with("41 42 00 ") && text.ends_with(" AB."));
        let marked: Vec<&str> = marks.iter().map(|range| &text[range.clone()]).collect();
        assert_eq!(marked, ["42", "00", "B."]);
        assert_eq!(row(&old, 9), b"");
    }
}
