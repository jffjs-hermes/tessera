//! The dialog panels: a pure view model per open menu or panel, and the cells
//! that draw it.
//!
//! Panels are composed from the same cell primitives as the HUD — a bordered
//! panel of text rows over the world viewport — so there is no widget toolkit
//! and no second render pass. [`view`] turns the UI state plus an owned
//! [`DialogData`] into a [`DialogView`]; [`panel_cells`] paints it. Nothing here
//! reads the simulation or dispatches anything.

use tessera_core::ecs::PartTypeId;
use tessera_core::items::{Equipment, EquipmentSlot, Inventory, PART_EQUIPMENT, PART_INVENTORY};
use tessera_core::stats::{Attributes, PART_ATTRIBUTES};
use tessera_core::world::World;
use tessera_render::Cell;
use tessera_render::atlas::Atlas;

use crate::sim::Sim;

use super::layout::{Rect, SCREEN_H, SCREEN_W, dense};
use super::panel::{self, DIM, PANEL_BG, TEXT};
use super::state::{
    ATTRIBUTES, CreationStep, Dialog, PAUSE_ITEMS, PanelKind, RaceOption, TITLE_ITEMS, UiState,
};

/// One row of a panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DialogLine {
    pub text: String,
    /// Hint/context rows draw dimmed and are not selectable.
    pub dim: bool,
}

impl DialogLine {
    fn row(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            dim: false,
        }
    }

    fn hint(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            dim: true,
        }
    }
}

/// A panel ready to draw: its framed title, its rows, which row is selected,
/// and the footer hint line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DialogView {
    pub title: String,
    pub lines: Vec<DialogLine>,
    /// The index into `lines` of the selected row, when the panel has one.
    pub selection: Option<usize>,
    pub footer: String,
}

/// One equipped item row: its slot, the item id and the display name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EquippedRow {
    pub slot: String,
    pub item: String,
    pub name: String,
}

/// One pack row: the item id and its display name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackRow {
    pub item: String,
    pub name: String,
}

/// What a class preset starts with, read straight from content: the display
/// name, the starting kit and the rank-I skill list (`class_skill` first, then
/// the declared starting skills). Shown beside the class list at creation so a
/// player picks a class knowing what it carries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClassPreview {
    /// The class blueprint id (`Cleric`).
    pub id: String,
    /// The display name content declares (`Cleric`).
    pub name: String,
    /// The starting kit: worn items first, then the carried pack, by display
    /// name.
    pub kit: Vec<String>,
    /// The rank-I skills the class starts trained in, by display name.
    pub skills: Vec<String>,
}

/// Everything a panel displays, copied out of the read seams by the caller so
/// the view model itself touches no simulation state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DialogData {
    /// Class blueprint ids in library order.
    pub classes: Vec<String>,
    /// The starting kit and rank-I skills of each class, in [`Self::classes`]
    /// order, so a row index selects both.
    pub class_previews: Vec<ClassPreview>,
    /// Race presets in library order.
    pub races: Vec<RaceOption>,
    /// The occupied equipment slots, canonical order.
    pub equipped: Vec<EquippedRow>,
    /// The pack contents, pack order.
    pub pack: Vec<PackRow>,
    /// Save names, newest first.
    pub saves: Vec<String>,
    /// The progression table's lines (the same text the console prints).
    pub sheet: Vec<String>,
    /// The five attribute values, in [`ATTRIBUTES`] order.
    pub attributes: Vec<(String, i64)>,
    /// Inspect detail lines for the selected pack item.
    pub detail: Vec<String>,
    /// The gear load summary line.
    pub load: String,
}

/// Build the panel for the current state; `None` while playing.
pub fn view(state: &UiState, data: &DialogData) -> Option<DialogView> {
    match state {
        UiState::Play => None,
        UiState::Targeting(_) => None,
        UiState::Title { selection } => Some(DialogView {
            title: "TESSERA".to_string(),
            lines: TITLE_ITEMS
                .iter()
                .enumerate()
                .map(|(i, item)| DialogLine {
                    text: (*item).to_string(),
                    // Continue is only meaningful once a save exists.
                    dim: i == 1 && data.saves.is_empty(),
                })
                .collect(),
            selection: Some(*selection),
            footer: "arrows move   enter select   esc quit".to_string(),
        }),
        UiState::Pause { selection } => Some(DialogView {
            title: "PAUSED".to_string(),
            lines: PAUSE_ITEMS
                .iter()
                .map(|item| DialogLine::row(*item))
                .collect(),
            selection: Some(*selection),
            footer: "arrows move   enter select   esc resume".to_string(),
        }),
        UiState::Dialog(dialog) => Some(match dialog.kind {
            PanelKind::Inventory => inventory_view(dialog, data),
            PanelKind::Sheet => sheet_view(dialog, data),
            PanelKind::Creation => creation_view(dialog, data),
            PanelKind::SaveList => save_list_view(dialog, data),
        }),
    }
}

fn inventory_view(dialog: &Dialog, data: &DialogData) -> DialogView {
    let load = if data.load.is_empty() {
        "no equipment".to_string()
    } else {
        data.load.clone()
    };
    // The load summary is a hint row rather than a footer line so the panel is
    // wide enough to show it whole.
    let mut lines: Vec<DialogLine> = vec![DialogLine::hint(load)];
    lines.extend(
        data.equipped
            .iter()
            .map(|row| DialogLine::row(format!("{:<9} {}", row.slot, row.name))),
    );
    lines.extend(
        data.pack
            .iter()
            .map(|row| DialogLine::row(format!("pack      {}", row.name))),
    );
    if dialog.detail {
        lines.push(DialogLine::hint(""));
        lines.extend(
            data.detail
                .iter()
                .map(|line| DialogLine::hint(line.clone())),
        );
    }
    DialogView {
        title: "INVENTORY & EQUIPMENT".to_string(),
        // The selection counts item rows only; the load hint is row 0.
        selection: Some(dialog.selection + 1),
        lines,
        footer: "enter equip  r unequip  esc close".to_string(),
    }
}

fn sheet_view(dialog: &Dialog, data: &DialogData) -> DialogView {
    let mut lines: Vec<DialogLine> = data
        .sheet
        .iter()
        .map(|line| DialogLine::hint(line.clone()))
        .collect();
    if lines.is_empty() {
        lines.push(DialogLine::hint("no progression state"));
    }
    let offset = lines.len();
    for (index, name) in ATTRIBUTES.iter().enumerate() {
        let value = data
            .attributes
            .iter()
            .find(|(attr, _)| attr == name)
            .map(|(_, value)| *value)
            .unwrap_or(0);
        lines.push(DialogLine::row(format!("{}. {name} {value}", index + 1)));
    }
    DialogView {
        title: "CHARACTER".to_string(),
        selection: Some(offset + dialog.selection.min(ATTRIBUTES.len() - 1)),
        lines,
        footer: "1-5 or arrows select   enter spend   esc close".to_string(),
    }
}

fn creation_view(dialog: &Dialog, data: &DialogData) -> DialogView {
    let (step_footer, lines, selection) = match dialog.step {
        CreationStep::Class => (
            "step 1/3  class",
            data.classes
                .iter()
                .enumerate()
                .map(|(row, id)| DialogLine::row(class_row_label(data, row, id)))
                .collect::<Vec<_>>(),
            dialog.selection,
        ),
        CreationStep::Race => (
            "step 2/3  race",
            data.races
                .iter()
                .map(|race| DialogLine::row(race.name.clone()))
                .collect::<Vec<_>>(),
            dialog.selection,
        ),
        CreationStep::Attribute => (
            "step 3/3  +1 attribute",
            data.attributes
                .iter()
                .enumerate()
                .map(|(index, (name, value))| {
                    DialogLine::row(format!("{}. {name} {value}", index + 1))
                })
                .collect::<Vec<_>>(),
            dialog.selection,
        ),
    };
    let mut lines = lines;
    if dialog.step == CreationStep::Class {
        lines.extend(class_preview_lines(data, dialog.selection));
    }
    if lines.is_empty() {
        lines.push(DialogLine::hint("nothing to choose"));
    }
    let chosen_class = data
        .classes
        .get(dialog.class_index)
        .cloned()
        .unwrap_or_default();
    let chosen_race = data
        .races
        .get(dialog.race_index)
        .map(|r| r.name.clone())
        .unwrap_or_default();
    let context = match dialog.step {
        CreationStep::Class => String::new(),
        CreationStep::Race => format!(" {chosen_class}"),
        CreationStep::Attribute => format!(" {chosen_class}/{chosen_race}"),
    };
    DialogView {
        title: format!("NEW CHARACTER{context}"),
        selection: Some(selection.min(lines.len().saturating_sub(1))),
        lines,
        footer: format!("{step_footer}   enter select  esc back"),
    }
}

fn save_list_view(dialog: &Dialog, data: &DialogData) -> DialogView {
    let mut lines: Vec<DialogLine> = data
        .saves
        .iter()
        .map(|name| DialogLine::row(name.clone()))
        .collect();
    let selection = if lines.is_empty() {
        lines.push(DialogLine::hint("no saves yet"));
        None
    } else {
        Some(dialog.selection.min(lines.len() - 1))
    };
    DialogView {
        title: "LOAD GAME".to_string(),
        selection,
        lines,
        footer: "arrows move   enter load   esc back".to_string(),
    }
}

/// The pickable class ids in library order.
pub fn class_ids(world: &World) -> Vec<String> {
    let library = world.library().read().unwrap_or_else(|p| p.into_inner());
    library
        .ids()
        .filter(|id| tessera_core::progression::blueprint_class(&library, id).is_some())
        .cloned()
        .collect()
}

/// The class row's label: the declared display name, falling back to the id.
fn class_row_label(data: &DialogData, row: usize, id: &str) -> String {
    data.class_previews
        .get(row)
        .map(|preview| preview.name.clone())
        .unwrap_or_else(|| id.to_string())
}

/// The selected class's starting kit and rank-I skills, drawn as dim rows under
/// the class list so the choice is made knowing what the character carries.
fn class_preview_lines(data: &DialogData, selected: usize) -> Vec<DialogLine> {
    let Some(preview) = data.class_previews.get(selected) else {
        return Vec::new();
    };
    let mut lines = vec![DialogLine::hint("")];
    lines.push(DialogLine::hint(format!("kit: {}", or_none(&preview.kit))));
    lines.push(DialogLine::hint(format!(
        "rank I skills: {}",
        or_none(&preview.skills)
    )));
    lines
}

/// A comma-joined list, or `-` when it is empty.
fn or_none(items: &[String]) -> String {
    if items.is_empty() {
        "-".to_string()
    } else {
        items.join(", ")
    }
}

/// The starting kit and rank-I skills of every pickable class, in [`class_ids`]
/// order. Read once under the library lock: the kit comes from the preset's
/// equipment slots and carried pack, the skills from the preset's `class_skill`
/// plus its starting list, both rendered by the display name content declares.
pub fn class_previews(world: &World) -> Vec<ClassPreview> {
    let library = world.library().read().unwrap_or_else(|p| p.into_inner());
    library
        .ids()
        .filter(|id| tessera_core::progression::blueprint_class(&library, id).is_some())
        .map(|id| {
            let class = tessera_core::progression::blueprint_class(&library, id)
                .unwrap_or_else(|| unreachable!("filtered to class presets"));
            let Some(blueprint) = library.get(id) else {
                return ClassPreview {
                    name: class.name.clone(),
                    id: id.clone(),
                    ..ClassPreview::default()
                };
            };
            let equipment = blueprint
                .part(PART_EQUIPMENT)
                .cloned()
                .and_then(|config| config.try_into::<Equipment>().ok())
                .unwrap_or_default();
            let mut kit: Vec<String> = EquipmentSlot::ALL
                .iter()
                .map(|slot| equipment.slot(*slot))
                .filter(|item| !item.is_empty())
                .map(|item| declared_item_name(&library, item))
                .collect();
            kit.extend(
                blueprint
                    .part(PART_INVENTORY)
                    .cloned()
                    .and_then(|config| config.try_into::<Inventory>().ok())
                    .unwrap_or_default()
                    .items
                    .iter()
                    .map(|item| declared_item_name(&library, item)),
            );
            let skills = tessera_core::progression::starting_skills(&class)
                .iter()
                .map(|skill| {
                    tessera_core::progression::blueprint_skill(&library, skill)
                        .map(|declaration| declaration.name)
                        .unwrap_or_else(|| skill.clone())
                })
                .collect();
            ClassPreview {
                id: id.clone(),
                name: class.name,
                kit,
                skills,
            }
        })
        .collect()
}

/// An item id's declared display name, else the id itself.
fn declared_item_name(library: &tessera_core::blueprints::BlueprintLibrary, item: &str) -> String {
    library
        .get(item)
        .and_then(|blueprint| blueprint.part("Item"))
        .and_then(|part| part.get("name"))
        .and_then(|name| name.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| item.to_string())
}

/// The pickable race presets in library order. The bare `Race` preset is the
/// inheritance template every race derives from, not a pickable race.
pub fn race_options(world: &World) -> Vec<RaceOption> {
    let library = world.library().read().unwrap_or_else(|p| p.into_inner());
    library
        .ids()
        .filter_map(|id| {
            let race = tessera_core::progression::blueprint_race(&library, id)?;
            (race.name != "Race").then(|| RaceOption {
                id: id.clone(),
                needs_attribute: race.name.eq_ignore_ascii_case("Human"),
                name: race.name,
            })
        })
        .collect()
}

/// The player's gear and attribute rows: the inventory panel's two groups, the
/// five attribute values, and the gear load summary line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GearRows {
    pub equipped: Vec<EquippedRow>,
    pub pack: Vec<PackRow>,
    pub attributes: Vec<(String, i64)>,
    pub load: String,
}

/// Read the player's gear and attributes out of the broker under a read lock,
/// then resolve item names from the library after the lock is released.
pub fn gear_rows(sim: &Sim, world: &World) -> GearRows {
    let player = sim.player_entity();
    let (slots, items, attributes) = {
        let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
        let equipment = broker
            .typed_part::<Equipment>(player, &PartTypeId::new(PART_EQUIPMENT))
            .cloned()
            .unwrap_or_default();
        let inventory = broker
            .typed_part::<Inventory>(player, &PartTypeId::new(PART_INVENTORY))
            .cloned()
            .unwrap_or_default();
        let attributes = broker
            .typed_part::<Attributes>(player, &PartTypeId::new(PART_ATTRIBUTES))
            .cloned();
        let slots = EquipmentSlot::ALL
            .iter()
            .filter(|slot| !equipment.slot(**slot).is_empty())
            .map(|slot| (slot.as_str().to_string(), equipment.slot(*slot).to_string()))
            .collect::<Vec<_>>();
        (slots, inventory.items.clone(), attributes)
    };
    let equipped = slots
        .into_iter()
        .map(|(slot, item)| EquippedRow {
            name: item_name(world, &item),
            slot,
            item,
        })
        .collect();
    let pack = items
        .into_iter()
        .map(|item| PackRow {
            name: item_name(world, &item),
            item,
        })
        .collect();
    let attributes = match &attributes {
        Some(a) => vec![
            ("might".to_string(), a.might),
            ("agility".to_string(), a.agility),
            ("toughness".to_string(), a.toughness),
            ("will".to_string(), a.will),
            ("intellect".to_string(), a.intellect),
        ],
        None => Vec::new(),
    };
    GearRows {
        equipped,
        pack,
        attributes,
        load: sim.gear_line(world, player).unwrap_or_default(),
    }
}

/// Read the panel contents out of the existing read seams: the class and race
/// presets from the blueprint library, the player's gear and attribute rows, the
/// progression table from the console's own read, and the inspect detail for
/// `selected_pack` when one is selected.
///
/// Pure reads: nothing is dispatched, and a missing part degrades to an empty
/// row list rather than an error.
pub fn data(
    sim: &Sim,
    world: &World,
    saves: Vec<String>,
    selected_pack: Option<&str>,
) -> DialogData {
    let gear = gear_rows(sim, world);
    let sheet = sim
        .progression_text(world)
        .map(|text| text.lines().map(str::to_string).collect())
        .unwrap_or_default();
    DialogData {
        classes: class_ids(world),
        class_previews: class_previews(world),
        races: race_options(world),
        equipped: gear.equipped,
        pack: gear.pack,
        saves,
        sheet,
        attributes: gear.attributes,
        detail: selected_pack
            .map(|item| detail_lines(world, item))
            .unwrap_or_default(),
        load: gear.load,
    }
}

/// The display name of an item id (`item_info`'s name, else the id itself).
fn item_name(world: &World, item: &str) -> String {
    tessera_core::items::item_info(world, item)
        .map(|info| info.name)
        .unwrap_or_else(|| item.to_string())
}

/// The inspect pane's lines for one item: the identity line and the numbers the
/// equip resolver reads, exactly as the content declares them.
fn detail_lines(world: &World, item: &str) -> Vec<String> {
    let Some(info) = tessera_core::items::item_info(world, item) else {
        return vec![format!("{item}: no item declaration")];
    };
    let mut lines = vec![
        format!(
            "{}  tier {}  weight {}  price {}",
            info.name, info.tier, info.weight, info.price
        ),
        format!(
            "slot {}  hands {}  dmg {}-{}  acc +{}",
            info.slot, info.hands, info.lo, info.hi, info.accuracy_bonus
        ),
    ];
    if info.ac != 0 || info.block != 0 || !info.resist.is_empty() {
        lines.push(format!(
            "ac {}  block {}  resist {}",
            info.ac,
            info.block,
            profile(&info.resist)
        ));
    }
    lines
}

/// A damage-type profile rendered as `slashing 3 blunt 1` (none → `-`).
fn profile(values: &std::collections::BTreeMap<String, i64>) -> String {
    if values.is_empty() {
        return "-".to_string();
    }
    values
        .iter()
        .map(|(kind, value)| format!("{kind} {value}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Paint one panel centred over the UI grid: a bordered box, the framed title,
/// the rows (with `>` marking the selected one) and the footer hint.
///
/// The box is the accepted logical one placed on the UI profile at [`dense`]
/// density, so it covers the same area it always did while its interior holds
/// twice the characters per row. Rows keep the accepted line positions, and the
/// whole box stays inside the UI grid, so a panel can never bleed past its
/// profile's clip bounds.
pub fn panel_cells(view: &DialogView, atlas: &Atlas) -> Vec<Cell> {
    let widest = view
        .lines
        .iter()
        .map(|line| line.text.chars().count() as u32 + 2)
        .chain(std::iter::once(view.title.chars().count() as u32 + 2))
        .max()
        .unwrap_or(20);
    let width = (widest + 4).clamp(20, SCREEN_W.saturating_sub(2));
    // Borders top and bottom, one footer row, one row per line.
    let height = (view.lines.len() as u32 + 3).clamp(4, SCREEN_H.saturating_sub(2));
    let rect = Rect::new(
        (SCREEN_W - width) / 2,
        (SCREEN_H - height) / 2,
        width,
        height,
    );

    let mut out = panel::panel(rect.dense(), &view.title, atlas);
    let inner = rect.inner();
    if inner.w == 0 || inner.h < 2 {
        return out;
    }
    // The last interior row carries the footer.
    let row_capacity = (inner.h - 1) as usize;
    for (row, line) in view.lines.iter().take(row_capacity).enumerate() {
        let marker = if view.selection == Some(row) {
            '>'
        } else {
            ' '
        };
        let text = format!("{marker}{}", line.text);
        let fg = if line.dim { DIM } else { TEXT };
        out.extend(panel::text_line(
            dense(inner.x),
            dense(inner.y + row as u32),
            dense(inner.w),
            &text,
            fg,
            PANEL_BG,
            atlas,
        ));
    }
    out.extend(panel::text_line(
        dense(inner.x),
        dense(inner.y + inner.h - 1),
        dense(inner.w),
        &view.footer,
        DIM,
        PANEL_BG,
        atlas,
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::BOX_CHARS;
    use crate::ui::state::Back;
    use crate::ui::ui_chars;

    fn render(state: &UiState, data: &DialogData) -> DialogView {
        view(state, data).expect("a panel for this state")
    }

    fn atlas() -> Atlas {
        Atlas::build(&ui_chars())
    }

    /// The whole cell list read back as text (row order is irrelevant for a
    /// "contains" assertion; the layout is asserted by the geometry tests).
    fn joined(cells: &[Cell], atlas: &Atlas) -> String {
        cells
            .iter()
            .map(|c| {
                (0x20u8..=0x7e)
                    .map(|b| b as char)
                    .chain(BOX_CHARS.iter().copied())
                    .find(|ch| atlas.slot(*ch) == c.glyph)
                    .unwrap_or(' ')
            })
            .collect()
    }

    fn data() -> DialogData {
        DialogData {
            classes: vec!["Knight".to_string()],
            class_previews: vec![ClassPreview {
                id: "Knight".to_string(),
                name: "Knight".to_string(),
                kit: vec!["Longsword".to_string(), "Round Shield".to_string()],
                skills: vec![
                    "Chivalry".to_string(),
                    "Blade".to_string(),
                    "Shield Craft".to_string(),
                    "Bulwark".to_string(),
                ],
            }],
            races: vec![
                RaceOption {
                    id: "Race_Human".to_string(),
                    name: "Human".to_string(),
                    needs_attribute: true,
                },
                RaceOption {
                    id: "Race_Elf".to_string(),
                    name: "Elf".to_string(),
                    needs_attribute: false,
                },
            ],
            equipped: vec![EquippedRow {
                slot: "main_hand".to_string(),
                item: "Item_Sword".to_string(),
                name: "Sword".to_string(),
            }],
            pack: vec![PackRow {
                item: "Item_Shield".to_string(),
                name: "Shield".to_string(),
            }],
            saves: vec!["quick".to_string()],
            sheet: vec!["progression: level 1 xp 0/500".to_string()],
            attributes: ATTRIBUTES
                .iter()
                .map(|name| ((*name).to_string(), 10))
                .collect(),
            detail: vec!["Shield tier 1 weight 3".to_string()],
            load: "gear load 2/30".to_string(),
        }
    }

    #[test]
    fn the_title_panel_lists_its_items_and_dims_continue_without_saves() {
        let a = atlas();
        let state = UiState::Title { selection: 0 };
        let view = render(&state, &data());
        let text = joined(&panel_cells(&view, &a), &a);
        assert!(text.contains("New Game"), "title rows: {text}");
        assert!(text.contains("Continue"), "title rows: {text}");

        let mut empty = data();
        empty.saves.clear();
        let dim_view = render(&state, &empty);
        assert!(dim_view.lines[1].dim, "Continue dims with no saves");
        assert!(!view.lines[1].dim);
    }

    #[test]
    fn the_selected_row_carries_the_marker() {
        let a = atlas();
        let view = render(&UiState::Pause { selection: 2 }, &data());
        let cells = panel_cells(&view, &a);
        let markers = cells.iter().filter(|c| c.glyph == a.slot('>')).count();
        assert_eq!(markers, 1, "exactly one selected row");
        assert!(
            joined(&cells, &a).contains(">Continue"),
            "selected row: {}",
            joined(&cells, &a)
        );
    }

    #[test]
    fn the_inventory_panel_lists_both_groups_and_the_detail_pane() {
        let a = atlas();
        let mut dialog = Dialog::new(PanelKind::Inventory, Back::Play);
        let view = render(&UiState::Dialog(dialog.clone()), &data());
        let text = joined(&panel_cells(&view, &a), &a);
        assert!(text.contains("main_hand Sword"), "equipped row: {text}");
        assert!(text.contains("pack      Shield"), "pack row: {text}");
        assert!(text.contains("gear load"), "footer: {text}");

        // Opening the detail pane adds its lines.
        dialog.detail = true;
        let view = render(&UiState::Dialog(dialog), &data());
        let text = joined(&panel_cells(&view, &a), &a);
        assert!(text.contains("tier 1 weight 3"), "detail: {text}");
    }

    #[test]
    fn the_creation_panel_names_the_step_and_highlights_a_row() {
        let a = atlas();
        let mut dialog = Dialog::new(PanelKind::Creation, Back::Title);
        dialog.step = CreationStep::Attribute;
        dialog.selection = 3;
        let view = render(&UiState::Dialog(dialog), &data());
        assert!(view.title.contains("NEW CHARACTER"));
        assert_eq!(view.selection, Some(3));
        let text = joined(&panel_cells(&view, &a), &a);
        assert!(text.contains("+1 attribute"), "footer: {text}");
        assert!(text.contains(">4. will"), "selection: {text}");
    }

    #[test]
    fn the_creation_class_step_shows_the_selected_class_kit_and_rank_one_skills() {
        let a = atlas();
        let mut data = data();
        data.class_previews.push(ClassPreview {
            id: "Cleric".to_string(),
            name: "Cleric".to_string(),
            kit: vec![
                "Mace".to_string(),
                "Brigandine".to_string(),
                "Holy Symbol".to_string(),
            ],
            skills: vec![
                "Restoration".to_string(),
                "Aegis".to_string(),
                "Radiance".to_string(),
                "Devotion".to_string(),
            ],
        });
        data.classes.push("Cleric".to_string());
        let mut dialog = Dialog::new(PanelKind::Creation, Back::Title);
        dialog.selection = 1;
        let view = render(&UiState::Dialog(dialog), &data);
        let text = joined(&panel_cells(&view, &a), &a);
        assert!(text.contains("Cleric"), "the class row: {text}");
        assert!(
            text.contains("kit: Mace, Brigandine, Holy Symbol"),
            "the starting kit row: {text}"
        );
        assert!(
            text.contains("rank I skills: Restoration, Aegis, Radiance, Devotion"),
            "the rank-I skill row: {text}"
        );
        // The preview belongs to the class step only: choosing a race drops it.
        let mut race = Dialog::new(PanelKind::Creation, Back::Title);
        race.step = CreationStep::Race;
        race.class_index = 1;
        let text = joined(&panel_cells(&render(&UiState::Dialog(race), &data), &a), &a);
        assert!(!text.contains("rank I skills"), "race step: {text}");
    }

    #[test]
    fn an_empty_save_list_draws_a_hint_instead_of_a_selection() {
        let a = atlas();
        let mut empty = data();
        empty.saves.clear();
        let dialog = Dialog::new(PanelKind::SaveList, Back::Title);
        let view = render(&UiState::Dialog(dialog), &empty);
        assert_eq!(view.selection, None);
        assert!(view.lines[0].dim);
        let _ = panel_cells(&view, &a);
    }

    #[test]
    fn playing_has_no_panel() {
        assert!(view(&UiState::Play, &data()).is_none());
    }
}
