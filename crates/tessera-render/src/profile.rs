//! Two independent render profiles sharing one surface.
//!
//! The world is a tile grid drawn at its historical pixel size; the UI is its
//! own denser grid drawn from the same glyph atlas. Each profile owns its grid,
//! its cell size and its origin inside a shared *frame* (design pixels), and the
//! frame is fitted into the window as a whole, uniformly, so a cell in either
//! profile keeps its shape and its relationship to the other profile at every
//! window size. Nothing here touches the GPU: the mapping is pure integer pixel
//! arithmetic, which is what the renderer writes into its per-pass uniforms and
//! what the tests below pin down.

/// An integer pixel rectangle in surface space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhysicalRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl PhysicalRect {
    pub const fn new(x: u32, y: u32, w: u32, h: u32) -> Self {
        Self { x, y, w, h }
    }

    /// An empty rectangle at the origin: what every mapping returns for a
    /// zero-sized surface or an empty cell.
    pub const EMPTY: Self = Self::new(0, 0, 0, 0);

    pub const fn right(&self) -> u32 {
        self.x + self.w
    }

    pub const fn bottom(&self) -> u32 {
        self.y + self.h
    }

    pub const fn is_empty(&self) -> bool {
        self.w == 0 || self.h == 0
    }

    /// The geometric center, in pixels.
    pub fn center(&self) -> (f32, f32) {
        (
            self.x as f32 + self.w as f32 / 2.0,
            self.y as f32 + self.h as f32 / 2.0,
        )
    }

    /// The overlapping part of two rectangles, or `None` when they only touch
    /// or miss each other entirely.
    pub fn intersect(&self, other: &Self) -> Option<Self> {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        if right <= x || bottom <= y {
            return None;
        }
        Some(Self::new(x, y, right - x, bottom - y))
    }

    pub fn overlaps(&self, other: &Self) -> bool {
        self.intersect(other).is_some()
    }
}

/// One profile's geometry: where its grid starts inside the frame, how many
/// cells it has, and how large a cell is in design pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProfileGeometry {
    pub origin: (u32, u32),
    pub grid: (u32, u32),
    pub cell_px: u32,
}

impl ProfileGeometry {
    pub const fn new(origin: (u32, u32), grid: (u32, u32), cell_px: u32) -> Self {
        Self {
            origin,
            grid,
            cell_px,
        }
    }

    /// A profile that draws nothing (used for the world-only compatibility
    /// wrapper, which has no UI pass).
    pub const EMPTY: Self = Self::new((0, 0), (0, 0), 1);

    /// The profile's size in design pixels.
    pub const fn pixel_size(&self) -> (u32, u32) {
        (self.grid.0 * self.cell_px, self.grid.1 * self.cell_px)
    }

    /// The frame-space extent of the profile (origin plus size).
    pub const fn extent(&self) -> (u32, u32) {
        let size = self.pixel_size();
        (self.origin.0 + size.0, self.origin.1 + size.1)
    }

    /// The number of cells, i.e. the instance capacity a layer needs.
    pub const fn area(&self) -> usize {
        (self.grid.0 as usize) * (self.grid.1 as usize)
    }

    pub const fn is_empty(&self) -> bool {
        self.grid.0 == 0 || self.grid.1 == 0
    }
}

/// Which profile a pass draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileKind {
    World,
    Ui,
}

impl ProfileKind {
    /// Index into the renderer's per-profile state.
    pub const fn index(self) -> usize {
        match self {
            Self::World => 0,
            Self::Ui => 1,
        }
    }
}

/// The world tile grid: 80x50 tiles at 16 design pixels per tile.
pub const fn world_profile() -> ProfileGeometry {
    ProfileGeometry::new((0, 0), (80, 50), 16)
}

/// The approved logical UI design, in cells, before density is applied.
pub const UI_LOGICAL_GRID: (u32, u32) = (114, 56);

/// A UI profile for an arbitrary `logical` design grid at `density`: each
/// logical cell is `density` cells wide, and a cell is 8 design pixels (one
/// glyph) regardless of density.
///
/// Migrating callers should pass the design they actually compose rather than
/// the approved constant, e.g. the shipped 114x57 shell (80 world + 34 log
/// columns, 50 world + 7 panel rows):
///
/// ```
/// # use tessera_render::profile::*;
/// let shipped = ui_profile_custom((114, 57), 2);
/// assert_eq!(shipped.grid, (228, 114));
/// ```
pub const fn ui_profile_custom(logical: (u32, u32), density: u32) -> ProfileGeometry {
    ProfileGeometry::new((0, 0), (logical.0 * density, logical.1 * density), 8)
}

/// The approved logical UI design at `density`. A convenience wrapper over
/// [`ui_profile_custom`] that pins the 114x56 design grid; at the approved
/// density of 2 the grid is 228x112 and exactly covers the 80x50 world frame.
pub const fn ui_profile(density: u32) -> ProfileGeometry {
    ui_profile_custom(UI_LOGICAL_GRID, density)
}

/// The approved UI density: two UI cells per world tile edge.
pub const APPROVED_UI_DENSITY: u32 = 2;

/// The approved pair: tile world plus 2x-density UI.
pub const fn approved() -> Profiles {
    Profiles::new(world_profile(), ui_profile(APPROVED_UI_DENSITY))
}

/// The world and UI geometries drawn into one frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Profiles {
    pub world: ProfileGeometry,
    pub ui: ProfileGeometry,
}

impl Profiles {
    pub const fn new(world: ProfileGeometry, ui: ProfileGeometry) -> Self {
        Self { world, ui }
    }

    /// A single-profile set: the historical tile grid and nothing else. UI
    /// callers that have not migrated to the dual-profile path use this.
    pub const fn single(grid: (u32, u32), cell_px: u32) -> Self {
        Self::new(
            ProfileGeometry::new((0, 0), grid, cell_px),
            ProfileGeometry::EMPTY,
        )
    }

    /// The design-pixel size of the frame both profiles must fit into.
    pub const fn frame_size(&self) -> (u32, u32) {
        let w = self.world.extent();
        let u = self.ui.extent();
        (
            if w.0 > u.0 { w.0 } else { u.0 },
            if w.1 > u.1 { w.1 } else { u.1 },
        )
    }

    /// Instance capacities, in cells, for the world and UI layers.
    pub const fn capacities(&self) -> (usize, usize) {
        (self.world.area(), self.ui.area())
    }

    /// The passes a frame draws, in submission order: the world first (it
    /// clears the surface), then the UI on top of it. An empty UI profile
    /// contributes no pass.
    pub fn pass_order(&self) -> &'static [ProfileKind] {
        if self.ui.is_empty() {
            &[ProfileKind::World]
        } else {
            &[ProfileKind::World, ProfileKind::Ui]
        }
    }
}

impl Default for Profiles {
    fn default() -> Self {
        Self::single((80, 50), 8)
    }
}

/// How the shared frame is fitted into the surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FitPolicy {
    /// The historical single-grid behavior: the largest integer scale at least
    /// 1, anchored at the top-left. A surface smaller than the frame clips the
    /// bottom-right of the content instead of shrinking it.
    LegacyFit,
    /// Uniform scale for the whole frame, centered with letterbox bars on the
    /// leftover surface. Integer scale when it fits at 1x or more, fractional
    /// when the window is smaller than the frame.
    Letterbox,
}

/// The whole-frame fit for one surface size. Shared by every profile, which is
/// what keeps their relative geometry fixed across resizes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameView {
    pub surface: (u32, u32),
    pub frame: (u32, u32),
    /// Uniform scale: 1.0 means one design pixel per physical pixel.
    pub scale: f32,
    /// Letterbox origin of the scaled frame, in whole pixels.
    pub origin: (u32, u32),
    /// The scaled frame size, in whole pixels.
    pub content: (u32, u32),
}

impl FrameView {
    /// An empty view: no surface, no frame, nothing maps anywhere.
    pub const EMPTY: Self = Self {
        surface: (0, 0),
        frame: (0, 0),
        scale: 0.0,
        origin: (0, 0),
        content: (0, 0),
    };

    /// Fit `frame` into `surface` under `policy`.
    pub fn fit(frame: (u32, u32), surface: (u32, u32), policy: FitPolicy) -> Self {
        if frame.0 == 0 || frame.1 == 0 || surface.0 == 0 || surface.1 == 0 {
            return Self {
                surface,
                frame,
                ..Self::EMPTY
            };
        }
        let raw = (surface.0 as f32 / frame.0 as f32).min(surface.1 as f32 / frame.1 as f32);
        let scale = match policy {
            // Largest integer scale that fits; never below 1, so a too-small
            // window clips rather than blurs the text grid.
            FitPolicy::LegacyFit => raw.floor().max(1.0),
            FitPolicy::Letterbox if raw >= 1.0 => raw.floor(),
            FitPolicy::Letterbox => raw,
        };
        let content = (scale_px(frame.0, scale), scale_px(frame.1, scale));
        let origin = match policy {
            FitPolicy::LegacyFit => (0, 0),
            FitPolicy::Letterbox => (
                surface.0.saturating_sub(content.0) / 2,
                surface.1.saturating_sub(content.1) / 2,
            ),
        };
        Self {
            surface,
            frame,
            scale,
            origin,
            content,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.scale <= 0.0 || self.surface.0 == 0 || self.surface.1 == 0
    }

    /// The surface rectangle every profile is clipped to.
    pub fn clip(&self) -> PhysicalRect {
        PhysicalRect::new(0, 0, self.surface.0, self.surface.1)
    }

    /// The scaled frame inside the surface, i.e. the content area without the
    /// letterbox bars. Empty for an empty view.
    pub fn content_rect(&self) -> PhysicalRect {
        if self.is_empty() {
            return PhysicalRect::EMPTY;
        }
        PhysicalRect::new(self.origin.0, self.origin.1, self.content.0, self.content.1)
    }

    /// Whether a physical point lands on the scaled frame. Points in the
    /// letterbox bars belong to no profile and are rejected here, which is what
    /// keeps pointer hit testing honest at small or off-ratio windows.
    pub fn contains(&self, point: (f32, f32)) -> bool {
        if self.is_empty() || !point.0.is_finite() || !point.1.is_finite() {
            return false;
        }
        let content = self.content_rect();
        point.0 >= content.x as f32
            && point.1 >= content.y as f32
            && point.0 < content.right() as f32
            && point.1 < content.bottom() as f32
    }

    /// One profile's mapping inside this fit.
    pub fn profile(&self, geometry: &ProfileGeometry) -> ProfileView {
        ProfileView {
            geometry: *geometry,
            frame: *self,
        }
    }
}

impl Profiles {
    /// Fit this profile set into a surface. `view.profile(&self.world)` and
    /// `view.profile(&self.ui)` then map cells to physical rectangles.
    pub fn view(&self, surface: (u32, u32), policy: FitPolicy) -> FrameView {
        FrameView::fit(self.frame_size(), surface, policy)
    }

    /// Which profile a physical point belongs to, for pointer hit testing.
    ///
    /// Profiles are consulted in draw order: the world grid first, then the UI
    /// grid. The shipped layout places the log column and HUD panel outside the
    /// world grid, so panel points fall through to the UI and map points resolve
    /// to their tile. The UI grid spans the whole frame (that is what lets
    /// dialogs and targeting previews draw over world cells), so a caller that
    /// routes input to an overlay asks [`ProfileView::cell_at`] for the UI
    /// profile directly instead of relying on this precedence.
    ///
    /// Points in the letterbox bars or past both grids resolve to `None`.
    pub fn hit(&self, view: &FrameView, point: (f32, f32)) -> Option<(ProfileKind, (u32, u32))> {
        for kind in [ProfileKind::World, ProfileKind::Ui] {
            let geometry = match kind {
                ProfileKind::Ui => self.ui,
                ProfileKind::World => self.world,
            };
            if geometry.is_empty() {
                continue;
            }
            if let Some(cell) = view.profile(&geometry).cell_at(point) {
                return Some((kind, cell));
            }
        }
        None
    }
}

/// A profile's cell-to-pixel mapping for one frame fit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProfileView {
    geometry: ProfileGeometry,
    frame: FrameView,
}

impl ProfileView {
    pub fn geometry(&self) -> &ProfileGeometry {
        &self.geometry
    }

    pub fn grid(&self) -> (u32, u32) {
        self.geometry.grid
    }

    /// Physical size of one cell (8.0 or 16.0 at scale 1).
    pub fn cell_px(&self) -> f32 {
        self.geometry.cell_px as f32 * self.frame.scale
    }

    /// Physical origin of cell (0,0): the frame's letterbox origin plus the
    /// profile's own offset inside the frame.
    pub fn origin(&self) -> (u32, u32) {
        let off = (
            scale_px(self.geometry.origin.0, self.frame.scale),
            scale_px(self.geometry.origin.1, self.frame.scale),
        );
        (self.frame.origin.0 + off.0, self.frame.origin.1 + off.1)
    }

    /// The profile's full physical extent (may extend past the surface).
    pub fn pixel_size(&self) -> (u32, u32) {
        let (w, h) = self.geometry.pixel_size();
        (scale_px(w, self.frame.scale), scale_px(h, self.frame.scale))
    }

    /// The profile's full physical rectangle, positioned at its origin.
    pub fn bounds(&self) -> PhysicalRect {
        let (x, y) = self.origin();
        let (w, h) = self.pixel_size();
        PhysicalRect::new(x, y, w, h)
    }

    /// The physical rectangle of one cell, unclipped. Edges are rounded from
    /// the scaled coordinates so adjacent cells stay flush (no seams, no
    /// overlap) at fractional scales. Empty for an empty surface.
    pub fn rect(&self, x: u32, y: u32) -> PhysicalRect {
        if self.frame.is_empty() {
            return PhysicalRect::EMPTY;
        }
        let (ox, oy) = self.origin();
        let cell = self.cell_px();
        let x0 = ox + scale_px(x, self.frame.scale * self.geometry.cell_px as f32);
        let y0 = oy + scale_px(y, self.frame.scale * self.geometry.cell_px as f32);
        // Use the scaled cell edge, not `cell` rounded once, so a run of cells
        // tiles exactly: cell n ends where cell n+1 begins.
        let x1 = ox + scale_px(x + 1, self.frame.scale * self.geometry.cell_px as f32);
        let y1 = oy + scale_px(y + 1, self.frame.scale * self.geometry.cell_px as f32);
        let w = x1.saturating_sub(x0).max(if cell > 0.0 { 1 } else { 0 });
        let h = y1.saturating_sub(y0).max(if cell > 0.0 { 1 } else { 0 });
        PhysicalRect::new(x0, y0, w, h)
    }

    /// One cell clipped to the surface; `None` when it is entirely off-surface.
    pub fn visible_rect(&self, x: u32, y: u32) -> Option<PhysicalRect> {
        self.rect(x, y).intersect(&self.frame.clip())
    }

    /// The half-open cell ranges that intersect the surface, as `(cols, rows)`.
    /// A renderer can use this to skip building cells that would not be seen.
    pub fn visible_cells(&self) -> (std::ops::Range<u32>, std::ops::Range<u32>) {
        let cell = self.cell_px();
        let (ox, oy) = self.origin();
        (
            visible_axis(ox, cell, self.frame.surface.0, self.geometry.grid.0),
            visible_axis(oy, cell, self.frame.surface.1, self.geometry.grid.1),
        )
    }

    /// Whether a physical point lands on one of this profile's cells. Points in
    /// the letterbox bars, past the grid, or on an empty frame are rejected.
    pub fn contains(&self, point: (f32, f32)) -> bool {
        self.cell_at(point).is_some()
    }

    /// The inverse of [`Self::rect`]: the cell under a physical point.
    ///
    /// Returns `None` for points in the letterbox bars, outside this profile's
    /// own grid, and for empty (zero-sized) frames. A cell's own rectangle
    /// always maps back to that cell, fractional-scale edges included.
    pub fn cell_at(&self, point: (f32, f32)) -> Option<(u32, u32)> {
        if self.frame.is_empty() || !self.frame.contains(point) {
            return None;
        }
        Some((self.cell_axis(point.0, 0)?, self.cell_axis(point.1, 1)?))
    }

    /// One axis of [`Self::cell_at`]: the cell whose rounded physical span
    /// contains `p`. The index comes from the unrounded design coordinate and is
    /// then nudged to agree with the forward-rounded edges, so `rect` and
    /// `cell_at` never disagree by a pixel at a cell boundary.
    fn cell_axis(&self, p: f32, axis: usize) -> Option<u32> {
        let cells = if axis == 0 {
            self.geometry.grid.0
        } else {
            self.geometry.grid.1
        };
        let origin = if axis == 0 {
            self.origin().0
        } else {
            self.origin().1
        };
        let scaled = self.frame.scale * self.geometry.cell_px as f32;
        if cells == 0 || scaled <= 0.0 {
            return None;
        }
        let edge = |index: u32| origin + scale_px(index, scaled);
        let rel = p - origin as f32;
        if rel < 0.0 {
            return None;
        }
        let mut index = (rel / scaled).floor() as u32;
        if index >= cells {
            index = cells - 1;
        }
        while index + 1 < cells && (edge(index + 1) as f32) <= p {
            index += 1;
        }
        while index > 0 && (edge(index) as f32) > p {
            index -= 1;
        }
        if (edge(index) as f32) > p || (edge(index + 1) as f32) <= p {
            return None;
        }
        Some(index)
    }
}

/// Round a design-space extent scaled by `scale` to whole pixels.
fn scale_px(design: u32, scale: f32) -> u32 {
    (design as f32 * scale).round() as u32
}

/// The cells of one axis whose physical span intersects `0..surface`.
fn visible_axis(origin: u32, cell: f32, surface: u32, cells: u32) -> std::ops::Range<u32> {
    if cell <= 0.0 || surface == 0 || cells == 0 {
        return 0..0;
    }
    let first = (0.0 - origin as f32) / cell;
    let end = (surface as f32 - origin as f32) / cell;
    let start = if first <= 0.0 { 0 } else { first.ceil() as u32 };
    let end = if end <= 0.0 { 0 } else { end.ceil() as u32 };
    let start = start.min(cells);
    let end = end.min(cells);
    if start >= end { 0..0 } else { start..end }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LARGE: (u32, u32) = (1920, 1080);

    /// The smallest rectangle covering another one (region descriptions only).
    fn covering(a: PhysicalRect, b: PhysicalRect) -> PhysicalRect {
        let x = a.x.min(b.x);
        let y = a.y.min(b.y);
        let right = a.right().max(b.right());
        let bottom = a.bottom().max(b.bottom());
        PhysicalRect::new(x, y, right - x, bottom - y)
    }

    #[test]
    fn approved_profiles_are_the_114x56_design_at_2x() {
        let p = approved();
        assert_eq!(p.world.grid, (80, 50));
        assert_eq!(p.world.cell_px, 16);
        assert_eq!(p.ui.grid, (228, 112), "114x56 logical at 2x density");
        assert_eq!(p.ui.cell_px, 8);
        assert_eq!(p.frame_size(), (1824, 896));
        assert_eq!(p.capacities(), (4000, 25536));
    }

    #[test]
    fn custom_ui_profile_renders_the_shipped_114x57_shell_at_2x() {
        // The shipped app shell composes 114x57 (34 log columns beside the
        // 80-tile world, 7 panel rows under the 50-tile world). The migration
        // slice must be able to express that without editing this crate.
        let shipped = ui_profile_custom((114, 57), 2);
        assert_eq!(shipped.grid, (228, 114));
        assert_eq!(shipped.cell_px, 8);
        assert_eq!(shipped.pixel_size(), (1824, 912));
        // It is one row taller than the approved design and otherwise identical.
        let approved_ui = ui_profile(APPROVED_UI_DENSITY);
        assert_eq!(shipped.grid.0, approved_ui.grid.0);
        assert_eq!(shipped.grid.1, approved_ui.grid.1 + 2, "one logical row");

        // Both logical grids map cleanly, keep the world viewport invariant and
        // never overlap it, so neither choice disturbs the tile pass.
        for logical in [UI_LOGICAL_GRID, (114, 57)] {
            let p = Profiles::new(world_profile(), ui_profile_custom(logical, 2));
            assert_eq!(p.pass_order(), &[ProfileKind::World, ProfileKind::Ui]);
            let v = p.view((1920, 1080), FitPolicy::Letterbox);
            assert_eq!(v.scale, 1.0, "logical {logical:?} should fit at 1x");
            let world = v.profile(&p.world);
            let ui = v.profile(&p.ui);
            let viewport = world.bounds();
            assert_eq!((viewport.w, viewport.h), (1280, 800));

            // The log column abuts the world's right edge, the panel its bottom.
            let log = covering(
                ui.rect(80 * 2, 0),
                ui.rect(logical.0 * 2 - 1, logical.1 * 2 - 1),
            );
            let hud = covering(
                ui.rect(0, 50 * 2),
                ui.rect(logical.0 * 2 - 1, logical.1 * 2 - 1),
            );
            assert_eq!(log.x, viewport.right(), "log starts at the world edge");
            assert_eq!(hud.y, viewport.bottom(), "panel starts at the world edge");
            assert!(
                !viewport.overlaps(&log),
                "log overlaps the world ({logical:?})"
            );
            assert!(
                !viewport.overlaps(&hud),
                "HUD overlaps the world ({logical:?})"
            );
            // ...and the last UI row/column is reachable, not clipped by the frame.
            assert_eq!(
                ui.rect(logical.0 * 2 - 1, logical.1 * 2 - 1).right(),
                ui.bounds().right()
            );
            assert_eq!(ui.rect(0, logical.1 * 2 - 1).bottom(), ui.bounds().bottom());
        }
    }

    #[test]
    fn ui_cell_is_half_a_world_tile() {
        let p = approved();
        let view = p.view((1824, 896), FitPolicy::Letterbox);
        assert_eq!(view.scale, 1.0);
        let world = view.profile(&p.world);
        let ui = view.profile(&p.ui);
        assert_eq!(world.cell_px(), 16.0);
        assert_eq!(ui.cell_px(), 8.0);
        assert_eq!(world.rect(0, 0), PhysicalRect::new(0, 0, 16, 16));
        assert_eq!(ui.rect(0, 0), PhysicalRect::new(0, 0, 8, 8));
        // Two UI cells sit on one world tile edge.
        assert_eq!(ui.rect(1, 0).right(), world.rect(0, 0).right());
    }

    #[test]
    fn world_geometry_is_independent_of_ui_density() {
        // Both densities fit at scale 1 in this window, so any change to the
        // world's pixel size or internal spacing would be a coupling bug, not a
        // fit effect. Only the shared frame origin (where the letterboxed frame
        // sits) may differ, because a denser UI frame is larger.
        let sparse = Profiles::new(world_profile(), ui_profile(1));
        let dense = Profiles::new(world_profile(), ui_profile(2));
        let a = sparse.view(LARGE, FitPolicy::Letterbox);
        let b = dense.view(LARGE, FitPolicy::Letterbox);
        assert_eq!(a.scale, 1.0);
        assert_eq!(b.scale, 1.0);
        let wa = a.profile(&sparse.world);
        let wb = b.profile(&dense.world);
        let rel = |view: &FrameView, r: PhysicalRect| {
            (r.x - view.origin.0, r.y - view.origin.1, r.w, r.h)
        };
        for (x, y) in [(0, 0), (40, 25), (79, 49)] {
            assert_eq!(
                rel(&a, wa.rect(x, y)),
                rel(&b, wb.rect(x, y)),
                "world cell ({x},{y}) moved inside the frame"
            );
            assert_eq!(wa.rect(x, y).w, wb.rect(x, y).w);
            assert_eq!(wa.rect(x, y).h, wb.rect(x, y).h);
        }
        assert_eq!(wa.cell_px(), 16.0);
        assert_eq!(wb.cell_px(), 16.0);
        assert_eq!(wa.pixel_size(), (1280, 800));
        assert_eq!(
            wb.pixel_size(),
            (1280, 800),
            "the world viewport is not rescaled"
        );
        assert_eq!(wb.rect(79, 49).right() - wb.origin().0, 1280);
    }

    #[test]
    fn letterbox_centers_a_small_window() {
        let p = approved();
        let v = p.view((1200, 700), FitPolicy::Letterbox);
        assert!(v.scale < 1.0);
        assert_eq!(v.content, (1200, 589));
        assert_eq!(v.origin, (0, 55));
        let world = v.profile(&p.world);
        assert_eq!(world.rect(0, 0).y, 55);
        assert!(world.rect(0, 0).h >= 10);
    }

    #[test]
    fn resize_keeps_one_uniform_scale_for_both_profiles() {
        let p = approved();
        let big = p.view(LARGE, FitPolicy::Letterbox);
        assert_eq!(big.scale, 1.0);
        assert_eq!(big.content, (1824, 896));
        assert_eq!(big.origin, (48, 92));

        let bigger = p.view((4096, 2304), FitPolicy::Letterbox);
        assert_eq!(bigger.scale, 2.0, "integer upscale keeps glyphs crisp");
        assert_eq!(bigger.content, (3648, 1792));
        assert_eq!(bigger.origin, (224, 256));

        let world = bigger.profile(&p.world);
        assert_eq!(world.cell_px(), 32.0);
        assert_eq!(
            world.rect(1, 1),
            PhysicalRect::new(224 + 32, 256 + 32, 32, 32)
        );
    }

    #[test]
    fn legacy_fit_matches_the_historical_single_grid_mapping() {
        // The compatibility wrapper: one 114x57 grid of 8px glyphs, integer
        // fit at least 1, anchored top-left.
        let p = Profiles::single((114, 57), 8);
        assert_eq!(p.pass_order(), &[ProfileKind::World]);
        let v = p.view((1920, 1080), FitPolicy::LegacyFit);
        assert_eq!(v.scale, 2.0);
        assert_eq!(v.origin, (0, 0));
        let world = v.profile(&p.world);
        assert_eq!(world.rect(0, 0), PhysicalRect::new(0, 0, 16, 16));
        assert_eq!(world.rect(113, 56).right(), 1824);
        assert_eq!(world.rect(113, 56).bottom(), 912);
    }

    #[test]
    fn clipping_bounds_the_visible_cells() {
        let p = approved();
        let v = p.view((640, 400), FitPolicy::LegacyFit);
        assert_eq!(v.scale, 1.0, "legacy fit never shrinks below 1");
        let world = v.profile(&p.world);
        assert_eq!(
            world.visible_rect(39, 24),
            Some(PhysicalRect::new(624, 384, 16, 16))
        );
        assert_eq!(world.visible_rect(40, 0), None, "just off the right edge");
        assert_eq!(world.visible_rect(0, 25), None, "just off the bottom edge");
        let (cols, rows) = world.visible_cells();
        assert_eq!((cols.start, cols.end), (0, 40));
        assert_eq!((rows.start, rows.end), (0, 25));
    }

    #[test]
    fn zero_sized_surfaces_map_nothing() {
        let p = approved();
        for surface in [(0, 0), (0, 500), (500, 0)] {
            let v = p.view(surface, FitPolicy::Letterbox);
            assert!(v.is_empty(), "surface {surface:?}");
            assert_eq!(v.scale, 0.0);
            assert_eq!(v.origin, (0, 0));
            assert_eq!(v.content, (0, 0));
            let world = v.profile(&p.world);
            assert_eq!(world.rect(0, 0), PhysicalRect::EMPTY);
            assert_eq!(world.visible_rect(0, 0), None);
            let (cols, rows) = world.visible_cells();
            assert_eq!(cols, 0..0);
            assert_eq!(rows, 0..0);
        }
        // An empty frame is equally inert.
        let empty = Profiles::new(ProfileGeometry::EMPTY, ProfileGeometry::EMPTY);
        assert!(empty.view(LARGE, FitPolicy::Letterbox).is_empty());
        assert_eq!(empty.pass_order(), &[ProfileKind::World]);
    }

    #[test]
    fn pass_order_is_world_then_ui() {
        let p = approved();
        assert_eq!(p.pass_order(), &[ProfileKind::World, ProfileKind::Ui]);
        assert_eq!(ProfileKind::World.index(), 0);
        assert_eq!(ProfileKind::Ui.index(), 1);
    }

    #[test]
    fn ui_log_and_hud_regions_tile_the_frame_without_overlap() {
        let p = approved();
        let v = p.view((1824, 896), FitPolicy::Letterbox);
        let world = v.profile(&p.world);
        let ui = v.profile(&p.ui);

        // The world viewport is the whole tile grid.
        let viewport = world.bounds();
        assert_eq!(viewport, PhysicalRect::new(0, 0, 1280, 800));

        // The log column starts at the world's right edge (two UI cells per
        // tile) and the HUD panel at its bottom edge.
        let log = covering(ui.rect(80 * 2, 0), ui.rect(113 * 2 + 1, 111));
        let hud = covering(ui.rect(0, 50 * 2), ui.rect(227, 111));
        assert_eq!(log.x, viewport.right());
        assert_eq!(hud.y, viewport.bottom());
        assert!(!viewport.overlaps(&log), "log overlaps the world viewport");
        assert!(!viewport.overlaps(&hud), "HUD overlaps the world viewport");
        assert_eq!(log.right(), ui.bounds().right());
        assert_eq!(hud.bottom(), ui.bounds().bottom());
        // No world tile is rescaled by the UI grid sharing the frame.
        assert_eq!(world.rect(79, 49).right(), 1280);
        assert_eq!(world.rect(79, 49).bottom(), 800);
    }

    #[test]
    fn cells_tile_flush_at_fractional_scale() {
        let p = approved();
        let v = p.view((1000, 500), FitPolicy::Letterbox);
        assert!(v.scale > 0.0 && v.scale < 1.0);
        let ui = v.profile(&p.ui);
        for x in 0..60 {
            assert_eq!(ui.rect(x, 0).right(), ui.rect(x + 1, 0).x, "gap at {x}");
        }
        assert_eq!(ui.bounds().right(), v.origin.0 + v.content.0);
    }

    #[test]
    fn a_cell_rectangle_maps_back_to_its_cell() {
        // The inverse of `rect`: the center and the top-left edge of every
        // sampled cell resolve to that same cell, at integer upscale, 1x and
        // fractional downscale alike.
        let p = approved();
        for surface in [(1824, 912), (1000, 500), (3648, 1824)] {
            let v = p.view(surface, FitPolicy::Letterbox);
            for geometry in [p.world, p.ui] {
                let view = v.profile(&geometry);
                for y in (0..geometry.grid.1).step_by(3) {
                    for x in (0..geometry.grid.0).step_by(5) {
                        let r = view.rect(x, y);
                        let (cx, cy) = r.center();
                        assert_eq!(
                            view.cell_at((cx, cy)),
                            Some((x, y)),
                            "center of ({x},{y}) at {surface:?}"
                        );
                        assert_eq!(
                            view.cell_at((r.x as f32, r.y as f32)),
                            Some((x, y)),
                            "top-left edge of ({x},{y}) at {surface:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn inverse_mapping_rejects_letterbox_and_out_of_bounds_points() {
        let p = approved();
        // 1200x700 is smaller than the 1824x912 frame: fractional scale with a
        // 55px letterbox band top and bottom.
        let v = p.view((1200, 700), FitPolicy::Letterbox);
        let content = v.content_rect();
        assert_eq!((content.y, content.h), (55, 589));

        let ui = v.profile(&p.ui);
        let world = v.profile(&p.world);
        for y in [0.0, 10.0, 54.0, 644.0, 699.0] {
            assert_eq!(
                ui.cell_at((600.0, y)),
                None,
                "letterbox row {y} is not a profile pixel"
            );
            assert_eq!(world.cell_at((600.0, y)), None, "letterbox row {y}");
        }
        assert!(!v.contains((600.0, 10.0)));
        assert!(v.contains((600.0, 55.0)));
        // The last content pixel is still on the frame; the first one past it
        // and the pixel after the content end are not.
        assert!(ui.contains((600.0, 55.0)));
        assert!(!ui.contains((600.0, 644.0)));
        assert!(!ui.contains((1200.0, 300.0)));

        // Points past a grid's own extent are rejected even inside the frame.
        // The log column starts at x = 80 tiles = 160 UI cells, so the world
        // profile ends before it and the UI profile covers it.
        let frame_size = p.frame_size();
        let at_1x = p.view(frame_size, FitPolicy::Letterbox);
        assert_eq!(at_1x.scale, 1.0);
        let world_1x = at_1x.profile(&p.world);
        let ui_1x = at_1x.profile(&p.ui);
        assert_eq!(world_1x.cell_at((1300.0, 100.0)), None, "log is not world");
        assert_eq!(ui_1x.cell_at((1300.0, 100.0)), Some((162, 12)));
        assert_eq!(ui_1x.cell_at((0.0, 850.0)), Some((0, 106)), "HUD row");
        assert_eq!(world_1x.cell_at((0.0, 850.0)), None, "HUD is not world");
        // Non-finite input never panics or hits a cell.
        assert_eq!(ui_1x.cell_at((f32::NAN, 10.0)), None);
        assert_eq!(ui_1x.cell_at((f32::INFINITY, 10.0)), None);
        assert_eq!(ui_1x.cell_at((-1.0, 10.0)), None);
    }

    #[test]
    fn inverse_mapping_is_inert_on_a_zero_sized_surface() {
        let p = approved();
        for surface in [(0, 0), (0, 700), (1200, 0)] {
            let v = p.view(surface, FitPolicy::Letterbox);
            assert!(v.is_empty());
            assert!(!v.contains((0.0, 0.0)));
            assert_eq!(v.content_rect(), PhysicalRect::EMPTY);
            assert_eq!(v.profile(&p.world).cell_at((0.0, 0.0)), None);
            assert_eq!(v.profile(&p.ui).cell_at((0.0, 0.0)), None);
            assert_eq!(p.hit(&v, (0.0, 0.0)), None);
        }
    }

    #[test]
    fn hit_test_picks_the_drawn_profile_for_each_region() {
        let p = approved();
        let v = p.view(p.frame_size(), FitPolicy::Letterbox);
        assert_eq!(
            p.hit(&v, (100.0, 100.0)),
            Some((ProfileKind::World, (6, 6)))
        );
        assert_eq!(
            p.hit(&v, (1300.0, 100.0)),
            Some((ProfileKind::Ui, (162, 12)))
        );
        assert_eq!(
            p.hit(&v, (100.0, 850.0)),
            Some((ProfileKind::Ui, (12, 106)))
        );
        // Letterbox bars belong to no profile.
        let letterboxed = p.view((1200, 700), FitPolicy::Letterbox);
        assert_eq!(p.hit(&letterboxed, (600.0, 10.0)), None);
        // A single-profile set has no UI to hit.
        let single = Profiles::single((114, 57), 8);
        let single_view = single.view((1920, 1080), FitPolicy::LegacyFit);
        assert_eq!(
            single.hit(&single_view, (10.0, 10.0)),
            Some((ProfileKind::World, (0, 0)))
        );
    }
}
