# Tessera architecture plan

Status: implementation status reconciled through S5 (2027-01-01). Decisions marked **(decided)** were settled with the project owner;
everything else is a proposal to revisit when its milestone starts. Library choices were made
from prior knowledge, so re-check versions and maintenance status before adopting each one.

## 1. Decisions

| Topic | Decision |
|---|---|
| Language | Rust (stable, 2024 edition) **(decided)** |
| Platform | Desktop only. Web is out of scope **(decided)** |
| Look | ASCII/glyph tiles first; sprites possible later; tiles easy to swap per entity **(decided)** |
| Scripting | Luau via `mlua` (proposed; confirm at M4) |
| Engine style | Thin custom engine on small libraries, not a game framework |
| Name | Tessera: a single tile in a mosaic **(decided)** |

## 2. Design principles (borrowed from Caves of Qud)

1. **Blueprints.** Entities are described in data and inherit from each other
   (`Creature -> Humanoid -> Goblin`).
2. **Parts.** An entity is a bag of small components. Mods can add new ones.
3. **Events.** Parts talk through named events (`BeforeMove`, `TakeDamage`). Any part or script
   can intercept, modify or veto them. This is what produces emergent interactions and makes
   mods powerful.

Content goes in data files, behavior in scripts, and a small native core underneath.

## 3. Technology choices

| Concern | Choice | Why |
|---|---|---|
| Windowing/input | `winit` | Standard, maintained. `sdl3` is the alternative if gamepad/audio become painful |
| Rendering | `wgpu` + custom instanced cell renderer | One quad per cell and a texture atlas. Runs on Vulkan, Metal, DX12 |
| Dev UI | `egui` | Inspectors and a console (M7) |
| ECS / entity store | `hecs` or standalone `bevy_ecs` for native components, plus a dynamic part map for mod-defined data | Fast queries without Bevy's API churn. Bevy proper is avoided: its ECS wants compile-time components, which clashes with mods that define components at runtime |
| Scripting | Luau via `mlua` | Built-in sandboxing, gradual types, small. Plain Lua 5.4 is the fallback if Luau's build is a problem |
| Data formats | TOML (blueprints, tilesets, manifests), JSON for patches, via `serde` | Human-editable, strictly typed on load |
| Hot reload | `notify` | Instant content iteration (already used for tilesets) |
| RNG | `rand_chacha` (ChaCha8) behind `SimRng` | Deterministic worldgen and replays |
| Pathfinding/FOV | Own implementations (A*, Dijkstra maps, shadowcasting), or the `pathfinding` crate | Small, and you will want to tune them |
| Noise | `noise` or `fastnoise-lite` | Procgen |
| Save/load | `serde` + `postcard`/`bincode`, versioned schemas, zstd | |
| Logging/profiling | `tracing`, Tracy | |
| Tests | `cargo test`, `insta` snapshots, `criterion` benchmarks, `cargo-nextest` | |

The slice's game UI is native world-rendered overlays over the game world (Qud-style); `egui` remains the dev-tool layer for the console and inspector (M7).

`bracket-lib`/`rltk` are avoided: convenient, but lightly maintained and not built for heavy moddability.

Versions actually in use at M1: wgpu 30, winit 0.30, rand_chacha 0.10, toml 1, serde 1, notify 8,
font8x8 0.3.

### Alternatives considered

| Option | Verdict |
|---|---|
| C# + Godot 4 | Closest to Qud's stack, but Godot's node tree fights a custom ECS; it would be a renderer only |
| C++ + flecs + SDL3 + Lua | flecs suits mods well, but build and memory-safety costs are higher |
| Go + Ebitengine | Weak generics for ECS, few scripting options |
| Python + python-tcod | Fast prototyping, too slow for a large simulation, poor mod story |

## 4. Workspace layout

Current crates are `tessera-core`, `tessera-script`, `tessera-mods`, `tessera-render`, and `tessera` (binary + library surface). World/zone/FOV/pathfinding currently live inside `tessera-core`, and the native game UI lives inside `tessera`:

```
crates/
  tessera-core/     # ECS world, blueprint loader, event bus, turn scheduler, zones/FOV/path, RNG, VFS, tile registry, saves
  tessera-script/   # Luau runtime, sandboxing, API bindings          (M4)
  tessera-mods/     # discovery, manifests, dependency/load order, patching   (M5)
  tessera-render/   # wgpu cell renderer, atlas, dual world/UI profiles
  tessera/          # binary + harness lib: sim, script bridge, native UI, optional egui devtools
data/base/          # shipped content, same format as mods
docs/
```

Crates are split when a second consumer or a dependency boundary justifies it, not up front (separate `tessera-world` / `tessera-ui` crates are deferred until needed).

### Design diagrams

The implementation-level diagrams live in [`docs/design/`](design/README.md):

- [System boundaries](design/system.md)
- [Runtime turn loop](design/runtime.md)
- [Entity broker and persistence](design/ecs.md)
- [Typed event bus](design/events.md)
- [Script bridge](design/script-bridge.md)
- [World, zones, generation, and spatial queries](design/world.md)
- [Native game UI](design/ui.md)
- [World and UI render profiles](design/ui-profiles.md)

They use the current Rust identifiers and mark planned boundaries explicitly.

## 5. Core model

- **Blueprints.** A data file defines an entity: `inherits`, a list of parts and their
  parameters, and event handlers (native or script).
- **Events.** A typed bus with priorities and cancel/modify semantics. Scripts and native parts
  register handlers on equal terms.
- **Turn scheduler.** Energy/speed-based (as in Qud and Brogue), supporting varied speeds and effects.
- **Simulation and presentation are separate.** The simulation is headless and deterministic, so
  it runs in tests and a CLI. The renderer only reads state.
- **Mods are the base game's format.** Base content is just a mod. Mods can add, override or
  patch (`replace`, `merge`, `remove`) any blueprint, and add scripts, tiles, strings and
  worldgen hooks.
- **VFS.** All content loads through the `Vfs` trait (directory and in-memory today; zip for
  distributing mods at M5). Tests use in-memory content.

### Tile ids (implemented in M1)

Entities never reference a glyph or sprite directly:

```toml
# blueprints
[Goblin]
inherits = "Humanoid"
parts.Render = { tile = "creature.goblin" }

# tiles/ascii.toml
"creature.goblin" = { glyph = "g", fg = "#c8a060" }

# tiles/sprites.toml  (later, optional)
"creature.goblin" = { sprite = "creatures/goblin.png", tint = ["#c8a060", "#503820"] }
```

- One render path: the renderer draws instanced quads from an atlas. Glyphs are bitmap-font
  entries packed into it; sprites become more atlas rectangles, so moving to sprites adds
  content, not a renderer.
- Fallback chain: active tileset, then glyph tileset, then a visible magenta `?`.
- Later tileset files override earlier ones per id, so one entity can get a sprite at a time
  and a sprite pack is just a mod containing a tileset.
- Hot reload updates the screen on save.
- Qud-style recoloring: sprites authored in grayscale (or two marker colors) and tinted from
  `fg`/`detail` at draw time.

### World and UI render profiles

One window, one surface, two cell grids in one frame:

- `world_profile()` — the tile world, 80x50 tiles at 16 design pixels per tile. Tile geometry
  never changes with window size or UI density.
- `ui_profile_custom((SCREEN_W, SCREEN_H), UI_DENSITY)` — the native game UI at the approved
  density of 2: each logical text cell is two glyph cells per axis, so the shipped 114x57 shell
  (34 log columns beside the world, 7 panel rows under it) composes into a 228x114 grid of 8px
  glyph cells. Density raises glyph resolution; it does not move the accepted regions.
- `Profiles::view(surface, FitPolicy::Letterbox)` fits both grids as one frame with a single
  uniform scale and centred letterbox bars on windows smaller than the frame. `Renderer::resize`
  and `WindowEvent::ScaleFactorChanged` re-derive that transform; a zero-sized surface is a
  no-op. `Renderer::hit` / `Renderer::cell_at` invert it for pointer hit testing and reject
  letterbox or out-of-grid points.

Draw order is fixed: the world pass clears the surface, the UI pass loads on top, and the
devtools-only `egui` overlay loads last. See
[World and UI render profiles](design/ui-profiles.md) for the transform details and runnable
commands, and [Native game UI](design/ui.md) for the UI/control boundary.

## 6. Mod and script safety

- Each mod has a `mod.toml` manifest: id, version, dependencies, load-order hints, engine API version.
- Scripts run in a Luau sandbox with no `io`/`os`, an instruction/time budget per call, and
  access only to the exposed API. No network access.
- The API is versioned and documented, and the base game uses it too, so it is always exercised.
- Native plugins (dynamic libraries) are possible on desktop but deferred; do not start there.
- Keep the sandbox and budget rules above, and put as much game logic in scripts as possible.
  Core owns the primitives and invariants; scripts own the rules, policy and tuning.
- Core (native) owns: grid and map storage, walkable and occupied queries, distance, deterministic
  A* pathfinding, recursive-shadowcasting FOV and visible sets, the seeded RNG streams, event dispatch, the scheduler, spawn and
  despawn, and emitting a `Died` event when health reaches 0.
- Scripts (Luau) own: the AI policy (wander, chase when within range, attack when adjacent), the
  death and respawn policy (where to respawn, the respawn timer, what to spawn), and all tuning
  constants (detection range, respawn delay, turn counts). Hot loops stay native: a script decides
  per actor per turn and does not loop over the map; each path search and nearest-tile search is
  one native call.

## 7. Determinism rules

See [determinism.md](determinism.md). Short form: seeded `SimRng` per system via `fork`, no
`HashMap` iteration in simulation code, single-threaded simulation, simulation crates have no
windowing/GPU dependencies.

## 8. Milestones

Run as small batches with human review between each.

- [x] **M0 Scaffold:** workspace, CI (fmt, clippy, test), dual MIT/Apache-2.0 license, VFS trait, seeded RNG, determinism rules.
- [x] **M1 Tile renderer:** atlas renderer, tile-id registry, movable `@` on a hardcoded map, tileset hot reload.
- [x] **M2 Data-driven entities:** blueprint loader with inheritance, spawning from data, hot reload, ECS plus dynamic part storage.
- [x] **M3 Events and turns:** `Move`, `Attack`, `TakeDamage` events, speed-based scheduler, headless simulation tests.
- [x] **M4 Scripting:** embed Luau, minimal API (`spawn`, get/set part, `on(event)`), one behavior (a zapping goblin, the Zapper demo) written entirely in script.
- [x] **M5 Mod loader:** manifests, load order, patch operations, zip-able folders via the VFS, sample mod that changes a blueprint and adds a script.
- [x] **M6 World slice:** zones/chunks, cave worldgen, pathfinding, basic AI (wander/chase).
  Demo acceptance (all required, shown in the running demo):
  1. The map is loaded from data, then the player and one goblin are spawned from blueprints.
  2. The goblin wanders randomly, using the seeded `SimRng` stream.
  3. When the player is within 10 tiles by straight-line distance, the goblin moves toward the player along a path and attacks when adjacent.
  4. When the player dies, the player respawns at the start tile. If that tile is occupied, use the nearest free walkable tile.
  5. When the goblin dies, a new goblin spawns after 5 PLAYER turns, at a random walkable empty tile.
  Execution order: M4, M6 (world slice and demo), M5 (mod loader), M7, M8.
- [x] **M7 Saves and tooling:** versioned saves, debug console, egui entity inspector.
- [x] **S1 Stats and derived values:** typed `Attributes`, `Level`, and `Bonuses`; script-owned formulas in `rules/stats.luau`; eager recompute/finalization into cached `Derived`; save rebuild; read-only inspector and console projection.
- [x] **S2 Melee combat, gear, and Knight:** typed `Attack` resolution through `BeforeHit` and hit/miss/block/crit/damage/death events; named `combat` RNG stream; equipment/inventory and item parts with armor-load speed recompute; Knight/Goblin Raider content; and the seeded doorway/open phase-1 batch harness.
- [x] **S3 Abilities and statuses:** declarative Knight skills with rank scaling, charges/cooldowns, adjacent/line/area legality, status lifecycle and save persistence, telegraphed wind-ups, cancellation/completion, phase-2 bands, and no-stun-lock verification. Headless traces cover the native/script boundary; the human UI surface remains in S4b.
- [x] **S4 Skills and progression:** persistent `Progression`, `Teacher`, `Tome`, class/race build and skill-rank state; native validation with Luau cost/discount policy; console character creation/training; save format v5 (fail-closed rejection of older versions pre-release); deterministic build decisions and byte-identical replay, including renderable state after load.
- [x] **S4b Game UI shell:** native `wgpu` instanced-cell/glyph-atlas overlays for the HUD, message log, menus, Knight creation, inventory/equipment, ability bar, and adjacent/line/area targeting; save/continue preserves `RenderTile` and drawn cells. `egui` remains the dev console and read-only inspector only.
- [x] **S5 Cleric:** campaign class/skill/ability data for Restoration, Aegis, Radiance, and Devotion; native healing, ward absorption, regeneration, holy damage, and persistence primitives; Cleric native HUD/message-log behavior; seeded balance fixtures and `cleric_kit_trace` save/load evidence. See the [Cleric design flow](design/cleric.md).
- [x] **M8 Field of view:** recursive shadowcasting LOS in `tessera_core::fov::visible_cells`, per-entity visible-set queries, FOV-based AI detection, and player rendering restricted to the native visible set. `tessera-render` remains a pure reader; Luau owns detection policy/tuning while native owns LOS, set ordering, and visibility queries. See the [M8 FOV design](specs/m8-fov.md) and the [FOV flow diagram](design/fov.md).

After M8, the remaining slice is planned as S6–S11 plus the S4b game-UI shell in `docs/roadmap.md`: Wizard; Rogue/stealth; creatures/AI/loot; sites/worldgen; quests/NPCs/shops; and final integration. **S0 (schema spike), S1 (stats and derived values), S2 (melee combat, gear, Knight, and phase-1 harness), S3 (abilities, statuses, Knight skills, and phase-2 harness), S4 (progression, build flow, save/replay), S4b (native game UI), S5 (Cleric), and M8 (native FOV and visible rendering) are complete**. The [Cleric design flow](design/cleric.md) and [headless trace](../README.md#cleric-slice-verification) document the merged S5 behavior. M8 can run alongside S3–S6 and the S4b shell, while S0 gates S3 (now settled). The shipped native/script boundary is explicit: `tessera-core` owns typed parts, integer arithmetic, clamping, invariants, event plumbing, target legality, timing, LOS, per-entity visible sets, visibility queries, status lifecycle, progression persistence and validation, save/world hooks, cached `Derived`, combat resolution, equipment state, and the read-only inspector projection; `tessera-script` owns ability/progression rules, per-rank scaling, targeting/effect policy, FOV-based detection policy, discounts, unlock policy, combat inputs, and tuning policy; native hot-loop reads use caches and make no script calls.

Open planning questions are recorded in `docs/roadmap.md` rather than silently decided: whether to retain S labels after M8, blueprint versus new loader kinds, declarative versus script-only effects, stat modifier and derived-value strategies, bot-policy/scenario formats, and the CI band subset.

## 9. Risks

- **Over-engineering the mod API early.** Build real content on it first, then extract the API from that.
- **Scripting performance.** Native hot loops; scripts orchestrate.
- **Determinism.** Decided at M0 (rules above); enforce in review.
- **Rust iteration speed.** Mitigate with `cargo-nextest`, `mold`/`lld`, dev-profile optimization of dependencies (already set), and putting most behavior in hot-reloadable data and scripts.
- **Luau build on all desktop targets.** `mlua` vendors Luau (C++), so CI should build it on Linux, macOS and Windows at M4.
- **8x8 bitmap font limits.** Fine for development; swap to a rasterized TTF in the same atlas when needed.
