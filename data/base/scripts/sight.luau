-- tessera-api: 1
-- Sight: every viewer's perception radius, as blueprint data.
--
-- Declarative only. The native line-of-sight scan reads the `radius` field
-- straight off the entity's part, so widening a guardian's reach — or
-- narrowing a blind creature's — never needs a native change and never costs a
-- script call inside a hot loop.
--
-- A viewer with no Sight part keeps the engine's default radius, so every
-- positioned entity is well-defined. The value is clamped by the engine to its
-- reach cap, and radius 0 is legal: the viewer sees only its own cell.

engine.define_part("Sight", {
  fields = {
    radius = { kind = "int", default = 8, min = 0, max = 48 },
  },
})
