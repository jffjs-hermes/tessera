# System boundaries

The binary assembles the headless simulation and the read-only renderer. Content is loaded through `Vfs`; base content uses the same format intended for mods.

```mermaid
flowchart LR
    subgraph Content[Content boundary]
        Base["data/base\nblueprints, zones, scripts"]
        Mods["data/mods\nlocal directory or zip"]
        Vfs["tessera-core::vfs::Vfs"]
        Base --> Vfs
        Mods --> Vfs
    end

    subgraph Core["tessera-core — native deterministic simulation"]
        World["World\nblueprints + registries"]
        Zone["WorldMap / Zone\nterrain grid"]
        Broker["EntityBroker\nhecs + PartMap"]
        Events["SimContext / EventBus"]
        Scheduler["Scheduler\nenergy clock"]
        Effects["effects.rs\nStatusEffects, Charges"]
        Stats["stats.rs\nAttributes, Level, Bonuses"]
        Derived["effects::Derived\ncached derived values"]
        Combat["combat.rs\nattack resolution + combat cache"]
        Items["items.rs\nequipment + inventory"]
        Progression["progression.rs\nProgression, Teacher, Tome"]
        Fov["fov.rs\nLOS + visible sets"]
        Save["save.rs\nversioned persistence + replay state"]
        Vfs --> World
        Vfs --> Zone
        World --> Broker
        Zone --> Events
        Broker <--> Events
        Scheduler --> Events
        Effects --> Events
        Stats --> Events
        Events --> Derived
        Combat --> Events
        Items --> Broker
        Progression --> Events
        Progression --> Broker
        Zone --> Fov
        Broker --> Fov
        Save --> Broker
    end

    subgraph Script["tessera-script — Luau host"]
        Host["ScriptHost\nmlua Luau"]
        Sandbox["sandbox.rs\nrestricted globals"]
        Value["value.rs\nPartValue bridge"]
        Host --> Sandbox
        Host --> Value
    end

    Bridge["tessera::scripting::ScriptBridge\nWorldAccess + SharedSim"]
    Sim["tessera::sim::Sim\nheadless sim owner"]
    Render["tessera-render\nread-only cells"]
    Ui["tessera::ui\nUiState + snapshot + compose"]
    Inspector["devtools::inspector\nread-only snapshot"]
    Binary["tessera binary\ninput / window / CLI"]

    World --> Bridge
    Broker <--> Bridge
    Zone --> Bridge
    Fov --> Bridge
    Scheduler <--> Bridge
    Bridge <--> Host
    Sim --> Scheduler
    Sim --> Events
    Sim --> Render
    Broker --> Inspector
    Derived --> Inspector
    Render --> Binary
    Binary --> Sim
    Sim --> Ui
    Ui --> Render
    Binary --> Ui

    classDef planned stroke-dasharray: 5 5
    PlannedMods["tessera-mods — planned crate"]:::planned
    PlannedMods -. future loader boundary .-> Vfs
```

**Legend:** solid arrows are current data/control paths. `EntityBroker`, `Scheduler`, and `EventBus` are owned by the headless `Sim`; `tessera::ui` reads an owned `UiSnapshot`, composes overlays into the same cell frame, and translates keys into plain UI actions without owning simulation state. `fov.rs` owns native LOS and per-entity visible sets; the bridge exposes read-only visibility queries to Luau, whose AI scripts own detection policy. `combat.rs` resolves `Attack` using cached `Derived`/`Combat` inputs and the named `combat` RNG stream; `items.rs` owns persistent equipment/inventory parts; `progression.rs` validates persistent progression parts and dispatches `LevelUp`/`SkillLearned` while Luau supplies costs, discounts, and unlock policy. `save.rs` persists progression/build decisions and restores renderable state. `tessera-render` reads snapshots/cells and does not own simulation state. `tessera-mods` is planned as a separate crate; the current mod loading path is in the existing core/binary code.
