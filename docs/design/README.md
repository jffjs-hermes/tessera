# Engine design diagrams

These diagrams are the executable architecture map for the current engine. Node names intentionally match Rust modules and types; a node labelled **planned** is not part of the current workspace.

- [System boundaries](system.md) — crate responsibilities and data flow
- [Runtime turn loop](runtime.md) — one scheduled action through the simulation
- [Entity broker and persistence](ecs.md) — blueprints, parts, spawn, and saves
- [Typed event bus](events.md) — handlers, ordering, cancellation, and effects
- [Script bridge](script-bridge.md) — Luau/`mlua` and the native simulation boundary
- [World and zones](world.md) — terrain, generation, occupancy, and pathfinding
- [FOV and visibility](fov.md) — native LOS/visible sets, script detection policy, and rendered/headless consumption
- [Native game UI](ui.md) — the view/control layer over the simulation, and its screens
- [World and UI render profiles](ui-profiles.md) — two grids in one frame: transforms, resize/DPI refit, and inverse hit-test mapping
- [Cleric class flow](cleric.md) — campaign class data, native effects, script policy, UI, fixtures, and trace evidence

Each page has a short legend below its Mermaid diagram. The diagrams describe the implementation on `main`, not a proposed replacement architecture.
