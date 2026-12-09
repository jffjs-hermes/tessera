//! Ability resources, per-rank scaling and the effective-value cache.
//!
//! Schema coverage: the three ability kinds, the closed scaling vocabulary,
//! ranks 0..=5 on `parts.Skills`, and the charge-pool/cooldown exclusivity.
//! Resource coverage: independent per-ability pools, lazy game-time recharge,
//! cooldown gating, spend-at-wind-up-completion and at-trigger timing, and a
//! single reactive resolution per trigger event. Save coverage: the
//! `AbilityResources`/`Skills` round-trip and the retired entity `Charges` pool.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, RwLock};

use hecs::Entity;
use tessera_core::abilities::{
    AbilityEffective, AbilityResources, EffectiveAbility, PART_ABILITY_RESOURCES, Scaling, Skills,
    granted_rank,
};
use tessera_core::blueprints::BlueprintLibrary;
use tessera_core::ecs::{EntityBroker, Part, PartRegistry, PartTypeId};
use tessera_core::effects::{
    Abilities, PART_ABILITIES, PART_ABILITY, install_native_effects,
    register_all as register_effect_parts,
};
use tessera_core::events::{
    Missed, PART_POSITION, Position, RecomputeAbilities, SimContext, TakeDamage, UseAbility,
};
use tessera_core::kinds::{AbilityKind, AbilityTarget};
use tessera_core::rng::SimRng;
use tessera_core::save::{
    SAVE_FORMAT_VERSION, SaveData, build_save_hooks, load_from_bytes, restore_broker,
    save_to_bytes, snapshot_entities,
};
use tessera_core::turns::{ActorEnergy, Scheduler, TurnAction};
use tessera_core::windup::WindupCompleted;

const BASE: &str = r##"
[Ability]
parts.Ability = { name = "Ability", kind = "active", target = "adjacent" }

[Ability_Thrust]
inherits = "Ability"
parts.Ability = { name = "Point Thrust", kind = "active", target = "adjacent" }
parts.Charges = { max = 3, recharge = 1000 }
parts.Scaling = { per_rank = { damage = 2, recharge_pct = -10, charges = 1 } }
parts.Damage  = { lo = 3, hi = 6, dtype = "blunt", stat = "might", mult = 130 }

[Ability_Riposte]
inherits = "Ability"
parts.Ability = { name = "Riposte", kind = "reactive", target = "adjacent" }
parts.Charges = { max = 0, recharge = 0, cooldown = 1000 }
parts.Reactive = { on = ["missed"], once_per_fight = true }
parts.Damage  = { lo = 2, hi = 2, dtype = "slash", stat = "might" }

[Ability_Guard]
inherits = "Ability"
parts.Ability = { name = "Guard", kind = "passive", target = "user" }

[Ability_TestSlam]
inherits = "Ability"
parts.Ability = { name = "Test Slam", kind = "active", target = "adjacent" }
parts.Charges = { max = 2, recharge = 2000, cooldown = 0 }
parts.WindUp  = { duration = 100 }
parts.Damage  = { lo = 5, hi = 9, dtype = "blunt", stat = "might" }

[Skill_Blade]
parts.Skill = { name = "Blade", family = "weapon", grants = [
  { rank = 1, abilities = ["Ability_Thrust"] },
  { rank = 2, abilities = ["Ability_Riposte"] },
] }
"##;

fn registry() -> PartRegistry {
    let mut r = PartRegistry::new();
    tessera_core::kinds::register_all(&mut r).unwrap();
    register_effect_parts(&mut r).unwrap();
    r
}

fn library_of(body: &str) -> Result<Arc<RwLock<BlueprintLibrary>>, String> {
    use tessera_core::vfs::MemVfs;
    let vfs = MemVfs::new().with("blueprints/abilities.toml", body);
    BlueprintLibrary::load(&vfs, &registry())
        .map(|lib| Arc::new(RwLock::new(lib)))
        .map_err(|e| e.to_string())
}

fn library() -> Arc<RwLock<BlueprintLibrary>> {
    library_of(BASE).expect("fixture library")
}

fn zone() -> tessera_core::zone::Zone {
    use tessera_core::events::Point;
    const W: usize = 20;
    const H: usize = 10;
    let mut cells = vec!["terrain.floor".to_string(); W * H];
    for y in 0..H {
        for x in 0..W {
            if x == 0 || y == 0 || x == W - 1 || y == H - 1 {
                cells[y * W + x] = "terrain.wall".to_string();
            }
        }
    }
    tessera_core::zone::Zone::from_cells("ability-demo", W, H, Point::new(1, 1), cells)
}

struct Fixture {
    ctx: SimContext,
    #[allow(dead_code)] // kept for fixtures that still read the blueprint
    lib: Arc<RwLock<BlueprintLibrary>>,
    actor: Entity,
    target: Entity,
    damage: Rc<RefCell<Vec<i32>>>,
}

impl Fixture {
    fn new(abilities: &[&str]) -> Self {
        let lib = library();
        let mut broker = EntityBroker::new();
        let actor = broker.spawn();
        broker
            .insert_part(
                actor,
                PART_POSITION,
                Box::new(Position { x: 5, y: 5 }) as Box<dyn Part>,
            )
            .unwrap();
        broker
            .insert_part(
                actor,
                PART_ABILITIES,
                Box::new(Abilities {
                    list: abilities.iter().map(|s| s.to_string()).collect(),
                }) as Box<dyn Part>,
            )
            .unwrap();
        broker
            .insert_part(
                actor,
                tessera_core::abilities::PART_SKILLS,
                Box::new(Skills {
                    ranks: std::collections::BTreeMap::from([("Skill_Blade".to_string(), 2)]),
                }) as Box<dyn Part>,
            )
            .unwrap();
        let target = broker.spawn();
        broker
            .insert_part(
                target,
                PART_POSITION,
                Box::new(Position { x: 6, y: 5 }) as Box<dyn Part>,
            )
            .unwrap();
        for ability in abilities {
            tessera_core::effects::grant_ability_resources(
                &mut broker,
                &lib.read().unwrap(),
                actor,
                ability,
            )
            .expect("grant");
        }
        let mut ctx = SimContext::new(broker, zone(), SimRng::from_seed(11));
        install_native_effects(&mut ctx, lib.clone());
        let damage = Rc::new(RefCell::new(Vec::new()));
        let sink = damage.clone();
        ctx.register_observer::<TakeDamage>(tessera_core::events::LATE, move |_, ev| {
            sink.borrow_mut().push(ev.amount);
        });
        Self {
            ctx,
            lib,
            actor,
            target,
            damage,
        }
    }

    fn pools(&self) -> AbilityResources {
        self.ctx
            .broker
            .read()
            .unwrap()
            .typed_part::<AbilityResources>(self.actor, &PartTypeId::new(PART_ABILITY_RESOURCES))
            .cloned()
            .unwrap_or_default()
    }

    fn set_cache(&mut self, ability: &str, entry: EffectiveAbility) {
        let mut broker = self.ctx.broker.write().unwrap();
        let mut cache = broker
            .typed_part::<AbilityEffective>(
                self.actor,
                &PartTypeId::new(tessera_core::abilities::PART_ABILITY_EFFECTIVE),
            )
            .cloned()
            .unwrap_or_default();
        cache.entries.insert(ability.to_string(), entry);
        broker
            .insert_part(
                self.actor,
                tessera_core::abilities::PART_ABILITY_EFFECTIVE,
                Box::new(cache),
            )
            .unwrap();
    }
}

// ---------------------------------------------------------------------------
// Schema
// ---------------------------------------------------------------------------

#[test]
fn ability_kinds_and_scaling_parse() {
    let lib = library();
    let lib = lib.read().unwrap();
    let thrust = lib.get("Ability_Thrust").unwrap();
    let ability: tessera_core::kinds::Ability = thrust
        .part(PART_ABILITY)
        .unwrap()
        .clone()
        .try_into()
        .unwrap();
    assert_eq!(ability.kind, AbilityKind::Active);
    assert_eq!(ability.target, AbilityTarget::Adjacent);
    let scaling: Scaling = thrust
        .part(tessera_core::abilities::PART_SCALING)
        .unwrap()
        .clone()
        .try_into()
        .unwrap();
    assert_eq!(scaling.per_rank.get("damage"), Some(&2));
    assert_eq!(scaling.per_rank.get("recharge_pct"), Some(&-10));

    let guard = lib.get("Ability_Guard").unwrap();
    let ability: tessera_core::kinds::Ability = guard
        .part(PART_ABILITY)
        .unwrap()
        .clone()
        .try_into()
        .unwrap();
    assert_eq!(
        ability.kind,
        AbilityKind::Passive,
        "passive blueprint loads"
    );

    let riposte = lib.get("Ability_Riposte").unwrap();
    let ability: tessera_core::kinds::Ability = riposte
        .part(PART_ABILITY)
        .unwrap()
        .clone()
        .try_into()
        .unwrap();
    assert_eq!(
        ability.kind,
        AbilityKind::Reactive,
        "reactive blueprint loads"
    );
    let reactive: tessera_core::abilities::Reactive = riposte
        .part(tessera_core::abilities::PART_REACTIVE)
        .unwrap()
        .clone()
        .try_into()
        .unwrap();
    assert_eq!(
        reactive.on,
        vec![tessera_core::abilities::ReactiveTrigger::Missed]
    );
    assert!(reactive.once_per_fight);
}

#[test]
fn unknown_scaling_key_fails_typed_parsing() {
    let bad = BASE.replace("damage = 2", "damge = 2");
    let lib = library_of(&bad).expect("library loads; the payload is validated on parse");
    let bp = lib.read().unwrap();
    let cfg = bp
        .get("Ability_Thrust")
        .unwrap()
        .part(tessera_core::abilities::PART_SCALING)
        .unwrap()
        .clone();
    match cfg.try_into::<Scaling>() {
        Err(e) => assert!(e.to_string().contains("unknown scaling key"), "{e}"),
        Ok(_) => panic!("an unknown scaling key must fail parsing"),
    }
}

#[test]
fn non_integer_scaling_value_fails_typed_parsing() {
    let bad = BASE.replace("damage = 2", "damage = \"two\"");
    let lib = library_of(&bad).expect("library loads");
    let bp = lib.read().unwrap();
    let cfg = bp
        .get("Ability_Thrust")
        .unwrap()
        .part(tessera_core::abilities::PART_SCALING)
        .unwrap()
        .clone();
    assert!(
        cfg.try_into::<Scaling>().is_err(),
        "non-integer scaling value rejected"
    );
}

#[test]
fn charge_pool_and_cooldown_are_exclusive() {
    let bad = BASE.replace(
        "parts.Charges = { max = 3, recharge = 1000 }",
        "parts.Charges = { max = 3, recharge = 1000, cooldown = 500 }",
    );
    let lib = library_of(&bad).expect("declaration load");
    let mut broker = EntityBroker::new();
    let entity = broker.spawn();
    let err = tessera_core::effects::grant_ability_resources(
        &mut broker,
        &lib.read().unwrap(),
        entity,
        "Ability_Thrust",
    );
    assert!(
        err.is_err(),
        "a pool plus a cooldown is a declaration error"
    );
}

#[test]
fn skill_ranks_are_bounded_and_grant_rank_is_derived() {
    // Ranks 0..=5 parse; a rank above 5 fails closed.
    for rank in 0..=5 {
        let value: toml::Value =
            toml::from_str(&format!("ranks = {{ Skill_Blade = {rank} }}")).unwrap();
        let parsed: Skills = value.try_into().unwrap_or_else(|e| {
            panic!("rank {rank} must parse: {e}");
        });
        assert_eq!(parsed.rank("Skill_Blade"), rank);
    }
    let over: toml::Value = toml::from_str("ranks = { Skill_Blade = 6 }").unwrap();
    assert!(
        over.try_into::<Skills>().is_err(),
        "rank 6 must fail parsing"
    );

    let lib = library();
    let skills = Skills {
        ranks: std::collections::BTreeMap::from([("Skill_Blade".to_string(), 2)]),
    };
    assert_eq!(
        granted_rank(&lib.read().unwrap(), Some(&skills), "Ability_Thrust"),
        1,
        "Thrust is granted at Blade I"
    );
}

// ---------------------------------------------------------------------------
// Resources
// ---------------------------------------------------------------------------

#[test]
fn two_abilities_hold_independent_pools() {
    let fixture = Fixture::new(&["Ability_Thrust", "Ability_Riposte"]);
    let pools = fixture.pools();
    assert_eq!(pools.state("Ability_Thrust").unwrap().charges, 3);
    assert_eq!(
        pools.state("Ability_Riposte").unwrap().max,
        0,
        "a cooldown ability holds no charges"
    );
    assert!(pools.ready("Ability_Thrust", 0));
    assert!(
        pools.ready("Ability_Riposte", 0),
        "a fresh cooldown is ready"
    );
}

#[test]
fn lazy_recharge_accrues_in_game_time_and_caps() {
    let mut state = tessera_core::abilities::ResourceState::at_grant(3, 1000, 1);
    state.spend(0, 0);
    state.spend(0, 0);
    assert_eq!(state.charges, 1);
    state.recharge_at(999);
    assert_eq!(state.charges, 1, "a partial window credits nothing");
    state.recharge_at(1000);
    assert_eq!((state.charges, state.acc_epoch), (2, 1000));
    state.recharge_at(5000);
    assert_eq!(state.charges, 3, "accrual caps at max");
    assert_eq!(state.acc_epoch, 5000, "a full pool re-anchors the epoch");
}

#[test]
fn cooldown_gates_use_until_its_deadline() {
    let mut state = tessera_core::abilities::ResourceState::at_grant(0, 0, 1);
    assert!(state.spend(0, 1000));
    assert_eq!(state.cd_until, 1000);
    assert!(!state.ready(999));
    assert!(!state.spend(999, 1000), "a spend inside the cooldown fails");
    assert!(state.ready(1000));
    assert!(state.spend(1000, 1000), "the deadline is inclusive");
}

#[test]
fn a_use_of_a_cooldown_ability_commits_at_trigger() {
    let mut fixture = Fixture::new(&["Ability_Riposte"]);
    fixture
        .ctx
        .dispatch(Missed {
            attacker: fixture.target,
            defender: fixture.actor,
            roll: 99,
            hit_pct: 10,
        })
        .unwrap();
    assert_eq!(
        fixture.damage.borrow().as_slice(),
        &[2],
        "riposte struck once"
    );
    let pool = fixture.pools();
    assert_eq!(
        pool.state("Ability_Riposte").unwrap().cd_until,
        1000,
        "the cooldown commits at trigger time"
    );
}

#[test]
fn a_single_trigger_event_fires_a_reactive_once() {
    let mut fixture = Fixture::new(&["Ability_Riposte"]);
    for _ in 0..3 {
        fixture
            .ctx
            .dispatch(Missed {
                attacker: fixture.target,
                defender: fixture.actor,
                roll: 99,
                hit_pct: 10,
            })
            .unwrap();
    }
    assert_eq!(
        fixture.damage.borrow().len(),
        1,
        "once_per_fight plus trigger commitment means one strike, never duplicates"
    );
}

#[test]
fn a_wind_up_ability_spends_at_completion_not_at_start() {
    let mut fixture = Fixture::new(&["Ability_TestSlam"]);
    fixture
        .ctx
        .dispatch(UseAbility {
            user: fixture.actor,
            ability: "Ability_TestSlam".into(),
            target: fixture.target,
            at: None,
        })
        .unwrap();
    assert_eq!(
        fixture.pools().state("Ability_TestSlam").unwrap().charges,
        2
    );
    fixture
        .ctx
        .dispatch(WindupCompleted {
            actor: fixture.actor,
            ability: "Ability_TestSlam".into(),
            target: fixture.target,
        })
        .unwrap();
    assert_eq!(
        fixture.pools().state("Ability_TestSlam").unwrap().charges,
        1,
        "the completion turn commits the charge"
    );
}

// ---------------------------------------------------------------------------
// Effective cache
// ---------------------------------------------------------------------------

#[test]
fn the_cache_overrides_the_authored_numbers_on_resolution() {
    let mut fixture = Fixture::new(&["Ability_Thrust"]);
    // Rank-scaled values a rules handler would write: +2 damage, +1 charge,
    // 10% faster recharge, a 130% multiplier.
    fixture.set_cache(
        "Ability_Thrust",
        EffectiveAbility {
            max: 4,
            recharge: 900,
            cooldown: 0,
            lo: 5,
            hi: 8,
            mult: 130,
            acc_bonus: 0,
            ward: 0,
        },
    );
    fixture
        .ctx
        .dispatch(UseAbility {
            user: fixture.actor,
            ability: "Ability_Thrust".into(),
            target: fixture.target,
            at: None,
        })
        .unwrap();
    let amounts = fixture.damage.borrow();
    assert_eq!(amounts.len(), 1);
    let amount = amounts[0];
    // (5..=8) * 130 / 100 -> 6..=10 (integer truncation).
    assert!((6..=10).contains(&amount), "scaled damage was {amount}");
    let pool = fixture.pools();
    assert_eq!(pool.state("Ability_Thrust").unwrap().charges, 2);
}

#[test]
fn a_cache_write_is_validated_natively() {
    use tessera_core::script_part::PartValue;
    let mut fields = std::collections::BTreeMap::new();
    fields.insert("Ability_Thrust.lo".to_string(), PartValue::Int(5));
    fields.insert("Ability_Thrust.hi".to_string(), PartValue::Int(8));
    fields.insert("Ability_Thrust.max".to_string(), PartValue::Int(4));
    fields.insert("Ability_Thrust.recharge".to_string(), PartValue::Int(900));
    fields.insert("Ability_Thrust.cooldown".to_string(), PartValue::Int(0));
    fields.insert("Ability_Thrust.mult".to_string(), PartValue::Int(130));
    let cache = AbilityEffective::from_fields(&fields).expect("valid write");
    assert_eq!(cache.get("Ability_Thrust").unwrap().max, 4);

    let mut bad = fields.clone();
    bad.insert("Ability_Thrust.bogus".to_string(), PartValue::Int(1));
    assert!(
        AbilityEffective::from_fields(&bad).is_err(),
        "unknown field rejected"
    );

    let mut stringy = std::collections::BTreeMap::new();
    stringy.insert(
        "Ability_Thrust.lo".to_string(),
        PartValue::Str("five".into()),
    );
    assert!(
        AbilityEffective::from_fields(&stringy).is_err(),
        "non-integer field rejected"
    );
}

#[test]
fn rebuilding_the_cache_never_reaches_for_a_script_in_core() {
    // The native dirtying event is handled without any script host: the cache
    // is simply absent afterwards and the resolver falls back to the authored
    // declaration (the no-script integration path).
    let mut fixture = Fixture::new(&["Ability_Thrust"]);
    fixture
        .ctx
        .dispatch(RecomputeAbilities {
            entity: fixture.actor,
        })
        .unwrap();
    fixture
        .ctx
        .dispatch(UseAbility {
            user: fixture.actor,
            ability: "Ability_Thrust".into(),
            target: fixture.target,
            at: None,
        })
        .unwrap();
    let amounts = fixture.damage.borrow();
    let amount = amounts[0];
    // Authored 3..=6 at multiplier 130 -> 3..=7.
    assert!((3..=7).contains(&amount), "authored damage was {amount}");
}

#[test]
fn a_charge_pool_that_grows_applies_to_the_runtime_pool() {
    let mut fixture = Fixture::new(&["Ability_Thrust"]);
    fixture.set_cache(
        "Ability_Thrust",
        EffectiveAbility {
            max: 4,
            recharge: 900,
            cooldown: 0,
            lo: 5,
            hi: 8,
            mult: 100,
            acc_bonus: 0,
            ward: 0,
        },
    );
    {
        let mut broker = fixture.ctx.broker.write().unwrap();
        tessera_core::effects::sync_resources_from_effective(&mut broker, fixture.actor);
    }
    let pool = fixture.pools();
    assert_eq!(pool.state("Ability_Thrust").unwrap().max, 4);
    assert_eq!(pool.state("Ability_Thrust").unwrap().recharge, 900);
}

#[test]
fn a_scheduled_wind_up_start_reports_the_telegraph_event() {
    let mut fixture = Fixture::new(&["Ability_TestSlam"]);
    let mut scheduler = Scheduler::new();
    scheduler.add_actor(fixture.actor, ActorEnergy::at_threshold(100));
    scheduler.advance_until_ready().unwrap();
    let rep = scheduler
        .take_turn(
            &mut fixture.ctx,
            fixture.actor,
            TurnAction::UseAbility {
                target: fixture.target,
            },
        )
        .unwrap();
    assert!(matches!(
        rep.windup,
        Some(tessera_core::turns::WindupTurn::Started)
    ));
    assert_eq!(
        fixture.pools().state("Ability_TestSlam").unwrap().charges,
        2
    );
}

// ---------------------------------------------------------------------------
// Save
// ---------------------------------------------------------------------------

fn save_of(broker: &EntityBroker) -> SaveData {
    let (hooks, _scripts) = build_save_hooks(&registry());
    let snapshot = snapshot_entities(broker, &hooks).expect("snapshot");
    SaveData {
        version: SAVE_FORMAT_VERSION,
        zone_id: "ability-save".into(),
        next_entity_bits: snapshot.next_entity_bits,
        entities: snapshot.entities,
        player: None,
        clock: 0,
        actors: vec![],
        rng: SimRng::from_seed(3),
        streams: std::collections::BTreeMap::new(),
        player_turns: 0,
        facing: (1, 0),
        pending_windups: Vec::new(),
    }
}

#[test]
fn ability_resources_and_skills_round_trip_through_a_save() {
    let fixture = Fixture::new(&["Ability_Thrust", "Ability_Riposte"]);
    let before = fixture.pools();
    let before_skills = fixture
        .ctx
        .broker
        .read()
        .unwrap()
        .typed_part::<Skills>(
            fixture.actor,
            &PartTypeId::new(tessera_core::abilities::PART_SKILLS),
        )
        .cloned()
        .expect("skills");
    let broker = fixture.ctx.broker.read().unwrap();
    let bytes = save_to_bytes(&save_of(&broker)).expect("encode");
    let loaded = load_from_bytes(&bytes).expect("decode");
    let (hooks, _scripts) = build_save_hooks(&registry());
    let restored = restore_broker(&loaded, &hooks).expect("restore");

    let pools = restored
        .typed_part::<AbilityResources>(fixture.actor, &PartTypeId::new(PART_ABILITY_RESOURCES))
        .cloned()
        .expect("resource pools restored");
    assert_eq!(pools, before);
    let skills = restored
        .typed_part::<Skills>(
            fixture.actor,
            &PartTypeId::new(tessera_core::abilities::PART_SKILLS),
        )
        .cloned()
        .expect("skills restored");
    assert_eq!(skills, before_skills);
}

#[test]
fn the_retired_entity_charges_pool_is_no_longer_whitelisted() {
    let (hooks, _scripts) = build_save_hooks(&registry());
    let mut broker = EntityBroker::new();
    let entity = broker.spawn();
    // The declaration part name is still registered for blueprint payloads,
    // but an entity-level instance is not state of record any more: a snapshot
    // fails closed on the un-whitelisted part rather than silently dropping it.
    broker
        .insert_part(
            entity,
            tessera_core::effects::PART_CHARGES,
            Box::new(tessera_core::effects::Charges {
                max: 1,
                recharge: 0,
                cooldown: 0,
            }),
        )
        .unwrap();
    assert!(snapshot_entities(&broker, &hooks).is_err());
}
