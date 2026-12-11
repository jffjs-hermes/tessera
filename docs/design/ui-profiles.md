# World and UI render profiles

One `winit` window, one `wgpu` surface, two independent cell grids drawn from
the same glyph atlas: the tile world and the native game UI. The world is
`world_profile()` — the historical 80x50 grid at 16 design pixels per tile. The
UI is `ui_profile_custom((SCREEN_W, SCREEN_H), UI_DENSITY)` — the shipped 114x57
logical shell at the approved density of 2, so each logical text cell is a 2x2
block of 8px glyph cells. Both grids share one frame, and that frame is fitted
into the surface as a whole, so a resize or a display-density change re-derives
both transforms from a single uniform scale.

```mermaid
flowchart TD
    subgraph app["crates/tessera — App"]
        Resume["App::resumed<br/>create_window"]
        Frame["App::build_frame<br/>ui::shell::compose -> Frame { world, ui }"]
        Sized["WindowEvent::Resized<br/>WindowEvent::ScaleFactorChanged"]
        Redraw["WindowEvent::RedrawRequested<br/>Renderer::render_layers_with"]
    end

    subgraph render["crates/tessera-render"]
        Profiles["Profiles::new(world_profile(),<br/>ui_profile_custom((SCREEN_W, SCREEN_H), UI_DENSITY))"]
        Build["Renderer::with_profiles -> Renderer::build<br/>one Layer per profile: globals buffer, cells buffer"]
        View["Profiles::view(surface, FitPolicy::Letterbox)<br/>FrameView::fit: one uniform scale + letterbox origin"]
        Globals["write_globals<br/>Globals { grid, origin, cell_px, screen } per Layer"]
        Resize["Renderer::resize(w, h)<br/>no-op when w or h is 0"]
        Plan["Profiles::pass_order<br/>FramePlan::new -> world, then UI"]
        WorldPass["world pass<br/>LoadOp::Clear"]
        UiPass["UI pass<br/>LoadOp::Load"]
        Overlay["overlay hook: devtools::SceneCtx -> Devtools::paint<br/>egui, LoadOp::Load, devtools feature only"]
        Pointer["Renderer::hit / Renderer::cell_at<br/>same FrameView the passes draw with"]
        Map["Profiles::hit -> ProfileView::cell_at<br/>FrameView::contains rejects letterbox bars"]
    end

    Resume --> Profiles --> Build --> View
    View --> Globals
    Globals --> WorldPass
    Globals --> UiPass
    Sized --> Resize --> View
    Redraw --> Frame
    Frame -->|"upload(ProfileKind::World, world)"| Plan
    Frame -->|"upload(ProfileKind::Ui, ui)"| Plan
    Plan --> WorldPass --> UiPass --> Overlay
    Overlay --> Present["surface present"]
    Pointer --> Map
```

## Coordinate transforms

`Profiles::frame_size()` is the larger of the two profile extents in design
pixels: 1824x912 for the shipped pair (80 tiles of 16px wide plus the log
column, 50 tiles plus the panel row). `FrameView::fit` maps that frame onto the
physical surface once:

- `FitPolicy::Letterbox` (what `Renderer::with_profiles` selects): uniform scale
  `min(surface/frame)`, rounded down to an integer when it is at least 1 so
  glyphs stay crisp, fractional when the window is smaller than the frame;
  the scaled frame is centred and the leftover surface is letterbox bars.
- `FitPolicy::LegacyFit` (what the single-grid `Renderer::new` wrapper keeps):
  the largest integer scale at least 1, anchored top-left, clipping instead of
  shrinking. It is retained for the world-only compatibility path.

Each profile then owns a `ProfileView`: `origin()` is the frame origin plus the
profile's own design offset, `cell_px()` is `cell_px * scale`, and `rect(x, y)`
is the rounded physical rectangle of one cell. Because both profiles read the
same `FrameView`, a world tile is always 16 design px and a UI cell always 8, at
every window size — two UI cells abut exactly on one tile edge.

`Renderer::resize` is the only writer of that transform: it reconfigures the
surface and calls `write_globals`, which recomputes `Profiles::view` and writes
one `Globals` uniform per profile layer. `WindowEvent::ScaleFactorChanged`
re-reads `window.inner_size()` and takes the same path, because the renderer
works in physical pixels. A zero-sized surface (minimized window) is a no-op:
the last good transform and surface configuration are kept, and the mapping
helpers report nothing rather than dividing by zero.

## Inverse mapping for pointer hit testing

`ProfileView::cell_at(point)` is the inverse of `rect`: it rejects points in the
letterbox bars (`FrameView::contains`), points outside the profile's own grid,
and non-finite input, and otherwise returns the cell whose rounded physical span
contains the point. `Profiles::hit` consults the world grid first and the UI
grid second; the log column and HUD panel lie outside the world grid, so panel
points fall through to the UI while map points resolve to their tile. The UI
grid deliberately spans the whole frame (that is what lets dialogs and targeting
previews draw over world cells), so overlay input asks `Renderer::cell_at` for
`ProfileKind::Ui` directly. `Renderer::hit`/`Renderer::cell_at` use the same
`FrameView` the passes draw with, so a click maps to the cell that is on screen.
The app has no pointer interaction yet; the helpers are the seam for it, and
keyboard routing is unchanged.

## Density policy

The approved density is 2 (`APPROVED_UI_DENSITY`, `ui::layout::UI_DENSITY`):
one logical text cell is two glyph cells on each axis, one glyph cell per
character. That keeps the shipped 114x57 layout, which is 80 world tiles + 34
log columns by 50 world rows + 7 panel rows, and doubles the readable glyph
resolution of the log, HUD and dialogs without touching the tile pass. The UI
layer composes into the 228x114 grid; the world layer keeps its own 80x50 grid.
Pass order is fixed — world clears, UI loads, devtools overlay loads on top.

## Runnable verification

```sh
# Headless frame dump: the same composed world + HUD + log + panel, as text.
cargo run -q -p tessera -- --ui-frame 2 --zone start --ui-panel pause
cargo run -q -p tessera -- --ui-frame 2 --ui-panel title
cargo run -q -p tessera -- --ui-frame 2 --ui-panel creation
cargo run -q -p tessera -- --ui-frame 2 --ui-panel inventory
cargo run -q -p tessera -- --ui-frame 2 --ui-panel targeting

# Mapping tests: resizes, display-density changes, letterbox rejection, hit test.
cargo test -p tessera --test ui_resize_mapping --test ui_profiles
cargo test -p tessera-render --lib

# Windowed path (needs a working GPU surface; resize the window to see the
# whole frame re-fit while the tile grid keeps its geometry).
cargo run -q -p tessera --features devtools
```

The frame dump prints a `ui-frame` summary line naming the world and UI cell
counts it composed; the mapping tests print nothing on success.
