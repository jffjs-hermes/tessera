//! The screen-grid layout: one constant block that says where the world
//! viewport, the message-log column and the bottom HUD panel sit.
//!
//! Everything here is plain geometry, so a panel is described by a [`Rect`] and
//! composing a frame is a constants-only concern. Re-tuning placement (log side
//! or width, panel height, slot width) is a change to these numbers alone.
//!
//! The numbers below are *logical* cells: the accepted placement of every
//! region. The world viewport draws them with tiles in its own profile; the UI
//! draws the same rectangles in its own, denser profile, where one logical cell
//! is [`UI_DENSITY`] cells on each axis ([`dense`], [`Rect::dense`]). Because a
//! UI cell is one glyph, a logical text row carries [`UI_DENSITY`] times the
//! characters at the same accepted position.

/// The world viewport size in cells (the zone is drawn 1:1 into it).
pub const WORLD_W: u32 = 80;
pub const WORLD_H: u32 = 50;

/// The message-log column: always visible to the right of the world viewport.
///
/// The column is 34 cells wide, so its bordered interior is a 32-cell text
/// width — the approved readable band (32..=36) that leaves the 80-cell world
/// viewport untouched. Widening the column widens the whole screen grid
/// (`SCREEN_W`); the renderer scales that grid to the window, so no other
/// number has to move with it.
pub const LOG_W: u32 = 34;
pub const LOG_X: u32 = WORLD_W;

/// The bottom panel: HUD readouts on its first two rows, ability slots below
/// them, and one full-width detail row along the bottom for the long
/// player-facing readouts a narrow slot cannot hold.
pub const PANEL_H: u32 = 7;
pub const PANEL_Y: u32 = WORLD_H;

/// The full screen grid the renderer is sized for.
pub const SCREEN_W: u32 = WORLD_W + LOG_W;
pub const SCREEN_H: u32 = WORLD_H + PANEL_H;

/// How many UI-profile cells one logical cell spans on each axis. The approved
/// density is 2: the UI profile is twice as wide and twice as tall in cells as
/// the logical screen grid, while covering the same area in design pixels (a
/// UI cell is 8px, a world tile 16px).
pub const UI_DENSITY: u32 = 2;

/// One logical cell's coordinate on the UI profile's axis.
pub const fn dense(n: u32) -> u32 {
    n * UI_DENSITY
}

/// The UI profile's cell grid: the logical screen grid at [`UI_DENSITY`].
pub const UI_W: u32 = dense(SCREEN_W);
pub const UI_H: u32 = dense(SCREEN_H);

/// Ability-slot columns along the bottom panel (one column per granted slot).
pub const SLOT_COUNT: usize = 7;
pub const SLOT_W: u32 = 14;

/// Rows inside the bottom panel (the panel border occupies the first and last).
pub const HUD_ROW: u32 = PANEL_Y + 1;
pub const STATUS_ROW: u32 = PANEL_Y + 2;
pub const SLOT_ROW: u32 = PANEL_Y + 3;
pub const SLOT_STATE_ROW: u32 = PANEL_Y + 4;
/// The full-width row under the bar: the long ability readouts (a cooldown in
/// player turns does not fit a fourteen-cell slot) are drawn here.
pub const SLOT_DETAIL_ROW: u32 = PANEL_Y + 5;

/// An axis-aligned cell rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl Rect {
    pub const fn new(x: u32, y: u32, w: u32, h: u32) -> Self {
        Self { x, y, w, h }
    }

    /// Whether the cell is inside the rectangle.
    pub const fn contains(&self, x: u32, y: u32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }

    /// The interior rectangle (border rows/columns excluded); empty when the
    /// rectangle is too small to have one.
    pub const fn inner(&self) -> Self {
        if self.w < 2 || self.h < 2 {
            return Self::new(self.x, self.y, 0, 0);
        }
        Self::new(self.x + 1, self.y + 1, self.w - 2, self.h - 2)
    }

    /// The same rectangle placed on the UI profile: every logical cell is a
    /// [`UI_DENSITY`]-sized block of UI cells, so the region covers the same
    /// area in design pixels and holds twice the cells on each axis.
    pub const fn dense(&self) -> Self {
        Self::new(dense(self.x), dense(self.y), dense(self.w), dense(self.h))
    }
}

/// The world viewport (top-left corner of the screen).
pub const WORLD_RECT: Rect = Rect::new(0, 0, WORLD_W, WORLD_H);
/// The message-log column.
pub const LOG_RECT: Rect = Rect::new(LOG_X, 0, LOG_W, WORLD_H);
/// The bottom HUD / ability panel.
pub const PANEL_RECT: Rect = Rect::new(0, PANEL_Y, SCREEN_W, PANEL_H);

/// The UI profile's whole cell grid: every accepted region at [`UI_DENSITY`].
pub const UI_RECT: Rect = Rect::new(0, 0, UI_W, UI_H);
/// The three accepted regions in UI-profile cells.
pub const WORLD_RECT_UI: Rect = WORLD_RECT.dense();
pub const LOG_RECT_UI: Rect = LOG_RECT.dense();
pub const PANEL_RECT_UI: Rect = PANEL_RECT.dense();

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_three_regions_tile_the_screen_exactly() {
        assert_eq!(WORLD_RECT.w, WORLD_W);
        assert_eq!(LOG_RECT.x, WORLD_RECT.x + WORLD_RECT.w);
        assert_eq!(LOG_RECT.y, WORLD_RECT.y);
        assert_eq!(LOG_RECT.w + WORLD_RECT.w, SCREEN_W);
        assert_eq!(LOG_RECT.h, WORLD_H);
        assert_eq!(PANEL_RECT.y, WORLD_H);
        assert_eq!(PANEL_RECT.w, SCREEN_W);
        assert_eq!(PANEL_RECT.h, PANEL_H);
        let area =
            WORLD_RECT.w * WORLD_RECT.h + LOG_RECT.w * LOG_RECT.h + PANEL_RECT.w * PANEL_RECT.h;
        assert_eq!(area, SCREEN_W * SCREEN_H);
    }

    #[test]
    fn the_log_column_keeps_the_approved_readable_width() {
        // The approved band is a 32-36 cell column; the world viewport keeps
        // its own width, so only the total screen width changes.
        assert!(
            (32..=36).contains(&LOG_W),
            "log column width {LOG_W} is outside the readable 32-36 band"
        );
        assert_eq!(WORLD_W, 80, "the world viewport keeps its 80-cell width");
        assert_eq!(LOG_RECT.inner().w, 32, "the log's text width");
        assert_eq!(LOG_RECT.inner().h + 2, LOG_RECT.h, "the border is not text");
    }

    #[test]
    fn the_ui_grid_is_the_logical_grid_at_the_approved_density() {
        assert_eq!(UI_DENSITY, 2);
        assert_eq!(dense(0), 0);
        assert_eq!(dense(3), 6);
        assert_eq!((UI_W, UI_H), (SCREEN_W * UI_DENSITY, SCREEN_H * UI_DENSITY));
        assert_eq!((UI_W, UI_H), (228, 114), "the shipped 114x57 layout at 2x");
        assert_eq!(UI_RECT, Rect::new(0, 0, 228, 114));
    }

    #[test]
    fn dense_rects_keep_the_accepted_regions_and_double_their_cells() {
        // The same rectangles, expressed in UI-profile cells.
        assert_eq!(WORLD_RECT.dense(), Rect::new(0, 0, 160, 100));
        assert_eq!(LOG_RECT.dense(), Rect::new(160, 0, 68, 100));
        assert_eq!(PANEL_RECT.dense(), Rect::new(0, 100, 228, 14));
        assert_eq!(WORLD_RECT_UI, WORLD_RECT.dense());
        assert_eq!(LOG_RECT_UI, LOG_RECT.dense());
        assert_eq!(PANEL_RECT_UI, PANEL_RECT.dense());
        // The dense regions still tile the screen, now in UI cells.
        let dense_area = WORLD_RECT_UI.w * WORLD_RECT_UI.h
            + LOG_RECT_UI.w * LOG_RECT_UI.h
            + PANEL_RECT_UI.w * PANEL_RECT_UI.h;
        assert_eq!(dense_area, UI_W * UI_H);
        // A dense region contains exactly the doubled logical cells.
        assert!(LOG_RECT_UI.contains(dense(LOG_X), 0));
        assert!(LOG_RECT_UI.contains(dense(SCREEN_W) - 1, dense(WORLD_H) - 1));
        assert!(!LOG_RECT_UI.contains(dense(LOG_X) - 1, 0));
        assert!(!PANEL_RECT_UI.contains(0, dense(PANEL_Y) - 1));
    }

    #[test]
    fn rect_inner_excludes_the_border() {
        let r = Rect::new(4, 5, 6, 3).inner();
        assert_eq!(r, Rect::new(5, 6, 4, 1));
        assert!(Rect::new(0, 0, 1, 1).inner().w == 0);
    }

    #[test]
    fn rect_contains_edges() {
        let r = Rect::new(2, 3, 4, 5);
        assert!(r.contains(2, 3));
        assert!(r.contains(5, 7));
        assert!(!r.contains(6, 7));
        assert!(!r.contains(5, 8));
    }
}
