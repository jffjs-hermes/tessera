//! Native effect runtime: the declarative effect vocabulary, the native
//! status store, the `Derived` cache invalidation hook, and the `UseAbility`
//! resource path.
//!
//! Ownership split (see the native/script boundary in `docs/architecture.md`):
//! native owns entity
//! identity, resource accounting (charges decrement on use), status
//! application/duration bookkeeping, derived-cache storage and invalidation
//! hooks, and event dispatch invariants. Luau owns rules/policy and
//! exceptional effects, and may read/write only through the whitelisted
//! script surface. Everything here is native and deterministic; declarative
//! effect data stays data (TOML parts, registered like every other part).
//!
//! The seam surface the later Shield Bash headless path consumes:
//!
//! - parts: `Charges`, `Damage`, `Effect`, `Modifiers`, `Abilities`,
//!   `Derived`, `StatusEffects` (registered via [`register_all`]);
//! - events: [`UseAbility`](crate::events::UseAbility),
//!   [`ApplyStatus`](crate::events::ApplyStatus),
//!   [`StatusApplied`](crate::events::StatusApplied),
//!   [`StatusExpired`](crate::events::StatusExpired);
//! - handlers: [`install_native_effects`] registers the mutators/observers
//!   that resolve these events against the content library;
//! - helpers: [`grant_ability_resources`] (blueprint → entity charge pool),
//!   [`elapse_statuses`] (duration tick → `StatusExpired`), and
//!   [`invalidate_derived`] (the declared cache-invalidation hook).
//!
//! No hit-resolution rules are decided here: `Damage` rolls `lo..=hi` on a
//! forked RNG stream and dispatches the existing `TakeDamage` event with the
//! dtype field named; the resolution pipeline is later work.

mod modifiers;
mod reactive;
mod resolve;
mod status;
mod types;

#[cfg(test)]
mod tests;

pub use modifiers::{
    AddPct, CONTROL_DAMAGE_FLAT, CONTROL_HEAL_PCT, CONTROL_HP_FLOOR, CONTROL_SKIP_TURNS,
    CONTROL_STUN, Modifiers,
};
pub use resolve::{
    GrantError, grant_ability_resources, invalidate_derived, sync_resources_from_effective,
};
pub use status::{
    ApplyOutcome, StatusEffects, StatusInstance, WARD_TAG, WardAbsorb, application_chance,
    consume_skip_turn, elapse_all, elapse_statuses, heal_applied, hp_after_damage, hp_floor,
    live_damage_flat, live_tag, marked_damage_flat, max_hp, stun_active, tick_boundaries,
    tick_heal_amount, tick_regeneration,
};
pub use types::{
    Abilities, COMBAT_STREAM_LABEL, ChargeMove, Charges, Damage, Derived, Effect, INDEPENDENT_CAP,
    MarkBonus, PART_ABILITIES, PART_ABILITY, PART_CHARGE_MOVE, PART_CHARGES, PART_DAMAGE,
    PART_DERIVED, PART_EFFECT, PART_MARK_BONUS, PART_MODIFIERS, PART_STATUS_EFFECTS,
    STATUS_CHANCE_MAX, STATUS_CHANCE_MIN, STATUS_PER_PT_DEFAULT, STATUS_PER_PT_KEY,
    STATUS_STREAM_LABEL, neutral_mult,
};

use std::sync::{Arc, RwLock};

use crate::abilities::ReactiveTrigger;
use crate::blueprints::BlueprintLibrary;
use crate::ecs::{PartError, PartRegistry};
use crate::events::{
    ApplyStatus, Attack, Blocked, Death, EARLY, HandlerAction, LATE, Missed, Move, NORMAL,
    SimContext, StatusApplied, StatusExpired, UseAbility,
};
use crate::windup::{WindupCancelled, WindupCompleted, WindupReason};

use reactive::{consume_incoming_reactive, resolve_reactive};
use resolve::{resolve_ability_now, resolve_apply_status, resolve_use_ability};

// ---------------------------------------------------------------------------
// Registration
// ---------------------------------------------------------------------------

/// Register the seven effect/status parts as `Dynamic` parts with a serde
/// factory (same mechanism as the six content kinds), so blueprints carrying
/// `parts.Charges` / `parts.Damage` / `parts.Effect` / `parts.Modifiers` /
/// `parts.Abilities` / `parts.Derived` load and validate. `StatusEffects` is
/// runtime state but the name is declared here too (single source of truth
/// for part names).
pub fn register_all(registry: &mut PartRegistry) -> Result<(), PartError> {
    crate::kinds::register::<Abilities>(registry, PART_ABILITIES)?;
    crate::kinds::register::<Charges>(registry, PART_CHARGES)?;
    crate::kinds::register::<ChargeMove>(registry, PART_CHARGE_MOVE)?;
    crate::kinds::register::<MarkBonus>(registry, PART_MARK_BONUS)?;
    crate::kinds::register::<Damage>(registry, PART_DAMAGE)?;
    crate::kinds::register::<Derived>(registry, PART_DERIVED)?;
    crate::kinds::register::<Effect>(registry, PART_EFFECT)?;
    crate::kinds::register::<Modifiers>(registry, PART_MODIFIERS)?;
    crate::kinds::register::<StatusEffects>(registry, PART_STATUS_EFFECTS)?;
    crate::kinds::register::<crate::abilities::Skills>(registry, crate::abilities::PART_SKILLS)?;
    crate::kinds::register::<crate::abilities::Scaling>(registry, crate::abilities::PART_SCALING)?;
    crate::kinds::register::<crate::abilities::Reactive>(
        registry,
        crate::abilities::PART_REACTIVE,
    )?;
    crate::kinds::register::<crate::abilities::AbilityResources>(
        registry,
        crate::abilities::PART_ABILITY_RESOURCES,
    )?;
    crate::kinds::register::<crate::abilities::AbilityEffective>(
        registry,
        crate::abilities::PART_ABILITY_EFFECTIVE,
    )?;
    // The telegraphed-ability declaration: a dynamic part so a blueprint may
    // carry `parts.WindUp` (the resolver reads it; nothing is stamped on the
    // entity).
    crate::kinds::register::<crate::windup::WindUp>(registry, crate::windup::PART_WINDUP)?;
    // The relation source for target legality (optional on content; absent
    // means "hostile to everyone else").
    crate::kinds::register::<crate::targeting::Team>(registry, crate::targeting::PART_TEAM)?;
    // The authored relation policy of an ability's use (optional; absent keeps
    // the native default policy).
    crate::kinds::register::<crate::targeting::TargetPolicy>(
        registry,
        crate::targeting::PART_TARGET_POLICY,
    )?;
    // The weapon-family training declaration of a skill (optional; absent means
    // the content trains nothing).
    crate::kinds::register::<crate::combat::Training>(registry, crate::combat::PART_TRAINING)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Declarative resolution handlers
// ---------------------------------------------------------------------------

/// Register the native effect runtime on `ctx`: the `UseAbility` resource
/// path, the `ApplyStatus` store application, the `StatusApplied` /
/// `StatusExpired` observers that invalidate the target's `Derived` cache
/// and dispatch [`RecomputeDerived`] (the declared status dirtying events,
/// ), and — via the returned seam — duration ticking.
///
/// All handlers resolve declarative parts against `library` (the shared
/// content library). An unknown ability/status id cancels the event
/// (fail-closed: nothing happens, no follow-up events fire).
pub fn install_native_effects(ctx: &mut SimContext, library: Arc<RwLock<BlueprintLibrary>>) {
    let use_lib = library.clone();
    ctx.register::<UseAbility>(NORMAL, move |ctx, ev| {
        resolve_use_ability(ctx, ev, &use_lib)
    });
    // The scheduler dispatches `WindupCompleted` on the telegraph's completion
    // turn; the runtime commits the resource and the declarative resolution
    // there (the start turn commits nothing).
    let completed_lib = library.clone();
    ctx.register::<WindupCompleted>(NORMAL, move |ctx, ev| {
        resolve_ability_now(ctx, ev.actor, &ev.ability, ev.target, None, &completed_lib)
    });
    // Death cancels a pending telegraph: the observer runs LATE, while the
    // entity is still alive and before the scheduler removes the actor, so the
    // `WindupCancelled` dispatch is legal. Nothing was spent, nothing refunds.
    ctx.register_observer::<Death>(LATE, |ctx, ev| {
        if let Some(p) = ctx.take_pending_windup(ev.target) {
            let _ = ctx.dispatch(WindupCancelled {
                actor: ev.target,
                ability: p.ability,
                reason: WindupReason::Death,
            });
        }
    });
    let apply_lib = library.clone();
    ctx.register::<ApplyStatus>(NORMAL, move |ctx, ev| {
        resolve_apply_status(ctx, ev, &apply_lib)
    });
    // Reactive abilities: a late observer on the owner's missed/blocked attack
    // resolves the first eligible reactive resource in declared ability order
    // (one resolution per trigger event, no nesting — the resolution never
    // dispatches `Attack`). An incoming attack is an early mutator so the
    // reactive may cancel it before any draw.
    let missed_lib = library.clone();
    ctx.register_observer::<Missed>(LATE, move |ctx, ev| {
        resolve_reactive(
            ctx,
            ev.defender,
            ev.attacker,
            ReactiveTrigger::Missed,
            &missed_lib,
        );
    });
    let blocked_lib = library.clone();
    ctx.register_observer::<Blocked>(LATE, move |ctx, ev| {
        resolve_reactive(
            ctx,
            ev.defender,
            ev.attacker,
            ReactiveTrigger::Blocked,
            &blocked_lib,
        );
    });
    let incoming_lib = library.clone();
    ctx.register::<Attack>(EARLY, move |ctx, ev| {
        consume_incoming_reactive(ctx, ev.defender, ev.attacker, &incoming_lib)
    });
    // Tag-driven movement seam: while the actor carries a live `no_move`
    // status instance, its own moves are refused (a deliberate block stance
    // pins the bearer in place). A push dispatches `Move` on the displaced
    // entity, so the same check also refuses forced movement.
    ctx.register::<Move>(EARLY, |ctx, ev| {
        if live_tag(ctx, ev.actor, "no_move") {
            HandlerAction::Cancel
        } else {
            HandlerAction::Continue
        }
    });
    // A successful status application/expiry dirties the target's derived
    // stats: clear the cache immediately and
    // defer the `RecomputeDerived` dispatch until the dirtying dispatch's
    // stack unwinds, so the recompute — and its headless log line — lands
    // after the status event's own observers ( ordering). The
    // engine's RecomputeDerived handler re-checks that the entity actually
    // carries `Attributes` (a status on a legacy entity recomputes nothing).
    ctx.register_observer::<StatusApplied>(LATE, |ctx, ev| {
        invalidate_derived(ctx, ev.target);
        ctx.defer_recompute(ev.target);
    });
    ctx.register_observer::<StatusExpired>(LATE, |ctx, ev| {
        invalidate_derived(ctx, ev.target);
        ctx.defer_recompute(ev.target);
    });
}
