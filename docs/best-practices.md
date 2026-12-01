# Content authoring best practices

Rules of thumb for authoring blueprints, tiles, scripts and patches under
`data/`. They are not style preferences: each one either keeps the content
loadable or keeps a runtime behaviour predictable.

## Give every live-entity blueprint its own render tile id

Every blueprint that can be a live entity needs its own `parts.Render.tile`, and
tiles are additive in `tiles/*.toml`: a new creature gets a new tile id in a
tileset file rather than borrowing another blueprint's id. The loader rejects
two loaded blueprints that claim the same tile, naming both ids and the tile,
because the debug tooling fingerprints a live entity by the tile stamped from
its blueprint — with a shared tile, every entity of that tile resolves to
whichever blueprint sorts first and its identity silently changes. The same
applies to inheritance: a blueprint whose `Render` is inherited unchanged claims
the parent's tile, so a child that can be live must override it. Sharing a glyph
and colour is fine and expected — the id must be unique, the appearance need
not be.

## Respect whole-part inheritance

Inheritance is single-parent and whole-part: a child that redefines
`parts.Health` replaces the parent's entire `Health` payload, and a child that
declares any `scripts` replaces the parent's whole script set (no union). Redefine
a part only when you intend to replace all of it.

## Keep ids and kind parts consistent

An id with a kind prefix (`Ability_`, `Item_`, `Quest_`, `Skill_`, `Status_`,
`Tuning_`) must carry the matching kind part, and a blueprint carrying a kind
part must use that prefix — the sole exception is the bare abstract root id
(`[Ability]`, `[Item]`, …). The loader rejects a mismatch.

## Prefer additive mod content over redefinition

Mods layer over base by path and by blueprint id. A mod that wants to change an
existing blueprint should ship a `patches/*.toml` file (`replace` / `merge` /
`remove` at dotted `parts.*` paths) instead of redeclaring the blueprint; a
patch file is all-or-nothing, and base files on disk are never mutated. Tile
files layer id-by-id, so a mod adds new tile ids rather than redefining base
ones.

## Keep content deterministic

All collections in content are sorted-keyed (`BTreeMap`): blueprint ids, part
names, script paths and patch paths resolve in sorted order. Two loads of the
same files must produce the same library, so avoid relying on declaration order
across files.

## Fail closed and loud

Every content error names its file and, where applicable, its blueprint id, and
the whole batch is rejected so a hot reload keeps the previous library running.
When adding a new content invariant, add it as a load-time diagnostic with that
same shape rather than a silent fallback.
