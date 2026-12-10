//! The screen shell: world viewport cells plus the native HUD panel and the
//! persistent message-log column, composed into one frame of cells.
//!
//! [`compose`] is a pure function of (world cells, snapshot): every cell of the
//! screen grid is emitted exactly once, in row-major order, so the frame is
//! always fully painted and two redraws of an unchanged snapshot are identical.
//! The world cells keep their own coordinates — the viewport sits at the
//! screen's top-left corner and nothing is re-indexed.

use tessera_render::Cell;
use tessera_render::atlas::Atlas;

use super::dialog::{DialogView, panel_cells};
use super::layout::{
    HUD_ROW, LOG_RECT, PANEL_RECT, SCREEN_H, SCREEN_W, SLOT_COUNT, SLOT_ROW, SLOT_STATE_ROW,
    SLOT_W, STATUS_ROW, WORLD_RECT,
};
use super::panel::{self, DIM, PANEL_BG, TEXT};
use super::snapshot::UiSnapshot;

/// Compose one full screen frame: the world cells first, then the log column
/// and the bottom panel over their own regions.
pub fn compose(world: &[Cell], snapshot: &UiSnapshot, atlas: &Atlas) -> Vec<Cell> {
    compose_layers(world, snapshot, None, &[], atlas)
}

/// Compose the frame with the aim preview painted over the world viewport: the
/// preview cells are overlay cells, so they never touch the log column or the
/// bottom panel.
pub fn compose_targeting(
    world: &[Cell],
    snapshot: &UiSnapshot,
    preview: &[Cell],
    atlas: &Atlas,
) -> Vec<Cell> {
    compose_layers(world, snapshot, None, preview, atlas)
}

/// Compose the frame with an open dialog panel drawn over it. The panel covers
/// only its own rectangle — the world, the log and the HUD stay visible around
/// it, which is the point of an overlay rather than a separate screen.
pub fn compose_with_panel(
    world: &[Cell],
    snapshot: &UiSnapshot,
    panel_view: &DialogView,
    atlas: &Atlas,
) -> Vec<Cell> {
    compose_layers(world, snapshot, Some(panel_view), &[], atlas)
}

fn compose_layers(
    world: &[Cell],
    snapshot: &UiSnapshot,
    panel_view: Option<&DialogView>,
    overlay: &[Cell],
    atlas: &Atlas,
) -> Vec<Cell> {
    let mut frame: Vec<Option<Cell>> = vec![None; (SCREEN_W * SCREEN_H) as usize];
    let mut put = |c: Cell| {
        if c.x < SCREEN_W && c.y < SCREEN_H {
            frame[(c.y * SCREEN_W + c.x) as usize] = Some(c);
        }
    };
    for c in world {
        // World cells belong to the viewport; anything outside it is not drawn
        // over the panels.
        if WORLD_RECT.contains(c.x, c.y) {
            put(*c);
        }
    }
    for c in overlay {
        if WORLD_RECT.contains(c.x, c.y) {
            put(*c);
        }
    }
    for c in log_cells(snapshot, atlas) {
        put(c);
    }
    for c in hud_cells(snapshot, atlas) {
        put(c);
    }
    if let Some(view) = panel_view {
        for c in panel_cells(view, atlas) {
            put(c);
        }
    }
    frame
        .into_iter()
        .enumerate()
        .map(|(i, c)| {
            c.unwrap_or_else(|| {
                let (x, y) = (i as u32 % SCREEN_W, i as u32 / SCREEN_W);
                panel::cell(x, y, ' ', TEXT, PANEL_BG, atlas)
            })
        })
        .collect()
}

/// The bottom panel: HP bar and stat summary, status chips and the wind-up
/// indicator, then the ability slots with their resource readouts.
fn hud_cells(snapshot: &UiSnapshot, atlas: &Atlas) -> Vec<Cell> {
    let mut out = panel::panel(PANEL_RECT, "TESSERA", atlas);
    let p = &snapshot.player;

    let hp_text = format!("HP {}/{}", p.hp, p.max_hp);
    out.extend(panel::text_line(
        2, HUD_ROW, 10, &hp_text, TEXT, PANEL_BG, atlas,
    ));
    let ratio = if p.max_hp > 0 {
        p.hp as f64 / p.max_hp as f64
    } else {
        0.0
    };
    out.extend(panel::bar(
        13,
        HUD_ROW,
        18,
        ratio,
        panel::BAR_FG,
        panel::BAR_BG,
        atlas,
    ));
    let stats = format!(
        "Lv {}  Acc {}  Dodge {}  Def {}  Spd {}",
        p.level,
        p.derived("accuracy"),
        p.derived("dodge"),
        p.derived("defense"),
        p.derived("speed"),
    );
    out.extend(panel::text_line(
        32, HUD_ROW, 52, &stats, TEXT, PANEL_BG, atlas,
    ));
    let clock = format!("turn {}", snapshot.player_turns);
    out.extend(panel::text_line(
        86, HUD_ROW, 17, &clock, DIM, PANEL_BG, atlas,
    ));

    // Status chips: one `id xN NGT` group per live status, in sorted id order.
    let chips = if snapshot.statuses.is_empty() {
        "no statuses".to_string()
    } else {
        snapshot
            .statuses
            .iter()
            .map(|s| format!("{} x{} {}GT", s.id, s.stacks, s.remaining))
            .collect::<Vec<_>>()
            .join("  ")
    };
    let chip_color = if snapshot.statuses.is_empty() {
        DIM
    } else {
        TEXT
    };
    out.extend(panel::text_line(
        2, STATUS_ROW, 70, &chips, chip_color, PANEL_BG, atlas,
    ));
    if let Some(w) = &snapshot.windup {
        let line = format!("wind-up {} {}GT", w.ability, w.remaining.max(0));
        out.extend(panel::text_line(
            74, STATUS_ROW, 29, &line, TEXT, PANEL_BG, atlas,
        ));
    }

    // Ability slots: declared order, one column each. The columns share the
    // panel's width, so a short bar (the usual case early on) can show the full
    // ability names instead of clipping them to the seven-slot width.
    let slots = snapshot.abilities.iter().take(SLOT_COUNT).count() as u32;
    let slot_w = (SCREEN_W - 2)
        .checked_div(slots)
        .map(|w| w.clamp(SLOT_W, SLOT_W * 2))
        .unwrap_or(SLOT_W);
    for slot in snapshot.abilities.iter().take(SLOT_COUNT) {
        let x = 2 + slot.index as u32 * slot_w;
        let color = if slot.ready { TEXT } else { DIM };
        let label = format!("{} {}", slot.index + 1, slot.name);
        out.extend(panel::text_line(
            x,
            SLOT_ROW,
            slot_w - 1,
            &label,
            color,
            PANEL_BG,
            atlas,
        ));
        let state = format!("{} {}", slot.state, mode_short(&slot.mode));
        out.extend(panel::text_line(
            x,
            SLOT_STATE_ROW,
            slot_w - 1,
            &state,
            DIM,
            PANEL_BG,
            atlas,
        ));
    }
    out
}

/// Compact targeting-mode label for the narrow ability slots.
fn mode_short(mode: &str) -> &str {
    match mode {
        "user" => "self",
        "adjacent" => "adj",
        other => other,
    }
}

/// The message-log column: the tail of the simulation log, wrapped to the
/// column width and drawn bottom-aligned so the newest line is always the last
/// visible one.
fn log_cells(snapshot: &UiSnapshot, atlas: &Atlas) -> Vec<Cell> {
    let mut out = panel::panel(LOG_RECT, "LOG", atlas);
    let inner = LOG_RECT.inner();
    let width = inner.w;
    if width == 0 || inner.h == 0 {
        return out;
    }
    let mut lines: Vec<String> = Vec::new();
    for line in &snapshot.log_tail {
        let mut current = String::new();
        let mut used = 0u32;
        for ch in line.chars() {
            let ch = if ch.is_control() { ' ' } else { ch };
            if used == width {
                lines.push(std::mem::take(&mut current));
                used = 0;
            }
            current.push(ch);
            used += 1;
        }
        lines.push(current);
    }
    let visible = inner.h as usize;
    let start = lines.len().saturating_sub(visible);
    let shown = &lines[start..];
    // Bottom-aligned: the newest line is always the last visible row.
    let offset = (visible - shown.len()) as u32;
    for (row, line) in shown.iter().enumerate() {
        let y = inner.y + offset + row as u32;
        out.extend(panel::text_line(
            inner.x, y, width, line, TEXT, PANEL_BG, atlas,
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::layout::{LOG_X, PANEL_Y, WORLD_H, WORLD_W};
    use crate::ui::snapshot::{AbilitySlot, PlayerView, StatusChip};
    use crate::ui::ui_chars;

    fn atlas() -> Atlas {
        Atlas::build(&ui_chars())
    }

    fn sample_snapshot() -> UiSnapshot {
        UiSnapshot {
            player: PlayerView {
                hp: 36,
                max_hp: 99,
                level: 3,
                x: 4,
                y: 5,
                derived: vec![
                    ("max_hp", 99),
                    ("accuracy", 4),
                    ("dodge", 8),
                    ("ac", 2),
                    ("defense", 21),
                    ("speed", 106),
                ],
            },
            statuses: vec![StatusChip {
                id: "Status_Staggered".to_string(),
                stacks: 1,
                remaining: 12,
            }],
            abilities: vec![AbilitySlot {
                index: 0,
                id: "Ability_ShieldBash".to_string(),
                name: "Shield Bash".to_string(),
                mode: "adjacent".to_string(),
                target: tessera_core::kinds::AbilityTarget::Adjacent,
                state: "3/3 ch".to_string(),
                ready: true,
            }],
            log_tail: vec!["EVENT UseAbility Bash".to_string()],
            clock: 40,
            player_turns: 7,
            windup: None,
        }
    }

    fn world_cells(atlas: &Atlas) -> Vec<Cell> {
        let mut cells = Vec::with_capacity((WORLD_W * WORLD_H) as usize);
        for y in 0..WORLD_H {
            for x in 0..WORLD_W {
                cells.push(panel::cell(x, y, '.', DIM, PANEL_BG, atlas));
            }
        }
        cells
    }

    fn glyph_at(cells: &[Cell], x: u32, y: u32) -> u32 {
        cells
            .iter()
            .find(|c| c.x == x && c.y == y)
            .expect("cell")
            .glyph
    }

    fn text_at(atlas: &Atlas, cells: &[Cell], x: u32, y: u32, len: u32) -> String {
        cells
            .iter()
            .filter(|c| c.y == y && c.x >= x && c.x < x + len)
            .map(|c| {
                // Resolve back through the canonical charset for readable asserts.
                (0x20u8..=0x7e)
                    .map(|b| b as char)
                    .chain(crate::ui::BOX_CHARS.iter().copied())
                    .find(|ch| atlas.slot(*ch) == c.glyph)
                    .unwrap_or('?')
            })
            .collect()
    }

    #[test]
    fn the_frame_covers_the_whole_screen_exactly_once() {
        let a = atlas();
        let frame = compose(&world_cells(&a), &sample_snapshot(), &a);
        assert_eq!(frame.len(), (SCREEN_W * SCREEN_H) as usize);
        let mut seen = vec![false; (SCREEN_W * SCREEN_H) as usize];
        for c in &frame {
            let i = (c.y * SCREEN_W + c.x) as usize;
            assert!(!seen[i], "cell ({},{}) drawn twice", c.x, c.y);
            seen[i] = true;
        }
        assert!(seen.iter().all(|s| *s), "a screen cell was never drawn");
    }

    #[test]
    fn the_world_viewport_keeps_its_own_cells() {
        let a = atlas();
        let frame = compose(&world_cells(&a), &sample_snapshot(), &a);
        // Terrain glyph survives in the viewport...
        assert_eq!(glyph_at(&frame, 0, 0), a.slot('.'));
        assert_eq!(glyph_at(&frame, WORLD_W - 1, WORLD_H - 1), a.slot('.'));
        // ...and the columns right of it are the log panel, not terrain.
        assert_eq!(glyph_at(&frame, LOG_X, 0), a.slot('┌'));
        assert_eq!(glyph_at(&frame, 0, PANEL_Y), a.slot('┌'));
    }

    #[test]
    fn the_hud_shows_hp_stats_and_the_turn_clock() {
        let a = atlas();
        let frame = compose(&world_cells(&a), &sample_snapshot(), &a);
        assert_eq!(text_at(&a, &frame, 2, HUD_ROW, 9), "HP 36/99 ");
        assert_eq!(text_at(&a, &frame, 86, HUD_ROW, 8), "turn 7  ");
        // The stat summary carries the derived values.
        let stats = text_at(&a, &frame, 32, HUD_ROW, 48);
        assert!(stats.contains("Lv 3"), "stats readout: {stats:?}");
        assert!(stats.contains("Spd 106"), "stats readout: {stats:?}");
        // The HP bar is partly filled at 36/99.
        let bar: Vec<u32> = (13..31).map(|x| glyph_at(&frame, x, HUD_ROW)).collect();
        assert!(bar.contains(&a.slot('█')));
        assert!(bar.contains(&a.slot('░')));
    }

    #[test]
    fn the_hud_shows_status_chips_and_the_log_shows_the_tail() {
        let a = atlas();
        let frame = compose(&world_cells(&a), &sample_snapshot(), &a);
        let chips = text_at(&a, &frame, 2, STATUS_ROW, 24);
        assert!(
            chips.starts_with("Status_Staggered x1"),
            "chip row: {chips:?}"
        );
        // The newest log line sits on the last interior row of the column.
        let last = text_at(
            &a,
            &frame,
            LOG_RECT.inner().x,
            LOG_RECT.inner().y + LOG_RECT.inner().h - 1,
            22,
        );
        assert!(last.starts_with("EVENT UseAbility"), "log row: {last:?}");
    }

    #[test]
    fn an_empty_log_renders_an_empty_column() {
        let a = atlas();
        let mut snap = sample_snapshot();
        snap.log_tail.clear();
        let frame = compose(&world_cells(&a), &snap, &a);
        let row = text_at(&a, &frame, LOG_RECT.inner().x, LOG_RECT.inner().y, 12);
        assert_eq!(row.trim(), "");
    }

    #[test]
    fn an_unchanged_snapshot_composes_byte_identical_cells() {
        let a = atlas();
        let first = compose(&world_cells(&a), &sample_snapshot(), &a);
        let second = compose(&world_cells(&a), &sample_snapshot(), &a);
        assert_eq!(first.len(), second.len());
        for (f, s) in first.iter().zip(second.iter()) {
            assert_eq!(
                (f.x, f.y, f.glyph, f.fg, f.bg),
                (s.x, s.y, s.glyph, s.fg, s.bg)
            );
        }
    }

    #[test]
    fn composition_paints_a_full_frame_even_with_no_world_cells() {
        let a = atlas();
        let frame = compose(&[], &sample_snapshot(), &a);
        assert_eq!(frame.len(), (SCREEN_W * SCREEN_H) as usize);
        let mut seen = vec![false; (SCREEN_W * SCREEN_H) as usize];
        for c in &frame {
            seen[(c.y * SCREEN_W + c.x) as usize] = true;
        }
        assert!(seen.iter().all(|s| *s));
    }

    #[test]
    fn an_open_panel_is_drawn_over_the_world_and_leaves_it_visible() {
        use crate::ui::dialog::{DialogLine, DialogView};
        let a = atlas();
        let view = DialogView {
            title: "PAUSED".to_string(),
            lines: vec![DialogLine {
                text: "Resume".to_string(),
                dim: false,
            }],
            selection: Some(0),
            footer: "enter select".to_string(),
        };
        let frame = compose_with_panel(&world_cells(&a), &sample_snapshot(), &view, &a);
        // The frame is still fully painted exactly once.
        assert_eq!(frame.len(), (SCREEN_W * SCREEN_H) as usize);
        // The panel's title lands somewhere over the world, and its row exists...
        let found = (0..SCREEN_H).any(|y| text_at(&a, &frame, 0, y, SCREEN_W).contains("PAUSED"));
        assert!(found, "the panel title is not drawn anywhere");
        // ...while the world is still visible at the viewport's far corner.
        assert_eq!(
            glyph_at(&frame, WORLD_W - 1, WORLD_H - 1),
            a.slot('.'),
            "the overlay must not blank the world around it"
        );
    }

    #[test]
    fn an_aim_preview_is_painted_over_the_world_but_never_over_the_panels() {
        use crate::ui::targeting::{
            CURSOR_CHAR, FOOTPRINT_CHAR, TARGET_CHAR, Targeting, preview_cells,
        };
        let a = atlas();
        let enemy = hecs::Entity::from_bits((1u64 << 32) | 5).expect("entity bits");
        let targeting = Targeting {
            slot: 1,
            mode: tessera_core::kinds::AbilityTarget::Area { radius: 1 },
            cursor: tessera_core::events::Point::new(6, 4),
            selected: 0,
        };
        let preview = tessera_core::targeting::TargetPreview {
            origin: Some(tessera_core::events::Point::new(4, 4)),
            cells: vec![
                tessera_core::events::Point::new(5, 3),
                tessera_core::events::Point::new(6, 3),
                tessera_core::events::Point::new(7, 3),
            ],
            legal: vec![(enemy, tessera_core::events::Point::new(6, 3))],
        };
        let overlay = preview_cells(&targeting, &preview, &a);
        let frame = compose_targeting(&world_cells(&a), &sample_snapshot(), &overlay, &a);
        assert_eq!(frame.len(), (SCREEN_W * SCREEN_H) as usize);
        // The footprint, the targeted entity and the cursor are all on screen.
        assert_eq!(glyph_at(&frame, 5, 3), a.slot(FOOTPRINT_CHAR));
        assert_eq!(glyph_at(&frame, 7, 3), a.slot(FOOTPRINT_CHAR));
        assert_eq!(glyph_at(&frame, 6, 3), a.slot(TARGET_CHAR));
        assert_eq!(glyph_at(&frame, 6, 4), a.slot(CURSOR_CHAR));
        // Untouched world cells keep their terrain glyph...
        assert_eq!(glyph_at(&frame, 0, 0), a.slot('.'));
        // ...and the log column and HUD are still the panel's own cells.
        assert_eq!(glyph_at(&frame, LOG_X, 0), a.slot('┌'));
        assert_eq!(glyph_at(&frame, 0, PANEL_Y), a.slot('┌'));
    }
}
