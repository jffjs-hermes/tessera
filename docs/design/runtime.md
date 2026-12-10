# Runtime turn loop

`Sim::submit_action` drives the energy scheduler until an actor is ready, then `Scheduler::take_turn` dispatches through the shared `SimContext`.

```mermaid
flowchart TD
    Input["keyboard / CLI\nPlayerAction"] --> Submit["Sim::submit_action"]
    Submit --> Advance["Scheduler::advance_until_ready\nenergy / speed clock"]
    Advance --> Start["ActorTurnStart event"]
    Start --> Action{TurnAction}
    Action -->|Move| Move["Move event"]
    Action -->|Attack| Attack["Attack event"]
    Action -->|UseAbility| Ability["UseAbility event\ncharge/cooldown gate"]
    Action -->|Wait| Wait["cost turn; no action event"]
    Move --> Bus["SimContext::dispatch\nEventBus"]
    Attack --> Legal["target legality + occupancy"]
    Legal --> Before["BeforeHit\nscript/native mutators"]
    Before --> Roll["combat RNG\nhit → block → damage"]
    Roll --> Combat["Hit / Missed / Blocked\nresistance + threshold"]
    Combat --> Damage["TakeDamage → Death"]
    Damage --> Bus
    Ability --> Targets["native legal targets\nadjacent / line / area"]
    Targets --> Telegraph["PendingAction::Ability\nwind-up / aim snapshot"]
    Telegraph -->|cancel: invalid / stunned / blocked| Cancel["cancelled wind-up\nno effect"]
    Telegraph -->|completion| Bus
    Start --> Bus
    Bus --> Native["native handlers\nmap + broker"]
    Bus --> Script["ScriptBridge\nscript handlers"]
    Native --> Broker["EntityBroker\nPartMap state"]
    Native --> Effects["effects.rs\nStatusEffects / Charges\nexpiry, stacking, modifiers"]
    Script --> Broker
    Effects --> Bus
    Equipment["Equipment / Inventory\nweapon + armor parts"] --> Combat
    Combat --> Stats["Derived accuracy / defense / speed"]
    Dirty["declared dirtying events\nspawn / part change / status"] --> Recompute["RecomputeDerived event"]
    Recompute --> Bus
    Bus --> Rules["rules/stats.luau\nformula bases"]
    Rules --> Finalize["recompute::finalize_derived\nmods + clamps + HP invariant"]
    Finalize --> Cache["effects::Derived\nreplace cached values"]
    Cache --> Native
    LevelUp["LevelUp / SkillLearned\nprogression events"] --> Bus
    Build["character build\nclass / race / preset"] --> Progression["progression.rs\nvalidate points, caps, ranks"]
    Progression --> LevelUp
    Replay["progression replay\nseed + build decisions"] --> Build
    Bus --> Outcome["EventOutcome\nhandled / modified / cancelled"]
    Outcome --> Charge["Scheduler charges energy\nunless action cancelled"]
    Charge --> Next["next ready actor"]
    Broker --> Read["Sim::renderables / text_map\nread state only"]
    Zone["SimContext::map : Zone"] --> Native
    Native --> Visible["Sim::visible_cells(player)\nnative visible-set filter"]
    Visible --> Read
    Read --> Renderer["tessera-render\nread-only renderer"]
    Read --> UiRead["ui::snapshot::build\nowned UiSnapshot"]
    UiRead --> Compose["ui::shell::compose\nHUD + log + dialogs"]
    Compose --> Renderer
    Input --> UiInput["ui::state::step\nplain UI actions"]
    UiInput --> Submit

    subgraph Ownership[Ownership]
        SimOwner["Sim owns the live headless loop"]
        RendererOwner["Renderer owns presentation only"]
    end
    SimOwner -.-> Submit
    RendererOwner -.-> Renderer
```

**Legend:** `Move`, `Attack`, `BeforeHit`, `Hit`, `Missed`, `Blocked`, `TakeDamage`, `Death`, `UseAbility`, `RecomputeDerived`, `LevelUp`, `SkillLearned`, and `ActorTurnStart` are typed events. `ui::state::step` owns screen navigation and targeting cursor state only; confirmed actions become ordinary simulation input. Native validates adjacent/line/area targets, owns fixed timing and wind-up cancellation/completion, progression invariants, combat resolution, LOS, and visible-set filtering on named native paths; scripts provide ability/progression policy, FOV-based detection policy, and cached inputs. Status application uses the named `status` stream where potency rolls exist, and status expiry/stacking/modifiers are native. Equipment, inventory, progression and build inputs are persistent state, while `Combat` and `Derived` are rebuilt caches. `ui::shell::compose` is downstream of state reads and draws into the same renderer frame; it never dispatches events, advances time, feeds RNG, or mutates the broker. Native hot-loop reads use caches and do not call scripts.
