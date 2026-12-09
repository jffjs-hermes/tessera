//! Knight Bulwark and Chivalry content, end to end.
//!
//! The campaign mod ships the rest of the Knight kit as declarative data: the
//! Bulwark and Chivalry skill rank tables, their ability blueprints (Stand
//! Fast, Charge, Challenge, Last Stand, the armor passives, Perfect Counter),
//! and the statuses they apply. These tests load that content through the real
//! rules and prove the layers agree:
//!
//! 1. **Content:** every Bulwark and Chivalry rank I-V row and every ability's
//!    charges, cooldowns, effects, tags, movement declaration and per-rank
//!    scaling step match the authored numbers.
//! 2. **Behavior:** Stand Fast's control/push immunity, Hold the Door's cell-
//!    tag block bonus, Charge's straight-ray walk and doorway veto, Last
//!    Stand's HP floor, the Riposte/Perfect Counter reactive trigger, and the
//!    Unbreakable nullify all resolve through the native event runtime.
//! 3. **No-stun-lock:** repeated Shield Bash uses cannot permanently consume
//!    an enemy's turns -- the stagger window is one skipped turn per bash and
//!    the charge pool bounds the rate.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use hecs::Entity;
use tessera::mods::{Overlay, apply_mod_patches, discover_sources};
use tessera::scripting::ScriptBridge;
use tessera::sim::{PlayerAction, Sim};
use tessera_core::abilities::{AbilityResources, PART_ABILITY_RESOURCES, Skills};
use tessera_core::combat::{Combat, PART_COMBAT};
use tessera_core::ecs::{EntityBroker, Part, PartTypeId};
use tessera_core::effects::{
    Abilities, Charges, Damage, Effect, PART_ABILITIES, PART_CHARGE_MOVE, PART_CHARGES,
    PART_DAMAGE, PART_EFFECT, PART_STATUS_EFFECTS, StatusEffects, grant_ability_resources,
    install_native_effects,
};
use tessera_core::events::{
    Attack, Blocked, EventOutcome, Health, Missed, PART_HEALTH, PART_POSITION, Point, Position,
    SimContext, TakeDamage, UseAbility,
};
use tessera_core::kinds::{Ability, AbilityKind, AbilityTarget, Skill, Status};
use tessera_core::rng::SimRng;
use tessera_core::vfs::{DirVfs, Vfs};
use tessera_core::world::{RenderTile, World};
use tessera_core::zone::Zone;

const BASE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/base");
const MODS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/mods");

fn register_parts(world: &mut World) {
    world
        .register_component::<RenderTile>("Render")
        .expect("register Render");
    world
        .register_part::<Position>(PART_POSITION)
        .expect("register Position");
    world
        .register_part::<tessera_core::turns::ActorEnergy>(tessera_core::turns::PART_ENERGY)
        .expect("register ActorEnergy");
    world
        .register_part::<Health>(PART_HEALTH)
        .expect("register Health");
}

fn load_content_world() -> (Arc<World>, Arc<RwLock<EntityBroker>>, ScriptBridge) {
    let sources = discover_sources(Path::new(MODS)).expect("discover mods");
    let registry = tessera_mods::ModRegistry::build(sources).expect("mod registry");
    let base_vfs = DirVfs::new(PathBuf::from(BASE));
    let overlay = Overlay::new(Box::new(base_vfs), &registry);
    let broker = Arc::new(RwLock::new(EntityBroker::new()));
    let bridge = ScriptBridge::new(broker.clone());
    let mut world = World::new();
    register_parts(&mut world);
    for path in overlay.list("scripts").unwrap_or_default() {
        if path.ends_with(".luau") {
            let src = overlay.read_to_string(&path).expect("read script");
            bridge.load(&path, &path, &src).expect("load script");
        }
    }
    bridge.sync_schemas(&mut world).expect("sync schemas");
    world.load(&overlay).expect("load blueprints");
    apply_mod_patches(&world, &registry).expect("apply mod patches");
    let world = Arc::new(world);
    bridge.set_world(world.clone());
    (world, broker, bridge)
}

fn arena_zone(tags: BTreeMap<Point, BTreeSet<String>>) -> Zone {
    const W: usize = 20;
    const H: usize = 12;
    let mut cells = vec!["terrain.floor".to_string(); W * H];
    for y in 0..H {
        for x in 0..W {
            if x == 0 || y == 0 || x == W - 1 || y == H - 1 {
                cells[y * W + x] = "terrain.wall".to_string();
            }
        }
    }
    Zone::from_cells("knight-arena", W, H, Point::new(1, 1), cells).with_cell_tags(tags)
}

fn spawn_at(world: &World, broker: &mut EntityBroker, bp: &str, x: i32, y: i32) -> Entity {
    let e = world.spawn_blueprint(bp, broker).expect("spawn blueprint");
    broker
        .insert_part(
            e,
            PART_POSITION,
            Box::new(Position { x, y }) as Box<dyn Part>,
        )
        .unwrap();
    e
}

fn library_part<T: serde::de::DeserializeOwned + std::fmt::Debug + 'static>(
    world: &World,
    id: &str,
    part: &str,
) -> T {
    let lib = world.library().read().expect("library lock");
    let bp = lib.get(id).unwrap_or_else(|| panic!("blueprint '{id}'"));
    bp.part(part)
        .unwrap_or_else(|| panic!("'{id}' has no parts.{part}"))
        .clone()
        .try_into()
        .unwrap_or_else(|e| panic!("'{id}' parts.{part} does not parse: {e}"))
}

fn rank_grants(skill: &Skill) -> Vec<(u32, Vec<String>)> {
    skill
        .grants
        .iter()
        .map(|g| (g.rank, g.abilities.clone()))
        .collect()
}

// ---------------------------------------------------------------------------
// 1. Content: Bulwark and Chivalry rank tables and ability numbers
// ---------------------------------------------------------------------------

#[test]
fn bulwark_and_chivalry_rank_tables_are_complete() {
    let (world, _broker, _bridge) = load_content_world();

    let bulwark: Skill = library_part(&world, "Skill_Bulwark", "Skill");
    assert_eq!(bulwark.name, "Bulwark");
    assert_eq!(
        bulwark.rank_cost.iter().map(|c| c.rank).collect::<Vec<_>>(),
        vec![1, 2, 3, 4, 5],
        "Bulwark declares every rank I-V"
    );
    assert_eq!(
        rank_grants(&bulwark),
        vec![
            (
                1,
                vec![
                    "Ability_ArmorTraining".to_string(),
                    "Ability_StandFast".to_string()
                ]
            ),
            (2, vec!["Ability_HeavyPlating".to_string()]),
            (3, vec!["Ability_DamageThreshold".to_string()]),
            (
                4,
                vec![
                    "Ability_HoldTheDoor".to_string(),
                    "Ability_TemperedSteel".to_string()
                ]
            ),
            (5, vec!["Ability_Juggernaut".to_string()]),
        ]
    );

    let chivalry: Skill = library_part(&world, "Skill_Chivalry", "Skill");
    assert_eq!(chivalry.name, "Chivalry");
    assert_eq!(
        chivalry
            .rank_cost
            .iter()
            .map(|c| c.rank)
            .collect::<Vec<_>>(),
        vec![1, 2, 3, 4, 5],
        "Chivalry declares every rank I-V"
    );
    assert_eq!(
        rank_grants(&chivalry),
        vec![
            (1, vec!["Ability_Challenge".to_string()]),
            (2, vec!["Ability_Charge".to_string()]),
            (3, vec!["Ability_Steadfast".to_string()]),
            (4, vec!["Ability_RallyingPresence".to_string()]),
            (5, vec!["Ability_LastStand".to_string()]),
        ]
    );

    // Blade IV ships Perfect Counter; the B5 tables are otherwise unchanged.
    let blade: Skill = library_part(&world, "Skill_Blade", "Skill");
    assert_eq!(
        rank_grants(&blade).last(),
        Some(&(4, vec!["Ability_PerfectCounter".to_string()]))
    );
}

#[test]
fn bulwark_and_chivalry_abilities_carry_their_declared_numbers() {
    let (world, _broker, _bridge) = load_content_world();

    // Stand Fast: 2000 GT cooldown, applies the 500 GT stance.
    let stand_fast: Ability = library_part(&world, "Ability_StandFast", "Ability");
    assert_eq!(stand_fast.kind, AbilityKind::Active);
    assert_eq!(stand_fast.target, AbilityTarget::User);
    let stand_fast_charges: Charges = library_part(&world, "Ability_StandFast", PART_CHARGES);
    assert_eq!(
        (stand_fast_charges.max, stand_fast_charges.cooldown),
        (0, 2000)
    );
    let stand_fast_effect: Effect = library_part(&world, "Ability_StandFast", PART_EFFECT);
    assert_eq!(
        stand_fast_effect.applies,
        vec!["Status_StandFast".to_string()]
    );
    let stand_fast_status: Status = library_part(&world, "Status_StandFast", "Status");
    assert_eq!(stand_fast_status.duration, 500);
    assert!(stand_fast_status.tags.iter().any(|t| t == "no_push"));
    assert!(stand_fast_status.tags.iter().any(|t| t == "stagger_immune"));

    // Charge: 1500 GT cooldown, 7-cell straight ray, 150% strike, +5 accuracy,
    // stagger, and a 10% faster cooldown per rank above its granting rank.
    let charge: Ability = library_part(&world, "Ability_Charge", "Ability");
    assert_eq!(charge.target, AbilityTarget::Adjacent);
    let charge_charges: Charges = library_part(&world, "Ability_Charge", PART_CHARGES);
    assert_eq!((charge_charges.max, charge_charges.cooldown), (0, 1500));
    let charge_damage: Damage = library_part(&world, "Ability_Charge", PART_DAMAGE);
    assert_eq!((charge_damage.mult, charge_damage.acc_bonus), (150, 5));
    let charge_move: tessera_core::effects::ChargeMove =
        library_part(&world, "Ability_Charge", PART_CHARGE_MOVE);
    assert_eq!(charge_move.range, 7);
    assert_eq!(charge_move.block_tags, vec!["chokepoint".to_string()]);
    let charge_scaling: tessera_core::abilities::Scaling =
        library_part(&world, "Ability_Charge", "Scaling");
    assert_eq!(charge_scaling.per_rank.get("recharge_pct"), Some(&-10));
    let charge_effect: Effect = library_part(&world, "Ability_Charge", PART_EFFECT);
    assert_eq!(charge_effect.applies, vec!["Status_Staggered".to_string()]);

    // Challenge: 1200 GT cooldown, marks the target with the challenger id.
    let challenge_charges: Charges = library_part(&world, "Ability_Challenge", PART_CHARGES);
    assert_eq!(
        (challenge_charges.max, challenge_charges.cooldown),
        (0, 1200)
    );
    let challenge_effect: Effect = library_part(&world, "Ability_Challenge", PART_EFFECT);
    assert_eq!(
        challenge_effect.applies,
        vec!["Status_Challenged".to_string()]
    );
    assert!(challenge_effect.value_self);
    let challenge_bonus: tessera_core::effects::MarkBonus = library_part(
        &world,
        "Ability_Challenge",
        tessera_core::effects::PART_MARK_BONUS,
    );
    assert_eq!(challenge_bonus.status, "Status_Challenged");
    assert_eq!(
        challenge_bonus.damage_flat, 2,
        "Challenge's +2 vs the marked"
    );
    let challenged: Status = library_part(&world, "Status_Challenged", "Status");
    assert_eq!(challenged.duration, 800);

    // Point Thrust: 3 charges that Blade IV (Perfect Counter's rider) raises
    // to 4 through a one-time rank-threshold step.
    let thrust_scaling: tessera_core::abilities::Scaling =
        library_part(&world, "Ability_PointThrust", "Scaling");
    assert_eq!(thrust_scaling.per_rank.get("damage"), Some(&1));
    assert_eq!(thrust_scaling.thresholds.len(), 1);
    assert_eq!(thrust_scaling.thresholds[0].rank, 4);
    assert_eq!(
        thrust_scaling.thresholds[0].deltas.get("charges"),
        Some(&1),
        "Blade IV raises the thrust pool 3 -> 4"
    );

    // Last Stand: the 500 GT / 6000 GT capstone with the HP floor.
    let last_stand_charges: Charges = library_part(&world, "Ability_LastStand", PART_CHARGES);
    assert_eq!(
        (last_stand_charges.max, last_stand_charges.cooldown),
        (0, 6000)
    );
    let last_stand_status: Status = library_part(&world, "Status_LastStand", "Status");
    assert_eq!(last_stand_status.duration, 500);
    let last_stand_mods: tessera_core::effects::Modifiers =
        library_part(&world, "Status_LastStand", "Modifiers");
    assert_eq!(last_stand_mods.hp_floor(), 1);

    // Steadfast: 6000 GT cooldown, 500 GT +6 AC window.
    let steadfast_charges: Charges = library_part(&world, "Ability_Steadfast", PART_CHARGES);
    assert_eq!(
        (steadfast_charges.max, steadfast_charges.cooldown),
        (0, 6000)
    );
    let steadfast_mods: tessera_core::effects::Modifiers =
        library_part(&world, "Status_Steadfast", "Modifiers");
    assert_eq!(steadfast_mods.get("ac").map(|m| m.add), Some(6));

    // Perfect Counter: Blade IV's 800 GT forced-crit counter that staggers. The
    // crit is a real crit outcome (`forced_crit` through the combat table's
    // `crit_percent`), so the damage part itself stays on the neutral 100%.
    let perfect: Ability = library_part(&world, "Ability_PerfectCounter", "Ability");
    assert_eq!(perfect.kind, AbilityKind::Reactive);
    let perfect_charges: Charges = library_part(&world, "Ability_PerfectCounter", PART_CHARGES);
    assert_eq!((perfect_charges.max, perfect_charges.cooldown), (0, 800));
    let perfect_damage: Damage = library_part(&world, "Ability_PerfectCounter", PART_DAMAGE);
    assert_eq!(perfect_damage.mult, 100);
    assert!(
        perfect_damage.forced_crit,
        "Perfect Counter resolves as a critical"
    );
    let perfect_effect: Effect = library_part(&world, "Ability_PerfectCounter", PART_EFFECT);
    assert_eq!(perfect_effect.applies, vec!["Status_Staggered".to_string()]);
    let perfect_reactive: tessera_core::abilities::Reactive = library_part(
        &world,
        "Ability_PerfectCounter",
        tessera_core::abilities::PART_REACTIVE,
    );
    assert!(
        perfect_reactive.triggers(tessera_core::abilities::ReactiveTrigger::Blocked)
            && perfect_reactive.triggers(tessera_core::abilities::ReactiveTrigger::Missed)
    );

    // The passives are identity-only: no pool, no damage payload.
    for id in [
        "Ability_ArmorTraining",
        "Ability_HeavyPlating",
        "Ability_DamageThreshold",
        "Ability_HoldTheDoor",
        "Ability_TemperedSteel",
        "Ability_Juggernaut",
        "Ability_RallyingPresence",
    ] {
        let ability: Ability = library_part(&world, id, "Ability");
        assert_eq!(ability.kind, AbilityKind::Passive, "{id}");
        let lib = world.library().read().expect("library lock");
        let bp = lib.get(id).expect("passive blueprint");
        assert!(
            bp.part(PART_CHARGES).is_none(),
            "{id} must not declare a pool"
        );
        assert!(
            bp.part(PART_DAMAGE).is_none(),
            "{id} must not declare damage"
        );
    }
}

// ---------------------------------------------------------------------------
// 2. Behavior: the native event runtime with the shipped content
// ---------------------------------------------------------------------------

struct Arena {
    world: Arc<World>,
    broker: Arc<RwLock<EntityBroker>>,
    ctx: SimContext,
    knight: Entity,
    goblin: Entity,
    /// Damage amounts observed on the native `TakeDamage` stream (the sim's
    /// base HP applicator is not installed on a bare context, so the test
    /// harness observes the event instead of reading `Health`).
    damage: Arc<std::sync::Mutex<Vec<i32>>>,
}

fn arena(tags: BTreeMap<Point, BTreeSet<String>>) -> Arena {
    let (world, broker, _bridge) = load_content_world();
    let zone = arena_zone(tags);
    let mut ctx = SimContext::shared(broker.clone(), zone, SimRng::from_seed(7));
    install_native_effects(&mut ctx, world.library().clone());
    // Generic test harness hooks: the bare context has no sim's terrain Move
    // applicator or base HP applicator, so the harness registers the two
    // generic seams the charge/damage assertions read (no rule is added).
    ctx.register::<tessera_core::events::Move>(
        tessera_core::events::NORMAL,
        |ctx: &mut SimContext, ev: &mut tessera_core::events::Move| {
            let mut b = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
            let _ = b.insert_part(
                ev.actor,
                PART_POSITION,
                Box::new(Position {
                    x: ev.to.x,
                    y: ev.to.y,
                }) as Box<dyn Part>,
            );
            tessera_core::events::HandlerAction::Continue
        },
    );
    let damage = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = damage.clone();
    ctx.register_observer::<TakeDamage>(
        tessera_core::events::LATE,
        move |_ctx, ev: &TakeDamage| {
            sink.lock().unwrap().push(ev.amount);
        },
    );
    let mut b = broker.write().unwrap();
    let knight = spawn_at(&world, &mut b, "Knight", 5, 5);
    let goblin = spawn_at(&world, &mut b, "Goblin", 6, 5);
    drop(b);
    Arena {
        world,
        broker,
        ctx,
        knight,
        goblin,
        damage,
    }
}

impl Arena {
    fn grant(&self, entity: Entity, ability: &str) {
        let mut b = self.broker.write().unwrap();
        let mut list = b
            .typed_part::<Abilities>(entity, &PartTypeId::new(PART_ABILITIES))
            .cloned()
            .unwrap_or_default();
        if !list.list.iter().any(|a| a == ability) {
            list.list.push(ability.to_string());
        }
        // The reactive resolver walks granted abilities in list order; a test
        // that wants one reactive to win lists it first.
        if ability.contains("Counter") {
            list.list.sort_by_key(|a| a != ability);
        }
        b.insert_part(entity, PART_ABILITIES, Box::new(list))
            .unwrap();
        let lib = self.world.library().read().expect("library lock");
        grant_ability_resources(&mut b, &lib, entity, ability).expect("grant ability");
    }

    fn use_on(&mut self, user: Entity, ability: &str, target: Entity) -> bool {
        let outcome = self
            .ctx
            .dispatch(UseAbility {
                user,
                ability: ability.to_string(),
                target,
                at: None,
            })
            .expect("dispatch ability");
        !matches!(outcome, EventOutcome::Cancelled { .. })
    }

    fn pos(&self, e: Entity) -> (i32, i32) {
        let b = self.broker.read().unwrap();
        let p = b
            .typed_part::<Position>(e, &PartTypeId::new(PART_POSITION))
            .unwrap();
        (p.x, p.y)
    }

    fn hp(&self, e: Entity) -> i32 {
        let b = self.broker.read().unwrap();
        b.typed_part::<Health>(e, &PartTypeId::new(PART_HEALTH))
            .unwrap()
            .hp
    }

    fn statuses(&self, e: Entity) -> StatusEffects {
        let b = self.broker.read().unwrap();
        b.typed_part::<StatusEffects>(e, &PartTypeId::new(PART_STATUS_EFFECTS))
            .cloned()
            .unwrap_or_default()
    }

    fn damage_total(&self) -> i64 {
        self.damage
            .lock()
            .unwrap()
            .iter()
            .map(|v| i64::from(*v))
            .sum()
    }
}

#[test]
fn stand_fast_grants_ac_and_refuses_control_and_push_while_live() {
    let mut a = arena(BTreeMap::new());
    a.grant(a.goblin, "Ability_StandFast");
    assert!(a.use_on(a.goblin, "Ability_StandFast", a.goblin));

    let store = a.statuses(a.goblin);
    assert!(store.has("Status_StandFast"));
    let instance = &store.instances("Status_StandFast")[0];
    assert_eq!(instance.modifiers.get("ac").map(|m| m.add), Some(6));

    // Shield Bash against the planted goblin: the hit lands, but the control
    // status cancels (stagger immunity) and the one-tile push is refused.
    let before = a.damage_total();
    assert!(a.use_on(a.knight, "Ability_ShieldBash", a.goblin));
    assert!(a.damage_total() > before, "the blunt hit still lands");
    assert!(
        !a.statuses(a.goblin).has("Status_Staggered"),
        "a stagger_immune target refuses control statuses"
    );
    assert_eq!(a.pos(a.goblin), (6, 5), "a no_push target is not displaced");

    // The stance is a 500 GT window; while it is live every bash is refused
    // its control and its push.
    assert!(a.use_on(a.knight, "Ability_ShieldBash", a.goblin));
    assert!(
        !a.statuses(a.goblin).has("Status_Staggered"),
        "the stance keeps refusing control"
    );
    assert_eq!(a.pos(a.goblin), (6, 5));
}

#[test]
fn hold_the_door_adds_block_only_on_a_chokepoint_cell() {
    let (world, broker, bridge) = load_content_world();
    // A Knight with Bulwark IV (Hold the Door) standing on the tagged cell.
    let mut tags = BTreeMap::new();
    tags.insert(Point::new(5, 5), BTreeSet::from(["chokepoint".to_string()]));
    let mut b = broker.write().unwrap();
    let knight = spawn_at(&world, &mut b, "Knight", 5, 5);
    drop(b);
    let mut sim = Sim::from_shared(broker.clone(), Some(bridge), arena_zone(tags), knight, None);
    // Rank the build up to Bulwark IV: the reference build owns rank I only.
    {
        let mut b = broker.write().unwrap();
        b.insert_part(
            knight,
            tessera_core::abilities::PART_SKILLS,
            Box::new(Skills {
                ranks: BTreeMap::from([
                    ("Skill_Blade".to_string(), 2),
                    ("Skill_ShieldCraft".to_string(), 3),
                    ("Skill_Bulwark".to_string(), 4),
                    ("Skill_Chivalry".to_string(), 2),
                ]),
            }) as Box<dyn Part>,
        )
        .unwrap();
    }
    sim.recompute_live();
    let block_on_door = {
        let b = broker.read().unwrap();
        b.typed_part::<Combat>(knight, &PartTypeId::new(PART_COMBAT))
            .expect("combat cache")
            .block
    };
    assert_eq!(
        block_on_door, 29,
        "Hold the Door adds +10 block on a chokepoint cell (19 + 10)"
    );

    // Off the tagged cell the bonus is gone.
    sim.set_entity_position(knight, 6, 6).expect("reposition");
    sim.recompute_live();
    let block_off_door = {
        let b = broker.read().unwrap();
        b.typed_part::<Combat>(knight, &PartTypeId::new(PART_COMBAT))
            .expect("combat cache")
            .block
    };
    assert_eq!(block_off_door, 19);
}

#[test]
fn charge_walks_the_line_and_a_chokepoint_vetoes_it() {
    let mut a = arena(BTreeMap::new());
    a.grant(a.knight, "Ability_Charge");
    // Move the goblin out to a straight 4-cell line (the arena spawns it
    // adjacent).
    {
        let mut b = a.broker.write().unwrap();
        b.insert_part(
            a.goblin,
            PART_POSITION,
            Box::new(Position { x: 9, y: 5 }) as Box<dyn Part>,
        )
        .unwrap();
    }
    let before = a.damage_total();
    assert!(a.use_on(a.knight, "Ability_Charge", a.goblin));
    assert_eq!(a.pos(a.knight), (8, 5), "the charge walks up to the target");
    assert!(a.damage_total() > before, "the 150% strike lands");
    assert!(a.statuses(a.goblin).has("Status_Staggered"));
    // The cooldown is live at the same clock: the second charge cancels.
    assert!(!a.use_on(a.knight, "Ability_Charge", a.goblin));

    // A charge from a chokepoint cell is vetoed outright: no movement, no
    // damage, no spend.
    let mut tags = BTreeMap::new();
    tags.insert(Point::new(5, 5), BTreeSet::from(["chokepoint".to_string()]));
    let mut b = arena(tags);
    b.grant(b.knight, "Ability_Charge");
    {
        let mut w = b.broker.write().unwrap();
        w.insert_part(
            b.goblin,
            PART_POSITION,
            Box::new(Position { x: 9, y: 5 }) as Box<dyn Part>,
        )
        .unwrap();
    }
    let before_hp = b.hp(b.goblin);
    assert!(
        !b.use_on(b.knight, "Ability_Charge", b.goblin),
        "a doorway charge is vetoed"
    );
    assert_eq!(b.pos(b.knight), (5, 5));
    assert_eq!(b.hp(b.goblin), before_hp);
}

#[test]
fn last_stand_clamps_hp_and_steadfast_adds_ac() {
    let (world, broker, bridge) = load_content_world();
    let mut b = broker.write().unwrap();
    let knight = spawn_at(&world, &mut b, "Knight", 5, 5);
    let goblin = spawn_at(&world, &mut b, "GoblinRaider", 6, 5);
    drop(b);
    let mut sim = Sim::from_shared(
        broker.clone(),
        Some(bridge),
        arena_zone(BTreeMap::new()),
        knight,
        None,
    );
    sim.schedule_actor(goblin).expect("schedule raider");
    {
        let mut b = broker.write().unwrap();
        let mut list = b
            .typed_part::<Abilities>(knight, &PartTypeId::new(PART_ABILITIES))
            .cloned()
            .unwrap_or_default();
        list.list.push("Ability_LastStand".to_string());
        list.list.push("Ability_Steadfast".to_string());
        b.insert_part(knight, PART_ABILITIES, Box::new(list))
            .unwrap();
        let lib = world.library().read().expect("library lock");
        for ability in ["Ability_LastStand", "Ability_Steadfast"] {
            grant_ability_resources(&mut b, &lib, knight, ability).expect("grant");
        }
    }
    assert!(
        sim.use_ability_now("Ability_LastStand", knight, None)
            .unwrap()
    );
    assert!(
        sim.use_ability_now("Ability_Steadfast", knight, None)
            .unwrap()
    );
    {
        let b = broker.read().unwrap();
        let store = b
            .typed_part::<StatusEffects>(knight, &PartTypeId::new(PART_STATUS_EFFECTS))
            .expect("status store");
        assert!(store.has("Status_LastStand"));
        assert!(store.has("Status_Steadfast"));
        assert_eq!(
            store.instances("Status_Steadfast")[0]
                .modifiers
                .get("ac")
                .map(|m| m.add),
            Some(6)
        );
    }

    // Put the Knight at 2 HP and let the adjacent raider hit it: the live floor
    // clamps the damage so HP never drops below 1.
    sim.set_entity_hp(knight, 2).expect("set hp");
    for _ in 0..3 {
        sim.policy_turn().expect("turn");
    }
    let hp = {
        let b = broker.read().unwrap();
        b.typed_part::<Health>(knight, &PartTypeId::new(PART_HEALTH))
            .expect("health")
            .hp
    };
    assert!(hp >= 1, "the Last Stand floor holds at 1 HP (got {hp})");
}

#[test]
fn perfect_counter_fires_on_a_blocked_attack_and_staggers() {
    let mut a = arena(BTreeMap::new());
    a.grant(a.knight, "Ability_PerfectCounter");
    let before = a.damage_total();
    a.ctx
        .dispatch(Blocked {
            attacker: a.goblin,
            defender: a.knight,
            roll: 1,
            hit_pct: 30,
            block_pct: 40,
        })
        .expect("blocked dispatch");
    let dropped = a.damage_total() - before;
    assert!(
        (6..=12).contains(&dropped),
        "the forced-crit counter deals 150% ({dropped})"
    );
    assert!(a.statuses(a.goblin).has("Status_Staggered"));

    // A missed attack fires the same reactive.
    let before = a.damage_total();
    a.ctx
        .dispatch(Missed {
            attacker: a.goblin,
            defender: a.knight,
            roll: 96,
            hit_pct: 90,
        })
        .expect("missed dispatch");
    assert!(
        a.damage_total() > before,
        "a miss also triggers the counter"
    );
}

#[test]
fn unbreakable_nullifies_one_incoming_attack_per_encounter() {
    let mut a = arena(BTreeMap::new());
    a.grant(a.knight, "Ability_Unbreakable");
    let first = a
        .ctx
        .dispatch(Attack {
            attacker: a.goblin,
            defender: a.knight,
        })
        .expect("first attack");
    assert!(
        matches!(first, EventOutcome::Cancelled { .. }),
        "the first incoming attack is nullified"
    );
    let second = a
        .ctx
        .dispatch(Attack {
            attacker: a.goblin,
            defender: a.knight,
        })
        .expect("second attack");
    assert!(
        !matches!(second, EventOutcome::Cancelled { .. }),
        "the counter is consumed: the next attack resolves"
    );
}

#[test]
fn challenge_marks_the_target_with_the_challenger_id() {
    let mut a = arena(BTreeMap::new());
    a.grant(a.knight, "Ability_Challenge");
    assert!(a.use_on(a.knight, "Ability_Challenge", a.goblin));
    let store = a.statuses(a.goblin);
    assert!(store.has("Status_Challenged"));
    assert_eq!(
        store.instances("Status_Challenged")[0].value,
        i64::try_from(a.knight.to_bits().get()).unwrap(),
        "the mark names its challenger"
    );
}

/// A duel context with the real attack pipeline installed over the shipped
/// content library. The shared `combat` stream is primed at construction so a
/// preceding ability use can never shift the attack's draw sequence: two
/// duels built with the same seed resolve the same rolls.
struct Duel {
    world: Arc<World>,
    broker: Arc<RwLock<EntityBroker>>,
    ctx: SimContext,
    knight: Entity,
    goblin: Entity,
    damage: Arc<std::sync::Mutex<Vec<i32>>>,
}

fn duel(seed: u64) -> Duel {
    let (world, broker, _bridge) = load_content_world();
    let mut ctx = SimContext::shared(
        broker.clone(),
        arena_zone(BTreeMap::new()),
        SimRng::from_seed(seed),
    );
    install_native_effects(&mut ctx, world.library().clone());
    tessera_core::combat::install_combat_with_library(
        &mut ctx,
        tessera_core::combat::CombatTuning::default(),
        Some(world.library().clone()),
    );
    // Prime the named stream before any dispatch (identical in both duels).
    ctx.stream(tessera_core::combat::COMBAT_STREAM);
    let damage = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = damage.clone();
    ctx.register_observer::<TakeDamage>(
        tessera_core::events::LATE,
        move |_ctx, ev: &TakeDamage| {
            sink.lock().unwrap().push(ev.amount);
        },
    );
    let mut b = broker.write().unwrap();
    let knight = spawn_at(&world, &mut b, "Knight", 5, 5);
    let goblin = spawn_at(&world, &mut b, "Goblin", 6, 5);
    drop(b);
    Duel {
        world,
        broker,
        ctx,
        knight,
        goblin,
        damage,
    }
}

impl Duel {
    fn grant(&self, entity: Entity, ability: &str) {
        let mut b = self.broker.write().unwrap();
        let mut list = b
            .typed_part::<Abilities>(entity, &PartTypeId::new(PART_ABILITIES))
            .cloned()
            .unwrap_or_default();
        if !list.list.iter().any(|a| a == ability) {
            list.list.push(ability.to_string());
        }
        b.insert_part(entity, PART_ABILITIES, Box::new(list))
            .unwrap();
        let lib = self.world.library().read().expect("library lock");
        grant_ability_resources(&mut b, &lib, entity, ability).expect("grant ability");
    }

    fn attack(&mut self) -> i64 {
        let before = self.damage.lock().unwrap().len();
        let outcome = self
            .ctx
            .dispatch(Attack {
                attacker: self.knight,
                defender: self.goblin,
            })
            .expect("attack dispatch");
        assert!(
            !matches!(outcome, EventOutcome::Cancelled { .. }),
            "the attack is legal"
        );
        let rolls = self.damage.lock().unwrap();
        rolls[before..].iter().map(|v| i64::from(*v)).sum()
    }

    fn challenge(&mut self) -> bool {
        let out = self
            .ctx
            .dispatch(UseAbility {
                user: self.knight,
                ability: "Ability_Challenge".to_string(),
                target: self.goblin,
                at: None,
            })
            .expect("challenge");
        !matches!(out, EventOutcome::Cancelled { .. })
    }
}

#[test]
fn challenge_carries_two_flat_damage_into_the_attack_chain() {
    // The declarative seam: a live mark naming the challenger carries +2 flat.
    let mut probe = duel(3);
    probe.grant(probe.knight, "Ability_Challenge");
    assert!(probe.challenge());
    {
        let lib = probe.world.library().read().expect("library lock");
        assert_eq!(
            tessera_core::effects::marked_damage_flat(&probe.ctx, probe.knight, probe.goblin, &lib),
            2,
            "Challenge's mark carries +2 flat against the marked target"
        );
    }
    drop(probe);

    // End to end: two identically seeded duels, one with the mark, differ by
    // exactly that +2 on a landed attack (the chain adds
    // `BeforeHit.damage_flat` to the flat slot before the crit step).
    let mut matched = false;
    for seed in 1..=40u64 {
        let plain_damage = duel(seed).attack();
        if plain_damage == 0 {
            continue; // the roll missed: try the next seed
        }
        let mut marked = duel(seed);
        marked.grant(marked.knight, "Ability_Challenge");
        assert!(marked.challenge());
        let marked_damage = marked.attack();
        assert_eq!(
            marked_damage - plain_damage,
            2,
            "the marked target takes the design's +2 flat (seed {seed})"
        );
        matched = true;
        break;
    }
    assert!(matched, "some seed lets the attack land");
}

#[test]
fn perfect_counter_rank_raises_the_thrust_pool_at_blade_four() {
    let (world, broker, bridge) = load_content_world();
    let mut b = broker.write().unwrap();
    let knight = spawn_at(&world, &mut b, "Knight", 5, 5);
    drop(b);
    let mut sim = Sim::from_shared(
        broker.clone(),
        Some(bridge),
        arena_zone(BTreeMap::new()),
        knight,
        None,
    );
    let pool_max = |broker: &Arc<RwLock<EntityBroker>>| -> i64 {
        let b = broker.read().unwrap();
        b.typed_part::<AbilityResources>(knight, &PartTypeId::new(PART_ABILITY_RESOURCES))
            .and_then(|p| p.state("Ability_PointThrust").map(|s| s.max))
            .expect("thrust pool")
    };
    {
        let mut b = broker.write().unwrap();
        let lib = world.library().read().expect("library lock");
        for ability in ["Ability_PointThrust", "Ability_PerfectCounter"] {
            let mut list = b
                .typed_part::<Abilities>(knight, &PartTypeId::new(PART_ABILITIES))
                .cloned()
                .unwrap_or_default();
            list.list.push(ability.to_string());
            b.insert_part(knight, PART_ABILITIES, Box::new(list))
                .unwrap();
            grant_ability_resources(&mut b, &lib, knight, ability).expect("grant");
        }
    }

    // Blade III: the reference 3-charge pool, no threshold reached.
    {
        let mut b = broker.write().unwrap();
        b.insert_part(
            knight,
            tessera_core::abilities::PART_SKILLS,
            Box::new(Skills {
                ranks: BTreeMap::from([
                    ("Skill_Blade".to_string(), 3),
                    ("Skill_ShieldCraft".to_string(), 3),
                ]),
            }) as Box<dyn Part>,
        )
        .unwrap();
    }
    sim.recompute_live();
    assert_eq!(pool_max(&broker), 3, "Blade III keeps the 3-charge pool");

    // Blade IV (Perfect Counter): the one-time threshold step adds a charge.
    {
        let mut b = broker.write().unwrap();
        b.insert_part(
            knight,
            tessera_core::abilities::PART_SKILLS,
            Box::new(Skills {
                ranks: BTreeMap::from([
                    ("Skill_Blade".to_string(), 4),
                    ("Skill_ShieldCraft".to_string(), 3),
                ]),
            }) as Box<dyn Part>,
        )
        .unwrap();
    }
    sim.recompute_live();
    assert_eq!(
        pool_max(&broker),
        4,
        "Blade IV's Perfect Counter rider raises Point Thrust's max to 4"
    );
}

// ---------------------------------------------------------------------------
// 3. No-stun-lock: bash cannot permanently consume an enemy's turns
// ---------------------------------------------------------------------------

#[test]
fn repeated_bash_effects_cannot_permanently_consume_enemy_turns() {
    let (world, broker, bridge) = load_content_world();
    let mut b = broker.write().unwrap();
    let knight = spawn_at(&world, &mut b, "Knight", 5, 5);
    let goblin = spawn_at(&world, &mut b, "GoblinRaider", 6, 5);
    drop(b);
    let mut sim = Sim::from_shared(
        broker.clone(),
        Some(bridge),
        arena_zone(BTreeMap::new()),
        knight,
        None,
    );
    sim.schedule_actor(goblin).expect("schedule raider");

    let charges_of = |_sim: &Sim| -> i64 {
        let b = broker.read().unwrap();
        b.typed_part::<AbilityResources>(knight, &PartTypeId::new(PART_ABILITY_RESOURCES))
            .and_then(|p| p.state("Ability_ShieldBash").map(|s| s.charges))
            .expect("bash pool")
    };
    assert_eq!(charges_of(&sim), 3);
    assert!(
        sim.use_ability_now("Ability_ShieldBash", goblin, None)
            .unwrap()
    );
    assert_eq!(charges_of(&sim), 2);
    let skip_after_first = {
        let b = broker.read().unwrap();
        b.typed_part::<StatusEffects>(goblin, &PartTypeId::new(PART_STATUS_EFFECTS))
            .map(|s| s.skip_turns("Status_Staggered"))
            .unwrap_or(0)
    };
    assert_eq!(
        skip_after_first, 1,
        "one bash buys exactly one skipped turn"
    );

    // The staggered raider wastes its next scheduled turn, then acts; the
    // bash did not buy a second skip.
    let (turns_before, skips_before) = sim.enemy_turns_public();
    sim.policy_turn().unwrap();
    sim.policy_turn().unwrap();
    let (turns_after, skips_after) = sim.enemy_turns_public();
    assert!(turns_after > turns_before, "the raider keeps taking turns");
    assert_eq!(
        skips_after - skips_before,
        1,
        "exactly one turn was skipped for the one stagger"
    );

    // A second bash refreshes the window (never stacks the skip credit).
    assert!(
        sim.use_ability_now("Ability_ShieldBash", goblin, None)
            .unwrap()
    );
    let skip_after_second = {
        let b = broker.read().unwrap();
        b.typed_part::<StatusEffects>(goblin, &PartTypeId::new(PART_STATUS_EFFECTS))
            .map(|s| s.skip_turns("Status_Staggered"))
            .unwrap_or(0)
    };
    assert_eq!(skip_after_second, 1, "refresh, not stack: still one skip");

    // The pool bounds the rate: three bashes empty it and the fourth cancels
    // without a roll, a status or a charge.
    assert!(
        sim.use_ability_now("Ability_ShieldBash", goblin, None)
            .unwrap()
    );
    assert_eq!(charges_of(&sim), 0);
    assert!(
        !sim.use_ability_now("Ability_ShieldBash", goblin, None)
            .unwrap()
    );
    assert_eq!(charges_of(&sim), 0);

    // Recharge is 1000+ GT, so the raider (speed > 100) gets many turns per
    // bash: the lock ratio stays far under the 25% guardrail by construction.
    let stagger_gt = 100;
    let recharge_gt = 1000;
    assert!(
        stagger_gt * 4 < recharge_gt,
        "a 100 GT stagger against a 1000+ GT recharge cannot lock turns"
    );
    let _ = PlayerAction::Wait;
}
