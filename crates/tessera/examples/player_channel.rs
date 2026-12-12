//! Headless diagnostic: the raw diagnostic stream and the player-facing message
//! channel, printed separately.
//!
//! The sim carries two ordered streams that must never swap content: the raw
//! event log (`Sim::log` — the replay/dev-console record, one line per event)
//! and the typed player channel (`Sim::player_messages` — what a human would
//! read). This diagnostic plays a short scripted prefix, prints each channel
//! under its own heading, then appends a couple of player messages and proves
//! the raw channel did not move a byte.
//!
//! In the current increment nothing populates the channel yet, so it prints
//! empty while the raw transcript keeps every line it always had.
//!
//! Run with:
//! ```sh
//! cargo run -p tessera --example player_channel
//! ```

use tessera::player_log::{ActorRef, MessageKind, PlayerMessage};
use tessera::sim::{PlayerAction, Sim};
use tessera_core::ecs::{EntityBroker, Part};
use tessera_core::events::{PART_POSITION, Point, Position};
use tessera_core::turns::{ActorEnergy, PART_ENERGY};
use tessera_core::zone::Zone;

/// A bordered demo room: every interior cell is floor, so each scripted step is
/// a handled move and the transcript carries more than one line shape.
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

/// One scheduled player standing at the room's start tile.
fn fixture() -> Sim {
    let mut broker = EntityBroker::new();
    let player = broker.spawn();
    broker
        .insert_part(player, PART_ENERGY, Box::new(ActorEnergy::new(100)))
        .unwrap();
    broker
        .insert_part(
            player,
            PART_POSITION,
            Box::new(Position { x: 1, y: 1 }) as Box<dyn Part>,
        )
        .unwrap();
    let mut sim = Sim::new(broker, demo_zone(12, 8), player);
    // The harness logs nothing at construction; start from a clean transcript.
    sim.log.clear();
    sim
}

/// The scripted prefix: two steps east, a wait, then a step back west.
fn script() -> [PlayerAction; 4] {
    [
        PlayerAction::Move { dx: 1, dy: 0 },
        PlayerAction::Move { dx: 1, dy: 0 },
        PlayerAction::Wait,
        PlayerAction::Move { dx: -1, dy: 0 },
    ]
}

fn print_channel(title: &str, lines: &[String]) {
    println!("{title} ({}):", lines.len());
    if lines.is_empty() {
        println!("  (empty)");
    }
    for line in lines {
        println!("  {line}");
    }
}

fn main() {
    let mut sim = fixture();
    for action in script() {
        sim.submit_action(action).expect("scripted action");
    }

    // The two channels, each on its own.
    print_channel("raw channel", sim.log());

    let player_lines: Vec<String> = sim
        .player_messages()
        .iter()
        .map(|m| format!("[{}] {}", m.kind.label(), m.text))
        .collect();
    print_channel("player channel", &player_lines);
    if sim.player_messages().is_empty() {
        println!("  (no projection populates the player channel in this increment)");
    }

    // The seam, exercised live: appending player messages must leave the raw
    // transcript exactly as it was, line for line and in order.
    let raw_before: Vec<String> = sim.log().to_vec();
    let player = sim.player_entity();
    sim.push_player_message(
        PlayerMessage::new(MessageKind::Movement, "You step east.")
            .with_actor(ActorRef::from_entity(player, "You")),
    );
    sim.push_player_message(PlayerMessage::new(MessageKind::System, "You wait."));
    println!(
        "seam check: appended {} player messages, raw channel unchanged: {}",
        sim.player_messages().len(),
        sim.log() == raw_before.as_slice()
    );
    println!(
        "status hp={} player_turns={} position=({},{})",
        sim.player_health(),
        sim.player_turns_public(),
        sim.position().0,
        sim.position().1
    );
}
