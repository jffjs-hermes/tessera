//! Native game-UI composition: the screen-grid shell, panel primitives and the
//! read-only snapshot the panels draw from.
//!
//! The UI is a view layer over the simulation, drawn into the same instanced
//! cell / glyph-atlas frame the world renders with — no second render pass and
//! no widget toolkit in the game path. It reads only through existing read
//! seams: [`snapshot::build`] takes the broker read lock, copies what the
//! panels need into an owned [`snapshot::UiSnapshot`], drops the lock, and
//! [`shell::compose`] turns those owned values into cells. Nothing here
//! dispatches events, advances the clock or mutates a part, so an unchanged
//! simulation always composes byte-identical cells.

pub mod dialog;
pub mod layout;
pub mod panel;
pub mod shell;
pub mod snapshot;
pub mod state;
pub mod targeting;

/// Box-drawing and block glyphs the panels are built from. The rest of the UI
/// text is plain printable ASCII, which the atlas carries for every letter,
/// digit and punctuation mark the readouts use. The aim preview's `·` is here
/// because the world viewport paints it over terrain.
pub const BOX_CHARS: &[char] = &[
    '─', '│', '┌', '┐', '└', '┘', '├', '┤', '┬', '┴', '┼', '█', '▓', '░', '·',
];

/// The fixed glyph charset the UI adds to the tile-derived atlas charset:
/// every printable ASCII character plus [`BOX_CHARS`]. Tile glyphs stay the
/// tileset's; this only guarantees text and boxes always have a bitmap.
pub fn ui_chars() -> Vec<char> {
    let mut chars: Vec<char> = (0x20u8..=0x7e).map(|b| b as char).collect();
    chars.extend(BOX_CHARS.iter().copied());
    chars
}

#[cfg(test)]
mod tests {
    use super::*;
    use tessera_render::atlas::Atlas;

    #[test]
    fn every_ui_glyph_has_an_atlas_bitmap() {
        let atlas = Atlas::build(&ui_chars());
        for ch in ui_chars() {
            assert_ne!(atlas.slot(ch), 0, "UI glyph {ch:?} has no atlas slot");
        }
        // A glyph outside the charset still falls back to the unknown slot.
        assert_eq!(atlas.slot('\u{1F600}'), 0);
    }
}
