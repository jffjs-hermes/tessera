//! Headless occlusion-driven detection: the shipped goblin/death policy script
//! drives the real sim against a doorway fixture, so the assertions are on what
//! the actor actually does, not on a helper's return value.
//!
//! The fixture is two rooms split by a wall with a one-tile doorway:
//!
//! ```text
//! ############
//! #....#.....#
//! #....#.....#
//! #..........#   <- the doorway row
//! #....#.....#
//! #....#.....#
//! ############
//! ```
//!
//! Every case below puts the goblin at the same straight-line distance from the
//! player (squared distance 16, well inside the brain's range of 10), so the
//! only thing that can differ is whether the native line-of-sight scan reports
//! an unobstructed view. That is the whole point: proximity alone no longer
//! detects — a wall or corner cancels the chase.
//!
//! Run with output to see the recorded trace:
//! `cargo test -p tessera --test fov_detection -- --nocapture`

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use hecs::Entity;
use tessera::scripting::ScriptBridge;
use tessera::sim::{PlayerAction, Sim};
use tessera_core::ecs::{EntityBroker, Part, PartTypeId};
use tessera_core::events::{PART_POSITION, Point, Position};
use tessera_core::script_part::{PartValue, ScriptPart};
use tessera_core::vfs::{DirVfs, Vfs};
use tessera_core::world::{RenderTile, World};
use tessera_core::zone::Zone;

const DATA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/base");
const PLAYER_BP: &str = "Player";
const GOBLIN_BP: &str = "Goblin";
const SIGHT_PART: &str = "Sight";
/// The headless visible-set probe loaded beside the shipped policy scripts.
const PROBE: &str = include_str!("fixtures/sight_probe.luau");

/// Build the world exactly as the binary does: register engine parts, load
/// every shipped script (their `define_part` schemas included), sync schemas,
/// then load the blueprints. The headless probe rides along.
fn build_world(vfs: &DirVfs, bridge: &ScriptBridge) -> World {
    let mut world = World::new();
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
        .register_part::<tessera_core::events::Health>(tessera_core::events::PART_HEALTH)
        .expect("register Health");
    for path in vfs.list("scripts").expect("list scripts") {
        if path.ends_with(".luau") {
            let src = vfs.read_to_string(&path).expect("read script");
            bridge.load(&path, &path, &src).expect("load script");
        }
    }
    bridge
        .load("tests/sight_probe.luau", "tests/sight_probe.luau", PROBE)
        .expect("load the visible-set probe");
    bridge.sync_schemas(&mut world).expect("sync schemas");
    world.load(vfs).expect("load blueprints");
    world
}

/// The doorway fixture: two rooms, a wall column at `x == 5`, one doorway row.
fn doorway_zone() -> Zone {
    let rows = [
        "############",
        "#....#.....#",
        "#....#.....#",
        "#..........#",
        "#....#.....#",
        "#....#.....#",
        "############",
    ];
    ascii_zone(rows)
}

/// Two rooms split by an unbroken wall column at `x == 5`: no sight line and no
/// route between them, so an occlusion assertion holds for any number of turns
/// (a wandering actor can never happen to walk into view).
fn split_zone() -> Zone {
    let rows = [
        "############",
        "#....#.....#",
        "#....#.....#",
        "#....#.....#",
        "#....#.....#",
        "#....#.....#",
        "############",
    ];
    ascii_zone(rows)
}

/// An open room: no interior terrain, so proximity and sight agree.
fn open_room() -> Zone {
    let rows = [
        "############",
        "#..........#",
        "#..........#",
        "#..........#",
        "#..........#",
        "#..........#",
        "############",
    ];
    ascii_zone(rows)
}

fn ascii_zone(rows: [&str; 7]) -> Zone {
    let width = rows[0].len();
    let mut cells = Vec::with_capacity(width * rows.len());
    for row in rows {
        assert_eq!(row.len(), width, "every fixture row is the same width");
        for ch in row.chars() {
            cells.push(match ch {
                '#' => "terrain.wall".to_string(),
                _ => "terrain.floor".to_string(),
            });
        }
    }
    Zone::from_cells("fixture", width, rows.len(), Point::new(1, 1), cells)
}

/// Spawn a positioned actor from a blueprint.
fn spawn_actor(world: &World, broker: &mut EntityBroker, bp: &str, x: i32, y: i32) -> Entity {
    let e = world.spawn_blueprint(bp, broker).expect("spawn blueprint");
    broker
        .insert_part(
            e,
            PART_POSITION,
            Box::new(Position { x, y }) as Box<dyn Part>,
        )
        .expect("insert position");
    e
}

/// Build a sim over `zone` with the player at `pc` and the goblin at `gc`.
fn build_sim(
    zone: Zone,
    pc: (i32, i32),
    gc: (i32, i32),
) -> (Sim, Arc<RwLock<EntityBroker>>, Entity, Entity) {
    let vfs = DirVfs::new(PathBuf::from(DATA));
    let broker: Arc<RwLock<EntityBroker>> = Arc::new(RwLock::new(EntityBroker::new()));
    let bridge = ScriptBridge::new(broker.clone());
    let world = Arc::new(build_world(&vfs, &bridge));
    bridge.set_world(world.clone());

    let (player, goblin) = {
        let mut b = broker.write().expect("broker");
        let player = spawn_actor(&world, &mut b, PLAYER_BP, pc.0, pc.1);
        let goblin = spawn_actor(&world, &mut b, GOBLIN_BP, gc.0, gc.1);
        (player, goblin)
    };

    let world_state = {
        let mut b = broker.write().expect("broker");
        b.spawn()
    };
    bridge.set_world_state_entity(world_state);

    let sim = Sim::from_shared(broker.clone(), Some(bridge), zone, player, Some(goblin));
    (sim, broker, player, goblin)
}

/// Overwrite the entity's authored sight radius (blueprint data, edited live).
fn set_sight_radius(broker: &Arc<RwLock<EntityBroker>>, entity: Entity, radius: i64) {
    let mut b = broker.write().expect("broker");
    let part = b
        .get_part_mut(entity, &PartTypeId::new(SIGHT_PART))
        .expect("the goblin blueprint carries a Sight part");
    let sight = part
        .as_any_mut()
        .downcast_mut::<ScriptPart>()
        .expect("Sight is a script part");
    sight.insert("radius".to_string(), PartValue::Int(radius));
}

/// The player's squared straight-line distance from the goblin, read back
/// through the sim so the "proximity alone is not detection" claim is checked
/// on the same numbers the policy sees.
fn distance_sq(broker: &Arc<RwLock<EntityBroker>>, player: Entity, goblin: Entity) -> u32 {
    let b = broker.read().expect("broker");
    let p = b
        .typed_part::<Position>(player, &PART_POSITION.into())
        .expect("player position");
    let g = b
        .typed_part::<Position>(goblin, &PART_POSITION.into())
        .expect("goblin position");
    tessera_core::path::dist2(Point::new(p.x, p.y), Point::new(g.x, g.y))
}

/// Wait `n` player turns, letting the goblin take its own turns in between.
fn wait_turns(sim: &mut Sim, n: usize) {
    for _ in 0..n {
        sim.submit_action(PlayerAction::Wait).expect("submit wait");
    }
}

fn attacks(log: &[String]) -> usize {
    log.iter().filter(|l| l.contains("SCRIPT Attack")).count()
}

fn handled_moves(log: &[String]) -> usize {
    log.iter()
        .filter(|l| l.contains("Move") && l.contains("handled"))
        .count()
}

/// Behind a wall at the same squared distance as the doorway case: the goblin
/// never sees the player, so it wanders inside its own room instead of chasing
/// or attacking.
#[test]
fn goblin_behind_a_wall_is_not_detected() {
    let (mut sim, broker, player, goblin) = build_sim(split_zone(), (3, 2), (7, 2));
    assert_eq!(
        distance_sq(&broker, player, goblin),
        16,
        "the wall case sits at the same straight-line distance as the doorway case"
    );
    assert!(
        !sim.is_visible(goblin, 3, 2),
        "the player is behind the dividing wall"
    );
    let seen = sim.visible_cells(goblin).expect("goblin has a position");
    assert!(
        !seen.contains(&Point::new(3, 2)),
        "the player's cell is not in the goblin's visible set"
    );

    let hp0 = sim.player_health();
    wait_turns(&mut sim, 10);
    let log = sim.log();
    println!(
        "wall case: dist2=16 expected_detected=false attacks={} moves={}",
        attacks(log),
        handled_moves(log)
    );
    assert_eq!(attacks(log), 0, "no attack through a wall: {log:?}");
    assert_eq!(sim.player_health(), hp0, "no damage through a wall");
    assert!(
        handled_moves(log) > 0,
        "an undetected goblin falls back to its seeded wander: {log:?}"
    );
}

/// Through the open doorway at the same squared distance: the goblin sees the
/// player, closes the gap and attacks.
#[test]
fn goblin_through_a_doorway_is_detected() {
    let (mut sim, broker, player, goblin) = build_sim(doorway_zone(), (3, 3), (7, 3));
    assert_eq!(distance_sq(&broker, player, goblin), 16);
    assert!(
        sim.is_visible(goblin, 3, 3),
        "the doorway row is an open sight line"
    );
    assert!(
        sim.visible_cells(goblin)
            .expect("goblin has a position")
            .contains(&Point::new(3, 3)),
        "the player's cell is in the goblin's visible set"
    );

    let hp0 = sim.player_health();
    wait_turns(&mut sim, 8);
    let log = sim.log();
    println!(
        "doorway case: dist2=16 expected_detected=true attacks={} moves={}",
        attacks(log),
        handled_moves(log)
    );
    assert!(
        attacks(log) > 0,
        "a visible player must be chased and attacked: {log:?}"
    );
    assert!(sim.player_health() < hp0, "the visible player takes damage");
}

/// A diagonal sight line that grazes the wall's end corner is blocked too, at a
/// squared distance the doorway case proves is inside the goblin's range.
#[test]
fn goblin_around_a_corner_is_not_detected() {
    let (mut sim, broker, player, goblin) = build_sim(split_zone(), (3, 2), (6, 1));
    assert_eq!(distance_sq(&broker, player, goblin), 10);
    assert!(
        !sim.is_visible(goblin, 3, 2),
        "the corner occludes the diagonal sight line"
    );

    let hp0 = sim.player_health();
    wait_turns(&mut sim, 10);
    let log = sim.log();
    println!(
        "corner case: dist2=10 expected_detected=false attacks={}",
        attacks(log)
    );
    assert_eq!(attacks(log), 0, "no attack around a corner: {log:?}");
    assert_eq!(sim.player_health(), hp0);
}

/// Perception reach is blueprint data. The shipped reach is read from the
/// `Sight` part, the reach boundary is the squared-distance test the native
/// scan applies, and the host clamps an absurd authored value instead of
/// scanning the whole map.
///
/// This pins the query, not a turn loop: an undetected actor still wanders, and
/// a wander that happens to carry it into view is correct behavior — one turn
/// long, it is exactly what the doorway test above relies on.
#[test]
fn perception_radius_is_blueprint_data() {
    let (sim, broker, player, goblin) = build_sim(open_room(), (3, 2), (7, 2));
    assert_eq!(distance_sq(&broker, player, goblin), 16);
    assert_eq!(sim.sight_radius(goblin), 10, "shipped goblin reach");
    assert_eq!(sim.sight_radius(player), 8, "shipped player reach");
    assert!(sim.is_visible(goblin, 3, 2), "open room, in reach");

    // Same map and position; only the authored reach changes. Radius 4 exactly
    // reaches a squared distance of 16, radius 3 does not.
    set_sight_radius(&broker, goblin, 4);
    assert_eq!(sim.sight_radius(goblin), 4);
    assert!(
        sim.is_visible(goblin, 3, 2),
        "a 4-cell reach covers a squared distance of 16"
    );
    set_sight_radius(&broker, goblin, 3);
    assert!(
        !sim.is_visible(goblin, 3, 2),
        "a 3-cell reach cannot cover a squared distance of 16"
    );

    // The reach cap holds an authored outlier to a bounded scan.
    set_sight_radius(&broker, goblin, 10_000);
    assert_eq!(
        sim.sight_radius(goblin),
        tessera_core::fov::MAX_SIGHT_RADIUS,
        "authored reach is clamped to the native cap"
    );

    // The policy's own chase range lives in the brain part and is untouched by
    // the reach edits, so perception radius and detection tuning stay separate
    // blueprint values (one native, one policy).
    let b = broker.read().expect("broker");
    let brain = b
        .typed_part::<ScriptPart>(goblin, &PartTypeId::new("GoblinBrain"))
        .expect("goblin carries its brain part");
    assert_eq!(brain.get("detect"), Some(&PartValue::Int(10)));
}

/// The rendered reader (`Sim::visible_cells`, a pure native set) and the
/// headless script read (`engine.visible_cells`, through the host world view)
/// agree exactly for the same map, position and radius — same cells, same
/// order, same count.
#[test]
fn native_and_script_readers_agree_on_the_visible_set() {
    let (mut sim, _broker, player, _goblin) = build_sim(open_room(), (3, 2), (9, 4));
    wait_turns(&mut sim, 1);

    let native = sim.visible_cells(player).expect("player has a position");
    let native_line = format!(
        "sight-probe {} {}",
        native.len(),
        native
            .iter()
            .map(|p| format!("{}:{}", p.x, p.y))
            .collect::<Vec<_>>()
            .join(" ")
    );
    let script_line = sim
        .log()
        .iter()
        .find(|l| l.starts_with("sight-probe "))
        .cloned()
        .expect("the probe reported the script-facing set");
    println!("native == script set: {} cells", native.len());
    assert!(
        !native.is_empty(),
        "the player is on the map, so its visible set is non-empty"
    );
    assert_eq!(
        script_line, native_line,
        "rendered and headless readers must receive the same visible query"
    );
}

/// Absent and off-zone entities are safe: no panic, no fabricated sight.
#[test]
fn absent_and_off_zone_entities_are_safe() {
    let (mut sim, broker, player, _goblin) = build_sim(open_room(), (3, 2), (7, 2));

    // Despawned: derived state simply does not exist any more.
    sim.despawn_entity(_goblin).expect("despawn goblin");
    assert!(
        sim.visible_cells(_goblin).is_none(),
        "a despawned entity has no visible set"
    );
    assert!(
        !sim.is_visible(_goblin, 3, 2),
        "a despawned entity sees nothing"
    );

    // Off the map: a well-formed but empty answer, never a panic.
    {
        let mut b = broker.write().expect("broker");
        b.insert_part(
            player,
            PART_POSITION,
            Box::new(Position { x: -40, y: -40 }) as Box<dyn Part>,
        )
        .expect("move player off the map");
    }
    let outside = sim
        .visible_cells(player)
        .expect("the entity still has a position");
    assert!(outside.is_empty(), "off-zone origin sees nothing");
    assert!(
        !sim.is_visible(player, 3, 2),
        "off-zone origin sees no cell"
    );
}
