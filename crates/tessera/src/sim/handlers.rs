use std::sync::{Arc, Mutex, RwLock};

use hecs::Entity;
use tessera_core::ecs::{EntityBroker, PartTypeId};
use tessera_core::events::{
    EARLY, HandlerAction, HandlerId, LATE, Move, NORMAL, Point, RecomputeAbilities,
    RecomputeDerived, SimContext, TakeDamage, TileEntry,
};
use tessera_core::turns::Scheduler;
use tessera_core::world::{RenderTile, World};

use crate::player_projection::{ContentNames, Subevent};
use crate::scripting::{ScriptBridge, entity_to_id, int_params};

use super::PlayerAction;

/// Deterministic headless action script. One 12-step cycle: `[right, right,
/// down, down, wait, bash, right, wait × 5]`. Within a few steps the player
/// walks into a map collision (the pillar at x%8==4 && y%6==3) exercising
/// the cancellation path, and exactly one turn uses the Shield Bash ability —
/// the headless event-log mapping (`UseAbility` → `TakeDamage(blunt)` →
/// `ApplyStatus(Status_Staggered)` in order). One bash per run keeps the
/// goblin's HP inside the single-bash declared range the assertion script
/// checks (a second bash would deal cumulative damage past one bash's range).
pub(super) fn headless_script(i: usize) -> PlayerAction {
    match i % 12 {
        0 => PlayerAction::Move { dx: 1, dy: 0 },
        1 => PlayerAction::Move { dx: 1, dy: 0 },
        2 => PlayerAction::Move { dx: 0, dy: 1 },
        3 => PlayerAction::Move { dx: 0, dy: 1 },
        4 => PlayerAction::Wait,
        5 => PlayerAction::Bash,
        6 => PlayerAction::Move { dx: 1, dy: 0 },
        _ => PlayerAction::Wait,
    }
}

/// Take the queued native event lines out of the shared sink (called after
/// each turn so nested events appear in the sim log in causal order).
pub(super) fn drain_event_lines(sink: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    std::mem::take(&mut *sink.lock().unwrap_or_else(|p| p.into_inner()))
}

/// The demo world's default content-level handlers, re-registered on EVERY sim
/// construction (zone start and save/load alike). Handlers capture *wiring*,
/// never saved state, so a loaded world re-runs this exact registration:
///
/// - a `Move` collision + occupancy cancel (no actor ever enters a wall or
///   another actor's tile);
/// - the reference demo combat (Attack → base TakeDamage → Health.hp);
/// - the native effect runtime (UseAbility/ApplyStatus declarative
///   resolution) when the bridge's content library is present, so the
///   campaign's Shield Bash works in the demo;
/// - the headless event-log observers (`TakeDamage`/`ApplyStatus` lines);
/// - when a script bridge is present, forward the reserved `Death` event to the
///   host so scripts can respond (respawn/policy).
pub(super) fn install_default_handlers(
    ctx: &mut SimContext,
    bridge: Option<&ScriptBridge>,
    event_lines: Arc<Mutex<Vec<String>>>,
    player_events: Arc<Mutex<Vec<Subevent>>>,
) {
    // Content-level collision + occupancy: cancel any Move whose target is
    // not walkable, or whose target is already occupied by a live actor other
    // than the mover. This is the shipped cancellation handler.
    ctx.register::<Move>(EARLY, |ctx, ev| {
        if !ctx.map.is_walkable(ev.to.x, ev.to.y) {
            return HandlerAction::Cancel;
        }
        // Occupancy: at most one actor per tile. The mover is excluded.
        match ctx.tile_entry(ev.to, ev.actor) {
            TileEntry::Clear => HandlerAction::Continue,
            _ => HandlerAction::Cancel,
        }
    });
    // Reference demo combat: the ordered attack pipeline (legality ->
    // BeforeHit -> hit/block/damage rolls -> Hit/Missed/Blocked ->
    // TakeDamage), and a TakeDamage that always reduces `Health.hp`. This is
    // the native half the Zapper's scripted zap stacks on.
    let combat_tuning = bridge
        .and_then(|b| b.world())
        .and_then(|w| w.tuning_values(tessera_core::combat::TUNING_TABLE))
        .and_then(|values| tessera_core::combat::CombatTuning::from_values(&values).ok())
        .unwrap_or_default();
    let library = bridge.and_then(|b| b.world()).map(|w| w.library().clone());
    install_base_combat(ctx, combat_tuning, library);
    // The headless event-log mapping: deterministic `EVENT TakeDamage` /
    // `EVENT ApplyStatus` lines for the declarative ability path (the
    // `EVENT UseAbility` turn line is logged by the sim on the action turn).
    install_event_logging(ctx, event_lines);
    // The typed capture for the player projection: the same events, recorded
    // with their participants and cells instead of a formatted line, so one
    // action can be rendered as a single sentence without touching the raw
    // stream above.
    install_player_capture(ctx, player_events);
    // Native effect runtime (declarative abilities/statuses): resolvers read
    // the shared content library, so reloads (in-place library swap) change
    // the definitions new applications resolve against without re-registration.
    if let Some(b) = bridge
        && let Some(world) = b.world()
    {
        tessera_core::effects::install_native_effects(ctx, world.library().clone());
    }
    // Progression wiring: install the native experience legality guard, load
    // the pacing table the commit reads, and forward each level crossing to
    // the progression rules script (which owns the grant schedule and writes
    // the counters back through the whitelisted part-write path).
    ctx.progression_tuning = bridge
        .and_then(|b| b.world())
        .and_then(|w| w.tuning_values(tessera_core::progression::TABLE_PROGRESSION))
        .and_then(|values| tessera_core::progression::ProgressionTuning::from_values(&values).ok())
        .unwrap_or_default();
    tessera_core::progression::install_xp_guard(ctx);
    if let Some(b) = bridge {
        let fwd = b.clone();
        ctx.register_observer::<tessera_core::events::LevelUp>(LATE, move |_ctx, ev| {
            let target = entity_to_id(ev.target);
            let armed = fwd.has_event_handler("LevelUp");
            if !armed {
                return;
            }
            let mut host = fwd.host.lock().unwrap_or_else(|p| p.into_inner());
            let params = int_params(&[
                ("target", target as i64),
                ("old_level", ev.old_level),
                ("new_level", ev.new_level),
            ]);
            let res = host.dispatch("LevelUp", target, &params);
            for o in &res.outcomes {
                if let tessera_script::host::HandlerOutcome::Errored { error } = o {
                    eprintln!("progression rules dispatch error: {error}");
                }
            }
            let _ = host.drain_log();
        });
    }
    // Forward the reserved `Death` event (dispatched by the native TakeDamage
    // applicator when hp clamps to zero) to the script host, so scripts can
    // react with respawn/policy (the turn hook contract).
    if let Some(b) = bridge {
        let fwd = b.clone();
        ctx.register_observer::<tessera_core::events::Death>(LATE, move |_ctx, ev| {
            // Defer forwarding: the respawn policy's spawn/despawn mutate the
            // scheduler, and this observer runs *under* the scheduler lock
            // during take_turn. Queue it; the sim drains post-turn.
            fwd.push_death(entity_to_id(ev.target));
        });
    }
}

/// The named `--headless` event-log mapping: LATE observers that queue one
/// deterministic line per dispatched `TakeDamage` / `ApplyStatus` /
/// `RecomputeDerived` event into the shared sink (drained into the sim log at
/// the end of the turn, so the nested events of one `UseAbility` appear in
/// causal order after the turn's own line). `UseAbility` itself is logged by
/// the turn line.
fn install_event_logging(ctx: &mut SimContext, event_lines: Arc<Mutex<Vec<String>>>) {
    let sink = event_lines.clone();
    ctx.register_observer::<tessera_core::events::TakeDamage>(LATE, move |_ctx, ev| {
        sink.lock().unwrap_or_else(|p| p.into_inner()).push(format!(
            "EVENT TakeDamage target={} amount={} dtype={}",
            entity_to_id(ev.target),
            ev.amount,
            ev.dtype
        ));
    });
    let sink = event_lines.clone();
    ctx.register_observer::<tessera_core::events::ApplyStatus>(LATE, move |_ctx, ev| {
        sink.lock().unwrap_or_else(|p| p.into_inner()).push(format!(
            "EVENT ApplyStatus target={} status={}",
            entity_to_id(ev.target),
            ev.status
        ));
    });
    // The telegraphed wind-up lifecycle: one deterministic line per event, so a
    // headless demo's trace shows the start, completion and any interrupt or
    // cancellation in causal order.
    let sink = event_lines.clone();
    ctx.register_observer::<tessera_core::windup::WindupStarted>(LATE, move |_ctx, ev| {
        sink.lock().unwrap_or_else(|p| p.into_inner()).push(format!(
            "EVENT WindupStarted actor={} ability={} target={}",
            entity_to_id(ev.actor),
            ev.ability,
            entity_to_id(ev.target)
        ));
    });
    let sink = event_lines.clone();
    ctx.register_observer::<tessera_core::windup::WindupCompleted>(LATE, move |_ctx, ev| {
        sink.lock().unwrap_or_else(|p| p.into_inner()).push(format!(
            "EVENT WindupCompleted actor={} ability={} target={}",
            entity_to_id(ev.actor),
            ev.ability,
            entity_to_id(ev.target)
        ));
    });
    let sink = event_lines.clone();
    ctx.register_observer::<tessera_core::windup::WindupInterrupted>(LATE, move |_ctx, ev| {
        sink.lock().unwrap_or_else(|p| p.into_inner()).push(format!(
            "EVENT WindupInterrupted actor={} ability={} reason={}",
            entity_to_id(ev.actor),
            ev.ability,
            ev.reason
        ));
    });
    let sink = event_lines.clone();
    ctx.register_observer::<tessera_core::windup::WindupCancelled>(LATE, move |_ctx, ev| {
        sink.lock().unwrap_or_else(|p| p.into_inner()).push(format!(
            "EVENT WindupCancelled actor={} ability={} reason={}",
            entity_to_id(ev.actor),
            ev.ability,
            ev.reason
        ));
    });
    // The attack-pipeline headless mapping: one line per resolution step, so a
    // demo run's log shows the ordered pipeline (hit roll and its chance, the
    // crit flag, a block, a miss) ahead of the damage line.
    let sink = event_lines.clone();
    ctx.register_observer::<tessera_core::events::BeforeHit>(LATE, move |_ctx, ev| {
        sink.lock().unwrap_or_else(|p| p.into_inner()).push(format!(
            "EVENT BeforeHit attacker={} defender={} hit_pct={}",
            entity_to_id(ev.attacker),
            entity_to_id(ev.defender),
            ev.hit_pct
        ));
    });
    let sink = event_lines.clone();
    ctx.register_observer::<tessera_core::events::Hit>(LATE, move |_ctx, ev| {
        sink.lock().unwrap_or_else(|p| p.into_inner()).push(format!(
            "EVENT Hit attacker={} defender={} roll={} hit_pct={} crit={}",
            entity_to_id(ev.attacker),
            entity_to_id(ev.defender),
            ev.roll,
            ev.hit_pct,
            ev.crit
        ));
    });
    let sink = event_lines.clone();
    ctx.register_observer::<tessera_core::events::Missed>(LATE, move |_ctx, ev| {
        sink.lock().unwrap_or_else(|p| p.into_inner()).push(format!(
            "EVENT Missed attacker={} defender={} roll={} hit_pct={}",
            entity_to_id(ev.attacker),
            entity_to_id(ev.defender),
            ev.roll,
            ev.hit_pct
        ));
    });
    let sink = event_lines.clone();
    ctx.register_observer::<tessera_core::events::Blocked>(LATE, move |_ctx, ev| {
        sink.lock().unwrap_or_else(|p| p.into_inner()).push(format!(
            "EVENT Blocked attacker={} defender={} roll={} block_pct={}",
            entity_to_id(ev.attacker),
            entity_to_id(ev.defender),
            ev.roll,
            ev.block_pct
        ));
    });
    // The stats headless demo mapping: one deterministic line per recompute, so
    // the event log shows `RecomputeDerived` after spawn and after each
    // dirtying event (Status_Staggered, part writes, tuning reloads).
    let sink = event_lines.clone();
    ctx.register_observer::<RecomputeDerived>(LATE, move |_ctx, ev| {
        sink.lock().unwrap_or_else(|p| p.into_inner()).push(format!(
            "EVENT RecomputeDerived entity={}",
            entity_to_id(ev.entity)
        ));
    });
}

/// The typed capture behind the player-message projection.
///
/// These LATE observers record what the action dispatched — verdict, damage,
/// status, death, ability use, telegraph phase — with participants and cells at
/// the event's own point. They append to their own sink, so the raw log above
/// is untouched; the turn boundary drains the records and renders one sentence
/// per action.
fn install_player_capture(ctx: &mut SimContext, events: Arc<Mutex<Vec<Subevent>>>) {
    let sink = events.clone();
    ctx.register_observer::<tessera_core::events::Hit>(LATE, move |ctx, ev| {
        sink.lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(Subevent::Hit {
                attacker: ev.attacker,
                defender: ev.defender,
                cells: cells_of(ctx, &[ev.attacker, ev.defender]),
            });
    });
    let sink = events.clone();
    ctx.register_observer::<tessera_core::events::Missed>(LATE, move |ctx, ev| {
        sink.lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(Subevent::Missed {
                attacker: ev.attacker,
                defender: ev.defender,
                cells: cells_of(ctx, &[ev.attacker, ev.defender]),
            });
    });
    let sink = events.clone();
    ctx.register_observer::<tessera_core::events::Blocked>(LATE, move |ctx, ev| {
        sink.lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(Subevent::Blocked {
                attacker: ev.attacker,
                defender: ev.defender,
                cells: cells_of(ctx, &[ev.attacker, ev.defender]),
            });
    });
    let sink = events.clone();
    ctx.register_observer::<tessera_core::events::TakeDamage>(LATE, move |ctx, ev| {
        sink.lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(Subevent::Damage {
                target: ev.target,
                amount: ev.amount,
                dtype: ev.dtype.clone(),
                cells: cells_of(ctx, &[ev.target]),
            });
    });
    let sink = events.clone();
    ctx.register_observer::<tessera_core::events::ApplyStatus>(LATE, move |ctx, ev| {
        sink.lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(Subevent::Status {
                target: ev.target,
                status: ev.status.clone(),
                cells: cells_of(ctx, &[ev.target]),
            });
    });
    let sink = events.clone();
    ctx.register_observer::<tessera_core::events::Death>(LATE, move |ctx, ev| {
        sink.lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(Subevent::Death {
                target: ev.target,
                cells: cells_of(ctx, &[ev.target]),
            });
    });
    let sink = events.clone();
    ctx.register_observer::<tessera_core::events::UseAbility>(LATE, move |ctx, ev| {
        sink.lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(Subevent::Ability {
                user: ev.user,
                ability: ev.ability.clone(),
                target: ev.target,
                cells: cells_of(ctx, &[ev.user, ev.target]),
            });
    });
    let sink = events.clone();
    ctx.register_observer::<tessera_core::windup::WindupStarted>(LATE, move |ctx, ev| {
        sink.lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(Subevent::WindupStarted {
                actor: ev.actor,
                ability: ev.ability.clone(),
                target: ev.target,
                cells: cells_of(ctx, &[ev.actor, ev.target]),
            });
    });
    let sink = events.clone();
    ctx.register_observer::<tessera_core::windup::WindupCompleted>(LATE, move |ctx, ev| {
        sink.lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(Subevent::WindupCompleted {
                actor: ev.actor,
                ability: ev.ability.clone(),
                target: ev.target,
                cells: cells_of(ctx, &[ev.actor, ev.target]),
            });
    });
    let sink = events.clone();
    ctx.register_observer::<tessera_core::windup::WindupInterrupted>(LATE, move |ctx, ev| {
        sink.lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(Subevent::WindupInterrupted {
                actor: ev.actor,
                ability: ev.ability.clone(),
                reason: ev.reason.as_str().to_string(),
                cells: cells_of(ctx, &[ev.actor]),
            });
    });
    let sink = events;
    ctx.register_observer::<tessera_core::windup::WindupCancelled>(LATE, move |ctx, ev| {
        sink.lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(Subevent::WindupCancelled {
                actor: ev.actor,
                ability: ev.ability.clone(),
                reason: ev.reason.as_str().to_string(),
                cells: cells_of(ctx, &[ev.actor]),
            });
    });
}

/// The cells of the given entities that currently carry a live position, in
/// the order passed. A participant with no position contributes nothing (an
/// absent cell is not visible, so the fail-closed direction).
fn cells_of(ctx: &SimContext, entities: &[Entity]) -> Vec<Point> {
    entities
        .iter()
        .filter_map(|entity| ctx.position(*entity))
        .map(|pos| Point::new(pos.x, pos.y))
        .collect()
}

/// The content-backed name resolver the projection reads.
///
/// An entity's display name is the blueprint its live render tile fingerprints
/// to (the same identity rule the dev console uses, so the two never disagree);
/// an ability or status renders the `name` its declaration carries. Nothing here
/// invents a name, and an unresolvable entity stays unnamed so the message
/// falls back to [`crate::player_log::UNNAMED_ACTOR`] rather than an id.
pub(super) struct SimContentNames<'a> {
    pub(super) world: Option<&'a World>,
    pub(super) broker: &'a EntityBroker,
}

impl SimContentNames<'_> {
    fn declared_name(&self, part: &str, id: &str) -> Option<String> {
        let library = self.world?.library();
        let lib = library.read().unwrap_or_else(|p| p.into_inner());
        lib.get(id)?
            .part(part)?
            .get("name")?
            .as_str()
            .map(str::to_string)
    }
}

impl ContentNames for SimContentNames<'_> {
    fn entity(&self, entity: Entity) -> Option<String> {
        let tile = self
            .broker
            .world()
            .get::<&RenderTile>(entity)
            .ok()?
            .tile
            .clone();
        let library = self.world?.library();
        let lib = library.read().unwrap_or_else(|p| p.into_inner());
        for id in lib.ids() {
            if let Some(blueprint) = lib.get(id)
                && blueprint
                    .part("Render")
                    .and_then(|render| render.get("tile"))
                    .and_then(|value| value.as_str())
                    == Some(tile.as_str())
            {
                return Some(id.clone());
            }
        }
        None
    }

    fn ability(&self, id: &str) -> Option<String> {
        self.declared_name("Ability", id)
    }

    fn status(&self, id: &str) -> Option<String> {
        self.declared_name("Status", id)
    }
}

/// The rule name a stat-ful entity's formula owner must register under; the
/// engine looks up `rules/stats.luau` in the loaded library at install time
/// .
pub const RULES_RECOMPUTE_EVENT: &str = "RecomputeDerived";

/// The rule name the ability rules handler registers under.
pub const RULES_ABILITIES_EVENT: &str = "RecomputeAbilities";

/// Register the ability-cache rebuild handling of `RecomputeAbilities`:
///
/// 1. clear the entity's effective cache (absent is detectable; stale is a
///    lie);
/// 2. forward to the registered ability rules handler when one exists — the
///    handler computes the per-rank scaled values from the authored
///    declaration and writes them through the whitelisted `set_part` path,
///    which the host applies (and validates) before this handler continues;
/// 3. sync the cached pool numbers back onto the runtime pools.
///
/// No script is called from any native read or resolution path; only this
/// declared dirtying event forwards.
pub(super) fn install_recompute_abilities(
    ctx: &mut SimContext,
    bridge: Option<&ScriptBridge>,
) -> HandlerId {
    let fwd = bridge.cloned();
    ctx.register::<RecomputeAbilities>(NORMAL, move |ctx, ev| {
        let entity = ev.entity;
        {
            let mut broker = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
            let _ = broker.remove_part(
                entity,
                &PartTypeId::new(tessera_core::abilities::PART_ABILITY_EFFECTIVE),
            );
        }
        if let Some(b) = &fwd
            && b.has_event_handler(RULES_ABILITIES_EVENT)
        {
            let id = entity_to_id(entity);
            let mut host = b.host.lock().unwrap_or_else(|p| p.into_inner());
            let res = host.dispatch(RULES_ABILITIES_EVENT, id, &int_params(&[]));
            for o in &res.outcomes {
                if let tessera_script::host::HandlerOutcome::Errored { error } = o {
                    // A rejected cache write fails closed: the resolver falls
                    // back to the authored declaration.
                    eprintln!("ability rules dispatch error: {error}");
                }
            }
            let _ = host.drain_log();
        }
        let mut broker = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
        tessera_core::effects::sync_resources_from_effective(&mut broker, entity);
        HandlerAction::Continue
    })
}

/// Register the stats recompute pipeline's native handling of `RecomputeDerived`
/// on `ctx` (called at sim install alongside `install_native_effects`):
///
/// 1. **invalidate first** — the native `invalidate_derived` hook
///    clears the cache so a failed recompute leaves an absent cache, never a
///    stale one ( step 5);
/// 2. **rules forward** — when a scripted `RecomputeDerived` handler (the
///    registered `rules/stats.luau`) exists, forward the event to the host:
///    the script computes the five formula bases from the settled snapshot
///    and writes them via the whitelisted pending `set_part` path, which the
///    host applies before this handler continues;
/// 3. **native finalize** — `finalize_derived` applies live status modifiers
///    , the invariant clamps  and the `Health.hp <= max_hp`
///    clamp ;
/// 4. **cache-only speed sync** — the scheduler's actor row reads speed from
///    the cache (`derived_or_energy_speed`); no read path ever calls Luau.
///
/// Entities without `Attributes` are left untouched (legacy behavior, ).
/// Returns the handler id so a rules reload can unregister and replace it.
pub(super) fn install_recompute_derived(
    ctx: &mut SimContext,
    bridge: Option<&ScriptBridge>,
    scheduler: Arc<Mutex<Scheduler>>,
) -> HandlerId {
    let fwd = bridge.cloned();
    let sched = scheduler.clone();
    ctx.register::<RecomputeDerived>(NORMAL, move |ctx, ev| {
        let entity = ev.entity;
        // Step 1: clear the cache first. Absent is detectable; stale
        // is a lie.
        tessera_core::effects::invalidate_derived(ctx, entity);

        // Legacy entities (no `Attributes`) recompute nothing: absent cache,
        // `ActorEnergy.speed` fallback — exactly the pre-derivation behavior.
        let statful = {
            let broker = ctx.broker.read().unwrap_or_else(|p| p.into_inner());
            tessera_core::recompute::carries_attributes(&broker, entity)
        };
        if !statful {
            return HandlerAction::Continue;
        }

        // Step 2: rules forward (only when a rules handler is registered; an
        // unarmed engine skips the script call and leaves the cache absent —
        // recompute_live/spawn seams gate stat-ful spawns fail-closed).
        if let Some(b) = &fwd
            && b.has_event_handler(RULES_RECOMPUTE_EVENT)
        {
            let id = entity_to_id(entity);
            let mut host = b.host.lock().unwrap_or_else(|p| p.into_inner());
            let res = host.dispatch(RULES_RECOMPUTE_EVENT, id, &int_params(&[]));
            for o in &res.outcomes {
                if let tessera_script::host::HandlerOutcome::Errored { error } = o {
                    eprintln!("DEBUG RECOMPUTE DISPATCH ERR: {error}");
                }
            }
            // The host's dispatch already applied the script's pending
            // set_part (the cache write). Drain any engine.log lines so they
            // never leak into a later forward's drain out of causal order.
            let _ = host.drain_log();
        }

        // Step 3+4: native finalize and cache-only speed sync. The scheduler
        // may already be locked by the turn loop that is dispatching this
        // recompute (status dirtying runs under `take_turn`); `try_lock`
        // skips the inline sync in that case and the sim's post-turn
        // `sync_derived_speeds` net brings the rows up to date right after
        // the lock is released.
        tessera_core::recompute::finalize_derived(ctx, entity);
        let speed = tessera_core::recompute::derived_or_energy_speed(ctx, entity);
        if let Ok(mut s) = sched.try_lock() {
            s.set_speed(entity, speed);
        }
        HandlerAction::Continue
    })
}

/// Register the reference demo combat: an `Attack` on a Health-carrying
/// defender resolves to `TakeDamage` (base hit, `NORMAL`), and a `TakeDamage`
/// always reduces `Health.hp` by its amount. The base hit is the native half
/// of the Zapper demo's damage; the scripted zap (LATE) stacks on top.
///
/// The applicator applies the live HP floor (a `hp_floor` status modifier, the
/// "cannot be killed" state) after the damage is computed: HP lands on
/// `max(damage result, floor)`, so a lethal hit leaves the target standing at
/// the floor instead of zero. The floor never revives an already-dead target
/// and never heals — [`tessera_core::effects::hp_after_damage`] owns those
/// guards.
///
/// When a `TakeDamage` clamps `hp` to zero, the native applicator dispatches
/// the reserved [`Death`] event exactly once: the "was_alive" guard means a
/// second hit on an already-dead entity (`hp == 0` at entry) does not re-emit.
fn install_base_combat(
    ctx: &mut SimContext,
    tuning: tessera_core::combat::CombatTuning,
    library: Option<Arc<RwLock<tessera_core::blueprints::BlueprintLibrary>>>,
) {
    // The ordered attack pipeline: `Attack` legality (EARLY) and resolution
    // (NORMAL) — hit, block, damage rolls on the named combat stream. The
    // library lets the resolution read declarative parts (a mark bonus).
    tessera_core::combat::install_combat_with_library(ctx, tuning, library);
    install_damage_applicator(ctx);
}

/// Register the native `TakeDamage` applicator: decrement `Health.hp` by the
/// damage, hold the result at the target's live HP floor, and emit [`Death`]
/// once when the result is zero.
fn install_damage_applicator(ctx: &mut SimContext) {
    use tessera_core::effects::{hp_after_damage, hp_floor};
    use tessera_core::events::{Death, Health, PART_HEALTH};
    ctx.register::<TakeDamage>(NORMAL, |ctx, ev| {
        let mut reduce = false;
        {
            let b = ctx.broker.read().unwrap_or_else(|p| p.into_inner());
            if let Some(h) = b.typed_part::<Health>(ev.target, &PART_HEALTH.into())
                && h.hp > 0
            {
                reduce = true;
            }
        }
        if reduce {
            // Read the live floor before taking the write borrow: the status
            // store and the health part share one broker lock.
            let floor = hp_floor(ctx, ev.target);
            let after = {
                let mut b = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
                match b.typed_part_mut::<Health>(ev.target, &PART_HEALTH.into()) {
                    Some(h) => {
                        h.hp = hp_after_damage(h.hp, ev.amount, floor);
                        h.hp
                    }
                    None => 0,
                }
            };
            // Emit Death exactly once at hp zero. This is a nested dispatch of
            // a *different* event type, so the bus's re-entrancy control does
            // not reject it; a second reducing hit on an already-dead entity
            // never reaches here (reduce requires hp > 0 at entry). A live
            // floor keeps the result above zero, so Death waits for expiry.
            if after == 0 {
                let _ = ctx.dispatch(Death { target: ev.target });
            }
        }
        HandlerAction::Continue
    });
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use hecs::Entity;

    use tessera_core::ecs::{EntityBroker, Part};
    use tessera_core::effects::{
        Modifiers, PART_STATUS_EFFECTS, StatusEffects, elapse_statuses, hp_floor,
    };
    use tessera_core::events::{
        DamageSource, Death, Health, LATE, PART_HEALTH, SimContext, TakeDamage,
    };
    use tessera_core::kinds::Stacking;
    use tessera_core::rng::SimRng;
    use tessera_core::zone::Zone;

    use super::install_damage_applicator;

    /// The authored HP-floor payload: one control key, no stat entries.
    fn floor_one() -> Modifiers {
        let text = "payload = { hp_floor = 1 }";
        let value: toml::Value = toml::from_str(text).expect("floor payload parses");
        value
            .get("payload")
            .expect("payload key")
            .clone()
            .try_into()
            .expect("modifiers from payload")
    }

    /// A context carrying one damage target plus the native applicator, the
    /// live status store, and a `Death` counter.
    struct Harness {
        ctx: SimContext,
        target: Entity,
        deaths: Arc<Mutex<u32>>,
    }

    impl Harness {
        /// A target with `hp` HP and, when `floor_ticks` is set, one live
        /// status carrying the `hp_floor` control key for that many ticks.
        fn new(hp: i32, floor_ticks: Option<i64>) -> Self {
            let mut broker = EntityBroker::new();
            let target = broker.spawn();
            broker
                .insert_part(
                    target,
                    PART_HEALTH,
                    Box::new(Health { hp }) as Box<dyn Part>,
                )
                .expect("health part");
            if let Some(duration) = floor_ticks {
                let mut store = StatusEffects::new();
                store.apply(
                    "Status_Floor",
                    duration,
                    Stacking::Refresh,
                    &[],
                    floor_one(),
                );
                broker
                    .insert_part(target, PART_STATUS_EFFECTS, Box::new(store))
                    .expect("status store");
            }
            let mut ctx = SimContext::new(broker, Zone::default(), SimRng::from_seed(7));
            install_damage_applicator(&mut ctx);
            let deaths = Arc::new(Mutex::new(0));
            let sink = deaths.clone();
            ctx.register_observer::<Death>(LATE, move |_ctx, _ev: &Death| {
                *sink.lock().unwrap_or_else(|p| p.into_inner()) += 1;
            });
            Self {
                ctx,
                target,
                deaths,
            }
        }

        fn hit(&mut self, amount: i32) {
            self.ctx
                .dispatch(TakeDamage::generic(
                    self.target,
                    amount,
                    DamageSource::Attack,
                ))
                .expect("damage dispatch");
        }

        fn hp(&self) -> i32 {
            let b = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
            b.typed_part::<Health>(self.target, &PART_HEALTH.into())
                .expect("health part")
                .hp
        }

        fn deaths(&self) -> u32 {
            *self.deaths.lock().unwrap_or_else(|p| p.into_inner())
        }
    }

    #[test]
    fn a_lethal_hit_stops_at_the_live_floor_without_a_death() {
        let mut h = Harness::new(10, Some(500));
        // The floor is live, and reads as such.
        assert_eq!(hp_floor(&h.ctx, h.target), 1);

        // A non-lethal hit is untouched by the floor.
        h.hit(4);
        assert_eq!(h.hp(), 6, "damage that leaves more than the floor stands");
        assert_eq!(h.deaths(), 0);

        // A guaranteed-lethal hit lands on the floor instead of zero: the
        // target is alive, one HP left, and no Death was dispatched.
        h.hit(500);
        assert_eq!(h.hp(), 1, "the floor clamps a lethal hit to one HP");
        assert_eq!(h.deaths(), 0, "no Death while the floor holds");
        assert!(
            h.ctx
                .broker
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .is_alive(h.target),
            "the target survives a lethal hit under the floor"
        );
    }

    #[test]
    fn an_expired_floor_lets_the_lethal_hit_kill_once() {
        let mut h = Harness::new(10, Some(20));
        h.hit(500);
        assert_eq!(h.hp(), 1, "held by the live floor");

        // Expiry drops the floor: the status store is empty and reports none.
        assert_eq!(
            elapse_statuses(&mut h.ctx, h.target, 20),
            vec!["Status_Floor"]
        );
        assert_eq!(hp_floor(&h.ctx, h.target), 0, "the floor is gone");

        h.hit(500);
        assert_eq!(h.hp(), 0, "the lethal hit kills again");
        assert_eq!(h.deaths(), 1, "Death dispatches exactly once");

        // A further hit on the dead target neither re-emits Death nor moves HP
        // upward (the floor never resurrects).
        h.hit(500);
        assert_eq!(h.hp(), 0, "a dead target stays dead");
        assert_eq!(h.deaths(), 1, "no second Death");
    }

    #[test]
    fn without_a_floor_a_lethal_hit_kills_once() {
        let mut h = Harness::new(10, None);
        assert_eq!(hp_floor(&h.ctx, h.target), 0);
        h.hit(500);
        assert_eq!(h.hp(), 0);
        assert_eq!(h.deaths(), 1);
        h.hit(1);
        assert_eq!(h.deaths(), 1, "a hit on a dead target emits no Death");
    }
}
