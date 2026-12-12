//! Headless diagnostic: the raw diagnostic stream and the player-facing message
//! channel, printed separately.
//!
//! The sim carries two ordered streams that must never swap content: the raw
//! event log (`Sim::log` — the replay/dev-console record, one line per event)
//! and the typed player channel (`Sim::player_messages` — what a human would
//! read). This diagnostic loads the shipped content, plays two resolved actions
//! (a melee bump and a Shield Bash), and prints each channel under its own
//! heading: the player channel shows one concise sentence per action, while the
//! raw channel still carries every diagnostic event line. A second section does
//! the same for a scheduled goblin that attacks from its `ActorTurnStart` script
//! hook while the player waits: the scripted resolution reaches the player
//! channel, and dropping nothing from the raw stream.
//!
//! Run with:
//! ```sh
//! cargo run -p tessera --example player_channel
//! ```

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use tessera::ScriptBridge;
use tessera::sim::{PlayerAction, Sim};
use tessera::sim_run::SimPack;
use tessera_core::ecs::{EntityBroker, Part};
use tessera_core::events::{PART_POSITION, Point, Position};
use tessera_core::world::World;
use tessera_core::zone::Zone;

/// A bordered demo room: every interior cell is floor.
fn demo_zone(width: usize, height: usize) -> Zone {
    let mut cells = vec!["terrain.floor".to_string(); width * height];
    for y in 0..height {
        for x in 0..width {
            let edge = x == 0 || y == 0 || x == width - 1 || y == height - 1;
            if edge {
                cells[y * width + x] = "terrain.wall".to_string();
            }
        }
    }
    Zone::from_cells("start", width, height, Point::new(1, 1), cells)
}

fn spawn_at(
    broker: &mut EntityBroker,
    world: &World,
    blueprint: &str,
    x: i32,
    y: i32,
) -> hecs::Entity {
    let entity = world
        .spawn_blueprint(blueprint, broker)
        .expect("spawn blueprint");
    broker
        .insert_part(
            entity,
            PART_POSITION,
            Box::new(Position { x, y }) as Box<dyn Part>,
        )
        .expect("position");
    entity
}

fn main() {
    let data = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let pack = SimPack::load(&data.join("base"), &data.join("mods")).expect("content pack");
    let world = pack.world();

    let broker = Arc::new(RwLock::new(EntityBroker::new()));
    let bridge = ScriptBridge::new(broker.clone());
    bridge.set_world(world.clone());
    let (player, goblin) = {
        let mut b = broker.write().unwrap();
        let player = spawn_at(&mut b, &world, "Knight", 2, 2);
        let goblin = spawn_at(&mut b, &world, "Goblin", 3, 2);
        (player, goblin)
    };
    let mut sim = Sim::from_shared(
        broker.clone(),
        Some(bridge),
        demo_zone(20, 10),
        player,
        None,
    );

    // A melee bump: moving into the goblin resolves as an attack.
    sim.submit_action(PlayerAction::Move { dx: 1, dy: 0 })
        .expect("attack");
    // A declarative ability: damage plus the stagger it applies.
    sim.use_ability_now("Ability_ShieldBash", goblin, None)
        .expect("bash");

    println!("player channel ({}):", sim.player_messages().len());
    for message in sim.player_messages() {
        println!("  [{}] {}", message.kind.label(), message.text);
    }
    println!();
    println!("raw channel ({}):", sim.log().len());
    for line in sim.log() {
        println!("  {line}");
    }

    // -- the scripted turn hook -------------------------------------------
    //
    // A scheduled goblin decides its turn in its `ActorTurnStart` script hook.
    // The player simply waits: the attack the hook dispatches must still reach
    // the player channel, and the raw stream keeps every diagnostic line.
    let broker = Arc::new(RwLock::new(EntityBroker::new()));
    let bridge = ScriptBridge::new(broker.clone());
    bridge.set_world(world.clone());
    let (player, goblin) = {
        let mut b = broker.write().unwrap();
        let player = spawn_at(&mut b, &world, "Knight", 2, 2);
        let goblin = spawn_at(&mut b, &world, "Goblin", 3, 2);
        (player, goblin)
    };
    let mut sim = Sim::from_shared(
        broker.clone(),
        Some(bridge),
        demo_zone(20, 10),
        player,
        Some(goblin),
    );
    sim.submit_action(PlayerAction::Wait).expect("wait");
    sim.submit_action(PlayerAction::Wait).expect("wait");

    println!();
    println!(
        "scripted hook — player channel ({}):",
        sim.player_messages().len()
    );
    for message in sim.player_messages() {
        println!("  [{}] {}", message.kind.label(), message.text);
    }
    println!();
    println!("scripted hook — raw channel ({}):", sim.log().len());
    for line in sim.log() {
        println!("  {line}");
    }
    println!();
    println!("scripted hook — player hp: {}", sim.player_health());
}
