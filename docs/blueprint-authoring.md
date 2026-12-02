# Blueprint authoring guide

Blueprints are TOML tables under `blueprints/*.toml`. The table name is the
blueprint id; the body declares a single parent, part payloads and scripts.

```toml
[Goblin]
inherits = "Humanoid"
parts.Render = { tile = "creature.goblin" }
parts.Health = { hp = 3 }
scripts = ["scripts/goblin_ai.luau"]
```

Allowed top-level keys are `inherits`, `parts` and `scripts`. Anything else is a
load error (the `handlers` table is reserved and rejected). Part names must be
registered in the engine or by a script that ships them; part payloads are kept
as raw TOML until spawn, so a payload shape error surfaces when the part is
built.

## Inheritance

`inherits` names one parent id, resolved across base and every loaded mod.
Resolution flattens parent into child part-by-part: a child part with the same
name replaces the parent's whole payload (no deep merge), and a child that
declares any `scripts` replaces the parent's whole script set. Missing parents
and inheritance cycles are load errors that name the chain.

## Render tiles: one id per live-entity blueprint

A blueprint that can be a live entity needs its own `parts.Render.tile`, and
tiles are additive in `tiles/*.toml` — give the creature a new tile id with the
glyph and colour you want instead of pointing it at another blueprint's tile.
The loader fails a blueprint set in which two ids claim one tile, naming both
blueprint ids and the tile, because the debug tooling identifies a live entity by
the tile its blueprint stamped: a shared tile makes every entity of that tile
resolve to the first blueprint in id order. Inheritance counts too — a child that
does not override `Render` claims its parent's tile, so override it whenever the
child can spawn. Abstract roots and non-entity blueprints (items, abilities,
statuses, tuning tables) may omit `Render`.

```toml
# blueprints/raiders.toml
[GoblinRaider]
inherits = "Humanoid"
parts.Render = { tile = "creature.goblin.raider" }

# tiles/campaign.toml
"creature.goblin.raider" = { glyph = "g", fg = "#60c060" }
```

## Patches

A mod changes an existing blueprint with a `patches/*.toml` file rather than
redeclaring it:

```toml
["Goblin"]
replace = { "parts.Render.tile" = "creature.goblin.angry" }
merge = { "parts.Health.hp" = 20 }
```

Patch paths must begin with `parts.`. Each file is all-or-nothing: if any op
fails, or if the resulting library would break a content invariant (such as two
blueprints claiming one render tile), nothing in that file is committed. Patch
files run in sorted path order per mod, in mod load order.

## Diagnostics

Load failures are collected rather than short-circuited, so one pass reports
every defect. Each diagnostic names the file and, where relevant, the blueprint
id; a failed load keeps the previously loaded library running.
