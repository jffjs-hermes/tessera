//! Profile-aware geometry tests: the app's own layout constants mapped through
//! the renderer's two-profile geometry.
//!
//! The shell composes the HUD, log and dialogs on one grid and the world on
//! another; these tests pin the two grids together — the accepted logical
//! rectangles, their UI-profile coverage at the approved density, the physical
//! placement of each region inside the shared frame, the clip bounds at several
//! window sizes, and the pass order that decides what draws over what.

use tessera::ui::layout::{
    self, LOG_RECT, PANEL_RECT, PANEL_Y, SCREEN_H, SCREEN_W, UI_DENSITY, UI_H, UI_W, WORLD_H,
    WORLD_RECT, WORLD_W, dense,
};
use tessera_render::profile::{
    FitPolicy, ProfileGeometry, ProfileKind, Profiles, ui_profile_custom, world_profile,
};

/// The profile pair the windowed build configures.
fn app_profiles() -> Profiles {
    Profiles::new(
        world_profile(),
        ui_profile_custom((SCREEN_W, SCREEN_H), UI_DENSITY),
    )
}

#[test]
fn the_ui_profile_is_the_shipped_layout_at_the_approved_density() {
    let profiles = app_profiles();
    // The world keeps the historical tile grid and tile size.
    assert_eq!(profiles.world, ProfileGeometry::new((0, 0), (80, 50), 16));
    assert_eq!(profiles.world, world_profile());
    // The UI profile is the shipped 114x57 composition at 2x density: twice the
    // cells on each axis, one glyph per cell.
    assert_eq!(profiles.ui.grid, (UI_W, UI_H));
    assert_eq!(profiles.ui.grid, (dense(SCREEN_W), dense(SCREEN_H)));
    assert_eq!(profiles.ui.grid, (228, 114));
    assert_eq!(profiles.ui.cell_px, 8);
    assert_eq!(
        profiles.ui.grid.0,
        layout::SCREEN_W * UI_DENSITY,
        "the dense grid is the logical grid at the approved density"
    );

    // Both profiles cover the same frame: 1824x912 design pixels, which is the
    // world viewport plus the accepted log column and panel.
    assert_eq!(profiles.frame_size(), (1824, 912));
    assert_eq!(
        profiles.frame_size(),
        (
            profiles.world.pixel_size().0 + LOG_RECT.w * 16,
            WORLD_H * 16 + PANEL_RECT.h as u32 * 16
        )
    );
    assert_eq!(profiles.capacities(), (4000, UI_W as usize * UI_H as usize));
}

#[test]
fn one_logical_cell_is_two_ui_cells_and_half_a_tile() {
    let profiles = app_profiles();
    let view = profiles.view(profiles.frame_size(), FitPolicy::Letterbox);
    assert_eq!(view.scale, 1.0, "the frame fits its own window at 1x");
    let world = view.profile(&profiles.world);
    let ui = view.profile(&profiles.ui);

    assert_eq!(world.cell_px(), 16.0);
    assert_eq!(ui.cell_px(), 8.0);
    // Tile (x,y) and UI cell (2x, 2y) start at the same pixel; the second UI
    // cell ends where the tile ends.
    for (x, y) in [(0, 0), (3, 7), (79, 49)] {
        assert_eq!(ui.rect(dense(x), dense(y)).x, world.rect(x, y).x);
        assert_eq!(ui.rect(dense(x), dense(y)).y, world.rect(x, y).y);
        assert_eq!(
            ui.rect(dense(x) + 1, dense(y) + 1).right(),
            world.rect(x, y).right()
        );
        assert_eq!(
            ui.rect(dense(x) + 1, dense(y) + 1).bottom(),
            world.rect(x, y).bottom()
        );
    }
}

#[test]
fn the_accepted_regions_keep_their_physical_place() {
    let profiles = app_profiles();
    let view = profiles.view(profiles.frame_size(), FitPolicy::Letterbox);
    let world = view.profile(&profiles.world);
    let ui = view.profile(&profiles.ui);

    // The world viewport is unchanged: 80x50 tiles of 16px.
    let viewport = world.bounds();
    assert_eq!((viewport.x, viewport.y), (0, 0));
    assert_eq!((viewport.w, viewport.h), (WORLD_W * 16, WORLD_H * 16));

    // The log column abuts the viewport's right edge and reaches the frame edge.
    let log_first = ui.rect(dense(LOG_RECT.x), 0);
    let log_last = ui.rect(dense(LOG_RECT.x + LOG_RECT.w) - 1, dense(LOG_RECT.h) - 1);
    assert_eq!(
        log_first.x,
        viewport.right(),
        "the log starts at the world edge"
    );
    assert_eq!(log_last.right(), ui.bounds().right());
    assert!(
        !viewport.overlaps(&log_first),
        "the log never covers the world"
    );

    // The HUD panel starts at the viewport's bottom edge and spans the frame.
    let panel_first = ui.rect(0, dense(PANEL_Y));
    let panel_last = ui.rect(ui.grid().0 - 1, ui.grid().1 - 1);
    assert_eq!(
        panel_first.y,
        viewport.bottom(),
        "the panel starts under the world"
    );
    assert_eq!(panel_first.x, 0);
    assert_eq!(panel_last.bottom(), ui.bounds().bottom());
    assert!(
        !viewport.overlaps(&panel_first),
        "the panel never covers the world"
    );

    // The regions tile the UI grid exactly: viewport, log column, panel.
    let log_area = dense(LOG_RECT.w) * dense(LOG_RECT.h);
    let panel_area = dense(PANEL_RECT.w) * dense(PANEL_RECT.h);
    let viewport_area = dense(WORLD_W) * dense(WORLD_H);
    assert_eq!(log_area + panel_area + viewport_area, UI_W * UI_H);
}

#[test]
fn the_ui_layer_is_clipped_to_its_profile_bounds() {
    let profiles = app_profiles();
    // A window smaller than the frame: fractional scale, letterboxed.
    let view = profiles.view((1000, 500), FitPolicy::Letterbox);
    assert!(view.scale > 0.0 && view.scale < 1.0);
    let ui = view.profile(&profiles.ui);
    let clip = view.clip();
    assert_eq!((clip.x, clip.y, clip.w, clip.h), (0, 0, 1000, 500));
    // Every visible cell is inside the surface; cells past it report nothing.
    for (x, y) in [(0, 0), (UI_W - 1, UI_H - 1), (UI_W / 2, UI_H / 2)] {
        if let Some(r) = ui.visible_rect(x, y) {
            assert!(clip.overlaps(&r));
            assert!(r.right() <= clip.right() && r.bottom() <= clip.bottom());
        }
    }
    let (cols, rows) = ui.visible_cells();
    assert!(cols.end <= UI_W && rows.end <= UI_H);
    assert_eq!(ui.visible_rect(UI_W, 0), None, "past the grid, not on it");

    // A zero-sized surface maps nothing at all.
    let empty = profiles.view((0, 0), FitPolicy::Letterbox);
    assert!(empty.is_empty());
    assert_eq!(ui_visible(&profiles, empty, 0, 0), None);
}

fn ui_visible(
    profiles: &Profiles,
    view: tessera_render::FrameView,
    x: u32,
    y: u32,
) -> Option<tessera_render::PhysicalRect> {
    view.profile(&profiles.ui).visible_rect(x, y)
}

#[test]
fn the_world_draws_before_the_ui_over_the_same_frame() {
    let profiles = app_profiles();
    assert_eq!(
        profiles.pass_order(),
        &[ProfileKind::World, ProfileKind::Ui],
        "the world clears the frame and the UI loads on top of it"
    );
    assert_eq!(ProfileKind::World.index(), 0);
    assert_eq!(ProfileKind::Ui.index(), 1);
}

#[test]
fn both_profiles_share_one_uniform_scale_across_resizes() {
    let profiles = app_profiles();
    for surface in [(1824, 912), (3648, 1824), (900, 700), (5000, 3000)] {
        let view = profiles.view(surface, FitPolicy::Letterbox);
        let world = view.profile(&profiles.world);
        let ui = view.profile(&profiles.ui);
        // One scale for the whole frame keeps the profiles' relative geometry.
        assert_eq!(world.cell_px(), 16.0 * view.scale, "surface {surface:?}");
        assert_eq!(ui.cell_px(), 8.0 * view.scale, "surface {surface:?}");
        // The world viewport never changes shape.
        let w = world.bounds();
        assert!((w.w as f32 / w.h as f32 - WORLD_W as f32 / WORLD_H as f32).abs() < 0.01);
        // Neither profile's bounds leave the surface untouched on the top-left.
        assert_eq!(world.origin(), view.origin);
        assert_eq!(ui.origin(), view.origin);
    }
}

#[test]
fn the_world_rectangles_are_still_the_accepted_ones() {
    // The logical placement is untouched: this is what "the world is not
    // redesigned" means, in the same constants the panels read.
    assert_eq!(WORLD_RECT.w, WORLD_W);
    assert_eq!(WORLD_RECT.h, WORLD_H);
    assert_eq!(layout::LOG_RECT.x, layout::WORLD_W);
    assert_eq!(layout::PANEL_RECT.y, layout::PANEL_Y);
    assert_eq!(layout::SCREEN_W, layout::WORLD_W + layout::LOG_W);
    assert_eq!(layout::SCREEN_H, layout::WORLD_H + layout::PANEL_H);
    // Their UI-profile placement is the same rectangle at the approved density.
    assert_eq!(layout::LOG_RECT_UI, LOG_RECT.dense());
    assert_eq!(layout::PANEL_RECT_UI, PANEL_RECT.dense());
    assert_eq!(layout::WORLD_RECT_UI, WORLD_RECT.dense());
}
