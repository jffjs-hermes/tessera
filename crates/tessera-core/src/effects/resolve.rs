use std::sync::{Arc, RwLock};

use hecs::Entity;
use thiserror::Error;

use crate::abilities::AbilityResources;
use crate::blueprints::BlueprintLibrary;
use crate::ecs::{EntityBroker, PartError, PartTypeId};
use crate::events::{
    ApplyStatus, DamageSource, EventOutcome, HandlerAction, Healed, Move, Point, SimContext,
    StatusApplied, TakeDamage, TileEntry, UseAbility,
};
use crate::kinds::{Ability, AbilityTarget, Status};
use crate::targeting::{PART_TARGET_POLICY, TargetPolicy};
use crate::windup::{PART_WINDUP, PendingWindup, WindUp, WindupStarted};

use super::modifiers::Modifiers;
use super::status::{
    StatusEffects, application_chance, crit_percent, effective_duration, live_tag, max_hp,
    resist_per_pt, resist_value, tick_heal_amount,
};
use super::types::{
    COMBAT_STREAM_LABEL, ChargeMove, Charges, Effect, PART_ABILITY, PART_CHARGE_MOVE, PART_CHARGES,
    PART_DERIVED, PART_EFFECT, PART_MODIFIERS, PART_STATUS_EFFECTS, STATUS_STREAM_LABEL,
    parse_part,
};

// ---------------------------------------------------------------------------
// Grant seam
// ---------------------------------------------------------------------------

/// Errors of the blueprint → entity grant seam.
#[derive(Debug, Error)]
pub enum GrantError {
    #[error("no blueprint '{0}'")]
    UnknownAbility(String),
    #[error("malformed declaration on ability '{ability}': {msg}")]
    Declaration { ability: String, msg: String },
    #[error("stamping '{ability}' resources onto the entity failed: {source}")]
    Stamp {
        ability: String,
        #[source]
        source: PartError,
    },
}

/// Stamp the resource pool declared in ability blueprint `ability` onto
/// `entity`, starting full, inside the entity's
/// [`AbilityResources`](crate::abilities::AbilityResources) map (one entry per
/// granted ability). A missing or malformed declaration fails the grant, as
/// does a declaration that mixes a charge pool with a flat cooldown.
///
/// `granted_rank` anchors per-rank scaling: the highest rank of any of the
/// entity's skills whose grant table lists the ability (rank 1 when the entity
/// has no `parts.Skills`). The runtime grants at the rank the entity owns, so a
/// freshly spawned actor's effective values are exactly the authored numbers.
pub fn grant_ability_resources(
    broker: &mut EntityBroker,
    library: &BlueprintLibrary,
    entity: Entity,
    ability: &str,
) -> Result<(), GrantError> {
    use crate::abilities::{
        AbilityResources, PART_ABILITY_RESOURCES, ResourceState, Skills, granted_rank, skills_of,
    };

    let Some(bp) = library.get(ability) else {
        return Err(GrantError::UnknownAbility(ability.to_string()));
    };
    // A granted ability with no resource declaration is free: no pool entry.
    let Some(cfg) = bp.part(PART_CHARGES) else {
        return Ok(());
    };
    let declared: Charges =
        cfg.clone()
            .try_into()
            .map_err(|e: toml::de::Error| GrantError::Declaration {
                ability: ability.to_string(),
                msg: e.to_string(),
            })?;
    declared.validate().map_err(|msg| GrantError::Declaration {
        ability: ability.to_string(),
        msg,
    })?;

    let skills: Option<Skills> = skills_of(broker, entity);
    let rank = granted_rank(library, skills.as_ref(), ability);
    let stamp = ResourceState::at_grant(declared.max, declared.recharge, rank);

    let mut pools = broker
        .typed_part::<AbilityResources>(entity, &PartTypeId::new(PART_ABILITY_RESOURCES))
        .cloned()
        .unwrap_or_default();
    pools.entries.insert(ability.to_string(), stamp);
    broker
        .insert_part(entity, PART_ABILITY_RESOURCES, Box::new(pools))
        .map_err(|source| GrantError::Stamp {
            ability: ability.to_string(),
            source,
        })?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Derived cache
// ---------------------------------------------------------------------------

/// The declared derived-cache invalidation hook: remove the entity's
/// `Derived` part so the next recompute (a rules script rewriting the part
/// through the whitelisted `set_part` path) starts from an empty cache.
/// Firing events: status applied/expired is the dirtying event wired by
/// [`install_native_effects`]; other dirtying events are declared the same
/// way by later increments.
pub fn invalidate_derived(ctx: &mut SimContext, entity: Entity) {
    let mut broker = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
    let _ = broker.remove_part(entity, &PartTypeId::new(PART_DERIVED));
}

/// `UseAbility { user, ability, target }`:
///
/// 1. telegraph path — an ability declaring `parts.WindUp` records a pending
///    wind-up keyed by the user, dispatches `WindupStarted`, and commits
///    **nothing** (the completion turn spends and resolves). A second use
///    while one is pending cancels, so an actor never holds two;
/// 2. otherwise the declarative resolution runs immediately
///    ([`resolve_ability_now`]).
pub(super) fn resolve_use_ability(
    ctx: &mut SimContext,
    ev: &mut UseAbility,
    library: &Arc<RwLock<BlueprintLibrary>>,
) -> HandlerAction {
    // Read the telegraph declaration (if any) and the targeting mode before
    // touching resources: a malformed ability, an insane reach or a target
    // outside the native legal set cancels the use (fail-closed, no draw).
    let (windup, target_mode, policy) = {
        let lib = library.read().unwrap_or_else(|p| p.into_inner());
        let Some(bp) = lib.get(&ev.ability) else {
            return HandlerAction::Cancel;
        };
        let target_mode = match bp.part(PART_ABILITY) {
            None => AbilityTarget::User,
            Some(cfg) => match parse_part::<Ability>(PART_ABILITY, cfg) {
                Ok(ability) => {
                    if ability.validate().is_err() {
                        return HandlerAction::Cancel;
                    }
                    ability.target
                }
                // Malformed ability content fails closed.
                Err(_) => return HandlerAction::Cancel,
            },
        };
        let policy = match bp.part(PART_TARGET_POLICY) {
            None => None,
            Some(cfg) => match parse_part::<TargetPolicy>(PART_TARGET_POLICY, cfg) {
                Ok(policy) => Some(policy),
                // A malformed relation policy fails closed.
                Err(_) => return HandlerAction::Cancel,
            },
        };
        let windup = match bp.part(PART_WINDUP) {
            None => None,
            Some(cfg) => match parse_part::<WindUp>(PART_WINDUP, cfg) {
                Ok(w) => Some(w),
                // Malformed telegraph content fails closed.
                Err(_) => return HandlerAction::Cancel,
            },
        };
        (windup, target_mode, policy)
    };

    // The resource gate runs before the telegraph starts: a use with no ready
    // pool (or a live cooldown) cancels without starting a wind-up that could
    // never complete. Cooldown readiness uses the lazy-accrued pool state.
    if !ability_ready(ctx, ev.user, &ev.ability) {
        return HandlerAction::Cancel;
    }

    // Target legality: an authored `parts.TargetPolicy` gates every mode (the
    // actor for a self-only use, the enumerated set for the others). Without
    // the part the ranged modes keep the unchanged default policy and the
    // entity-select modes keep the caller's target, exactly as before.
    let ranged = matches!(
        target_mode,
        AbilityTarget::Line { .. } | AbilityTarget::Area { .. }
    );
    if ranged {
        let policy = policy
            .map(TargetPolicy::relation_policy)
            .unwrap_or(TargetPolicy::default_policy());
        match ctx.legal_targets_filtered(ev.user, target_mode, ev.at, policy) {
            Ok(legal) if legal.contains(&ev.target) => {}
            _ => return HandlerAction::Cancel,
        }
    } else if let Some(policy) = policy {
        let legal = match target_mode {
            AbilityTarget::Adjacent => ctx
                .legal_targets_filtered(
                    ev.user,
                    AbilityTarget::Adjacent,
                    ev.at,
                    policy.relation_policy(),
                )
                .unwrap_or_default(),
            _ => vec![ev.user],
        };
        if !legal.contains(&ev.target) {
            return HandlerAction::Cancel;
        }
    }

    if let Some(windup) = windup {
        if ctx.pending_windup(ev.user).is_some() {
            // No duplicate pending wind-up: the new use cancels.
            return HandlerAction::Cancel;
        }
        let started = ctx.start_windup(
            ev.user,
            PendingWindup {
                ability: ev.ability.clone(),
                target: ev.target,
                at: ev.at,
                started_at: ctx.clock(),
                duration: windup.duration,
            },
        );
        if !started {
            return HandlerAction::Cancel;
        }
        let _ = ctx.dispatch(WindupStarted {
            actor: ev.user,
            ability: ev.ability.clone(),
            target: ev.target,
        });
        return HandlerAction::Continue;
    }

    resolve_ability_now(ctx, ev.user, &ev.ability, ev.target, ev.at, library)
}

/// The numbers one ability resolution reads: the effective (cached) values when
/// the rules handler has written them, otherwise the raw declaration.
struct AbilityNumbers {
    damage: Option<(i64, i64)>,
    mult: i64,
    dtype: String,
    /// The attribute the declared hit scales with (the strike chain adds its
    /// modifier); empty when the ability declares no damage.
    stat: String,
    cooldown: i64,
    /// The declaration forces a critical (the `parts.Damage.forced_crit` key):
    /// the combat table's `crit_percent` applies on top of `mult`. Structural,
    /// read from the blueprint (never cached), like `has_damage`.
    forced_crit: bool,
    /// The declared hit bypasses the accuracy/AC term and the block step, so it
    /// resolves through the damage chain with no opposed roll. Structural, read
    /// from the blueprint.
    ignores_ac: bool,
    /// The rank-scaled ward step the rules handler cached (`0` when the
    /// ability declares no scaling); the applied pool is the effect's declared
    /// base plus this step.
    ward: i64,
}

/// Resolve the effective values for `ability` on `user`. A cache entry wins; a
/// missing cache falls back to the blueprint declaration. Structural facts
/// (whether the ability has a damage part, its damage type) come from the
/// blueprint, because an ability without a `parts.Damage` deals no damage even
/// with a numeric cache.
fn effective_numbers(
    ctx: &SimContext,
    user: Entity,
    ability: &str,
    library: &BlueprintLibrary,
) -> AbilityNumbers {
    let broker = ctx.broker.read().unwrap_or_else(|p| p.into_inner());
    let cache = broker
        .typed_part::<crate::abilities::AbilityEffective>(
            user,
            &PartTypeId::new(crate::abilities::PART_ABILITY_EFFECTIVE),
        )
        .and_then(|c| c.get(ability).cloned());
    drop(broker);

    // Declaration: the abilities' own blueprint, from the shared library the
    // effect runtime resolves against.
    let declaration = crate::abilities::ability_declaration(library, ability);
    let mut numbers = AbilityNumbers {
        damage: None,
        mult: 100,
        dtype: String::new(),
        stat: String::new(),
        cooldown: 0,
        forced_crit: false,
        ignores_ac: false,
        ward: 0,
    };
    if let Some(decl) = declaration {
        numbers.cooldown = decl.cooldown;
        numbers.mult = if decl.mult == 0 { 100 } else { decl.mult };
        numbers.dtype = decl.dtype;
        numbers.stat = decl.stat;
        numbers.forced_crit = decl.forced_crit;
        numbers.ignores_ac = decl.ignores_ac;
        if decl.has_damage {
            numbers.damage = Some((decl.lo, decl.hi));
        }
    }
    if let Some(cache) = cache {
        numbers.cooldown = cache.cooldown;
        numbers.mult = cache.mult_or_default();
        numbers.ward = cache.ward;
        if numbers.damage.is_some() {
            numbers.damage = Some((cache.lo, cache.hi));
        }
    }
    numbers
}

/// Whether the actor may start a use of `ability` now: it owns a pool entry
/// and the entry is ready after lazy accrual. An ability with no pool entry
/// (a free ability) is always ready.
pub(super) fn ability_ready(ctx: &SimContext, user: Entity, ability: &str) -> bool {
    let now = ctx.clock() as i64;
    let mut broker = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
    let Some(pools) = broker.typed_part_mut::<AbilityResources>(
        user,
        &PartTypeId::new(crate::abilities::PART_ABILITY_RESOURCES),
    ) else {
        return true;
    };
    if pools.state(ability).is_none() {
        return true;
    }
    pools.recharge_all(now);
    pools.ready(ability, now)
}

/// Apply the effective pool numbers from the cache back onto the runtime pools
/// (a rank that grows the pool raises the cap; a scaled recharge changes the
/// accrual rate). No-op entries are skipped; deterministic id order.
pub fn sync_resources_from_effective(broker: &mut EntityBroker, entity: Entity) {
    let cache = broker
        .typed_part::<crate::abilities::AbilityEffective>(
            entity,
            &PartTypeId::new(crate::abilities::PART_ABILITY_EFFECTIVE),
        )
        .cloned()
        .unwrap_or_default();
    let Some(pools) = broker.typed_part_mut::<AbilityResources>(
        entity,
        &PartTypeId::new(crate::abilities::PART_ABILITY_RESOURCES),
    ) else {
        return;
    };
    for (ability, effective) in &cache.entries {
        if let Some(state) = pools.entries.get_mut(ability) {
            let new_max = effective.max.max(0);
            // A rank that grows the pool refills the added slots (the pool
            // starts full at its effective size); a shrink clamps.
            if new_max > state.max {
                state.charges += new_max - state.max;
            }
            state.max = new_max;
            state.recharge = effective.recharge.max(0);
            if state.charges > state.max {
                state.charges = state.max;
            }
        }
    }
}

/// The declarative ability resolution: commit the resource, roll
/// `parts.Damage` on the forked combat stream, apply `parts.Effect` statuses in
/// declared order, and push the target through the native `Move` seam.
pub(super) fn resolve_ability_now(
    ctx: &mut SimContext,
    user: Entity,
    ability: &str,
    target: Entity,
    at: Option<Point>,
    library: &Arc<RwLock<BlueprintLibrary>>,
) -> HandlerAction {
    let lib = library.read().unwrap_or_else(|p| p.into_inner());
    let Some(bp) = lib.get(ability) else {
        return HandlerAction::Cancel;
    };

    // Effective numbers: the script-written cache when present, otherwise the
    // raw declaration (an ability without scaling stays script-free). The
    // read is a plain part lookup — no script call on the resolution path.
    let numbers = effective_numbers(ctx, user, ability, &lib);

    // The target set: a `line`/`area` mode resolves every entity in the native
    // legal set, in targeting order; every other mode resolves the single
    // caller-chosen target. An empty legal set cancels before any draw.
    let target_mode = match bp.part(PART_ABILITY) {
        None => AbilityTarget::User,
        Some(cfg) => match parse_part::<Ability>(PART_ABILITY, cfg) {
            Ok(ability) => ability.target,
            Err(_) => return HandlerAction::Cancel,
        },
    };
    // The authored relation policy (absent keeps the unchanged default). The
    // ranged modes enumerate through it, so a friendly-only or self-only
    // declaration never resolves a target outside its policy.
    let relation_policy = match bp.part(PART_TARGET_POLICY) {
        None => TargetPolicy::default_policy(),
        Some(cfg) => match parse_part::<TargetPolicy>(PART_TARGET_POLICY, cfg) {
            Ok(policy) => policy.relation_policy(),
            Err(_) => return HandlerAction::Cancel,
        },
    };
    let targets: Vec<Entity> = if matches!(
        target_mode,
        AbilityTarget::Line { .. } | AbilityTarget::Area { .. }
    ) {
        match ctx.legal_targets_filtered(user, target_mode, at, relation_policy) {
            Ok(legal) if !legal.is_empty() => legal,
            _ => return HandlerAction::Cancel,
        }
    } else {
        vec![target]
    };

    // Charge movement (`parts.ChargeMove`): a straight Chebyshev ray to the
    // chosen target, stepped through the ordinary `Move` dispatch so terrain
    // and occupancy legality stay native. The origin cell veto (a charge
    // cannot start from a doorway) and every intermediate cell are checked
    // before the resource is committed, so a vetoed charge costs nothing.
    let charge = match bp.part(PART_CHARGE_MOVE) {
        None => None,
        Some(cfg) => match parse_part::<ChargeMove>(PART_CHARGE_MOVE, cfg) {
            Ok(c) => Some(c),
            Err(_) => return HandlerAction::Cancel,
        },
    };
    let charge_steps = match &charge {
        Some(charge) => match charge_ray_cells(ctx, user, target, charge) {
            Some(cells) => cells,
            None => return HandlerAction::Cancel,
        },
        None => Vec::new(),
    };

    // Resource path: commit one use of this ability's pool at the current
    // game time (lazy accrual first, then the charge/cooldown spend). A
    // missing pool, an empty pool or a live cooldown cancels the event.
    let now = ctx.clock() as i64;
    let spent = {
        let mut broker = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
        match broker.typed_part_mut::<AbilityResources>(
            user,
            &PartTypeId::new(crate::abilities::PART_ABILITY_RESOURCES),
        ) {
            Some(pools) => {
                pools.recharge_all(now);
                pools.spend(ability, now, numbers.cooldown)
            }
            None => false,
        }
    };
    if !spent {
        return HandlerAction::Cancel;
    }

    // Walk the validated charge ray: one ordinary `Move` dispatch per cell, in
    // order. A cancelled step (a live `no_move`, an unexpected occupant) ends
    // the whole use; the cells were pre-validated so this is the fail-closed
    // path, not the normal one.
    for cell in charge_steps {
        let Some(from) = ctx.position(user) else {
            return HandlerAction::Cancel;
        };
        let cancelled = match ctx.dispatch(Move {
            actor: user,
            from: Point::new(from.x, from.y),
            to: cell,
        }) {
            Ok(EventOutcome::Cancelled { .. }) | Err(_) => true,
            Ok(_) => false,
        };
        if cancelled {
            return HandlerAction::Cancel;
        }
    }

    let effect = match bp.part(PART_EFFECT) {
        None => None,
        Some(cfg) => match parse_part::<Effect>(PART_EFFECT, cfg) {
            Ok(eff) => Some(eff),
            Err(_) => return HandlerAction::Cancel,
        },
    };

    // Per target in targeting order: roll the effective `lo..=hi`, scale by the
    // effective multiplier, dispatch TakeDamage; then apply the declared
    // statuses in declared order and push. A malformed range cancels.
    for target in targets {
        if let Some((lo, hi)) = numbers.damage {
            if lo > hi {
                return HandlerAction::Cancel;
            }
            let stream = ctx.stream(COMBAT_STREAM_LABEL);
            let span = ((hi - lo) + 1).max(1) as u32;
            let rolled = lo + i64::from(stream.below(span));
            let amount = if numbers.ignores_ac {
                // The armor-defeating strike: the declared hit lands with no
                // accuracy/AC term and no block step, then resolves the
                // ordinary damage chain — stat modifier, a declared critical,
                // the defender's per-type resistance and threshold.
                let tuning = crate::combat::tuning_from_library(&lib);
                let dtype = crate::combat::DamageType::from_str(&numbers.dtype)
                    .unwrap_or(crate::combat::DamageType::Generic);
                let defender = crate::combat::defender_combat(ctx, target);
                crate::combat::damage_amount(
                    &tuning,
                    rolled * numbers.mult / 100,
                    crate::combat::attribute_value(ctx, user, &numbers.stat),
                    0,
                    numbers.forced_crit,
                    defender.resist_of(dtype),
                    defender.threshold_of(dtype),
                )
            } else {
                let mut amount = rolled * numbers.mult / 100;
                if numbers.forced_crit {
                    amount = amount * crit_percent(&lib) / 100;
                }
                amount
            };
            let _ = ctx.dispatch(TakeDamage {
                target,
                amount: i32::try_from(amount).unwrap_or(i32::MAX),
                source: DamageSource::Attack,
                dtype: numbers.dtype.clone(),
            });
        }

        if let Some(eff) = &effect {
            // The heal verb: a declared percent of the target's cached maximum
            // HP, at least one point, requested through the native heal
            // applicator (the single clamp point). A target with no declared
            // maximum heals nothing.
            if eff.heal_pct > 0
                && let Some(cap) = max_hp(ctx, target)
            {
                let requested = tick_heal_amount(i64::from(cap), eff.heal_pct);
                if requested > 0 {
                    let _ = ctx.dispatch(Healed {
                        target,
                        amount: i32::try_from(requested).unwrap_or(i32::MAX),
                    });
                }
            }
            // The applied instance payload: an absorb pool when the effect
            // declares one (base plus the ability's rank step), otherwise the
            // applying entity's id for a self-naming mark.
            let pool = eff.ward_pool + numbers.ward;
            for status in &eff.applies {
                let value = if eff.ward_pool > 0 {
                    pool.max(0)
                } else if eff.value_self {
                    i64::try_from(user.to_bits().get()).unwrap_or(i64::MAX)
                } else {
                    0
                };
                let _ = ctx.dispatch(ApplyStatus {
                    target,
                    status: status.clone(),
                    potency: eff.potency,
                    value,
                });
            }
            if eff.push > 0
                && let Some(to) = resolve_push_dest(ctx, user, target, eff.push)
                && let Some(from) = ctx.position(target)
            {
                let _ = ctx.dispatch(Move {
                    actor: target,
                    from: Point::new(from.x, from.y),
                    to,
                });
            }
        }
    }
    HandlerAction::Continue
}

/// The straight-ray walk a `parts.ChargeMove` ability makes: the cells to step
/// through so the user ends adjacent to `target`, or `None` when the charge is
/// illegal (no positions, a `no_move` user, a blocked origin cell, a
/// non-straight or out-of-range target, or an unwalkable/occupied cell on the
/// ray). The cells are pre-validated so resolution can cancel before spending.
///
/// This is data-driven native movement: the same `Move` dispatch the player and
/// scripted policies use, never a script call in the hot path.
fn charge_ray_cells(
    ctx: &SimContext,
    user: Entity,
    target: Entity,
    charge: &ChargeMove,
) -> Option<Vec<Point>> {
    if charge.range <= 0 || live_tag(ctx, user, "no_move") {
        return None;
    }
    let up = ctx.position(user)?;
    let tp = ctx.position(target)?;
    let origin = Point::new(up.x, up.y);
    if ctx
        .map
        .cell_tags(origin)
        .iter()
        .any(|tag| charge.block_tags.iter().any(|b| b == *tag))
    {
        return None;
    }
    let dx = tp.x - up.x;
    let dy = tp.y - up.y;
    let chebyshev = dx.abs().max(dy.abs()) as i64;
    let straight = dx == 0 || dy == 0 || dx.abs() == dy.abs();
    if chebyshev == 0 || chebyshev > charge.range || !straight {
        return None;
    }
    let step_x = dx.signum();
    let step_y = dy.signum();
    let mut cells = Vec::new();
    let mut cur = origin;
    while cur.x != tp.x || cur.y != tp.y {
        let next = Point::new(cur.x + step_x, cur.y + step_y);
        // Stop before the target's own cell: the walk ends adjacent to it.
        if next.x == tp.x && next.y == tp.y {
            break;
        }
        if !ctx.map.is_walkable(next.x, next.y) || ctx.tile_entry(next, user) != TileEntry::Clear {
            return None;
        }
        cells.push(next);
        cur = next;
    }
    Some(cells)
}

/// The farthest cell reachable pushing `target` `distance` tiles away from
/// `user` (axis-normalized direction), stopping at the first non-walkable or
/// occupied cell. `None` when the target cannot move at all (including when
/// the two entities share a cell — no direction to push).
fn resolve_push_dest(
    ctx: &SimContext,
    user: Entity,
    target: Entity,
    distance: i64,
) -> Option<Point> {
    // A live `no_push` instance refuses displacement: the effect part still
    // resolves (its statuses apply), only the move is refused.
    if live_tag(ctx, target, "no_push") {
        return None;
    }
    let up = ctx.position(user)?;
    let tp = ctx.position(target)?;
    let dx = (tp.x - up.x).signum();
    let dy = (tp.y - up.y).signum();
    if dx == 0 && dy == 0 {
        return None;
    }
    let mut cur = Point::new(tp.x, tp.y);
    for _ in 0..distance {
        let next = Point::new(cur.x + dx, cur.y + dy);
        if !ctx.map.is_walkable(next.x, next.y) {
            break;
        }
        if ctx.tile_entry(next, target) != TileEntry::Clear {
            break;
        }
        cur = next;
    }
    (cur != Point::new(tp.x, tp.y)).then_some(cur)
}

/// `ApplyStatus { target, status, potency }`: resolve the status blueprint,
/// compute the effective duration, roll the application chance (when
/// `potency > 0`), snapshot the result into the target's [`StatusEffects`]
/// store under the stacking policy, then fire [`StatusApplied`] carrying the
/// resulting stack count. Unknown status id (or a malformed declaration)
/// cancels with no event.
pub(super) fn resolve_apply_status(
    ctx: &mut SimContext,
    ev: &mut ApplyStatus,
    library: &Arc<RwLock<BlueprintLibrary>>,
) -> HandlerAction {
    let (decl, modifiers, resist_pt) = {
        let lib = library.read().unwrap_or_else(|p| p.into_inner());
        let Some(bp) = lib.get(&ev.status) else {
            return HandlerAction::Cancel;
        };
        let Some(cfg) = bp.part("Status") else {
            return HandlerAction::Cancel;
        };
        let Ok(st) = parse_part::<Status>("Status", cfg) else {
            return HandlerAction::Cancel;
        };
        if st.validate().is_err() {
            return HandlerAction::Cancel;
        }
        let modifiers = bp
            .part(PART_MODIFIERS)
            .and_then(|v| parse_part::<Modifiers>(PART_MODIFIERS, v).ok())
            .unwrap_or_default();
        (st, modifiers, resist_per_pt(&lib))
    };

    // Control immunity: a target carrying a live `stagger_immune`-tagged
    // instance (Stand Fast) refuses a status tagged `control` outright — the
    // tag-driven native seam, no content branch.
    if decl.tags.iter().any(|t| t == "control") && live_tag(ctx, ev.target, "stagger_immune") {
        return HandlerAction::Cancel;
    }

    // Application chance: only a potency-carrying source rolls. The roll draws
    // one d100 from the named `status` stream; a resisted application ends the
    // event without storing anything or firing `StatusApplied`.
    if ev.potency > 0 {
        let resist = resist_value(ctx, ev.target, decl.resist_stat);
        let chance = application_chance(ev.potency, resist, resist_pt);
        let roll = i64::from(ctx.stream(STATUS_STREAM_LABEL).below(100)) + 1;
        if roll > chance {
            return HandlerAction::Continue;
        }
    }

    let duration = effective_duration(ctx, ev.target, &decl);

    let stacks = {
        let mut broker = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
        if !broker
            .part_map(ev.target)
            .is_some_and(|m| m.contains(&PartTypeId::new(PART_STATUS_EFFECTS)))
        {
            let _ = broker.insert_part(
                ev.target,
                PART_STATUS_EFFECTS,
                Box::new(StatusEffects::new()),
            );
        }
        let Some(store) = broker
            .typed_part_mut::<StatusEffects>(ev.target, &PartTypeId::new(PART_STATUS_EFFECTS))
        else {
            return HandlerAction::Cancel;
        };
        let (_, stacks) = store.apply_counting(
            &ev.status,
            duration,
            decl.stacking,
            &decl.tags,
            modifiers,
            decl.max_stacks,
            ev.value,
            decl.tick,
        );
        stacks
    };

    let _ = ctx.dispatch(StatusApplied {
        target: ev.target,
        status: ev.status.clone(),
        stacks,
    });

    // Follow-up status at the stack threshold (Chilled -> Frozen): a deferred
    // application after the current one resolves (an inline dispatch would be
    // re-entrant on the same entity), never a re-entrant mutation of the same
    // instance.
    if decl.stacks_to_at > 0 && stacks >= decl.stacks_to_at && !decl.stacks_to.trim().is_empty() {
        ctx.defer_apply_status(ev.target, decl.stacks_to.clone(), 0);
    }
    HandlerAction::Continue
}
