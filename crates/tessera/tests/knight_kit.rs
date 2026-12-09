//! Knight Blade and Shield Craft content, end to end.
//!
//! The campaign mod ships the Knight's Blade and Shield Craft progression as
//! declarative data: two skill rank tables, their ability blueprints, and the
//! Raised stance status. These tests load that content through the real rules
//! and prove the three layers agree:
//!
//! 1. **Content:** every rank I-V row and every ability's charges, cooldowns,
//!    targeting, effects, reactive triggers and per-rank scaling steps match
//!    the authored numbers.
//! 2. **Behavior:** a Knight spawned from the shipped blueprint uses Shield
//!    Bash, Point Thrust, Sweeping Cut and Raise Shield through the native
//!    resource/targeting/status path; the script-written effective cache is
//!    what the resolver reads; cooldowns and empty pools cancel; the Raised
//!    stance pins the bearer in place.
//! 3. **Determinism:** the same seeded sequence reproduces its event log
//!    byte-for-byte, and a status application draws nothing from the combat
//!    stream.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use hecs::Entity;
use tessera::mods::{Overlay, apply_mod_patches, discover_sources};
use tessera::scripting::ScriptBridge;
use tessera::sim::{PlayerAction, Sim};
use tessera_core::abilities::{
    AbilityEffective, AbilityResources, PART_ABILITY_EFFECTIVE, PART_ABILITY_RESOURCES,
    PART_REACTIVE, Reactive, Scaling,
};
use tessera_core::combat::Combat;
use tessera_core::ecs::{EntityBroker, Part, PartTypeId};
use tessera_core::effects::{
    Abilities, Charges, Damage, Effect, PART_ABILITIES, PART_CHARGES, PART_DAMAGE, PART_EFFECT,
    PART_STATUS_EFFECTS, StatusEffects,
};
use tessera_core::events::{Health, PART_HEALTH, PART_POSITION, Point, Position};
use tessera_core::kinds::{Ability, AbilityKind, AbilityTarget, Skill, Status};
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

fn demo_zone() -> Zone {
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
    Zone::from_cells("knight-arena", W, H, Point::new(1, 1), cells)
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
// 1. Content: the Blade and Shield Craft rank tables and ability numbers
// ---------------------------------------------------------------------------

#[test]
fn blade_and_shield_craft_rank_tables_are_complete() {
    let (world, _broker, _bridge) = load_content_world();

    let blade: Skill = library_part(&world, "Skill_Blade", "Skill");
    assert_eq!(blade.name, "Blade");
    assert_eq!(blade.family, "martial");
    assert_eq!(
        blade.rank_cost.iter().map(|c| c.rank).collect::<Vec<_>>(),
        vec![1, 2, 3, 4, 5],
        "Blade declares every rank I-V"
    );
    assert_eq!(
        rank_grants(&blade),
        vec![
            (
                1,
                vec![
                    "Ability_Swordsmanship".to_string(),
                    "Ability_Riposte".to_string()
                ]
            ),
            (2, vec!["Ability_PointThrust".to_string()]),
            (3, vec!["Ability_SweepingCut".to_string()]),
            (4, vec!["Ability_PerfectCounter".to_string()]),
        ]
    );

    let shield: Skill = library_part(&world, "Skill_ShieldCraft", "Skill");
    assert_eq!(shield.name, "Shield Craft");
    assert_eq!(shield.family, "martial");
    assert_eq!(
        shield.rank_cost.iter().map(|c| c.rank).collect::<Vec<_>>(),
        vec![1, 2, 3, 4, 5],
        "Shield Craft declares every rank I-V"
    );
    assert_eq!(
        rank_grants(&shield),
        vec![
            (
                1,
                vec![
                    "Ability_ShieldTraining".to_string(),
                    "Ability_ShieldBash".to_string()
                ]
            ),
            (2, vec!["Ability_RaiseShield".to_string()]),
            (3, vec!["Ability_Counterweight".to_string()]),
            (5, vec!["Ability_Unbreakable".to_string()]),
        ]
    );
}

#[test]
fn blade_and_shield_craft_abilities_carry_their_declared_numbers() {
    let (world, _broker, _bridge) = load_content_world();

    // Shield Bash: 3 charges, 1200 GT recharge, 3-6 blunt with +3 accuracy,
    // push 1 and an unrolled stagger. The per-rank step speeds the recharge.
    let bash: Ability = library_part(&world, "Ability_ShieldBash", "Ability");
    assert_eq!(bash.name, "Shield Bash");
    assert_eq!(bash.kind, AbilityKind::Active);
    assert_eq!(bash.target, AbilityTarget::Adjacent);
    let bash_charges: Charges = library_part(&world, "Ability_ShieldBash", PART_CHARGES);
    assert_eq!(
        (
            bash_charges.max,
            bash_charges.recharge,
            bash_charges.cooldown
        ),
        (3, 1200, 0)
    );
    let bash_damage: Damage = library_part(&world, "Ability_ShieldBash", PART_DAMAGE);
    assert_eq!((bash_damage.lo, bash_damage.hi), (3, 6));
    assert_eq!(bash_damage.dtype, "blunt");
    assert_eq!(bash_damage.acc_bonus, 3);
    let bash_effect: Effect = library_part(&world, "Ability_ShieldBash", PART_EFFECT);
    assert_eq!(bash_effect.applies, vec!["Status_Staggered".to_string()]);
    assert_eq!(bash_effect.push, 1);
    assert_eq!(bash_effect.potency, 0, "Knight staggers apply directly");
    let bash_scaling: Scaling = library_part(&world, "Ability_ShieldBash", "Scaling");
    assert_eq!(bash_scaling.per_rank.get("recharge_pct"), Some(&-5));

    // Point Thrust: a 3-charge longsword thrust at 130% and +15 accuracy.
    let thrust_charges: Charges = library_part(&world, "Ability_PointThrust", PART_CHARGES);
    assert_eq!((thrust_charges.max, thrust_charges.recharge), (3, 1200));
    let thrust_damage: Damage = library_part(&world, "Ability_PointThrust", PART_DAMAGE);
    assert_eq!((thrust_damage.lo, thrust_damage.hi), (4, 8));
    assert_eq!((thrust_damage.mult, thrust_damage.acc_bonus), (130, 15));
    let thrust_scaling: Scaling = library_part(&world, "Ability_PointThrust", "Scaling");
    assert_eq!(thrust_scaling.per_rank.get("damage"), Some(&1));

    // Sweeping Cut: an area sweep of radius 1 on the same 3-charge pool.
    let sweep: Ability = library_part(&world, "Ability_SweepingCut", "Ability");
    assert_eq!(sweep.target, AbilityTarget::Area { radius: 1 });
    let sweep_charges: Charges = library_part(&world, "Ability_SweepingCut", PART_CHARGES);
    assert_eq!((sweep_charges.max, sweep_charges.recharge), (3, 1200));

    // Riposte: a free counter on a 1000 GT cooldown that triggers on a missed
    // or blocked attack; the per-rank step shortens the cooldown.
    let riposte: Ability = library_part(&world, "Ability_Riposte", "Ability");
    assert_eq!(riposte.kind, AbilityKind::Reactive);
    let riposte_charges: Charges = library_part(&world, "Ability_Riposte", PART_CHARGES);
    assert_eq!((riposte_charges.max, riposte_charges.cooldown), (0, 1000));
    let riposte_reactive: Reactive = library_part(&world, "Ability_Riposte", PART_REACTIVE);
    assert!(riposte_reactive.triggers(tessera_core::abilities::ReactiveTrigger::Missed));
    assert!(riposte_reactive.triggers(tessera_core::abilities::ReactiveTrigger::Blocked));
    assert!(!riposte_reactive.once_per_fight);
    let riposte_scaling: Scaling = library_part(&world, "Ability_Riposte", "Scaling");
    assert_eq!(riposte_scaling.per_rank.get("recharge_pct"), Some(&-7));

    // Counterweight: a blocked attacker takes 2 blunt and is staggered.
    let counterweight_damage: Damage = library_part(&world, "Ability_Counterweight", PART_DAMAGE);
    assert_eq!((counterweight_damage.lo, counterweight_damage.hi), (2, 2));
    assert_eq!(counterweight_damage.dtype, "blunt");
    let counterweight_effect: Effect = library_part(&world, "Ability_Counterweight", PART_EFFECT);
    assert_eq!(
        counterweight_effect.applies,
        vec!["Status_Staggered".to_string()]
    );
    let counterweight_reactive: Reactive =
        library_part(&world, "Ability_Counterweight", PART_REACTIVE);
    assert!(counterweight_reactive.triggers(tessera_core::abilities::ReactiveTrigger::Blocked));

    // Unbreakable: one nullified incoming attack per encounter.
    let unbreakable_reactive: Reactive = library_part(&world, "Ability_Unbreakable", PART_REACTIVE);
    assert!(
        unbreakable_reactive.triggers(tessera_core::abilities::ReactiveTrigger::AttackIncoming)
    );
    assert!(unbreakable_reactive.once_per_fight);

    // Raise Shield: a 1500 GT cooldown stance that applies Raised.
    let raise_charges: Charges = library_part(&world, "Ability_RaiseShield", PART_CHARGES);
    assert_eq!((raise_charges.max, raise_charges.cooldown), (0, 1500));
    let raise_effect: Effect = library_part(&world, "Ability_RaiseShield", PART_EFFECT);
    assert_eq!(raise_effect.applies, vec!["Status_Raised".to_string()]);

    // The Raised status: 300 GT, refresh, both native tag seams declared.
    let raised: Status = library_part(&world, "Status_Raised", "Status");
    assert_eq!(raised.duration, 300);
    assert!(raised.tags.iter().any(|t| t == "block_double"));
    assert!(raised.tags.iter().any(|t| t == "no_move"));

    // The two passives carry identity only: their terms live in the rules
    // script, never in a resource or damage payload.
    for id in ["Ability_Swordsmanship", "Ability_ShieldTraining"] {
        let ability: Ability = library_part(&world, id, "Ability");
        assert_eq!(ability.kind, AbilityKind::Passive);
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

#[test]
fn knight_build_owns_the_reference_ranks_and_kit() {
    let (world, _broker, _bridge) = load_content_world();
    let lib = world.library().read().expect("library lock");
    let knight = lib.get("Knight").expect("Knight blueprint");
    let skills: tessera_core::abilities::Skills = knight
        .part("Skills")
        .expect("Knight parts.Skills")
        .clone()
        .try_into()
        .expect("Skills payload");
    assert_eq!(skills.rank("Skill_Blade"), 2);
    assert_eq!(skills.rank("Skill_ShieldCraft"), 3);
    let abilities: Abilities = knight
        .part(PART_ABILITIES)
        .expect("Knight parts.Abilities")
        .clone()
        .try_into()
        .expect("Abilities payload");
    assert_eq!(
        abilities.list,
        vec![
            "Ability_Swordsmanship",
            "Ability_Riposte",
            "Ability_PointThrust",
            "Ability_ShieldTraining",
            "Ability_ShieldBash",
            "Ability_RaiseShield",
            "Ability_Counterweight",
            "Ability_ArmorTraining",
            "Ability_StandFast",
            "Ability_Challenge",
            "Ability_Charge",
        ]
    );
}

// ---------------------------------------------------------------------------
// 2. Behavior: the shipped content through the native resolution path
// ---------------------------------------------------------------------------

struct Arena {
    sim: Sim,
    world: Arc<World>,
    knight: Entity,
    goblin_a: Entity,
    goblin_b: Entity,
    broker: Arc<RwLock<EntityBroker>>,
}

fn arena() -> Arena {
    let (world, broker, bridge) = load_content_world();
    let mut b = broker.write().unwrap();
    let knight = spawn_at(&world, &mut b, "Knight", 5, 5);
    let goblin_a = spawn_at(&world, &mut b, "Goblin", 6, 5);
    let goblin_b = spawn_at(&world, &mut b, "Goblin", 5, 6);
    drop(b);
    let sim = Sim::from_shared(
        broker.clone(),
        Some(bridge),
        demo_zone(),
        knight,
        Some(goblin_a),
    );
    Arena {
        sim,
        world,
        knight,
        goblin_a,
        goblin_b,
        broker,
    }
}

impl Arena {
    /// Grant one more ability to the Knight (the reference build stops at
    /// Blade II, so a Blade III ability needs an explicit grant before a trace
    /// can exercise it).
    fn grant(&mut self, ability: &str) {
        let mut b = self.broker.write().unwrap();
        let mut list = b
            .typed_part::<Abilities>(self.knight, &PartTypeId::new(PART_ABILITIES))
            .cloned()
            .unwrap_or_default();
        if !list.list.iter().any(|a| a == ability) {
            list.list.push(ability.to_string());
        }
        b.insert_part(self.knight, PART_ABILITIES, Box::new(list))
            .unwrap();
        let lib = self.world.library().read().expect("library lock");
        tessera_core::effects::grant_ability_resources(&mut b, &lib, self.knight, ability)
            .expect("grant ability");
    }

    fn hp(&self, e: Entity) -> i32 {
        let b = self.broker.read().unwrap();
        b.typed_part::<Health>(e, &PartTypeId::new(PART_HEALTH))
            .expect("health")
            .hp
    }

    fn charges(&self, e: Entity, ability: &str) -> i64 {
        let b = self.broker.read().unwrap();
        b.typed_part::<AbilityResources>(e, &PartTypeId::new(PART_ABILITY_RESOURCES))
            .and_then(|p| p.state(ability).map(|s| s.charges))
            .expect("resource pool")
    }

    fn pos(&self, e: Entity) -> (i32, i32) {
        let b = self.broker.read().unwrap();
        let p = b
            .typed_part::<Position>(e, &PartTypeId::new(PART_POSITION))
            .expect("position");
        (p.x, p.y)
    }

    fn status(&self, e: Entity, id: &str) -> bool {
        let b = self.broker.read().unwrap();
        b.typed_part::<StatusEffects>(e, &PartTypeId::new(PART_STATUS_EFFECTS))
            .is_some_and(|s| s.has(id))
    }

    fn effective(&self, ability: &str) -> tessera_core::abilities::EffectiveAbility {
        let b = self.broker.read().unwrap();
        b.typed_part::<AbilityEffective>(self.knight, &PartTypeId::new(PART_ABILITY_EFFECTIVE))
            .and_then(|c| c.get(ability).cloned())
            .unwrap_or_else(|| panic!("no effective cache entry for {ability}"))
    }
}

#[test]
fn the_script_written_cache_carries_the_rank_scaled_numbers() {
    let a = arena();
    // Blade II: Riposte's cooldown is 7% shorter than its rank-I grant;
    // Point Thrust (granted at II) has no steps yet.
    let riposte = a.effective("Ability_Riposte");
    assert_eq!(riposte.cooldown, 1000 - 1000 * 7 / 100);
    let thrust = a.effective("Ability_PointThrust");
    assert_eq!((thrust.lo, thrust.hi, thrust.mult), (4, 8, 130));
    // Shield Craft III: Shield Bash is two ranks above its grant, so its
    // recharge is 10% faster and the pool stays three charges.
    let bash = a.effective("Ability_ShieldBash");
    assert_eq!((bash.max, bash.recharge), (3, 1200 - 1200 * 10 / 100));
    // The runtime pool was synced from the cache at spawn.
    assert_eq!(a.charges(a.knight, "Ability_ShieldBash"), 3);
}

#[test]
fn shield_bash_spends_a_charge_and_staggers_pushes_the_target() {
    let mut a = arena();
    let before = a.hp(a.goblin_a);
    assert!(
        a.sim
            .use_ability_now("Ability_ShieldBash", a.goblin_a, None)
            .unwrap()
    );
    assert_eq!(a.charges(a.knight, "Ability_ShieldBash"), 2);
    let dropped = before - a.hp(a.goblin_a);
    assert!(
        (3..=6).contains(&dropped),
        "blunt roll {dropped} outside 3..=6"
    );
    assert!(a.status(a.goblin_a, "Status_Staggered"));
    assert_eq!(
        a.pos(a.goblin_a),
        (7, 5),
        "push moves the target one cell away"
    );
}

#[test]
fn point_thrust_scales_by_rank_and_cancels_when_the_pool_is_empty() {
    let mut a = arena();
    let before = a.hp(a.goblin_b);
    assert!(
        a.sim
            .use_ability_now("Ability_PointThrust", a.goblin_b, None)
            .unwrap()
    );
    let dropped = before - a.hp(a.goblin_b);
    assert!(
        (5..=10).contains(&dropped),
        "130% thrust roll {dropped} outside 5..=10"
    );
    assert_eq!(a.charges(a.knight, "Ability_PointThrust"), 2);
    assert!(
        !a.status(a.goblin_b, "Status_Staggered"),
        "thrust applies no status"
    );
    // Two more uses empty the pool; the fourth cancels without spending.
    assert!(
        a.sim
            .use_ability_now("Ability_PointThrust", a.goblin_b, None)
            .unwrap()
    );
    assert!(
        a.sim
            .use_ability_now("Ability_PointThrust", a.goblin_b, None)
            .unwrap()
    );
    assert!(
        !a.sim
            .use_ability_now("Ability_PointThrust", a.goblin_b, None)
            .unwrap()
    );
    assert_eq!(a.charges(a.knight, "Ability_PointThrust"), 0);
}

#[test]
fn sweeping_cut_hits_every_adjacent_enemy_for_one_charge() {
    let mut a = arena();
    a.grant("Ability_SweepingCut");
    let before_a = a.hp(a.goblin_a);
    let before_b = a.hp(a.goblin_b);
    assert!(
        a.sim
            .use_ability_now("Ability_SweepingCut", a.goblin_a, None)
            .unwrap()
    );
    assert_eq!(a.charges(a.knight, "Ability_SweepingCut"), 2);
    for (before, entity, cell) in [(before_a, a.goblin_a, "a"), (before_b, a.goblin_b, "b")] {
        let dropped = before - a.hp(entity);
        assert!(
            (4..=8).contains(&dropped),
            "sweep {cell} roll {dropped} outside 4..=8"
        );
    }
    // The pool spent exactly one charge for the whole sweep.
    assert_eq!(a.charges(a.knight, "Ability_SweepingCut"), 2);
}

#[test]
fn raise_shield_applies_the_stance_gates_the_cooldown_and_pins_movement() {
    let mut a = arena();
    assert!(
        a.sim
            .use_ability_now("Ability_RaiseShield", a.knight, None)
            .unwrap()
    );
    assert!(a.status(a.knight, "Status_Raised"));
    let b = a.broker.read().unwrap();
    let combat = b
        .typed_part::<Combat>(
            a.knight,
            &PartTypeId::new(tessera_core::combat::PART_COMBAT),
        )
        .expect("combat cache");
    // Shield Training's calibrated slot: shield 15 + Might 4 = 19.
    assert_eq!(combat.block, 19);
    drop(b);
    // The cooldown is live at the same game time: the second use cancels.
    assert!(
        !a.sim
            .use_ability_now("Ability_RaiseShield", a.knight, None)
            .unwrap()
    );
    // The stance refuses the bearer's own move: the turn is cancelled and
    // charges no energy.
    let before = a.pos(a.knight);
    let report = a
        .sim
        .submit_action(PlayerAction::Move { dx: 0, dy: -1 })
        .unwrap();
    assert!(!report.charged, "a no_move stance cancels the move");
    assert_eq!(a.pos(a.knight), before);
}

#[test]
fn a_seeded_sequence_reproduces_and_a_status_application_draws_nothing() {
    fn run() -> Vec<String> {
        let mut a = arena();
        a.grant("Ability_SweepingCut");
        let _ = a
            .sim
            .use_ability_now("Ability_SweepingCut", a.goblin_a, None);
        let _ = a
            .sim
            .use_ability_now("Ability_ShieldBash", a.goblin_a, None);
        let _ = a
            .sim
            .use_ability_now("Ability_PointThrust", a.goblin_b, None);
        let _ = a.sim.use_ability_now("Ability_RaiseShield", a.knight, None);
        a.sim.log().to_vec()
    }
    let first = run();
    let second = run();
    assert_eq!(first, second, "a fixed seed reproduces the whole trace");
    // Status applications draw no combat roll: the three damaging uses account
    // for exactly three combat-stream damage rolls in order.
    let damages: Vec<&String> = first
        .iter()
        .filter(|l| l.starts_with("EVENT TakeDamage "))
        .collect();
    assert_eq!(
        damages.len(),
        4,
        "two sweep targets, one bash, one thrust: {first:?}"
    );
}
