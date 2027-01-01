use std::sync::{Arc, RwLock};

use hecs::Entity;

use crate::abilities::{AbilityResources, ReactiveTrigger};
use crate::blueprints::BlueprintLibrary;
use crate::ecs::PartTypeId;
use crate::events::{HandlerAction, SimContext};

use super::resolve::resolve_ability_now;
use super::types::{Abilities, PART_ABILITIES};

/// The owner's granted ability ids in declared order (the resolution order).
pub(super) fn granted_abilities(ctx: &SimContext, owner: Entity) -> Vec<String> {
    let broker = ctx.broker.read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<Abilities>(owner, &PartTypeId::new(PART_ABILITIES))
        .map(|a| a.list.clone())
        .unwrap_or_default()
}

/// Resolve the first eligible reactive ability of `owner` against `attacker`
/// for `trigger`. Eligibility is ordered (declared ability list) and terminal:
/// at most one reactive resolves per trigger event, so a single miss cannot
/// fire the same (or several) reactive twice.
pub(super) fn resolve_reactive(
    ctx: &mut SimContext,
    owner: Entity,
    attacker: Entity,
    trigger: ReactiveTrigger,
    library: &Arc<RwLock<BlueprintLibrary>>,
) {
    for ability in granted_abilities(ctx, owner) {
        let reactive = {
            let lib = library.read().unwrap_or_else(|p| p.into_inner());
            crate::abilities::ability_reactive(&lib, &ability)
        };
        let Some(reactive) = reactive else {
            continue;
        };
        if !reactive.triggers(trigger) {
            continue;
        }
        let now = ctx.clock() as i64;
        let allowed = {
            let mut broker = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
            match broker.typed_part_mut::<AbilityResources>(
                owner,
                &PartTypeId::new(crate::abilities::PART_ABILITY_RESOURCES),
            ) {
                Some(pools) => {
                    pools.recharge_all(now);
                    if !pools.ready(&ability, now) {
                        false
                    } else if reactive.once_per_fight {
                        pools.consume_once(&ability, "trigger", 1)
                    } else {
                        true
                    }
                }
                None => false,
            }
        };
        if !allowed {
            continue;
        }
        let _ = resolve_ability_now(ctx, owner, &ability, attacker, None, library);
        return;
    }
}

/// The incoming-attack reactive gate: when the defender owns a ready
/// `attack_incoming` reactive, consume its per-encounter counter and cancel the
/// whole attack before any draw.
pub(super) fn consume_incoming_reactive(
    ctx: &mut SimContext,
    defender: Entity,
    _attacker: Entity,
    library: &Arc<RwLock<BlueprintLibrary>>,
) -> HandlerAction {
    for ability in granted_abilities(ctx, defender) {
        let reactive = {
            let lib = library.read().unwrap_or_else(|p| p.into_inner());
            crate::abilities::ability_reactive(&lib, &ability)
        };
        let Some(reactive) = reactive else {
            continue;
        };
        if !reactive.triggers(ReactiveTrigger::AttackIncoming) {
            continue;
        }
        let mut broker = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
        let consumed = match broker.typed_part_mut::<AbilityResources>(
            defender,
            &PartTypeId::new(crate::abilities::PART_ABILITY_RESOURCES),
        ) {
            Some(pools) => pools.consume_once(&ability, "trigger", 1),
            None => false,
        };
        if consumed {
            return HandlerAction::Cancel;
        }
    }
    HandlerAction::Continue
}
