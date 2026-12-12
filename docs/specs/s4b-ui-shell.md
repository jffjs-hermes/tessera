# S4b spec: the native game-UI shell — HUD, message log, menus, creation, inventory, ability bar, targeting

**Status:** draft for review — every seam below is read at the verified commit and
cited; no API is invented. Where the roadmap leaves placement or tuning open, the
delta is recorded rather than hidden.

**Scope boundary:** S4b delivers the human view/control layer on top of the
capabilities that already ship (S1 stats, S2 gear/combat, S3 abilities/statuses/
targeting, S4 progression, M7 saves/tooling): a HUD, a persistent message log,
new-game/continue menus, Knight character creation, equipment/inventory screens,
an ability bar with adjacent/line/area targeting, and the input plumbing that
submits plain actions. It does NOT change simulation rules, resolution, timing,
tuning, or RNG; it does NOT build FOV or visibility (M8's, running parallel); it
does NOT replace the M7 dev console/inspector (they stay, egui, feature-gated);
it does NOT author class content beyond what S4 already ships (Knight only).

## Verified source gate

Runtime-verified, not trusted from status:

- `origin/main` is `652e6d2b1006d20def06c3373cf27e9fb9680e9b` ("docs: close S4
  progression milestone (#82)") — the S4 completion marker. Verified present at
  this commit: save format v5 (`tessera_core::save::SAVE_FORMAT_VERSION = 5`),
  the progression seams (`Sim::create_character`/`spend_attribute`/
  `train_rank`/`read_tome`), S3's `AbilityResources`/`AbilityEffective`/
  `TargetingWorld::legal_targets`, and the S4 renderable-after-load evidence.
- `docs/roadmap.md` S4b (lines 67–73) is the authorized scope contract: HUD,
  message log, ability bar, equipment/inventory, character creation,
  new-game/continue menus, the native-renderer boundary, and the 2–3-increment
  decomposition hint. This spec maps every roadmap acceptance line.
- `docs/architecture.md` §3 (last paragraph), §4 (`tessera-ui` planned crate),
  §6 and §8 agree with the board; the S4b game-UI-is-native rule is restated in
  §3 of this file's sources and is non-negotiable here.
- Every repo file cited below was read at this commit; paths are exact.

## Cited sources

| Source | What it fixes for S4b |
|---|---|
| `docs/roadmap.md` S4b | authorized scope, native boundary, decomposition hint |
| `docs/architecture.md` §3/§4/§6/§8 | renderer/input/library choices, planned `tessera-ui` crate, native vs script ownership |
| `docs/design/system.md` | binary assembles headless sim + read-only renderer; `Sim` owns the loop, the renderer "reads snapshots/cells and does not own simulation state" |
| `docs/design/runtime.md` | `PlayerAction` → `Sim::submit_action` → scheduler → typed events; renderer downstream of state reads only |
| `docs/specs/s1-stats.md` §2/§4 | `Attributes`/`Level`/`Derived` read surfaces the HUD projects |
| `docs/specs/s2-combat.md` §3/§7 | `Equipment`/`Inventory`/`ItemInfo`/load seams the gear screen projects and drives |
| `docs/specs/s3-abilities.md` §2.3/§3.2/§4/§5/§9.3 | `AbilityResources` (charges/cooldowns), status instances + stacks, target modes + legality, wind-ups, "the S4b ability bar owns the real UI" |
| `docs/specs/s4-progression.md` §7/§8/§11 | the `create`/`spend` semantics, the rank-I kit, save v5 |
| `docs/specs/m7-saves-tooling.md` §3/§5/§7 | `--save-dir`/`write_atomic`/`load` (`<name>.tess`), console seams, module-boundary + `main.rs` hotspot warnings |
| `Projects/Tessera/Specs/Slice Implementation Roadmap.md` | vault-side scope statement (no UI-specific deltas found) |
| `Projects/Tessera/Design/World and Simulation.md` | Qud-style zone-walk framing (context only; no UI decisions) |
| `Projects/Tessera/Design/Items and Gear.md` | hands/slot semantics (main+off-hand, two-handed, shield/dual-wield exclusivity) the gear screen must respect |
| `Projects/Tessera/Design/Attributes and Levels.md` | attribute effects the character sheet shows |

| Code seam (verified at this commit) | What S4b builds on |
|---|---|
| `crates/tessera-render/src/gpu.rs` | `Cell { x, y, glyph, fg, bg }` instanced grid; `Renderer::new(grid, scale)`; `render_with(cells, overlay)` — cells carry explicit coordinates, so panels are composed cells, not a second pipeline |
| `crates/tessera-render/src/atlas.rs` | `Atlas::build(&[char])` from the tile registry's charset; box/block glyphs available via `font8x8` `BOX_FONTS`/`BLOCK_FONTS` |
| `crates/tessera/src/main.rs` | `App` (winit `ApplicationHandler`), `key_to_action`, `build_cells` (pure reader), `GRID_W/GRID_H = 80/50` constants, devtools input/paint hooks |
| `crates/tessera/src/sim.rs` | `PlayerAction { Move, Zap, Bash, Wait }`, `Sim::submit_action`, `Sim::renderables()`, `Sim::log()`, `player_health`, `ticks`, `use_ability_now`, console parity seams (`equip_console`, `give_console`, `create_character`, `spend_attribute`, `train_rank`, `read_tome`), `inventory_text`, `gear_line`, `progression_text` |
| `crates/tessera-core/src/targeting.rs` | `TargetingWorld::legal_targets(actor, mode, at)`, `line_cells`, `area_cells` — the native legality/preview queries |
| `crates/tessera-core/src/turns.rs` | `TurnAction::UseAbilityNamed { index, target }` — dispatches `UseAbility { …, at: None }` (the gap §8 closes) |
| `crates/tessera-core/src/effects.rs` | `PART_ABILITIES` (`Abilities.list`), `AbilityResources` read, `resolve_use_ability` (legality gate, area/line resolve the whole legal set) |
| `crates/tessera-core/src/events.rs` | `Health { hp }`, `Position`, typed events incl. `StatusApplied`/`StatusExpired`, `UseAbility { user, ability, target, at }` |
| `crates/tessera-core/src/save.rs` | `write_atomic`/`load`/`sweep_stale_tmp`; **no directory-listing helper exists** (gap §6 closes) |
| `crates/tessera/src/devtools/*` | inspector's read-only snapshot pattern (`build_snapshot` copies under the read lock, drops it, then draws) — S4b's UI read path copies it verbatim |

---

## 1. Decisions at a glance

| # | Question | Decision |
|---|---|---|
| D1 | How is game UI drawn? | As cells in the same instanced-cell pipeline: an extended screen grid, world viewport inset, panels composed as `Cell`s. No second render pass, no new crate, no egui. *(decided — roadmap non-negotiable)* |
| D2 | Where do HUD, log, bar, dialogs sit? | A single `ui::layout::Layout` constant block: world viewport 80×50 at offset (0,0); bottom panel 6 rows (HUD stats + ability bar); right column 34 wide (32-cell message log); dialogs centered over the world region. Constants are the placement knob; owner confirms or re-tunes after the demo. *(default fixed, placement owner-open)* |
| D3 | Where does the UI code live? | New module `crates/tessera/src/ui/` in the binary crate. `tessera-ui` stays a deferred crate per m7 §7 ("split when a second consumer justifies it"). |
| D4 | How does UI read sim state? | One owned `UiSnapshot` per redraw, built under the broker read lock exactly like `inspector::build_snapshot`, lock dropped before any cell composition. UI never holds the lock while drawing and never writes. |
| D5 | What does the message log show? | The tail of the existing `Sim::log()` event lines, rendered verbatim (wrapped/truncated to the column). No new message vocabulary in S4b; humanized wording is later tuning, not scope. **Superseded by P3:** the column now reads the typed player-message channel (`Sim::player_messages()`), not the raw log; `Sim::log()` stays intact for dev console/replay consumers. See `docs/design/ui-profiles.md` § *Player log policy*. |
| D6 | What does the HUD show? | `Health.hp` / `Derived::MaxHp`, status chips (`StatusEffects` instances: id, stacks, remaining GT), ability resources (`AbilityResources`: charges x/y or cooldown-GT-remaining), `Level` + the live computed `Derived` set (max_hp, accuracy, dodge, ac,
defense, speed), the player-turn clock, and a pending-wind-up indicator. |
| D7 | Input model | All keys are translated to plain actions by native code. While an overlay/dialog is open, keys navigate the dialog and never reach the sim (the same suppression contract devtools' egui hook already enforces for console typing). |
| D8 | How does UI change state? | Only through existing seams: `Sim::submit_action`, `use_ability_now`'s scheduled-path extension (§8), `equip_console`/`unequip_console`/`give_console`, `create_character`/`spend_attribute`/`train_rank`/`read_tome`, and the console `save`/`load` executor paths. No new sim logic, no new rules, no RNG access. |
| D9 | Targeting intent | New `PlayerAction::UseAbility { index, target, at }` through `submit_action` (turn charge preserved); `TurnAction::UseAbilityNamed` gains `at: Option<Point>`. Native legality is unchanged and stays authoritative; the UI highlights using the same `legal_targets` query and refuses a confirm that would cancel. |
| D10 | New game / continue | New game = rebuild the sim through the existing zone-start path (`build_sim`) — deterministic; continue = a new read-only `save.rs` helper listing `*.tess` files (newest first) + `Sim::restore_from_save`. |
| D11 | UI glyphs | The atlas charset gains a fixed UI list (box-drawing, block, arrow) drawn from `font8x8`'s already-vendored `BOX_FONTS`/`BLOCK_FONTS`. Tile content is untouched. |
| D12 | FOV/visibility | None (M8 runs parallel). Targeting preview and the HUD ignore line-of-sight; distance-based AI unchanged. Recorded as the S4b↔M8 seam. |

---

## 2. The screen model: one grid, composed cells (D1, D2)

### 2.1 Renderer facts (verified)

- `Renderer::new(el, window, grid: (u32, u32), scale)` builds an instance buffer
  sized `grid.0 * grid.1` and a `Globals` uniform carrying the grid dims and the
  integer glyph scale (`write_globals` re-fits the scale to the window).
- `render(&cells)` / `render_with(&cells, overlay)` upload up to `inst_capacity`
  `Cell`s. A `Cell` carries **explicit** `x, y` — the shader positions by cell,
  not by index. `build_cells` (sim.rs) fills exactly the zone's `width*height`
  cells today because the window grid equals the zone (both 80×50).
- The devtools overlay path (`render_with`) already proves a second draw stage
  on the same frame; S4b does NOT use it for game UI (egui stays dev-only).

### 2.2 The change

1. **Screen grid constants replace the bare zone-size constants.** `main.rs`
   keeps `GRID_W/GRID_H` as the *world viewport* size (80×50, unchanged) and the
   UI layout adds `SCREEN_W/SCREEN_H`. The window and `Renderer::new` use the
   screen size; the world cells are emitted at offset (0,0) inside it.
2. **`build_cells` stays the pure world compositor** (zone + renderables) and
   gains an `offset: (u32, u32)` parameter (or a thin wrapper `world_cells_at`):
   same cells, coordinates shifted. The renderer instance buffer grows to the
   screen area; cells not covered by the world viewport or a panel are emitted
   as background-filled cells so the frame is always fully painted.
3. **Panels are functions from data to `Vec<Cell>`.** `ui/panel.rs` provides
   pure composition: `panel(rect, title, lines, selected) -> Vec<Cell>` (filled
   background, box-drawing border, glyph-per-char text via atlas slots), plus
   `text_line(x, y, s, fg, bg)` and `bar(x, y, width, ratio, fg, bg)` (HP bar).
   Every function is a pure `fn(...) -> Vec<Cell>` — trivially testable without
   a window, which is where most S4b unit tests live (§13).
4. **Atlas charset extension (D11).** `load_content` builds the atlas from the
   tile registry's glyph chars plus `'?'`; the UI adds its fixed extra charset
   to the same `chars` vec before `Atlas::build`. `Atlas` holds at most
   `ATLAS_COLS * ATLAS_ROWS = 256` slots; the fixed UI list (~20 glyphs) plus
   the tileset fits with margin; the build
   is fail-closed as today (missing glyphs draw slot 0).

### 2.3 The layout (D2)

```
SCREEN_W = 114, SCREEN_H = 56            (constants in ui::layout)
+0..79, 0..49   world viewport (zone inset at (0,0))
+80..113, 0..49 message log column (34 wide, 32-cell text, always visible)
+0..113, 50..55 bottom panel:
                 rows 50–51: HUD — hp bar + "HP 36/99", status chips
                             (id×stacks, remaining GT), "Lv 3  Acc 4 Dodge 8
                             Def 21 Spd 106", "turn N", wind-up indicator
                 rows 52–55: ability bar — 7 slots × ~14 cols: digit label,
                             name, "3/3 ch" or "cd 12", ready/faded
+dialogs        centered over the world viewport (inventory, sheet,
                creation, menus, inspect detail)
```

The whole layout is one `const` block; re-tuning placement is a constants
change, which is why D2 stays owner-open. Everything on screen is either world
cells (unchanged) or composed panel cells (pure functions).

---

## 3. The non-negotiable native boundary (restated, then enforced)

From the roadmap (authoritative), architecture §3, and the S4b governance rule:

1. **The game UI is rendered by the existing `wgpu` instanced-cell/glyph-atlas
   world renderer** as Qud-style overlay/dialog panels over the game world.
   `egui` is reserved EXCLUSIVELY for the M7 dev console + inspector. Any
   builder card that renders game UI through egui is rejected in review.
2. **The UI is a view/control layer over the same event bus the headless sim
   uses.** It reads through existing seams (§4) and emits plain actions (§5).
   It never owns simulation state, never feeds the RNG, never decides rules,
   legality, timing, or invariants. Player input enters as plain events.
3. **Native owns** the cell renderer, atlas, overlay layout primitives, and
   input translation. **Sim and scripts retain** state, rules, policy, tuning.
4. The dev console/inspector remain available (`--features devtools`) during
   S4b; the egui-consumed-input hook keeps suppressing game keys while console
   text is being typed, and the UI dialog state does the same for its panels.

---

## 4. The read path: `UiSnapshot` (D4, D6)

One struct, built at the top of every `RedrawRequested`, mirroring the
inspector's read-only contract (take the read lock, copy, drop, then draw):

```rust
// crates/tessera/src/ui/snapshot.rs (compiled unconditionally; no window dep)
pub struct UiSnapshot {
    pub player: PlayerView,          // pos, hp, max_hp, level, attributes,
                                     // derived (the 6 computed stats), progression summary
    pub statuses: Vec<StatusChip>,   // id, stacks, remaining GT (instances())
    pub abilities: Vec<AbilitySlot>, // index (Abilities.list order), id, name,
                                     // mode kind, charges/max or cooldown-GT-left, ready
    pub gear: GearView,              // Equipment slots + Inventory ids with
                                     // item_info names/numbers + load summary
    pub log_tail: Vec<String>,       // Sim::log() last N lines
    pub clock: u64,                  // GT (Sim::ticks) + player_turns
    pub windup: Option<PendingView>, // ability + started_at (ctx.pending_windup)
    pub entities: Vec<DrawCell>,     // renderables + positions (for targeting)
}
```

- Reads reuse existing public seams only: `Health`, `Position`, `Attributes`/
  `Level`/`Derived` parts, `StatusEffects::instances`/`stacks`, `Abilities.list`
  + `AbilityResources::state` + `ability_declaration` names,
  `items::item_info`/`load_summary`, `Sim::log()`/`ticks()`. The few
  player-view fields `Sim` already exposes (`player_health`, `player_turns_public`)
  stay; the snapshot builder is a new function in the `ui` module, not new sim
  state.
- **Determinism:** iteration is entity-id ordered (BTreeMap rules), cell output
  is a pure function of the snapshot. Two redraws of an unchanged snapshot
  produce byte-identical cells (tested, §13).
- A UI-only read of `AbilityResources.charges` must call the lazy-accrual
  **read** (`recharge_all(now)` on the read path is a state mutation!). Decision:
  the HUD readout copies the stored pool and applies the *integer accrual
  formula* read-only (`steps = (now − acc_epoch)/recharge`, capped) — the same
  arithmetic, no part write. The authoritative spend path stays native; the
  display can only be stale by a fraction of one recharge interval.

---

## 5. Input plumbing and the UI state machine (D7, D8)

### 5.1 Key map (decided defaults; keybinding wording is owner-tunable)

Movement/wait/Zap/Bash bindings are unchanged (`key_to_action` untouched for
those keys). New bindings, active only when no dialog is open:

| Key | Action |
|---|---|
| `Digit1`–`Digit7` (physical) | select ability slot N. A `user`-mode ability fires immediately; `adjacent`/`line`/`area` enter targeting mode (§8) |
| `i` | inventory & equipment panel |
| `p` | character sheet / progression panel |
| `Esc` | pause menu (Quit is a menu item). On the title screen: quit. While a dialog or targeting mode is open: cancel/close it (no menu) |

| In a dialog | Action |
|---|---|
| arrows / `hjkl` / numpad | move selection |
| `Enter` | confirm (equip / read / spend / menu item) |
| `r` | unequip the selected slot (inventory panel) |
| `Esc` | close/cancel |

### 5.2 The state machine

`ui::UiState { Play, Targeting(cursor, slot), Dialog(PanelKind, selection),
PauseMenu, Title }` — a plain enum in the `ui` module. Each `KeyboardInput`
event resolves to a `UiEvent` (move cursor / confirm / open / close) or a
`PlayerAction`; only `PlayerAction`s cross into `Sim::submit_action`. The state
machine is a pure function `step(state, key, snapshot) -> (state, Option<PlayerAction>)`
— fully testable headless.

- **Dialog capture:** while `Dialog`/`PauseMenu`/`Title`, movement keys never
  reach the sim (the same contract the devtools egui hook implements).
- **The devtools hook keeps its precedence:** console typing consumes keys
  first, exactly as today; S4b dialogs live below that hook and above the game
  bindings. Order: egui (devtools) → UI dialogs → game keys.
- **Title state at startup:** the app boots into `Title` instead of straight
  into `Play` (§6). `--headless`/`--sim` paths are untouched.

### 5.3 What the UI may submit

`PlayerAction` gains exactly one variant (§8): `UseAbility { index, target, at }`.
Everything else the UI "does" routes through the existing seams named in D8 —
menus call the same `console::execute` command paths the dev console uses, so a
UI action and its console twin are provably the same code (tested in §13).

---

## 6. Menus: title, pause, new game, continue (D10)

### 6.1 The save-list gap

`save.rs` has `write_atomic`/`load`/`sweep_stale_tmp` and the console maps
`<name>.tess`; **nothing lists a save directory**. New small read-only helper:

```rust
// tessera_core::save
pub fn list_saves(dir: &Path) -> Vec<SaveEntry>;  // *.tess only (skip .tmp/.bak),
                                                 // name + mtime, newest first
```

No VFS, no serialization changes — a directory scan consistent with the M7
"plain paths, not the content Vfs" rule (m7 §7).

### 6.2 Menu behavior

- **Title screen** (boots into it): *New Game* / *Continue* (dimmed when no
  saves) / *Quit*. Renders as a centered panel; world is not started yet.
- **New Game** rebuilds the sim through the existing `build_sim(content, zone)`
  path — the same deterministic zone-start spawn (`SIM_SEED`-derived streams,
  zone-spawn RNG) as today's boot. No new seeding surface.
- **Continue**: the `list_saves` entries; selecting one runs the exact console
  `load` executor path (`load_save_file` → `Sim::restore_from_save`), then the
  in-game log records the `CMD load` line as the console does.
- **Pause menu (Esc in play):** *Resume* / *Save* / *Continue* (load another
  save) / *New Game* / *Quit*. *Save* writes the current sim via the console
  `save` path to the fixed name `quick` (`saves/quick.tess`, atomic, overwrite);
  named saves remain a console capability. *New Game*/**Continue** confirm when
  a game is in progress ("unsaved turns since last save are lost") — the confirm
  line states the rule, it does not police it.
- All menu results (saved path / load errors / no-save-selected) print through
  the message log tail so the run stays observable.

---

## 7. Character creation, sheet, equipment/inventory (D8)

### 7.1 Character creation screen

- Flow mirrors `create <class> [race] [attribute]` exactly (s4 §7.2 semantics,
  `Sim::create_character`): class list (blueprints carrying `parts.Class` —
  Knight ships), race list (`Race_*`), then for Human the **required**
  attribute-choice point (s4 §7.2 step 5: Human's "+1 to one attribute") is a
  screen step: pick one of the five attributes; non-Human races have no step.
  A confirmed creation calls `Sim::create_character(class, race, attr)` —
  byte-identical to the console `create` (same seam, asserted in §13).
- After creation the screen echoes the same summary the console prints (class,
  race, final spread, starting points, the 7-ability rank-I kit) into the
  message log, then returns to `Play`.
- Attribute points gained later are spent in the progression panel: digits 1–5
  select the attribute, `Enter` calls `Sim::spend_attribute` (the §7.3
  soft-cap step-cost is native; the panel shows points left and the current
  step cost from the same read the console prints).

### 7.2 Character sheet / progression panel (`p`)

Read-only projection of the s1/s4 read seams: the five `Attributes`, `Level`,
`XP`/next, skill points + attr points, per-skill ranks with next-rank cost and
discount (the `progression` console table), and the five live `Derived` values.
The only write is `spend_attribute` (above). Teacher/tome flows stay console
commands in S4b (`train`/`read`); the roadmap's S4b surface names creation and
gear, not shop/teacher dialogs — recorded as out of scope (§15).

### 7.3 Inventory & equipment panel (`i`)

- Two columns: equipped slots (`EquipmentSlot` order) and pack (`Inventory`
  order, with `pack load / capacity` from `load_summary`/`pack_capacity`).
- `Enter` on a pack item → inspect detail pane (name, tier, weight, price, and
  the `ItemWeapon`/`ItemArmor` numbers the resolver reads) → confirm equips via
  `Sim::equip_console` (default slot resolution is `items::equip`'s, native);
  `Enter` on an equipped row → unequip via `Sim::unequip_console`.
- Two-handed / shield-off-hand exclusivity is **native** (`items::equip`
  error surfaces — the design's main+off-hand rules); the panel shows the
  returned refusal line verbatim instead of inventing UI-side rules.
- The panel never mutates beyond these seams and re-renders from a fresh
  snapshot (equips dispatch `RecomputeDerived`, so speed/defense settle — the
  console path already does this; the UI path is the same call).

---

## 8. Ability bar and targeting (D9)

### 8.1 The bar

- Slots are the player's `Abilities.list` in declared order (index = the
  `TurnAction::UseAbilityNamed` index), showing the blueprint display name
  (`parts.Ability.name`), the mode kind (`user`/`adjacent`/`line{range}`/
  `area{radius}` — read from the declaration), and the resource state from
  `AbilityResources`: `charges/max` (pool) or `cd <GT-left>` (cooldown), plus a
  ready/faded visual. The read-only accrual arithmetic of §4 applies.
- Digit keys select; `user`-mode abilities (e.g. Raise Shield) submit
  immediately; the rest enter targeting mode.

### 8.2 The scheduled `at` seam (the one native change)

Verified gap: `TurnAction::UseAbilityNamed { index, target }` dispatches
`UseAbility { …, at: None }` (turns.rs), so a scheduled line/area use can never
carry an aim cell even though the event, the legality check
(`ctx.legal_targets(user, mode, ev.at)`), and `resolve_ability_now` fully
support one. S4b closes exactly this gap:

```rust
// tessera-core::turns — additive fields, out-of-range index still cancels free
UseAbilityNamed { index: u16, target: Entity, at: Option<Point> }
// tessera (sim.rs) — the player entry point
PlayerAction::UseAbility { index: u16, target: Entity, at: Option<Point> }
```

`submit_action` maps it straight through; the scheduler charges 1× exactly as
the other ability variants do; native legality is untouched. `Bash`/`Zap`
stay as the demo shorthand. The direct `Sim::use_ability_now` seam stays
test-only (it bypasses the turn charge; it is not a UI path).

### 8.3 Targeting mode UX

- **Adjacent:** the legal set (`legal_targets`) highlights entities in
  Chebyshev-1; movement keys cycle them in targeting order (row-major, id-asc —
  the s3 §4.1 order); `Enter` submits `UseAbility { index, target, at: None }`.
- **Line {range}:** movement keys move an aim cursor from the actor's cell;
  the preview renders `line_cells(actor, cursor, range)` (the exact native ray,
  stopping at walls/occupancy) with legal entities on the ray highlighted;
  `Enter` requires ≥1 legal entity and submits the **first** entity in native
  targeting order as `target` plus `at = cursor`.
- **Area {radius}:** same cursor; preview renders `area_cells(center, radius)`
  with `center = cursor` (`aim_or_self` semantics); `Enter` requires ≥1 legal
  entity and submits first-in-order + `at = cursor`. Centering on the actor's
  own cell (the default-`at` case) is just the cursor parked on the player.
- **Refusal, not simulation:** a confirm with an empty legal set is refused
  silently in the UI (the same query returned empty). The authoritative gate
  remains the dispatcher's cancel path — the UI can only pre-refuse with the
  *same* native query, never substitute its own legality.
- **Wind-ups:** a telegraphed use shows the wind-up indicator in the HUD
  (`WindupStarted` → pending → completion/cancel lines appear in the log tail).
  Targeting mode exits after the confirm; a second digit press on the same
  slot is refused while the pool is empty/cooldown live (§4 readout), and the
  dispatcher would cancel it anyway.
- `Esc` cancels targeting back to `Play` with no action submitted.

### 8.4 Boundary statement for review

The UI contributes: a slot index, an entity id chosen from the native legal
set's display, and an aim cell. It contributes **no** legality computation, no
damage/status math, no timing, no RNG, no resource writes. Reviewers should
reject any handler that re-implements `legal_targets`/range math UI-side.

---

## 9. Determinism, saves, and continuity acceptance (roadmap line 6)

1. **Reads are pure:** the snapshot build dispatches nothing; redraw never
   advances a stream or the clock. A no-input windowed session is
   state-identical to a headless boot.
2. **Actions are the same actions:** every UI write path is an existing console
   seam (D8) plus the one `PlayerAction` extension (§8.2). `save`→`continue`
   mid-encounter restores RNG streams (M7 §9 tests) and the same streams
   continue; the seeded outcome of a scripted action sequence before save is
   reproduced after load.
3. **RenderTile continuity:** the S4 evidence (render tile survives load) is
   re-exercised through the UI: after continue, the map renders the same tiles
   (the drawn frame is compared in the round-trip test, §13 — not just stats).
4. **No HashMap iteration anywhere in `ui/`** (the determinism rule;
   `clippy.toml` enforces it in simulation crates — the UI module keeps the
   same rule by review).

---

## 10. The human-runnable demo (roadmap line 7)

Setup (Linux/Windows):

```
git clone … && cd tessera
cargo run -p tessera --release          # windowed, no devtools needed
cargo run -p tessera -- --headless 12   # unchanged headless smoke path
cargo run -p tessera --features devtools # console/inspector still available
```

Each roadmap acceptance surface maps to controls and expected results:

| Surface | Control | Observable result |
|---|---|---|
| HUD | play | bottom panel shows HP bar + numbers, status chips (e.g. `Staggered×1 12GT`), ability charges/cooldowns, turn clock; HP drops when the goblin lands a hit |
| Message log | play | right column shows the last events of each action (`UseAbility → TakeDamage → ApplyStatus` lines), scrolling |
| New game | title → New Game | zone boots with the deterministic spawns (`@` Knight + goblin) |
| Continue | pause → Continue | the save list appears; selecting one restores HP/position/tiles exactly as pre-save (drawn map identical) |
| Character creation | title → New Game → creation screen | pick Knight/Human (+1 attribute); the summary echoes the rank-I kit and 8 starting points, identical to console `create Knight Human might` |
| Inspect/wield | `i` → pack row → Enter | detail pane shows name/tier/weight/price and weapon/armor numbers; equipping updates the slot column and the load line; speed recompute visible in the HUD Spd |
| Ability bar | `1`–`7` | slot highlight; Raise Shield fires immediately (its line appears, charge/cooldown ticks); Bash via the bar == `x` |
| Targeting | select Bash/Point Thrust/Sweeping Cut | adjacent: enemies highlight, cycle with arrows; line: the ray preview truncates at the wall; area: the radius preview; Esc cancels with no turn spent |
| Seeded continuity | play → Esc → Save → Continue → repeat the same move sequence | the post-load log continues without a stream discontinuity; identical event lines for the identical script |

Limitation recorded: this is the running demo's path; the headless/CI
acceptance (§13) covers the same assertions without a window. M8 lands
visibility separately; nothing in the demo assumes FOV.

---

## 11. Tests (per increment, all headless — no window needed)

- **Layout/panel unit tests:** `panel_cells`/`bar`/`text_line` geometry; the
  atlas charset build with the UI glyphs; the layout constants produce a frame
  that fully covers the screen grid.
- **Snapshot tests:** build a populated broker (Knight + goblin + statuses +
  gear) → `UiSnapshot` fields exact (charges after read-only accrual, status
  chips, gear lines); unchanged-snapshot redraw is byte-identical cells.
- **Input/state-machine tests:** `key_to_action` unchanged for existing keys;
  digit→slot mapping; dialog capture (movement keys do not reach the sim while
  open); Esc semantics per state; targeting cursor→`PlayerAction::UseAbility`
  mapping for all three modes.
- **Seam-parity tests:** UI equip/unequip/give === console `equip`/`unequip`/
  `give` outputs on the same setup; UI creation === console `create Knight
  Human <attr>` byte-identical `CreationReport`; UI save/continue === console
  `save`/`load` paths.
- **Scheduler `at` tests (core):** line ability with `at` resolves the whole
  native ray set; empty-ray aim with no legal entity cancels free (no charge);
  cooldown/charge cancels unchanged; out-of-range index still cancels free.
- **Round-trip:** scripted UI flow (new game → create → equip → ability →
  save) → continue → the event log continues identically and the drawn tiles
  match pre-save (`renderables()` compared, the RenderTile pitfall guard).
- **Comment-guard hygiene:** no milestone/card labels or task ids in `crates/`
  (the guard test stays green; the UI module is new code and gets scanned by
  the docs/cleanup card like every milestone).

---

## 12. Builder decomposition (roadmap hint: 3 increments + docs/cleanup)

1. **Screen shell + HUD + message log** (~450): `ui/` module skeleton, layout
   constants, atlas charset extension, panel/bar/text primitives, `UiSnapshot`
   (player/status/abilities/clock/windup reads), HUD + log rendering,
   `build_cells` offset param + screen-grid constants + window sizing,
   world/panel frame tests. *Demo: run the window — the HUD and log are visible
   and live while playing exactly as today (keys unchanged).*
2. **Menus + creation + gear** (~500): `UiState` machine + dialog capture,
   title/pause/new-game/continue (incl. `save::list_saves`), creation screen
   over `create_character`, progression panel over the read seams +
   `spend_attribute`, inventory/equipment panel over the equip seams, seam-
   parity tests, round-trip save/continue test. *Demo: start → create Knight →
   wield gear → save → continue.*
3. **Ability bar + targeting** (~450): `PlayerAction::UseAbility` + the core
   `TurnAction::UseAbilityNamed.at` seam + scheduler tests, the bar slots and
   readouts, targeting mode for adjacent/line/area with native-query previews,
   wind-up indicator completion, full demo mapping, README controls update.
   *Demo: the §10 table end to end.*

Card 2 and 3 are independent of each other but both depend on 1's shell; all
three branch from `origin/main` directly (never stacked), and each verifies its
prerequisite content is actually merged on `main` before starting. The final
docs/cleanup card updates `docs/roadmap.md` S4b, `docs/architecture.md` §4/§8,
the README Run/controls section, and the `docs/design/` diagrams (a new
`design/ui.md` for the screen model + input routing; `system.md`/`runtime.md`
gains the `ui` module and the `PlayerAction` extension), re-scans `crates/`
for label families and card ids, and flips the milestone status only when the
board, the PRs, and the runnable demo agree.

---

## 13. Open questions, placement knobs, and out of scope

- **Placement is owner-open by design (roadmap: "placement to be confirmed
  later"):** the D2 layout block is the knob — log side/width, panel height,
  bar slot width. The demo exists to confirm or re-tune; no functional change
  follows from moving a rectangle.
- **Keybindings are decided defaults, not design-sourced:** no design note
  pins keys; `i`/`p`/digits/Esc are chosen to avoid every existing binding.
  The README documents them; re-binding is a constants-level change.
- **Message wording:** the log renders existing event lines verbatim (D5).
  Humanized prose ("You strike the goblin for 4 slash.") is a later polish
  owned by whoever owns the event-line vocabulary — not S4b scope.
- **Out of scope:** FOV/visibility (M8), teacher/tome/shop dialogs (S10 owns
  shops; teachers stay console), zone transitions/travel UI, mouse input
  (keyboard-only in S4b; the renderer has no mouse pipeline today), gamepad,
  audio, options menu, windowed resize policy beyond today's integer-scale
  fit, and any change to resolution math, status/ability rules, or tuning.
- **Residual risk (review attention):** `main.rs` is the hotspot every card
  touches (m7 §7 warning stands); keep the `App` diff to the input hook, the
  redraw hook, and the title-state boot. The `render_with` overlay closure
  stays devtools-only — the game UI composes cells *before* `render()`, never
  inside the egui pass.

## 14. Governance

This spec PR is authored as `jffjs-bots` on branch `wt/s4b-ui-shell`, review
requested from the independent reviewer lane (`jffjs-lead-bot`); the reviewer or
lead merges only the independently approved current head with required checks
passing, no unresolved human change request, and branch protections satisfied —
never bypassing protections. The merged spec is verified on `origin/main`
before the decompose card starts. Decisions D2 placement and D7 keybindings are
explicitly owner-confirmable after the demo; everything else here implements
already-decided roadmap/architecture policy.
