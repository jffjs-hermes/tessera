//! Targeting mode: the aim cursor and the entity selection a ranged or melee
//! ability needs before it can be used, plus the cells that preview them.
//!
//! Everything here is a pure function of (cursor state, native preview). The
//! legal set, the ray and the footprint come from the native queries through
//! [`UiSnapshot`](super::snapshot::UiSnapshot)'s source —
//! `Sim::target_preview` — never from arithmetic in this module: the UI's whole
//! contribution is a slot index, one entity id taken from the native set, and an
//! aim cell. It computes no range, radius, hit, cost or timing.
//!
//! A confirm whose legal set is empty submits nothing: the same query that drew
//! the preview returns no target, so the use is refused before a turn is spent.
//! `Esc` leaves the mode without submitting anything.

use hecs::Entity;
use tessera_core::events::Point;
use tessera_core::kinds::AbilityTarget;
use tessera_core::targeting::TargetPreview;
use tessera_render::Cell;
use tessera_render::atlas::Atlas;

use super::panel;
use super::state::UiKey;

/// The glyph painted on every cell the aim query walks.
pub const FOOTPRINT_CHAR: char = '·';
/// The glyph painted on the entity a confirm would use the ability on.
pub const TARGET_CHAR: char = 'X';
/// The glyph painted on the aim cursor's cell.
pub const CURSOR_CHAR: char = '+';

/// Aim-cursor glyph color.
pub const FOOTPRINT_FG: [f32; 4] = [0.80, 0.68, 0.30, 1.0];
/// Targeted-entity glyph color.
pub const TARGET_FG: [f32; 4] = [0.95, 0.36, 0.36, 1.0];
/// Cursor-cell glyph color.
pub const CURSOR_FG: [f32; 4] = [0.95, 0.95, 1.0, 1.0];
/// Background the preview cells are painted on, so they stay legible over any
/// terrain color.
const PREVIEW_BG: [f32; 4] = [0.11, 0.12, 0.16, 1.0];

/// One open targeting session: which bar slot, its declared mode, the aim cell
/// and (for the entity-select modes) the position inside the legal set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Targeting {
    /// Slot index in the granted ability list (the use's `index`).
    pub slot: usize,
    /// The ability's declared targeting mode.
    pub mode: AbilityTarget,
    /// The aim cell; starts on the actor's own cell.
    pub cursor: Point,
    /// Position inside the legal set for the entity-select modes.
    pub selected: usize,
}

impl Targeting {
    /// Open a session for `slot`/`mode` with the cursor parked on the actor.
    pub fn new(slot: usize, mode: AbilityTarget, origin: Point) -> Self {
        Self {
            slot,
            mode,
            cursor: origin,
            selected: 0,
        }
    }

    /// Whether a movement key moves the aim cell (the `line`/`area` modes)
    /// rather than cycling the legal set (the `adjacent` mode).
    pub fn moves_cursor(&self) -> bool {
        matches!(
            self.mode,
            AbilityTarget::Line { .. } | AbilityTarget::Area { .. }
        )
    }

    /// The aim cell this mode submits, if it submits one at all (the
    /// `adjacent` mode targets an entity and carries no cell).
    pub fn aim(&self) -> Option<Point> {
        self.moves_cursor().then_some(self.cursor)
    }
}

/// What one key did to an open targeting session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetStep {
    /// Stay in the mode with the updated cursor state.
    Keep(Targeting),
    /// Submit this use and return to play.
    Submit {
        /// Slot index in the granted ability list.
        index: u16,
        /// The entity the use names.
        target: Entity,
        /// The aim cell for the ranged modes.
        at: Option<Point>,
    },
    /// Leave the mode without submitting anything.
    Cancel,
}

/// Resolve one key against the open session and the native preview of its
/// current aim cell.
pub fn step(targeting: &Targeting, key: UiKey, preview: &TargetPreview) -> TargetStep {
    let mut t = *targeting;
    match key {
        UiKey::Cancel => TargetStep::Cancel,
        UiKey::Move(dx, dy) => {
            if t.moves_cursor() {
                t.cursor = Point::new(t.cursor.x + dx, t.cursor.y + dy);
            } else {
                t.selected = cycle(t.selected, preview.legal.len(), dx + dy);
            }
            TargetStep::Keep(t)
        }
        UiKey::Confirm => {
            let pick = preview.legal.get(t.selected).map(|(e, _)| *e);
            match pick {
                // A confirm with an empty legal set is refused: the same query
                // that drew the preview found nothing to use the ability on.
                None => TargetStep::Keep(t),
                Some(target) => TargetStep::Submit {
                    index: t.slot as u16,
                    target,
                    at: t.aim(),
                },
            }
        }
        _ => TargetStep::Keep(t),
    }
}

/// Move `selected` by one step inside `len` rows, wrapping at both ends. A
/// negative step (`up`/`left`) walks backwards through the targeting order.
fn cycle(selected: usize, len: usize, step: i32) -> usize {
    if len == 0 {
        return 0;
    }
    let len_i = len as i32;
    let next = (selected as i32 + step.signum()).rem_euclid(len_i);
    next as usize
}

/// The preview cells drawn over the world viewport: the cells the aim query
/// walks, the entity a confirm would hit, and the cursor itself.
pub fn preview_cells(targeting: &Targeting, preview: &TargetPreview, atlas: &Atlas) -> Vec<Cell> {
    let mut out = Vec::with_capacity(preview.cells.len() + 2);
    let hit = preview.legal.get(targeting.selected).map(|(_, cell)| *cell);
    for cell in &preview.cells {
        out.push(panel::cell(
            cell.x as u32,
            cell.y as u32,
            FOOTPRINT_CHAR,
            FOOTPRINT_FG,
            PREVIEW_BG,
            atlas,
        ));
    }
    if let Some(cell) = hit {
        out.push(panel::cell(
            cell.x as u32,
            cell.y as u32,
            TARGET_CHAR,
            TARGET_FG,
            PREVIEW_BG,
            atlas,
        ));
    }
    if targeting.moves_cursor() {
        out.push(panel::cell(
            targeting.cursor.x as u32,
            targeting.cursor.y as u32,
            CURSOR_CHAR,
            CURSOR_FG,
            PREVIEW_BG,
            atlas,
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preview(legal: &[(Entity, Point)], cells: &[Point]) -> TargetPreview {
        TargetPreview {
            origin: Some(Point::new(2, 2)),
            cells: cells.to_vec(),
            legal: legal.to_vec(),
        }
    }

    fn entity(bits: u64) -> Entity {
        // hecs packs the generation in the high half; a live-shaped id needs a
        // non-zero generation.
        Entity::from_bits((1u64 << 32) | bits).expect("entity bits")
    }

    #[test]
    fn a_confirm_submits_the_selected_legal_entity() {
        let a = entity(1);
        let b = entity(2);
        let p = preview(
            &[(a, Point::new(3, 2)), (b, Point::new(3, 3))],
            &[Point::new(3, 2), Point::new(3, 3)],
        );
        let t = Targeting::new(0, AbilityTarget::Adjacent, Point::new(2, 2));
        let TargetStep::Submit { index, target, at } = step(&t, UiKey::Confirm, &p) else {
            panic!("a confirm with a legal target must submit");
        };
        assert_eq!((index, target, at), (0, a, None));

        // Moving down walks the legal set in the order it was enumerated.
        let TargetStep::Keep(next) = step(&t, UiKey::Move(0, 1), &p) else {
            panic!("a movement key must keep targeting");
        };
        assert_eq!(next.selected, 1);
        let TargetStep::Submit { target, .. } = step(&next, UiKey::Confirm, &p) else {
            panic!("the second entity must submit");
        };
        assert_eq!(target, b);
    }

    #[test]
    fn cycling_wraps_in_both_directions() {
        assert_eq!(cycle(0, 3, 1), 1);
        assert_eq!(cycle(2, 3, 1), 0);
        assert_eq!(cycle(0, 3, -1), 2);
        // An empty set always selects its first (nonexistent) row.
        assert_eq!(cycle(0, 0, 1), 0);
    }

    #[test]
    fn an_empty_legal_set_refuses_the_confirm_without_submitting() {
        let t = Targeting::new(4, AbilityTarget::Line { range: 5 }, Point::new(2, 2));
        let empty = preview(&[], &[]);
        assert_eq!(
            step(&t, UiKey::Confirm, &empty),
            TargetStep::Keep(t),
            "a refused confirm keeps the mode open and submits nothing"
        );
    }

    #[test]
    fn ranged_modes_move_the_cursor_and_carry_it_as_the_aim_cell() {
        let enemy = entity(7);
        let t = Targeting::new(2, AbilityTarget::Line { range: 5 }, Point::new(2, 2));
        let TargetStep::Keep(moved) = step(&t, UiKey::Move(1, 0), &preview(&[], &[])) else {
            panic!("a movement key must keep targeting");
        };
        assert_eq!(moved.cursor, Point::new(3, 2));
        assert_eq!(moved.aim(), Some(Point::new(3, 2)));
        // The confirm submits the first entity in native order plus the cursor
        // cell, regardless of how far the cursor has moved.
        let p = preview(&[(enemy, Point::new(4, 2))], &[Point::new(4, 2)]);
        let TargetStep::Submit { target, at, .. } = step(&moved, UiKey::Confirm, &p) else {
            panic!("a legal ranged aim must submit");
        };
        assert_eq!((target, at), (enemy, Some(Point::new(3, 2))));
    }

    #[test]
    fn esc_leaves_the_mode_and_a_user_mode_carries_no_aim() {
        let t = Targeting::new(0, AbilityTarget::Adjacent, Point::new(2, 2));
        assert_eq!(
            step(&t, UiKey::Cancel, &preview(&[], &[])),
            TargetStep::Cancel
        );
        let user = Targeting::new(1, AbilityTarget::User, Point::new(2, 2));
        assert!(!user.moves_cursor());
        assert_eq!(user.aim(), None);
    }

    #[test]
    fn the_preview_paints_footprint_target_and_cursor_cells() {
        let atlas = Atlas::build(&crate::ui::ui_chars());
        let enemy = entity(3);
        let t = Targeting::new(0, AbilityTarget::Area { radius: 1 }, Point::new(4, 2));
        let p = preview(
            &[(enemy, Point::new(4, 2))],
            &[Point::new(3, 2), Point::new(4, 2)],
        );
        let cells = preview_cells(&t, &p, &atlas);
        let glyph_at = |x: u32, y: u32| {
            cells
                .iter()
                .rev()
                .find(|c| (c.x, c.y) == (x, y))
                .map(|c| c.glyph)
        };
        assert_eq!(glyph_at(3, 2), Some(atlas.slot(FOOTPRINT_CHAR)));
        // The targeted entity is painted over the footprint, and the cursor is
        // a third, distinct glyph.
        assert_eq!(glyph_at(4, 2), Some(atlas.slot(CURSOR_CHAR)));
        let p2 = preview(&[(enemy, Point::new(3, 2))], &[Point::new(3, 2)]);
        let cells = preview_cells(&t, &p2, &atlas);
        let hit = cells
            .iter()
            .rev()
            .find(|c| (c.x, c.y) == (3, 2))
            .map(|c| c.glyph);
        assert_eq!(hit, Some(atlas.slot(TARGET_CHAR)));
    }

    #[test]
    fn an_adjacent_preview_marks_the_selected_entity_without_a_cursor() {
        let atlas = Atlas::build(&crate::ui::ui_chars());
        let a = entity(1);
        let b = entity(2);
        let t = Targeting {
            slot: 0,
            mode: AbilityTarget::Adjacent,
            cursor: Point::new(2, 2),
            selected: 1,
        };
        let p = preview(
            &[(a, Point::new(3, 2)), (b, Point::new(3, 3))],
            &[Point::new(3, 2), Point::new(3, 3)],
        );
        let cells = preview_cells(&t, &p, &atlas);
        assert!(
            !cells.iter().any(|c| c.glyph == atlas.slot(CURSOR_CHAR)),
            "the entity-select mode paints no aim cursor"
        );
        let marked: Vec<(u32, u32)> = cells
            .iter()
            .filter(|c| c.glyph == atlas.slot(TARGET_CHAR))
            .map(|c| (c.x, c.y))
            .collect();
        assert_eq!(marked, vec![(3, 3)], "only the selected entity is marked");
    }
}
