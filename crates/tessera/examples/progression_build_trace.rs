//! Headless build trace: drive the dev console's class/race and progression
//! commands against the shipped content and print the transcript, so the whole
//! creation → experience → teacher → tome → budget path is runnable without a
//! window.
//!
//! Run with:
//!     cargo run -p tessera --example progression_build_trace
//!
//! Deterministic: no RNG and no wall clock, so the same content and command
//! sequence always print the same numbers.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use tessera::devtools::console::{self, ConsoleContext, ConsoleOutcome};
use tessera::mods::{Overlay, apply_mod_patches, discover_sources};
use tessera::scripting::{ScriptBridge, entity_to_id};
use tessera::sim::Sim;
use tessera_core::ecs::EntityBroker;
use tessera_core::events::{PART_HEALTH, PART_POSITION, Point, Position};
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

fn run(sim: &mut Sim, ctx: &ConsoleContext<'_>, line: &str) {
    println!("> {line}");
    match console::parse(line) {
        Ok(cmd) => match console::execute(sim, ctx, cmd) {
            ConsoleOutcome::Ok(text) | ConsoleOutcome::Err(text) => println!("{text}"),
            ConsoleOutcome::ReloadWorld => println!("(world reloaded)"),
        },
        Err(e) => println!("error: {e}"),
    }
    println!();
}

fn main() {
    let (world, broker, bridge) = load_content();
    let mut b = broker.write().unwrap_or_else(|p| p.into_inner());
    let start = world
        .spawn_blueprint("Player", &mut b)
        .expect("spawn the starting player");
    b.insert_part(
        start,
        PART_POSITION,
        Box::new(Position::from_point(Point::new(2, 2))),
    )
    .expect("set position");
    drop(b);
    let mut sim = Sim::from_shared(broker.clone(), Some(bridge), demo_zone(), start, None);

    let hooks = world.save_hooks();
    let save_dir = std::env::temp_dir().join(format!("tessera-trace-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&save_dir);
    let ctx = ConsoleContext {
        world: &world,
        save_hooks: &hooks,
        save_dir: &save_dir,
    };

    run(&mut sim, &ctx, "create Knight Human might");
    let player = entity_to_id(sim.player_entity());
    run(&mut sim, &ctx, "spawn Teacher_MasterBlade");
    run(&mut sim, &ctx, &format!("xp {player} 1000"));
    run(&mut sim, &ctx, &format!("stats {player}"));
    for (skill, teacher) in [
        ("Skill_Blade", "Teacher_MasterBlade"),
        ("Skill_ShieldCraft", "Teacher_MasterShieldCraft"),
        ("Skill_Bulwark", "Teacher_MasterBulwark"),
        ("Skill_Chivalry", "Teacher_MasterChivalry"),
    ] {
        run(&mut sim, &ctx, &format!("train {skill} {teacher}"));
        run(&mut sim, &ctx, &format!("train {skill} {teacher}"));
    }
    run(&mut sim, &ctx, "progression");
    run(&mut sim, &ctx, "give Item_Tome_Basics");
    run(&mut sim, &ctx, "read Item_Tome_Basics");
    run(&mut sim, &ctx, &format!("stats {player}"));
    run(&mut sim, &ctx, "spend toughness");
    run(&mut sim, &ctx, &format!("stats {player}"));
}
