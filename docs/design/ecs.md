# Entity broker and persistence

Blueprint loading produces resolved part data; spawning stamps those parts into the dynamic broker. Saves contain state and scheduler state, while wiring is rebuilt on restore.

```mermaid
flowchart LR
    Files["blueprint TOML / patches"] --> Loader["blueprints::BlueprintLibrary\ninheritance + patch ops"]
    Loader --> World["World\nspawn_blueprint"]
    World --> Spawn["spawn / spawn_blueprint_at"]
    Spawn --> Broker["EntityBroker"]
    World --> RenderTile["hecs world component\nRenderTile"]
    RenderTile --> Draw["Sim::renderables\nDrawCell mapping"]
    Broker --> Parts["PartMap\nPartTypeId -> Box<dyn Part>"]
    Parts --> Native["typed native parts\nPosition, Health, ActorEnergy"]
    Parts --> Dynamic["dynamic / script parts\nScriptPart, PartValue"]
    Parts --> Derived["effects::Derived\ncached derived values\nnever serialized"]
    Parts --> Status["effects::StatusEffects\nstacked live instances"]
    Parts --> Ability["AbilityResources\ncharges / cooldowns"]
    Parts --> Equipment["items::Equipment / Inventory\npersistent item state"]
    Parts --> Progression["progression::Progression\nXP / points / study"]
    Parts --> Teacher["progression::Teacher\nteaching caps"]
    Parts --> Tome["progression::Tome\nreadable grants"]
    Parts --> Combat["combat::Combat\nrebuilt combat cache"]
    Broker --> Alive["live entities\nhecs::Entity ids"]
    Alive --> Hot["content hot reload\nnew loads / patches affect future spawns"]
    Broker --> Snapshot["save::snapshot_entities"]
    Scheduler["Scheduler\nclock, actors, energy, speed"] --> Save["SaveData"]
    Snapshot --> Save
    Save --> Encode["versioned postcard + zstd\npack-specific zone_id"]
    Encode --> Decode["read save"]
    Decode --> Restore["restore_broker + Sim::load"]
    Restore --> Broker
    Restore --> Scheduler
    Restore --> Rebuild["RecomputeDerived\nrebuild cache after load"]
    Restore --> Pending["PendingAction\nrestore or cancel wind-up"]
    Restore --> Build["build decisions\nclass / race / skills"]
    Rebuild --> Derived
    Restore --> Handlers["re-register native/script handlers\n wiring is not serialized"]
    Broker --> Despawn["despawn"]
    Despawn --> Scheduler
```

**Legend:** `PartMap` is the dynamic per-entity store alongside the native `hecs` world; there is no generic `StatusStore` facade. `RenderTile` is a world component stamped during `spawn_blueprint`, not a packageable part, and save restore threads it separately so `Sim::renderables` and drawn cells survive continue. `Attributes`, `Level`, `Bonuses`, `Progression`, `Equipment`, `Inventory`, status instances, ability resources, and the active wind-up state are persistent where their save hooks require it; `Teacher` and `Tome` are blueprint/content parts, while `Derived` and `Combat` are cached read models rebuilt after restore. Save migration preserves deterministic scheduler/RNG state, build decisions and render tiles, and validates the pack's `zone_id`.
