//! The tome flow: a tome read teaches its rank through the same ladder and
//! grant seams a teacher purchase uses and grants its points, then the item is
//! consumed. Content above the pacing cap is refused, and a refused read
//! leaves the pack and the character untouched.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use tessera::mods::{Overlay, apply_mod_patches, discover_sources};
use tessera::scripting::ScriptBridge;
use tessera::sim::Sim;
use tessera_core::abilities::{PART_SKILLS, Skills};
use tessera_core::ecs::{EntityBroker, PartTypeId};
use tessera_core::events::{PART_HEALTH, PART_POSITION, Point, Position};
use tessera_core::items::{Inventory, PART_INVENTORY};
use tessera_core::progression::{PART_PROGRESSION, Progression, ProgressionTuning, Tome};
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

/// Copy the shipped mod tree into a scratch dir and add the teaching-tome
/// content the flow needs (the shipped set carries one point tome only).
fn scratch_mods(tag: &str) -> PathBuf {
    fn copy_dir(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).expect("create dir");
        for entry in std::fs::read_dir(from).expect("read dir") {
            let entry = entry.expect("entry");
            let target = to.join(entry.file_name());
            if entry.path().is_dir() {
                copy_dir(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), &target).expect("copy file");
            }
        }
    }
    let root = std::env::temp_dir().join(format!("tessera-tome-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    copy_dir(Path::new(MODS), &root);
    let extra = root.join("tessera-campaign/blueprints/tomes-extra.toml");
    std::fs::write(
        &extra,
        "[Item_Tome_BladeForms]\n\
        parts.Item = { name = \"Tome of Blade Forms\", slot = \"misc\", weight = 1, tier = \"common\", price = 40 }\n\
        parts.Tome = { teaches = \"Skill_Blade\", rank = 2, points = 0 }\n\
        \n\
        [Item_Tome_BladeMastery]\n\
         parts.Item = { name = \"Tome of Blade Mastery\", slot = \"misc\", weight = 1, tier = \"common\", price = 60 }\n\
         parts.Tome = { teaches = \"Skill_Blade\", rank = 3, points = 0 }\n",
    )
    .expect("write teaching tomes");
    root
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
    _mods: PathBuf,
}

fn fixture(tag: &str) -> Fixture {
    let root = scratch_mods(tag);
    let (world, _tiles, broker, bridge) = load_real_content(&root);
    let mut b = broker.write().unwrap_or_else(|p| p.into_inner());
    let player = spawn_at(&world, &mut b, "Player", 2, 2);
    drop(b);
    let mut sim = Sim::from_shared(broker.clone(), Some(bridge), demo_zone(), player, None);
    sim.create_character(&world, "Knight", "Race_Human", Some("might"))
        .expect("create Knight");
    Fixture {
        world,
        sim,
        _mods: root,
    }
}

fn progression(sim: &Sim) -> Progression {
    let entity = sim.player_entity();
    let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<Progression>(entity, &PartTypeId::new(PART_PROGRESSION))
        .cloned()
        .expect("progression part")
}

fn pack(sim: &Sim) -> Vec<String> {
    let entity = sim.player_entity();
    let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<Inventory>(entity, &PartTypeId::new(PART_INVENTORY))
        .map(|i| i.items.clone())
        .unwrap_or_default()
}

fn blade_rank(sim: &Sim) -> i64 {
    let entity = sim.player_entity();
    let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<Skills>(entity, &PartTypeId::new(PART_SKILLS))
        .map(|s| s.rank("Skill_Blade"))
        .unwrap_or(0)
}

/// A teaching tome raises the rank at no point cost, and a point tome grants
/// its points; both are consumed.
#[test]
fn read_teaches_a_rank_and_grants_points_then_consumes() {
    let mut f = fixture("teach");
    let player = f.sim.player_entity();
    let before = progression(&f.sim).skill_points;

    f.sim
        .give_console(&f.world, player, "Item_Tome_BladeForms")
        .expect("give teaching tome");
    let out = f
        .sim
        .read_tome(&f.world, "Item_Tome_BladeForms")
        .expect("read teaching tome");
    assert_eq!(
        out.taught,
        Some(("Skill_Blade".to_string(), 2)),
        "the tome teaches Blade II"
    );
    assert_eq!(out.points, 0, "a pure teaching tome grants no points");
    assert_eq!(blade_rank(&f.sim), 2, "the rank advanced one rung");
    assert_eq!(progression(&f.sim).skill_points, before);
    assert!(
        !pack(&f.sim).iter().any(|id| id == "Item_Tome_BladeForms"),
        "the tome is consumed"
    );
    assert!(
        f.sim.read_tome(&f.world, "Item_Tome_BladeForms").is_err(),
        "a consumed tome cannot be read again"
    );

    f.sim
        .give_console(&f.world, player, "Item_Tome_Basics")
        .expect("give point tome");
    let out = f.sim.read_tome(&f.world, "Item_Tome_Basics").expect("read");
    assert_eq!(out.points, 2);
    assert_eq!(out.taught, None);
    assert_eq!(progression(&f.sim).skill_points, before + 2);
    assert!(!pack(&f.sim).iter().any(|id| id == "Item_Tome_Basics"));
}

/// A tome above the pacing cap is refused, leaves the pack untouched and does
/// not move the rank.
#[test]
fn tome_rank_cap_refuses_and_preserves_state() {
    let mut f = fixture("cap");
    let player = f.sim.player_entity();
    f.sim
        .give_console(&f.world, player, "Item_Tome_BladeMastery")
        .expect("give capped tome");
    let err = f
        .sim
        .read_tome(&f.world, "Item_Tome_BladeMastery")
        .expect_err("rank III is above the tome cap");
    assert!(err.contains("cap 2"), "the refusal names the cap: {err}");
    assert_eq!(blade_rank(&f.sim), 1, "the refusal writes no rank");
    assert!(
        pack(&f.sim).iter().any(|id| id == "Item_Tome_BladeMastery"),
        "the refused tome stays in the pack"
    );
}

/// The tome payload validates at load: points cannot be negative, a rank needs
/// a taught skill, and a taught skill needs a rank.
#[test]
fn tome_payload_validates() {
    assert!(toml::from_str::<Tome>("teaches = \"\"\nrank = 0\npoints = 2").is_ok());
    assert!(toml::from_str::<Tome>("teaches = \"Skill_Blade\"\nrank = 2\npoints = 0").is_ok());
    assert!(
        toml::from_str::<Tome>("teaches = \"\"\nrank = 2\npoints = 0").is_err(),
        "a rank without a taught skill is a load error"
    );
    assert!(
        toml::from_str::<Tome>("teaches = \"Skill_Blade\"\nrank = 0\npoints = 0").is_err(),
        "a taught skill needs a rank"
    );
    assert!(
        toml::from_str::<Tome>("teaches = \"\"\nrank = 0\npoints = -1").is_err(),
        "negative points are a load error"
    );
    let cap = ProgressionTuning::default();
    let above = toml::from_str::<Tome>("teaches = \"Skill_Blade\"\nrank = 3\npoints = 0")
        .expect("rank 3 parses");
    assert!(
        above.check_rank_cap(&cap).is_err(),
        "the pacing cap refuses a rank above it"
    );
}
