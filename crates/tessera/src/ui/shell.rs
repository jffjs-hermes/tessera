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
    HUD_ROW, LOG_RECT, PANEL_RECT, SCREEN_H, SCREEN_W, SLOT_COUNT, SLOT_DETAIL_ROW, SLOT_ROW,
    SLOT_STATE_ROW, SLOT_W, STATUS_ROW, WORLD_RECT,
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
        let x = 2 + slot.slot as u32 * slot_w;
        let color = if slot.ready { TEXT } else { DIM };
        let label = format!("{} {}", slot.slot + 1, slot.name);
        out.extend(panel::text_line(
            x,
            SLOT_ROW,
            slot_w - 1,
            &label,
            color,
            PANEL_BG,
            atlas,
        ));
        let state = if slot.cooldown_turns > 0 {
            // The slot is fourteen cells wide at most in a full bar, so a
            // cooldown reads as a short count here; the full player-facing
            // sentence goes on the detail row below.
            format!("{} turns", slot.cooldown_turns)
        } else {
            slot.state.clone()
        };
        let state = format!("{} {}", state, mode_short(&slot.mode));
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

    // Detail row: the long player-facing cooldown sentences, one per cooling
    // ability. A charge pool has no cooldown to report, and an available
    // ability needs no sentence, so the row stays blank when nothing is
    // cooling.
    let cooling: Vec<String> = snapshot
        .abilities
        .iter()
        .take(SLOT_COUNT)
        .filter(|slot| slot.cooldown_turns > 0)
        .map(|slot| format!("{}: {}", slot.name, slot.state))
        .collect();
    if !cooling.is_empty() {
        out.extend(panel::text_line(
            2,
            SLOT_DETAIL_ROW,
            SCREEN_W - 4,
            &cooling.join("   "),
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

/// How one drawn message-log row relates to the entries it came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogRowKind {
    /// The first row of a log entry.
    Entry,
    /// A wrapped continuation of the entry above: indented and dimmed, so it
    /// never reads as a new entry.
    Continuation,
    /// A blank row that visibly separates two adjacent entries.
    Separator,
}

/// One drawn message-log row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogRow {
    pub text: String,
    pub kind: LogRowKind,
}

/// Cells a continuation row is indented by.
const CONT_INDENT: u32 = 2;

/// How many characters of `rest` fit in a `cap`-cell row. Words stay whole when
/// the window contains a space to break on; a single token longer than the
/// column still hard-breaks. A break on a space drops that one space.
fn chunk_len(rest: &[char], cap: usize) -> usize {
    if rest.len() <= cap {
        return rest.len();
    }
    match rest[..cap].iter().rposition(|c| *c == ' ') {
        Some(space) if space > 0 => space,
        _ => cap,
    }
}

/// Wrap one entry to `width` cells: the first row uses the full width, every
/// wrapped continuation is indented by [`CONT_INDENT`] so its rows read as one
/// entry. Wrapping breaks on a space where it can, so a wrap never splits a
/// word; control characters (including newlines) become spaces, so a log row
/// can never leak a non-printable glyph.
fn wrap_entry(entry: &str, width: u32) -> Vec<String> {
    if width == 0 {
        return Vec::new();
    }
    let clean: Vec<char> = entry
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    // A continuation keeps its indent inside the column, so it wraps at
    // `width - CONT_INDENT`; a column too narrow to indent still wraps.
    let (indent, cont) = if width > CONT_INDENT {
        (
            " ".repeat(CONT_INDENT as usize),
            (width - CONT_INDENT) as usize,
        )
    } else {
        (String::new(), width as usize)
    };
    let mut rows = Vec::new();
    let mut rest: &[char] = &clean;
    let mut first = true;
    while !rest.is_empty() {
        let cap = if first { width as usize } else { cont };
        let take = chunk_len(rest, cap);
        let chunk: String = rest[..take].iter().collect();
        rows.push(if first {
            chunk
        } else {
            format!("{indent}{chunk}")
        });
        // Step past the break space itself: the wrap is the separator.
        let step = if take < rest.len() && rest[take] == ' ' {
            take + 1
        } else {
            take
        };
        rest = &rest[step..];
        first = false;
    }
    if rows.is_empty() {
        rows.push(String::new());
    }
    rows
}

/// The rows the message log draws: entries wrapped to `width`, each entry's
/// rows kept together behind a blank separator row, bottom-aligned by the
/// caller. At most `height` rows are returned.
///
/// Newest-entry priority: entries are fitted newest first, and an entry that
/// does not fit in the remaining height is dropped whole (so the column never
/// shows half of an older entry above a clipped newer one). When the newest
/// entry alone is taller than the column, its own tail is kept — the newest
/// text is what a player is looking for.
pub fn log_rows(entries: &[String], width: u32, height: u32) -> Vec<LogRow> {
    if width == 0 || height == 0 {
        return Vec::new();
    }
    // Collect entry blocks newest first, then reverse at block granularity so
    // each block's own rows keep their order.
    let mut blocks: Vec<Vec<LogRow>> = Vec::new();
    let mut used = 0u32;
    for entry in entries.iter().rev() {
        let wrapped = wrap_entry(entry, width);
        if wrapped.is_empty() {
            continue;
        }
        let block: Vec<LogRow> = wrapped
            .into_iter()
            .enumerate()
            .map(|(i, text)| LogRow {
                text,
                kind: if i == 0 {
                    LogRowKind::Entry
                } else {
                    LogRowKind::Continuation
                },
            })
            .collect();
        let separator = u32::from(!blocks.is_empty());
        if used + block.len() as u32 + separator > height {
            if blocks.is_empty() {
                // The newest entry alone overflows: keep its newest rows.
                let keep = height as usize;
                let start = block.len() - keep;
                blocks.push(block[start..].to_vec());
            }
            break;
        }
        used += block.len() as u32 + separator;
        blocks.push(block);
    }
    let mut out: Vec<LogRow> = Vec::with_capacity(used as usize);
    for block in blocks.into_iter().rev() {
        if !out.is_empty() {
            out.push(LogRow {
                text: String::new(),
                kind: LogRowKind::Separator,
            });
        }
        out.extend(block);
    }
    out
}

/// The message-log column: the tail of the simulation log laid out by
/// [`log_rows`] and drawn bottom-aligned so the newest row is always the last
/// visible one.
fn log_cells(snapshot: &UiSnapshot, atlas: &Atlas) -> Vec<Cell> {
    let mut out = panel::panel(LOG_RECT, "LOG", atlas);
    let inner = LOG_RECT.inner();
    if inner.w == 0 || inner.h == 0 {
        return out;
    }
    let rows = log_rows(&snapshot.log_tail, inner.w, inner.h);
    // Bottom-aligned: the newest row is always the last visible one.
    let offset = inner.h - rows.len() as u32;
    for (row, line) in rows.iter().enumerate() {
        let (text, fg) = match line.kind {
            LogRowKind::Entry => (line.text.as_str(), TEXT),
            LogRowKind::Continuation => (line.text.as_str(), DIM),
            LogRowKind::Separator => ("", DIM),
        };
        if text.is_empty() {
            continue;
        }
        out.extend(panel::text_line(
            inner.x,
            inner.y + offset + row as u32,
            inner.w,
            text,
            fg,
            PANEL_BG,
            atlas,
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::layout::{LOG_X, PANEL_Y, WORLD_H, WORLD_W};
    use crate::ui::snapshot::{self, AbilitySlot, PlayerView, StatusChip};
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
                slot: 0,
                index: 0,
                id: "Ability_ShieldBash".to_string(),
                name: "Shield Bash".to_string(),
                mode: "adjacent".to_string(),
                target: tessera_core::kinds::AbilityTarget::Adjacent,
                state: "3/3 ch".to_string(),
                cooldown_turns: 0,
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
    fn the_log_rows_wrap_one_entry_with_indented_continuations() {
        let entry = "a long message that runs past the column width twice over".to_string();
        let width = 32;
        let rows = log_rows(std::slice::from_ref(&entry), width, 8);
        assert!(rows.len() > 1, "a long entry wraps: {rows:?}");
        assert_eq!(rows[0].kind, LogRowKind::Entry);
        assert!(rows[0].text.len() <= width as usize);
        for row in &rows[1..] {
            assert_eq!(row.kind, LogRowKind::Continuation);
            assert!(row.text.starts_with("  "), "continuation is indented");
            assert!(row.text.chars().count() <= width as usize);
        }
        // The wrapped text is the original, word for word: a wrap breaks on a
        // space and drops it, so nothing is lost or duplicated.
        let joined: String = rows
            .iter()
            .map(|r| r.text.trim_start().to_string())
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(
            joined.split_whitespace().collect::<Vec<_>>(),
            entry.split_whitespace().collect::<Vec<_>>()
        );
    }

    #[test]
    fn adjacent_log_entries_are_separated_by_a_blank_row() {
        let entries = vec!["first entry".to_string(), "second entry".to_string()];
        let rows = log_rows(&entries, 32, 10);
        let kinds: Vec<LogRowKind> = rows.iter().map(|r| r.kind).collect();
        assert_eq!(
            kinds,
            vec![LogRowKind::Entry, LogRowKind::Separator, LogRowKind::Entry],
            "one blank row between two entries: {rows:?}"
        );
        assert_eq!(rows[0].text, "first entry");
        assert_eq!(rows[2].text, "second entry");
        assert!(rows[1].text.is_empty());
        // Nothing above or below the run: the caller bottom-aligns it.
        assert_eq!(rows.len(), 3);
    }

    #[test]
    fn the_newest_entry_wins_when_the_column_runs_out_of_room() {
        let entries: Vec<String> = (0..6).map(|i| format!("entry {i}")).collect();
        // Room for three rows: the newest entry, a separator, the one before it.
        let rows = log_rows(&entries, 32, 3);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].text, "entry 4");
        assert_eq!(rows[1].kind, LogRowKind::Separator);
        assert_eq!(rows[2].text, "entry 5", "the newest entry is the last row");
        // The oldest entries are dropped whole, never clipped.
        assert!(!rows.iter().any(|r| r.text.starts_with("entry 0")));
        assert!(!rows.iter().any(|r| r.text.starts_with("entry 1")));
    }

    #[test]
    fn an_entry_taller_than_the_column_keeps_its_newest_rows() {
        let entry = "abcdefghijklmnopqrstuvwxyz0123456789".to_string();
        let rows = log_rows(std::slice::from_ref(&entry), 10, 2);
        assert_eq!(rows.len(), 2, "never more rows than the column has");
        // Both kept rows are the entry's own tail, still indented.
        assert!(rows.iter().all(|r| r.kind == LogRowKind::Continuation));
        assert_eq!(rows[0].text.trim_start(), "01234567");
        assert_eq!(rows[1].text.trim_start(), "89");
    }

    #[test]
    fn log_rows_are_never_wider_than_the_column_or_control_characters() {
        let entries = vec!["a\tb".to_string(), "x\ny".to_string(), String::new()];
        let rows = log_rows(&entries, 32, 10);
        for row in &rows {
            assert!(row.text.chars().count() <= 32, "row too wide: {row:?}");
            assert!(!row.text.chars().any(|c| c.is_control()), "{row:?}");
        }
        // A zero-sized column or height draws nothing at all.
        assert!(log_rows(&entries, 0, 10).is_empty());
        assert!(log_rows(&entries, 32, 0).is_empty());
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

    /// A snapshot with one cooling ability and one charge pool: the bar shows
    /// the short count, the detail row carries the whole sentence.
    fn cooling_snapshot() -> UiSnapshot {
        let mut snapshot = sample_snapshot();
        snapshot.abilities.push(AbilitySlot {
            slot: 1,
            index: 5,
            id: "Ability_RaiseShield".to_string(),
            name: "Raise Shield".to_string(),
            mode: "user".to_string(),
            target: tessera_core::kinds::AbilityTarget::User,
            state: snapshot::cooldown_phrase(3),
            cooldown_turns: 3,
            ready: false,
        });
        snapshot
    }

    #[test]
    fn a_cooling_slot_reads_its_remaining_player_turns() {
        let a = atlas();
        let snapshot = cooling_snapshot();
        let frame = compose(&world_cells(&a), &snapshot, &a);
        // The slot's own column is too narrow for the sentence, so it carries
        // the short count...
        let row = text_at(&a, &frame, 2, SLOT_STATE_ROW, SCREEN_W - 2);
        assert!(
            row.contains("3 turns"),
            "the slot count is missing: {row:?}"
        );
        // ...and the detail row carries the player-facing sentence in full.
        let detail = text_at(&a, &frame, 2, SLOT_DETAIL_ROW, SCREEN_W - 4);
        assert!(
            detail.contains("Raise Shield: available again in 3 player turns"),
            "the detail row is missing the sentence: {detail:?}"
        );
        // The scheduler's own clock never reaches the ability readouts: the
        // status-chip row above still counts status durations, but the bar and
        // its detail row are free of clock values.
        let ability_rows = format!(
            "{}\n{}",
            text_at(&a, &frame, 0, SLOT_STATE_ROW, SCREEN_W),
            text_at(&a, &frame, 0, SLOT_DETAIL_ROW, SCREEN_W)
        );
        assert!(
            !ability_rows.contains("cd "),
            "a raw cooldown code leaked: {ability_rows}"
        );
        assert!(
            !ability_rows.contains("GT"),
            "a raw game-time value leaked into the ability readouts: {ability_rows}"
        );
    }

    #[test]
    fn a_bar_with_nothing_cooling_leaves_the_detail_row_empty() {
        let a = atlas();
        let frame = compose(&world_cells(&a), &sample_snapshot(), &a);
        let detail = text_at(&a, &frame, 2, SLOT_DETAIL_ROW, SCREEN_W - 4);
        assert!(
            detail.trim().is_empty(),
            "an available bar needs no cooldown sentence: {detail:?}"
        );
    }
}
