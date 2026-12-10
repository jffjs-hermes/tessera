//! Character creation end to end: the class preset, race adjustments, the
//! single Human attribute choice, the level-1 rank-I kit and the starting
//! budget, composed over the shipped content.
//!
//! Drives the real content (base + campaign mod) through the public Sim seam,
//! so the numbers asserted here are the numbers the running console shows.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use tessera::mods::{Overlay, apply_mod_patches, discover_sources};
use tessera::scripting::ScriptBridge;
use tessera::sim::Sim;
use tessera_core::ecs::EntityBroker;
use tessera_core::events::{PART_HEALTH, PART_POSITION, Point, Position};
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

fn demo_sim() -> (Arc<World>, Sim) {
    let (world, _tiles, broker, bridge) = load_real_content(Path::new(MODS));
    let mut b = broker.write().unwrap_or_else(|p| p.into_inner());
    let player = spawn_at(&world, &mut b, "Player", 2, 2);
    drop(b);
    let sim = Sim::from_shared(broker.clone(), Some(bridge), demo_zone(), player, None);
    (world, sim)
}

/// The acceptance creation row: a level-1 Human Knight with the chosen
/// attribute, the rank-I kit, seven abilities and eight starting points.
#[test]
fn create_human_knight_composes_the_acceptance_row() {
    let (world, mut sim) = demo_sim();
    let report = sim
        .create_character(&world, "Knight", "Race_Human", Some("might"))
        .expect("create Knight Human might");

    assert_eq!(report.blueprint, "Knight");
    assert_eq!(report.race, "Human");
    assert_eq!(
        report.attributes,
        vec![
            ("might".to_string(), 15),
            ("agility".to_string(), 9),
            ("toughness".to_string(), 13),
            ("will".to_string(), 8),
            ("intellect".to_string(), 11),
        ],
        "the class spread plus the Human +1 to the chosen attribute"
    );
    assert_eq!(report.level, 1, "a created character starts at level 1");
    assert_eq!(report.max_hp, 36, "hp(13, 1) with the race adjustment");
    assert_eq!(
        report.hp, report.max_hp,
        "a created character starts at full"
    );
    assert_eq!(report.skill_points, 8, "six starting points plus Human two");
    assert_eq!(
        report.skills,
        vec![
            ("Skill_Blade".to_string(), 1),
            ("Skill_Bulwark".to_string(), 1),
            ("Skill_Chivalry".to_string(), 1),
            ("Skill_ShieldCraft".to_string(), 1),
        ],
        "the rank-I starting kit (sorted by the part's map order)"
    );
    assert_eq!(
        report.abilities,
        vec![
            "Ability_Challenge",
            "Ability_Swordsmanship",
            "Ability_Riposte",
            "Ability_ShieldTraining",
            "Ability_ShieldBash",
            "Ability_ArmorTraining",
            "Ability_StandFast",
        ],
        "the rank-I kit stamped from the grant tables, class skill first"
    );
    assert!(
        sim.renderables()
            .iter()
            .any(|r| r.tile == "creature.knight"),
        "the created character is drawn at its tile"
    );
    assert_eq!(sim.player_entity(), report.entity);
}

/// Race presets adjust the class spread and the starting bonus, and only the
/// Human race takes the attribute choice.
#[test]
fn race_presets_adjust_attributes_and_budget() {
    let (world, mut sim) = demo_sim();
    let dwarf = sim
        .create_character(&world, "Knight", "Race_Dwarf", None)
        .expect("create Dwarf Knight");
    assert_eq!(
        dwarf.attributes,
        vec![
            ("might".to_string(), 14),
            ("agility".to_string(), 8),
            ("toughness".to_string(), 15),
            ("will".to_string(), 8),
            ("intellect".to_string(), 11),
        ],
        "Dwarf toughness +2, agility -1"
    );
    assert_eq!(dwarf.skill_points, 6, "Dwarfs take no starting bonus");

    let elf = sim
        .create_character(&world, "Knight", "Race_Elf", None)
        .expect("create Elf Knight");
    assert_eq!(
        elf.attributes,
        vec![
            ("might".to_string(), 14),
            ("agility".to_string(), 11),
            ("toughness".to_string(), 12),
            ("will".to_string(), 8),
            ("intellect".to_string(), 11),
        ],
        "Elf agility +2, toughness -1"
    );
    assert_eq!(elf.skill_points, 6);

    assert!(
        sim.create_character(&world, "Knight", "Race_Human", None)
            .is_err(),
        "a Human character must name its attribute"
    );
    assert!(
        sim.create_character(&world, "Knight", "Race_Dwarf", Some("might"))
            .is_err(),
        "a non-Human race takes no attribute choice"
    );
}

/// Creation is a pure composition: two runs with the same inputs produce
/// identical build decisions (no randomness, no wall clock).
#[test]
fn creation_is_deterministic() {
    let (world, mut sim) = demo_sim();
    let first = sim
        .create_character(&world, "Knight", "Race_Human", Some("toughness"))
        .expect("first create");
    let second = sim
        .create_character(&world, "Knight", "Race_Human", Some("toughness"))
        .expect("second create");
    assert_eq!(first.attributes, second.attributes);
    assert_eq!(first.skills, second.skills);
    assert_eq!(first.abilities, second.abilities);
    assert_eq!(first.skill_points, second.skill_points);
    assert_eq!(first.max_hp, second.max_hp);
}
