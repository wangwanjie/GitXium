//! Paints a screen cell by cell and tells the shell how many cells there are. The frame is a copy, so nothing is
//! locked while it is laid out and painted.

use std::rc::Rc;

use gitxium_terminal::{Color, Cursor, CursorShape, Frame, Named, Palette, Rgb, Run, Size as Cells};
use gpui_kit::{
    App, AppContext as _, BorderStyle, Bounds, ElementInputHandler, Entity, Font, FontStyle, FontWeight,
    Hsla, IntoElement, PaintQuad, Path, PathBuilder, Pixels, Point, ShapedLine, SharedString, Size,
    StrikethroughStyle, Styled as _, TextAlign, TextRun, UnderlineStyle, Window, canvas,
    component::{ActiveTheme as _, Theme},
    fill, outline, point, px, size,
};

use super::PaneView;
use crate::{fonts, settings::settings};

/// Height of a line in relation to its text.
const LINE_HEIGHT: f32 = 1.35;
/// Triangles that divide the parts of many prompts, pointing right and left.
const ARROWS: [char; 2] = ['\u{e0b0}', '\u{e0b2}'];
/// Text of programs that ask for a faint color.
const DIM: f32 = 0.6;
/// Width of the mark that tells how far the user has scrolled back, and its least height.
const THUMB: (f32, f32) = (4., 24.);
/// Text of a terminal stays between these sizes, in pixels.
pub const TEXT_SIZES: std::ops::RangeInclusive<f32> = 8. ..=40.;

/// Size of the text in terminals, which is that of code unless the user has chosen another.
pub fn text_size(cx: &App) -> Pixels {
    match settings(cx).desktop.terminal.text_size {
        Some(size) if size.is_finite() => px(size.clamp(*TEXT_SIZES.start(), *TEXT_SIZES.end())),
        _ => cx.theme().mono_font_size,
    }
}

fn exact(color: Rgb) -> Hsla {
    gpui_kit::rgb(u32::from_be_bytes([0, color.r, color.g, color.b])).into()
}

fn plain(color: Hsla) -> Rgb {
    let color = color.to_rgb();
    let channel = |value: f32| (value.clamp(0., 1.) * 255.).round() as u8;
    Rgb {
        r: channel(color.r),
        g: channel(color.g),
        b: channel(color.b),
    }
}

/// Black and white have to stay readable on any background, so they come from the text colors of the theme.
fn classic(index: u8, theme: &Theme) -> Hsla {
    let dark = theme.mode.is_dark();
    match index {
        0 if dark => theme.muted,
        0 => theme.foreground,
        1 => theme.red,
        2 => theme.green,
        3 => theme.yellow,
        4 => theme.blue,
        5 => theme.magenta,
        6 => theme.cyan,
        7 if dark => theme.foreground,
        7 => theme.muted_foreground,
        8 => theme.muted_foreground,
        // The light variants are meant for areas; as text on a light background they would be hard to read
        9 if dark => theme.red_light,
        9 => theme.red,
        10 if dark => theme.green_light,
        10 => theme.green,
        11 if dark => theme.yellow_light,
        11 => theme.yellow,
        12 if dark => theme.blue_light,
        12 => theme.blue,
        13 if dark => theme.magenta_light,
        13 => theme.magenta,
        14 if dark => theme.cyan_light,
        14 => theme.cyan,
        _ => theme.foreground,
    }
}

fn color(color: Color, theme: &Theme) -> Hsla {
    match color {
        Color::Exact(rgb) => exact(rgb),
        Color::Named(Named::Foreground) => theme.foreground,
        Color::Named(Named::Background) => theme.background,
        Color::Named(Named::Classic(index)) => classic(index, theme),
    }
}

pub(super) fn palette(theme: &Theme) -> Palette {
    Palette {
        foreground: plain(theme.foreground),
        background: plain(theme.background),
        cursor: plain(theme.caret),
        classic: std::array::from_fn(|index| plain(classic(index as u8, theme))),
    }
}

struct Painted {
    quads: Vec<PaintQuad>,
    texts: Vec<(Point<Pixels>, ShapedLine)>,
    arrows: Vec<(Path, Hsla)>,
    /// Over the text, where the cursor is only an outline or a line.
    cursor: Option<PaintQuad>,
    line_height: Pixels,
}

pub(super) fn screen(panel: Entity<PaneView>) -> impl IntoElement {
    let owner = panel.clone();
    canvas(
        move |bounds, window, cx| lay_out(&panel, bounds, window, cx),
        move |bounds, painted: Option<Painted>, window, cx| {
            let focus = owner.read(cx).focus.clone();
            window.handle_input(&focus, ElementInputHandler::new(bounds, owner.clone()), cx);
            let Some(painted) = painted else {
                return;
            };
            window.with_content_mask(Some(gpui_kit::ContentMask { bounds }), |window| {
                for quad in painted.quads {
                    window.paint_quad(quad);
                }
                for (origin, text) in painted.texts {
                    // A glyph that cannot be drawn leaves a gap, which is all that can be done here
                    let _ = text.paint(origin, painted.line_height, TextAlign::Left, None, window, cx);
                }
                for (arrow, color) in painted.arrows {
                    window.paint_path(arrow, color);
                }
                if let Some(cursor) = painted.cursor {
                    window.paint_quad(cursor);
                }
            });
        },
    )
    .size_full()
}

#[derive(Default, Clone, Copy)]
struct Look {
    bold: bool,
    italic: bool,
    underline: bool,
    strikeout: bool,
}

impl Look {
    fn of(run: &Run) -> Self {
        Self {
            bold: run.bold,
            italic: run.italic,
            underline: run.underline,
            strikeout: run.strikeout,
        }
    }
}

/// The font and size of the screen.
struct Pen<'a> {
    font: Font,
    size: Pixels,
    window: &'a Window,
}

impl Pen<'_> {
    /// Whether the font itself has this character. Asking for the glyph does not tell: some systems answer with the
    /// one for unknown characters, and others put a font in its place that only has boxes with question marks.
    fn has(&self, text: &str) -> bool {
        let own = self.window.text_system().resolve_font(&self.font);
        let line = self.shape(text.to_owned(), Hsla::default(), Look::default(), None);
        !line.runs.is_empty()
            && line
                .runs
                .iter()
                .all(|run| run.font_id == own && run.glyphs.iter().all(|glyph| glyph.id.0 != 0))
    }

    /// With a width, every glyph is put into a cell of it.
    fn shape(&self, text: String, color: Hsla, look: Look, width: Option<Pixels>) -> ShapedLine {
        let mut font = self.font.clone();
        if look.bold {
            font.weight = FontWeight::BOLD;
        }
        if look.italic {
            font.style = FontStyle::Italic;
        }
        let style = TextRun {
            len: text.len(),
            font,
            color,
            background_color: None,
            underline: look.underline.then(|| UnderlineStyle {
                thickness: px(1.),
                color: Some(color),
                wavy: false,
            }),
            strikethrough: look.strikeout.then(|| StrikethroughStyle {
                thickness: px(1.),
                color: Some(color),
            }),
        };
        self.window
            .text_system()
            .shape_line(SharedString::from(text), self.size, &[style], width)
    }
}

/// Fills a whole cell, so that nothing shows between it and its neighbors. Glyphs would only be as high as the text.
fn arrow(character: char, area: Bounds<Pixels>) -> Option<Path> {
    let (base, tip) = if character == ARROWS[0] {
        (area.left(), area.right())
    } else {
        (area.right(), area.left())
    };
    let mut path = PathBuilder::fill();
    path.move_to(point(base, area.top()));
    path.line_to(point(tip, area.center().y));
    path.line_to(point(base, area.bottom()));
    path.close();
    path.build().ok()
}

/// A symbol in the font that comes with the application. Its glyphs are squares, so they get two cells where the next
/// one is empty, as prompts leave it, and are made smaller where it is not.
fn symbol(
    pen: &Pen,
    text: String,
    color: Hsla,
    has_space: bool,
    area: Bounds<Pixels>,
) -> (Point<Pixels>, ShapedLine) {
    let room = if has_space {
        area.size.width * 2.
    } else {
        area.size.width
    };
    let pen = Pen {
        font: fonts::symbols(),
        size: pen.size.min(room),
        window: pen.window,
    };
    let line = pen.shape(text, color, Look::default(), None);
    let start = ((room - line.width()) / 2.).max(px(0.));
    (area.origin + point(start, px(0.)), line)
}

fn lay_out(
    panel: &Entity<PaneView>,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) -> Option<Painted> {
    let theme = cx.theme().clone();
    let pen = Pen {
        font: gpui_kit::font(fonts::terminal_family(cx)),
        size: text_size(cx),
        window,
    };
    let sample = pen.shape("0".repeat(10), theme.foreground, Look::default(), None);
    let line_height = (pen.size * LINE_HEIGHT).round();
    let cell = size((sample.width() / 10.).max(px(1.)), line_height.max(px(1.)));

    panel.update(cx, |panel, cx| {
        panel.area = bounds;
        panel.cell = cell;
        panel
            .state
            .update(cx, |state, _| state.set_palette(palette(&theme)));
    });
    let session = panel.read(cx).session(cx)?;
    let count = |length: Pixels, cell: Pixels| (length / cell).floor().clamp(1., 1000.) as u16;
    let has_to_be_fitted = session.resize(Cells {
        columns: count(bounds.size.width, cell.width),
        rows: count(bounds.size.height, cell.height),
        cell: (f32::from(cell.width) as u16, f32::from(cell.height) as u16),
    });
    if has_to_be_fitted {
        let background = session.background();
        let fitted = cx.background_spawn(async move { background.fit() });
        let panel = panel.downgrade();
        cx.spawn(async move |cx| {
            fitted.await;
            let _ = panel.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }
    let frame = match session.frame_now() {
        Some(frame) => {
            let frame = Rc::new(frame);
            panel.update(cx, |panel, _| panel.last = frame.clone());
            frame
        }
        None => panel.read(cx).last.clone(),
    };
    let link = panel.read(cx).link().cloned();
    let focused = panel.read(cx).is_focused(window);
    let composing = panel.read(cx).composing().map(str::to_owned);

    let place = |column: usize, row: usize| {
        bounds.origin + point(cell.width * column as f32, cell.height * row as f32)
    };
    let mut painted = Painted {
        quads: Vec::new(),
        texts: Vec::new(),
        arrows: Vec::new(),
        cursor: None,
        line_height: cell.height,
    };
    let block = frame
        .cursor
        .filter(|cursor| focused && composing.is_none() && cursor.shape == CursorShape::Block);
    for (row, runs) in frame.lines.iter().enumerate() {
        for (ix, run) in runs.iter().enumerate() {
            let area = Bounds::new(
                place(run.columns.start, row),
                size(cell.width * run.columns.len() as f32, cell.height),
            );
            if run.selected {
                painted.quads.push(fill(area, theme.selection));
            } else if run.found {
                painted.quads.push(fill(area, theme.warning.opacity(0.3)));
            } else if run.background != Color::Named(Named::Background) {
                painted.quads.push(fill(area, color(run.background, &theme)));
            }
            let mut front = color(run.color, &theme);
            if run.dim {
                front = front.opacity(DIM);
            }
            if run.text.trim().is_empty() && !(run.underline || run.strikeout) {
                continue;
            }
            // A symbol has a run of its own
            if let Some(character) = run.text.chars().next().filter(|first| fonts::is_symbol(*first)) {
                if ARROWS.contains(&character) {
                    painted
                        .arrows
                        .extend(arrow(character, area).map(|arrow| (arrow, front)));
                    continue;
                }
                if !pen.has(&run.text) {
                    // Blank cells without a color have no run
                    let has_space = runs.get(ix + 1).is_none_or(|next| {
                        next.columns.start > run.columns.end || next.text.starts_with(' ')
                    });
                    let text = run.text.clone();
                    painted.texts.push(symbol(&pen, text, front, has_space, area));
                    continue;
                }
            }
            // Only plain text is held to the grid glyph by glyph; anything else has a run of its own
            let width = run.text.is_ascii().then_some(cell.width);
            let text = pen.shape(run.text.clone(), front, Look::of(run), width);
            painted.texts.push((area.origin, text));
        }
    }
    for (row, columns) in link.iter().flat_map(|link| &link.cells) {
        let start = place(columns.start, *row) + point(px(0.), cell.height - px(1.));
        let line = Bounds::new(start, size(cell.width * columns.len() as f32, px(1.)));
        painted.quads.push(fill(line, theme.link));
    }
    painted.quads.extend(thumb(&frame, bounds, theme.scrollbar_thumb));
    let cursor = frame.cursor.map(|cursor| cursor_area(cursor, cell, &place));
    if let Some((area, cursor)) = cursor.zip(frame.cursor) {
        panel.update(cx, |panel, _| panel.cursor = area);
        if let Some(text) = composing {
            // As input methods mark it everywhere else
            let underlined = Look {
                underline: true,
                ..Look::default()
            };
            let line = pen.shape(text, theme.foreground, underlined, None);
            let covered = Bounds::new(area.origin, size(line.width(), cell.height));
            painted.quads.push(fill(covered, theme.background));
            // What the shell wrote there must not show through
            painted
                .texts
                .retain(|(origin, _)| origin.y != area.origin.y || origin.x < area.origin.x);
            painted.texts.push((area.origin, line));
        } else if !focused {
            painted.cursor = Some(outline(area, theme.caret, BorderStyle::Solid));
        } else if block.is_some() {
            painted.quads.push(fill(area, theme.caret));
            if let Some(under) = character_at(&frame, cursor) {
                let text = pen.shape(under, theme.background, Look::default(), None);
                painted.texts.push((area.origin, text));
            }
        } else {
            let thin = match cursor.shape {
                CursorShape::Underline => Bounds::new(
                    point(area.origin.x, area.bottom() - px(2.)),
                    size(area.size.width, px(2.)),
                ),
                CursorShape::HollowBlock => {
                    painted.cursor = Some(outline(area, theme.caret, BorderStyle::Solid));
                    return Some(painted);
                }
                _ => Bounds::new(area.origin, size(px(2.), area.size.height)),
            };
            painted.cursor = Some(fill(thin, theme.caret));
        }
    }
    Some(painted)
}

/// Where the lines on the screen are among all of them, while the user looks at older ones.
fn thumb(frame: &Frame, bounds: Bounds<Pixels>, color: Hsla) -> Option<PaintQuad> {
    if frame.offset == 0 {
        return None;
    }
    let shown = frame.lines.len() as f32;
    let all = shown + frame.history as f32;
    let height = (bounds.size.height * (shown / all))
        .max(px(THUMB.1))
        .min(bounds.size.height);
    let above = (frame.history - frame.offset.min(frame.history)) as f32 / frame.history as f32;
    let top = bounds.top() + (bounds.size.height - height) * above;
    let area = Bounds::new(
        point(bounds.right() - px(THUMB.0), top),
        size(px(THUMB.0), height),
    );
    Some(fill(area, color))
}

fn cursor_area(
    cursor: Cursor,
    cell: Size<Pixels>,
    place: &impl Fn(usize, usize) -> Point<Pixels>,
) -> Bounds<Pixels> {
    let columns = if cursor.wide { 2. } else { 1. };
    Bounds::new(
        place(cursor.column, cursor.row),
        size(cell.width * columns, cell.height),
    )
}

/// The character below a block cursor, which is painted again in a color that can be read on it.
fn character_at(frame: &Frame, cursor: Cursor) -> Option<String> {
    let runs = frame.lines.get(cursor.row)?;
    let run = runs.iter().find(|run| run.columns.contains(&cursor.column))?;
    if !run.text.is_ascii() {
        return Some(run.text.clone());
    }
    let character = run.text.chars().nth(cursor.column - run.columns.start)?;
    (character != ' ').then(|| character.to_string())
}
