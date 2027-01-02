# Tessera

[![CI](https://github.com/jffjs-hermes/tessera/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/jffjs-hermes/tessera/actions/workflows/ci.yml)
![Platforms](https://img.shields.io/badge/platforms-linux%20%7C%20windows%20%7C%20macos-blue)
![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-green)

A data-driven, scriptable, mod-friendly tile-based roguelike engine in Rust,
inspired by Caves of Qud. Desktop only (Linux/macOS/Windows; CI builds and tests all three).

**Status:** M0 (scaffold), M1 (tile renderer), M2 (data-driven entities), M3 (typed event
bus + energy scheduler wired into the demo), M4 (Luau scripting), M5 (mod loader), M6 (world slice
and demo) and M7 (saves and tooling) complete, and S0 (schema spike: typed tuning, native
effects/status lifecycle, Shield Bash vertical slice) shipped. S1 (stats and derived values),
S2 (melee combat, gear, and Knight, including the phase-1 sim harness), S3 (Knight
abilities/statuses, wind-ups, and the phase-2 harness), S4 (progression, character
builds, save format v5 (fail-closed rejection of older versions pre-release), and deterministic replay), and S4b (native world-rendered
game UI shell), and M8 (native field of view, visible rendering, and FOV-based detection)
are complete; S5 (the playable Cleric slice: class data, healing, wards, holy
damage, statuses, seeded fixtures, and save/load trace) is complete. S6 remains
the next planned milestone per the roadmap.

## Run

```sh
cargo run -p tessera            # arrows / WASD / hjklyubn / numpad to move, `.`/Space/numpad 5 to wait, `e` zap, Esc to quit
cargo run -p tessera -- --headless 12   # run 12 scripted actions, print final map + event log, exit 0
cargo run -p tessera -- --ui-frame 2 --ui-panel creation  # print the native world + HUD + log + creation overlay
cargo run -p tessera -- --help
cargo run -p tessera --features devtools      # windowed devtools: backtick = console panel, F3 = entity inspector
```

Movement goes through the sim's typed event bus and energy scheduler: arrows,
WASD, `hjklyubn`, and the numpad (all eight directions — `7 8 9` / `4 6` /
`1 2 3`) submit a `Move`; `.`, Space, and numpad `5` submit a `Wait`; `e` is a
`Zap` attack toward the last faced direction. Moving into a live enemy attacks
it instead of moving (bump rule). A wall-blocked move is cancelled (costs no
energy). `--headless <n>` is the display-free smoke
path CI can run — it prints the final map then the one-event-per-line log.
`--ui-frame <n>` prints a composed native UI frame; `--ui-panel` accepts
`title`, `pause`, `inventory`, `sheet`, `creation`, or `saves`.
`--zone <id>` selects a named zone (`data/base/zones/*.toml`); the zone defaults
to the single zone in the pack. `--mods <dir>` discovers local directory and zip
mods (default `data/mods`); the shipped `sample-mod` adds a Bogling creature,
patches the base Goblin's tile and strength, and registers an Attack handler
that appears in the event log.

### Rendering and UI density

The window draws two cell grids from one glyph atlas into one frame. The map is
still the 80x50 tile world at 16 design pixels per tile. The native game UI is
the shipped 114x57 layout (34 log columns beside the world, 7 panel rows under
it) composed at the approved density of 2 — a 228x114 grid of glyph cells, so
the log, HUD and dialogs get twice the glyph resolution while the map tiles keep
their exact geometry. Both grids share one uniform scale and are letterboxed
when the window is smaller than the frame; a resize or display-density change
re-fits both, and `Renderer::hit` maps a surface point back to its world tile or
UI cell (letterbox and out-of-grid points are rejected). Full detail and the
diagram: [`docs/design/ui-profiles.md`](docs/design/ui-profiles.md).

```sh
cargo run -q -p tessera -- --ui-frame 2 --zone start --ui-panel pause  # headless frame dump
cargo test -p tessera --test ui_profiles --test ui_resize_mapping      # resize/DPI/hit-test mapping
cargo run -q -p tessera --features devtools                            # windowed; resize to watch the re-fit
```

### Saves and the debug console (headless)

Saves use the M7 versioned, compressed (`postcard` + `zstd`) format with atomic
writes and a `.bak` rotation — see `docs/specs/m7-saves-tooling.md`. They are
pack-specific: a save can only load into the same zone that wrote it
(unknown-version files from a newer build are rejected loudly).

```sh
# Save target directory (default ./saves), and load a named save at startup:
cargo run -p tessera -- --headless 2 --save-dir saves --exec "save demo"
cargo run -p tessera -- --headless 2 --save-dir saves --load demo --exec "entities"

# The typed console runs headlessly too, before the scripted actions:
cargo run -p tessera -- --headless 0 --exec "spawn Goblin 5 5" --exec "entities"
```

`--exec "<line>"` is repeatable; each line runs **between** turns, before the
scripted `--headless` actions, and prints its outcome to stdout. Every executed
command appends a deterministic `CMD <verb> ... tick=..` line to the event log,
so a headless run is a complete record of how its final state was reached.

Console grammar (whitespace-tokenized; `#` starts a comment; malformed input
prints a usage error, never panics):

| Command | Effect |
|---|---|
| `help` | list commands |
| `list` | list blueprint ids in the loaded library |
| `entities` | list live entities: `<id> <blueprint> <pos> <hp>` |
| `spawn <blueprint> [x y]` | spawn (default = zone start tile) |
| `kill <entity-id>` / `kill all <blueprint>` | despawn one / all matching |
| `print <entity-id>` | dump an entity's parts |
| `sethp <entity-id> <n>` | write the `Health` part |
| `tp <entity-id\|player> <x> <y>` | teleport (writes `Position`) |
| `save [name]` | write a save (default name `quicksave`) |
| `load <name>` | replace live state from a save |
| `clear` | clear the transcript |

The same grammar drives the **windowed** devtools build (`--features devtools`),
which is compiled only with that non-default feature (a default build keeps egui
out of the dependency graph entirely):

- **`` ` `` (backtick)** toggles the console panel — a windowed transcript with an
  input line at the bottom. Type a Card D command and press Enter: the line is
  echoed, executed between turns, and the outcome joins the transcript. While the
  console has focus, its keys go to egui, not the game (typing `s` in the console
  does not move the player).
- **F3** toggles the **entity inspector** — a **read-only** window listing live
  entities as `#<id> <blueprint> (x, y) hp=<n>` in deterministic entity-id order,
  with a per-frame snapshot taken under the broker's read lock and dropped before
  egui draws (the renderer is a strict reader). Selecting a row shows that
  entity's native part names and their `Debug` output. The inspector never
  mutates broker state; the console (`sethp`/`tp`) remains the only mutation
  path. Script-owned state (e.g. goblin AI internals) is deliberately **not**
  exposed in M7 — a scripted `describe()` hook is the eventual path.
- `--features devtools` also honors the same `--exec / --save-dir / --load`
  startup flags; the headless parser + executor above cover the grammar without
  any window.

### Progression save/replay verification

The merged S4 progression surface is directly runnable without a window:

```sh
cargo test -p tessera --test progression_budget --test progression_build \
  --test progression_replay --test progression_save_roundtrip
cargo run -p tessera --example progression_replay_trace --quiet
```

The tests cover the level-5 Knight budget (16 available, 12 spent, 4 remaining),
teacher/tome caps, v5 save/load round-trips (older versions fail closed as
`UnsupportedVersion`), and byte-identical replay. The trace prints
`before save`, `after load`, and `replayed from scratch` sections; each shows the
same level/ranks, and `tile creature.knight at (2,2)` confirms the renderable state
survived the round trip. The command exits with `PASS: save -> load and replay
produce the identical progression/build trace`. The interactive game surface is
native world-rendered UI; egui remains limited to the development console and
read-only inspector.

### Cleric slice verification

The merged Cleric content is exercised through the native desktop UI and the
display-free trace. For the full human path, start the desktop build with the
devtools console enabled and select **New Game → Cleric** (and a race):

```sh
cargo run -p tessera --features devtools -- --zone start
```

The game window uses the native world-rendered UI; press **backtick** (`` ` ``)
to open the egui development console. The console is the only egui surface;
the HUD, ability bar, status chips, message log, and dialogs remain native
overlays. In the console, create a Cleric and buy the two higher ranks that
are not in the starting kit. These commands use the existing Divine Tutor
teacher path; no teacher UI is required:

```text
create Cleric Human will
train Skill_Radiance Teacher_DivineTutor
train Skill_Radiance Teacher_DivineTutor
train Skill_Restoration Teacher_DivineTutor
train Skill_Restoration Teacher_DivineTutor
```

The new Cleric starts with **Mend**, **Warding Light**, **Smite**, and
**Blessing** on the ability bar. The first two Radiance purchases add
**Blinding Flash** (rank II) and **Consecrated Weapon** (rank III); the first
and second Restoration purchases add **Renewal** at rank III. Close the console
with backtick and confirm that all seven abilities are visible on the ability
bar: use Mend and Warding Light, let a goblin hit the ward before HP, use Smite
and Blinding Flash against an enemy, and use Consecrated Weapon, Renewal, and
Blessing to observe their damage, regeneration, and accuracy/status feedback.
Charges, statuses, messages, and the rendered state should survive **Save →
Continue**.

The same progression can be checked without a display. This command uses the
same console commands and prints the granted abilities and remaining points:

```sh
cargo run -p tessera --features devtools -- --zone start --headless 0 \
  --exec 'create Cleric Human will' \
  --exec 'train Skill_Radiance Teacher_DivineTutor' \
  --exec 'train Skill_Radiance Teacher_DivineTutor' \
  --exec 'train Skill_Restoration Teacher_DivineTutor' \
  --exec 'train Skill_Restoration Teacher_DivineTutor' \
  --exec progression
```

On the verified run, the output grants Blinding Flash and Consecrated Weapon,
then Renewal, and ends with `skill points 2`. The desktop window path was not
run in this headless environment; the exact controls and expected on-screen
results above are the human verification path. The deterministic save/load
trace is:

```sh
cargo run -p tessera --example cleric_kit_trace
```

The exact successful trace is recorded in
[`docs/verification/cleric-kit-trace.txt`](docs/verification/cleric-kit-trace.txt);
its final line is `cleric_kit_trace: ok`, and it includes the save/load equality
check `hp=true charges=true statuses=true`.

The [Cleric design flow](docs/design/cleric.md) maps the class data, native
event primitives, script policy, native UI, and trace evidence.

## M8 field-of-view demo

From the repository root, run the authored doorway/corner fixture:

```sh
cargo run -p tessera-core --example fov_preview --quiet
```

It is display-free and needs no GPU. The example uses fixed viewer positions;
in the interactive game the controls are arrows/WASD, `hjklyubn`, or the
numpad, with `.`/Space/numpad-5 to wait. The doorway frames show the far room
occluded before the gap, both corridors visible while standing in the gap, and
the far room visible from one cell past it. The corner frames show the far leg
occluded until the viewer rounds the stub, including the accepted one-cell
corner peek. Each frame reports a stable sorted visible-set prefix.

The verified run on `origin/main` (`6f9f271`) reported 52/71/59 visible cells
for the three doorway positions and 55/50 for the two corner positions; every
frame printed `set is stable = true`. Rendered/headless parity and occluded
AI detection are covered by:

```sh
cargo test -p tessera-core --test fov
cargo test -p tessera --test fov_detection --test fov_render
```

Those suites passed 10 native occlusion tests, 6 detection/native-script
reader tests, and 7 rendering/parity tests. Native owns LOS and visible sets;
Luau owns detection policy and tuning. See [the M8 FOV flow diagram](docs/design/fov.md)
and [the full M8 design and demo evidence](docs/specs/m8-fov.md).

## The demo cave

The default demo loads a cave generated from `data/base/zones/start.toml`
(`--zone start`, editing the TOML requires a restart — zone hot reload is out of
scope). `@` is the player, `g` is a goblin. Both come from blueprints: the
player at the zone's start tile, the goblin at a seeded random walkable tile.

The goblin's AI and death/respawn policy live in `data/base/scripts/goblin_ai.luau`:

- keep your distance and the `g` wanders aimlessly;
- approach within 10 tiles (straight-line distance) and it chases you, biting for
  damage when adjacent — watch `hp=` in the title bar;
- `E` (Zap) the `@` into the goblin to kill it; after 5 of *your* turns a fresh
  `g` reappears somewhere walkable;
- if the goblin kills you, you respawn at the zone's start tile.

`--headless <n>` exercises the same sim and prints the goblin's event log too.
With M8 complete, player rendering and AI detection are gated by native
recursive-shadowcasting field of view (`tessera_core::fov::visible_cells`).

While it runs, edit `data/base/tiles/ascii.toml` (e.g. change the `creature.player`
glyph or color) and the window updates immediately. A malformed edit logs a warning
and keeps the previous content.

Needs a Vulkan/Metal/DX12-capable GPU driver (wgpu). On Linux headless boxes,
Mesa's llvmpipe works.

## Layout

| Crate | Purpose |
|---|---|
| `tessera-core` | Windowless engine core: ECS + dynamic parts, blueprints, events, scheduler, zones/FOV/path, VFS, seeded RNG, tile registry, saves |
| `tessera-script` | Sandboxed Luau runtime (`mlua`), instruction budget, `engine.*` bindings |
| `tessera-mods` | Mod discovery, manifests, dependency/load order, patch application over `Vfs` |
| `tessera-render` | wgpu instanced-quad cell renderer, glyph atlas, dual world/UI profiles |
| `tessera` | Binary + harness library: sim, script bridge, native UI shell, window/input/hot reload, optional `egui` devtools |

Content lives in `data/base/`, which is meant to use the same format as mods.

## Design rules

- **Tile ids, not glyphs.** Entities reference ids like `creature.player`; tilesets map
  ids to appearance. Sprites can later replace glyphs per id with no entity changes.
  Unknown ids draw as a magenta `?`.
- **Determinism.** See [docs/determinism.md](docs/determinism.md).
- **All content loads through `Vfs`** (directory now; zip/in-memory for mods and tests).

See [docs/architecture.md](docs/architecture.md) for the full plan, [docs/design/](docs/design/README.md) for implementation diagrams, including the [native game UI](docs/design/ui.md) and [M8 FOV flow](docs/design/fov.md), [S3 integration verification](docs/s3-integration-verification.md) for the shipped ability/status evidence, and [docs/roadmap.md](docs/roadmap.md) for milestone status. Content authors should start with [docs/blueprint-authoring.md](docs/blueprint-authoring.md) and [docs/best-practices.md](docs/best-practices.md).

## License

Dual-licensed under MIT or Apache-2.0, at your option.
