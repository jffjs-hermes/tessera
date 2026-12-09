//! Headless, deterministic target-legality trace.
//!
//! Prints the native legal-target sets for a tiny authored room: a wall column
//! with one doorway cell, a chokepoint tag on that doorway, and a blocker
//! standing in the corridor. The trace shows
//!
//! 1. `adjacent` targets (Chebyshev 1, actor excluded);
//! 2. a `line` ray that stops at the first blocker;
//! 3. an `area` footprint enumerated row-major with entity-id ties;
//! 4. the hostile/friendly relation policies on the same room;
//! 5. the chokepoint veto content reads before a straight-line charge.
//!
//! No content pack, windowing or input is involved, and no randomness is
//! drawn, so the transcript is identical on every run.

use std::collections::{BTreeMap, BTreeSet};

use hecs::Entity;
use tessera_core::ecs::{EntityBroker, Part};
use tessera_core::events::{Health, PART_HEALTH, PART_POSITION, Point, Position, SimContext};
use tessera_core::kinds::AbilityTarget;
use tessera_core::rng::SimRng;
use tessera_core::targeting::{PART_TEAM, RelationPolicy, Team};
use tessera_core::zone::Zone;

fn spawn(broker: &mut EntityBroker, x: i32, y: i32, team: &str) -> Entity {
    let e = broker.spawn();
    broker
        .insert_part(
            e,
            PART_POSITION,
            Box::new(Position { x, y }) as Box<dyn Part>,
        )
        .unwrap();
    broker
        .insert_part(e, PART_HEALTH, Box::new(Health { hp: 10 }) as Box<dyn Part>)
        .unwrap();
    broker
        .insert_part(
            e,
            PART_TEAM,
            Box::new(Team {
                id: team.to_string(),
            }) as Box<dyn Part>,
        )
        .unwrap();
    e
}

fn zone() -> Zone {
    // 7x5: solid wall column at x = 6 with one doorway cell on row y = 2.
    let w = 7;
    let h = 5;
    let mut cells = vec!["terrain.floor".to_string(); w * h];
    for y in 0..h {
        if y != 2 {
            cells[y * w + 6] = "terrain.wall".to_string();
        }
    }
    let mut tags: BTreeMap<Point, BTreeSet<String>> = BTreeMap::new();
    tags.insert(
        Point::new(6, 2),
        ["chokepoint".to_string()].into_iter().collect(),
    );
    Zone::from_cells("trace", w, h, Point::new(1, 2), cells).with_cell_tags(tags)
}

fn print_ids(label: &str, ids: &[Entity]) {
    let list = ids
        .iter()
        .map(|e| format!("{}v{}", e.id(), e.to_bits().get() >> 32))
        .collect::<Vec<_>>()
        .join(", ");
    println!("{label}: [{list}]");
}

fn main() {
    let mut broker = EntityBroker::new();
    let knight = spawn(&mut broker, 1, 2, "knight");
    let ally = spawn(&mut broker, 1, 3, "knight");
    let blocker = spawn(&mut broker, 3, 2, "raider");
    let behind = spawn(&mut broker, 4, 2, "raider");
    let side = spawn(&mut broker, 2, 3, "raider");

    let ctx = SimContext::new(broker, zone(), SimRng::from_seed(7));
    println!(
        "room {}x{} start=({},{})",
        ctx.map.width, ctx.map.height, ctx.map.start.x, ctx.map.start.y
    );

    let adjacent = ctx
        .legal_targets(knight, AbilityTarget::Adjacent, None)
        .unwrap();
    print_ids("adjacent (hostile policy)", &adjacent);

    let line = ctx
        .legal_targets(
            knight,
            AbilityTarget::Line { range: 7 },
            Some(Point::new(6, 2)),
        )
        .unwrap();
    print_ids("line toward the doorway", &line);
    println!(
        "  ray cells: {:?} (stops at the first occupied cell)",
        ctx.line_cells(knight, Some(Point::new(6, 2)), 7).unwrap()
    );

    let area = ctx
        .legal_targets(
            knight,
            AbilityTarget::Area { radius: 1 },
            Some(Point::new(2, 2)),
        )
        .unwrap();
    print_ids("area radius 1 at (2,2)", &area);

    let friendly = ctx
        .legal_targets_filtered(
            knight,
            AbilityTarget::Adjacent,
            None,
            RelationPolicy::FRIENDLY,
        )
        .unwrap();
    print_ids("adjacent (friendly policy)", &friendly);

    println!(
        "chokepoint at (6,2): tag={} vetoes_charge={}",
        ctx.cell_tag(Point::new(6, 2), "chokepoint"),
        ctx.cell_blocked_by(Point::new(6, 2), &["chokepoint"])
    );
    println!(
        "open floor at (2,2): tag={} vetoes_charge={}",
        ctx.cell_tag(Point::new(2, 2), "chokepoint"),
        ctx.cell_blocked_by(Point::new(2, 2), &["chokepoint"])
    );

    println!(
        "legal targets (entity ids): knight={} ally={} blocker={} behind={} side={}",
        knight.id(),
        ally.id(),
        blocker.id(),
        behind.id(),
        side.id()
    );
}
