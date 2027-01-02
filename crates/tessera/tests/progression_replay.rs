//! Deterministic replay for progression builds.
//!
//! A run is a pure function of (seed, scenario, build, content). With a build
//! carrying progression state, the report echoes the build decisions beside the
//! seed, so identical inputs reproduce byte-identical output and a changed
//! decision changes the trace. Progression math is RNG-free: applying a preset
//! must not advance any seeded stream.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use tessera::mods::{Overlay, apply_mod_patches, discover_sources};
use tessera::scripting::ScriptBridge;
use tessera::sim::Sim;
use tessera::sim_run::{self, BuildProgression, SimSummary};
use tessera::{BuildSpec, SimPack};
use tessera_core::ecs::EntityBroker;
use tessera_core::events::{PART_HEALTH, PART_POSITION, Point, Position};
use tessera_core::vfs::{DirVfs, Vfs};
use tessera_core::world::{RenderTile, World};
use tessera_core::zone::Zone;

const BASE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/base");
const MODS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/mods");

fn data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data")
}

fn pack() -> SimPack {
    SimPack::load(&data_dir().join("base"), &data_dir().join("mods"))
        .expect("loading the shipped data pack + campaign mod")
}

fn build(pack: &SimPack, path: &str) -> BuildSpec {
    pack.build(path).expect("loading the build")
}

fn run(
    pack: &SimPack,
    scenario: &str,
    build: &BuildSpec,
    runs: u32,
    seed: u64,
) -> Vec<sim_run::RunResult> {
    let scenario = pack.scenario(scenario).expect("loading the scenario");
    sim_run::run_batch(pack, &scenario, build, runs, seed).expect("running the batch")
}

#[test]
fn a_progression_build_replays_byte_for_byte() {
    let pack = pack();
    let build = build(&pack, "sim/builds/knight_dwarf_lv5.toml");
    let scenario = pack
        .scenario("sim/scenarios/doorway_3_goblins.toml")
        .expect("scenario");

    let first = run(
        &pack,
        "sim/scenarios/doorway_3_goblins.toml",
        &build,
        4,
        424242,
    );
    let second = run(
        &pack,
        "sim/scenarios/doorway_3_goblins.toml",
        &build,
        4,
        424242,
    );
    assert_eq!(first, second, "identical inputs reproduce every metric");

    let first_summary = SimSummary::from_runs(&first);
    let second_summary = SimSummary::from_runs(&second);
    let first_report = sim_run::report_json_build(&first, &first_summary, &build, 424242);
    let second_report = sim_run::report_json_build(&second, &second_summary, &build, 424242);
    assert_eq!(
        first_report, second_report,
        "the report, including the build decisions, is byte-identical"
    );

    // The report echoes the build's progression section beside the seed.
    assert!(
        first_report.contains(
            "\"build\":{\"id\":\"knight_dwarf_lv5\",\"progression\":{\"race\":\"Race_Dwarf\",\"level\":5"
        ),
        "the progression preset is echoed: {first_report}"
    );
    assert!(
        first_report.contains("\"spent\":[[\"Skill_Blade\",2],[\"Skill_Blade\",3]"),
        "the purchase decisions are echoed in order: {first_report}"
    );
    assert!(
        first_report.contains("\"Skill_ShieldCraft\":3"),
        "the final rank map is echoed: {first_report}"
    );
    let _ = scenario;
}

#[test]
fn changing_a_build_decision_changes_the_trace() {
    let pack = pack();
    let dwarf = build(&pack, "sim/builds/knight_dwarf_lv5.toml");

    // The same level, ranks and purchases, but a different race (and the Human
    // attribute choice): the attributes, health pool and combat trace differ.
    let human = BuildSpec {
        build: tessera::sim_run::BuildHead {
            id: "knight_human_lv5".to_string(),
            blueprint: dwarf.build.blueprint.clone(),
            policy: dwarf.build.policy.clone(),
            progression: Some(BuildProgression {
                race: "Race_Human".to_string(),
                level: 5,
                teacher: None,
                ranks: dwarf
                    .build
                    .progression
                    .as_ref()
                    .expect("dwarf preset")
                    .ranks
                    .clone(),
                spent: dwarf
                    .build
                    .progression
                    .as_ref()
                    .expect("dwarf preset")
                    .spent
                    .clone(),
                attribute: Some("might".to_string()),
            }),
        },
    };

    let a = run(&pack, "sim/scenarios/doorway_3_goblins.toml", &dwarf, 4, 99);
    let b = run(&pack, "sim/scenarios/doorway_3_goblins.toml", &human, 4, 99);
    assert_ne!(
        a, b,
        "a changed race decision (different attributes and health) changes the trace"
    );

    let report_a = sim_run::report_json_build(&a, &SimSummary::from_runs(&a), &dwarf, 99);
    let report_b = sim_run::report_json_build(&b, &SimSummary::from_runs(&b), &human, 99);
    assert_ne!(report_a, report_b, "the echoed build decisions differ");
}

// ---- the RNG-free application contract -----------------------------------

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
    let mut cells = vec!["terrain.floor".to_string(); 8 * 8];
    for y in 0..8 {
        for x in 0..8 {
            if x == 0 || y == 0 || x == 7 || y == 7 {
                cells[y * 8 + x] = "terrain.wall".to_string();
            }
        }
    }
    Zone::from_cells("rng", 8, 8, Point::new(1, 1), cells)
}

fn seeded_sim() -> (Arc<World>, Sim) {
    let (world, broker, bridge) = load_content();
    let mut b = broker.write().unwrap_or_else(|p| p.into_inner());
    let player = world.spawn_blueprint("Player", &mut b).expect("spawn");
    b.insert_part(
        player,
        PART_POSITION,
        Box::new(Position::from_point(Point::new(2, 2))),
    )
    .expect("position");
    drop(b);
    let mut sim = Sim::from_shared(broker.clone(), Some(bridge), demo_zone(), player, None);
    sim.reseed(0x1234_5678_9abc_def0);
    (world, sim)
}

#[test]
fn applying_a_preset_does_not_advance_any_rng_stream() {
    let (world, mut preset_sim) = seeded_sim();
    let (_control_world, mut control) = seeded_sim();

    // Both sims start at the same seed. Capture the control's stream state
    // before any draw, then record the preset sim's state after the preset.
    let hooks = world.save_hooks();
    let control_before = control.save(&hooks).expect("control save");

    let preset = BuildProgression {
        race: "Race_Dwarf".to_string(),
        level: 5,
        teacher: None,
        ranks: BTreeMap::from([
            ("Skill_Blade".to_string(), 3),
            ("Skill_ShieldCraft".to_string(), 3),
            ("Skill_Bulwark".to_string(), 1),
            ("Skill_Chivalry".to_string(), 2),
        ]),
        spent: vec![
            ("Skill_Blade".to_string(), 2),
            ("Skill_Blade".to_string(), 3),
            ("Skill_ShieldCraft".to_string(), 2),
            ("Skill_ShieldCraft".to_string(), 3),
            ("Skill_Chivalry".to_string(), 2),
        ],
        attribute: None,
    };
    sim_run::apply_build_progression(&mut preset_sim, &world, "Knight", &preset)
        .expect("apply the preset");
    let preset_after = preset_sim.save(&hooks).expect("preset save");

    assert_eq!(
        control_before.rng, preset_after.rng,
        "creation, experience and purchases leave the master stream untouched"
    );
    assert_eq!(
        control_before.streams, preset_after.streams,
        "no named stream exists or advanced because of the preset"
    );

    // The first draws from an unrelated stream match the control's: the fork
    // point is unchanged, so the preset consumed nothing.
    let control_draws = control.stream_draw("combat", 8);
    let preset_draws = preset_sim.stream_draw("combat", 8);
    assert_eq!(
        preset_draws, control_draws,
        "an unrelated named stream is unperturbed by the progression preset"
    );
}
