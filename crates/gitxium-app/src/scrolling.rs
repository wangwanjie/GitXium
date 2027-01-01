//! Scrollbars that have room of their own instead of lying on what they scroll.
//!
//! The component library paints its scrollbars over the content. Everything that scrolls here therefore goes through
//! this module, which gives the bar a strip next to the content, and only while there is something to scroll. The
//! colors are those of the theme: nothing here sets one of its own, so they follow when it changes.

use std::{cell::RefCell, panic::Location, rc::Rc};

use gpui_kit::{
    AnyElement, App, Bounds, Div, Element, ElementId, Entity, GlobalElementId, InspectorElementId,
    InteractiveElement, Interactivity, IntoElement, LayoutId, Overflow, ParentElement, Pixels,
    Refineable as _, RenderOnce, ScrollHandle, StatefulInteractiveElement as _, StyleRefinement, Styled,
    TestSupportExt as _, Window,
    base::{
        self, ScrollBounce, ScrollbarStyles, ScrollbarTheme,
        input::{EditorScrollbarContext, EditorState},
    },
    canvas,
    component::{
        ActiveTheme as _, InteractiveElementExt as _,
        input::Editor,
        scroll::{ScrollableElement, Scrollbar, ScrollbarHandle, ScrollbarMode},
    },
    div, point, px, size,
};

/// The strip next to the content.
pub const GUTTER: Pixels = px(12.);
const THUMB: Pixels = px(6.);
const THUMB_HELD: Pixels = px(8.);

/// What diffs and other components leave free at their edges anyway. Their bars cannot be moved out, but fit in there.
const EDGE: Pixels = px(8.);

fn overflows(handle: &impl ScrollbarHandle) -> bool {
    handle.content_size().height > handle.viewport_bounds().size.height
}

pub trait ScrollGutter: ParentElement + Styled + Sized {
    /// Puts a scrollbar for `handle` at the right edge and keeps the other children off it. They must be laid out in
    /// the flow, and the one that scrolls must be as high as this element.
    #[track_caller]
    fn scroll_gutter<H: ScrollbarHandle + Clone>(self, handle: &H) -> Self {
        let id = ElementId::CodeLocation(*Location::caller());
        with_bar(self, id, handle)
    }
}

impl<E: ParentElement + Styled> ScrollGutter for E {}

/// Something above a list whose columns stand above those of the list. It makes the same room.
pub fn above(handle: &impl ScrollbarHandle, heading: impl IntoElement) -> Div {
    let heading = div().flex_none().w_full().child(heading);
    if overflows(handle) {
        heading.pr(GUTTER)
    } else {
        heading
    }
}

fn with_bar<E: ParentElement + Styled, H: ScrollbarHandle + Clone>(
    mut element: E,
    id: ElementId,
    handle: &H,
) -> E {
    // Only the last layout knows whether everything fits. Less width never makes the content lower, so once there is
    // a bar it does not take away its own reason.
    let has_bar = overflows(handle);
    if has_bar {
        element = element.pr(GUTTER);
    }
    let laid_out = handle.clone();
    element = element.relative().child(
        canvas(
            move |_, window, cx| {
                if overflows(&laid_out) != has_bar {
                    let view = window.current_view();
                    cx.defer(move |cx| cx.notify(view));
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_0(),
    );
    if !has_bar {
        return element;
    }
    let bar = Scrollbar::vertical(handle)
        .id(id)
        .mode(ScrollbarMode::Always)
        .viewport_from_layout()
        .styles(|styles| sized(styles, GUTTER, (GUTTER - THUMB) / 2., THUMB_HELD));
    element.child(
        div()
            .id("scrollbar")
            .test_support()
            .absolute()
            .top_0()
            .bottom_0()
            .right_0()
            .w(GUTTER)
            .child(bar),
    )
}

/// Only sizes, so that the colors remain those of the theme.
fn sized(styles: ScrollbarStyles, track: Pixels, inset: Pixels, held: Pixels) -> ScrollbarStyles {
    let inset_held = (track - held) / 2.;
    styles
        .track(|style| style.width(track))
        .thumb(|style| style.width(THUMB).inset(inset).radius(THUMB / 2.))
        .thumb_hover(|style| style.width(held).inset(inset_held).radius(held / 2.))
        .thumb_active(|style| style.width(held).inset(inset_held).radius(held / 2.))
}

pub trait Scrolls: InteractiveElement + Styled + ParentElement + Element {
    /// Scrolls up and down when the content is higher than this element may be, with the scrollbar next to it. The
    /// border and the background stay around both.
    #[track_caller]
    fn scrolls_y(self) -> ScrollArea<Self> {
        ScrollArea {
            id: ElementId::CodeLocation(*Location::caller()),
            content: self,
        }
    }
}

impl<E: ScrollableElement> Scrolls for E {}

/// What is outside of the scrolled content: its place among others, and what is painted around it.
fn frame_of(style: &mut StyleRefinement) -> StyleRefinement {
    let mut frame = StyleRefinement {
        size: style.size.clone(),
        min_size: style.min_size.clone(),
        max_size: style.max_size.clone(),
        flex_grow: style.flex_grow,
        flex_shrink: style.flex_shrink,
        flex_basis: style.flex_basis,
        align_self: style.align_self,
        background: style.background.take(),
        border_widths: std::mem::take(&mut style.border_widths),
        border_color: style.border_color.take(),
        corner_radii: style.corner_radii.clone(),
        ..StyleRefinement::default()
    };
    // Lets it become lower than its content between others
    frame.overflow.y = Some(Overflow::Hidden);
    frame
}

/// See [`Scrolls::scrolls_y`].
#[derive(IntoElement)]
pub struct ScrollArea<E: InteractiveElement + Styled + ParentElement + Element> {
    id: ElementId,
    content: E,
}

impl<E: InteractiveElement + Styled + ParentElement + Element> Styled for ScrollArea<E> {
    fn style(&mut self) -> &mut StyleRefinement {
        self.content.style()
    }
}

impl<E: InteractiveElement + Styled + ParentElement + Element> ParentElement for ScrollArea<E> {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.content.extend(elements);
    }
}

impl<E: InteractiveElement + Styled + ParentElement + Element> InteractiveElement for ScrollArea<E> {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.content.interactivity()
    }
}

impl<E: InteractiveElement + Styled + ParentElement + Element> RenderOnce for ScrollArea<E> {
    fn render(mut self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let handle = window.use_keyed_state(self.id.clone(), cx, |_, _| ScrollHandle::default());
        let handle = handle.read(cx).clone();
        let frame = frame_of(self.content.style());
        let mut content = self
            .content
            .id((self.id.clone(), "content"))
            .flex_none()
            .h_auto()
            .min_h_full();
        // The frame keeps to it. Here it would cut the content off instead of letting it scroll
        content.style().max_size.height = None;
        let area = div()
            .id((self.id.clone(), "area"))
            .size_full()
            .flex()
            .flex_col()
            .track_scroll(&handle)
            .overflow_y_scroll()
            .lock_scroll_axis()
            .child(content);
        let mut root = div().id(self.id.clone()).size_full().flex().flex_col();
        root.style().refine(&frame);
        let root = root.child(ScrollBounce::new((self.id.clone(), "bounce"), &handle, area));
        with_bar(root, (self.id, "scrollbar").into(), &handle)
    }
}

/// An editor with its scrollbars beside and below the text.
pub fn editor(state: &Entity<EditorState>, editor: Editor) -> EditorArea {
    EditorArea {
        state: state.clone(),
        editor,
    }
}

/// See [`editor`].
#[derive(IntoElement)]
pub struct EditorArea {
    state: Entity<EditorState>,
    editor: Editor,
}

/// What an editor told about itself when it was laid out last.
type Extent = Rc<RefCell<Option<EditorScrollbarContext>>>;

/// Whether there is more to the right, and more below.
fn hidden(extent: &Extent) -> (bool, bool) {
    extent.borrow().as_ref().map_or((false, false), |extent| {
        let (all, shown) = (extent.content_size(), extent.viewport_bounds().size);
        (all.width > shown.width, all.height > shown.height)
    })
}

impl RenderOnce for EditorArea {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let id = ElementId::NamedInteger("editor-area".into(), self.state.entity_id().as_u64());
        let extent = window.use_keyed_state(id.clone(), cx, |_, _| Extent::default());
        let extent = extent.read(cx).clone();
        let told = extent.clone();
        // The editor would paint its bars over the text, so it only tells where they belong
        self.state.update(cx, |state, _| {
            state.set_scrollbar_renderer(Some(Rc::new(move |context, _, _| {
                told.replace(Some(context));
                div().into_any_element()
            })));
        });
        let (wide, high) = hidden(&extent);
        let bars = canvas(
            move |area, window, cx| {
                if hidden(&extent) != (wide, high) {
                    let view = window.current_view();
                    cx.defer(move |cx| cx.notify(view));
                }
                let context = extent.borrow().clone()?;
                let mut bars = editor_bars(&context, area, wide, high).into_any_element();
                bars.layout_as_root(area.size.into(), window, cx);
                bars.prepaint_at(area.origin, window, cx);
                Some(bars)
            },
            |_, bars, window, cx| {
                if let Some(mut bars) = bars {
                    bars.paint(window, cx);
                }
            },
        );
        let mut area = div().id(id).test_support().relative().size_full();
        if high {
            area = area.pr(GUTTER);
        }
        if wide {
            area = area.pb(GUTTER);
        }
        area.child(
            div()
                .id("editor-text")
                .test_support()
                .size_full()
                .child(self.editor),
        )
        .child(bars.absolute().top_0().left_0().size_full())
    }
}

/// The bars in `area`, each as long as what it moves and in the strip that was kept for it.
fn editor_bars(context: &EditorScrollbarContext, area: Bounds<Pixels>, wide: bool, high: bool) -> Div {
    let shown = context.viewport_bounds();
    let bar = |bar: Scrollbar, place: Bounds<Pixels>| {
        bar.mode(ScrollbarMode::Always)
            .viewport_bounds(place)
            .styles(|styles| sized(styles, GUTTER, (GUTTER - THUMB) / 2., THUMB_HELD))
    };
    let mut bars = div().size_full();
    if high {
        let start = point(area.right() - GUTTER, shown.top());
        let place = Bounds::new(start, size(GUTTER, shown.size.height));
        bars = bars.child(bar(Scrollbar::vertical(context), place));
    }
    if wide {
        let start = point(shown.left(), area.bottom() - GUTTER);
        let place = Bounds::new(start, size(shown.size.width, GUTTER));
        bars = bars.child(bar(Scrollbar::horizontal(context), place));
    }
    bars
}

/// Which component paints the scrollbars by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Painter {
    Diff,
    Other,
}

/// Fits the scrollbars of a diff into the room its rows leave free at the right. Lines that go on to the right end at
/// the bar instead of below it.
pub fn diff(diff: impl IntoElement) -> Fitted {
    Fitted {
        child: diff.into_any_element(),
        painter: Painter::Diff,
    }
}

/// Fits the scrollbar of a component that scrolls by itself into the room around its content.
pub fn slim(element: impl IntoElement) -> Fitted {
    Fitted {
        child: element.into_any_element(),
        painter: Painter::Other,
    }
}

/// An element of the component library with slim scrollbars. Their look can only be set for everything at once, so it
/// is changed while this is prepared, which is when the bars ask for it.
pub struct Fitted {
    child: AnyElement,
    painter: Painter,
}

impl Fitted {
    fn theme(&self, current: &ScrollbarTheme, cx: &App) -> ScrollbarTheme {
        let inset = (EDGE - THUMB) / 2.;
        let styles = sized(current.styles().clone(), EDGE, inset, THUMB);
        let styles = match self.painter {
            Painter::Diff => {
                let behind = cx.theme().background;
                styles
                    .track(|style| style.bg(behind))
                    .track_hover(|style| style.bg(behind))
                    .track_active(|style| style.bg(behind))
            }
            Painter::Other => styles,
        };
        ScrollbarTheme::new()
            .with_mode(ScrollbarMode::Always)
            .with_motion(current.motion())
            .with_styles(styles)
    }
}

impl Element for Fitted {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let usual = base::Theme::global(cx).scrollbar.clone();
        let fitted = self.theme(&usual, cx);
        base::Theme::global_mut(cx).scrollbar = fitted;
        self.child.prepaint(window, cx);
        base::Theme::global_mut(cx).scrollbar = usual;
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}
