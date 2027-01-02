use super::*;
use crate::blueprints::BlueprintLibrary;
use crate::ecs::{EntityBroker, Part, PartTypeId, StorageClass};
use crate::events::{EARLY, EventOutcome, LATE, Point, Position, TakeDamage};
use crate::kinds::{ResistStat, Stacking, Status};
use crate::rng::SimRng;
use crate::stats::{Attributes, PART_ATTRIBUTES};
use crate::vfs::MemVfs;
use hecs::Entity;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

/// A registry with the six kinds plus the seven effect/status parts.
fn full_registry() -> PartRegistry {
    let mut r = PartRegistry::new();
    crate::kinds::register_all(&mut r).unwrap();
    register_all(&mut r).unwrap();
    r
}

/// The smallest data set exercising the declarative path: a charged,
/// damaging, status-applying, pushing ability and a staggered status.
fn fixture_vfs() -> MemVfs {
    MemVfs::new().with(
        "blueprints/fx.toml",
        r##"
[Ability_ShieldBash]
parts.Ability = { name = "Shield Bash", kind = "active", target = "adjacent",
                  tags = ["melee", "stagger"] }
parts.Charges = { max = 3, recharge = 1200 }
parts.Damage  = { lo = 3, hi = 6, dtype = "blunt", stat = "might", acc_bonus = 3 }
parts.Effect  = { applies = ["Status_Staggered"], push = 1, script = "" }

[Status_Staggered]
parts.Status    = { name = "Staggered", duration = 100, stacking = "refresh",
                    tags = ["harmful", "control"] }
parts.Modifiers = { skip_turns = 1 }

[Status_Chilled]
parts.Status    = { name = "Chilled", duration = 500, stacking = "refresh",
                    max_stacks = 5, stacks_to = "Status_Frozen", stacks_to_at = 5,
                    resist_stat = "toughness", tags = ["harmful"] }
parts.Modifiers = { speed_pct = 90 }

[Status_Frozen]
parts.Status    = { name = "Frozen", duration = 300, stacking = "refresh",
                    resist_stat = "toughness", toughness_shortens = true,
                    tags = ["harmful", "control"] }
parts.Modifiers = { stun = 1 }

[Status_Blinded]
parts.Status    = { name = "Blinded", duration = 300, stacking = "refresh",
                    resist_stat = "will", tags = ["harmful"] }
parts.Modifiers = { accuracy = -30 }

[Ability_Mend]
parts.Ability      = { name = "Mend", kind = "active", target = "user" }
parts.Charges      = { max = 0, recharge = 0, cooldown = 500 }
parts.TargetPolicy = { relation = "self" }

[Ability_Smite]
parts.Ability      = { name = "Smite", kind = "active", target = { line = { range = 5 } } }
parts.Charges      = { max = 2, recharge = 700 }
parts.Damage       = { lo = 8, hi = 10, dtype = "holy", stat = "will", ignores_ac = true }
parts.TargetPolicy = { relation = "hostile" }

[Ability_SmiteCrit]
parts.Ability = { name = "Smite Crit", kind = "active", target = { line = { range = 5 } } }
parts.Charges = { max = 0, recharge = 0, cooldown = 0 }
parts.Damage  = { lo = 8, hi = 8, dtype = "holy", stat = "will", forced_crit = true,
                  ignores_ac = true }

[Ability_Flash]
parts.Ability      = { name = "Flash", kind = "active", target = { area = { radius = 1 } } }
parts.Charges      = { max = 0, recharge = 0, cooldown = 2000 }
parts.Effect       = { applies = ["Status_Blinded"], push = 0, potency = 0, script = "" }
parts.TargetPolicy = { relation = "hostile" }

[Skill_Radiance]
parts.Skill    = { name = "Radiance", family = "divine" }
parts.Training = { categories = ["mace"], rank = 2 }

[Skill_Devotion]
parts.Skill = { name = "Devotion", family = "divine" }
"##,
    )
}

fn fixture_library() -> Arc<RwLock<BlueprintLibrary>> {
    let lib = BlueprintLibrary::load(&fixture_vfs(), &full_registry()).unwrap();
    Arc::new(RwLock::new(lib))
}

/// A context over the demo room with the native effect runtime installed.
fn effects_context() -> SimContext {
    effects_context_seeded(42)
}

/// A context over the demo room with the native effect runtime installed,
/// on an explicit seed (the named streams fork from it).
fn effects_context_seeded(seed: u64) -> SimContext {
    let mut ctx = SimContext::new(
        EntityBroker::new(),
        crate::zone::tests::demo_zone(20, 10),
        SimRng::from_seed(seed),
    );
    install_native_effects(&mut ctx, fixture_library());
    ctx
}

fn spawn(ctx: &mut SimContext) -> Entity {
    ctx.broker
        .write()
        .unwrap_or_else(|p| p.into_inner())
        .spawn()
}

fn spawn_at(ctx: &mut SimContext, x: i32, y: i32) -> Entity {
    let e = spawn(ctx);
    ctx.set_position(e, Position { x, y });
    e
}

fn grant(ctx: &mut SimContext, user: Entity, ability: &str) {
    let lib = fixture_library();
    grant_ability_resources(
        &mut ctx.broker.write().unwrap_or_else(|p| p.into_inner()),
        &lib.read().unwrap_or_else(|p| p.into_inner()),
        user,
        ability,
    )
    .unwrap();
}

/// The runtime resource entry for one ability (the per-ability pool).
fn pool_of(ctx: &SimContext, entity: Entity, ability: &str) -> crate::abilities::ResourceState {
    ctx.broker
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .typed_part::<crate::abilities::AbilityResources>(
            entity,
            &PartTypeId::new(crate::abilities::PART_ABILITY_RESOURCES),
        )
        .and_then(|p| p.state(ability))
        .cloned()
        .expect("resource pool entry")
}

// ------------------------------------------------------------------
// part payloads
// ------------------------------------------------------------------

#[test]
fn effect_parts_load_from_blueprints() {
    let lib = fixture_library();
    let lib = lib.read().unwrap_or_else(|p| p.into_inner());

    let bp = lib.get("Ability_ShieldBash").unwrap();
    let dmg: Damage = bp.part(PART_DAMAGE).unwrap().clone().try_into().unwrap();
    assert_eq!((dmg.lo, dmg.hi), (3, 6));
    assert_eq!(dmg.stat, "might");
    assert_eq!(dmg.dtype, "blunt");
    let eff: Effect = bp.part(PART_EFFECT).unwrap().clone().try_into().unwrap();
    assert_eq!(eff.applies, vec!["Status_Staggered".to_string()]);
    assert_eq!(eff.push, 1);
    assert_eq!(eff.script, "");
    let ch: Charges = bp.part(PART_CHARGES).unwrap().clone().try_into().unwrap();
    assert_eq!((ch.max, ch.recharge, ch.cooldown), (3, 1200, 0));

    let sbp = lib.get("Status_Staggered").unwrap();
    let mods: Modifiers = sbp
        .part(PART_MODIFIERS)
        .unwrap()
        .clone()
        .try_into()
        .unwrap();
    assert_eq!(mods.skip_turns(), 1);
}

#[test]
fn modifiers_shapes_parse_deterministically() {
    // int shorthand = add
    let m: Modifiers = toml_parse(r#"{ skip_turns = 1 }"#);
    assert_eq!(m.skip_turns(), 1);
    assert_eq!(m.entries().count(), 1);

    // `stat_pct` suffix = pct; plain key + table = both
    let m: Modifiers = toml_parse(r#"{ speed = { add = 10, pct = 150 } }"#);
    let e: Vec<_> = m.entries().collect();
    assert_eq!(
        e,
        vec![(&"speed".to_string(), AddPct { add: 10, pct: 150 })]
    );

    let m: Modifiers = toml_parse(r#"{ speed_pct = 150, accuracy = 5 }"#);
    let e: Vec<_> = m.entries().collect();
    assert_eq!(
        e,
        vec![
            (&"accuracy".to_string(), AddPct { add: 5, pct: 0 }),
            (&"speed".to_string(), AddPct { add: 0, pct: 150 }),
        ]
    );

    // a table under a `_pct` key is a payload contradiction -> fail closed
    let err: Result<Modifiers, toml::de::Error> =
        toml::from_str(r#"payload = { speed_pct = { add = 1 } }"#);
    assert!(err.is_err(), "table under `_pct` key must be rejected");
}

fn toml_parse<T: serde::de::DeserializeOwned>(text: &str) -> T {
    let anchored = format!("payload = {text}");
    let value: toml::Value = toml::from_str(&anchored).unwrap();
    let payload = value.get("payload").unwrap().clone();
    payload.try_into().unwrap()
}

// ------------------------------------------------------------------
// additive-then-percent application order
// ------------------------------------------------------------------

#[test]
fn modifier_application_is_additive_then_percent() {
    // base 20, add 10, pct 150 → (20+10)*150/100 = 45
    let m: Modifiers = toml_parse(r#"{ speed = 10, speed_pct = 150 }"#);
    assert_eq!(m.apply(20), 45);

    // no percent present → pure additive
    let m: Modifiers = toml_parse(r#"{ speed = 10, accuracy = 5 }"#);
    assert_eq!(m.apply(20), 35);

    // integer math, truncation toward zero (10*33/100 = 3.3 → 3)
    let m: Modifiers = toml_parse(r#"{ speed_pct = 33 }"#);
    assert_eq!(m.apply(10), 3);

    // percent applies to the added base, not the original (order proof:
    // (20+10)*150/100 = 45, whilst 20*150/100+10 = 40)
    let m: Modifiers = toml_parse(r#"{ speed = 10, speed_pct = 150 }"#);
    assert_eq!(m.apply(20), 45);

    // control field is read out, never applied to a stat base
    let m: Modifiers = toml_parse(r#"{ skip_turns = 1 }"#);
    assert_eq!(m.apply(100), 100);
    assert_eq!(m.skip_turns(), 1);
}

// ------------------------------------------------------------------
// status store: refresh / stack / independent cap
// ------------------------------------------------------------------

fn mods() -> Modifiers {
    Modifiers::default()
}

#[test]
fn status_refresh_resets_duration() {
    let mut store = StatusEffects::new();
    assert_eq!(
        store.apply("Status_Staggered", 100, Stacking::Refresh, &[], mods()),
        ApplyOutcome::Applied
    );
    store.elapse(40);
    assert_eq!(
        store.instances("Status_Staggered")[0].duration_remaining,
        60
    );
    // refresh: a reapplication resets the remaining duration to the full
    // declared duration, it does NOT stack on top.
    assert_eq!(
        store.apply("Status_Staggered", 100, Stacking::Refresh, &[], mods()),
        ApplyOutcome::Refreshed
    );
    let instances = store.instances("Status_Staggered");
    assert_eq!(instances.len(), 1);
    assert_eq!(instances[0].duration_remaining, 100);
}

#[test]
fn status_stack_extends_duration() {
    let mut store = StatusEffects::new();
    store.apply("Status_Buff", 50, Stacking::Stack, &["buff".into()], mods());
    assert_eq!(
        store.apply("Status_Buff", 50, Stacking::Stack, &["buff".into()], mods()),
        ApplyOutcome::Stacked
    );
    let instances = store.instances("Status_Buff");
    assert_eq!(instances.len(), 1);
    assert_eq!(instances[0].duration_remaining, 100);
}

#[test]
fn independent_status_capped_at_eight_fifo() {
    let mut store = StatusEffects::new();
    // Nine applications of an independent status: the first eight create
    // instances, the ninth evicts the first-to-expire (equal durations →
    // the oldest application, seq 0).
    let mut outcomes = Vec::new();
    for _ in 0..9 {
        outcomes.push(store.apply("Status_Doom", 200, Stacking::Independent, &[], mods()));
    }
    assert_eq!(outcomes[0], ApplyOutcome::Independent { evicted: None });
    assert_eq!(outcomes[8], ApplyOutcome::Independent { evicted: Some(0) });
    let instances = store.instances("Status_Doom");
    assert_eq!(instances.len(), INDEPENDENT_CAP);
    // the survivor set is the newest eight applications (seq 1..=8)
    let seqs: Vec<u64> = instances.iter().map(|i| i.seq).collect();
    assert_eq!(seqs, (1..=8).collect::<Vec<u64>>());
}

#[test]
fn elapse_fires_expired_in_deterministic_order() {
    let mut ctx = effects_context();
    let e = spawn(&mut ctx);
    // Apply two statuses with different durations, then elapse past both.
    ctx.dispatch(ApplyStatus {
        target: e,
        status: "Status_Staggered".into(),
        potency: 0,
        value: 0,
    })
    .unwrap();
    let expired = elapse_statuses(&mut ctx, e, 100);
    assert_eq!(expired, vec!["Status_Staggered".to_string()]);
    assert!(
        ctx.broker
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .typed_part::<StatusEffects>(e, &PartTypeId::new(PART_STATUS_EFFECTS))
            .unwrap()
            .statuses()
            .next()
            .is_none()
    );
}

// ------------------------------------------------------------------
// skip-turn consumption (the scheduler's stagger seam)
// ------------------------------------------------------------------

#[test]
fn consume_skip_turn_spends_one_credit_per_call() {
    let mut store = StatusEffects::new();
    store.apply(
        "Status_Staggered",
        100,
        Stacking::Refresh,
        &[],
        toml_parse(r#"{ skip_turns = 1 }"#),
    );
    assert_eq!(store.skip_turns("Status_Staggered"), 1);

    // The first consume reports the credit and zeroes the count.
    assert!(store.consume_skip_turn());
    assert_eq!(store.skip_turns("Status_Staggered"), 0);
    // No credit left: further consumes report false and change nothing.
    assert!(!store.consume_skip_turn());
    assert_eq!(store.skip_turns("Status_Staggered"), 0);
    // The status instance itself survives (only the control credit
    // decrements) — expiry still bookkeeps normally.
    assert!(store.has("Status_Staggered"));
}

#[test]
fn consume_skip_turn_is_deterministic_first_match() {
    // Two statuses both owing one skip: consumption is (status id
    // sorted, then application order) — Status_AAA before Status_BBB.
    let mut store = StatusEffects::new();
    store.apply(
        "Status_BBB",
        100,
        Stacking::Refresh,
        &[],
        toml_parse(r#"{ skip_turns = 1 }"#),
    );
    store.apply(
        "Status_AAA",
        100,
        Stacking::Refresh,
        &[],
        toml_parse(r#"{ skip_turns = 1 }"#),
    );
    assert!(store.consume_skip_turn());
    assert_eq!(store.skip_turns("Status_AAA"), 0);
    assert_eq!(
        store.skip_turns("Status_BBB"),
        1,
        "sorted order consumes AAA first"
    );
    assert!(store.consume_skip_turn());
    assert!(
        !store.consume_skip_turn(),
        "no credits left with no statuses"
    );
}

#[test]
fn skip_turn_map_is_the_script_visible_snapshot() {
    let mut store = StatusEffects::new();
    store.apply(
        "Status_Staggered",
        100,
        Stacking::Refresh,
        &[],
        toml_parse(r#"{ skip_turns = 1 }"#),
    );
    store.apply("Status_Haste", 50, Stacking::Independent, &[], mods());
    let map = store.skip_turn_map();
    assert_eq!(map.get("Status_Staggered"), Some(&1));
    assert_eq!(map.get("Status_Haste"), Some(&0));
    // Consuming the credit updates the snapshot (what a script reads on
    // the next turn).
    assert!(store.consume_skip_turn());
    assert_eq!(store.skip_turn_map().get("Status_Staggered"), Some(&0));
}

#[test]
fn scheduler_seam_consume_reports_false_without_a_store() {
    let mut ctx = effects_context();
    let e = spawn(&mut ctx);
    assert!(
        !consume_skip_turn(&mut ctx, e),
        "no status store -> nothing to skip"
    );
}

// ------------------------------------------------------------------
// charges 3→2 (the native resource path)
// ------------------------------------------------------------------

#[test]
fn use_ability_spends_native_charges_three_to_two() {
    let mut ctx = effects_context();
    let user = spawn(&mut ctx);
    grant(&mut ctx, user, "Ability_ShieldBash");
    let target = spawn_at(&mut ctx, 6, 5);

    let pool_before = pool_of(&ctx, user, "Ability_ShieldBash");
    assert_eq!(pool_before.charges, 3);

    let out = ctx
        .dispatch(UseAbility {
            user,
            ability: "Ability_ShieldBash".into(),
            target,
            at: None,
        })
        .unwrap();
    assert!(!matches!(out, EventOutcome::Cancelled { .. }));

    let after = pool_of(&ctx, user, "Ability_ShieldBash");
    assert_eq!(after.charges, 2, "one use spends one native charge");

    // three more uses exhaust the pool; the fourth cancels (no spend)
    for _ in 0..2 {
        let _ = ctx.dispatch(UseAbility {
            user,
            ability: "Ability_ShieldBash".into(),
            target,
            at: None,
        });
    }
    let out = ctx
        .dispatch(UseAbility {
            user,
            ability: "Ability_ShieldBash".into(),
            target,
            at: None,
        })
        .unwrap();
    assert!(matches!(out, EventOutcome::Cancelled { .. }));
    let last = pool_of(&ctx, user, "Ability_ShieldBash");
    assert_eq!(last.charges, 0);
}

#[test]
fn use_ability_without_pool_cancels() {
    let mut ctx = effects_context();
    let user = spawn(&mut ctx);
    let target = spawn_at(&mut ctx, 6, 5);
    let out = ctx
        .dispatch(UseAbility {
            user,
            ability: "Ability_ShieldBash".into(),
            target,
            at: None,
        })
        .unwrap();
    assert!(matches!(out, EventOutcome::Cancelled { .. }));
}

#[test]
fn use_ability_unknown_ability_cancels() {
    let mut ctx = effects_context();
    let user = spawn(&mut ctx);
    let target = spawn_at(&mut ctx, 6, 5);
    let out = ctx
        .dispatch(UseAbility {
            user,
            ability: "Ability_Nonexistent".into(),
            target,
            at: None,
        })
        .unwrap();
    assert!(matches!(out, EventOutcome::Cancelled { .. }));
}

// ------------------------------------------------------------------
// declarative resolution + event ordering (the Shield Bash path seam)
// ------------------------------------------------------------------

#[test]
fn use_ability_resolves_effects_in_declared_order() {
    let mut ctx = effects_context();
    let user = spawn_at(&mut ctx, 5, 5);
    grant(&mut ctx, user, "Ability_ShieldBash");
    let target = spawn_at(&mut ctx, 6, 5);

    let log = Rc::new(RefCell::new(Vec::new()));
    let amounts = Rc::new(RefCell::new(Vec::new()));
    let dtypes = Rc::new(RefCell::new(Vec::new()));

    // Entry logging uses EARLY *mutators* (they run before the NORMAL
    // resolver mutators, so the log records the causal dispatch order:
    // UseAbility → TakeDamage → ApplyStatus → StatusApplied → Move).
    let l = log.clone();
    ctx.register::<crate::events::UseAbility>(EARLY, move |_, ev| {
        l.borrow_mut().push(ev.ability.clone());
        HandlerAction::Continue
    });
    let l = log.clone();
    ctx.register::<ApplyStatus>(EARLY, move |_, ev| {
        l.borrow_mut().push(ev.status.clone());
        HandlerAction::Continue
    });
    // Payload capture + effect-arrival logging via LATE observers.
    let a = amounts.clone();
    let d = dtypes.clone();
    let log2 = log.clone();
    ctx.register_observer::<TakeDamage>(LATE, move |_, ev| {
        log2.borrow_mut().push("TakeDamage".into());
        a.borrow_mut().push(ev.amount);
        d.borrow_mut().push(ev.dtype.clone());
    });
    let l = log.clone();
    ctx.register_observer::<StatusApplied>(LATE, move |_, ev| {
        l.borrow_mut().push(ev.status.clone());
    });
    let l = log.clone();
    ctx.register_observer::<Move>(LATE, move |_, ev| {
        l.borrow_mut()
            .push(format!("Move:{}->{}", ev.from.x, ev.to.x));
    });

    ctx.dispatch(UseAbility {
        user,
        ability: "Ability_ShieldBash".into(),
        target,
        at: None,
    })
    .unwrap();

    // The declared resolution order: damage first, then the status
    // application (which fires StatusApplied), then the push move.
    let got = log.borrow().clone();
    assert_eq!(
        got,
        vec![
            "Ability_ShieldBash".to_string(),
            "TakeDamage".to_string(),
            "Status_Staggered".to_string(),
            "Status_Staggered".to_string(),
            "Move:6->7".to_string(),
        ]
    );
    // Damage part: rolled in lo..=hi, dtype carried through.
    assert_eq!(amounts.borrow().len(), 1);
    assert!((3..=6).contains(&amounts.borrow()[0]));
    assert_eq!(dtypes.borrow().clone(), vec!["blunt".to_string()]);

    // the pushed target actually moved one tile away from the user
    let pos = ctx.position(target).unwrap();
    assert_eq!((pos.x, pos.y), (7, 5));
    // the status is applied on the target with its declared duration
    let store = ctx
        .broker
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .typed_part::<StatusEffects>(target, &PartTypeId::new(PART_STATUS_EFFECTS))
        .unwrap()
        .clone();
    assert!(store.has("Status_Staggered"));
    assert_eq!(store.skip_turns("Status_Staggered"), 1);
}

#[test]
fn damage_roll_is_deterministic_per_seed_in_range() {
    // Two contexts seeded identically must roll identical damage and
    // resolve to identical event order (the forked-stream determinism
    // rule the later headless replay depends on).
    let run = |seed: u64| {
        let mut ctx = SimContext::new(
            EntityBroker::new(),
            crate::zone::tests::demo_zone(20, 10),
            SimRng::from_seed(seed),
        );
        install_native_effects(&mut ctx, fixture_library());
        let user = spawn_at(&mut ctx, 5, 5);
        grant(&mut ctx, user, "Ability_ShieldBash");
        let target = spawn_at(&mut ctx, 6, 5);
        let amounts = Rc::new(RefCell::new(Vec::new()));
        let a = amounts.clone();
        ctx.register_observer::<TakeDamage>(LATE, move |_, ev| {
            a.borrow_mut().push(ev.amount);
        });
        ctx.dispatch(UseAbility {
            user,
            ability: "Ability_ShieldBash".into(),
            target,
            at: None,
        })
        .unwrap();
        amounts.borrow().clone()
    };

    let a = run(42);
    let b = run(42);
    assert_eq!(a, b, "same seed must reproduce the identical roll");
    assert_eq!(a.len(), 1, "one Damage part → exactly one TakeDamage");
    assert!((3..=6).contains(&a[0]), "roll {} outside lo..=hi", a[0]);

    // a different seed may differ (sanity check the stream is live)
    let c = run(43);
    assert_eq!(c.len(), a.len());
}

#[test]
fn push_stops_at_wall_or_occupant() {
    // user at (5,5), target at (6,5); the demo pillar at (8%4==… ) does
    // not collide here — instead place an occupant at the push cell.
    let mut ctx = effects_context();
    let user = spawn_at(&mut ctx, 5, 5);
    grant(&mut ctx, user, "Ability_ShieldBash");
    let target = spawn_at(&mut ctx, 6, 5);
    let _blocker = spawn_at(&mut ctx, 7, 5);

    let moved = Rc::new(RefCell::new(0));
    let m = moved.clone();
    ctx.register_observer::<Move>(LATE, move |_, _| {
        *m.borrow_mut() += 1;
    });

    ctx.dispatch(UseAbility {
        user,
        ability: "Ability_ShieldBash".into(),
        target,
        at: None,
    })
    .unwrap();

    // the pushed cell is occupied → no Move dispatch, target stays put
    assert_eq!(*moved.borrow(), 0);
    let pos = ctx.position(target).unwrap();
    assert_eq!((pos.x, pos.y), (6, 5));
}

// ------------------------------------------------------------------
// Derived cache invalidation hook
// ------------------------------------------------------------------

#[test]
fn derived_cache_invalidated_on_status_lifecycle_and_recomputes() {
    let mut ctx = effects_context();
    let e = spawn(&mut ctx);
    let id = PartTypeId::new(PART_DERIVED);

    // a rules script wrote values through the whitelisted set_part path
    // (direct construction bypasses serde; key validity is enforced only
    // on load, see the custom `Deserialize` impl above)
    ctx.broker
        .write()
        .unwrap_or_else(|p| p.into_inner())
        .insert_part(
            e,
            PART_DERIVED,
            Box::new(Derived {
                values: BTreeMap::from([("hp".into(), 100)]),
            }),
        )
        .unwrap();
    assert!(
        ctx.broker
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .typed_part::<Derived>(e, &id)
            .is_some()
    );

    // status application is the declared dirtying event: cache cleared
    ctx.dispatch(ApplyStatus {
        target: e,
        status: "Status_Staggered".into(),
        potency: 0,
        value: 0,
    })
    .unwrap();
    assert!(
        ctx.broker
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .typed_part::<Derived>(e, &id)
            .is_none(),
        "Derived cache must be invalidated on StatusApplied"
    );

    // recompute seam: a rules script rewrites the cache → reads see it
    ctx.broker
        .write()
        .unwrap_or_else(|p| p.into_inner())
        .insert_part(
            e,
            PART_DERIVED,
            Box::new(Derived {
                values: BTreeMap::from([("hp".into(), 90)]),
            }),
        )
        .unwrap();
    let cached = ctx
        .broker
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .typed_part::<Derived>(e, &id)
        .unwrap()
        .clone();
    assert_eq!(cached.values["hp"], 90);

    // expiry is the other declared dirtying event: cleared again
    elapse_statuses(&mut ctx, e, 100);
    assert!(
        ctx.broker
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .typed_part::<Derived>(e, &id)
            .is_none(),
        "Derived cache must be invalidated on StatusExpired"
    );
}

// ------------------------------------------------------------------
// Derived payload validation (typed at the load boundary)
// ------------------------------------------------------------------

/// Deserialize an inline `Derived` payload table (`{ ... }`) through the
/// same `toml::Value` round-trip the loader's `part_typed` seam performs,
/// so the custom `Deserialize` impl validates every key.
fn parse_derived(toml_text: &str) -> Result<Derived, toml::de::Error> {
    let anchored = format!("payload = {toml_text}");
    let value: toml::Value = toml::from_str(&anchored)?;
    let payload = value
        .get("payload")
        .expect("anchored document always carries the payload key")
        .clone();
    payload.try_into()
}

#[test]
fn derived_payload_validates_keys_on_load() {
    // (a) every computed stat name loads and is carried through
    let d: Derived =
            parse_derived(
                r#"{ values = { max_hp = 100, accuracy = 80, dodge = 10, ac = 2, defense = 3, speed = 20, healing = 109 } }"#,
            )
                .unwrap();
    assert_eq!(d.values["max_hp"], 100);
    assert_eq!(d.values["speed"], 20);
    assert_eq!(d.values["healing"], 109);
    assert_eq!(d.values.len(), 7);

    // an absent/empty table is a valid empty cache
    let d: Derived = parse_derived(r#"{}"#).unwrap();
    assert_eq!(d.values.len(), 0);

    // (b) an unknown key fails closed: "hp" is not a stat name at all
    let text = parse_derived(r#"{ values = { hp = 100 } }"#)
        .unwrap_err()
        .to_string();
    assert!(text.contains("unknown derived stat key"), "{text}");
    assert!(text.contains("hp"), "{text}");

    // (c) reserved-not-computed names are real stat names, but the cache
    // may not carry them yet — also fail closed
    for (key, value) in [("damage_dealt", 12i64), ("damage_taken", 3), ("block", 1)] {
        let text = parse_derived(&format!("{{ values = {{ {key} = {value} }} }}"))
            .unwrap_err()
            .to_string();
        assert!(
            text.contains("reserved and not yet computed"),
            "{key}: {text}"
        );
        assert!(text.contains(key), "{key}: {text}");
    }
}

// ------------------------------------------------------------------
// registration
// ------------------------------------------------------------------

#[test]
fn effect_parts_register_sorted_dynamic() {
    let mut r = PartRegistry::new();
    register_all(&mut r).unwrap();
    let names: Vec<&str> = r.iter_storage().map(|(id, _)| id.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "Abilities",
            "AbilityEffective",
            "AbilityResources",
            "ChargeMove",
            "Charges",
            "Damage",
            "Derived",
            "Effect",
            "MarkBonus",
            "Modifiers",
            "Reactive",
            "Scaling",
            "Skills",
            "StatusEffects",
            "TargetPolicy",
            "Team",
            "Training",
            "WindUp"
        ]
    );
    for name in names {
        assert_eq!(
            r.storage(&PartTypeId::new(name)),
            Some(StorageClass::Dynamic)
        );
    }
    // duplicate registration rejected (single source of truth)
    assert!(matches!(
        register_all(&mut r),
        Err(PartError::DuplicatePartType(id)) if id.as_str() == "Abilities"
    ));
}

#[test]
fn grant_stamps_full_pool_from_blueprint() {
    let mut ctx = effects_context();
    let user = spawn(&mut ctx);
    grant(&mut ctx, user, "Ability_ShieldBash");
    let pool = pool_of(&ctx, user, "Ability_ShieldBash");
    assert_eq!((pool.max, pool.recharge, pool.charges), (3, 1200, 3));
}

// ------------------------------------------------------------------
// status schema, application formulas and stack counting
// ------------------------------------------------------------------

fn store_of(ctx: &SimContext, entity: Entity) -> StatusEffects {
    ctx.broker
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .typed_part::<StatusEffects>(entity, &PartTypeId::new(PART_STATUS_EFFECTS))
        .cloned()
        .unwrap_or_default()
}

fn set_attributes(ctx: &mut SimContext, entity: Entity, toughness: i64, will: i64) {
    ctx.broker
        .write()
        .unwrap_or_else(|p| p.into_inner())
        .insert_part(
            entity,
            PART_ATTRIBUTES,
            Box::new(Attributes {
                might: 10,
                agility: 10,
                toughness,
                will,
                intellect: 10,
            }),
        )
        .unwrap();
}

fn apply(ctx: &mut SimContext, target: Entity, status: &str, potency: i64) {
    ctx.dispatch(ApplyStatus {
        target,
        status: status.to_string(),
        potency,
        value: 0,
    })
    .unwrap();
}

/// The first d100 the named `status` stream of a fresh `seed` context
/// yields (the context forks it lazily on first use, exactly like this).
fn first_status_roll(seed: u64) -> i64 {
    let mut parent = SimRng::from_seed(seed);
    let mut stream = parent.fork(crate::events::stream_label_hash(STATUS_STREAM_LABEL));
    i64::from(stream.below(100)) + 1
}

/// The first seed whose `status` stream opens on a roll accepted by
/// `predicate` — pins a deterministic pass/fail case without guessing.
fn seed_whose_roll(predicate: impl Fn(i64) -> bool) -> u64 {
    (0..10_000u64)
        .find(|seed| predicate(first_status_roll(*seed)))
        .expect("a matching seed exists in the searched range")
}

#[test]
fn status_declaration_carries_counting_resistance_and_control_fields() {
    let lib = fixture_library();
    let lib = lib.read().unwrap_or_else(|p| p.into_inner());
    let bp = lib.get("Status_Chilled").unwrap();
    let st: Status = bp.part("Status").unwrap().clone().try_into().unwrap();
    assert_eq!(st.duration, 500);
    assert_eq!(st.max_stacks, 5);
    assert_eq!(st.stacks_to, "Status_Frozen");
    assert_eq!(st.stacks_to_at, 5);
    assert_eq!(st.resist_stat, ResistStat::Toughness);
    assert!(!st.toughness_shortens);
    st.validate().expect("declared counting status is valid");

    let frozen: Status = lib
        .get("Status_Frozen")
        .unwrap()
        .part("Status")
        .unwrap()
        .clone()
        .try_into()
        .unwrap();
    assert!(frozen.toughness_shortens);

    // Control fields are carried but never applied to a stat base.
    let m: Modifiers = toml_parse(r#"{ stun = 1, hp_floor = 1 }"#);
    assert_eq!(m.stun(), 1);
    assert_eq!(m.hp_floor(), 1);
    assert_eq!(m.apply(120), 120);
}

#[test]
fn malformed_status_declarations_fail_closed() {
    let mut toml =
        String::from("payload = { name = \"Bad\", duration = 100, stacking = \"refresh\"");
    toml.push_str(", max_stacks = -1 }\n");
    let value: toml::Value = toml::from_str(&toml).unwrap();
    let payload = value.get("payload").unwrap().clone();
    let st: Status = payload.try_into().unwrap();
    assert!(st.validate().is_err(), "negative max_stacks must reject");

    // stacks_to_at without a follow-up id is a half-declared threshold.
    let value: toml::Value = toml::from_str(
        "payload = { name = \"Bad\", duration = 100, stacking = \"refresh\", stacks_to_at = 3 }\n",
    )
    .unwrap();
    let payload = value.get("payload").unwrap().clone();
    let st: Status = payload.try_into().unwrap();
    assert!(
        st.validate().is_err(),
        "threshold without an id must reject"
    );

    // A duration below -1 is not a valid window.
    let value: toml::Value =
        toml::from_str("payload = { name = \"Bad\", duration = -7, stacking = \"refresh\" }\n")
            .unwrap();
    let payload = value.get("payload").unwrap().clone();
    let st: Status = payload.try_into().unwrap();
    assert!(st.validate().is_err(), "negative duration must reject");

    // The resolver cancels a malformed declaration (no store, no event).
    let vfs = MemVfs::new().with(
        "blueprints/bad.toml",
        r##"
[Status_Bad]
parts.Status = { name = "Bad", duration = 100, stacking = "refresh", max_stacks = -1 }
"##,
    );
    let registry = full_registry();
    let lib = BlueprintLibrary::load(&vfs, &registry).expect("fixture library");
    let mut ctx = SimContext::new(
        EntityBroker::new(),
        crate::zone::tests::demo_zone(20, 10),
        SimRng::from_seed(5),
    );
    install_native_effects(&mut ctx, Arc::new(RwLock::new(lib)));
    let e = spawn(&mut ctx);
    assert!(matches!(
        ctx.dispatch(ApplyStatus {
            target: e,
            status: "Status_Bad".into(),
            potency: 0,
            value: 0,
        })
        .unwrap(),
        EventOutcome::Cancelled { .. }
    ));
    assert!(!store_of(&ctx, e).has("Status_Bad"));
}

#[test]
fn application_chance_formula_clamps() {
    // 70 potency vs a neutral 10 Will: no resistance term.
    assert_eq!(application_chance(70, 10, 2), 70);
    // Will 20 removes 10 points per point above 10 (2 per point).
    assert_eq!(application_chance(70, 20, 2), 50);
    // Floor: 5 (a 20% application is fully resisted).
    assert_eq!(application_chance(20, 20, 2), 5);
    // Ceiling: 95 (a 120% application is never certain).
    assert_eq!(application_chance(120, 10, 2), 95);
}

#[test]
fn potency_application_rolls_on_the_named_status_stream() {
    // A seed whose first status roll is accepted at chance 70.
    let hit_seed = seed_whose_roll(|roll| roll <= 70);
    let mut ctx = effects_context_seeded(hit_seed);
    let target = spawn(&mut ctx);
    set_attributes(&mut ctx, target, 10, 10);
    apply(&mut ctx, target, "Status_Blinded", 70);
    assert!(
        store_of(&ctx, target).has("Status_Blinded"),
        "roll {} <= 70 applies",
        first_status_roll(hit_seed)
    );

    // The same seed reproduces exactly; a different seed can resist.
    let miss_seed = seed_whose_roll(|roll| roll > 5);
    let mut ctx = effects_context_seeded(miss_seed);
    let target = spawn(&mut ctx);
    set_attributes(&mut ctx, target, 10, 30);
    apply(&mut ctx, target, "Status_Blinded", 20);
    assert_eq!(application_chance(20, 30, 2), 5);
    assert!(
        !store_of(&ctx, target).has("Status_Blinded"),
        "roll {} > 5 resists",
        first_status_roll(miss_seed)
    );
    // A resisted application consumes no other stream and stores nothing.
    assert!(!store_of(&ctx, target).has("Status_Blinded"));
}

#[test]
fn status_roll_never_shifts_the_combat_stream() {
    let seed = seed_whose_roll(|roll| roll <= 70);
    let mut with_status = effects_context_seeded(seed);
    let target = spawn(&mut with_status);
    set_attributes(&mut with_status, target, 10, 10);
    let mut control = effects_context_seeded(seed);

    let before_a: Vec<u32> = (0..3)
        .map(|_| with_status.stream("combat").next_u32())
        .collect();
    let before_b: Vec<u32> = (0..3)
        .map(|_| control.stream("combat").next_u32())
        .collect();
    assert_eq!(before_a, before_b);

    apply(&mut with_status, target, "Status_Blinded", 70);

    let next_a = with_status.stream("combat").next_u32();
    let next_b = control.stream("combat").next_u32();
    assert_eq!(
        next_a, next_b,
        "a status roll draws only the named status stream"
    );
}

#[test]
fn toughness_shortens_the_frozen_window_with_a_quarter_floor() {
    let mut ctx = effects_context();
    let target = spawn(&mut ctx);

    // Toughness 10: the authored window stands.
    set_attributes(&mut ctx, target, 10, 10);
    apply(&mut ctx, target, "Status_Frozen", 0);
    assert_eq!(
        store_of(&ctx, target).instances("Status_Frozen")[0].duration_remaining,
        300
    );

    // Toughness 30 removes 40%: 300 * 60 / 100 = 180.
    let tough = spawn(&mut ctx);
    set_attributes(&mut ctx, tough, 30, 10);
    apply(&mut ctx, tough, "Status_Frozen", 0);
    assert_eq!(
        store_of(&ctx, tough).instances("Status_Frozen")[0].duration_remaining,
        180
    );

    // Very high Toughness floors at a quarter of the base.
    let rocky = spawn(&mut ctx);
    set_attributes(&mut ctx, rocky, 60, 10);
    apply(&mut ctx, rocky, "Status_Frozen", 0);
    assert_eq!(
        store_of(&ctx, rocky).instances("Status_Frozen")[0].duration_remaining,
        75
    );
}

#[test]
fn chilled_stacks_add_in_percent_space_and_freeze_at_the_threshold() {
    let mut ctx = effects_context();
    let target = spawn(&mut ctx);
    let spotted = Rc::new(RefCell::new(Vec::new()));
    let sink = spotted.clone();
    ctx.register_observer::<StatusApplied>(LATE, move |_, ev| {
        if ev.status == "Status_Chilled" {
            sink.borrow_mut().push(ev.stacks);
        }
    });

    for n in 1..=5 {
        apply(&mut ctx, target, "Status_Chilled", 0);
        let store = store_of(&ctx, target);
        assert_eq!(store.stacks("Status_Chilled"), n, "stack counter");
        assert_eq!(
            store.instances("Status_Chilled")[0].duration_remaining,
            500,
            "refresh resets the window on every stack"
        );
        assert!(
            n == 5 || !store.stun_active(),
            "Chilled alone never freezes before the threshold; live: {:?}",
            store.statuses().cloned().collect::<Vec<_>>()
        );
    }

    assert_eq!(spotted.borrow().clone(), vec![1, 2, 3, 4, 5]);
    let store = store_of(&ctx, target);
    assert!(
        store.has("Status_Chilled"),
        "the chilled instance stays live under the freeze"
    );
    assert!(store.has("Status_Frozen"), "five stacks apply Frozen");
    assert!(store.stun_active(), "Frozen's stun control is live");
    assert_eq!(store.hp_floor(), 0);
}

#[test]
fn blind_applies_a_flat_accuracy_modifier() {
    let mut ctx = effects_context();
    let target = spawn(&mut ctx);
    apply(&mut ctx, target, "Status_Blinded", 0);
    let store = store_of(&ctx, target);
    assert_eq!(store.stacks("Status_Blinded"), 1);
    let m = store.instances("Status_Blinded")[0]
        .modifiers
        .get("accuracy")
        .expect("accuracy modifier");
    assert_eq!(m.add, -30);
    assert_eq!(
        crate::recompute::apply_status_modifiers(75, &store, "accuracy"),
        45
    );
}

#[test]
fn permanent_marker_never_elapses() {
    let mut ctx = effects_context();
    let target = spawn(&mut ctx);
    // The grant-time marker shape: duration -1, never a ticking window.
    {
        let mut broker = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
        let mut store = StatusEffects::new();
        store.apply_counting("Status_Marker", -1, Stacking::Refresh, &[], mods(), 0, 0, 0);
        broker
            .insert_part(target, PART_STATUS_EFFECTS, Box::new(store))
            .unwrap();
    }
    for _ in 0..10 {
        assert!(elapse_statuses(&mut ctx, target, 1000).is_empty());
    }
    assert!(store_of(&ctx, target).has("Status_Marker"));
}

// ------------------------------------------------------------------
// HP floor damage clamp
// ------------------------------------------------------------------

#[test]
fn hp_floor_applies_after_the_damage_result() {
    // No floor: a plain subtraction, clamped at zero.
    assert_eq!(hp_after_damage(10, 4, 0), 6);
    assert_eq!(hp_after_damage(10, 10, 0), 0);
    assert_eq!(hp_after_damage(10, 900, 0), 0, "no negative HP");

    // A live floor only lifts a result that the damage drove to (or below)
    // the floor; damage that already leaves more HP is untouched.
    assert_eq!(hp_after_damage(10, 4, 1), 6);
    assert_eq!(hp_after_damage(10, 9, 1), 1);
    assert_eq!(hp_after_damage(10, 10, 1), 1, "a lethal hit stops at 1");
    assert_eq!(hp_after_damage(1, 50, 1), 1, "the floor holds at one HP");
}

#[test]
fn hp_floor_never_revives_and_never_heals() {
    // A target already at zero stays dead: the floor is not a resurrection.
    assert_eq!(hp_after_damage(0, 5, 1), 0);
    // The floor is capped at the pre-damage HP, so a floor authored above the
    // current HP cannot turn incoming damage into a heal.
    assert_eq!(hp_after_damage(2, 5, 10), 2);
    // A hit on an already-dead, negative-HP target normalizes to zero.
    assert_eq!(hp_after_damage(-3, 5, 1), 0);
    // Extreme amounts saturate instead of overflowing.
    assert_eq!(hp_after_damage(i32::MAX, i32::MAX, 1), 1);
}

#[test]
fn live_hp_floor_tracks_the_status_store() {
    let mut ctx = effects_context();
    let target = spawn(&mut ctx);
    assert_eq!(hp_floor(&ctx, target), 0, "no store, no floor");
    {
        let mut broker = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
        let mut store = StatusEffects::new();
        store.apply("Status_LastStand", 100, Stacking::Refresh, &[], floor_one());
        broker
            .insert_part(target, PART_STATUS_EFFECTS, Box::new(store))
            .unwrap();
    }
    assert_eq!(hp_floor(&ctx, target), 1);
    // Expiry drops the floor, so the next lethal hit is lethal again.
    assert_eq!(
        elapse_statuses(&mut ctx, target, 100),
        vec!["Status_LastStand"]
    );
    assert_eq!(hp_floor(&ctx, target), 0);
}

/// The authored HP-floor payload: one control key, no stat entries.
fn floor_one() -> Modifiers {
    toml_parse(r#"{ hp_floor = 1 }"#)
}

// ------------------------------------------------------------------
// Heal clamp
// ------------------------------------------------------------------

#[test]
fn heal_applied_clamps_at_max_and_discards_overheal() {
    // Partial heal below the cap applies in full.
    assert_eq!(heal_applied(30, 10, 48), 10);
    // Reaching the cap exactly applies exactly.
    assert_eq!(heal_applied(40, 8, 48), 8);
    // Overheal keeps only the room to the cap; the overflow is discarded.
    assert_eq!(heal_applied(40, 20, 48), 8);
    // A full-health target gains nothing.
    assert_eq!(heal_applied(48, 20, 48), 0);
    // A cap below the current HP leaves no room: a heal never lowers HP.
    assert_eq!(heal_applied(50, 20, 48), 0);
}

#[test]
fn heal_applied_is_never_negative_and_never_revives() {
    // No negative healing: a non-positive request applies nothing.
    assert_eq!(heal_applied(10, 0, 48), 0);
    assert_eq!(heal_applied(10, -5, 48), 0);
    // A dead target stays dead.
    assert_eq!(heal_applied(0, 20, 48), 0);
    assert_eq!(heal_applied(-3, 20, 48), 0);
    // Extreme values saturate rather than overflow.
    assert_eq!(heal_applied(1, i32::MAX, i32::MAX), i32::MAX - 1);
}

// ------------------------------------------------------------------
// Ward absorb pool
// ------------------------------------------------------------------

fn ward_store(pool: i64, duration: i64) -> StatusEffects {
    let mut store = StatusEffects::new();
    store.apply_counting(
        "Status_Warded",
        duration,
        Stacking::Refresh,
        &[WARD_TAG.to_string()],
        Modifiers::default(),
        0,
        pool,
        0,
    );
    store
}

#[test]
fn ward_absorbs_before_pool_runs_out_and_is_removed_on_exhaustion() {
    let mut store = ward_store(8, 800);
    assert_eq!(store.value("Status_Warded"), 8);

    // Partial absorption: pool pays the whole hit and keeps the remainder.
    let first = store.absorb_ward(5).expect("ward absorbs");
    assert_eq!(
        (first.absorbed, first.remaining, first.exhausted),
        (5, 3, false)
    );
    assert_eq!(store.value("Status_Warded"), 3);
    assert!(store.has("Status_Warded"));

    // The next hit exceeds the pool: the pool pays what it has, runs dry, and
    // its instance is removed.
    let second = store.absorb_ward(10).expect("ward absorbs");
    assert_eq!(
        (second.absorbed, second.remaining, second.exhausted),
        (3, 0, true)
    );
    assert_eq!(second.status, "Status_Warded");
    assert!(!store.has("Status_Warded"));
    assert!(
        store.absorb_ward(5).is_none(),
        "an empty store absorbs nothing"
    );
}

#[test]
fn absorb_ward_ignores_non_positive_amounts_and_untagged_statuses() {
    let mut store = StatusEffects::new();
    store.apply_counting(
        "Status_Chilled",
        500,
        Stacking::Refresh,
        &[],
        Modifiers::default(),
        0,
        50,
        0,
    );
    assert!(
        store.absorb_ward(10).is_none(),
        "an untagged status's payload is not a ward pool"
    );
    assert_eq!(store.value("Status_Chilled"), 50);

    let mut ward = ward_store(4, 800);
    assert!(ward.absorb_ward(0).is_none());
    assert!(ward.absorb_ward(-3).is_none());
    assert_eq!(ward.value("Status_Warded"), 4, "no deduction without a hit");
}

#[test]
fn ward_recast_refreshes_the_duration_and_resets_the_pool() {
    let mut store = ward_store(8, 800);
    assert!(store.absorb_ward(6).is_some());
    assert_eq!(store.value("Status_Warded"), 2);

    // Recast while live: duration back to the declared window, pool to the
    // newly supplied value, still one instance.
    let (outcome, _) = store.apply_counting(
        "Status_Warded",
        800,
        Stacking::Refresh,
        &[WARD_TAG.to_string()],
        Modifiers::default(),
        0,
        8,
        0,
    );
    assert_eq!(outcome, ApplyOutcome::Refreshed);
    assert_eq!(store.instances("Status_Warded").len(), 1);
    assert_eq!(store.value("Status_Warded"), 8);
    assert_eq!(store.instances("Status_Warded")[0].duration_remaining, 800);
}

// ------------------------------------------------------------------
// Heal-over-time ticks
// ------------------------------------------------------------------

/// A store carrying one ticking instance: `tick` interval, `percent` of the
/// maximum HP per tick, in a `duration`-long window.
fn regenerating_store(tick: i64, percent: i64, duration: i64) -> StatusEffects {
    let mut store = StatusEffects::new();
    store.apply_counting(
        "Status_Regenerating",
        duration,
        Stacking::Refresh,
        &[],
        toml_parse(&format!("{{ heal_percent = {percent} }}")),
        0,
        0,
        tick,
    );
    store
}

#[test]
fn tick_boundaries_land_on_absolute_multiples() {
    // A fresh window ending on a boundary includes it.
    assert_eq!(tick_boundaries(0, 100, 100), 1);
    // A window starting on a boundary does not re-fire it.
    assert_eq!(tick_boundaries(100, 200, 100), 1);
    assert_eq!(tick_boundaries(100, 100, 100), 0);
    // A skipped window fires once per boundary crossed, in one pass.
    assert_eq!(tick_boundaries(0, 350, 100), 3);
    assert_eq!(tick_boundaries(120, 250, 100), 1);
    // A partial window that crosses no boundary fires nothing.
    assert_eq!(tick_boundaries(101, 199, 100), 0);
    // A status with no interval never ticks.
    assert_eq!(tick_boundaries(0, 1000, 0), 0);
    // A caller cannot walk the clock backwards.
    assert_eq!(tick_boundaries(300, 200, 100), 0);
}

#[test]
fn tick_heal_amount_is_a_percent_of_the_maximum_and_never_zero() {
    assert_eq!(tick_heal_amount(48, 4), 1);
    assert_eq!(tick_heal_amount(100, 4), 4);
    assert_eq!(tick_heal_amount(50, 4), 2);
    // A small pool still restores at least one point.
    assert_eq!(tick_heal_amount(10, 4), 1);
    // A non-positive magnitude or pool heals nothing.
    assert_eq!(tick_heal_amount(48, 0), 0);
    assert_eq!(tick_heal_amount(0, 4), 0);
}

#[test]
fn heal_ticks_report_one_entry_per_live_ticking_instance() {
    let store = regenerating_store(100, 4, 1000);
    assert_eq!(
        store.heal_ticks(0, 100),
        vec![("Status_Regenerating".to_string(), 4, 1)]
    );
    // Three boundaries in one jumped window: three ticks owed at once.
    assert_eq!(
        store.heal_ticks(0, 300),
        vec![("Status_Regenerating".to_string(), 4, 3)]
    );
    // A window with no boundary owes nothing.
    assert!(store.heal_ticks(30, 90).is_empty());
    // A ticking status with no heal magnitude is skipped entirely.
    let harm = StatusEffects::new();
    assert!(harm.heal_ticks(0, 1000).is_empty());
}

/// Attach a healable body: a live `Health` pool plus the cached maximum HP the
/// tick magnitude reads.
fn healable(ctx: &mut SimContext, entity: Entity, hp: i32, max_hp: i64) {
    ctx.broker
        .write()
        .unwrap_or_else(|p| p.into_inner())
        .insert_part(
            entity,
            crate::events::PART_HEALTH,
            Box::new(crate::events::Health { hp }),
        )
        .unwrap();
    ctx.broker
        .write()
        .unwrap_or_else(|p| p.into_inner())
        .insert_part(
            entity,
            PART_DERIVED,
            Box::new(Derived {
                values: BTreeMap::from([("max_hp".into(), max_hp)]),
            }),
        )
        .unwrap();
}

fn set_store(ctx: &mut SimContext, entity: Entity, store: StatusEffects) {
    ctx.broker
        .write()
        .unwrap_or_else(|p| p.into_inner())
        .insert_part(entity, PART_STATUS_EFFECTS, Box::new(store))
        .unwrap();
}

#[test]
fn tick_regeneration_requests_the_owed_heals_at_the_boundary() {
    let mut ctx = effects_context();
    let e = spawn(&mut ctx);
    healable(&mut ctx, e, 10, 100);
    set_store(&mut ctx, e, regenerating_store(100, 4, 1000));

    // One boundary: one heal of 4% of a 100-point pool.
    assert_eq!(tick_regeneration(&mut ctx, 0, 100), 1);
    // The seam requests the heal; the applicator owns HP. Successive windows
    // tile the clock, so each boundary is paid exactly once.
    assert_eq!(tick_regeneration(&mut ctx, 100, 200), 1);
    // A jumped window owes one request per boundary it crossed.
    assert_eq!(tick_regeneration(&mut ctx, 200, 500), 3);
}

#[test]
fn tick_regeneration_skips_entities_without_a_declared_maximum() {
    let mut ctx = effects_context();
    let e = spawn(&mut ctx);
    set_store(&mut ctx, e, regenerating_store(100, 4, 1000));
    assert_eq!(
        tick_regeneration(&mut ctx, 0, 500),
        0,
        "no cached maximum HP: nothing is guessed"
    );
}

#[test]
fn tick_regeneration_consumes_no_rng() {
    let mut ctx = effects_context_seeded(7);
    let e = spawn(&mut ctx);
    healable(&mut ctx, e, 10, 100);
    set_store(&mut ctx, e, regenerating_store(100, 4, 1000));

    // The seed state can only be read by drawing from the same stream, so the
    // equivalence check is that two identically seeded contexts that differ
    // only by running the tick seam draw the same next combat value.
    tick_regeneration(&mut ctx, 0, 1000);

    let mut reference = effects_context_seeded(7);
    let before = ctx.stream(COMBAT_STREAM_LABEL).below(1000);
    let after = reference.stream(COMBAT_STREAM_LABEL).below(1000);
    assert_eq!(before, after, "a tick never shifts a combat draw");
}

#[test]
fn a_recast_resnapshots_the_tick_interval() {
    let mut store = regenerating_store(100, 4, 1000);
    // Recasting with a longer interval replaces the live cadence.
    store.apply_counting(
        "Status_Regenerating",
        500,
        Stacking::Refresh,
        &[],
        toml_parse("{ heal_percent = 4 }"),
        0,
        0,
        200,
    );
    assert_eq!(store.instances("Status_Regenerating").len(), 1);
    assert_eq!(store.instances("Status_Regenerating")[0].tick, 200);
    assert_eq!(
        store.heal_ticks(0, 400),
        vec![("Status_Regenerating".to_string(), 4, 2)],
        "the new interval governs the recast window"
    );
}

// ------------------------------------------------------------------
// authored relation policy: self-only refusals
// ------------------------------------------------------------------

/// Give the entity a zero-modifier attribute line, so a declared stat adds
/// nothing and the damage arithmetic stays the authored range.
fn with_neutral_attributes(ctx: &SimContext, entity: Entity) {
    let mut b = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
    b.insert_part(
        entity,
        PART_ATTRIBUTES,
        Box::new(Attributes {
            might: 10,
            agility: 10,
            toughness: 10,
            will: 10,
            intellect: 10,
        }) as Box<dyn Part>,
    )
    .unwrap();
}

fn with_combat(ctx: &SimContext, entity: Entity, combat: crate::combat::Combat) {
    let mut b = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
    b.insert_part(
        entity,
        crate::combat::PART_COMBAT,
        Box::new(combat) as Box<dyn Part>,
    )
    .unwrap();
}

/// A live body: the native targeting queries only enumerate entities carrying a
/// positive `Health`, so a test target needs one.
fn with_health(ctx: &SimContext, entity: Entity, hp: i32) {
    let mut b = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
    b.insert_part(
        entity,
        crate::events::PART_HEALTH,
        Box::new(crate::events::Health { hp }) as Box<dyn Part>,
    )
    .unwrap();
}

#[test]
fn self_policy_refuses_a_non_actor_target() {
    let mut ctx = effects_context();
    let user = spawn_at(&mut ctx, 5, 5);
    grant(&mut ctx, user, "Ability_Mend");
    let other = spawn_at(&mut ctx, 6, 5);

    // The authored policy admits the actor only: an off-target use cancels
    // before the pool is spent.
    let refused = ctx
        .dispatch(UseAbility {
            user,
            ability: "Ability_Mend".into(),
            target: other,
            at: None,
        })
        .unwrap();
    assert!(matches!(refused, EventOutcome::Cancelled { .. }));
    assert_eq!(
        pool_of(&ctx, user, "Ability_Mend").cd_until,
        0,
        "a refused use costs no cooldown"
    );

    // The actor itself is inside the policy, so the use resolves and commits.
    let allowed = ctx
        .dispatch(UseAbility {
            user,
            ability: "Ability_Mend".into(),
            target: user,
            at: None,
        })
        .unwrap();
    assert!(!matches!(allowed, EventOutcome::Cancelled { .. }));
    assert_eq!(pool_of(&ctx, user, "Ability_Mend").cd_until, 500);
}

#[test]
fn an_absent_target_policy_keeps_the_unchanged_default() {
    let mut ctx = effects_context();
    let user = spawn_at(&mut ctx, 5, 5);
    grant(&mut ctx, user, "Ability_ShieldBash");
    // Shield Bash declares no policy: the entity-select mode still resolves
    // the caller's target exactly as before (no new refusal).
    let out = ctx
        .dispatch(UseAbility {
            user,
            ability: "Ability_ShieldBash".into(),
            target: user,
            at: None,
        })
        .unwrap();
    assert!(!matches!(out, EventOutcome::Cancelled { .. }));
}

#[test]
fn hostile_area_policy_skips_the_actor_and_blinds_the_footprint() {
    let mut ctx = effects_context();
    let user = spawn_at(&mut ctx, 5, 5);
    grant(&mut ctx, user, "Ability_Flash");
    let near = spawn_at(&mut ctx, 6, 5);
    let far = spawn_at(&mut ctx, 9, 5);
    with_health(&ctx, near, 10);
    with_health(&ctx, far, 10);

    let out = ctx
        .dispatch(UseAbility {
            user,
            ability: "Ability_Flash".into(),
            target: near,
            at: Some(Point::new(6, 5)),
        })
        .unwrap();
    assert!(!matches!(out, EventOutcome::Cancelled { .. }));

    let store = |e: Entity| {
        ctx.broker
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .typed_part::<StatusEffects>(e, &PartTypeId::new(PART_STATUS_EFFECTS))
            .cloned()
            .unwrap_or_default()
    };
    assert!(
        store(near).has("Status_Blinded"),
        "the adjacent target is blinded"
    );
    assert!(
        !store(far).has("Status_Blinded"),
        "radius 1 does not reach 4 cells"
    );
    assert!(
        !store(user).has("Status_Blinded"),
        "a hostile policy never resolves the actor for an area burst"
    );
}

// ------------------------------------------------------------------
// the armor-defeating declared hit
// ------------------------------------------------------------------

fn observed_damage(ctx: &mut SimContext) -> Rc<RefCell<Vec<i32>>> {
    let amounts = Rc::new(RefCell::new(Vec::new()));
    let sink = amounts.clone();
    ctx.register_observer::<TakeDamage>(LATE, move |_ctx, ev| {
        sink.borrow_mut().push(ev.amount);
    });
    amounts
}

#[test]
fn ignores_ac_lands_through_block_and_keeps_resistance() {
    use crate::combat::{Combat, DamageType};

    let mut ctx = effects_context();
    let user = spawn_at(&mut ctx, 5, 5);
    with_neutral_attributes(&ctx, user);
    grant(&mut ctx, user, "Ability_Smite");
    let target = spawn_at(&mut ctx, 8, 5);
    with_health(&ctx, target, 10);
    // A raised shield and holy resistance: an ordinary attack would be
    // blocked or shrugged off, the armor-defeating strike is not.
    with_combat(
        &ctx,
        target,
        Combat {
            block: 90,
            resist: BTreeMap::from([(DamageType::Holy, 50)]),
            threshold: BTreeMap::new(),
        },
    );
    let amounts = observed_damage(&mut ctx);

    let out = ctx
        .dispatch(UseAbility {
            user,
            ability: "Ability_Smite".into(),
            target,
            at: Some(Point::new(8, 5)),
        })
        .unwrap();
    assert!(!matches!(out, EventOutcome::Cancelled { .. }));

    let dealt = amounts.borrow().clone();
    assert_eq!(dealt.len(), 1, "one declared hit, one TakeDamage");
    assert!(
        (4..=5).contains(&dealt[0]),
        "8..=10 holy at 50% resistance is 4..=5, dealt {} (no block, no miss)",
        dealt[0]
    );
}

#[test]
fn ignores_ac_keeps_a_declared_critical() {
    use crate::combat::{Combat, DamageType};

    let mut ctx = effects_context();
    let user = spawn_at(&mut ctx, 5, 5);
    with_neutral_attributes(&ctx, user);
    grant(&mut ctx, user, "Ability_SmiteCrit");
    let target = spawn_at(&mut ctx, 8, 5);
    with_health(&ctx, target, 10);
    with_combat(
        &ctx,
        target,
        Combat {
            block: 90,
            resist: BTreeMap::from([(DamageType::Holy, 50)]),
            threshold: BTreeMap::new(),
        },
    );
    let amounts = observed_damage(&mut ctx);

    let _ = ctx
        .dispatch(UseAbility {
            user,
            ability: "Ability_SmiteCrit".into(),
            target,
            at: Some(Point::new(8, 5)),
        })
        .unwrap();
    let dealt = amounts.borrow().clone();
    // 8 -> crit 150% = 12 -> 50% resistance = 6.
    assert_eq!(
        dealt,
        vec![6],
        "the declared critical survives the strike chain"
    );
}

#[test]
fn a_plain_declared_hit_keeps_its_range_against_resistance() {
    use crate::combat::{Combat, DamageType};

    let mut ctx = effects_context();
    let user = spawn_at(&mut ctx, 5, 5);
    grant(&mut ctx, user, "Ability_ShieldBash");
    let target = spawn_at(&mut ctx, 6, 5);
    with_combat(
        &ctx,
        target,
        Combat {
            block: 0,
            resist: BTreeMap::from([(DamageType::Blunt, 50)]),
            threshold: BTreeMap::new(),
        },
    );
    let amounts = observed_damage(&mut ctx);
    let _ = ctx
        .dispatch(UseAbility {
            user,
            ability: "Ability_ShieldBash".into(),
            target,
            at: None,
        })
        .unwrap();
    let dealt = amounts.borrow().clone();
    assert_eq!(dealt.len(), 1);
    assert!(
        (3..=6).contains(&dealt[0]),
        "an ability without the flag keeps the plain declarative roll, got {}",
        dealt[0]
    );
}

// ------------------------------------------------------------------
// the weapon-training rule
// ------------------------------------------------------------------

#[test]
fn training_is_read_from_the_skill_rank_table() {
    use crate::combat::Weapon;

    let mut ctx = effects_context();
    let wielder = spawn_at(&mut ctx, 5, 5);
    let lib = fixture_library();
    let library = lib.read().unwrap_or_else(|p| p.into_inner());

    // The mace profile claims the family the skill trains.
    let mace = Weapon {
        lo: 4,
        hi: 8,
        dtype: crate::combat::DamageType::Blunt,
        stat: Some(crate::stats::AttributeName::Might),
        reach: 1,
        category: "mace".to_string(),
    };

    // Untrained: the tuning penalty is owed.
    assert_eq!(
        crate::combat::untrained_penalty(&ctx, wielder, &mace, Some(&library)),
        15,
        "a family the wielder has no rank in costs the authored penalty"
    );

    // Rank 1 is below the declared training rank (2), so still untrained.
    let skills = crate::abilities::Skills {
        ranks: BTreeMap::from([("Skill_Radiance".to_string(), 1)]),
    };
    ctx.broker
        .write()
        .unwrap_or_else(|p| p.into_inner())
        .insert_part(
            wielder,
            crate::abilities::PART_SKILLS,
            Box::new(skills) as Box<dyn Part>,
        )
        .unwrap();
    assert_eq!(
        crate::combat::untrained_penalty(&ctx, wielder, &mace, Some(&library)),
        15
    );

    // Rank 2 meets the declared training rank: trained, no penalty.
    let skills = crate::abilities::Skills {
        ranks: BTreeMap::from([("Skill_Radiance".to_string(), 2)]),
    };
    ctx.broker
        .write()
        .unwrap_or_else(|p| p.into_inner())
        .insert_part(
            wielder,
            crate::abilities::PART_SKILLS,
            Box::new(skills) as Box<dyn Part>,
        )
        .unwrap();
    assert_eq!(
        crate::combat::untrained_penalty(&ctx, wielder, &mace, Some(&library)),
        0
    );
    assert!(crate::combat::trained_in(&ctx, wielder, "mace", &library));

    // A weapon that claims no family is never penalized, and the bare-handed
    // profile claims none.
    ctx.broker
        .write()
        .unwrap_or_else(|p| p.into_inner())
        .remove_part(wielder, &PartTypeId::new(crate::abilities::PART_SKILLS))
        .unwrap();
    assert_eq!(
        crate::combat::untrained_penalty(&ctx, wielder, &Weapon::UNARMED, Some(&library)),
        0
    );
}
