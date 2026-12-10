//! Headless, deterministic field-of-view preview.
//!
//! Renders two small authored maps — a wall with a doorway and a corridor
//! corner — as seen from a few viewer positions, using the native shadowcast
//! primitive directly. Nothing else is involved: no content pack, no windowing,
//! no scripts, no randomness. The transcript is identical on every run.
//!
//! Legend: `@` viewer, `.` visible floor, `#` visible wall, `,` unseen floor,
//! `x` unseen wall.
//!
//! Run with:
//!
//! ```text
//! cargo run -p tessera-core --example fov_preview
//! ```

use std::collections::BTreeSet;

use tessera_core::events::Point;
use tessera_core::fov::visible_cells;
use tessera_core::zone::Zone;

const WALL: &str = "terrain.wall";
const FLOOR: &str = "terrain.floor";

/// Build a zone from ASCII rows: `#` is wall, anything else is floor.
fn zone_from_rows(id: &str, rows: &[&str]) -> Zone {
    let height = rows.len();
    let width = rows.first().map(|r| r.len()).unwrap_or(0);
    let mut cells = Vec::with_capacity(width * height);
    for row in rows {
        assert_eq!(row.len(), width, "every row must have the same width");
        for ch in row.chars() {
            cells.push(if ch == '#' { WALL } else { FLOOR }.to_string());
        }
    }
    Zone::from_cells(id, width, height, Point::new(1, 1), cells)
}

/// One rendered frame: the map lit from `origin` with `radius`.
fn render(zone: &Zone, origin: Point, radius: u32) -> String {
    let seen = visible_cells(zone, origin, radius);
    let mut out = String::new();
    for y in 0..zone.height as i32 {
        for x in 0..zone.width as i32 {
            let p = Point::new(x, y);
            let visible = seen.contains(&p);
            let opaque = zone.is_opaque(x, y);
            out.push(if p == origin {
                '@'
            } else {
                match (visible, opaque) {
                    (true, false) => '.',
                    (true, true) => '#',
                    (false, false) => ',',
                    (false, true) => 'x',
                }
            });
        }
        out.push('\n');
    }
    out
}

fn frame(title: &str, zone: &Zone, origin: Point, radius: u32) {
    let seen = visible_cells(zone, origin, radius);
    println!("== {title} ==");
    println!("viewer ({}, {}), radius {radius}", origin.x, origin.y);
    print!("{}", render(zone, origin, radius));
    println!("visible cells: {}", seen.len());
    let first: Vec<String> = seen
        .iter()
        .take(6)
        .map(|p| format!("({},{})", p.x, p.y))
        .collect();
    println!("first six in set order: {}", first.join(" "));
    let ordered: BTreeSet<Point> = seen.clone();
    println!(
        "move into the wall vs around it: set is stable = {}",
        ordered == visible_cells(zone, origin, radius)
    );
    println!();
}

fn main() {
    // A wall between two rooms with a single-cell doorway on the middle row.
    let doorway = zone_from_rows(
        "preview-doorway",
        &[
            "#############",
            "#.....#.....#",
            "#.....#.....#",
            "#...........#",
            "#.....#.....#",
            "#.....#.....#",
            "#############",
        ],
    );
    // Frame 1: before the wall, off the doorway's sight line — only the wall
    // face is lit, the far room stays dark.
    frame("doorway: before the wall", &doorway, Point::new(3, 1), 6);
    // Frame 2: standing in the doorway — both rooms light up along the sight
    // line, the wall itself stays solid everywhere else.
    frame("doorway: standing in it", &doorway, Point::new(6, 3), 6);
    // Frame 3: one cell past the doorway — the far room lights up, the near
    // room falls behind the wall.
    frame("doorway: one cell past", &doorway, Point::new(8, 3), 6);

    // A corridor corner: a wall stub creates an L. From one leg of the L the
    // far leg is dark; a single diagonal cell peeks around the corner.
    let corner = zone_from_rows(
        "preview-corner",
        &[
            "###########",
            "#.........#",
            "#.........#",
            "#.........#",
            "#....#....#",
            "#....#....#",
            "#....#....#",
            "#.........#",
            "###########",
        ],
    );
    frame("corner: near the stub", &corner, Point::new(2, 6), 6);
    frame("corner: rounded by one cell", &corner, Point::new(2, 7), 6);
}
