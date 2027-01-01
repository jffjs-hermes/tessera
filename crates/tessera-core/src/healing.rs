//! Native healing and ward absorption.
//!
//! Primitives only: the `Heal` applicator (raise `Health.hp`, clamped to the
//! cached `max_hp`) and the ward absorb step that runs before the `TakeDamage`
//! HP applicator. Scripts own the policy that chooses heal and ward amounts;
//! the integer helpers here pin the Will-scaled arithmetic (Combat Formulas,
//! "Healing and wards") so script-side values and native fixtures agree.
//!
//! Ward absorption is tag-driven: any live status instance carrying the
//! [`WARD_TAG`] tag absorbs damage from its pool-style `value`, in status-id
//! then application order, before the target's HP is touched.

use crate::ecs::PartTypeId;
use crate::effects::{PART_DERIVED, PART_STATUS_EFFECTS, StatusEffects};
use crate::events::{
    EARLY, HandlerAction, Heal, Health, NORMAL, PART_HEALTH, SimContext, StatusExpired, StatusTick,
    TakeDamage,
};

/// Tag that marks a status instance as a ward (absorbs damage from `value`).
pub const WARD_TAG: &str = "ward";

/// Tag that marks a status instance as a regen (each tick heals `value`).
pub const REGEN_TAG: &str = "regen";

/// The Will factor in percent: `100 + will_pct * (will - 10)`.
///
/// `will_pct` is `Tuning_Combat.heal_will_pct` (3 in the shipped tuning).
pub fn will_factor(will: i64, will_pct: i64) -> i64 {
    100 + will_pct * (will - 10)
}

/// Heal amount for a `heal_pct` percent-of-max heal by a caster with `will`:
/// `max_hp * heal_pct / 100 * will_factor / 100`, integer arithmetic with
/// truncation toward zero, minimum 1 for a positive heal. Zero when there is
/// nothing to heal against (`max_hp <= 0` or `heal_pct <= 0`).
pub fn heal_amount(max_hp: i64, heal_pct: i64, will: i64, will_pct: i64) -> i64 {
    if max_hp <= 0 || heal_pct <= 0 {
        return 0;
    }
    let base = max_hp * heal_pct / 100;
    (base * will_factor(will, will_pct) / 100).max(1)
}

/// Ward absorb pool for a base absorb value and a `will` caster:
/// `base * will_factor / 100`, truncated toward zero, never negative.
pub fn ward_value(base: i64, will: i64, will_pct: i64) -> i64 {
    (base * will_factor(will, will_pct) / 100).max(0)
}

/// Install the healing applicator (`Heal`, NORMAL) and the ward absorb step
/// (`TakeDamage`, EARLY, so it runs before the NORMAL HP applicator).
///
/// `Heal` is dropped (cancelled) when the target has no `Health`, is dead
/// (`hp <= 0`), or has no `Derived.max_hp` cache to clamp against.
pub fn install_healing(ctx: &mut SimContext) {
    ctx.register::<Heal>(NORMAL, |ctx, ev| {
        let state = {
            let b = ctx.broker.read().unwrap_or_else(|p| p.into_inner());
            let hp = b.typed_part::<Health>(ev.target, &PartTypeId::new(PART_HEALTH));
            let max = b
                .typed_part::<crate::effects::Derived>(ev.target, &PartTypeId::new(PART_DERIVED))
                .and_then(|d| d.values.get("max_hp").copied());
            match (hp, max) {
                (Some(h), Some(max)) if h.hp > 0 => Some((h.hp, max)),
                _ => None,
            }
        };
        let Some((hp, max)) = state else {
            return HandlerAction::Cancel;
        };
        let healed = (hp as i64 + ev.amount as i64).min(max);
        let healed = healed.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        if let Some(h) = ctx
            .broker
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .typed_part_mut::<Health>(ev.target, &PartTypeId::new(PART_HEALTH))
        {
            h.hp = healed;
        }
        HandlerAction::Continue
    });

    // A regen tick heals the holder by the instance value. Native and tag-driven:
    // the tick is not a script call, and the heal goes through the same `Heal`
    // applicator as every other heal (clamped to max HP, never revives).
    ctx.register::<StatusTick>(NORMAL, |ctx, ev| {
        let regen = {
            let b = ctx.broker.read().unwrap_or_else(|p| p.into_inner());
            b.typed_part::<StatusEffects>(ev.target, &PartTypeId::new(PART_STATUS_EFFECTS))
                .is_some_and(|store| {
                    store
                        .instances(&ev.status)
                        .iter()
                        .any(|i| i.tags.iter().any(|t| t == REGEN_TAG))
                })
        };
        if regen && ev.value > 0 {
            let amount = ev.value.clamp(0, i32::MAX as i64) as i32;
            let _ = ctx.dispatch(Heal {
                target: ev.target,
                amount,
            });
        }
        HandlerAction::Continue
    });

    ctx.register::<TakeDamage>(EARLY, |ctx, ev| {
        if ev.amount <= 0 {
            return HandlerAction::Continue;
        }
        let (absorbed, depleted) = {
            let mut b = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
            match b
                .typed_part_mut::<StatusEffects>(ev.target, &PartTypeId::new(PART_STATUS_EFFECTS))
            {
                Some(store) => store.absorb_tagged(WARD_TAG, ev.amount as i64),
                None => (0, Vec::new()),
            }
        };
        ev.amount -= absorbed as i32;
        for status in depleted {
            let _ = ctx.dispatch(StatusExpired {
                target: ev.target,
                status,
            });
        }
        HandlerAction::Continue
    });
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;
    use crate::ecs::EntityBroker;
    use crate::effects::{Derived, Modifiers};
    use crate::events::{DamageSource, Event};
    use crate::events::{LATE, Position, StatusExpired, TakeDamage};
    use crate::kinds::Stacking;
    use crate::rng::SimRng;
    use std::collections::BTreeMap;

    #[test]
    fn heal_formula_fixtures() {
        // Combat Formulas: heal = max_hp * pct / 100 * (100 + 3*(Will-10)) / 100.
        assert_eq!(heal_amount(40, 35, 13, 3), 15); // 14 * 109 / 100
        assert_eq!(heal_amount(40, 35, 10, 3), 14); // Will 10: factor 100
        assert_eq!(heal_amount(40, 35, 1, 3), 10); // 14 * 73 / 100 = 10.22
        assert_eq!(heal_amount(1, 1, 1, 3), 1, "a positive heal is at least 1");
        assert_eq!(heal_amount(0, 35, 10, 3), 0, "no max HP, nothing to heal");
        assert_eq!(heal_amount(40, 0, 10, 3), 0);
    }

    #[test]
    fn ward_formula_fixtures() {
        // Combat Formulas: base * (100 + 3*(Will-10)) / 100.
        assert_eq!(ward_value(8, 13, 3), 8); // 8 * 109 / 100 = 8.72 -> 8
        assert_eq!(ward_value(8, 20, 3), 10); // 8 * 130 / 100
        assert_eq!(ward_value(8, 1, 3), 5); // 8 * 73 / 100 = 5.84 -> 5
    }

    fn context() -> SimContext {
        SimContext::new(
            EntityBroker::new(),
            crate::zone::tests::demo_zone(20, 10),
            SimRng::from_seed(1),
        )
    }

    fn spawn(ctx: &mut SimContext, hp: i32, max_hp: Option<i64>) -> hecs::Entity {
        let e = ctx
            .broker
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .spawn();
        ctx.set_position(e, Position { x: 1, y: 1 });
        let mut b = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
        b.insert_part(e, PartTypeId::new(PART_HEALTH), Box::new(Health { hp }))
            .unwrap();
        if let Some(max) = max_hp {
            let mut values = BTreeMap::new();
            values.insert("max_hp".to_string(), max);
            b.insert_part(
                e,
                PartTypeId::new(PART_DERIVED),
                Box::new(Derived { values }),
            )
            .unwrap();
        }
        e
    }

    fn hp_of(ctx: &SimContext, e: hecs::Entity) -> i32 {
        ctx.broker
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .typed_part::<Health>(e, &PartTypeId::new(PART_HEALTH))
            .unwrap()
            .hp
    }

    /// The HP applicator the sim installs (`sim.rs::install_base_combat`),
    /// mirrored here so the absorb tests observe HP through the real order.
    fn install_hp_applicator(ctx: &mut SimContext) {
        ctx.register::<TakeDamage>(NORMAL, |ctx, ev| {
            if let Some(h) = ctx
                .broker
                .write()
                .unwrap_or_else(|p| p.into_inner())
                .typed_part_mut::<Health>(ev.target, &PartTypeId::new(PART_HEALTH))
                && h.hp > 0
            {
                h.hp = (h.hp - ev.amount).max(0);
            }
            HandlerAction::Continue
        });
    }

    fn give_ward(ctx: &SimContext, e: hecs::Entity, value: i64) {
        let mut store = StatusEffects::new();
        store.apply_counting(
            "Status_Warded",
            800,
            Stacking::Refresh,
            &[WARD_TAG.to_string()],
            Modifiers::default(),
            0,
            value,
        );
        ctx.broker
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert_part(e, PartTypeId::new(PART_STATUS_EFFECTS), Box::new(store))
            .unwrap();
    }

    fn ward_live(ctx: &SimContext, e: hecs::Entity) -> bool {
        ctx.broker
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .typed_part::<StatusEffects>(e, &PartTypeId::new(PART_STATUS_EFFECTS))
            .is_some_and(|s| s.has("Status_Warded"))
    }

    #[test]
    fn heal_raises_hp_and_clamps_to_max() {
        let mut ctx = context();
        install_healing(&mut ctx);
        let e = spawn(&mut ctx, 5, Some(10));
        let _ = ctx.dispatch(Heal {
            target: e,
            amount: 3,
        });
        assert_eq!(hp_of(&ctx, e), 8);
        let _ = ctx.dispatch(Heal {
            target: e,
            amount: 50,
        });
        assert_eq!(hp_of(&ctx, e), 10, "clamped to Derived.max_hp");
    }

    #[test]
    fn heal_is_refused_for_dead_uncapped_or_unknown_targets() {
        let mut ctx = context();
        install_healing(&mut ctx);
        let dead = spawn(&mut ctx, 0, Some(10));
        let _ = ctx.dispatch(Heal {
            target: dead,
            amount: 5,
        });
        assert_eq!(hp_of(&ctx, dead), 0, "no resurrection");

        let uncapped = spawn(&mut ctx, 4, None);
        let _ = ctx.dispatch(Heal {
            target: uncapped,
            amount: 5,
        });
        assert_eq!(hp_of(&ctx, uncapped), 4, "no max_hp cache, fail closed");

        let bare = ctx
            .broker
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .spawn();
        let _ = ctx.dispatch(Heal {
            target: bare,
            amount: 5,
        });
        assert!(
            ctx.broker
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .typed_part::<Health>(bare, &PartTypeId::new(PART_HEALTH))
                .is_none(),
            "no Health part is created"
        );
    }

    #[test]
    fn negative_heal_is_rejected_at_the_boundary() {
        let e = hecs::Entity::DANGLING;
        assert!(
            Heal {
                target: e,
                amount: -1
            }
            .validate()
            .is_err()
        );
        assert!(
            Heal {
                target: e,
                amount: 0
            }
            .validate()
            .is_ok()
        );
    }

    #[test]
    fn ward_absorbs_before_hp_and_expires_when_depleted() {
        let mut ctx = context();
        install_healing(&mut ctx);
        install_hp_applicator(&mut ctx);
        let expired = Rc::new(RefCell::new(Vec::<String>::new()));
        let log = expired.clone();
        ctx.register_observer::<StatusExpired>(LATE, move |_, ev| {
            log.borrow_mut().push(ev.status.clone());
        });
        let e = spawn(&mut ctx, 20, Some(20));
        give_ward(&ctx, e, 6);
        let _ = ctx.dispatch(TakeDamage::generic(e, 10, DamageSource::Attack));
        assert_eq!(hp_of(&ctx, e), 16, "6 absorbed, 4 reaches HP");
        assert!(!ward_live(&ctx, e), "a depleted ward is removed");
        assert_eq!(*expired.borrow(), vec!["Status_Warded".to_string()]);

        let _ = ctx.dispatch(TakeDamage::generic(e, 10, DamageSource::Attack));
        assert_eq!(hp_of(&ctx, e), 6, "with no ward the full hit lands");
    }

    #[test]
    fn partial_ward_keeps_its_remainder() {
        let mut ctx = context();
        install_healing(&mut ctx);
        install_hp_applicator(&mut ctx);
        let e = spawn(&mut ctx, 20, Some(20));
        give_ward(&ctx, e, 6);
        let _ = ctx.dispatch(TakeDamage::generic(e, 4, DamageSource::Attack));
        assert_eq!(hp_of(&ctx, e), 20, "the whole hit is absorbed");
        assert!(ward_live(&ctx, e));
        let _ = ctx.dispatch(TakeDamage::generic(e, 4, DamageSource::Attack));
        assert_eq!(hp_of(&ctx, e), 18, "2 left in the ward, 2 reaches HP");
        assert!(!ward_live(&ctx, e));
    }

    #[test]
    fn untagged_status_does_not_absorb() {
        let mut ctx = context();
        install_healing(&mut ctx);
        install_hp_applicator(&mut ctx);
        let e = spawn(&mut ctx, 20, Some(20));
        let mut store = StatusEffects::new();
        store.apply_counting(
            "Status_Staggered",
            100,
            Stacking::Refresh,
            &["harmful".to_string()],
            Modifiers::default(),
            0,
            50,
        );
        ctx.broker
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert_part(e, PartTypeId::new(PART_STATUS_EFFECTS), Box::new(store))
            .unwrap();
        let _ = ctx.dispatch(TakeDamage::generic(e, 7, DamageSource::Attack));
        assert_eq!(hp_of(&ctx, e), 13, "an untagged value never absorbs");
    }
}
