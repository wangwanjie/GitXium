//! Paints the screen of a terminal cell by cell and tells the shell how many cells there are.

use gitxium_terminal::{Color, Cursor, CursorShape, Frame, Named, Palette, Rgb, Run, Size as Cells};
use gpui_kit::{
    App, BorderStyle, Bounds, ElementInputHandler, Entity, Font, FontStyle, FontWeight, Hsla, IntoElement,
    PaintQuad, Pixels, Point, ShapedLine, SharedString, Size, StrikethroughStyle, Styled as _, TextAlign,
    TextRun, UnderlineStyle, Window, canvas,
    component::{ActiveTheme as _, Theme},
    fill, outline, point, px, size,
};

use super::TerminalPanel;
use crate::{settings::settings, themes::TEXT_SIZES};

/// Height of a line in relation to its text.
const LINE_HEIGHT: f32 = 1.35;
/// Text of programs that ask for a faint color.
const DIM: f32 = 0.6;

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
    /// Over the text, where the cursor is only an outline or a line.
    cursor: Option<PaintQuad>,
    line_height: Pixels,
}

pub(super) fn screen(panel: Entity<TerminalPanel>) -> impl IntoElement {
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

fn font_size(cx: &App) -> Pixels {
    match settings(cx).desktop.terminal_size {
        Some(size) => px(size.clamp(*TEXT_SIZES.start(), *TEXT_SIZES.end())),
        None => cx.theme().mono_font_size,
    }
}

fn lay_out(
    panel: &Entity<TerminalPanel>,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) -> Option<Painted> {
    let theme = cx.theme().clone();
    let pen = Pen {
        font: gpui_kit::font(theme.mono_font_family.clone()),
        size: font_size(cx),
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
    session.resize(Cells {
        columns: count(bounds.size.width, cell.width),
        rows: count(bounds.size.height, cell.height),
        cell: (f32::from(cell.width) as u16, f32::from(cell.height) as u16),
    });
    let frame = session.frame();
    let focused = panel.read(cx).is_focused(window);
    let composing = panel.read(cx).composing().map(str::to_owned);

    let place = |column: usize, row: usize| {
        bounds.origin + point(cell.width * column as f32, cell.height * row as f32)
    };
    let mut painted = Painted {
        quads: Vec::new(),
        texts: Vec::new(),
        cursor: None,
        line_height: cell.height,
    };
    let block = frame
        .cursor
        .filter(|cursor| focused && composing.is_none() && cursor.shape == CursorShape::Block);
    for (row, runs) in frame.lines.iter().enumerate() {
        for run in runs {
            let area = Bounds::new(
                place(run.columns.start, row),
                size(cell.width * run.columns.len() as f32, cell.height),
            );
            if run.selected {
                painted.quads.push(fill(area, theme.selection));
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
            // Only plain text is held to the grid glyph by glyph; anything else has a run of its own
            let width = run.text.is_ascii().then_some(cell.width);
            let text = pen.shape(run.text.clone(), front, Look::of(run), width);
            painted.texts.push((area.origin, text));
        }
    }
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
