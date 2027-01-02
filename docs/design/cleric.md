# Cleric class flow

The merged Cleric slice reuses the existing progression, ability, event, and
native UI seams. Campaign TOML and Luau policy provide class content and
numbers; native handlers enforce application order, target legality, and
persistence.

```mermaid
flowchart LR
    ClassData["data/mods/tessera-campaign/blueprints/classes.toml\nCleric"] --> Build["Sim::create_character\nclass + race + starting kit"]
    Skills["skills.toml\nRestoration / Aegis / Radiance / Devotion"] --> Build
    Abilities["abilities.toml\nAbility_Mend / Ability_WardingLight / Ability_Smite\nAbility_Renewal / Ability_ConsecratedWeapon / Ability_Blessing"] --> Build
    Policy["sim/policies/cleric_expert.luau\nheal / ward / smite decisions"] --> Dispatch["SimContext::dispatch\nEventBus"]
    Build --> Resources["AbilityResources\ncharges + cooldowns"]
    Resources --> Dispatch
    Dispatch --> Heal["Healed\nHP clamp + applied amount"]
    Dispatch --> Ward["WardAbsorbed\nStatus_Warded value before HP"]
    Dispatch --> Holy["TakeDamage\nDamageType::Holy"]
    Dispatch --> Status["StatusEffects\nRegenerating / Blinded"]
    Heal --> Metrics["KitMetrics\nheal_applied"]
    Ward --> Metrics
    Holy --> Metrics
    Metrics --> Fixtures["cleric_kit.rs\nseeded scenario metrics"]
    Resources --> Save["save/load hooks\ncharges + statuses"]
    Status --> Save
    Save --> Trace["cleric_kit_trace\nsave/load equality"]
    Dispatch --> Snapshot["ui::snapshot::build\nowned UiSnapshot"]
    Snapshot --> Frame["ui::shell::compose\nHUD + ability bar + message log"]
    Frame --> Desktop["native desktop frame\nno egui game UI"]
```

**Legend:** `classes.toml`, `skills.toml`, and `abilities.toml` are the shipped
campaign identifiers. Luau selects policy and tuning; native event handlers
apply heals, consume ward pools before HP, resolve holy damage, and persist
active resources/statuses. `cleric_kit.rs` measures the doorway/open fixtures;
all three rows land in their approved bands after the encounter-behaviour fix
(see [../balance-goblin-encounter.md](../balance-goblin-encounter.md)). The
human path is the native windowed UI;
`cleric_kit_trace` is the deterministic headless evidence.
