//! Headless save → load → replay harness for progression state.
//!
//! Builds the acceptance character through the public flow, prints a
//! progression/build trace, snapshots it, restores it, and prints the restored
//! trace: the two must be identical. It then replays the same deterministic
//! sequence from a fresh sim and prints that trace too, proving the run is a
//! pure function of its inputs.
//!
//! Run with:
//!     cargo run -p tessera --example progression_replay_trace
//!
//! Deterministic: no RNG and no wall clock, so the same content and sequence
//! always print the same numbers.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use tessera::mods::{Overlay, apply_mod_patches, discover_sources};
use tessera::scripting::ScriptBridge;
use tessera::sim::Sim;
use tessera_core::ecs::{EntityBroker, PartTypeId};
use tessera_core::events::{PART_HEALTH, PART_POSITION, Point, Position, XpSource};
use tessera_core::progression::{PART_PROGRESSION, Progression};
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

fn load_content() -> (Arc<World>, Arc<RwLock<EntityBroker>>, ScriptBridge) {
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
    Zone::from_cells("trace", 12, 12, Point::new(1, 1), cells)
}

/// Build the acceptance character on a fresh sim and return it with the bridge
/// kept for the snapshot restore path.
fn build_acceptance(
    world: &Arc<World>,
    broker: Arc<RwLock<EntityBroker>>,
    bridge: ScriptBridge,
) -> Sim {
    let mut b = broker.write().unwrap_or_else(|p| p.into_inner());
    let start = world
        .spawn_blueprint("Player", &mut b)
        .expect("spawn player");
    b.insert_part(
        start,
        PART_POSITION,
        Box::new(Position::from_point(Point::new(2, 2))),
    )
    .expect("set position");
    drop(b);
    let mut sim = Sim::from_shared(broker.clone(), Some(bridge), demo_zone(), start, None);
    let created = sim
        .create_character(world, "Knight", "Race_Human", Some("might"))
        .expect("create");
    let player = created.entity;
    sim.award_xp(player, 1000, XpSource::Console)
        .expect("experience to level 5");
    for skill in [
        "Skill_Blade",
        "Skill_ShieldCraft",
        "Skill_Bulwark",
        "Skill_Chivalry",
    ] {
        for _ in 0..2 {
            sim.train_rank(world, "Teacher_MasterBlade", skill)
                .expect("teacher purchase");
        }
    }
    sim
}

fn progression(sim: &Sim, player: hecs::Entity) -> Progression {
    let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<Progression>(player, &PartTypeId::new(PART_PROGRESSION))
        .cloned()
        .expect("progression part")
}

/// The trace: the progression segment, the budget table, and the drawn tiles.
/// Two states with the same build decisions print identical lines.
fn trace(sim: &Sim, world: &World) -> Vec<String> {
    let player = sim.player_entity();
    let prog = progression(sim, player);
    let summary = sim
        .progression_summary(world, player)
        .expect("progression segment");
    let table = sim.progression_text(world).expect("budget table");
    let mut lines = vec![format!(
        "xp={} skill_points={} attr_points={} study_tenths={}",
        prog.xp, prog.skill_points, prog.attr_points, prog.study_tenths
    )];
    lines.extend(summary.lines().map(|l| l.to_string()));
    lines.extend(table.lines().map(|l| l.to_string()));
    let mut drawn: Vec<String> = sim
        .renderables()
        .iter()
        .map(|t| format!("tile {} at ({},{})", t.tile, t.x, t.y))
        .collect();
    drawn.sort();
    lines.extend(drawn);
    lines
}

fn print_trace(label: &str, lines: &[String]) {
    println!("== {label} ==");
    for line in lines {
        println!("{line}");
    }
    println!();
}

fn main() {
    let (world, broker, bridge) = load_content();
    let sim = build_acceptance(&world, broker, bridge.clone());
    let before = trace(&sim, &world);
    print_trace("before save", &before);

    // Snapshot and restore through the same bridge the sim keeps.
    let hooks = world.save_hooks();
    let data = sim.save(&hooks).expect("save");
    let bytes = tessera_core::save::save_to_bytes(&data).expect("encode");
    let data = tessera_core::save::load_from_bytes(&bytes).expect("decode");
    let loaded = Sim::load(data, demo_zone(), &hooks, Some(bridge)).expect("load");
    let after = trace(&loaded, &world);
    print_trace("after load", &after);

    // Replay the same deterministic sequence from a fresh sim.
    let (world2, broker2, bridge2) = load_content();
    let replayed = build_acceptance(&world2, broker2, bridge2);
    let replay = trace(&replayed, &world2);
    print_trace("replayed from scratch", &replay);

    assert_eq!(
        before, after,
        "the restored trace must equal the pre-save trace"
    );
    assert_eq!(before, replay, "the replayed trace must equal the original");
    println!("PASS: save -> load and replay produce the identical progression/build trace");
}
