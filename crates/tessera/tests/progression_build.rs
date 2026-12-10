//! The level-5 build path: experience crossings fund the budget, the teacher
//! stub sells ranks II and III at the class-discounted price, the tier cap
//! stops the ladder, and an overdraft is refused with no state written.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use tessera::mods::{Overlay, apply_mod_patches, discover_sources};
use tessera::scripting::ScriptBridge;
use tessera::sim::Sim;
use tessera_core::abilities::{PART_SKILLS, Skills};
use tessera_core::ecs::{EntityBroker, PartTypeId};
use tessera_core::events::{PART_HEALTH, PART_POSITION, Point, Position, XpSource};
use tessera_core::progression::{PART_PROGRESSION, Progression};
use tessera_core::stats::{Level, PART_LEVEL};
use tessera_core::tiles::TileRegistry;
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
        .register_part::<tessera_core::events::Health>(PART_HEALTH)
        .expect("register Health");
}

fn load_real_content(
    mods_root: &Path,
) -> (
    Arc<World>,
    TileRegistry,
    Arc<RwLock<EntityBroker>>,
    ScriptBridge,
) {
    let sources = discover_sources(mods_root).expect("discover mods");
    let registry = tessera_mods::ModRegistry::build(sources).expect("mod registry");
    let base_vfs = DirVfs::new(PathBuf::from(BASE));
    let overlay = Overlay::new(Box::new(base_vfs), &registry);

    let tiles = TileRegistry::load(&overlay).expect("load tiles");
    let broker = Arc::new(RwLock::new(EntityBroker::new()));
    let bridge = ScriptBridge::new(broker.clone());

    let mut world = World::new();
    register_parts(&mut world);
    for path in overlay.list("scripts").unwrap_or_default() {
        if path.ends_with(".luau") {
            let source = overlay.read_to_string(&path).expect("read script");
            bridge
                .load(&path, &path, &source)
                .unwrap_or_else(|e| panic!("loading script {path}: {e}"));
        }
    }
    bridge.sync_schemas(&mut world).expect("sync schemas");
    world.load(&overlay).expect("load blueprints");
    apply_mod_patches(&world, &registry).expect("apply patches");
    let world = Arc::new(world);
    bridge.set_world(world.clone());
    (world, tiles, broker, bridge)
}

fn spawn_at(world: &World, broker: &mut EntityBroker, bp: &str, x: i32, y: i32) -> hecs::Entity {
    let e = world.spawn_blueprint(bp, broker).expect("spawn blueprint");
    broker
        .insert_part(
            e,
            PART_POSITION,
            Box::new(Position::from_point(Point::new(x, y))),
        )
        .expect("set position");
    e
}

fn demo_zone() -> Zone {
    let mut cells = vec!["terrain.floor".to_string(); 12 * 12];
    for y in 0..12 {
        for x in 0..12 {
            if x == 0 || y == 0 || x == 11 || y == 11 {
                cells[y * 12 + x] = "terrain.wall".to_string();
            }
        }
    }
    Zone::from_cells("arena", 12, 12, Point::new(1, 1), cells)
}

struct Fixture {
    world: Arc<World>,
    sim: Sim,
}

fn fixture() -> Fixture {
    let (world, _tiles, broker, bridge) = load_real_content(Path::new(MODS));
    let mut b = broker.write().unwrap_or_else(|p| p.into_inner());
    let player = spawn_at(&world, &mut b, "Player", 2, 2);
    drop(b);
    let sim = Sim::from_shared(broker.clone(), Some(bridge), demo_zone(), player, None);
    Fixture { world, sim }
}

fn progression(sim: &Sim, entity: hecs::Entity) -> Progression {
    let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<Progression>(entity, &PartTypeId::new(PART_PROGRESSION))
        .cloned()
        .expect("progression part")
}

fn level(sim: &Sim, entity: hecs::Entity) -> i64 {
    let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<Level>(entity, &PartTypeId::new(PART_LEVEL))
        .map(|l| l.level)
        .expect("level part")
}

fn rank(sim: &Sim, entity: hecs::Entity, skill: &str) -> i64 {
    let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<Skills>(entity, &PartTypeId::new(PART_SKILLS))
        .map(|s| s.rank(skill))
        .unwrap_or(0)
}

/// The roadmap acceptance: create a Knight, reach level 5, learn ranks II and
/// III through the teacher stub, and verify the deterministic budget totals.
#[test]
fn level_five_knight_trains_ranks_two_and_three_to_the_budget() {
    let mut f = fixture();
    let created = f
        .sim
        .create_character(&f.world, "Knight", "Race_Human", Some("might"))
        .expect("create");
    let player = created.entity;

    f.sim
        .award_xp(player, 1000, XpSource::Console)
        .expect("experience dispatch");
    assert_eq!(level(&f.sim, player), 5, "1000 experience reaches level 5");
    let prog = progression(&f.sim, player);
    assert_eq!(prog.xp, 0, "level 5 costs exactly 1000");
    assert_eq!(prog.skill_points, 16, "8 starting plus 2 per level");
    assert_eq!(prog.attr_points, 5, "one per level plus the level-4 extra");
    let broker = f.sim.broker().read().unwrap_or_else(|p| p.into_inner());
    let max_hp = broker
        .typed_part::<tessera_core::effects::Derived>(
            player,
            &PartTypeId::new(tessera_core::effects::PART_DERIVED),
        )
        .and_then(|d| d.values.get("max_hp").copied())
        .expect("derived cache");
    assert_eq!(max_hp, 64, "the level terms recompute the health pool at 5");
    drop(broker);

    // Blade II then III: the class discount makes the net prices 1 and 2.
    let blade_two = f
        .sim
        .train_rank(&f.world, "Teacher_MasterBlade", "Skill_Blade")
        .expect("Blade II");
    assert_eq!((blade_two.rank, blade_two.cost), (2, 1));
    let blade_three = f
        .sim
        .train_rank(&f.world, "Teacher_MasterBlade", "Skill_Blade")
        .expect("Blade III");
    assert_eq!((blade_three.rank, blade_three.cost), (3, 2));
    assert!(
        blade_three
            .granted
            .iter()
            .any(|a| a == "Ability_SweepingCut"),
        "rank III grants the sweeping cut, got {:?}",
        blade_three.granted
    );

    for (skill, teacher) in [
        ("Skill_ShieldCraft", "Teacher_MasterShieldCraft"),
        ("Skill_Bulwark", "Teacher_MasterBulwark"),
        ("Skill_Chivalry", "Teacher_MasterChivalry"),
    ] {
        for expected in 2..=3 {
            let out = f
                .sim
                .train_rank(&f.world, teacher, skill)
                .expect("teacher purchase");
            assert_eq!(out.rank, expected, "{skill} rank {expected}");
        }
    }

    let prog = progression(&f.sim, player);
    assert_eq!(prog.skill_points, 4, "16 available less 12 spent");
    let table = f.sim.progression_text(&f.world).expect("budget table");
    assert!(
        table.contains("skill points 4"),
        "the budget table shows the remaining points: {table}"
    );
    for skill in [
        "Skill_Blade",
        "Skill_ShieldCraft",
        "Skill_Bulwark",
        "Skill_Chivalry",
    ] {
        assert_eq!(rank(&f.sim, player, skill), 3, "{skill} reaches rank III");
    }
}

/// The master-tier cap stops the ladder at rank IV, and an overdraft is
/// refused with the balance intact.
#[test]
fn teacher_cap_and_overdraft_refuse_without_writing() {
    let mut f = fixture();
    let created = f
        .sim
        .create_character(&f.world, "Knight", "Race_Human", Some("might"))
        .expect("create");
    let player = created.entity;
    f.sim
        .award_xp(player, 1000, XpSource::Console)
        .expect("experience dispatch");

    // Reach the master cap (IV) on Blade: 1 + 2 + 4 = 7 of the 16 points.
    for _ in 0..3 {
        f.sim
            .train_rank(&f.world, "Teacher_MasterBlade", "Skill_Blade")
            .expect("Blade up to the cap");
    }
    assert_eq!(rank(&f.sim, player, "Skill_Blade"), 4);
    let before = progression(&f.sim, player).skill_points;
    let capped = f
        .sim
        .train_rank(&f.world, "Teacher_MasterBlade", "Skill_Blade")
        .expect_err("the master stops at rank IV");
    assert!(
        capped.contains("rank 4"),
        "the refusal names the cap: {capped}"
    );
    assert_eq!(progression(&f.sim, player).skill_points, before);
    assert_eq!(rank(&f.sim, player, "Skill_Blade"), 4);

    // Drain the budget on a second skill until it cannot pay the next rank.
    // Shield Craft II..IV costs 1 + 2 + 4 = 7; the budget holds 9 after Blade.
    for _ in 0..3 {
        f.sim
            .train_rank(&f.world, "Teacher_MasterShieldCraft", "Skill_ShieldCraft")
            .expect("Shield Craft up to the cap");
    }
    assert_eq!(progression(&f.sim, player).skill_points, 2);
    // Chivalry II costs 1 and III costs 2: 2 left cannot pay III (cost 2)... it
    // can, so buy II first and check the exact boundary instead.
    let two = f
        .sim
        .train_rank(&f.world, "Teacher_MasterChivalry", "Skill_Chivalry")
        .expect("Chivalry II");
    assert_eq!(two.cost, 1);
    assert_eq!(two.remaining, 1);
    let refused = f
        .sim
        .train_rank(&f.world, "Teacher_MasterChivalry", "Skill_Chivalry")
        .expect_err("rank III costs 2 with 1 point left");
    assert!(
        refused.contains("exceeds"),
        "the refusal names the overdraft: {refused}"
    );
    assert_eq!(rank(&f.sim, player, "Skill_Chivalry"), 2);
    assert_eq!(progression(&f.sim, player).skill_points, 1);
}

/// A teacher that does not offer the skill refuses, and the teacher may also be
/// named by its live entity id.
#[test]
fn teacher_offering_is_checked_and_live_ids_resolve() {
    let mut f = fixture();
    let created = f
        .sim
        .create_character(&f.world, "Knight", "Race_Human", Some("might"))
        .expect("create");
    let player = created.entity;

    let refused = f
        .sim
        .train_rank(&f.world, "Teacher_MasterBlade", "Skill_ShieldCraft")
        .expect_err("the blade master offers only Blade");
    assert!(
        refused.contains("does not teach"),
        "the refusal names the teacher: {refused}"
    );

    let teacher = f
        .sim
        .spawn_blueprint_console(&f.world, "Teacher_MasterBlade", Some((4, 4)))
        .expect("spawn the stub teacher");
    let id = tessera::scripting::entity_to_id(teacher);
    let out = f
        .sim
        .train_rank(&f.world, &id.to_string(), "Skill_Blade")
        .expect("train through the live teacher entity");
    assert_eq!(out.rank, 2);
    assert_eq!(rank(&f.sim, player, "Skill_Blade"), 2);
}
