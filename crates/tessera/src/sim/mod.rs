//! Demo simulation harness (energy-clock, deterministic event bus).
//!
//! Wires the core event bus and energy scheduler into the demo: the player is
//! the single scheduled actor, keyboard input is converted to a
//! [`PlayerAction`] and submitted to [`Sim::submit_action`], which runs the
//! scheduler until the player's turn then dispatches the action event through
//! the bus. A wall-collision `EARLY` handler on [`Move`] cancels any move
//! whose target is not walkable — the first content-level handler in the
//! shipped demo, and the path that proves event cancellation outside tests.
//!
//! The renderer is a strict reader: [`Sim::text_map`] / `build_cells` only
//! *read* sim state (map + player position); they never dispatch events or
//! mutate state. Redraw on hot reload is unchanged.
//!
//! # Headless
//!
//! [`Sim::run_headless`] advances the sim through `n` scripted actions with no
//! window and returns the final map + a stable, one-event-per-line event log
//! (KEY <NAME> tick=.. [fields]) suitable as the seed of the future replay
//! format. Deterministic for a fixed script and map (the sim consumes no
//! randomness — no AI, no f32, integer-only energy).

use std::sync::{Arc, Mutex, RwLock};

use hecs::Entity;
use tessera_core::ecs::{EntityBroker, PartTypeId};
use tessera_core::events::{
    EventOutcome, HandlerId, Point, RecomputeAbilities, RecomputeDerived, SimContext, TileEntry,
    UseAbility,
};
use tessera_core::rng::SimRng;
use tessera_core::save::SAVE_FORMAT_VERSION;
use tessera_core::save::{SaveData, SaveError, SaveHooks, restore_broker, snapshot_entities};
use tessera_core::stats::PART_ATTRIBUTES;
use tessera_core::tiles::TileRegistry;
use tessera_core::turns::{
    ActorEnergy, BASE_SPEED, PART_ENERGY, Scheduler, TurnAction, TurnReport,
};
use tessera_core::zone::Zone;

use crate::player_projection::{ActionContext, Subevent, project_action};
use crate::scripting::{ScriptBridge, entity_to_id, int_params};

/// Deterministic seed for the demo's forked RNG streams. The sim never reads
/// randomness (no AI), so this keeps headless output identical run to
/// run for a fixed script.
const SIM_SEED: u64 = 20_260_317;

/// An action the player can submit to the simulation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayerAction {
    /// Try to move one cell in a direction (dx, dy ∈ {-1, 0, 1}).
    Move { dx: i32, dy: i32 },
    /// The scripted `Zap` (E): dispatch `Attack` toward the currently faced
    /// direction. A wall/no-target cell is a no-op (the attack cancels or the
    /// scripted handler vetoes when out of charges).
    Zap,
    /// The scripted `Bash` (X): use the player's first granted ability (the
    /// campaign's `Ability_ShieldBash`) on the reference enemy — the
    /// declarative ability path (charge spend -> damage/status/push -> Luau
    /// assertion), with no ability script involved.
    Bash,
    /// Use the player's granted ability at `index` (the ability bar's slot, in
    /// declared order) on `target`, aiming at `at` for the ranged modes. The
    /// scheduler charges one turn exactly as the other ability actions do; an
    /// invalid index, an empty pool, a live cooldown or an aim cell with no
    /// legal target cancels without charge.
    UseAbility {
        index: u16,
        target: hecs::Entity,
        at: Option<Point>,
    },
    /// Do nothing this turn.
    Wait,
}

/// A positioned entity the renderer draws: a data-driven tile id at a grid
/// cell, resolved against the tile registry at draw time (never a hardcoded
/// glyph). Drawn in the deterministic (entity-id) order the caller supplies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderTarget {
    pub x: i32,
    pub y: i32,
    pub tile: String,
}

/// The composed build decisions of one created character: the preset plus the
mod console_api;
mod handlers;
mod progression_flow;
mod render;

#[cfg(test)]
mod tests;

#[allow(unused_imports)] // re-exported through the tessera library crate
pub use progression_flow::{CreationReport, TomeOutcome, TrainOutcome, progression_summary_from};
#[allow(unused_imports)] // re-exported through the tessera library crate
pub use render::{
    PART_SIGHT, build_cells, build_cells_at, build_visible_cells_at, cell_in, sight_radius_in,
};

use handlers::{
    SimContentNames, drain_event_lines, headless_script, install_default_handlers,
    install_recompute_abilities, install_recompute_derived,
};

/// Cumulative ability-kit metric channels for a sim: how much healing the cast
/// windows actually restored (after the clamp at maximum HP), how much damage
/// an absorb pool consumed instead of HP, and how much holy damage was dealt
/// over the whole run. Integer-only, monotonic, and never saved — these are
/// observer tallies of what the event bus resolved, not simulation state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KitMetrics {
    /// HP the heal applicator actually restored (the clamped amount).
    pub heal_applied: i64,
    /// Damage an absorb pool consumed before HP was touched.
    pub ward_absorbed: i64,
    /// Holy-typed damage dealt to any target.
    pub holy_damage: i64,
    /// Successful casts per Cleric combat ability (the LATE observers only see
    /// events the native resolver did not cancel, so these count resolved uses).
    pub mend_uses: i64,
    pub renewal_uses: i64,
    pub warding_light_uses: i64,
    pub smite_uses: i64,
    pub blinding_flash_uses: i64,
    pub consecrated_weapon_uses: i64,
}

/// Batch metrics for non-player scheduled activity: turns resolved, stagger
/// skips, resolved attacks (total, and the subset aimed at the player),
/// distinct attackers that hit the player, and the clock tick of the first
/// attack on the player (`None` when no enemy ever attacked the player).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EnemyMetrics {
    pub turns: u64,
    pub skips: u64,
    pub attacks: u64,
    pub attacks_on_player: u64,
    pub attackers: u64,
    pub first_attack_tick: Option<u64>,
}

/// The demo simulation harness: entity broker + map + rng + typed event bus +
/// energy scheduler, plus the deterministic event log.
///
/// # Locking & deferred work
/// Simulation is single-threaded; locks only exist to share handles with the
/// script bridge and read-only render/devtools snapshots. Never hold the
/// `scheduler` lock while calling `ctx.dispatch`, `host.dispatch`, or
/// `bridge.drain_deaths()`. Intra-dispatch follow-ups (`RecomputeDerived`,
/// `ApplyStatus`) flush inside `SimContext::dispatch` at depth 0; script-side
/// deferred work queues in `SharedSim::deferred` and drains at turn/action
/// boundaries once `scheduler` is unlocked.
pub struct Sim {
    ctx: SimContext,
    /// The energy-clock scheduler, wrapped in the shared handle so scripted
    /// `spawn_at` / `despawn` register/remove actors on the *same* clock the
    /// sim drives.
    scheduler: Arc<Mutex<Scheduler>>,
    player: Entity,
    /// Script host + world-access bridge sharing `ctx`'s broker
    /// (one-dispatch-path). When present, `take_turn` forwards the actor's
    /// scripted events to the host so `engine.on` handlers share the dispatch.
    bridge: Option<ScriptBridge>,
    /// Optional AI-controlled enemy (the demo Zapper) scheduled alongside the
    /// player, attacking the player on its turns.
    enemy: Option<Entity>,
    /// Last facing direction (dx, dy), for the E=Zap scripted action.
    facing: (i32, i32),
    pub log: Vec<String>,
    /// The player-facing message channel: the typed, ordered projection of the
    /// same events this sim logs raw. It is a *separate* collection, so
    /// appending to it never moves a raw line — see [`crate::player_log`]. Empty
    /// until the combat/ability projection appends to it; never saved.
    player_log: crate::player_log::PlayerLog,
    /// Typed records of the combat/ability events the action now resolving
    /// dispatched. The turn boundary drains them in causal order and projects
    /// them into the player channel (see [`crate::player_projection`]); nothing
    /// in the raw log path reads this sink.
    player_events: Arc<Mutex<Vec<Subevent>>>,
    /// Shared sink for the deterministic native event lines dispatched during
    /// a turn (`UseAbility`, `TakeDamage`, `ApplyStatus` — the headless
    /// event-log mapping). The LATE observers push here; the turn loop drains
    /// the lines into `log` right after each turn so nested events appear in
    /// causal order.
    event_lines: Arc<Mutex<Vec<String>>>,
    /// Player-turn clock: increments once per submitted player action
    /// (cancelled or not). Exposed to scripts via `engine.player_turns()`.
    player_turns: u64,
    /// Batch metrics: every non-player scheduled turn resolved, and how many
    /// of those the stagger skip seam consumed (the no-stun-lock numerator).
    enemy_turns: u64,
    enemy_skips: u64,
    /// Batch metrics: resolved enemy attacks, distinct attacking actors, and
    /// the clock tick of the first attack (arrival-pressure evidence).
    enemy_attacks: u64,
    enemy_attacks_on_player: u64,
    enemy_attackers: std::collections::BTreeSet<Entity>,
    first_enemy_attack_tick: Option<u64>,
    /// The ability-kit metric sink the observers in `handlers` tally into.
    kit_metrics: Arc<Mutex<KitMetrics>>,
    /// The registered `RecomputeDerived` handler id (unregistered/replaced on
    /// a rules reload so the new bridge's handler takes over without stacking).
    #[allow(dead_code)] // registered handler id, kept for reload wiring
    recompute_handler: HandlerId,
    /// The registered `RecomputeAbilities` handler id (same reload discipline).
    #[allow(dead_code)] // registered handler id, kept for reload wiring
    ability_recompute_handler: HandlerId,
    /// Whether a `rules/stats.luau` handler was registered at install time —
    /// the fail-closed spawn gate (a stat-ful entity without a formula owner
    /// is a spawn error, ).
    stats_armed: bool,
}

#[allow(dead_code)] // stats-slice contract seams: actor_speed/reload_rules/log
impl Sim {
    /// Build the harness around an already-spawned `player` whose broker
    /// carries a `Position` part (no script host / no enemy).
    #[cfg_attr(not(test), allow(dead_code))] // used by the sim test fixture()
    pub fn new(broker: EntityBroker, zone: Zone, player: Entity) -> Self {
        let broker = Arc::new(RwLock::new(broker));
        Self::from_shared(broker, None, zone, player, None)
    }

    /// Build the harness around a *shared* broker handle (the same one a
    /// [`ScriptBridge`] was created over, so native handlers and script
    /// handlers observe one live broker). Optionally installs the reference
    /// demo combat (base `TakeDamage` → `Health.hp` reduction), the script
    /// bridge forwarding, and an enemy actor that attacks the player.
    pub fn from_shared(
        broker: Arc<RwLock<EntityBroker>>,
        bridge: Option<ScriptBridge>,
        zone: Zone,
        player: Entity,
        enemy: Option<Entity>,
    ) -> Self {
        let mut ctx = SimContext::shared(broker.clone(), zone, SimRng::from_seed(SIM_SEED));
        // Content-level handlers (collision, base combat, script death forward)
        // are re-registered identically on every construction — a save captures
        // *state*, not wiring, and load re-runs them exactly as zone start.
        let event_lines = Arc::new(Mutex::new(Vec::new()));
        let player_events = Arc::new(Mutex::new(Vec::new()));
        let kit_metrics = Arc::new(Mutex::new(KitMetrics::default()));
        install_default_handlers(
            &mut ctx,
            bridge.as_ref(),
            event_lines.clone(),
            player_events.clone(),
            kit_metrics.clone(),
        );

        let speed = ctx
            .broker
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .typed_part::<ActorEnergy>(player, &PART_ENERGY.into())
            .map(|a| a.speed)
            .unwrap_or(BASE_SPEED);
        let mut scheduler = Scheduler::new();
        scheduler.add_actor(player, ActorEnergy::at_threshold(speed));
        if let Some(e) = enemy {
            let espeed = ctx
                .broker
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .typed_part::<ActorEnergy>(e, &PART_ENERGY.into())
                .map(|a| a.speed)
                .unwrap_or(BASE_SPEED);
            scheduler.add_actor(e, ActorEnergy::at_threshold(espeed));
        }
        let scheduler = Arc::new(Mutex::new(scheduler));
        // The stats recompute pipeline: register the `RecomputeDerived` handler
        // (native invalidate -> rules script forward -> native finalize ->
        // scheduler speed sync), then recompute every live stat-ful entity in
        // deterministic entity-id order so the cache exists before the first
        // scheduled action. Entities already carrying a `Derived` cache are
        // recomputed too (spawn-completion dirtying, ).
        let recompute_handler =
            install_recompute_derived(&mut ctx, bridge.as_ref(), scheduler.clone());
        let ability_recompute_handler = install_recompute_abilities(&mut ctx, bridge.as_ref());
        let stats_armed = bridge
            .as_ref()
            .is_some_and(|b| b.has_event_handler("RecomputeDerived"));
        // Entity-carried abilities get their effective cache before the first
        // scheduled action (rank scaling is read by the native resolver).
        let able: Vec<Entity> = {
            let broker = ctx.broker.read().unwrap_or_else(|p| p.into_inner());
            broker.entities_with_part(tessera_core::effects::PART_ABILITIES)
        };
        for entity in able {
            let _ = ctx.dispatch(RecomputeAbilities { entity });
        }
        // Install the live world state into the shared bridge snapshot so the
        // script host's map/nav reads and `spawn_at` resolve against the same
        // zone, scheduler and player this sim drives.
        if let Some(b) = &bridge {
            b.set_sim_world_state(ctx.map.clone(), scheduler.clone(), player);
            b.set_stats_armed(stats_armed);
        }
        let mut sim = Sim {
            ctx,
            scheduler,
            player,
            bridge,
            enemy,
            facing: (1, 0),
            log: Vec::new(),
            player_log: crate::player_log::PlayerLog::new(),
            player_events,
            event_lines,
            player_turns: 0,
            enemy_turns: 0,
            enemy_skips: 0,
            enemy_attacks: 0,
            enemy_attacks_on_player: 0,
            enemy_attackers: std::collections::BTreeSet::new(),
            first_enemy_attack_tick: None,
            kit_metrics,
            recompute_handler,
            ability_recompute_handler,
            stats_armed,
        };
        sim.recompute_live();
        sim
    }

    /// The stats headless demo mapping for the recompute pipeline: dispatch
    /// `RecomputeDerived` for every live stat-ful entity in deterministic
    /// (entity-id) order. Called at sim construction (spawn completion for
    /// entities stamped before the sim existed) and after a rules/tuning
    /// reload; the dirtying events dispatched inside a turn (statuses,
    /// part writes) are wired separately.
    pub fn recompute_live(&mut self) {
        let entities = {
            let broker = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
            broker.entities_with_part(PART_ATTRIBUTES)
        };
        for entity in entities {
            let _ = self.ctx.dispatch(RecomputeDerived { entity });
        }
        let able = {
            let broker = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
            broker.entities_with_part(tessera_core::effects::PART_ABILITIES)
        };
        for entity in able {
            let _ = self.ctx.dispatch(RecomputeAbilities { entity });
        }
        self.log.extend(drain_event_lines(&self.event_lines));
    }

    /// Bring every scheduled stat-ful actor's scheduler row in step with its
    /// `Derived` cache (the post-turn safety net: status dirtying recomputes
    /// run *under* `take_turn`'s scheduler lock, where the handler's inline
    /// sync skips via `try_lock`). Called right after the lock is released,
    /// before the next scheduled action; entity-id order, deterministic.
    fn sync_derived_speeds(&mut self) {
        let entities = {
            let broker = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
            broker.entities_with_part(PART_ATTRIBUTES)
        };
        for entity in entities {
            let speed = tessera_core::recompute::derived_or_energy_speed(&self.ctx, entity);
            if let Ok(mut s) = self.scheduler.try_lock() {
                s.set_speed(entity, speed);
            }
        }
    }

    /// Drain the scripted-write recompute queue (an `Attributes`/`Level`
    /// write applied by a pending `set_part` during the previous dispatch) and
    /// dispatch each queued recompute before the next scheduled action.
    fn drain_recompute_queue(&mut self) {
        let Some(b) = &self.bridge else {
            return;
        };
        let ids = b.drain_recompute();
        for id in ids {
            // The id may be a script-facing (host-assigned) id from a
            // scripted spawn; resolve through the mapping first, then the
            // plain broker bits.
            let entity = b
                .resolve_script_entity(id)
                .or_else(|| Entity::from_bits(id));
            let Some(entity) = entity else {
                continue;
            };
            let _ = self.ctx.dispatch(RecomputeDerived { entity });
        }
        let ids = b.drain_ability_recompute();
        for id in ids {
            let entity = b
                .resolve_script_entity(id)
                .or_else(|| Entity::from_bits(id));
            let Some(entity) = entity else {
                continue;
            };
            let _ = self.ctx.dispatch(RecomputeAbilities { entity });
        }
        self.log.extend(drain_event_lines(&self.event_lines));
    }

    /// Replace the rules handler with a freshly built script bridge's (the
    /// deterministic tuning/script reload seam: a content reload re-registers
    /// `rules/stats.luau` from the new library and recomputes every live
    /// stat-ful entity in entity-id order, so the cache reflects the new
    /// tuning before the next scheduled action — ).
    pub fn reload_rules(&mut self, bridge: Option<ScriptBridge>) {
        self.ctx
            .unregister::<RecomputeDerived>(self.recompute_handler);
        self.recompute_handler =
            install_recompute_derived(&mut self.ctx, bridge.as_ref(), self.scheduler.clone());
        self.ability_recompute_handler =
            install_recompute_abilities(&mut self.ctx, bridge.as_ref());
        self.stats_armed = bridge
            .as_ref()
            .is_some_and(|b| b.has_event_handler("RecomputeDerived"));
        self.bridge = bridge;
        if let Some(b) = &self.bridge {
            b.set_stats_armed(self.stats_armed);
        }
        self.recompute_live();
    }

    /// The player's current grid position (from the `Position` part).
    pub fn position(&self) -> (i32, i32) {
        match self.ctx.position(self.player) {
            Some(p) => (p.x, p.y),
            None => (0, 0),
        }
    }

    /// Read-only zone access (renderer / headless output).
    pub fn map(&self) -> &Zone {
        &self.ctx.map
    }

    /// The player's turn clock (increments once per submitted player action).
    pub fn player_turns_public(&self) -> u64 {
        self.player_turns
    }

    /// The player's pending telegraphed action, as a read-only copy:
    /// `(ability id, started_at tick, duration ticks)`. `None` when nothing is
    /// pending. Never takes the pending state — the completion turn does that.
    pub fn windup_readout(&self) -> Option<(String, u64, u64)> {
        self.ctx
            .pending_windup(self.player)
            .map(|p| (p.ability.clone(), p.started_at, p.duration))
    }

    /// Batch metrics: non-player scheduled turns resolved and the subset the
    /// stagger skip seam consumed (the no-stun-lock ratio numerator).
    pub fn enemy_turns_public(&self) -> (u64, u64) {
        (self.enemy_turns, self.enemy_skips)
    }

    /// Batch metrics: non-player activity used as arrival-pressure evidence.
    pub fn enemy_metrics_public(&self) -> EnemyMetrics {
        EnemyMetrics {
            turns: self.enemy_turns,
            skips: self.enemy_skips,
            attacks: self.enemy_attacks,
            attacks_on_player: self.enemy_attacks_on_player,
            attackers: self.enemy_attackers.len() as u64,
            first_attack_tick: self.first_enemy_attack_tick,
        }
    }

    /// Batch metrics: the ability-kit channels (healing applied, damage a ward
    /// pool absorbed, holy damage dealt) accumulated since construction.
    pub fn kit_metrics_public(&self) -> KitMetrics {
        *self.kit_metrics.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The accumulated event log, one entry per player action. Deterministic
    /// for a fixed script and map. This is the seed of the replay format.
    pub fn log(&self) -> &[String] {
        &self.log
    }

    // ---- the player-facing channel ------------------------------------
    //
    // A second, independent ordered stream: the same events rendered for the
    // player, typed rather than stringly. It is empty for every simulation
    // until a projection appends to it, and appending never touches the raw
    // log above — no reordering, no rewriting, no extra line. The seam is
    // deliberately two calls deep (`push` / `messages`), so the raw consumers
    // and the player projection cannot accidentally share a buffer.

    /// The whole player-message channel, oldest first. An ordinary move or wait
    /// never appends to it; a resolved combat or ability action appends one
    /// entry.
    pub fn player_log(&self) -> &crate::player_log::PlayerLog {
        &self.player_log
    }

    /// The player messages in causal (append) order.
    pub fn player_messages(&self) -> &[crate::player_log::PlayerMessage] {
        self.player_log.messages()
    }

    /// Append one player message and return the index it was stored at. This
    /// writes the player channel *only*: the raw log, its lines, their order,
    /// the clocks, the scheduler and the RNG streams are all untouched, so a
    /// replay of this sim is unchanged by what a projection says to the player.
    pub fn push_player_message(&mut self, message: crate::player_log::PlayerMessage) -> usize {
        self.player_log.push(message)
    }

    /// Drain the typed records the action now resolving dispatched. This is
    /// the correlation seam: the boundary that drains the raw event lines drains
    /// these too, so a record here belongs to exactly one action and never
    /// needs timestamp or string heuristics.
    fn drain_player_subevents(&mut self) -> Vec<Subevent> {
        let mut guard = self.player_events.lock().unwrap_or_else(|p| p.into_inner());
        std::mem::take(&mut *guard)
    }

    /// Render one resolved turn into the player channel: at most one message,
    /// built from the action's typed subevents. The raw log, the clocks and the
    /// RNG streams are untouched — only the player channel grows.
    ///
    /// The message's source is the *captured resolution*, not the action label:
    /// a turn whose scheduled action is a move, a wait or a bookkeeping step can
    /// still have resolved a scripted attack or ability at this same boundary
    /// (the scripted turn hook runs here), so a labelled combat action reads the
    /// action and anything else reads the events the boundary drained.
    fn project_player_action(
        &mut self,
        actor: Entity,
        action: TurnAction,
        charged: bool,
        named_ability: Option<String>,
    ) {
        let subevents = self.drain_player_subevents();
        let message = {
            let world = self.bridge.as_ref().and_then(|b| b.world());
            let broker = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
            let names = SimContentNames {
                world: world.as_deref(),
                broker: &broker,
            };
            let origin = cell_in(&broker, self.player);
            let radius = sight_radius_in(&broker, self.player);
            let sees = |cell: Point| match origin {
                Some(origin) => tessera_core::fov::is_visible(&self.ctx.map, origin, radius, cell),
                None => false,
            };
            project_action(
                &ActionContext {
                    actor,
                    action,
                    charged,
                    subevents: &subevents,
                    player: self.player,
                    names: &names,
                    named_ability: named_ability.as_deref(),
                },
                &sees,
            )
        };
        if let Some(message) = message {
            self.push_player_message(message);
        }
    }

    /// The granted ability id at `index`, for a use that cancelled before the
    /// runtime recorded its own `UseAbility` event.
    fn ability_id_at(&self, actor: Entity, index: u16) -> Option<String> {
        let broker = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
        broker
            .typed_part::<tessera_core::effects::Abilities>(
                actor,
                &PartTypeId::new(tessera_core::effects::PART_ABILITIES),
            )?
            .list
            .get(index as usize)
            .cloned()
    }

    /// The actor's first granted ability id (the unnamed-use turn action).
    fn first_ability_id(&self, actor: Entity) -> Option<String> {
        self.ability_id_at(actor, 0)
    }

    /// The player's current `Health.hp` (0 if absent), for the smoke test.
    #[allow(dead_code)] // used by the integration smoke test (crates/tessera/tests)
    pub fn player_health(&self) -> i32 {
        use tessera_core::events::PART_HEALTH;
        self.ctx
            .broker
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .typed_part::<tessera_core::events::Health>(self.player, &PART_HEALTH.into())
            .map(|h| h.hp)
            .unwrap_or(0)
    }

    /// Whether `entity` is currently registered with the scheduler (i.e.
    /// scheduled). Exposed for integration tests of scripted `spawn_at`.
    #[allow(dead_code)] // used by the integration smoke test (crates/tessera/tests)
    pub fn has_scheduled(&self, entity: Entity) -> bool {
        self.scheduler
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .actors()
            .any(|e| e == entity)
    }

    /// Translate the script-facing id returned by `engine.spawn_at` to the
    /// live broker entity (via the shared bridge snapshot). `None` when the id
    /// does not correspond to a scripted spawn.
    #[allow(dead_code)] // used by the integration smoke test (crates/tessera/tests)
    pub fn resolve_script_entity(&self, script_id: u64) -> Option<Entity> {
        self.bridge.as_ref()?.resolve_script_entity(script_id)
    }

    /// The enemy (Zapper)'s current `Health.hp` (0 if absent), for the
    /// smoke test of the player's `Zap` action.
    #[allow(dead_code)] // used by the integration smoke test (crates/tessera/tests)
    pub fn enemy_health(&self) -> i32 {
        let Some(enemy) = self.enemy else {
            return 0;
        };
        use tessera_core::events::PART_HEALTH;
        self.ctx
            .broker
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .typed_part::<tessera_core::events::Health>(enemy, &PART_HEALTH.into())
            .map(|h| h.hp)
            .unwrap_or(0)
    }

    /// The enemy (Zapper)'s scripted `Charge` count, if it carries one.
    #[allow(dead_code)] // used by the integration smoke test (crates/tessera/tests)
    pub fn enemy_charge(&self) -> Option<i64> {
        let enemy = self.enemy?;
        use tessera_core::ecs::PartTypeId;
        use tessera_core::script_part::PartValue;
        let b = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
        let part = b.get_part(enemy, &PartTypeId::new("Charge"))?;
        let sp = part
            .as_any()
            .downcast_ref::<tessera_core::script_part::ScriptPart>()?;
        match sp.0.get("charges") {
            Some(PartValue::Int(n)) => Some(*n),
            _ => None,
        }
    }

    /// Snapshot the sim's full live state into a [`SaveData`] via the hook
    /// registry. Fail-closed: any entity part not in the whitelist returns
    /// [`SaveError::UnserializablePart`]. A save captures *state*, not event
    /// handlers or blueprint wiring — those are re-registered on load exactly
    /// as at zone start ([`Sim::load`]).
    // NB: exercised by the unit/integration tests and the snapshot_smoke
    // example; the CLI --save binding lands with the headless console work.
    #[allow(dead_code)]
    pub fn save(&self, hooks: &SaveHooks) -> Result<SaveData, SaveError> {
        let broker = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
        let snapshot = snapshot_entities(&broker, hooks)?;
        let scheduler = self.scheduler.lock().unwrap_or_else(|p| p.into_inner());
        let actors = scheduler
            .actors()
            .map(|e| {
                (
                    e.to_bits().get(),
                    scheduler.energy(e).unwrap_or(0),
                    scheduler.speed(e).unwrap_or(BASE_SPEED),
                )
            })
            .collect();
        Ok(SaveData {
            version: SAVE_FORMAT_VERSION,
            zone_id: self.ctx.map.id.clone(),
            next_entity_bits: snapshot.next_entity_bits,
            entities: snapshot.entities,
            player: Some(self.player.to_bits().get()),
            clock: scheduler.ticks(),
            actors,
            rng: self.ctx.rng.clone(),
            streams: self.ctx.streams().clone(),
            player_turns: self.player_turns,
            facing: self.facing,
            pending_windups: self
                .ctx
                .pending_windups()
                .iter()
                .map(|(e, p)| (e.to_bits().get(), p.clone()))
                .collect(),
        })
    }

    /// Rebuild a sim from a saved snapshot. The zone is *not* serialized (it is
    /// a pure function of the pack), so the caller provides it — and the saved
    /// `zone_id` must match it or this returns
    /// [`SaveError::ZoneMismatch`] (saves are pack-specific; fail closed
    /// rather than teleport entities into a different map).
    ///
    /// Re-registers the demo world's default handlers exactly as [`Sim::new()`] /
    /// [`Sim::from_shared`] do at zone start (event handlers are wiring, not
    /// state, and are never saved), restores the exact entity ids so
    /// deterministic id-ordering is preserved, and restores the scheduler
    /// clock/actor energies, the ChaCha8 RNG stream, the player, facing and
    /// player-turn clock. On load the event log starts empty.
    #[allow(dead_code)] // exercised by tests + the snapshot_smoke example
    pub fn load(
        data: SaveData,
        zone: Zone,
        hooks: &SaveHooks,
        bridge: Option<ScriptBridge>,
    ) -> Result<Self, SaveError> {
        if data.zone_id != zone.id {
            return Err(SaveError::ZoneMismatch {
                saved: data.zone_id.clone(),
                current: zone.id,
            });
        }
        // Restore the broker at exact saved entity ids with all parts. Keep a
        // bridge's existing Arc and replace its contents in place: all of the
        // host's WorldAccess clones then observe the same broker as the sim.
        let restored_broker = restore_broker(&data, hooks)?;
        let broker = bridge
            .as_ref()
            .map(ScriptBridge::broker)
            .unwrap_or_else(|| Arc::new(RwLock::new(EntityBroker::new())));

        // Restore the scheduler state of record: clock + (entity, energy,
        // speed). Fail closed on an entity id that no longer resolves.
        let mut sched_actors = Vec::new();
        for (bits, energy, speed) in &data.actors {
            let e = Entity::from_bits(*bits).ok_or_else(|| SaveError::PartRestore {
                name: "ActorEnergy".into(),
                msg: format!("saved actor entity id {bits:#x} does not resolve"),
            })?;
            sched_actors.push((
                e,
                ActorEnergy {
                    speed: *speed,
                    energy: *energy,
                },
            ));
        }
        let scheduler = Arc::new(Mutex::new(Scheduler::restore(data.clock, sched_actors)));

        // Player entity: the saved handle, restored into the live broker.
        let player =
            data.player
                .and_then(Entity::from_bits)
                .ok_or_else(|| SaveError::PartRestore {
                    name: "Player".into(),
                    msg: "save has no valid player entity".into(),
                })?;

        if let Some(b) = &bridge {
            b.replace_broker(restored_broker);
        } else {
            *broker.write().unwrap_or_else(|p| p.into_inner()) = restored_broker;
        }

        // Live context over the restored broker, re-registering the default
        // handlers (never saved — wiring is re-created at zone start).
        let mut ctx = SimContext::shared(broker.clone(), zone, data.rng);
        // Restore every named stream exactly where it stood, so a save taken
        // mid-fight resumes combat draws from the same point.
        ctx.restore_streams(data.streams.clone());
        // Restore pending telegraphed wind-ups exactly: the entry carries the
        // start tick and duration, so a save taken mid-telegraph completes on
        // the same turn after a load.
        ctx.restore_pending_windups(data.pending_windups.clone())
            .map_err(|e| SaveError::PartRestore {
                name: "PendingWindup".into(),
                msg: e.to_string(),
            })?;
        let event_lines = Arc::new(Mutex::new(Vec::new()));
        let player_events = Arc::new(Mutex::new(Vec::new()));
        let kit_metrics = Arc::new(Mutex::new(KitMetrics::default()));
        install_default_handlers(
            &mut ctx,
            bridge.as_ref(),
            event_lines.clone(),
            player_events.clone(),
            kit_metrics.clone(),
        );
        let recompute_handler =
            install_recompute_derived(&mut ctx, bridge.as_ref(), scheduler.clone());
        let ability_recompute_handler = install_recompute_abilities(&mut ctx, bridge.as_ref());
        let stats_armed = bridge
            .as_ref()
            .is_some_and(|b| b.has_event_handler("RecomputeDerived"));

        // The reference enemy is the first scheduled non-player actor
        // (deterministic entity-id order); matches how `from_shared` treats the
        // demo's single scheduled goblin after a reload.
        let enemy = {
            let s = scheduler.lock().unwrap_or_else(|p| p.into_inner());
            s.actors().find(|e| *e != player)
        };
        if let Some(b) = &bridge {
            b.set_sim_world_state(ctx.map.clone(), scheduler.clone(), player);
            b.set_stats_armed(stats_armed);
        }

        let mut sim = Sim {
            ctx,
            scheduler,
            player,
            bridge,
            enemy,
            facing: data.facing,
            log: Vec::new(),
            // A loaded world starts with an empty player channel: the stream is
            // presentation state rebuilt from events, so it is not part of the
            // save and never was.
            player_log: crate::player_log::PlayerLog::new(),
            player_events,
            event_lines,
            player_turns: data.player_turns,
            enemy_turns: 0,
            enemy_skips: 0,
            enemy_attacks: 0,
            enemy_attacks_on_player: 0,
            enemy_attackers: std::collections::BTreeSet::new(),
            first_enemy_attack_tick: None,
            kit_metrics,
            recompute_handler,
            ability_recompute_handler,
            stats_armed,
        };
        // Restore-recompute : a loaded world gets live derived
        // values for every restored stat-ful entity, in entity-id order,
        // before the next scheduled action.
        sim.recompute_live();
        Ok(sim)
    }

    /// Draw `n` values from a named RNG stream. Deterministic replay tooling and
    /// tests use this to compare stream positions across runs; the stream is the
    /// same one the simulation draws from for its label.
    pub fn stream_draw(&mut self, label: &str, n: u32) -> Vec<u32> {
        (0..n).map(|_| self.ctx.stream(label).next_u32()).collect()
    }

    /// Submit one player action: run the scheduler until the player's turn
    /// comes up, then dispatch the corresponding event. A wall-blocked move is
    /// cancelled by the EARLY handler (no energy charged, position unchanged).
    ///
    /// `Zap` operators the player's scripted strike: `Attack` toward the last
    /// faced direction (matching the reference demo mapping). When an
    /// enemy is scheduled, any enemy turns that become ready ahead of the
    /// player's are resolved first (the enemy attacks the player), so the
    /// shared dispatch path is exercised for both sides.
    pub fn submit_action(&mut self, action: PlayerAction) -> anyhow::Result<TurnReport> {
        // A scripted `Attributes`/`Level` write from the previous turn's
        // dispatch recomputes before this action resolves (the dirtying
        // table's "pending set_part path", ).
        self.drain_recompute_queue();
        // The player may have respawned since the last action: re-sync the
        // live player entity from the shared bridge snapshot (a scripted
        // respawn creates a *new* Player entity).
        self.sync_player();
        // Advance until the player is ready. If a non-player actor becomes
        // ready first, resolve its turn via the script policy (ActorTurnStart
        // -> Step/Attack/Wander) and keep going. This lets the goblin act on
        // the scheduler's clock (chase, attack, wander, respawned goblins too)
        // while preserving the exactly-once player-action contract.
        loop {
            let mut sched = self
                .scheduler
                .lock()
                .map_err(|_| anyhow::anyhow!("scheduler lock poisoned"))?;
            if let Err(stalled) = sched.advance_until_ready() {
                anyhow::bail!("{stalled}");
            }
            let player_ready = sched.ready().contains(&self.player);
            if player_ready {
                break;
            }
            // Resolve the turn of the first ready non-player actor. This is
            // the general rule (works for the original enemy and for a
            // respawned goblin scheduled later), not a fixed-entity shortcut.
            let other = sched.ready().into_iter().find(|e| *e != self.player);
            if let Some(actor) = other {
                drop(sched);
                self.take_scripted_turn(actor)?;
                self.sync_player();
                continue;
            }
            // No non-player actor and player not ready: can't happen (advance
            // guarantees somebody is ready), but bail rather than spin.
            anyhow::bail!("no actor became ready");
        }
        let from = self
            .ctx
            .position(self.player)
            .map(|p| (p.x, p.y))
            .unwrap_or((0, 0));
        let turn = match action {
            PlayerAction::Move { dx, dy } => {
                self.facing = (dx, dy);
                self.step_or_bump(self.player, Point::new(from.0 + dx, from.1 + dy))
            }
            PlayerAction::Wait => TurnAction::Wait,
            PlayerAction::Zap => {
                // The player's scripted strike: Attack a target in the last
                // faced cell. With no live target there the Attack cancels (or
                // the scripted handler vetoes when out of charges).
                let (dx, dy) = self.facing;
                let target = Point::new(from.0 + dx, from.1 + dy);
                TurnAction::Attack(self.target_at(target))
            }
            PlayerAction::Bash => match self.enemy {
                // Shield Bash the reference enemy (the ability path: the
                // scheduler resolves the player's first granted ability and
                // the native effect runtime spends a charge and resolves the
                // declarative damage/status/push).
                Some(e) => TurnAction::UseAbility { target: e },
                // No reference enemy to bash: the turn is a no-op.
                None => TurnAction::Wait,
            },
            // A bar slot the player picked: the scheduler resolves the index
            // against the granted list and the native runtime enforces pool,
            // cooldown and legality. The aim cell rides along untouched.
            PlayerAction::UseAbility { index, target, at } => {
                TurnAction::UseAbilityNamed { index, target, at }
            }
        };
        let report = {
            // Player-turn clock: increment *before* the player's turn resolves
            // so the turn's ActorTurnStart handler observes the incremented
            // count; "after N player turns" is defined on submitted actions,
            // cancelled or not. Mirrored into the shared bridge snapshot so
            // scripts read the same clock via `engine.player_turns()`.
            self.player_turns += 1;
            if let Some(b) = &self.bridge {
                b.set_player_turns(self.player_turns);
            }
            self.take_turn(self.player, turn)?
        };
        Ok(report)
    }

    /// Re-point `self.player` at the live player entity. A scripted respawn
    /// (goblin policy on `Death`) despawns the old player and spawns a fresh
    /// one via `engine.spawn_at("Player", ...)`, so `self.player` must follow
    /// the shared snapshot's current player id between actions.
    fn sync_player(&mut self) {
        let Some(bridge) = &self.bridge else {
            return;
        };
        let Some(id) = bridge.player_id() else {
            return;
        };
        // The shared player id is the real broker entity bits; `from_bits`
        // reconstructs it exactly like `entity_to_id` produced it.
        if let Some(e) = Entity::from_bits(id) {
            self.player = e;
        }
    }

    /// The native targeting preview for `mode` aimed at `at`: the legal entity
    /// set and the ray/footprint cells the native queries return. A pure read —
    /// it dispatches nothing and never advances a clock or a stream, so the
    /// input layer can draw a preview every frame.
    pub fn target_preview(
        &self,
        mode: tessera_core::kinds::AbilityTarget,
        at: Option<Point>,
    ) -> tessera_core::targeting::TargetPreview {
        self.ctx.target_preview(self.player, mode, at)
    }

    /// The live player's granted ability ids, in declared order (the ability
    /// bar's slot order).
    pub fn player_ability_ids(&self) -> Vec<String> {
        let b = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
        b.typed_part::<tessera_core::effects::Abilities>(
            self.player,
            &tessera_core::ecs::PartTypeId::new(tessera_core::effects::PART_ABILITIES),
        )
        .map(|a| a.list.clone())
        .unwrap_or_default()
    }

    /// The live entity (enemy, then player) standing at a grid cell, if any.
    /// Deterministic prioritization is not content-dependent: the demo enemy
    /// is the only other scheduled actor, so this resolves the Zapper.
    fn target_at(&self, cell: Point) -> hecs::Entity {
        let mut at = Vec::new();
        for (e, _p) in self.entities_at(cell) {
            if self.enemy == Some(e) {
                return e;
            }
            if e == self.player {
                return e;
            }
            at.push(e);
        }
        at.first().copied().unwrap_or(self.player)
    }

    /// All live entities carrying a `Position` at the given cell.
    fn entities_at(&self, cell: Point) -> Vec<(Entity, Point)> {
        use tessera_core::events::PART_POSITION;
        let b = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
        let mut out = Vec::new();
        for entity in {
            let sched = self.scheduler.lock().unwrap_or_else(|p| p.into_inner());
            sched.actors().collect::<Vec<_>>()
        } {
            if let Some(pos) =
                b.typed_part::<tessera_core::events::Position>(entity, &PART_POSITION.into())
                && pos.x == cell.x
                && pos.y == cell.y
            {
                out.push((entity, Point::new(pos.x, pos.y)));
            }
        }
        out
    }
    /// Resolve one actor's scheduled turn, logging the event line, then forward
    /// the scripted event to the host (if a bridge is attached) so `engine.on`
    /// handlers share this dispatch. Used for both the player (in
    /// `submit_action`) and the enemy (Zapper).
    fn take_turn(&mut self, actor: Entity, action: TurnAction) -> anyhow::Result<TurnReport> {
        self.take_turn_inner(actor, action, true)
    }

    /// [`Self::take_turn`] with control over the `ActorTurnStart` forwarding:
    /// the policy-driven player turn has already dispatched the hook to derive
    /// its action and must not run it twice.
    fn take_turn_inner(
        &mut self,
        actor: Entity,
        action: TurnAction,
        forward_start: bool,
    ) -> anyhow::Result<TurnReport> {
        let from = self
            .ctx
            .position(actor)
            .map(|p| (p.x, p.y))
            .unwrap_or((0, 0));
        let report = {
            let mut sched = self.scheduler.lock().unwrap_or_else(|p| p.into_inner());
            sched.take_turn(&mut self.ctx, actor, action)?
        };
        // Post-turn derived-speed net: status dirtying recomputed during the
        // turn (under the scheduler lock); sync the rows now that the lock is
        // free so the next accumulation uses the cache .
        self.sync_derived_speeds();
        self.log.push(self.format_log_line(&report, from));
        // Nested native event lines for this turn (the headless mapping:
        // `UseAbility`'s turn line, then the causal `TakeDamage`/`ApplyStatus`
        // lines the LATE observers queued during dispatch).
        self.log.extend(drain_event_lines(&self.event_lines));
        let named = match report.action {
            TurnAction::UseAbilityNamed { index, .. } => self.ability_id_at(actor, index),
            TurnAction::UseAbility { .. } => self.first_ability_id(actor),
            _ => None,
        };
        self.project_player_action(actor, report.action, report.charged, named);
        // Drains any deaths observed during the turn *after* the scheduler
        // lock is released, so the respawn policy's spawn/despawn can mutate
        // the scheduler without re-entering the lock.
        if let Some(b) = &self.bridge {
            b.drain_deaths();
        }
        // Scripted dispatch: the host's `engine.on` handlers share the same
        // broker, so e.g. a Zapper's scripted LATE Attack handler stacks its
        // zap on the native base hit, and a goblin AI acting on the exposed
        // `ActorTurnStart` hook can read the world. We forward the hook for
        // every actor turn, then the actor's own action event.
        if self.bridge.is_some() {
            if forward_start {
                self.forward_actor_turn_start(actor);
            }
            self.forward_scripted_action(actor, action);
        }
        Ok(report)
    }

    /// Resolve a **non-player** actor's turn through the script policy: run the
    /// `ActorTurnStart` hook (forwarding to the host and collecting the queued
    /// Step/Attack/Wander turn actions), translate the first one into a
    /// scheduler [`TurnAction`], and take the turn. When no script handler
    /// queues an action (e.g. a Zapper whose script only hooks `Attack`, or a
    /// goblin with no AI script in a test), fall back to the legacy default —
    /// attack the player — so the existing Zapper / no-AI interactions are
    /// unchanged.
    fn take_scripted_turn(&mut self, actor: Entity) -> anyhow::Result<TurnReport> {
        // Same pre-turn recompute drain as the player path (a scripted stat
        // write during the player's turn recomputes before the enemy acts).
        self.drain_recompute_queue();
        let pending = self.forward_actor_turn_start(actor);
        let action = self
            .pending_to_turn_action(actor, &pending)
            .unwrap_or(TurnAction::Attack(self.player));
        let from = self
            .ctx
            .position(actor)
            .map(|p| (p.x, p.y))
            .unwrap_or((0, 0));
        let mut report = {
            let mut sched = self.scheduler.lock().unwrap_or_else(|p| p.into_inner());
            sched.take_turn(&mut self.ctx, actor, action)?
        };
        // Progress rule for scheduled actors: an action the native pipeline
        // rejects (out of weapon reach, a wall, a blocking occupant) charges
        // no energy, so the scheduler would hand this actor the same turn
        // again on the next pass and the clock would never advance past it —
        // the player would never act again. A scheduled turn is always a step
        // of the clock, so an actor whose action was rejected waits that turn
        // out instead. (The player's own cancelled actions stay free: the
        // player is externally driven, so nothing spins on them.)
        if !report.charged {
            report = {
                let mut sched = self.scheduler.lock().unwrap_or_else(|p| p.into_inner());
                sched.take_turn(&mut self.ctx, actor, TurnAction::Wait)?
            };
        }
        // Post-turn derived-speed net (same as the player path).
        self.sync_derived_speeds();
        self.enemy_turns += 1;
        if report.skipped {
            self.enemy_skips += 1;
        }
        if let TurnAction::Attack(defender) = report.action {
            self.enemy_attacks += 1;
            if defender == self.player {
                self.enemy_attacks_on_player += 1;
                self.enemy_attackers.insert(actor);
                if self.first_enemy_attack_tick.is_none() {
                    let tick = self
                        .scheduler
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .ticks();
                    self.first_enemy_attack_tick = Some(tick);
                }
            }
        }
        self.log.push(self.format_log_line(&report, from));
        // Nested native event lines for this actor's turn (same mapping as the
        // player path — a staggered goblin, for instance, logs no Attack line).
        self.log.extend(drain_event_lines(&self.event_lines));
        let named = match report.action {
            TurnAction::UseAbilityNamed { index, .. } => self.ability_id_at(actor, index),
            TurnAction::UseAbility { .. } => self.first_ability_id(actor),
            _ => None,
        };
        self.project_player_action(actor, report.action, report.charged, named);
        // Drain deaths observed during the turn once the scheduler lock is
        // released (the respawn policy mutates the scheduler).
        if let Some(b) = &self.bridge {
            b.drain_deaths();
        }
        // Forward the *resolved* action (the scheduler may have replaced it —
        // e.g. a staggered actor's skip turns an Attack into a Wait), so
        // scripted LATE handlers only see what actually happened.
        if self.bridge.is_some() {
            self.forward_scripted_action(actor, report.action);
        }
        Ok(report)
    }

    /// Translate the first turn-action pending for `actor` into a scheduler
    /// [`TurnAction`]. Step -> MoveTo; Attack -> resolve defender and Attack;
    /// Wander -> a native seeded walkable-empty neighbor step (or Wait when the
    /// actor is boxed in). Actions queued for other entities are skipped.
    fn pending_to_turn_action(
        &mut self,
        actor: Entity,
        pending: &[tessera_script::PendingAction],
    ) -> Option<TurnAction> {
        use tessera_script::PendingAction;
        let actor_id = entity_to_id(actor);
        for pa in pending {
            match pa {
                PendingAction::Step { entity, x, y } if *entity == actor_id => {
                    return Some(self.step_or_bump(actor, Point::new(*x, *y)));
                }
                PendingAction::Attack { attacker, defender } if *attacker == actor_id => {
                    if let Some(bridge) = &self.bridge
                        && let Some(e) = bridge.resolve_script_entity(*defender)
                    {
                        return Some(TurnAction::Attack(e));
                    }
                    if let Some(e) = Entity::from_bits(*defender) {
                        return Some(TurnAction::Attack(e));
                    }
                    return None;
                }
                PendingAction::Wander { entity } if *entity == actor_id => {
                    return Some(self.native_wander(actor));
                }
                PendingAction::Ability {
                    entity,
                    ability,
                    target,
                } if *entity == actor_id => {
                    // The policy names the ability; native maps it to the
                    // actor's granted-list index (the turn action is Copy and
                    // carries no string). An ability the actor does not own
                    // resolves to no action (the turn waits).
                    let index = {
                        let b = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
                        b.typed_part::<tessera_core::effects::Abilities>(
                            actor,
                            &tessera_core::ecs::PartTypeId::new(
                                tessera_core::effects::PART_ABILITIES,
                            ),
                        )
                        .and_then(|a| a.list.iter().position(|id| id == ability))
                    };
                    let target = self
                        .bridge
                        .as_ref()
                        .and_then(|b| b.resolve_script_entity(*target))
                        .or_else(|| Entity::from_bits(*target))?;
                    // A scripted use names an entity; the aim cell is that
                    // entity's own cell. Ray and area modes read it (a missing
                    // aim is a refused cast), and modes that ignore the aim
                    // are unaffected, so a policy can drive the same line and
                    // area abilities the player aims by hand.
                    let at = self.ctx.position(target).map(|p| Point::new(p.x, p.y));
                    return index.map(|i| TurnAction::UseAbilityNamed {
                        index: i as u16,
                        target,
                        at,
                    });
                }
                _ => {}
            }
        }
        None
    }

    /// Build the turn action for `actor` entering `to`: a Caves-of-Qud bump. A
    /// live, attackable actor at the destination makes it an `Attack` on that
    /// defender (the mover does NOT move, and the attack costs the normal
    /// attack energy); any other target is a plain `MoveTo`, which a wall or a
    /// blocking non-combat occupant cancels downstream with no energy cost.
    /// Used by both the player's move action and the scripted goblin `Step`,
    /// so a goblin stepping onto the player bumps it instead of overlapping.
    fn step_or_bump(&self, actor: Entity, to: Point) -> TurnAction {
        match self.ctx.tile_entry(to, actor) {
            TileEntry::Bump(defender) => TurnAction::Attack(defender),
            _ => TurnAction::MoveTo(to),
        }
    }

    /// Dispatch one named ability use for the player outside the energy
    /// scheduler: a fixed ability id, an explicit target and an optional aim
    /// cell, with no turn charged. The native effect runtime resolves it
    /// exactly as a scheduled use does, so a headless trace can walk a whole
    /// kit deterministically. Returns whether the use resolved (a cancelled
    /// use — empty pool, live cooldown, no legal target — returns `false`).
    pub fn use_ability_now(
        &mut self,
        ability: &str,
        target: Entity,
        at: Option<Point>,
    ) -> anyhow::Result<bool> {
        let outcome = self.ctx.dispatch(UseAbility {
            user: self.player,
            ability: ability.to_string(),
            target,
            at,
        })?;
        self.drain_recompute_queue();
        self.log.extend(drain_event_lines(&self.event_lines));
        let charged = !matches!(outcome, EventOutcome::Cancelled { .. });
        self.project_player_action(
            self.player,
            TurnAction::UseAbility { target },
            charged,
            Some(ability.to_string()),
        );
        Ok(charged)
    }

    /// Native seeded wander primitive: pick one of the actor's walkable-empty
    /// neighbours (fixed order) via a deterministic per-entity fork of the
    /// sim RNG, or `Wait` when none exists. This is the "one native call"
    /// behind `engine.wander` (the host surfaces the request as a pending
    /// Wander action; the sim owns the seeded pick).
    fn native_wander(&mut self, actor: Entity) -> TurnAction {
        use tessera_core::events::Position;
        let Some(pos) = self.ctx.position(actor) else {
            return TurnAction::Wait;
        };
        // Fixed 8-neighbour order (row-major by dy, then dx).
        const NB: [(i32, i32); 8] = [
            (0, -1),
            (1, -1),
            (1, 0),
            (1, 1),
            (0, 1),
            (-1, 1),
            (-1, 0),
            (-1, -1),
        ];
        let zone = self.ctx.map.clone();
        let mut opts: Vec<(i32, i32)> = Vec::new();
        for (dx, dy) in NB {
            let (nx, ny) = (pos.x + dx, pos.y + dy);
            if !zone.is_walkable(nx, ny) {
                continue;
            }
            let b = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
            let occ = b
                .entities_with_part(tessera_core::events::PART_POSITION)
                .iter()
                .any(|e| {
                    b.typed_part::<Position>(
                        *e,
                        &tessera_core::ecs::PartTypeId::new(tessera_core::events::PART_POSITION),
                    )
                    .map(|p| p.x == nx && p.y == ny)
                    .unwrap_or(false)
                });
            if !occ {
                opts.push((nx, ny));
            }
        }
        if opts.is_empty() {
            return TurnAction::Wait;
        }
        let mut rng = self.ctx.rng.fork(entity_to_id(actor));
        let i = rng.below(opts.len() as u32) as usize;
        let (ox, oy) = opts[i];
        TurnAction::MoveTo(Point::new(ox, oy))
    }

    /// Forward the actor's `ActorTurnStart` to the script host: the exposed
    /// turn hook (`engine.on("ActorTurnStart", ...)`) that lets a script
    /// policy react to any actor's turn with the read/nav API. Returns the
    /// turn actions the handlers queued (Step/Attack/Wander), so the caller can
    /// resolve the goblin's turn from script policy instead of a hardcoded one.
    fn forward_actor_turn_start(&mut self, actor: Entity) -> Vec<tessera_script::PendingAction> {
        let Some(bridge) = &self.bridge else {
            return Vec::new();
        };
        let host = bridge.host.clone();
        let actor_id = entity_to_id(actor);
        let mut params = int_params(&[("actor", actor_id as i64)]);
        if let Some(w) = bridge.world_state_id() {
            params.push(("world_state", mlua::Value::Integer(w as i64)));
        }
        // The player lands in the dispatch snapshot too, so handlers can read
        // the player's parts (e.g. the Shield Bash assertion reads the
        // attacker's native `Charges` pool via `engine.get_part`).
        if let Some(p) = bridge.player_id() {
            params.push(("player", mlua::Value::Integer(p as i64)));
        }
        let mut h = match host.lock() {
            Ok(h) => h,
            Err(_) => return Vec::new(),
        };
        let res = h.dispatch("ActorTurnStart", actor_id, &params);
        for line in h.drain_log() {
            self.log.push(line);
        }
        res.pending_actions
    }

    /// Forward an actor's action event to the script host and append
    /// deterministic evidence of each script-handler outcome to the event log.
    fn forward_scripted_action(&mut self, actor: Entity, action: TurnAction) {
        let TurnAction::Attack(defender) = action else {
            return;
        };
        let Some(bridge) = &self.bridge else {
            return;
        };
        let host = bridge.host.clone();
        let attacker_id = entity_to_id(actor);
        let defender_id = entity_to_id(defender);
        let params = int_params(&[
            ("attacker", attacker_id as i64),
            ("defender", defender_id as i64),
        ]);
        let mut h = match host.lock() {
            Ok(h) => h,
            Err(_) => return,
        };
        let res = h.dispatch("Attack", defender_id, &params);
        for ev in &res.outcomes {
            let line = match ev {
                tessera_script::HandlerOutcome::Passed => {
                    format!("SCRIPT Attack attacker={attacker_id} defender={defender_id} passed")
                }
                tessera_script::HandlerOutcome::Vetoed => {
                    format!("SCRIPT Attack defender={defender_id} veto")
                }
                tessera_script::HandlerOutcome::Errored { error } => {
                    format!("SCRIPT Attack ERROR {error}")
                }
                tessera_script::HandlerOutcome::Quarantined { script, event } => {
                    format!("SCRIPT Attack QUARANTINE {script}/{event}")
                }
            };
            self.log.push(line);
        }
        for err in &res.apply_errors {
            self.log.push(format!("SCRIPT Attack APPLY_ERROR {err}"));
        }
        // Capture this dispatch's `engine.log` messages (e.g. the Zapper's
        // "zapper zaps <id>") into the same event log, so `--headless` prints
        // observable script evidence alongside the native event lines.
        for line in h.drain_log() {
            self.log.push(line);
        }
    }

    /// Pretty-print one event-log line: stable one-event-per-line format
    /// `KEY <Event::NAME> tick=..` with the outcome for moves and ability
    /// uses.
    fn format_log_line(&self, report: &TurnReport, from: (i32, i32)) -> String {
        match report.action {
            TurnAction::MoveTo(to) => {
                let outcome = if report.charged {
                    "handled"
                } else {
                    "cancelled"
                };
                format!(
                    "EVENT Move tick={} from=({},{}) to=({},{}) {}",
                    report.tick, from.0, from.1, to.x, to.y, outcome
                )
            }
            TurnAction::UseAbility { target } => {
                let outcome = if report.charged {
                    "handled"
                } else {
                    "cancelled"
                };
                format!(
                    "EVENT UseAbility tick={} target={} {}",
                    report.tick,
                    entity_to_id(target),
                    outcome
                )
            }
            TurnAction::UseAbilityNamed { index, target, at } => {
                let outcome = if report.charged {
                    "handled"
                } else {
                    "cancelled"
                };
                let aim = match at {
                    Some(p) => format!("({},{})", p.x, p.y),
                    None => "-".to_string(),
                };
                format!(
                    "EVENT UseAbility tick={} slot={} target={} at={} {}",
                    report.tick,
                    index + 1,
                    entity_to_id(target),
                    aim,
                    outcome
                )
            }
            TurnAction::Wait => format!("EVENT Wait tick={}", report.tick),
            _ => format!("EVENT {:?} tick={}", report.action, report.tick),
        }
    }

    /// Schedule an already-spawned entity as a clock actor (the batch-runner
    /// seam: a scenario spawns several enemies before the clock starts, and
    /// each of them takes ordinary scheduled turns through its policy).
    pub fn schedule_actor(&mut self, entity: Entity) -> Result<(), String> {
        let speed = self
            .ctx
            .broker
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .typed_part::<ActorEnergy>(entity, &PART_ENERGY.into())
            .map(|a| a.speed)
            .unwrap_or(BASE_SPEED);
        let mut sched = self
            .scheduler
            .lock()
            .map_err(|_| "scheduler lock poisoned".to_string())?;
        sched.add_actor(entity, ActorEnergy::at_threshold(speed));
        Ok(())
    }

    /// Re-seed the context's master RNG (the per-run determinism seam: a batch
    /// runner builds a fresh sim per run and seeds it from the run's named
    /// stream, so every run is reproducible on its own). No named stream
    /// exists yet at construction time, so this cannot strand cached state.
    pub fn reseed(&mut self, seed: u64) {
        self.ctx.rng = SimRng::from_seed(seed);
    }

    /// Take the player's turn from its own script policy: advance the clock
    /// until the player is ready (resolving other actors' policy turns on the
    /// way), run the player's `ActorTurnStart` handlers, and resolve the first
    /// queued action. A policy that queues nothing waits — the deliberate
    /// "hold position" branch of the reference policy.
    pub fn policy_turn(&mut self) -> anyhow::Result<TurnReport> {
        self.drain_recompute_queue();
        self.sync_player();
        loop {
            let mut sched = self
                .scheduler
                .lock()
                .map_err(|_| anyhow::anyhow!("scheduler lock poisoned"))?;
            if let Err(stalled) = sched.advance_until_ready() {
                anyhow::bail!("{stalled}");
            }
            if sched.ready().contains(&self.player) {
                break;
            }
            let other = sched.ready().into_iter().find(|e| *e != self.player);
            match other {
                Some(actor) => {
                    drop(sched);
                    self.take_scripted_turn(actor)?;
                    self.sync_player();
                }
                None => anyhow::bail!("no actor became ready"),
            }
        }
        let pending = self.forward_actor_turn_start(self.player);
        let action = self
            .pending_to_turn_action(self.player, &pending)
            .unwrap_or(TurnAction::Wait);
        self.player_turns += 1;
        if let Some(b) = &self.bridge {
            b.set_player_turns(self.player_turns);
        }
        // The start hook already ran above; the turn resolution must not
        // dispatch it a second time.
        self.take_turn_inner(self.player, action, false)
    }

    /// Run `n` scripted actions headlessly (no window), returning the final
    /// map text. The event log is available via [`Self::log`]. The script
    /// deterministically exercises ordinary handled movement, a wall-collision
    /// cancellation, and Wait — the full demo obligation — so CI can assert on
    /// it without a display.
    pub fn run_headless(&mut self, tiles: &TileRegistry, n: u32) -> String {
        for i in 0..n {
            let action = headless_script(i as usize);
            // A wall block or other bus error is a content bug: surface it as
            // part of the run rather than silently swallowing (a cancelled move
            // must never look like it cost energy).
            if let Err(e) = self.submit_action(action) {
                let tick = self
                    .scheduler
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .ticks();
                self.log.push(format!("ERROR tick={tick} {e}"));
                break;
            }
        }
        self.text_map(tiles)
    }
}
