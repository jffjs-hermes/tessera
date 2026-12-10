# Entity broker and persistence

Blueprint loading produces resolved part data; spawning stamps those parts into the dynamic broker. Saves contain state and scheduler state, while wiring is rebuilt on restore.

```mermaid
flowchart LR
    Files["blueprint TOML / patches"] --> Loader["blueprints::BlueprintLibrary\ninheritance + patch ops"]
    Loader --> World["World\nspawn_blueprint"]
    World --> Spawn["spawn / spawn_blueprint_at"]
    Spawn --> Broker["EntityBroker"]
    Broker --> Parts["PartMap\nPartTypeId -> Box<dyn Part>"]
    Parts --> Native["typed native parts\nPosition, Health, ActorEnergy"]
    Parts --> Dynamic["dynamic / script parts\nScriptPart, PartValue"]
    Parts --> Derived["effects::Derived\ncached derived values\nnever serialized"]
    Parts --> Status["effects::StatusEffects\nstacked live instances"]
    Parts --> Ability["AbilityResources\ncharges / cooldowns"]
    Parts --> Equipment["items::Equipment / Inventory\npersistent item state"]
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
    Rebuild --> Derived
    Restore --> Handlers["re-register native/script handlers\n wiring is not serialized"]
    Broker --> Despawn["despawn"]
    Despawn --> Scheduler
```

**Legend:** `PartMap` is the dynamic per-entity store alongside the native `hecs` world; there is no generic `StatusStore` facade. `Attributes`, `Level`, `Bonuses`, `Equipment`, `Inventory`, status instances, ability resources, and the active wind-up state are persistent where their save hooks require it; `Derived` and `Combat` are cached read models rebuilt after restore. Save migration preserves deterministic scheduler/RNG state and validates the pack's `zone_id`.
