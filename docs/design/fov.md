# Field of view and visibility

M8 keeps the visibility primitive native and exposes narrow read-only queries to
Luau. The renderer and headless text path consume the same player visible set;
Luau decides what an actor does with its visible set, but never computes LOS or
iterates the map.

```mermaid
flowchart LR
    Zone["tessera_core::Zone\nterrain + is_opaque"] --> Shadow["tessera_core::fov::visible_cells\nrecursive shadowcasting"]
    Sight["Sight part\nper-viewer radius"] --> Shadow
    Shadow --> Set["Sim::visible_cells(entity)\nordered native visible set"]
    Set --> Query["Sim::is_visible(entity, x, y)\npoint query"]
    Set --> Script["ScriptHost engine.visible /\nengine.visible_cells"]
    Script --> Policy["goblin_ai.luau\ndetection/chase policy"]
    Set --> Draw["Sim::renderables + build_cells\nplayer-set filter"]
    Set --> Text["run_headless / text_map\nsame player-set filter"]
    Draw --> Renderer["tessera-render\nread-only cell consumer"]
    Draw --> Frame["windowed frame"]
    Text --> Headless["headless map output"]
```

**Ownership:** `tessera-core::fov` owns recursive shadowcasting, opacity,
radius clipping, stable ordering, and the per-entity set/query primitives.
`tessera::sim` supplies the viewer position and `Sight` data. Luau owns
FOV-based detection policy (`goblin_ai.luau` and `raider_ai.luau`); scripts use
`engine.visible`/`engine.visible_cells` and do not perform LOS or map loops.
`tessera-render` is a pure reader: it consumes the already-filtered native
cells and makes no visibility decision.

## Runnable doorway/corner demo

From the repository root, use the authored, display-free demo (no GPU or
window is required):

```sh
cargo run -p tessera-core --example fov_preview --quiet
```

The example renders two fixtures and labels every frame. Controls are not
interactive: the example uses the authored viewer positions in
`crates/tessera-core/examples/fov_preview.rs`; the equivalent game controls are
arrows/WASD, `hjklyubn`, or the numpad, with `.`/Space/numpad-5 to wait.

Expected observations:

- `doorway: before the wall` leaves the far room dark except for the doorway
  sight line; `doorway: standing in it` lights both connected corridors; and
  `doorway: one cell past` lights the far room from the opposite side.
- `corner: near the stub` keeps the far leg occluded; `corner: rounded by one
  cell` reveals the leg and records the accepted one-cell diagonal corner peek.
- Every frame reports a stable sorted visible-set prefix and a visible-cell
  count, making the native set/order behavior directly inspectable.

Actual run on `origin/main` at `6f9f271`: the doorway frames reported 52, 71,
and 59 visible cells; the corner frames reported 55 and 50. Each frame printed
`move into the wall vs around it: set is stable = true`.

The shipped parity evidence is test-backed rather than inferred from a second
implementation:

```sh
cargo test -p tessera-core --test fov
cargo test -p tessera --test fov_detection --test fov_render
```

On `origin/main`, these produced 10/10 native occlusion tests, 6/6 detection
(and native/script reader agreement) tests, and 7/7 rendering tests. The
rendering suite asserts that the drawn cells equal the native player set and
that rendered cells and headless text agree; detection covers a goblin hidden
behind a wall and around a corner (no chase) versus the shared doorway sight
line (detected). The release command documented by the earlier spec,
`cargo run -p tessera --release -- --headless 1 --zone fov-demo`, is not a
shipped zone on `origin/main`; use `fov_preview` for the runnable doorway/corner
demo and the focused tests for headless parity and occluded detection.
