//! Behaviour tests for the native field-of-view primitive: recursive
//! shadowcasting over a zone's terrain grid.
//!
//! Every case is a small authored map with an asserted visible set, so a change
//! in the scan shows up as a concrete lit/occluded cell flipping rather than as
//! a percentage drifting. Nothing here loads content or scripts.

use std::collections::BTreeSet;

use tessera_core::events::Point;
use tessera_core::fov::{is_visible, visible_cells};
use tessera_core::zone::Zone;

const WALL: &str = "terrain.wall";
const FLOOR: &str = "terrain.floor";

/// Build a zone from ASCII rows: `#` is a wall, `.` (or anything else) is floor.
fn zone_from_rows(id: &str, rows: &[&str]) -> Zone {
    let height = rows.len();
    let width = rows.first().map(|r| r.len()).unwrap_or(0);
    let mut cells = Vec::with_capacity(width * height);
    for row in rows {
        assert_eq!(row.len(), width, "rows must be equal width");
        for ch in row.chars() {
            cells.push(if ch == '#' { WALL } else { FLOOR }.to_string());
        }
    }
    Zone::from_cells(id, width, height, Point::new(1, 1), cells)
}

/// An `w`x`h` room of plain floor with a solid wall border.
fn walled_room(w: usize, h: usize) -> Zone {
    let mut cells = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let edge = x == 0 || y == 0 || x == w - 1 || y == h - 1;
            cells.push(if edge { WALL } else { FLOOR }.to_string());
        }
    }
    Zone::from_cells("room", w, h, Point::new(1, 1), cells)
}

/// Two rooms split by a wall column at `x = 6`, joined by one doorway cell at
/// `(6, 3)`.
fn doorway_zone() -> Zone {
    zone_from_rows(
        "doorway",
        &[
            "#############",
            "#.....#.....#",
            "#.....#.....#",
            "#...........#",
            "#.....#.....#",
            "#.....#.....#",
            "#############",
        ],
    )
}

/// A room containing a wall stub, forming an L a viewer walks around.
fn corner_zone() -> Zone {
    zone_from_rows(
        "corner",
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
    )
}

fn points(cells: &[(i32, i32)]) -> BTreeSet<Point> {
    cells.iter().map(|&(x, y)| Point::new(x, y)).collect()
}

#[test]
fn origin_and_radius_bounds() {
    let zone = walled_room(11, 11);
    let origin = Point::new(5, 5);

    // Radius 0 is the viewer's own cell and nothing else.
    assert_eq!(
        visible_cells(&zone, origin, 0),
        points(&[(origin.x, origin.y)])
    );
    assert!(is_visible(&zone, origin, 0, origin));
    assert!(!is_visible(&zone, origin, 0, Point::new(6, 5)));

    // A radius larger than the map is legal and simply clips at the border:
    // nothing outside the grid is ever returned.
    let huge = visible_cells(&zone, origin, 64);
    assert!(huge.iter().all(|p| zone.in_bounds(p.x, p.y)));
    assert!(huge.contains(&Point::new(1, 1)));
    assert!(huge.contains(&Point::new(9, 9)));
    assert!(zone.is_opaque(0, 0), "the border stays a wall");

    // A viewer on the border never sees off the map either.
    let corner = visible_cells(&zone, Point::new(1, 1), 64);
    assert!(corner.iter().all(|p| zone.in_bounds(p.x, p.y)));
    assert!(corner.contains(&Point::new(9, 9)));

    // An origin off the map resolves to nothing: fail-closed, never a panic.
    assert!(visible_cells(&zone, Point::new(-1, 4), 5).is_empty());
    assert!(visible_cells(&zone, Point::new(11, 4), 5).is_empty());
    assert!(!is_visible(&zone, Point::new(4, -2), 5, Point::new(4, 4)));
}

#[test]
fn open_floor_lights_exactly_the_radius_disc() {
    // In an open room the scan must cover the whole disc — the eight octants
    // together tile the circle with no seam and no double-clipped slice.
    let zone = walled_room(17, 17);
    let origin = Point::new(8, 8);
    let radius = 4u32;
    let r2 = (radius * radius) as i32;
    let mut expected = BTreeSet::new();
    for y in 0..zone.height as i32 {
        for x in 0..zone.width as i32 {
            let (dx, dy) = (x - origin.x, y - origin.y);
            if dx * dx + dy * dy <= r2 {
                expected.insert(Point::new(x, y));
            }
        }
    }
    assert_eq!(visible_cells(&zone, origin, radius), expected);
}

#[test]
fn wall_faces_are_visible_and_hide_the_floor_behind_them() {
    let zone = doorway_zone();
    // Viewer in the left room, two rows above the doorway's sight line.
    let origin = Point::new(3, 1);
    let radius = 6;
    let seen = visible_cells(&zone, origin, radius);

    // The whole wall face is lit: a wall does not shadow itself.
    for y in 1..=5 {
        assert!(
            seen.contains(&Point::new(6, y)),
            "wall face (6,{y}) should be visible"
        );
    }
    // The floor directly behind the wall is not — except through the doorway
    // itself, whose cone the next test covers.
    for y in [1, 2, 5] {
        assert!(
            !seen.contains(&Point::new(7, y)),
            "floor (7,{y}) behind the wall should be dark"
        );
    }
    // Nor is the far room's interior.
    assert!(!seen.contains(&Point::new(10, 3)));
    assert!(!seen.contains(&Point::new(8, 5)));
}

#[test]
fn a_thick_wall_occludes_everything_behind_it() {
    let zone = zone_from_rows(
        "thick",
        &[
            "###########",
            "#....##...#",
            "#....##...#",
            "#....##...#",
            "#....##...#",
            "#....##...#",
            "###########",
        ],
    );
    let seen = visible_cells(&zone, Point::new(2, 3), 8);
    // Two cells thick: nothing past `x = 6` is lit, at any row.
    for y in 0..zone.height as i32 {
        for x in 7..zone.width as i32 {
            assert!(
                !seen.contains(&Point::new(x, y)),
                "({x},{y}) is fully behind a thick wall"
            );
        }
    }
    // The near wall face is lit.
    assert!(seen.contains(&Point::new(5, 3)));
}

#[test]
fn doorway_traversal_lights_both_sides_from_the_gap() {
    let zone = doorway_zone();
    let radius = 6;

    // Off the doorway's sight line: only a narrow cone gets through the gap.
    let before = visible_cells(&zone, Point::new(3, 1), radius);
    assert!(
        before.contains(&Point::new(6, 3)),
        "the doorway is see-through"
    );
    assert!(
        before.contains(&Point::new(7, 3)),
        "one cell past the gap is lit"
    );
    assert!(
        !before.contains(&Point::new(7, 1)),
        "the wall still blocks beside it"
    );

    // Standing in the doorway: both connected corridors light up.
    let in_gap = visible_cells(&zone, Point::new(6, 3), radius);
    assert!(in_gap.contains(&Point::new(2, 3)));
    assert!(in_gap.contains(&Point::new(10, 3)));
    assert!(in_gap.contains(&Point::new(10, 1)));
    assert!(in_gap.contains(&Point::new(2, 5)));

    // One cell past the doorway: the far room lights up and the room behind
    // the wall falls dark.
    let past = visible_cells(&zone, Point::new(8, 3), radius);
    assert!(past.contains(&Point::new(11, 3)));
    assert!(!past.contains(&Point::new(5, 1)));
    assert!(past.contains(&Point::new(6, 3)), "the gap stays visible");
}

#[test]
fn corridor_corner_blocks_the_far_leg_until_rounded() {
    let zone = corner_zone();
    let radius = 6;

    // From the near leg, beside the stub, the far leg down the right side is
    // dark, while the floor that wraps around the stub's end is lit.
    let near = visible_cells(&zone, Point::new(2, 6), radius);
    assert!(!near.contains(&Point::new(7, 5)), "far leg is dark");
    assert!(!near.contains(&Point::new(9, 4)), "far leg is dark");
    assert!(!near.contains(&Point::new(8, 3)), "far leg is dark");
    assert!(near.contains(&Point::new(6, 7)), "the peek cell is lit");
    assert!(
        near.contains(&Point::new(7, 7)),
        "wrapping the stub's end is lit"
    );

    // One cell along the bottom, the corner opens: the far leg lights up.
    let rounded = visible_cells(&zone, Point::new(2, 7), radius);
    assert!(rounded.contains(&Point::new(6, 6)), "far leg opens up");
    assert!(
        rounded.contains(&Point::new(7, 6)),
        "and a cell deeper in it"
    );
    assert!(
        !rounded.contains(&Point::new(6, 2)),
        "the upper leg stays around the corner"
    );
}

#[test]
fn corner_peek_and_diagonal_asymmetry_are_recorded() {
    // A single wall block: the canonical corner a viewer walks around.
    let zone = zone_from_rows(
        "block",
        &["......", "......", "......", "...#..", "......", "......"],
    );
    let radius = 6;

    // Peeking around the block: the cells past its corner are visible from
    // above-left, and they are visible as a wedge, not as a beam.
    assert!(is_visible(
        &zone,
        Point::new(1, 2),
        radius,
        Point::new(4, 3)
    ));
    assert!(is_visible(
        &zone,
        Point::new(1, 2),
        radius,
        Point::new(4, 4)
    ));

    // The known single-pass asymmetry, accepted on purpose and pinned here so
    // a later symmetry pass is a deliberate change: the viewer sees the cell
    // around the corner while that cell cannot see back.
    assert!(!is_visible(
        &zone,
        Point::new(4, 3),
        radius,
        Point::new(1, 2)
    ));
    assert!(!is_visible(
        &zone,
        Point::new(4, 4),
        radius,
        Point::new(1, 2)
    ));
    // Mirrored side of the same block, same one-way relationship.
    assert!(is_visible(
        &zone,
        Point::new(5, 2),
        radius,
        Point::new(2, 3)
    ));
    assert!(!is_visible(
        &zone,
        Point::new(2, 3),
        radius,
        Point::new(5, 2)
    ));
}

#[test]
fn unknown_terrain_is_opaque_and_blocks_sight() {
    let mut cells = vec![FLOOR.to_string(); 5 * 5];
    cells[2 * 5 + 2] = "terrain.unheard_of".to_string();
    let zone = Zone::from_cells("unknown", 5, 5, Point::new(0, 0), cells);

    assert!(zone.is_opaque(2, 2), "an unknown terrain id is opaque");
    assert!(!zone.is_opaque(1, 2), "plain floor is see-through");
    assert!(zone.is_opaque(-1, 2), "out of bounds is opaque");
    assert!(zone.is_opaque(5, 2), "out of bounds is opaque");

    let seen = visible_cells(&zone, Point::new(0, 2), 4);
    assert!(
        seen.contains(&Point::new(2, 2)),
        "the unknown cell's face is lit"
    );
    assert!(
        !seen.contains(&Point::new(3, 2)),
        "nothing shines through it"
    );
    assert!(
        !seen.contains(&Point::new(4, 2)),
        "the cell behind that is dark too"
    );
}

#[test]
fn visible_set_is_sorted_stable_and_repeatable() {
    let zone = doorway_zone();
    let origin = Point::new(5, 2);
    let radius = 7;

    let first = visible_cells(&zone, origin, radius);
    let second = visible_cells(&zone, origin, radius);
    assert_eq!(
        first, second,
        "same grid, origin and radius give equal sets"
    );

    // Iteration order is the set's own order, ascending by cell coordinate: a
    // caller that walks it draws the same frame every run.
    let ordered: Vec<Point> = first.iter().copied().collect();
    let mut sorted = ordered.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(ordered, sorted);
    assert_eq!(ordered.len(), first.len());

    // The per-cell query agrees with membership in the set, everywhere.
    for y in 0..zone.height as i32 {
        for x in 0..zone.width as i32 {
            let p = Point::new(x, y);
            assert_eq!(
                is_visible(&zone, origin, radius, p),
                first.contains(&p),
                "is_visible disagrees with the set at ({x},{y})"
            );
        }
    }
}

#[test]
fn radius_clips_the_visible_set() {
    let zone = walled_room(21, 21);
    let origin = Point::new(10, 10);
    for radius in 1..=9u32 {
        let seen = visible_cells(&zone, origin, radius);
        let r2 = (radius * radius) as i64;
        for p in &seen {
            let (dx, dy) = ((p.x - origin.x) as i64, (p.y - origin.y) as i64);
            assert!(
                dx * dx + dy * dy <= r2,
                "({},{}) is outside radius {radius}",
                p.x,
                p.y
            );
        }
        // The disc is not a square: a cell at full radius diagonally is out.
        assert!(!seen.contains(&Point::new(10 + radius as i32, 10 + radius as i32)));
    }
    // Growing the radius only ever adds cells.
    let small = visible_cells(&zone, origin, 3);
    let big = visible_cells(&zone, origin, 6);
    assert!(small.is_subset(&big));
}
