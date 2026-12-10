//! Deterministic native field of view: recursive shadowcasting.
//!
//! This module owns line-of-sight over a [`Zone`]'s terrain grid. It answers two
//! questions and nothing else:
//!
//! - [`visible_cells`] — every cell a viewer at `origin` can see within
//!   `radius`, as a sorted [`BTreeSet<Point>`];
//! - [`is_visible`] — whether one specific cell is visible from `origin`.
//!
//! # Determinism
//!
//! The scan is integer-only: cell bounds are compared as rational slopes
//! (`numerator / denominator` cross-multiplied in `i64`), never as floats, so
//! there is no rounding mode, no `sqrt`, and no RNG anywhere in the scan. For a
//! fixed terrain grid, origin and radius the result is a pure function — two
//! calls always produce equal sets. The output is a [`BTreeSet`], so iteration
//! order is `Point`'s derived order (`x`, then `y`): stable across runs and
//! platforms without relying on hashing (the simulation code ban on
//! `HashMap`/`HashSet` applies here too).
//!
//! # Geometry
//!
//! - Eight octants are scanned in fixed order `0..8`, each mirrored around the
//!   viewer by a fixed integer transform. The order is not observable in the
//!   returned set, but it is fixed so a future trace is byte-stable.
//! - A cell is visible iff it is within squared Euclidean radius
//!   (`dx² + dy² <= r²`) and not occluded by the terrain in front of it.
//! - Opacity is [`Zone::is_opaque`]: `terrain.wall` blocks sight, an
//!   out-of-bounds cell blocks sight, and any terrain id the sight rules do not
//!   know blocks sight (fail-closed).
//! - A wall is visible when the scan reaches it — the scan stops propagation
//!   *beyond* the wall, it does not shadow the wall itself. That gives the
//!   expected "wall faces lit, space behind them dark" look.
//! - Radius is clipped at the zone edge: out-of-bounds cells are never returned
//!   and there is no line of sight across a zone boundary.
//!
//! # Ownership boundary
//!
//! Line of sight and the visible set are native: the scan is allocation-free
//! (apart from the set `visible_cells` returns and fills), makes no script
//! calls, dispatches no events, mutates nothing, and holds no policy. Detection
//! policy — who reacts to what they can see, from what distance, with which
//! alertness — belongs to scripts and consumes these two functions.
//!
//! The single-pass scan is source-centric, so it is asymmetric on some
//! diagonal fixtures (a viewer can see past a corner while the cell behind the
//! corner cannot see back). That is the standard roguelike look and is pinned
//! by a test rather than patched over.

use std::collections::BTreeSet;

use crate::events::Point;
use crate::zone::Zone;

/// Sight radius a viewer gets when its blueprint carries no explicit radius.
///
/// The per-viewer radius is blueprint data (a `Sight` part); this constant is
/// only the fallback so every positioned entity still has a well-defined,
/// deterministic reach, including entities spawned before content authors a
/// radius for them.
pub const DEFAULT_SIGHT_RADIUS: u32 = 8;

/// Upper bound on any viewer's sight radius.
///
/// The radius is authored content, so it is clamped rather than trusted: a
/// hostile or mistyped blueprint value cannot turn one per-actor sight query
/// into a whole-map scan.
pub const MAX_SIGHT_RADIUS: u32 = 48;

/// Clamp an authored sight radius into `[0, MAX_SIGHT_RADIUS]`.
///
/// Radius zero is legal: the viewer sees only its own cell.
pub fn clamp_sight_radius(radius: u32) -> u32 {
    radius.min(MAX_SIGHT_RADIUS)
}

/// The eight octant reflections as `(xx, xy, yx, yy)`: a scan cell at lateral
/// offset `dx` (`<= 0`) and depth `d` (`> 0`) maps to
/// `(origin.x + dx*xx - d*xy, origin.y + dx*yx - d*yy)`.
///
/// Fixed order `0..8`. Each octant covers one eighth of the disc; together they
/// cover the full circle (pinned by the open-room test).
const OCTANTS: [(i32, i32, i32, i32); 8] = [
    (1, 0, 0, 1),
    (0, 1, 1, 0),
    (0, -1, 1, 0),
    (-1, 0, 0, 1),
    (-1, 0, 0, -1),
    (0, -1, -1, 0),
    (0, 1, -1, 0),
    (1, 0, 0, -1),
];

/// A rational scan slope with a strictly positive denominator.
///
/// Slopes only ever get compared, so the exact representation does not matter as
/// long as the comparison is exact: cross-multiplication in `i64` keeps the
/// integer discipline (no float compare, no rounding) and cannot overflow for
/// the tiny denominators a radius-sized scan produces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Slope {
    num: i64,
    den: i64,
}

impl Slope {
    /// A slope `num / den`. `den` must be positive.
    const fn new(num: i64, den: i64) -> Self {
        debug_assert!(den > 0);
        Self { num, den }
    }
}

impl PartialOrd for Slope {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Slope {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Both denominators are positive, so this is exactly `num/den <=> num/den`.
        (self.num * other.den).cmp(&(other.num * self.den))
    }
}

/// Every cell of `zone` visible from `origin` within `radius`, sorted.
///
/// `radius` is an integer number of cells (squared Euclidean extent, so the lit
/// area reads as a disc, not a square). `radius == 0` returns just the origin.
/// The origin cell is always visible when `origin` is on the grid, and an origin
/// outside the grid returns an empty set — a viewer is never resolved from off
/// the map.
pub fn visible_cells(zone: &Zone, origin: Point, radius: u32) -> BTreeSet<Point> {
    let mut out = BTreeSet::new();
    if !zone.in_bounds(origin.x, origin.y) {
        return out;
    }
    out.insert(origin);
    // The sink never asks to stop, so the scan always runs to completion.
    let _ = scan_all(zone, origin, radius, &mut |p: Point| {
        out.insert(p);
        true
    });
    out
}

/// Whether the single cell `target` is visible from `origin` within `radius`.
///
/// Equivalent to `visible_cells(zone, origin, radius).contains(&target)`, but it
/// walks the same shadowcast directly and stops as soon as the target is
/// reached, so the per-cell query used by detection costs no set allocation.
pub fn is_visible(zone: &Zone, origin: Point, radius: u32, target: Point) -> bool {
    if !zone.in_bounds(origin.x, origin.y) {
        return false;
    }
    if target == origin {
        return true;
    }
    let mut found = false;
    let _ = scan_all(zone, origin, radius, &mut |p: Point| {
        if p == target {
            found = true;
            false
        } else {
            true
        }
    });
    found
}

/// Run all eight octant scans, feeding each visible cell to `mark`.
///
/// `mark` returning `false` aborts the whole scan (the early-exit path for
/// [`is_visible`]); the return value is `false` in that case.
fn scan_all(zone: &Zone, origin: Point, radius: u32, mark: &mut dyn FnMut(Point) -> bool) -> bool {
    let radius_sq = (radius as i64) * (radius as i64);
    for (octant, &(xx, xy, yx, yy)) in OCTANTS.iter().enumerate() {
        let ok = scan_octant(
            zone,
            origin,
            radius,
            radius_sq,
            octant,
            (xx, xy, yx, yy),
            Slope::new(1, 1),
            Slope::new(0, 1),
            1,
            mark,
        );
        if !ok {
            return false;
        }
    }
    true
}

/// Recursive shadowcast of one octant.
///
/// The angular window still being scanned is `[end, start]` — `start` is the
/// bound nearest the octant's diagonal, `end` the bound nearest its axis. The
/// window shrinks as opaque cells are met; a run of opaque cells spawns a nested
/// scan for the rows behind it, which is what makes the shadow a cone rather
/// than a column. Rows are walked outward from the viewer's cell, so `depth`
/// increases monotonically and the scan terminates.
#[allow(clippy::too_many_arguments)]
fn scan_octant(
    zone: &Zone,
    origin: Point,
    radius: u32,
    radius_sq: i64,
    octant: usize,
    axes: (i32, i32, i32, i32),
    start: Slope,
    end: Slope,
    first_row: u32,
    mark: &mut dyn FnMut(Point) -> bool,
) -> bool {
    let (xx, xy, yx, yy) = axes;
    debug_assert!(octant < OCTANTS.len());
    let mut start = start;
    if start < end {
        return true;
    }
    for depth in first_row..=radius {
        let d = depth as i64;
        let mut blocked = false;
        let mut shadow_start = start;
        // Columns of a row, from the octant's diagonal side (dx == -depth)
        // toward its axis (dx == 0).
        let mut dx = -d as i32 - 1;
        while dx < 0 {
            dx += 1;
            // Angular extent of this cell, as slopes in the octant's frame.
            let cell_start = Slope::new(1 - 2 * dx as i64, 2 * d - 1);
            let cell_end = Slope::new(-2 * dx as i64 - 1, 2 * d + 1);
            if start < cell_end {
                continue; // entirely inside the shadow already cast
            }
            if end > cell_start {
                break; // past the far edge of the window
            }
            let p = Point::new(
                origin.x + dx * xx - d as i32 * xy,
                origin.y + dx * yx - d as i32 * yy,
            );
            let within_radius = (dx as i64) * (dx as i64) + d * d <= radius_sq;
            if within_radius && zone.in_bounds(p.x, p.y) && !mark(p) {
                return false;
            }
            let opaque = zone.is_opaque(p.x, p.y);
            if blocked {
                if opaque {
                    // The shadow cone keeps growing across the opaque run.
                    shadow_start = cell_end;
                    continue;
                }
                blocked = false;
                start = shadow_start;
            } else if opaque && depth < radius {
                blocked = true;
                if !scan_octant(
                    zone,
                    origin,
                    radius,
                    radius_sq,
                    octant,
                    axes,
                    start,
                    cell_start,
                    depth + 1,
                    mark,
                ) {
                    return false;
                }
                shadow_start = cell_end;
            }
        }
        if blocked {
            // The opaque run reached the octant's axis, so every deeper row on
            // this side of the axis is behind it.
            break;
        }
    }
    true
}
