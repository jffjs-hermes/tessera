//! Pure cell-composition primitives: a filled rectangle, a text line, a
//! progress bar and a bordered panel.
//!
//! Each function takes data and returns `Vec<Cell>` — no window, no renderer,
//! no state. That is what lets the whole screen model be unit tested headless,
//! and it keeps the shell a pure function of its snapshot.

use tessera_render::Cell;
use tessera_render::atlas::Atlas;

use super::layout::Rect;

/// Normal text.
pub const TEXT: [f32; 4] = [0.86, 0.88, 0.92, 1.0];
/// Dimmed text (inactive slots, hints).
pub const DIM: [f32; 4] = [0.45, 0.48, 0.56, 1.0];
/// Panel border.
pub const BORDER: [f32; 4] = [0.34, 0.39, 0.50, 1.0];
/// Panel background.
pub const PANEL_BG: [f32; 4] = [0.05, 0.06, 0.09, 1.0];
/// A bar's filled portion.
pub const BAR_FG: [f32; 4] = [0.72, 0.26, 0.26, 1.0];
/// A bar's empty portion.
pub const BAR_BG: [f32; 4] = [0.16, 0.10, 0.11, 1.0];

fn glyph(atlas: &Atlas, ch: char) -> u32 {
    atlas.slot(ch)
}

/// One resolved cell.
pub fn cell(x: u32, y: u32, ch: char, fg: [f32; 4], bg: [f32; 4], atlas: &Atlas) -> Cell {
    Cell {
        x,
        y,
        glyph: glyph(atlas, ch),
        fg,
        bg,
    }
}

/// A filled rectangle of space cells.
pub fn fill(rect: Rect, bg: [f32; 4], atlas: &Atlas) -> Vec<Cell> {
    let mut out = Vec::with_capacity((rect.w * rect.h) as usize);
    for y in rect.y..rect.y + rect.h {
        for x in rect.x..rect.x + rect.w {
            out.push(cell(x, y, ' ', TEXT, bg, atlas));
        }
    }
    out
}

/// One line of text starting at `(x, y)` in UI-profile cells, clipped to
/// `max_chars` characters and to the UI grid's right edge. Newlines and other
/// control characters are replaced by spaces so a log line can never leak a
/// non-printable glyph.
pub fn text_line(
    x: u32,
    y: u32,
    max_chars: u32,
    text: &str,
    fg: [f32; 4],
    bg: [f32; 4],
    atlas: &Atlas,
) -> Vec<Cell> {
    let limit = max_chars.min(super::layout::UI_W.saturating_sub(x));
    let mut out = Vec::new();
    for (i, ch) in text.chars().take(limit as usize).enumerate() {
        let ch = if ch.is_control() { ' ' } else { ch };
        out.push(cell(x + i as u32, y, ch, fg, bg, atlas));
    }
    out
}

/// A horizontal bar `width` cells wide: `ratio` of it filled (`0.0..=1.0`).
/// The filled count rounds to nearest and clamps, so `0.0` is empty, `1.0` is
/// full, and no ratio can overflow the bar.
pub fn bar(
    x: u32,
    y: u32,
    width: u32,
    ratio: f64,
    fg: [f32; 4],
    bg: [f32; 4],
    atlas: &Atlas,
) -> Vec<Cell> {
    let clamped = if ratio.is_finite() {
        ratio.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let filled = (clamped * width as f64).round() as u32;
    let mut out = Vec::with_capacity(width as usize);
    for i in 0..width {
        let (ch, bg) = if i < filled { ('█', fg) } else { ('░', bg) };
        out.push(cell(x + i, y, ch, fg, bg, atlas));
    }
    out
}

/// A panel: filled background, a box-drawing border and an optional title
/// framed into the top border (starting two cells in, so the corners stay
/// clean).
pub fn panel(rect: Rect, title: &str, atlas: &Atlas) -> Vec<Cell> {
    let mut out = fill(rect, PANEL_BG, atlas);
    if rect.w < 2 || rect.h < 2 {
        return out;
    }
    let (x0, y0) = (rect.x, rect.y);
    let (x1, y1) = (rect.x + rect.w - 1, rect.y + rect.h - 1);
    for x in x0..=x1 {
        out.push(cell(x, y0, '─', BORDER, PANEL_BG, atlas));
        out.push(cell(x, y1, '─', BORDER, PANEL_BG, atlas));
    }
    for y in y0..=y1 {
        out.push(cell(x0, y, '│', BORDER, PANEL_BG, atlas));
        out.push(cell(x1, y, '│', BORDER, PANEL_BG, atlas));
    }
    out.push(cell(x0, y0, '┌', BORDER, PANEL_BG, atlas));
    out.push(cell(x1, y0, '┐', BORDER, PANEL_BG, atlas));
    out.push(cell(x0, y1, '└', BORDER, PANEL_BG, atlas));
    out.push(cell(x1, y1, '┘', BORDER, PANEL_BG, atlas));
    if !title.is_empty() {
        out.extend(text_line(
            x0 + 2,
            y0,
            rect.w.saturating_sub(4),
            title,
            TEXT,
            PANEL_BG,
            atlas,
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::ui_chars;

    fn atlas() -> Atlas {
        Atlas::build(&ui_chars())
    }

    fn glyph_at(cells: &[Cell], x: u32, y: u32) -> Option<u32> {
        cells
            .iter()
            .rev()
            .find(|c| c.x == x && c.y == y)
            .map(|c| c.glyph)
    }

    #[test]
    fn fill_covers_exactly_the_rectangle() {
        let cells = fill(Rect::new(3, 4, 5, 2), PANEL_BG, &atlas());
        assert_eq!(cells.len(), 10);
        for c in &cells {
            assert!(c.x >= 3 && c.x < 8 && c.y >= 4 && c.y < 6);
        }
        // Deterministic order: row-major.
        assert_eq!((cells[0].x, cells[0].y), (3, 4));
        assert_eq!((cells[9].x, cells[9].y), (7, 5));
    }

    #[test]
    fn text_line_clips_at_the_requested_width_and_the_ui_grid_edge() {
        let a = atlas();
        let cells = text_line(0, 0, 5, "abcdefg", TEXT, PANEL_BG, &a);
        assert_eq!(cells.len(), 5);
        assert_eq!(cells[0].glyph, a.slot('a'));
        assert_eq!(cells[4].glyph, a.slot('e'));
        // Near the right edge the UI grid bound wins over max_chars.
        let edge = text_line(
            crate::ui::layout::UI_W - 2,
            0,
            10,
            "abc",
            TEXT,
            PANEL_BG,
            &a,
        );
        assert_eq!(edge.len(), 2);
    }

    #[test]
    fn text_line_replaces_control_characters() {
        let a = atlas();
        let cells = text_line(0, 0, 4, "a\nb\tc", TEXT, PANEL_BG, &a);
        assert_eq!(cells[1].glyph, a.slot(' '));
        assert_eq!(cells[3].glyph, a.slot(' '));
    }

    #[test]
    fn bar_rounds_and_clamps_the_filled_span() {
        let a = atlas();
        let full = bar(0, 0, 10, 1.0, BAR_FG, BAR_BG, &a);
        assert!(full.iter().all(|c| c.glyph == a.slot('█')));
        let empty = bar(0, 0, 10, 0.0, BAR_FG, BAR_BG, &a);
        assert!(empty.iter().all(|c| c.glyph == a.slot('░')));
        let half = bar(0, 0, 10, 0.5, BAR_FG, BAR_BG, &a);
        assert_eq!(half.iter().filter(|c| c.glyph == a.slot('█')).count(), 5);
        // Out-of-range and non-finite ratios clamp instead of overflowing.
        assert!(
            bar(0, 0, 10, 9.0, BAR_FG, BAR_BG, &a)
                .iter()
                .all(|c| c.glyph == a.slot('█'))
        );
        assert!(
            bar(0, 0, 10, f64::NAN, BAR_FG, BAR_BG, &a)
                .iter()
                .all(|c| c.glyph == a.slot('░'))
        );
    }

    #[test]
    fn panel_draws_a_closed_border_with_a_framed_title() {
        let a = atlas();
        let rect = Rect::new(0, 0, 8, 3);
        let cells = panel(rect, "LOG", &a);
        assert_eq!(glyph_at(&cells, 0, 0), Some(a.slot('┌')));
        assert_eq!(glyph_at(&cells, 7, 0), Some(a.slot('┐')));
        assert_eq!(glyph_at(&cells, 0, 2), Some(a.slot('└')));
        assert_eq!(glyph_at(&cells, 7, 2), Some(a.slot('┘')));
        assert_eq!(glyph_at(&cells, 0, 1), Some(a.slot('│')));
        assert_eq!(glyph_at(&cells, 7, 1), Some(a.slot('│')));
        // Title sits two cells in on the top border.
        assert_eq!(glyph_at(&cells, 2, 0), Some(a.slot('L')));
        assert_eq!(glyph_at(&cells, 4, 0), Some(a.slot('G')));
    }
}
