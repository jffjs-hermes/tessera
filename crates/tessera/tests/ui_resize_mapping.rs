//! Window-path mapping tests: the app's own profile pair fitted across resizes
//! and display scale-factor changes, plus the inverse mapping a pointer hit test
//! uses.
//!
//! The numeric fit the renderer computes is pure geometry (`Profiles::view`),
//! and these tests drive that same math with the app's layout constants — the
//! exact pair `App::resumed` hands to `Renderer::with_profiles`. They pin the
//! two invariants the window path must keep: one uniform scale for the whole
//! frame at every size and DPI, and a world tile whose design size never moves.

use tessera::ui::layout::{SCREEN_H, SCREEN_W, UI_DENSITY, UI_H, UI_W, WORLD_H, WORLD_W, dense};
use tessera_render::profile::{FitPolicy, ProfileKind, Profiles, ui_profile_custom, world_profile};

/// The profile pair the windowed app configures, built the same way
/// `App::resumed` builds it.
fn app_profiles() -> Profiles {
    Profiles::new(
        world_profile(),
        ui_profile_custom((SCREEN_W, SCREEN_H), UI_DENSITY),
    )
}

/// The initial window the app asks for: one 8px design pixel per cell edge.
fn initial_window() -> (u32, u32) {
    (SCREEN_W * 8, SCREEN_H * 8)
}

#[test]
fn initial_window_and_resizes_keep_the_world_tile_size() {
    let profiles = app_profiles();
    let initial = profiles.view(initial_window(), FitPolicy::Letterbox);
    // The opening window is smaller than the frame, so the whole frame scales
    // down uniformly instead of the world being cropped.
    assert!(initial.scale > 0.0 && initial.scale < 1.0);
    assert_eq!(
        initial.content,
        initial_window(),
        "no letterbox at open size"
    );
    assert_eq!(initial.origin, (0, 0));

    let mut smallest = profiles.view(initial_window(), FitPolicy::Letterbox);
    for surface in [
        (1824, 912),  // the frame at 1x
        (1600, 800),  // arbitrary resize
        (2736, 1368), // 1.5x display scale
        (4096, 2048), // integer upscale
        (640, 480),   // very small, fractional
    ] {
        let view = profiles.view(surface, FitPolicy::Letterbox);
        assert!(view.scale > 0.0, "surface {surface:?} must produce a fit");
        let world = view.profile(&profiles.world);
        let ui = view.profile(&profiles.ui);

        // One uniform scale for both profiles, at every size.
        assert_eq!(world.cell_px(), 16.0 * view.scale, "surface {surface:?}");
        assert_eq!(ui.cell_px(), 8.0 * view.scale, "surface {surface:?}");
        // The tile keeps its design size: 16px per tile, two UI cells per tile.
        assert_eq!(profiles.world.pixel_size(), (WORLD_W * 16, WORLD_H * 16));
        assert_eq!(ui.grid(), (UI_W, UI_H));
        // Two UI cells end where one world tile ends.
        assert_eq!(ui.rect(dense(1) - 1, 0).right(), world.rect(0, 0).right());
        // The world viewport never changes shape or place inside the frame.
        assert_eq!(world.origin(), view.origin);
        assert_eq!(ui.origin(), view.origin);
        let viewport = world.bounds();
        assert!(
            (viewport.w as f32 / viewport.h as f32 - WORLD_W as f32 / WORLD_H as f32).abs() < 0.01,
            "surface {surface:?}"
        );
        // ...and the fit is recomputed for this size rather than inherited.
        assert_eq!(view.surface, surface);
        smallest = view;
    }
    // The last fit is its own geometric answer, not the opening one.
    assert!(smallest.scale < profiles.view(initial_window(), FitPolicy::Letterbox).scale);
}

#[test]
fn a_scale_factor_change_is_a_new_physical_fit_with_the_same_logical_size() {
    // A display density change reaches the renderer as a new physical surface
    // size (the window path re-fits through `Renderer::resize`). The tile keeps
    // its size in logical pixels at every DPI; only physical pixels scale.
    let profiles = app_profiles();
    let logical = (SCREEN_W as f32 * 8.0, SCREEN_H as f32 * 8.0);
    for dpi in [1.0_f32, 1.25, 1.5, 2.0] {
        let surface = (
            (logical.0 * dpi).round() as u32,
            (logical.1 * dpi).round() as u32,
        );
        let view = profiles.view(surface, FitPolicy::Letterbox);
        let world = view.profile(&profiles.world);
        let ui = view.profile(&profiles.ui);
        // A tile stays eight logical pixels and a UI cell four: the DPI change
        // scales physical pixels, not the design.
        assert_eq!(world.cell_px() / dpi, 8.0, "dpi {dpi}: logical tile size");
        assert_eq!(ui.cell_px() / dpi, 4.0, "dpi {dpi}: logical UI cell size");
        assert_eq!(ui.rect(dense(1) - 1, 0).right(), world.rect(0, 0).right());
        // The pair keeps its 2:1 cell ratio whatever the density.
        assert_eq!(world.cell_px(), 2.0 * ui.cell_px());
    }
}

#[test]
fn a_zero_sized_surface_maps_nothing() {
    // Minimized windows report a zero surface; the window path treats that as a
    // no-op and the mapping layer stays inert instead of dividing by zero.
    let profiles = app_profiles();
    for surface in [(0, 0), (0, 600), (800, 0)] {
        let view = profiles.view(surface, FitPolicy::Letterbox);
        assert!(view.is_empty(), "surface {surface:?}");
        assert_eq!(view.content_rect().w, 0);
        assert_eq!(view.profile(&profiles.world).cell_at((0.0, 0.0)), None);
        assert_eq!(view.profile(&profiles.ui).cell_at((0.0, 0.0)), None);
        assert_eq!(profiles.hit(&view, (0.0, 0.0)), None);
    }
}

#[test]
fn inverse_mapping_routes_points_to_the_drawn_profile() {
    let profiles = app_profiles();
    let view = profiles.view(profiles.frame_size(), FitPolicy::Letterbox);
    assert_eq!(view.scale, 1.0);

    // A world point resolves to the tile under it.
    assert_eq!(
        profiles.hit(&view, (40.0, 40.0)),
        Some((ProfileKind::World, (2, 2)))
    );
    // The log column beside the world belongs to the UI grid, past the world's
    // own 80-tile extent (UI cell 160).
    let (kind, (x, y)) = profiles.hit(&view, (1300.0, 100.0)).expect("log cell");
    assert_eq!(kind, ProfileKind::Ui);
    assert!(x >= dense(WORLD_W), "log column starts at UI cell 160");
    assert_eq!((x, y), (162, 12));
    // The HUD panel under the world belongs to the UI grid as well.
    let (kind, (_, y)) = profiles.hit(&view, (100.0, 850.0)).expect("HUD cell");
    assert_eq!(kind, ProfileKind::Ui);
    assert!(y >= dense(WORLD_H), "panel starts under tile row 50");
    // Neither profile claims the other's panel region.
    let world = view.profile(&profiles.world);
    let ui = view.profile(&profiles.ui);
    assert_eq!(world.cell_at((1300.0, 100.0)), None);
    assert_eq!(world.cell_at((100.0, 850.0)), None);
    // The UI grid spans the whole frame — dialogs and targeting previews draw
    // over world cells — so it also answers inside the viewport.
    assert_eq!(ui.cell_at((40.0, 40.0)), Some((5, 5)));
    assert_eq!(
        profiles.hit(&view, (40.0, 40.0)),
        Some((ProfileKind::World, (2, 2))),
        "map input resolves to the tile, not the overlay cell"
    );
}

#[test]
fn inverse_mapping_rejects_letterbox_and_out_of_bounds_points() {
    let profiles = app_profiles();
    // Shrinking the window below the frame letterboxes it; those bars are not
    // part of either profile.
    let view = profiles.view((1200, 700), FitPolicy::Letterbox);
    let content = view.content_rect();
    assert_eq!(
        (content.x, content.y, content.w, content.h),
        (0, 50, 1200, 600)
    );
    for y in [0.0, 20.0, 49.0] {
        assert_eq!(profiles.hit(&view, (600.0, y)), None, "top bar row {y}");
    }
    for y in [content.bottom() as f32, 660.0, 699.0] {
        assert_eq!(profiles.hit(&view, (600.0, y)), None, "bottom bar row {y}");
    }
    // A point on the content maps to a real cell.
    assert!(profiles.hit(&view, (600.0, 300.0)).is_some());
    // Past the frame's right edge there is no cell either.
    assert_eq!(profiles.hit(&view, (1200.0, 300.0)), None);
    assert_eq!(
        profiles.hit(&view, (1199.0, 300.0)).map(|(k, _)| k),
        Some(ProfileKind::Ui)
    );
}
