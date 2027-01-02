# Native game UI

The game UI is a view/control layer over the deterministic simulation. It is
composed as cells in the same `wgpu` instanced-cell renderer and glyph atlas as
the world; it is not an `egui` application.

The composed frame carries two layers. The world layer is the 80x50 tile grid
(`world_profile()`); the UI layer is the shipped 114x57 logical layout at the
approved density of 2 (`ui_profile_custom((SCREEN_W, SCREEN_H), UI_DENSITY)`),
i.e. a 228x114 grid of glyph cells. Both are fitted into the window as one
frame — see [World and UI render profiles](ui-profiles.md) for the coordinate
transforms, the resize/display-density path, and the pointer mapping.

```mermaid
flowchart TD
    Key["winit keyboard input"] --> Step["ui::state::step\nUiState + UiKey"]
    Step --> Action["plain player action\nMove / Wait / UseAbility / menu choice"]
    Action --> Sim["Sim::submit_action\nSim::dispatch"]
    Sim --> Snapshot["ui::snapshot::build\nowned UiSnapshot"]
    Snapshot --> Compose["ui::shell::compose\nworld + HUD + log + dialog"]
    Compose --> Cells["tessera-render\ninstanced cells + glyph atlas"]
    Cells --> Fit["Renderer::render_layers_with\nProfiles::view: world pass, UI pass"]
    Fit --> Frame["desktop frame"]
    Sim --> Save["save::save / Sim::load"]
    Save --> RenderTile["RenderTile + Sim::renderables"]
    RenderTile --> Snapshot

    subgraph Screens["UiState screens"]
        Title["Title / Continue"]
        Pause["Pause"]
        Creation["Character creation\nKnight / Cleric / class / race"]
        Inventory["Inventory / inspect / wield"]
        Targeting["Ability bar + targeting\nadjacent / line / area"]
    end
    Step --> Screens
```

## Ownership and routing

- `ui::snapshot::build` copies the broker's read-only state into an owned
  `UiSnapshot`; it does not retain ECS locks or mutate simulation parts.
- `ui::shell::compose` overlays the HUD, persistent message log, menus, gear
  panels, and targeting preview on world cells. The unchanged simulation
  produces byte-identical composed cells.
- `ui::shell` returns two cell lists, and the renderer keeps their geometry
  apart: the world cells are mapped through the world profile, the UI cells
  through the UI profile. Neither grid changes the other's cell size.
- `ui::state::step` owns navigation, selection, and cursor state. Confirmed
  choices become ordinary input/actions and go through the existing event bus.
  The UI never owns simulation state, feeds the RNG, decides legality, timing,
  rules, or invariants.
- Native simulation and scripts retain state and policy. `egui` is reserved for
  the development console and read-only inspector; it is not used for game UI.
- `RenderTile` is a `hecs` world component, not a packageable `PartMap` entry.
  Save/continue restores it separately so `Sim::renderables` and drawn cells
  remain visible after loading.

## Composition and density

- `ui::layout` defines the accepted logical rectangles (`WORLD_RECT`,
  `LOG_RECT`, `PANEL_RECT`) at one logical cell per character, then exposes
  their dense equivalents (`.dense()`, `*_RECT_UI`, `UI_W`, `UI_H`). A logical
  cell is `UI_DENSITY` glyph cells on each axis; two UI cells therefore abut on
  one 16px world tile edge.
- The layout itself is unchanged by density: the log stays 34 logical columns
  beside the 80-tile viewport, the HUD stays 7 logical rows under the 50-tile
  viewport. Density only buys glyph resolution inside those regions.
- The frame both profiles share is `Profiles::frame_size()` (1824x912 design
  pixels). A window smaller than the frame scales the whole frame down
  uniformly and centres it with letterbox bars; the tile geometry never
  distorts.
- The window path re-fits on `WindowEvent::Resized` and on
  `WindowEvent::ScaleFactorChanged`; a zero-sized surface is a no-op.

## Human verification

From the repository root:

```sh
cargo run -q -p tessera -- --ui-frame 2 --zone start --ui-panel pause
cargo run -p tessera -- --ui-frame 2 --ui-panel title
cargo run -p tessera -- --ui-frame 2 --ui-panel creation
cargo run -p tessera -- --ui-frame 2 --ui-panel inventory
cargo test -p tessera --test ui_shell --test ui_menus --test ui_targeting
cargo test -p tessera --test ui_profiles --test ui_resize_mapping
```

The text frame path is the display-free verification surface. It should show a
world viewport, right-side `LOG`, bottom `TESSERA` HUD with HP/status/turn and
ability charges, and the requested dialog. The interactive desktop path uses
arrow/WASD or `hjklyubn`/numpad to move, `.`/Space to wait, `Esc` to unwind a
panel, and `e`/`x` for the existing attack/ability actions. In the creation
panel, choose the Knight/class/race flow; in inventory, select an item once to
inspect and confirm again to wield or use the native equipment action. Select
an ability slot and move the cursor to preview and confirm adjacent, line, or
area legal targets; the preview cells and message log must remain visible over
world cells.

The focused tests verify that panels follow `UiState`, creation and equipment
match the simulation paths, the HUD/log draw live values, targeting previews
reach the composed frame, and save then continue restores the drawn frame and
`RenderTile` identity. The full focused run completed with 4 gear tests, 3
progression-save tests, 8 menu tests, 8 shell tests, and 9 targeting tests
passing. The native comment guard also passed (3 tests), with no changes under
`crates/` in this documentation update.
