//! Diagnostic for the two-profile geometry: prints where representative world
//! tiles and UI log/HUD cells land on the surface for a few window sizes.
//!
//! Run with `cargo run -p tessera-render --example profile_geometry`. The UI
//! rectangles are the approved layout's regions expressed in 2x UI cells: the
//! message log starts at the world's right edge and the bottom panel at its
//! bottom edge. Nothing here needs a GPU — it is the same pure mapping the
//! renderer writes into its pass uniforms.

use tessera_render::profile::{PhysicalRect, ProfileKind};
use tessera_render::{FitPolicy, approved};

/// The approved logical layout, in world tiles / UI logical cells.
const WORLD_TILES: (u32, u32) = (80, 50);
const UI_DENSITY: u32 = 2;

fn describe(label: &str, rect: PhysicalRect) {
    println!(
        "  {label:<22} x={:>5} y={:>5} {:>4}x{:<4} right={:>5} bottom={:>5}",
        rect.x,
        rect.y,
        rect.w,
        rect.h,
        rect.right(),
        rect.bottom()
    );
}

fn main() {
    let profiles = approved();
    println!(
        "world grid {:?} cell {}px | ui grid {:?} cell {}px | frame {:?}",
        profiles.world.grid,
        profiles.world.cell_px,
        profiles.ui.grid,
        profiles.ui.cell_px,
        profiles.frame_size()
    );

    let surfaces = [(1920u32, 1080u32), (1824, 896), (1200, 700), (2560, 1440)];
    for &surface in &surfaces {
        let view = profiles.view(surface, FitPolicy::Letterbox);
        let world = view.profile(&profiles.world);
        let ui = view.profile(&profiles.ui);
        println!(
            "\nsurface {}x{}  scale {:.4}  letterbox origin {:?}  content {:?}",
            surface.0, surface.1, view.scale, view.origin, view.content
        );

        let first_tile = world.rect(0, 0);
        let last_tile = world.rect(WORLD_TILES.0 - 1, WORLD_TILES.1 - 1);
        // Two UI cells per world tile: the log column starts at x=160, and the
        // bottom panel at y=100 (the world viewport is 100 UI rows tall).
        let log = ui.rect(WORLD_TILES.0 * UI_DENSITY, 0);
        let hud = ui.rect(0, WORLD_TILES.1 * UI_DENSITY);
        let log_last = ui.rect(profiles.ui.grid.0 - 1, profiles.ui.grid.1 - 1);

        describe("world tile (0,0)", first_tile);
        describe("world tile (79,49)", last_tile);
        describe("ui log cell (160,0)", log);
        describe("ui hud cell (0,100)", hud);
        describe("ui last cell", log_last);

        let viewport = world.bounds();
        let log_region = PhysicalRect::new(
            log.x,
            log.y,
            log_last.right() - log.x,
            last_tile.bottom() - log.y,
        );
        let hud_region = PhysicalRect::new(
            hud.x,
            hud.y,
            log_last.right() - hud.x,
            log_last.bottom() - hud.y,
        );
        assert!(
            first_tile.w == first_tile.h,
            "world tiles stay square at every scale"
        );
        assert!(
            !viewport.overlaps(&log_region),
            "log region overlaps the world viewport at {surface:?}"
        );
        assert!(
            !viewport.overlaps(&hud_region),
            "HUD region overlaps the world viewport at {surface:?}"
        );
        println!(
            "  world viewport {:?} | log starts at x={} | hud starts at y={} (no overlap)",
            viewport, log_region.x, hud_region.y
        );

        let (cols, rows) = world.visible_cells();
        println!(
            "  world cells on screen: cols {}..{}, rows {}..{}",
            cols.start, cols.end, rows.start, rows.end
        );
    }
    println!(
        "\npass order: {:?} (world clears, ui loads on top)",
        profiles
            .pass_order()
            .iter()
            .map(|k| match k {
                ProfileKind::World => "world",
                ProfileKind::Ui => "ui",
            })
            .collect::<Vec<_>>()
    );
}
