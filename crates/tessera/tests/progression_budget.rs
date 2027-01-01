//! Deterministic budget totals and the catalog boundary.
//!
//! The acceptance build end-to-end through the public creation/experience/
//! purchase flow: a Human Knight reaches level 5 with 1000 experience, the
//! level-up schedule funds the budget, and four class skills trained to rank
//! III spend exactly the designed totals (16 available, 12 spent, 4 left).
//! The catalog totals are computed from the shipped skill data (19 undiscounted
//! per ladder, 15 for a class skill), and the boundary pins the shipped skill
//! count.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use tessera::mods::{Overlay, apply_mod_patches, discover_sources};
use tessera::scripting::ScriptBridge;
use tessera::sim::Sim;
use tessera_core::abilities::{PART_SKILLS, Skills};
use tessera_core::ecs::{EntityBroker, PartTypeId};
use tessera_core::events::{PART_HEALTH, PART_POSITION, Point, Position, XpSource};
use tessera_core::progression::{
    PART_PROGRESSION, Progression, blueprint_class, blueprint_skill, price_for_rank, rank_cost,
};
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

fn load_real_content(mods_root: &Path) -> (Arc<World>, Arc<RwLock<EntityBroker>>, ScriptBridge) {
    let sources = discover_sources(mods_root).expect("discover mods");
    let registry = tessera_mods::ModRegistry::build(sources).expect("mod registry");
    let base_vfs = DirVfs::new(PathBuf::from(BASE));
    let overlay = Overlay::new(Box::new(base_vfs), &registry);

    let _tiles = TileRegistry::load(&overlay).expect("load tiles");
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
    (world, broker, bridge)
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
    Zone::from_cells("budget", 12, 12, Point::new(1, 1), cells)
}

struct Fixture {
    world: Arc<World>,
    sim: Sim,
}

fn fixture() -> Fixture {
    let (world, broker, bridge) = load_real_content(Path::new(MODS));
    let mut b = broker.write().unwrap_or_else(|p| p.into_inner());
    let player = world
        .spawn_blueprint("Player", &mut b)
        .expect("spawn player");
    b.insert_part(
        player,
        PART_POSITION,
        Box::new(Position::from_point(Point::new(2, 2))),
    )
    .expect("set position");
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

fn max_hp(sim: &Sim, entity: hecs::Entity) -> i64 {
    let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<tessera_core::effects::Derived>(
            entity,
            &PartTypeId::new(tessera_core::effects::PART_DERIVED),
        )
        .and_then(|d| d.values.get("max_hp").copied())
        .expect("derived cache")
}

/// The acceptance row: create a Human Knight, reach level 5 with exactly 1000
/// experience, and train the four class skills to rank III through the teacher
/// stub. The budget totals are the designed deterministic assertion.
#[test]
fn acceptance_budget_totals_are_deterministic() {
    let mut f = fixture();
    let created = f
        .sim
        .create_character(&f.world, "Knight", "Race_Human", Some("might"))
        .expect("create");
    let player = created.entity;
    assert_eq!(created.skill_points, 8, "6 + Human 2");
    assert_eq!(created.abilities.len(), 7, "the rank-I kit");

    f.sim
        .award_xp(player, 1000, XpSource::Console)
        .expect("experience");
    assert_eq!(level(&f.sim, player), 5);
    let prog = progression(&f.sim, player);
    assert_eq!(prog.xp, 0, "level 5 costs exactly 1000");
    assert_eq!(prog.skill_points, 16, "8 starting plus 2 per level");
    assert_eq!(prog.attr_points, 5, "one per level plus the level-4 extra");
    assert_eq!(prog.study_tenths, 4, "one tenth per level");
    assert_eq!(
        max_hp(&f.sim, player),
        64,
        "the level terms recompute health"
    );

    let mut spent = 0;
    for skill in [
        "Skill_Blade",
        "Skill_ShieldCraft",
        "Skill_Bulwark",
        "Skill_Chivalry",
    ] {
        for expected in 2..=3 {
            let out = f
                .sim
                .train_rank(&f.world, "Teacher_MasterBlade", skill)
                .expect("teacher purchase");
            assert_eq!(out.rank, expected);
            spent += out.cost;
        }
        assert_eq!(rank(&f.sim, player, skill), 3, "{skill} reaches rank III");
    }
    assert_eq!(
        spent, 12,
        "four rank-II/III ladders at the discounted price"
    );
    let prog = progression(&f.sim, player);
    assert_eq!(prog.skill_points, 4, "16 available less 12 spent");
    let table = f.sim.progression_text(&f.world).expect("budget table");
    assert!(table.contains("skill points 4"), "{table}");
}

/// The catalog totals are computed from the shipped skill data, never a hidden
/// constant: each ladder costs 19 undiscounted, and 15 for a skill the build's
/// class actually covers.
#[test]
fn catalog_totals_come_from_the_shipped_skill_data() {
    let f = fixture();
    let lib = f.world.library();
    let lib = lib.read().unwrap_or_else(|p| p.into_inner());
    let tuning = tessera_core::progression::ProgressionTuning::default();
    let class = blueprint_class(&lib, "Knight").expect("the Knight class preset");

    let mut skill_ids: Vec<String> = Vec::new();
    for id in lib.ids() {
        if let Some(skill) = blueprint_skill(&lib, id) {
            // The abstract `Skill` base declares no ladder; only concrete
            // skills carry the rank cost table.
            if skill.rank_cost.is_empty() {
                continue;
            }
            skill_ids.push(id.to_string());
            let undiscounted: i64 = (1..=5).filter_map(|r| rank_cost(&skill, r)).sum();
            assert_eq!(undiscounted, 19, "{id} ladder is 1+2+3+5+8");
            let discounted: i64 = (1..=5)
                .filter_map(|r| price_for_rank(&skill, Some(&class), &tuning, id, r))
                .sum();
            let expected = if class.discount_for(id) > 0 { 15 } else { 19 };
            assert_eq!(
                discounted, expected,
                "{id}: the class discount applies only to the class's own line"
            );
        }
    }
    assert_eq!(
        skill_ids.len(),
        8,
        "the shipped campaign skills (martial and divine): {skill_ids:?}"
    );
}
