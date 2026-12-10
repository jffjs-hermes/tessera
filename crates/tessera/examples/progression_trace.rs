//! Headless progression trace: load the shipped content, create a
//! progression-bearing actor, award experience and buy ranks, then print the
//! resulting level, ranks and remaining budget.
//!
//! Run with:
//!     cargo run -p tessera --example progression_trace
//!
//! The output is deterministic (no RNG, no wall clock): the same content and
//! the same award sequence always print the same numbers.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use tessera::mods::{Overlay, apply_mod_patches, discover_sources};
use tessera::scripting::ScriptBridge;
use tessera::sim::Sim;
use tessera_core::abilities::{PART_SKILLS, Skills};
use tessera_core::ecs::{EntityBroker, PartTypeId};
use tessera_core::events::{PART_HEALTH, PART_POSITION, Point, Position, SkillSource, XpSource};
use tessera_core::progression::{
    PART_PROGRESSION, Progression, ProgressionTuning, price_for_rank, progression_of,
};
use tessera_core::stats::{Level, PART_LEVEL};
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

fn load_content(mods_root: &Path) -> (Arc<World>, Arc<RwLock<EntityBroker>>, ScriptBridge) {
    let sources = discover_sources(mods_root).expect("discover mods");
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

fn bare_zone() -> Zone {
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

fn read_level(sim: &Sim, entity: hecs::Entity) -> i64 {
    let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<Level>(entity, &PartTypeId::new(PART_LEVEL))
        .map(|l| l.level)
        .unwrap_or(0)
}

fn read_ranks(sim: &Sim, entity: hecs::Entity) -> BTreeMap<String, i64> {
    let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<Skills>(entity, &PartTypeId::new(PART_SKILLS))
        .map(|s| s.ranks.clone())
        .unwrap_or_default()
}

fn main() {
    let (world, broker, bridge) = load_content(Path::new(MODS));
    let tuning = {
        let values = world
            .tuning_values(tessera_core::progression::TABLE_PROGRESSION)
            .expect("the campaign ships a progression tuning table");
        ProgressionTuning::from_values(&values).expect("typed progression tuning")
    };
    let library = world.library();

    let mut b = broker.write().unwrap_or_else(|p| p.into_inner());
    let player = world
        .spawn_blueprint("Player", &mut b)
        .expect("spawn the trace actor");
    b.insert_part(
        player,
        PART_POSITION,
        Box::new(Position::from_point(Point::new(2, 2))),
    )
    .expect("place the trace actor");
    // Seed the starting budget the way character creation will: six points,
    // eight for a Human (the race bonus is data on the race preset).
    let start_points = tuning.start_skill_points + tuning.human_skill_point_bonus;
    b.insert_part(
        player,
        PART_PROGRESSION,
        Box::new(Progression {
            xp: 0,
            skill_points: start_points,
            attr_points: 0,
            study_tenths: 0,
        }),
    )
    .expect("seed the starting budget");
    b.insert_part(player, PART_SKILLS, Box::new(Skills::default()))
        .expect("seed the rank table");
    drop(b);

    let mut sim = Sim::from_shared(broker.clone(), Some(bridge), bare_zone(), player, None);

    println!("== progression trace ==");
    println!(
        "start: level {} skills {:?} points {}",
        read_level(&sim, player),
        read_ranks(&sim, player),
        progression_of(
            &sim.broker().read().unwrap_or_else(|p| p.into_inner()),
            player
        )
        .map(|p| p.skill_points)
        .unwrap_or(-1)
    );

    // The level-5 acceptance award: 1000 experience crosses four thresholds and
    // the rules script applies the grant schedule.
    sim.award_xp(player, 1000, XpSource::Console)
        .expect("experience dispatch");
    let (level, prog) = {
        let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
        (
            broker
                .typed_part::<Level>(player, &PartTypeId::new(PART_LEVEL))
                .map(|l| l.level)
                .unwrap_or(0),
            progression_of(&broker, player).expect("progression part"),
        )
    };
    println!(
        "after 1000 xp: level {} xp {} skill_points {} attr_points {} study_tenths {}",
        level, prog.xp, prog.skill_points, prog.attr_points, prog.study_tenths
    );

    // Buy two ranks of Blade at the declared (undiscounted) prices, printing
    // the cost and the remaining budget for each purchase.
    for expected_rank in 1..=2 {
        let skill = {
            let lib = library.read().unwrap_or_else(|p| p.into_inner());
            let bp = lib.get("Skill_Blade").expect("Skill_Blade ships");
            let payload: tessera_core::kinds::Skill = bp
                .part("Skill")
                .expect("skill part")
                .clone()
                .try_into()
                .expect("skill payload");
            payload
        };
        let current = read_ranks(&sim, player)
            .get("Skill_Blade")
            .copied()
            .unwrap_or(0);
        let cost = price_for_rank(&skill, None, &tuning, "Skill_Blade", current + 1)
            .expect("declared rank price");
        let gain = sim
            .purchase_rank(player, "Skill_Blade", cost, SkillSource::Teacher)
            .expect("purchase commits");
        let remaining = {
            let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
            progression_of(&broker, player)
                .map(|p| p.skill_points)
                .unwrap_or(-1)
        };
        println!(
            "train Skill_Blade rank {}: cost {} granted {:?} remaining_points {}",
            gain.rank, gain.cost, gain.granted, remaining
        );
        assert_eq!(gain.rank, expected_rank);
    }

    println!(
        "final: level {} ranks {:?}",
        read_level(&sim, player),
        read_ranks(&sim, player)
    );
}
