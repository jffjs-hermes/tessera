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
    HUD_ROW, LOG_RECT, PANEL_RECT, SLOT_COUNT, SLOT_DETAIL_ROW, SLOT_ROW, SLOT_STATE_ROW, SLOT_W,
    STATUS_ROW, UI_H, UI_W, WORLD_H, WORLD_RECT, WORLD_W, dense,
};
use super::panel::{self, DIM, PANEL_BG, TEXT};
use super::snapshot::{LogEntry, UiSnapshot};

/// One composed frame, split by render profile.
///
/// [`Self::world`] holds the world viewport cells in world-tile coordinates:
/// the 80x50 grid the tile profile draws at the historical 16px tile size.
/// [`Self::ui`] holds the HUD, message log and any open panel in UI-profile
/// coordinates, on the denser 228x114 grid. The two layers never share a
/// coordinate space, so no cell is drawn twice and neither profile's geometry
/// depends on the other's.
#[derive(Clone, Default)]
pub struct Frame {
    /// World-profile cells: tiles plus any targeting preview, inside the
    /// 80x50 viewport.
    pub world: Vec<Cell>,
    /// UI-profile cells: log column, HUD panel and an open dialog, inside the
    /// accepted UI regions only. Cells outside them stay unwritten so the world
    /// pass shows through.
    pub ui: Vec<Cell>,
}

impl Frame {
    /// The area of the world profile this frame covers: the tile viewport.
    pub fn world_bounds() -> super::layout::Rect {
        WORLD_RECT
    }

    /// The area of the UI profile this frame can cover: the whole UI grid.
    pub fn ui_bounds() -> super::layout::Rect {
        super::layout::UI_RECT
    }

    /// The accepted regions on the UI profile, in cells: the world viewport
    /// area (deliberately not drawn by the UI pass), the log column and the HUD
    /// panel. Each is the logical rectangle at [`dense`] density.
    pub fn ui_regions() -> [super::layout::Rect; 3] {
        [
            super::layout::WORLD_RECT_UI,
            super::layout::LOG_RECT_UI,
            super::layout::PANEL_RECT_UI,
        ]
    }
}

/// Compose one full frame: the world cells in the tile profile, then the log
/// column and the bottom panel in the UI profile over their own regions.
pub fn compose(world: &[Cell], snapshot: &UiSnapshot, atlas: &Atlas) -> Frame {
    compose_layers(world, snapshot, None, &[], atlas)
}

/// Compose the frame with the aim preview painted over the world viewport: the
/// preview cells are world-profile overlay cells, so they never touch the log
/// column or the bottom panel.
pub fn compose_targeting(
    world: &[Cell],
    snapshot: &UiSnapshot,
    preview: &[Cell],
    atlas: &Atlas,
) -> Frame {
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
) -> Frame {
    compose_layers(world, snapshot, Some(panel_view), &[], atlas)
}

fn compose_layers(
    world: &[Cell],
    snapshot: &UiSnapshot,
    panel_view: Option<&DialogView>,
    overlay: &[Cell],
    atlas: &Atlas,
) -> Frame {
    Frame {
        world: world_layer(world, overlay),
        ui: ui_layer(snapshot, panel_view, atlas),
    }
}

/// The world-profile layer: the visible tiles plus the targeting overlay,
/// clipped to the 80x50 viewport. Overlay cells are painted last, so a preview
/// wins over the tile under it. Emission is row-major, which keeps an unchanged
/// snapshot byte-identical between redraws.
fn world_layer(world: &[Cell], overlay: &[Cell]) -> Vec<Cell> {
    let mut grid: Vec<Option<Cell>> = vec![None; (WORLD_W * WORLD_H) as usize];
    for c in world.iter().chain(overlay) {
        if WORLD_RECT.contains(c.x, c.y) {
            grid[(c.y * WORLD_W + c.x) as usize] = Some(*c);
        }
    }
    grid.into_iter().flatten().collect()
}

/// The UI-profile layer: the log column, then the HUD panel, then an open
/// dialog over both (that order is the overlay order). Each region is clipped
/// to its own accepted rectangle, so no panel can bleed into another or into
/// the world viewport, and the world area of the UI grid stays unwritten so the
/// world pass is never blanked by the UI pass.
fn ui_layer(snapshot: &UiSnapshot, panel_view: Option<&DialogView>, atlas: &Atlas) -> Vec<Cell> {
    let mut grid: Vec<Option<Cell>> = vec![None; (UI_W * UI_H) as usize];
    let mut put = |clip: super::layout::Rect, c: Cell| {
        if clip.contains(c.x, c.y) && c.x < UI_W && c.y < UI_H {
            grid[(c.y * UI_W + c.x) as usize] = Some(c);
        }
    };
    for c in log_cells(snapshot, atlas) {
        put(LOG_RECT.dense(), c);
    }
    for c in hud_cells(snapshot, atlas) {
        put(PANEL_RECT.dense(), c);
    }
    if let Some(view) = panel_view {
        // A dialog is an overlay: it may cover the log and the HUD, but never
        // leaves the UI grid.
        for c in panel_cells(view, atlas) {
            put(super::layout::UI_RECT, c);
        }
    }
    grid.into_iter().flatten().collect()
}

/// The bottom panel: HP bar and stat summary, status chips and the wind-up
/// indicator, then the ability slots with their resource readouts.
///
/// The panel's rectangle is the accepted logical one at [`dense`] density, and
/// every anchor is its logical coordinate doubled, so the readouts sit where
/// they always have — each line just carries twice the characters.
fn hud_cells(snapshot: &UiSnapshot, atlas: &Atlas) -> Vec<Cell> {
    let mut out = panel::panel(PANEL_RECT.dense(), "TESSERA", atlas);
    let p = &snapshot.player;
    let row = dense(HUD_ROW);

    let hp_text = format!("HP {}/{}", p.hp, p.max_hp);
    out.extend(panel::text_line(
        dense(2),
        row,
        dense(10),
        &hp_text,
        TEXT,
        PANEL_BG,
        atlas,
    ));
    let ratio = if p.max_hp > 0 {
        p.hp as f64 / p.max_hp as f64
    } else {
        0.0
    };
    out.extend(panel::bar(
        dense(13),
        row,
        dense(18),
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
        dense(32),
        row,
        dense(52),
        &stats,
        TEXT,
        PANEL_BG,
        atlas,
    ));
    let clock = format!("turn {}", snapshot.player_turns);
    out.extend(panel::text_line(
        dense(86),
        row,
        dense(17),
        &clock,
        DIM,
        PANEL_BG,
        atlas,
    ));

    // Ward readout: the absorb pool the damage applicator consumes before HP.
    // Read-only — the chip reflects the live ward status's payload, and reads
    // as a dim zero when no ward is up.
    let ward_text = format!("WARD {}", p.ward);
    out.extend(panel::text_line(
        dense(104),
        row,
        dense(8),
        &ward_text,
        if p.ward > 0 { TEXT } else { DIM },
        PANEL_BG,
        atlas,
    ));

    // Status chips: one `name [pool] xN NGT` group per live status, in sorted
    // id order. The name is the one content declares, so a chip reads
    // `Blinded`/`Regenerating` rather than its blueprint id.
    let chips = if snapshot.statuses.is_empty() {
        "no statuses".to_string()
    } else {
        snapshot
            .statuses
            .iter()
            .map(|s| {
                let pool = if s.value > 0 {
                    format!(" {} ", s.value)
                } else {
                    " ".to_string()
                };
                format!("{}{pool}x{} {}GT", s.name, s.stacks, s.remaining)
            })
            .collect::<Vec<_>>()
            .join("  ")
    };
    let chip_color = if snapshot.statuses.is_empty() {
        DIM
    } else {
        TEXT
    };
    out.extend(panel::text_line(
        dense(2),
        dense(STATUS_ROW),
        dense(70),
        &chips,
        chip_color,
        PANEL_BG,
        atlas,
    ));
    if let Some(w) = &snapshot.windup {
        let line = format!("wind-up {} {}GT", w.ability, w.remaining.max(0));
        out.extend(panel::text_line(
            dense(74),
            dense(STATUS_ROW),
            dense(29),
            &line,
            TEXT,
            PANEL_BG,
            atlas,
        ));
    }

    // Ability slots: declared order, one column each. The columns share the
    // panel's width, so a short bar (the usual case early on) can show the full
    // ability names instead of clipping them to the seven-slot width.
    let slots = snapshot.abilities.iter().take(SLOT_COUNT).count() as u32;
    let slot_w = (UI_W - dense(2))
        .checked_div(slots)
        .map(|w| w.clamp(dense(SLOT_W), dense(SLOT_W) * 2))
        .unwrap_or(dense(SLOT_W));
    for slot in snapshot.abilities.iter().take(SLOT_COUNT) {
        let x = dense(2) + slot.slot as u32 * slot_w;
        let color = if slot.ready { TEXT } else { DIM };
        let label = format!("{} {}", slot.slot + 1, slot.name);
        out.extend(panel::text_line(
            x,
            dense(SLOT_ROW),
            slot_w - 1,
            &label,
            color,
            PANEL_BG,
            atlas,
        ));
        let state = if slot.cooldown_turns > 0 {
            // The slot is narrower than its label needs at a full bar, so a
            // cooldown reads as a short count here; the full player-facing
            // sentence goes on the detail row below.
            format!("{} turns", slot.cooldown_turns)
        } else {
            slot.state.clone()
        };
        let state = format!("{} {}", state, mode_short(&slot.mode));
        out.extend(panel::text_line(
            x,
            dense(SLOT_STATE_ROW),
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
            dense(2),
            dense(SLOT_DETAIL_ROW),
            UI_W - dense(4),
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

/// The rows the message log draws: player-channel entries wrapped to `width`,
/// each entry's rows kept together behind a blank separator row, bottom-aligned
/// by the caller. At most `height` rows are returned.
///
/// The entries are the typed [`LogEntry`] rows of the player channel — the raw
/// diagnostic log never reaches this function, so nothing here filters on a
/// line prefix or parses `EVENT` text. The category rides along for a future
/// per-kind styling pass; the accepted layout uses the sentence alone.
///
/// Newest-entry priority: entries are fitted newest first, and an entry that
/// does not fit in the remaining height is dropped whole (so the column never
/// shows half of an older entry above a clipped newer one). When the newest
/// entry alone is taller than the column, its own tail is kept — the newest
/// text is what a player is looking for.
pub fn log_rows(entries: &[LogEntry], width: u32, height: u32) -> Vec<LogRow> {
    if width == 0 || height == 0 {
        return Vec::new();
    }
    // Collect entry blocks newest first, then reverse at block granularity so
    // each block's own rows keep their order.
    let mut blocks: Vec<Vec<LogRow>> = Vec::new();
    let mut used = 0u32;
    for entry in entries.iter().rev() {
        let wrapped = wrap_entry(&entry.text, width);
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

/// The message-log column: the tail of the **player** channel laid out by
/// [`log_rows`] and drawn bottom-aligned so the newest row is always the last
/// visible one.
///
/// The column keeps its accepted rectangle; at [`dense`] density its interior
/// is twice as wide in cells, so each entry wraps at twice the characters and
/// the column shows the same number of rows.
fn log_cells(snapshot: &UiSnapshot, atlas: &Atlas) -> Vec<Cell> {
    let mut out = panel::panel(LOG_RECT.dense(), "LOG", atlas);
    let inner = LOG_RECT.inner();
    if inner.w == 0 || inner.h == 0 {
        return out;
    }
    let width = dense(inner.w);
    let rows = log_rows(&snapshot.log_tail, width, inner.h);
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
            dense(inner.x),
            dense(inner.y + offset + row as u32),
            width,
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
    use crate::player_log::MessageKind;
    use crate::ui::layout::{
        HUD_ROW, LOG_RECT, LOG_RECT_UI, PANEL_RECT_UI, PANEL_Y, SCREEN_W, SLOT_DETAIL_ROW,
        SLOT_STATE_ROW, STATUS_ROW, UI_H, UI_W, WORLD_H, WORLD_W, dense,
    };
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
                ward: 0,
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
                name: "Staggered".to_string(),
                stacks: 1,
                remaining: 12,
                value: 0,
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
            log_tail: vec![LogEntry::new(
                MessageKind::Ability,
                "Knight bashes Goblin — 6 damage, staggered.",
            )],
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

    /// The world-profile cell at a world-tile coordinate.
    fn world_glyph(frame: &Frame, x: u32, y: u32) -> u32 {
        glyph_at(&frame.world, x, y)
    }

    /// The UI-profile cell at a UI-grid coordinate.
    fn ui_glyph(frame: &Frame, x: u32, y: u32) -> u32 {
        glyph_at(&frame.ui, x, y)
    }

    /// Read `len` logical characters of one logical row on the UI profile: the
    /// row sits at `dense(y)` and starts at `dense(x)`, so twice the characters
    /// come back for the same accepted span.
    fn row_text(atlas: &Atlas, frame: &Frame, x: u32, y: u32, len: u32) -> String {
        ui_text(atlas, frame, dense(x), dense(y), dense(len))
    }

    /// Read `len` UI-profile cells of one UI row.
    fn ui_text(atlas: &Atlas, frame: &Frame, x: u32, y: u32, len: u32) -> String {
        text_at(atlas, &frame.ui, x, y, len)
    }

    #[test]
    fn the_world_layer_covers_the_tile_viewport_exactly_once() {
        let a = atlas();
        let frame = compose(&world_cells(&a), &sample_snapshot(), &a);
        assert_eq!(
            frame.world.len(),
            (WORLD_W * WORLD_H) as usize,
            "one world cell per viewport tile"
        );
        let mut seen = vec![false; (WORLD_W * WORLD_H) as usize];
        for c in &frame.world {
            assert!(
                Frame::world_bounds().contains(c.x, c.y),
                "({},{})",
                c.x,
                c.y
            );
            let i = (c.y * WORLD_W + c.x) as usize;
            assert!(!seen[i], "world cell ({},{}) drawn twice", c.x, c.y);
            seen[i] = true;
        }
        assert!(seen.iter().all(|s| *s), "a viewport tile was never drawn");
    }

    #[test]
    fn the_ui_layer_covers_the_accepted_regions_exactly_once() {
        let a = atlas();
        let frame = compose(&world_cells(&a), &sample_snapshot(), &a);
        // The UI pass paints the log column and the HUD panel, nothing else.
        let log_area = (LOG_RECT_UI.w * LOG_RECT_UI.h) as usize;
        let panel_area = (PANEL_RECT_UI.w * PANEL_RECT_UI.h) as usize;
        assert_eq!(frame.ui.len(), log_area + panel_area);
        let mut seen = vec![false; (UI_W * UI_H) as usize];
        for c in &frame.ui {
            assert!(
                c.x < UI_W && c.y < UI_H,
                "({},{}) escapes the UI grid",
                c.x,
                c.y
            );
            let in_log = LOG_RECT_UI.contains(c.x, c.y);
            let in_panel = PANEL_RECT_UI.contains(c.x, c.y);
            assert!(
                in_log || in_panel,
                "({},{}) is outside every region",
                c.x,
                c.y
            );
            let i = (c.y * UI_W + c.x) as usize;
            assert!(!seen[i], "UI cell ({},{}) drawn twice", c.x, c.y);
            seen[i] = true;
        }
        for rect in [LOG_RECT_UI, PANEL_RECT_UI] {
            for y in rect.y..rect.y + rect.h {
                for x in rect.x..rect.x + rect.w {
                    assert!(seen[(y * UI_W + x) as usize], "({x},{y}) never composed");
                }
            }
        }
    }

    #[test]
    fn the_world_viewport_keeps_its_own_cells() {
        let a = atlas();
        let frame = compose(&world_cells(&a), &sample_snapshot(), &a);
        // Terrain glyph survives in the viewport...
        assert_eq!(world_glyph(&frame, 0, 0), a.slot('.'));
        assert_eq!(world_glyph(&frame, WORLD_W - 1, WORLD_H - 1), a.slot('.'));
        // ...and the log column and HUD panel are on the UI profile, at their
        // own dense origins, never in the tile coordinates.
        assert_eq!(ui_glyph(&frame, LOG_RECT_UI.x, 0), a.slot('┌'));
        assert_eq!(ui_glyph(&frame, 0, PANEL_RECT_UI.y), a.slot('┌'));
        assert!(
            frame
                .world
                .iter()
                .all(|c| !LOG_RECT.dense().contains(c.x, c.y)),
            "the world layer must not extend into the log column"
        );
    }

    #[test]
    fn the_hud_shows_hp_stats_and_the_turn_clock() {
        let a = atlas();
        let frame = compose(&world_cells(&a), &sample_snapshot(), &a);
        let hp = row_text(&a, &frame, 2, HUD_ROW, 9);
        assert!(hp.starts_with("HP 36/99"), "hp readout: {hp:?}");
        let clock = row_text(&a, &frame, 86, HUD_ROW, 8);
        assert!(clock.starts_with("turn 7"), "clock readout: {clock:?}");
        // The stat summary carries the derived values.
        let stats = row_text(&a, &frame, 32, HUD_ROW, 48);
        assert!(stats.contains("Lv 3"), "stats readout: {stats:?}");
        assert!(stats.contains("Spd 106"), "stats readout: {stats:?}");
        // The HP bar is partly filled at 36/99, and is twice as wide as the
        // logical span it occupies.
        let bar: Vec<u32> = (dense(13)..dense(31))
            .map(|x| ui_glyph(&frame, x, dense(HUD_ROW)))
            .collect();
        assert!(bar.contains(&a.slot('█')));
        assert!(bar.contains(&a.slot('░')));
        assert_eq!(bar.len(), dense(18) as usize, "the bar keeps its span");
    }

    #[test]
    fn the_hud_draws_the_ward_chip_read_only() {
        let a = atlas();
        let mut snapshot = sample_snapshot();
        snapshot.statuses = vec![
            StatusChip {
                id: "Status_Warded".to_string(),
                name: "Warded".to_string(),
                stacks: 1,
                remaining: 800,
                value: 12,
            },
            StatusChip {
                id: "Status_Blinded".to_string(),
                name: "Blinded".to_string(),
                stacks: 1,
                remaining: 300,
                value: 0,
            },
        ];
        snapshot.player.ward = 12;
        let frame = compose(&world_cells(&a), &snapshot, &a);
        // The ward readout sits on the HUD row, right of the turn clock.
        let ward = row_text(&a, &frame, 104, HUD_ROW, 8);
        assert_eq!(ward.trim(), "WARD 12", "ward readout: {ward:?}");
        // Status chips read their declared names, and a pool status shows its
        // remaining pool beside the name.
        let chips = row_text(&a, &frame, 2, STATUS_ROW, 40);
        assert!(
            chips.starts_with("Warded 12 x1 800GT"),
            "warded chip: {chips:?}"
        );
        assert!(chips.contains("Blinded x1 300GT"), "blind chip: {chips:?}");
        // The chip row and the ward readout are view-only: composing twice from
        // the same snapshot produces identical cells.
        let again = compose(&world_cells(&a), &snapshot, &a);
        for (f, s) in frame.ui.iter().zip(again.ui.iter()) {
            assert_eq!(
                (f.x, f.y, f.glyph, f.fg, f.bg),
                (s.x, s.y, s.glyph, s.fg, s.bg),
                "the ward readout is deterministic"
            );
        }
    }

    #[test]
    fn a_hud_row_keeps_the_accepted_line_spacing() {
        let a = atlas();
        let frame = compose(&world_cells(&a), &sample_snapshot(), &a);
        // Text sits on the doubled logical row; the row between two readouts is
        // panel background, so the accepted vertical rhythm is unchanged.
        let gap = ui_text(&a, &frame, dense(2), dense(HUD_ROW) + 1, dense(10));
        assert_eq!(
            gap.trim(),
            "",
            "the row under the HUD line is blank: {gap:?}"
        );
        let next = row_text(&a, &frame, 2, STATUS_ROW, 12);
        assert!(!next.trim().is_empty(), "the status row is still drawn");
    }

    #[test]
    fn the_hud_shows_status_chips_and_the_log_shows_the_tail() {
        let a = atlas();
        let frame = compose(&world_cells(&a), &sample_snapshot(), &a);
        let chips = row_text(&a, &frame, 2, STATUS_ROW, 12);
        assert!(chips.starts_with("Staggered x1"), "chip row: {chips:?}");
        // The newest log line sits on the last interior row of the column.
        let last = ui_text(
            &a,
            &frame,
            dense(LOG_RECT.inner().x),
            dense(LOG_RECT.inner().y + LOG_RECT.inner().h - 1),
            dense(22),
        );
        assert!(
            last.starts_with("Knight bashes Goblin"),
            "log row: {last:?}"
        );
    }

    #[test]
    fn a_log_entry_wraps_at_the_dense_column_width() {
        let a = atlas();
        let entry = "an entry that is far too long for the old thirty-two cell column";
        assert!(
            entry.chars().count() <= dense(LOG_RECT.inner().w) as usize,
            "the fixture fits the dense column"
        );
        let log_entry = LogEntry::new(MessageKind::Combat, entry);
        let mut snap = sample_snapshot();
        snap.log_tail = vec![log_entry.clone()];
        let frame = compose(&world_cells(&a), &snap, &a);
        // The whole entry is one row now: the dense column carries twice the
        // characters, so text that used to wrap at thirty-two stays on a line.
        let row = ui_text(
            &a,
            &frame,
            dense(LOG_RECT.inner().x),
            dense(LOG_RECT.inner().y + LOG_RECT.inner().h - 1),
            dense(LOG_RECT.inner().w),
        );
        assert_eq!(row.trim_end(), entry, "the dense log row holds the entry");
        // The same entry at the logical width would have wrapped.
        assert!(log_rows(std::slice::from_ref(&log_entry), LOG_RECT.inner().w, 8).len() > 1);
    }

    #[test]
    fn the_log_rows_wrap_one_entry_with_indented_continuations() {
        let entry = LogEntry::new(
            MessageKind::Ability,
            "a long message that runs past the column width twice over",
        );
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
            entry.text.split_whitespace().collect::<Vec<_>>()
        );
    }

    /// Player-channel entries for the log-layout tests; the category is
    /// immaterial to the accepted layout, which draws the sentence alone.
    fn entries(texts: &[&str]) -> Vec<LogEntry> {
        texts
            .iter()
            .map(|text| LogEntry::new(MessageKind::Combat, *text))
            .collect()
    }

    #[test]
    fn adjacent_log_entries_are_separated_by_a_blank_row() {
        let entries = entries(&["first entry", "second entry"]);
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
        let texts: Vec<String> = (0..6).map(|i| format!("entry {i}")).collect();
        let entries: Vec<LogEntry> = texts
            .iter()
            .map(|t| LogEntry::new(MessageKind::Combat, t.clone()))
            .collect();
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
        let entry = LogEntry::new(MessageKind::Combat, "abcdefghijklmnopqrstuvwxyz0123456789");
        let rows = log_rows(std::slice::from_ref(&entry), 10, 2);
        assert_eq!(rows.len(), 2, "never more rows than the column has");
        // Both kept rows are the entry's own tail, still indented.
        assert!(rows.iter().all(|r| r.kind == LogRowKind::Continuation));
        assert_eq!(rows[0].text.trim_start(), "01234567");
        assert_eq!(rows[1].text.trim_start(), "89");
    }

    #[test]
    fn log_rows_are_never_wider_than_the_column_or_control_characters() {
        let entries = entries(&["a\tb", "x\ny", ""]);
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
        let row = ui_text(
            &a,
            &frame,
            dense(LOG_RECT.inner().x),
            dense(LOG_RECT.inner().y),
            dense(12),
        );
        assert_eq!(row.trim(), "");
    }

    #[test]
    fn an_unchanged_snapshot_composes_byte_identical_cells() {
        let a = atlas();
        let first = compose(&world_cells(&a), &sample_snapshot(), &a);
        let second = compose(&world_cells(&a), &sample_snapshot(), &a);
        assert_eq!(first.world.len(), second.world.len());
        assert_eq!(first.ui.len(), second.ui.len());
        for (f, s) in first.world.iter().zip(second.world.iter()) {
            assert_eq!(
                (f.x, f.y, f.glyph, f.fg, f.bg),
                (s.x, s.y, s.glyph, s.fg, s.bg),
                "world layer is deterministic"
            );
        }
        for (f, s) in first.ui.iter().zip(second.ui.iter()) {
            assert_eq!(
                (f.x, f.y, f.glyph, f.fg, f.bg),
                (s.x, s.y, s.glyph, s.fg, s.bg),
                "UI layer is deterministic"
            );
        }
    }

    #[test]
    fn composition_paints_the_ui_regions_even_with_no_world_cells() {
        let a = atlas();
        let frame = compose(&[], &sample_snapshot(), &a);
        assert!(frame.world.is_empty(), "no tiles, no world instances");
        let expected = (LOG_RECT_UI.w * LOG_RECT_UI.h + PANEL_RECT_UI.w * PANEL_RECT_UI.h) as usize;
        assert_eq!(frame.ui.len(), expected);
        assert_eq!(ui_glyph(&frame, LOG_RECT_UI.x, 0), a.slot('┌'));
        assert_eq!(ui_glyph(&frame, 0, PANEL_RECT_UI.y), a.slot('┌'));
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
        // The panel's title lands somewhere on the UI profile, inside its grid...
        let found = (0..UI_H).any(|y| ui_text(&a, &frame, 0, y, UI_W).contains("PAUSED"));
        assert!(found, "the panel title is not drawn anywhere");
        // ...every UI cell stays inside the UI grid (clip bounds)...
        assert!(frame.ui.iter().all(|c| c.x < UI_W && c.y < UI_H));
        // ...and the world is still visible at the viewport's far corner.
        assert_eq!(
            world_glyph(&frame, WORLD_W - 1, WORLD_H - 1),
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
        // The footprint, the targeted entity and the cursor are all on screen —
        // on the world profile, at their tile coordinates.
        assert_eq!(world_glyph(&frame, 5, 3), a.slot(FOOTPRINT_CHAR));
        assert_eq!(world_glyph(&frame, 7, 3), a.slot(FOOTPRINT_CHAR));
        assert_eq!(world_glyph(&frame, 6, 3), a.slot(TARGET_CHAR));
        assert_eq!(world_glyph(&frame, 6, 4), a.slot(CURSOR_CHAR));
        // Untouched world cells keep their terrain glyph...
        assert_eq!(world_glyph(&frame, 0, 0), a.slot('.'));
        // ...and the log column and HUD are still the panel's own UI cells.
        assert_eq!(ui_glyph(&frame, LOG_RECT_UI.x, 0), a.slot('┌'));
        assert_eq!(ui_glyph(&frame, 0, PANEL_RECT_UI.y), a.slot('┌'));
        // A preview never lands on the UI profile: it is a world-profile
        // overlay, so the panels' cells are untouched by it.
        assert!(
            frame.ui.iter().all(|c| !(c.x == 6 && c.y == 3)),
            "the preview must not be painted into the UI layer"
        );
    }

    #[test]
    fn a_dialog_is_the_last_overlay_and_stays_inside_the_ui_grid() {
        use crate::ui::dialog::{DialogLine, DialogView};
        let a = atlas();
        let line = "row of inventory detail text that is long enough to widen it";
        let view = DialogView {
            title: "INVENTORY".to_string(),
            lines: (0..52)
                .map(|_| DialogLine {
                    text: line.to_string(),
                    dim: false,
                })
                .collect(),
            selection: Some(1),
            footer: "enter equip  esc close".to_string(),
        };
        let plain = compose(&world_cells(&a), &sample_snapshot(), &a);
        let frame = compose_with_panel(&world_cells(&a), &sample_snapshot(), &view, &a);
        // Every UI cell stays inside the UI grid, and the world layer keeps its
        // own cells: a tall dialog is clipped by the profile, not by the world.
        assert!(frame.ui.iter().all(|c| c.x < UI_W && c.y < UI_H));
        assert_eq!(frame.world.len(), plain.world.len());
        // The dialog is centred on the UI grid and reaches into both the log
        // column and the HUD panel; it is drawn last, so it wins there.
        let log_under_dialog = (dense(LOG_RECT.x) + 2, dense(PANEL_Y));
        assert_ne!(
            ui_glyph(&frame, log_under_dialog.0, log_under_dialog.1),
            ui_glyph(&plain, log_under_dialog.0, log_under_dialog.1),
            "the dialog must paint over the HUD panel"
        );
        // The panel's own border is still there outside the dialog's rect.
        let outside = dense(SCREEN_W) - 2;
        assert_eq!(
            ui_glyph(&frame, outside, dense(PANEL_Y)),
            ui_glyph(&plain, outside, dense(PANEL_Y)),
            "the dialog must not repaint the whole panel"
        );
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
        let row = row_text(&a, &frame, 2, SLOT_STATE_ROW, 50);
        assert!(
            row.contains("3 turns"),
            "the slot count is missing: {row:?}"
        );
        // ...and the detail row carries the player-facing sentence in full.
        let detail = row_text(&a, &frame, 2, SLOT_DETAIL_ROW, 55);
        assert!(
            detail.contains("Raise Shield: available again in 3 player turns"),
            "the detail row is missing the sentence: {detail:?}"
        );
        // The scheduler's own clock never reaches the ability readouts: the
        // status-chip row above still counts status durations, but the bar and
        // its detail row are free of clock values.
        let ability_rows = format!(
            "{}\n{}",
            row_text(&a, &frame, 0, SLOT_STATE_ROW, 57),
            row_text(&a, &frame, 0, SLOT_DETAIL_ROW, 57)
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
        let detail = row_text(&a, &frame, 2, SLOT_DETAIL_ROW, 55);
        assert!(
            detail.trim().is_empty(),
            "an available bar needs no cooldown sentence: {detail:?}"
        );
    }
}
