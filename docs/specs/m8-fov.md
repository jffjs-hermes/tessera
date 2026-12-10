# M8 spec: field of view — native recursive shadowcasting, visible sets, FOV-based detection

Status: research spec (author: researcher bot). Implementation-ready; open questions are
listed in §13 and are either deferred by owner decision or explicitly marked as needing one
before their seam lands. No crates/ code ships in this milestone's research card — this PR
carries only this document.

Grounded in the shipped repository at `origin/main` (652e6d2): [roadmap.md](../roadmap.md)
(the M8 entry, quoted below), [architecture.md](../architecture.md) §3 (the
Pathfinding/FOV row), §5/§6 (the native/script ownership split — quoted below), §8 (the
M8 line: *"recursive shadowcasting line of sight, visibility for the player and AI
detection. Deferred from M6 by owner decision; detection was straight-line distance until
then"*), [m6-world.md](m6-world.md) §5 (the recorded future FOV design and the three
"do not paint us into a corner" constraints), [m7-saves-tooling.md](m7-saves-tooling.md)
(the versioned save codec this milestone must not change), and the actual code:
`crates/tessera-core/src/zone.rs` (Zone/cell storage, `is_walkable`), 
`crates/tessera-core/src/path.rs` (the octile A* this algorithm mirrors in discipline),
`crates/tessera-core/src/targeting.rs` (the existing `line` ray, which does **not** block
on opaque cells and is not a visibility primitive), `crates/tessera-script/src/host.rs`
(the `distance` trait method and `engine.distance` binding — the straight-line detection
surface M8 replaces), `data/base/scripts/goblin_ai.luau` and
`data/mods/tessera-campaign/scripts/policies/raider_ai.luau` (the current
`squared distance ≤ detect²` detection), `crates/tessera/src/sim.rs`
(`renderables()`, `build_cells()`, `run_headless()` map text) and
`crates/tessera/src/main.rs::App::build_cells` (the rendered draw path), and
`crates/tessera-core/src/save.rs` (SaveData — nothing FOV-shaped is serialized today).

Vault sources cross-checked (Obsidian): `Design/World and Simulation.md` (zone-grid
overworld; offscreen entities not simulated), `Design/Combat and Abilities.md`
("Terrain: … cover/line of sight … via a lightweight cell-property model"; ranged combat
needs "line of sight, cover"), `Design/Classes/Rogue.md` (detection-based stealth:
perception range, alertness, "line of sight modify detection"; terrain tags
shadow/foliage/doors), `Design/Slice - Starting Region.md` (the forest-ruin vs
plains-ruin sight-line intent, quoted in §11), `Specs/Slice Implementation Roadmap.md`
(M8 row: *"shadowcasting LOS, AI visibility, detection | M6 | detection uses LOS"*, and
the S7 Rogue row gated on M8).

The M8 roadmap entry (verbatim): *"Field of view: recursive shadowcasting line of sight,
player and AI visibility, FOV-based detection (replaces straight-line distance for
detection); render the visible-tile set for the player, not detection logic alone."*

Architecture §5/§6 boundary (now shipped and verified, and the constraint every seam
below inherits): *"Core (native) owns: grid and map storage, walkable and occupied
queries, distance, deterministic A* pathfinding, recursive-shadowcasting FOV and
visible sets, the seeded RNG streams…"* / *"Scripts (Luau) own the AI policy (wander,
chase when within range, attack when adjacent) … and all tuning constants (detection
range, respawn delay, turn counts). Hot loops stay native."*

---

## 1. Decisions at a glance

| Question | Decision | Status |
|---|---|---|
| Algorithm | **Recursive shadowcasting per octant** (Bergström, RogueBasin), the variant already recorded in m6-world.md §5.3 | decided |
| Symmetry | **Single-pass, source-centric** in this milestone; the known source/target asymmetry is accepted and pinned by a test, not patched over | decided (revisit trigger recorded in §13) |
| Opaque cells | Pure function of terrain: opaque iff `tile_id == "terrain.wall"` — the same predicate walkability already uses inverted | decided |
| Wall visibility | A wall cell is **visible when its face is reached** by a scan; the wall blocks propagation beyond itself but does not shadow itself | decided |
| Corner peeking | Accepted as inherent to the chosen algorithm (documented + tested); doorways widen view rather than leak one cell | decided |
| Radius | Per-viewer integer radius; visible iff cell is within **squared Euclidean radius** AND not occluded. Radius is tuning data owned by scripts/blueprints | decided |
| Extent | Source viewer's own zone only; out-of-bounds is opaque; no cross-zone LOS | decided |
| Visible-set storage | **Derived, per-query** — a `BTreeSet<Point>` computed on demand; nothing on `Zone`, nothing serialized (exactly what m6-world.md §5.2 forbade adding early) | decided |
| Detection | Replace `dist2 ≤ detect²` with `visible(me, foe) and dist2 ≤ detect²` in the AI scripts; `detect` stays Luau tuning | decided |
| Script API | Additive reads only (`engine.visible`, `engine.visible_cells`); API version stays 1 | decided |
| Rendering | Player's visible set gates every drawn cell (terrain and entities); invisible cells are not drawn | decided |
| Fog of memory / explored map | **Out of scope** — visible-only rendering; memory layer deferred (open, §13) | open (deferred) |
| Save/load | Visibility is never serialized; `SAVE_FORMAT_VERSION` unchanged; stale visibility cannot survive a load | decided (§9) |
| Foliage/shadow/light opacity | **Not in M8** — cell-property tags come with the slice's terrain work (S6/S9) and stealth (S7); M8 defines the extension point only | deferred |

## 2. Owner decisions restated as requirements

1. **FOV is M8's deliverable, deferred from M6 by owner decision** (roadmap M8;
   architecture §8) — detection was straight-line distance *until now*, and the roadmap
   line explicitly requires rendering the visible set, "not detection logic alone".
2. **Native owns the LOS primitive, per-entity visible sets, queries, and ordering**
   (architecture §5 lists FOV under native ownership; §6 gives scripts only policy).
3. **Luau owns detection policy and tuning** (architecture §6); native hot loops make
   **no script calls**.
4. **m6-world.md §5.2's three constraints hold**: walkability stays a pure function of
   terrain; zone storage stays row-major `Vec`; **no `visible` bitfield on `Zone`** —
   visibility is per-viewer derived state.
5. **Rogue stealth waits for M8** (Slice Implementation Roadmap S7: "Needs S4, M8");
   M8 ships the LOS/visibility primitive those systems consume, not stealth itself.

## 3. Why recursive shadowcasting (and not the alternatives)

m6-world.md §5.3 recorded the pick in advance; this section is the rationale, not a new
argument:

- **Deterministic and integer-only.** Octant scans are integer slope math (`dx`, `dy`,
  comparisons against `2*dy+1` style bounds — the exact discipline the M6 A* already
  uses). No floats, no sqrt, no RNG: for fixed terrain + origin + radius the output set
  is a pure function, which is the strongest possible determinism story under
  [determinism.md](../determinism.md) (rule 5: integer-only; the set needs no seeded
  stream at all).
- **Natural wall look.** It produces the expected "wall faces visible, space behind them
  dark" rendering that the roadmap's "render the visible-tile set" acceptance implies.
- **Scan shape fits storage.** Octants walk rows outward; the zone's row-major
  `cells[y * width + x]` Vec is already the right layout (m6-world.md §5.2 kept it for
  exactly this).
- **Cost.** O(radius²) worst case per query; at the demo's zone scale and per-actor
  once-per-turn query cadence this is negligible next to the existing A* call.
- **Alternatives rejected:** Bresenham line-of-sight per cell is simpler but re-scans
  every cell in radius per query and produces beam artifacts on diagonal walls; a
  Dijkstra/floodlight model does not reproduce wall-face visibility; the `pathfinding`
  crate's visibility is not a fit for the same reason the M6 spec rejected the crate for
  A* — determinism control stays inside our clippy-guarded crates.

**Asymmetry.** Single-pass recursive shadowcasting is famously asymmetric on diagonals
(I can see you past a wall's corner; you cannot see me). This spec ships the asymmetry
**on purpose**: it is the standard roguelike look, it favors the player, and fixing it
costs a second reverse pass whose interaction with corner peeking must be playtested.
The behavior is pinned by a named test (`symmetry_known_warts_are_recorded`) so a later
owner decision to add a symmetry pass is a deliberate change, not an accident. Revisit
trigger: the first time asymmetric detection produces an AI behavior a human reviewer
calls unfair in the sim (§13 Q3).

## 4. Map coordinates, geometry, and opacity

### 4.1 Coordinate conventions (unchanged)

- Whole-cell integer coordinates: `tessera_core::events::Point { x: i32, y: i32 }`
  (`crates/tessera-core/src/events.rs`), `x` right / `y` down, origin at zone top-left.
- Terrain storage is `Zone.cells: Vec<String>` row-major (`cells[y * width + x]`),
  `Zone.width/height: usize`; bounds test is `Zone::in_bounds`.
- Visibility is defined **within one zone**: `Zone` is the unit of storage (there are no
  chunks in memory — m6-world.md §3.2 deferred streaming, and nothing since added it).
  LOS never crosses a zone boundary.

### 4.2 Opaque vs transparent (decided)

A cell is **opaque iff its terrain id is `"terrain.wall"`** — the exact inverse of the
existing `Zone::is_walkable` predicate (`tile_id != "terrain.wall"`, zone.rs), so opacity
is the same pure function of terrain walkability already uses, and the two can never
drift. This ships as a new native predicate next to `is_walkable`:

```rust
/// Pure terrain function: whether a cell blocks sight. Today the inverse of
/// walkability; deliberately a separate named predicate so a future
/// cell-property layer (doors that close, foliage, glass) extends opacity
/// without touching walkability.
pub fn is_opaque(&self, x: i32, y: i32) -> bool
```

- The base tile set (`data/base/tiles/*.toml`) has exactly `terrain.floor` and
  `terrain.wall`; any **unknown/missing tile id draws as `?`** today and is treated as
  opaque (fail-closed, matching the loader's stance on missing definitions).
- Everything the engine can stand on is transparent: there is no door entity, no closed
  door, no foliage, no glass in the engine yet (see §4.4 and §13 Q1).
- Out-of-bounds cells are opaque (the scan simply stops at the grid edge; a zone is
  walled by its boundary).

### 4.3 Radius, extent, orientation

- **Radius** is a per-viewer integer in cells, passed by the caller; the primitive itself
  is radius-agnostic. A cell is visible only if `dx² + dy² ≤ r²` (squared Euclidean —
  same integer discipline as the existing `distance`, no sqrt). Circular extent, not
  Chebyshev, so the lit area reads as a lamp, not a square.
- **Radius values are tuning data owned by scripts/blueprints** (architecture §6):
  the player's sight radius and each creature's perception radius land as part fields
  (§6.2), not native constants.
- **Orientation:** the source is the viewer; octants are symmetric under this convention
  (each of the 8 octants is scanned with the same algorithm mirrored around the viewer),
  and the octant scan order is fixed 0..7 with inner rows before outer rows. The scan
  order affects nothing observable (the output is a set, not a sequence) but is still
  fixed so any future debug tracing is byte-stable.
- **Cross-zone LOS does not exist**; the primitive takes a `&Zone` and clips at bounds.

### 4.4 Walls, corners, doorways, boundaries

- **Wall visibility:** a wall cell becomes visible when the octant scan reaches it
  (within radius, before occlusion cuts the beam); it terminates propagation *beyond*
  itself in that scan column. Consequence: you see the wall's face, and the floor behind
  it stays dark — the standard look.
- **Corner peeking:** recursive shadowcasting lets a viewer see the single diagonal cell
  of a wall block's corner (you can see into a room through its corner slightly). This
  is accepted, documented, and pinned by a test; it is what makes doorways read
  correctly in the chosen algorithm.
- **Doorway traversal:** a doorway in this engine is a walkable floor cell (possibly
  carrying an authored `door` cell tag — `Zone::cell_tag`, already used by content such
  as Charge's chokepoint veto). Doors are transparent: standing in a doorway you see
  down both connected corridors; standing before a *closed* door cannot happen yet
  because nothing closes cells (§13 Q1). Doorway occlusion demo expectations (§10)
  are written against wall-frame doorways so the observable behavior needs no door
  entity.
- **Boundary/corner rules:** out-of-bounds is opaque and invisible; a viewer standing in
  bounds never sees outside; a radius larger than the zone is legal and just clips.

## 5. Native primitive and per-entity visible sets

### 5.1 The primitive (new module in `tessera-core`, sibling of `path.rs`)

```rust
/// Every cell of `zone` visible from `origin` within `radius`, sorted
/// (BTreeSet, row-major). `origin` must be in bounds; the origin cell itself
/// is always visible.
pub fn visible_cells(zone: &Zone, origin: Point, radius: u32) -> BTreeSet<Point>

/// Whether the single cell `target` is visible from `origin`. Equivalent to
/// membership in `visible_cells`, but early-exits without allocating the set
/// (per-actor detection calls this once per turn; set-building is for
/// rendering/queries over the whole frame).
pub fn is_visible(zone: &Zone, origin: Point, radius: u32, target: Point) -> bool
```

- **No `HashSet`/`HashMap`** in simulation code (clippy.toml rule): the set is a
  `BTreeSet<Point>`, giving a deterministic row-major iteration order for free — this
  is the "deterministic ordering" requirement, satisfied by construction.
- No RNG, no event dispatch, no script calls, no allocation beyond the returned set.
- The per-cell `is_visible` path is the hot-loop-facing form; per-actor AI calls it
  once per turn, never the full set.

### 5.2 Per-entity sets (derived, never stored)

- Visibility is **per-viewer derived state computed on demand** (m6-world.md §5.2's
  standing prohibition on a `Zone` bitfield stands). There is no visible-set cache in
  this milestone: at demo scale a fresh per-turn computation is cheaper than an
  invalidation story, and caching would introduce exactly the staleness class §9 rules
  out. If a future milestone measures otherwise, the cache would be an explicit
  derived-frame structure keyed by `(entity, position, radius)` with event-driven
  invalidation — out of scope here (§13 Q4).
- The sim-level query surface (in `crates/tessera/src/sim.rs`, alongside
  `renderables()`):
  - `Sim::visible_cells(entity) -> Option<BTreeSet<Point>>` — the entity's sight radius
    (its `Sight` part, §6.2; a fixed default when absent) applied to its zone at its
    position. `None` when the entity has no position or no zone is loaded.
  - `Sim::is_visible(from_entity, x, y) -> bool` — the per-cell form.
- These are pure readers, like `renderables()`: no event dispatch, no mutation.

## 6. Scripting surface and FOV-based detection

### 6.1 API additions (additive; `TESSERA_API_VERSION` stays 1)

Two read-only calls on the host trait (`crates/tessera-script/src/host.rs`) and their
`engine.*` bindings, exactly mirroring how `engine.distance`/`engine.path` wrap the
trait today:

- `engine.visible(from, x, y) -> bool` — `is_visible` (§5.1) against `from`'s position
  and sight radius.
- `engine.visible_cells(from) -> table` — the sorted visible set as a Lua array of
  `{x, y}` rows (bounded by the radius, so scripts never loop the map; architecture §6's
  "no map loops in scripts" holds — one native call, and scripts that want the whole
  set get it in one shot).

Both return `nil`/`false` fail-closed for unknown entities, matching every existing
host read. Nothing existing is removed or re-semanticized, so the version stays 1
(m6-world.md §6.3's additive rule).

### 6.2 Sight radius as tuning data

- New blueprint part `Sight { radius: int (1..=MAX_SIGHT_REACH, default 8) }`, defined
  in the same declarative style as `GoblinBrain`/`RaiderBrain` parts today
  (`engine.define_part`). The **player blueprint and creature blueprints carry their own
  `Sight`**; a viewer with no `Sight` part uses the default radius (so every entity is
  always well-defined for rendering).
- The existing brain parts keep `detect` (the chase-aggro distance gate). Detection
  becomes radius **and** occlusion; `detect` stays a pure Luau tuning constant
  (architecture §6), and `Sight.radius` is blueprint data.

### 6.3 Detection policy (Luau) — replacing straight-line distance

The current detection is `local d2 = engine.distance(me, foe); if d2 and d2 <= detect^2
then chase/attack else wander` (`data/base/scripts/goblin_ai.luau`, and identically in
`raider_ai.luau`). M8's replacement, owned by the scripts:

```lua
local visible = engine.visible(me, foe.x, foe.y)
local d2 = engine.distance(me, foe)
if visible and d2 and d2 <= detect * detect then
  -- chase/attack as today
else
  engine.wander(me)  -- goblin demo; raider just holds (policy unchanged)
end
```

- `engine.visible` is one native call per actor per turn — the hot loop stays native
  and makes **no script calls** in either direction.
- Policy stays script-owned: a stealth-aware creature later (S7) layers alertness on
  the same `engine.visible` primitive; a blind creature sets `Sight.radius` low. No
  native change per policy.
- The demo goblin's `GoblinBrain.detect = 10` and raider `RaiderBrain.detect = 40` are
  unchanged tuning; their behavior changes only where a wall now stands between
  goblin and player.

## 7. Player visible-tile rendering

- **Every drawn cell is gated on the player's visible set.** `build_cells()`
  (`crates/tessera/src/sim.rs`) currently paints terrain everywhere then overlays
  entities; it gains a visible-set filter: terrain and entity tiles are drawn only for
  cells in the player's set; invisible cells are not drawn at all (the renderer's
  background shows through — no fog artwork in this milestone).
- `renderables()` gains a visibility-aware consumer (or the filter is applied where
  targets feed `build_cells`): an entity standing in an invisible cell is not drawn.
  The player always draws.
- The headless map text (`run_headless`) applies the **same** filter through the same
  helper, so headless output and the windowed frame agree cell-for-cell (§8 parity).
- The renderer remains a pure reader: it computes nothing, decides nothing; it consumes
  the native set via the sim-level query (§5.2).

## 8. Headless/rendered parity

- One test builds the draw cells both ways — `build_cells` with the player's visible
  set, and the `run_headless` map text — and asserts the glyph at every cell matches.
- A second test asserts the drawn-cell set equals the native `visible_cells` set for
  the player's position/radius (rendering consumes exactly the primitive's output; a
  demo acceptance criterion below re-checks this by eye).
- Parity of the primitive itself is pure-function: for the same zone bytes, origin and
  radius, two runs produce equal sets — asserted directly (no seed involved).

## 9. Derived-frame state and save/load

- **Nothing FOV-shaped is serialized.** `SaveData` (`crates/tessera-core/src/save.rs`)
  already stores only entities' parts, scheduler, RNG streams and wind-ups; visibility
  is derived from stored terrain + stored positions + blueprint `Sight`, so it is
  rebuilt on load by the first query/render — the same rebuild philosophy the S1
  `Derived` cache adopted (derived values are never saved, always recomputed).
- **`SAVE_FORMAT_VERSION` does not change.**
- **Stale visibility cannot survive a mid-encounter save**: there is no stored
  visibility to go stale. A save taken while the player sees an enemy, loaded later,
  re-derives the set from the restored positions — identical, because the primitive is
  a pure function of already-saved data. Test: save→load at a fixed mid-encounter state,
  then assert `visible_cells` before save equals the set after load.
- The one real save/load interaction is the known `RenderTile`-is-not-a-part pitfall
  (round-trip restores must assert `renderables()`/drawn cells survive, not just stats);
  the M8 round-trip test therefore asserts the **drawn visible cells** survive, which
  subsumes that check for the player's view.

## 10. Human-runnable demo

Setup: from the repository root, run the shipped display-free fixture:
`cargo run -p tessera-core --example fov_preview --quiet`. It contains authored
doorway and L-corner maps and uses fixed viewer positions, so it needs no GPU or
window. In the interactive game, controls are arrows/WASD, `hjklyubn`, or the
numpad to move, with `.`/Space/numpad-5 to wait. The fixture is the runnable
doorway/corner marker for this acceptance; the AI and rendered/headless evidence
below is exercised by the focused `fov_detection` and `fov_render` tests.

Expected observations (each maps to an acceptance criterion):

1. **Doorway occlusion:** stand before the wall; only the wall face is drawn. Step
   into the doorway: both connected corridors light up, the rest of the wall stays
   dark. Moving one cell past the doorway re-lights exactly the far corridor's cells.
2. **Around-corner occlusion:** at the L-corner, the far leg's cells are invisible
   until you round the corner by one cell; the corner-peek effect (a single diagonal
   cell visible around the corner) is observable and is the documented §4.4 behavior.
3. **AI detection:** with the goblin hidden behind the wall 3 cells away (well inside
   its `detect = 10` range), the goblin does **not** chase (pre-M8 it charged through
   the wall at distance 3). Step into the shared sight line: the goblin begins its
   path chase; break the line again with one step and it resumes wandering on its
   next turn.
4. **Radius cap:** in the open corridor, the lit region is the expected circular-ish
   extent, not the whole map (the pre-M8 demo drew everything).
5. **Rendered/headless parity:** the `fov_render` suite builds the same visible
   cells for the renderer and headless text path and asserts glyph equality at
   every cell; it also asserts the drawn set equals the native `visible_cells`
   result. This is the display-free parity check for the fixed fixture.

## 11. Slice intent this spec must not preclude (context, not scope)

From `Design/Slice - Starting Region.md` (ruins, amended 2026-10-18): *forest ruins* are
"overgrown (flammable undergrowth, foliage for stealth, **short sight lines**…)"; *plains
ruins* have "**long sight lines, little cover** and flammable grass (hard on Rogues,
easy for ranged enemies, a Knight's Charge shines)"; and the tactics it tests: "wall gaps
act as chokepoints… partial cover and foliage for stealth and Ambush at corners".
`Design/Combat and Abilities.md` lists "cover/line of sight" as terrain work via the
lightweight cell-property model, and `Design/Classes/Rogue.md` requires perception
range + alertness modified by "light and line of sight".

M8 delivers exactly the primitive layer this rests on and stays out of the rest:

- **Sight-line orientation** (short forest vs long plains) is a *tuning/biome-data*
  concern: sight radii are per-viewer part data, and later biome stamps can set or
  modify them — no native constant bakes in either ruin variant. The plains ruin's
  long sight lines are already emergent: open floor + radius r means full-radius
  sight lines; the forest's short lines need foliage opacity, which is **cell-property
  work deferred to the slice** (S6 terrain tags / S9 biomes / S7 stealth), not M8.
- **Tactical cover** (partial cover at corners, Ambush) needs an opaque-but-
  lower-than-wall property — again the extension point: `is_opaque` is a named
  predicate precisely so a later cell-property layer extends it without touching
  walkability or the shadowcaster.
- The `door` cell tag already authored by zones stays transparent in M8; a closed-door
  opacity rule would be the first cell-property opacity consumer (§13 Q1).

## 12. Tests

All in `crates/tessera-core/tests/` (primitive) and `crates/tessera/tests/` (sim/render
parity); behavior-named, no milestone labels (the repository guard scans crates/):

1. `occlusion_matrix` — small authored zone: doorway, L-corner, straight wall; asserted
   visible/hidden sets per viewer position (the §10 expectations, headless).
2. `wall_faces_are_visible_and_do_not_shadow_themselves` — wall cells in a lit run are
   visible; floor behind them is not.
3. `radius_bounds_and_origin` — origin visible; radius 0 → just the origin; radius
   larger than the zone clips; origin at zone edge/corner never goes out of bounds.
4. `asymmetric_diagonal_cells_are_recorded` — pins the §3 asymmetry on the canonical
   corner case (a comment states it is the accepted behavior, not a bug).
5. `pure_function_parity` — same zone/origin/radius, two calls, identical sets; no RNG
   stream is touched (assert the sim's `SimRng` state is unchanged across a query).
6. `detection_uses_visibility` — headless scripted run: player and goblin on opposite
   sides of a wall inside `detect` range → goblin wanders; shared sight line → goblin
   paths. (Replaces the straight-line-only expectation.)
7. `save_load_rederives_visibility` — mid-encounter save → load → `visible_cells`
   equal; drawn visible cells survive the round trip (§9).
8. `headless_and_rendered_cells_match` — §8 parity.

## 13. Open questions

- **Q1 — closed doors.** No door entity or closed-cell state exists. When the slice's
  cell-property work lands (S6/S9), closed doors should become opaque consumers of the
  `is_opaque` extension point. No decision needed for M8; flagged so nobody assumes
  doors are permanently transparent.
- **Q2 — fog of memory.** Explored-but-unseen rendering (dimmed memory) is deferred;
  the visible-only filter is structured so a memory layer adds a second set + draw
  mode later without reworking the primitive. Owner call when the slice wants it (S4b
  game-UI shell is the natural moment).
- **Q3 — symmetry pass.** Accepted asymmetry (§3); add a reverse pass only if playtest
  or sim review flags AI behavior as unfair. Deliberate change, pinned by test 4.
- **Q4 — visible-set caching.** Per-query computation now; a measured need would
  introduce a keyed derived cache with event invalidation. Not decided now.
- **Q5 — player sight radius value.** Default 8 is proposed as the `Sight` default and
  player blueprint value; final feel number belongs to the owner at demo review (pure
  data, no code implication).

## 14. Decomposition (for the follow-on breakdown)

Three builder PRs, each independently reviewable (~300–500 changed lines, branching
from `origin/main` in sequence), then the lead-authored docs/cleanup pass:

1. **Shadowcasting + visible set** — the native primitive (§4–5): `is_opaque`,
   `visible_cells`, `is_visible`, the `Sight` part, tests 1–5. No detection, no
   rendering change; the primitive lands unused by gameplay, which keeps the review
   surface purely algorithmic.
2. **Detection integration** — script API reads (§6.1), goblin/raider policy rewrite
   (§6.3), demo-zone content for the detection scenarios, tests 6–7. Review surface:
   the native/script boundary and the policy delta.
3. **Rendering + demo + parity** — `build_cells`/`renderables` visibility filter (§7),
   headless map filter, tests 8 + the shipped `fov_preview` doorway/corner fixture,
   §10's human-runnable demo documented and exercised. Review surface: the
   pure-reader render seam and the observable demo.

The final lead docs pass updates `docs/roadmap.md` (M8 checkbox), `docs/architecture.md`
(§8 M8 line and §3/§5 wording where "FOV (later)" reads stale), and README status
together.
