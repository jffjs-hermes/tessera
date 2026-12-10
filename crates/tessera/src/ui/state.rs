//! The UI state machine: Title, Play, PauseMenu and the dialog panels, plus the
//! key translation that feeds it.
//!
//! [`step`] is a pure function — `(state, key, context) -> (state, effects)` — so
//! every dialog, capture rule and menu outcome is testable headless. It never
//! touches the simulation: it returns [`UiEffect`]s and the caller routes them.
//! Anything that changes the world is a [`crate::devtools::console::ConsoleCommand`]
//! (the dev console's own typed command) or a [`PlayerAction`], so a UI action
//! and its console twin are provably the same code.
//!
//! Dialog capture: while a dialog, the pause menu or the title screen is open,
//! movement never reaches the simulation — the keys navigate the panel instead.

use crate::devtools::console::ConsoleCommand;
use crate::sim::PlayerAction;

use super::snapshot::BarEntry;
use super::targeting::{self, TargetStep, Targeting};
use tessera_core::events::Point;
use tessera_core::kinds::AbilityTarget;
use tessera_core::targeting::TargetPreview;

/// The title screen's menu items, in order.
pub const TITLE_ITEMS: [&str; 3] = ["New Game", "Continue", "Quit"];
/// The pause menu's items, in order.
pub const PAUSE_ITEMS: [&str; 5] = ["Resume", "Save", "Continue", "New Game", "Quit"];
/// The five attributes, in the order the creation and sheet screens list them.
pub const ATTRIBUTES: [&str; 5] = ["might", "agility", "toughness", "will", "intellect"];
/// The fixed save name the pause menu writes (`saves/quick.tess`).
pub const SAVE_NAME: &str = "quick";

/// Which panel a [`UiState::Dialog`] is showing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelKind {
    Inventory,
    Sheet,
    Creation,
    SaveList,
}

/// The creation screen's step: class, then race, then (Human only) the one
/// attribute the race's +1 has to go to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CreationStep {
    Class,
    Race,
    Attribute,
}

/// Where a dialog closes back to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Back {
    Title,
    Pause(usize),
    Play,
}

/// One open dialog: its kind, the selected row, and the per-panel sub-state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dialog {
    pub kind: PanelKind,
    pub selection: usize,
    /// Inventory: the inspect detail pane is open for the selected pack row.
    pub detail: bool,
    /// Creation: which step the flow is on.
    pub step: CreationStep,
    /// Creation: the confirmed class row (its index in the class list).
    pub class_index: usize,
    /// Creation: the confirmed race row (its index in the race list).
    pub race_index: usize,
    pub back: Back,
}

impl Dialog {
    /// A fresh dialog of `kind`, closing back to `back`.
    pub fn new(kind: PanelKind, back: Back) -> Self {
        Self {
            kind,
            selection: 0,
            detail: false,
            step: CreationStep::Class,
            class_index: 0,
            race_index: 0,
            back,
        }
    }
}

/// The whole UI state. The app boots into [`UiState::Title`]; the headless
/// paths never construct one at all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UiState {
    Title {
        selection: usize,
    },
    Play,
    /// An ability slot is waiting for a target: the aim cursor is open and
    /// movement keys steer it instead of the player.
    Targeting(Targeting),
    Pause {
        selection: usize,
    },
    Dialog(Dialog),
}

impl UiState {
    /// The boot state: the title screen with its first item selected.
    pub fn title() -> Self {
        UiState::Title { selection: 0 }
    }

    /// Whether keys are captured by a panel right now (nothing reaches the sim).
    #[allow(dead_code)] // asserted by the state-machine tests
    pub fn captures_input(&self) -> bool {
        !matches!(self, UiState::Play)
    }
}

/// A normalized key the UI understands — independent of the windowing library
/// so the machine stays testable headless.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiKey {
    /// One grid step in `(dx, dy)` (all eight directions, plus the numpad).
    Move(i32, i32),
    Wait,
    Zap,
    Bash,
    Confirm,
    Cancel,
    /// `r`: return the selected equipped item to the pack.
    Unequip,
    OpenInventory,
    OpenSheet,
    /// `1`–`9`: an attribute/slot digit (kept 1-based, as pressed).
    Digit(u8),
}

/// Translate one key token into a [`UiKey`]. The tokens are the ones the window
/// layer produces: `up`/`down`/`left`/`right` and the four diagonals, `wait`,
/// `zap`, `bash`, `enter`, `esc`, `r`, `i`, `p` and the digits. Unknown tokens
/// are `None` (the key is ignored).
pub fn translate(token: &str) -> Option<UiKey> {
    let key = match token {
        "up" => UiKey::Move(0, -1),
        "down" => UiKey::Move(0, 1),
        "left" => UiKey::Move(-1, 0),
        "right" => UiKey::Move(1, 0),
        "up_left" => UiKey::Move(-1, -1),
        "up_right" => UiKey::Move(1, -1),
        "down_left" => UiKey::Move(-1, 1),
        "down_right" => UiKey::Move(1, 1),
        "wait" => UiKey::Wait,
        "zap" => UiKey::Zap,
        "bash" => UiKey::Bash,
        "enter" => UiKey::Confirm,
        "esc" => UiKey::Cancel,
        "r" => UiKey::Unequip,
        "i" => UiKey::OpenInventory,
        "p" => UiKey::OpenSheet,
        digit if digit.len() == 1 => {
            let ch = digit.chars().next()?;
            if ch.is_ascii_digit() && ch != '0' {
                UiKey::Digit(ch.to_digit(10)? as u8)
            } else {
                return None;
            }
        }
        _ => return None,
    };
    Some(key)
}

/// One creation choice the race list offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RaceOption {
    /// The blueprint id the creation seam takes (`Race_Human`).
    pub id: String,
    /// The display name from the race preset (`Human`).
    pub name: String,
    /// Whether this race needs the +1 attribute choice step (Human does).
    pub needs_attribute: bool,
}

/// Everything [`step`] reads beyond the state itself. The caller builds it from
/// the same read seams the panels draw from, so selection and drawing agree.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StepCtx {
    /// Class blueprint ids, in library order.
    pub classes: Vec<String>,
    /// Race presets, in library order.
    pub races: Vec<RaceOption>,
    /// Occupied equipment slots, canonical order (the inventory panel's first
    /// row group).
    pub equipped: Vec<String>,
    /// Pack item ids, pack order (the inventory panel's second row group).
    pub pack: Vec<String>,
    /// Save names, newest first (the continue list's rows).
    pub saves: Vec<String>,
    /// The acting player entity: the target of a `user`-mode use.
    pub actor: Option<hecs::Entity>,
    /// The player's cell, where an aim cursor opens.
    pub origin: Option<Point>,
    /// The selectable bar entries, in slot order (the ability bar's digit `n`
    /// selects entry `n - 1`). Built from the snapshot's filtered slot list, so
    /// rendering and input share one order.
    pub bar: Vec<BarEntry>,
    /// The native preview of the open aim cursor (empty while none is open).
    pub preview: TargetPreview,
}

impl StepCtx {
    /// The number of selectable rows in the open dialog.
    pub fn inventory_rows(&self) -> usize {
        self.equipped.len() + self.pack.len()
    }
}

/// What the caller should do after a step. Effects run in the order returned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UiEffect {
    /// Submit this action to the simulation (movement, wait, Zap, Bash).
    Player(PlayerAction),
    /// Execute this console command — the same typed command the dev console
    /// runs, so the seam is shared by construction.
    Command(ConsoleCommand),
    /// Rebuild the zone's start state (the New Game item).
    NewGame,
    /// Put this line in the message log (a menu result stays observable).
    Message(String),
    /// Leave the process (a menu's Quit row, and Esc on the title screen).
    Quit,
}

/// The result of one step: the next state and the effects to perform.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub state: UiState,
    pub effects: Vec<UiEffect>,
}

impl Step {
    fn new(state: UiState, effects: Vec<UiEffect>) -> Self {
        Self { state, effects }
    }

    fn keep(state: UiState) -> Self {
        Self::new(state, Vec::new())
    }
}

/// Resolve one key against the current state.
pub fn step(state: &UiState, key: UiKey, ctx: &StepCtx) -> Step {
    match state {
        UiState::Title { selection } => title_step(*selection, key, ctx),
        UiState::Play => play_step(key, ctx),
        UiState::Targeting(targeting) => targeting_step(targeting, key, ctx),
        UiState::Pause { selection } => pause_step(*selection, key),
        UiState::Dialog(dialog) => dialog_step(dialog, key, ctx),
    }
}

fn title_step(selection: usize, key: UiKey, ctx: &StepCtx) -> Step {
    let mut selection = clamp_selection(selection, TITLE_ITEMS.len());
    let state = UiState::Title { selection };
    match key {
        UiKey::Cancel => Step::new(state, vec![UiEffect::Quit]),
        UiKey::Move(_, dy) => {
            selection = shift(selection, TITLE_ITEMS.len(), dy);
            Step::keep(UiState::Title { selection })
        }
        UiKey::Confirm => match selection {
            0 => Step::new(new_game_creation(Back::Title), vec![UiEffect::NewGame]),
            1 if ctx.saves.is_empty() => Step::new(state, vec![no_saves()]),
            1 => Step::new(
                UiState::Dialog(Dialog::new(PanelKind::SaveList, Back::Title)),
                Vec::new(),
            ),
            _ => Step::new(state, vec![UiEffect::Quit]),
        },
        _ => Step::keep(state),
    }
}

fn play_step(key: UiKey, ctx: &StepCtx) -> Step {
    match key {
        UiKey::Cancel => Step::keep(UiState::Pause { selection: 0 }),
        UiKey::OpenInventory => Step::keep(UiState::Dialog(Dialog::new(
            PanelKind::Inventory,
            Back::Play,
        ))),
        UiKey::OpenSheet => Step::keep(UiState::Dialog(Dialog::new(PanelKind::Sheet, Back::Play))),
        UiKey::Move(dx, dy) => Step::new(
            UiState::Play,
            vec![UiEffect::Player(PlayerAction::Move { dx, dy })],
        ),
        UiKey::Wait => Step::new(UiState::Play, vec![UiEffect::Player(PlayerAction::Wait)]),
        UiKey::Zap => Step::new(UiState::Play, vec![UiEffect::Player(PlayerAction::Zap)]),
        UiKey::Bash => Step::new(UiState::Play, vec![UiEffect::Player(PlayerAction::Bash)]),
        UiKey::Digit(n) => use_slot(ctx, n),
        UiKey::Confirm | UiKey::Unequip => Step::keep(UiState::Play),
    }
}

/// A bar digit: fire a `user`-mode slot straight away, otherwise open the
/// targeting cursor for that slot. A digit past the last selectable slot, or a
/// bar the caller could not resolve, does nothing — so an excluded passive or
/// reactive declaration is unreachable from the keyboard. The native use is
/// named by the granted-list index the entry carries, never by the digit.
fn use_slot(ctx: &StepCtx, digit: u8) -> Step {
    let slot = digit.saturating_sub(1) as usize;
    let (Some(entry), Some(actor)) = (ctx.bar.get(slot).copied(), ctx.actor) else {
        return Step::keep(UiState::Play);
    };
    if entry.target == AbilityTarget::User {
        return Step::new(
            UiState::Play,
            vec![UiEffect::Player(PlayerAction::UseAbility {
                index: entry.index,
                target: actor,
                at: None,
            })],
        );
    }
    let origin = ctx.origin.unwrap_or(Point::new(0, 0));
    Step::keep(UiState::Targeting(Targeting::new(
        entry.index as usize,
        entry.target,
        origin,
    )))
}

/// One key while a targeting cursor is open: the native preview decides
/// whether a confirm has a legal entity, and Esc leaves without a use.
fn targeting_step(targeting: &Targeting, key: UiKey, ctx: &StepCtx) -> Step {
    match targeting::step(targeting, key, &ctx.preview) {
        TargetStep::Keep(next) => Step::keep(UiState::Targeting(next)),
        TargetStep::Cancel => Step::keep(UiState::Play),
        TargetStep::Submit { index, target, at } => Step::new(
            UiState::Play,
            vec![UiEffect::Player(PlayerAction::UseAbility {
                index,
                target,
                at,
            })],
        ),
    }
}

fn pause_step(selection: usize, key: UiKey) -> Step {
    let mut selection = clamp_selection(selection, PAUSE_ITEMS.len());
    match key {
        UiKey::Cancel => Step::keep(UiState::Play),
        UiKey::Move(_, dy) => {
            selection = shift(selection, PAUSE_ITEMS.len(), dy);
            Step::keep(UiState::Pause { selection })
        }
        UiKey::Confirm => match selection {
            0 => Step::keep(UiState::Play),
            1 => Step::new(
                UiState::Play,
                vec![UiEffect::Command(ConsoleCommand::Save {
                    name: SAVE_NAME.to_string(),
                })],
            ),
            2 => Step::new(
                UiState::Dialog(Dialog::new(PanelKind::SaveList, Back::Pause(selection))),
                Vec::new(),
            ),
            3 => Step::new(
                new_game_creation(Back::Play),
                vec![
                    UiEffect::NewGame,
                    UiEffect::Message("unsaved turns since last save are lost".to_string()),
                ],
            ),
            // The last row is Quit: the same effect title Quit and the title
            // screen's Esc produce, so the caller's one exit path serves all
            // three. Exactly one effect — nothing is submitted to the sim.
            _ => Step::new(UiState::Pause { selection }, vec![UiEffect::Quit]),
        },
        _ => Step::keep(UiState::Pause { selection }),
    }
}

fn dialog_step(dialog: &Dialog, key: UiKey, ctx: &StepCtx) -> Step {
    match dialog.kind {
        PanelKind::Inventory => inventory_step(dialog, key, ctx),
        PanelKind::Sheet => sheet_step(dialog, key),
        PanelKind::Creation => creation_step(dialog, key, ctx),
        PanelKind::SaveList => save_list_step(dialog, key, ctx),
    }
}

fn inventory_step(dialog: &Dialog, key: UiKey, ctx: &StepCtx) -> Step {
    let rows = ctx.inventory_rows();
    let mut dialog = dialog.clone();
    dialog.selection = clamp_selection(dialog.selection, rows);
    match key {
        UiKey::Cancel => {
            if dialog.detail {
                dialog.detail = false;
                Step::keep(UiState::Dialog(dialog))
            } else {
                Step::keep(back_to(dialog.back))
            }
        }
        UiKey::Move(_, dy) => {
            dialog.selection = shift(dialog.selection, rows, dy);
            // Moving off a row closes its detail pane.
            dialog.detail = false;
            Step::keep(UiState::Dialog(dialog))
        }
        UiKey::Unequip => match ctx.equipped.get(dialog.selection) {
            Some(slot) => Step::new(
                UiState::Dialog(dialog),
                vec![UiEffect::Command(ConsoleCommand::Unequip {
                    slot: slot.clone(),
                })],
            ),
            // `r` on a pack row has nothing to unequip.
            None => Step::keep(UiState::Dialog(dialog)),
        },
        UiKey::Confirm => {
            if dialog.selection < ctx.equipped.len() {
                // An equipped row confirms by taking the item back.
                let slot = ctx.equipped[dialog.selection].clone();
                Step::new(
                    UiState::Dialog(dialog),
                    vec![UiEffect::Command(ConsoleCommand::Unequip { slot })],
                )
            } else {
                let index = dialog.selection - ctx.equipped.len();
                match ctx.pack.get(index) {
                    // First confirm opens the inspect detail; the second equips.
                    Some(_) if !dialog.detail => {
                        dialog.detail = true;
                        Step::keep(UiState::Dialog(dialog))
                    }
                    Some(item) => Step::new(
                        UiState::Dialog(dialog),
                        vec![UiEffect::Command(ConsoleCommand::Equip {
                            item: item.clone(),
                            slot: None,
                        })],
                    ),
                    None => Step::keep(UiState::Dialog(dialog)),
                }
            }
        }
        _ => Step::keep(UiState::Dialog(dialog)),
    }
}

fn sheet_step(dialog: &Dialog, key: UiKey) -> Step {
    let mut dialog = dialog.clone();
    dialog.selection = clamp_selection(dialog.selection, ATTRIBUTES.len());
    match key {
        UiKey::Cancel => Step::keep(back_to(dialog.back)),
        UiKey::Move(_, dy) => {
            dialog.selection = shift(dialog.selection, ATTRIBUTES.len(), dy);
            Step::keep(UiState::Dialog(dialog))
        }
        UiKey::Digit(n) if (1..=ATTRIBUTES.len() as u8).contains(&n) => {
            dialog.selection = n as usize - 1;
            Step::keep(UiState::Dialog(dialog))
        }
        UiKey::Confirm => Step::new(
            UiState::Dialog(dialog.clone()),
            vec![UiEffect::Command(ConsoleCommand::Spend {
                attribute: ATTRIBUTES[dialog.selection].to_string(),
            })],
        ),
        _ => Step::keep(UiState::Dialog(dialog)),
    }
}

fn creation_step(dialog: &Dialog, key: UiKey, ctx: &StepCtx) -> Step {
    let mut dialog = dialog.clone();
    match dialog.step {
        CreationStep::Class => {
            let len = ctx.classes.len();
            dialog.selection = clamp_selection(dialog.selection, len);
            match key {
                UiKey::Cancel => Step::keep(back_to(dialog.back)),
                UiKey::Move(_, dy) => {
                    dialog.selection = shift(dialog.selection, len, dy);
                    Step::keep(UiState::Dialog(dialog))
                }
                UiKey::Confirm if len > 0 => {
                    dialog.class_index = dialog.selection;
                    dialog.step = CreationStep::Race;
                    dialog.selection = 0;
                    Step::keep(UiState::Dialog(dialog))
                }
                _ => Step::keep(UiState::Dialog(dialog)),
            }
        }
        CreationStep::Race => {
            let len = ctx.races.len();
            dialog.selection = clamp_selection(dialog.selection, len);
            match key {
                // Back a step rather than abandoning the whole flow.
                UiKey::Cancel => {
                    dialog.step = CreationStep::Class;
                    dialog.selection = dialog.class_index;
                    Step::keep(UiState::Dialog(dialog))
                }
                UiKey::Move(_, dy) => {
                    dialog.selection = shift(dialog.selection, len, dy);
                    Step::keep(UiState::Dialog(dialog))
                }
                UiKey::Confirm => match ctx.races.get(dialog.selection) {
                    Some(race) if race.needs_attribute => {
                        dialog.race_index = dialog.selection;
                        dialog.step = CreationStep::Attribute;
                        dialog.selection = 0;
                        Step::keep(UiState::Dialog(dialog))
                    }
                    Some(_) => {
                        dialog.race_index = dialog.selection;
                        Step::new(UiState::Play, vec![create_effect(ctx, &dialog, None)])
                    }
                    None => Step::keep(UiState::Dialog(dialog)),
                },
                _ => Step::keep(UiState::Dialog(dialog)),
            }
        }
        CreationStep::Attribute => {
            let len = ATTRIBUTES.len();
            dialog.selection = clamp_selection(dialog.selection, len);
            match key {
                UiKey::Cancel => {
                    dialog.step = CreationStep::Race;
                    dialog.selection = dialog.race_index;
                    Step::keep(UiState::Dialog(dialog))
                }
                UiKey::Move(_, dy) => {
                    dialog.selection = shift(dialog.selection, len, dy);
                    Step::keep(UiState::Dialog(dialog))
                }
                UiKey::Digit(n) if (1..=len as u8).contains(&n) => {
                    dialog.selection = n as usize - 1;
                    Step::keep(UiState::Dialog(dialog))
                }
                UiKey::Confirm => Step::new(
                    UiState::Play,
                    vec![create_effect(
                        ctx,
                        &dialog,
                        Some(ATTRIBUTES[dialog.selection]),
                    )],
                ),
                _ => Step::keep(UiState::Dialog(dialog)),
            }
        }
    }
}

fn save_list_step(dialog: &Dialog, key: UiKey, ctx: &StepCtx) -> Step {
    let mut dialog = dialog.clone();
    dialog.selection = clamp_selection(dialog.selection, ctx.saves.len());
    match key {
        UiKey::Cancel => Step::keep(back_to(dialog.back)),
        UiKey::Move(_, dy) => {
            dialog.selection = shift(dialog.selection, ctx.saves.len(), dy);
            Step::keep(UiState::Dialog(dialog))
        }
        UiKey::Confirm => match ctx.saves.get(dialog.selection) {
            Some(name) => Step::new(
                UiState::Play,
                vec![UiEffect::Command(ConsoleCommand::Load {
                    name: name.clone(),
                })],
            ),
            None => Step::keep(UiState::Dialog(dialog)),
        },
        _ => Step::keep(UiState::Dialog(dialog)),
    }
}

/// The creation command for the dialog's confirmed class/race rows.
fn create_effect(ctx: &StepCtx, dialog: &Dialog, attribute: Option<&str>) -> UiEffect {
    UiEffect::Command(ConsoleCommand::Create {
        class: ctx
            .classes
            .get(dialog.class_index)
            .cloned()
            .unwrap_or_default(),
        race: ctx.races.get(dialog.race_index).map(|r| r.id.clone()),
        attribute: attribute.map(str::to_string),
    })
}

fn new_game_creation(back: Back) -> UiState {
    UiState::Dialog(Dialog::new(PanelKind::Creation, back))
}

fn no_saves() -> UiEffect {
    UiEffect::Message("no saves to continue".to_string())
}

fn back_to(back: Back) -> UiState {
    match back {
        Back::Title => UiState::Title { selection: 0 },
        Back::Pause(selection) => UiState::Pause { selection },
        Back::Play => UiState::Play,
    }
}

/// Clamp a selection into `0..len` (and to `0` when the list is empty).
fn clamp_selection(selection: usize, len: usize) -> usize {
    if len == 0 { 0 } else { selection.min(len - 1) }
}

/// Move a selection by a vertical key delta, clamped into the list.
fn shift(selection: usize, len: usize, dy: i32) -> usize {
    if len == 0 {
        return 0;
    }
    let next = selection as i64 + dy.signum() as i64;
    next.clamp(0, len as i64 - 1) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shorthand so a local `let step = ...` never shadows the step function.
    fn run(state: &UiState, key: UiKey, ctx: &StepCtx) -> Step {
        step(state, key, ctx)
    }

    fn ctx() -> StepCtx {
        StepCtx {
            classes: vec!["Knight".to_string()],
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
            equipped: vec!["main_hand".to_string()],
            pack: vec!["Item_Longsword".to_string(), "Item_Shield".to_string()],
            saves: vec!["quick".to_string()],
            ..StepCtx::default()
        }
    }

    fn walk(state: &UiState, keys: &[UiKey], ctx: &StepCtx) -> Step {
        let mut state = state.clone();
        let mut effects = Vec::new();
        for key in keys {
            let step = run(&state, *key, ctx);
            state = step.state;
            effects.extend(step.effects);
        }
        Step::new(state, effects)
    }

    #[test]
    fn a_digit_token_translates_and_zero_does_not() {
        assert_eq!(translate("3"), Some(UiKey::Digit(3)));
        assert_eq!(translate("0"), None);
        assert_eq!(translate("q"), None);
        assert_eq!(translate("up_left"), Some(UiKey::Move(-1, -1)));
        assert_eq!(translate("enter"), Some(UiKey::Confirm));
    }

    #[test]
    fn movement_keys_are_captured_by_any_open_panel() {
        let c = ctx();
        let title = UiState::title();
        assert!(title.captures_input());
        // Up on the title moves the menu cursor, never the player.
        let step = run(&title, UiKey::Move(0, 1), &c);
        assert_eq!(step.state, UiState::Title { selection: 1 });
        assert!(step.effects.is_empty());

        // The pause menu captures too.
        let pause = UiState::Pause { selection: 0 };
        let step = run(&pause, UiKey::Move(-1, 0), &c);
        assert_eq!(step.state, pause);
        assert!(step.effects.is_empty());

        // Play is the only state that reaches the sim.
        let step = run(&UiState::Play, UiKey::Move(0, 1), &c);
        assert_eq!(
            step.effects,
            vec![UiEffect::Player(PlayerAction::Move { dx: 0, dy: 1 })]
        );
    }

    #[test]
    fn esc_closes_a_dialog_then_pauses_then_quits_the_title() {
        let c = ctx();
        // Play -> pause.
        let step = run(&UiState::Play, UiKey::Cancel, &c);
        assert_eq!(step.state, UiState::Pause { selection: 0 });
        // Pause -> play.
        let step = run(&step.state, UiKey::Cancel, &c);
        assert_eq!(step.state, UiState::Play);
        // Title Esc quits instead of opening a menu.
        let step = run(&UiState::title(), UiKey::Cancel, &c);
        assert_eq!(step.effects, vec![UiEffect::Quit]);
    }

    #[test]
    fn esc_closes_the_inventory_back_to_play_and_the_detail_pane_first() {
        let c = ctx();
        let inventory = walk(&UiState::title(), &[UiKey::Confirm], &c);
        assert!(matches!(inventory.state, UiState::Dialog(_)));
        // Enter the pack, select with the arrows.
        let opened = run(&UiState::Play, UiKey::OpenInventory, &c);
        assert!(matches!(opened.state, UiState::Dialog(_)));
        let step = run(&opened.state, UiKey::Move(0, 1), &c);
        let step = run(&step.state, UiKey::Confirm, &c);
        let UiState::Dialog(dialog) = &step.state else {
            panic!("expected the inventory dialog");
        };
        assert!(dialog.detail, "the first confirm opens the detail pane");
        let step = run(&step.state, UiKey::Cancel, &c);
        let UiState::Dialog(dialog) = &step.state else {
            panic!("expected the inventory dialog");
        };
        assert!(!dialog.detail, "Esc closes the detail pane first");
        let step = run(&step.state, UiKey::Cancel, &c);
        assert_eq!(step.state, UiState::Play, "then the panel");
    }

    #[test]
    fn the_title_menu_offers_continue_only_when_saves_exist() {
        let mut c = ctx();
        c.saves.clear();
        let step = walk(&UiState::title(), &[UiKey::Move(0, 1), UiKey::Confirm], &c);
        assert_eq!(
            step.effects,
            vec![UiEffect::Message("no saves to continue".to_string())]
        );
        assert!(matches!(step.state, UiState::Title { .. }));

        let step = walk(
            &UiState::title(),
            &[UiKey::Move(0, 1), UiKey::Confirm],
            &ctx(),
        );
        match step.state {
            UiState::Dialog(dialog) => assert_eq!(dialog.kind, PanelKind::SaveList),
            other => panic!("expected the save list, got {other:?}"),
        }
    }

    #[test]
    fn the_pause_menu_saves_to_the_fixed_name_and_resumes() {
        let c = ctx();
        let pause = UiState::Pause { selection: 0 };
        let save = run(&pause, UiKey::Move(0, 1), &c);
        let save = run(&save.state, UiKey::Confirm, &c);
        assert_eq!(
            save.effects,
            vec![UiEffect::Command(ConsoleCommand::Save {
                name: SAVE_NAME.to_string()
            })]
        );
        assert_eq!(save.state, UiState::Play, "saving resumes play");
    }

    #[test]
    fn new_game_from_the_pause_menu_confirms_and_rebuilds() {
        let c = ctx();
        let mut state = UiState::Pause { selection: 0 };
        for _ in 0..3 {
            state = run(&state, UiKey::Move(0, 1), &c).state;
        }
        let step = run(&state, UiKey::Confirm, &c);
        assert_eq!(step.effects.first(), Some(&UiEffect::NewGame));
        assert!(matches!(step.effects.get(1), Some(UiEffect::Message(_))));
        match step.state {
            UiState::Dialog(dialog) => {
                assert_eq!(dialog.kind, PanelKind::Creation);
                assert_eq!(dialog.back, Back::Play);
            }
            other => panic!("expected the creation screen, got {other:?}"),
        }
    }

    #[test]
    fn the_pause_menu_quit_row_quits_and_resume_does_not() {
        let c = ctx();
        let pause = UiState::Pause { selection: 0 };
        // Resume (row 0) returns to play without leaving the process.
        let step = run(&pause, UiKey::Confirm, &c);
        assert_eq!(step.state, UiState::Play);
        assert!(step.effects.is_empty());
        // The last row is Quit: exactly one Quit effect, no turn, no message.
        let quit = UiState::Pause {
            selection: PAUSE_ITEMS.len() - 1,
        };
        assert_eq!(PAUSE_ITEMS[PAUSE_ITEMS.len() - 1], "Quit");
        let step = run(&quit, UiKey::Confirm, &c);
        assert_eq!(step.effects, vec![UiEffect::Quit]);
        assert_eq!(
            step.state, quit,
            "the menu stays where it was on the way out"
        );
    }

    #[test]
    fn human_creation_takes_the_attribute_step_and_elf_does_not() {
        let c = ctx();
        let creation = new_game_creation(Back::Title);
        // Class -> race -> Human needs an attribute.
        let step = run(&creation, UiKey::Confirm, &c);
        let step = run(&step.state, UiKey::Confirm, &c);
        let UiState::Dialog(dialog) = &step.state else {
            panic!("expected the creation dialog");
        };
        assert_eq!(dialog.step, CreationStep::Attribute);
        let step = run(&step.state, UiKey::Digit(2), &c);
        let step = run(&step.state, UiKey::Confirm, &c);
        assert_eq!(
            step.effects,
            vec![UiEffect::Command(ConsoleCommand::Create {
                class: "Knight".to_string(),
                race: Some("Race_Human".to_string()),
                attribute: Some("agility".to_string()),
            })]
        );
        assert_eq!(step.state, UiState::Play);

        // Elf skips the attribute step and creates immediately.
        let step = run(&creation, UiKey::Confirm, &c);
        let step = run(&step.state, UiKey::Move(0, 1), &c);
        let step = run(&step.state, UiKey::Confirm, &c);
        assert_eq!(
            step.effects,
            vec![UiEffect::Command(ConsoleCommand::Create {
                class: "Knight".to_string(),
                race: Some("Race_Elf".to_string()),
                attribute: None,
            })]
        );
        assert_eq!(step.state, UiState::Play);
    }

    #[test]
    fn the_inventory_panel_equips_on_the_second_confirm_and_unequips_on_r() {
        let c = ctx();
        let opened = run(&UiState::Play, UiKey::OpenInventory, &c);
        // Row 1 is the first pack item (row 0 is main_hand).
        let step = walk(
            &opened.state,
            &[UiKey::Move(0, 1), UiKey::Confirm, UiKey::Confirm],
            &c,
        );
        assert_eq!(
            step.effects,
            vec![UiEffect::Command(ConsoleCommand::Equip {
                item: "Item_Longsword".to_string(),
                slot: None,
            })]
        );
        // `r` on the equipped row returns it to the pack.
        let step = run(&opened.state, UiKey::Unequip, &c);
        assert_eq!(
            step.effects,
            vec![UiEffect::Command(ConsoleCommand::Unequip {
                slot: "main_hand".to_string()
            })]
        );
    }

    #[test]
    fn the_sheet_spends_the_selected_attribute() {
        let c = ctx();
        let opened = run(&UiState::Play, UiKey::OpenSheet, &c);
        let step = run(&opened.state, UiKey::Digit(4), &c);
        let step = run(&step.state, UiKey::Confirm, &c);
        assert_eq!(
            step.effects,
            vec![UiEffect::Command(ConsoleCommand::Spend {
                attribute: "will".to_string()
            })]
        );
    }

    #[test]
    fn the_continue_list_loads_the_selected_save_and_returns_to_play() {
        let c = ctx();
        let list = UiState::Dialog(Dialog::new(PanelKind::SaveList, Back::Pause(2)));
        let step = run(&list, UiKey::Confirm, &c);
        assert_eq!(
            step.effects,
            vec![UiEffect::Command(ConsoleCommand::Load {
                name: "quick".to_string()
            })]
        );
        assert_eq!(step.state, UiState::Play);
        // Esc returns to the pause menu it came from.
        let step = run(&list, UiKey::Cancel, &c);
        assert_eq!(step.state, UiState::Pause { selection: 2 });
    }

    #[test]
    fn an_empty_inventory_cannot_be_confirmed_into_an_equip() {
        let c = StepCtx::default();
        let opened = run(&UiState::Play, UiKey::OpenInventory, &c);
        let step = walk(&opened.state, &[UiKey::Confirm, UiKey::Unequip], &c);
        assert!(step.effects.is_empty(), "nothing to equip or unequip");
        assert_eq!(step.state, opened.state);
    }

    fn actor() -> hecs::Entity {
        // hecs packs the generation in the high half; a live-shaped id needs a
        // non-zero generation.
        hecs::Entity::from_bits((1u64 << 32) | 9).expect("entity bits")
    }

    fn bar_ctx() -> StepCtx {
        StepCtx {
            actor: Some(actor()),
            origin: Some(Point::new(4, 4)),
            bar: vec![
                BarEntry {
                    index: 0,
                    target: AbilityTarget::User,
                },
                BarEntry {
                    index: 1,
                    target: AbilityTarget::Adjacent,
                },
                BarEntry {
                    index: 2,
                    target: AbilityTarget::Line { range: 5 },
                },
            ],
            ..StepCtx::default()
        }
    }

    #[test]
    fn a_digit_fires_a_user_mode_slot_immediately() {
        let step = run(&UiState::Play, UiKey::Digit(1), &bar_ctx());
        assert_eq!(
            step.effects,
            vec![UiEffect::Player(PlayerAction::UseAbility {
                index: 0,
                target: actor(),
                at: None,
            })],
            "a self-targeted slot spends its turn at once"
        );
        assert_eq!(step.state, UiState::Play);
    }

    #[test]
    fn a_digit_opens_the_aim_cursor_for_the_targeted_modes() {
        let c = bar_ctx();
        let step = run(&UiState::Play, UiKey::Digit(2), &c);
        assert_eq!(
            step.state,
            UiState::Targeting(Targeting::new(1, AbilityTarget::Adjacent, Point::new(4, 4)))
        );
        assert!(step.effects.is_empty(), "opening the cursor spends nothing");
        let step = run(&UiState::Play, UiKey::Digit(3), &c);
        assert!(matches!(step.state, UiState::Targeting(_)));
        // A digit past the last granted slot is ignored.
        let step = run(&UiState::Play, UiKey::Digit(7), &c);
        assert_eq!(step.state, UiState::Play);
        assert!(step.effects.is_empty());
    }

    #[test]
    fn a_digit_names_the_bar_entrys_granted_index_not_the_digit() {
        // A filtered bar: slot 1 is the third granted ability because two
        // non-activatable declarations sit ahead of it.
        let ctx = StepCtx {
            actor: Some(actor()),
            bar: vec![
                BarEntry {
                    index: 2,
                    target: AbilityTarget::User,
                },
                BarEntry {
                    index: 5,
                    target: AbilityTarget::Adjacent,
                },
            ],
            ..StepCtx::default()
        };
        let step = run(&UiState::Play, UiKey::Digit(1), &ctx);
        assert_eq!(
            step.effects,
            vec![UiEffect::Player(PlayerAction::UseAbility {
                index: 2,
                target: actor(),
                at: None,
            })],
            "slot 1 uses the granted entry it carries"
        );
        let step = run(&UiState::Play, UiKey::Digit(2), &ctx);
        let UiState::Targeting(targeting) = step.state else {
            panic!("the adjacent entry opens the cursor");
        };
        assert_eq!(targeting.slot, 5, "the cursor carries the granted index");
        // Slots past the filtered bar are ignored: excluded kinds are not
        // reachable by pressing a spare digit.
        let step = run(&UiState::Play, UiKey::Digit(3), &ctx);
        assert_eq!(step.state, UiState::Play);
        assert!(step.effects.is_empty());
    }

    #[test]
    fn a_targeting_cursor_captures_movement_and_esc_leaves_it_for_free() {
        let c = bar_ctx();
        let open = run(&UiState::Play, UiKey::Digit(3), &c);
        assert!(open.state.captures_input());
        let UiState::Targeting(_targeting) = open.state else {
            panic!("a ranged slot opens the cursor");
        };
        let step = run(&open.state, UiKey::Move(1, 0), &c);
        let UiState::Targeting(moved) = step.state else {
            panic!("the cursor stays open");
        };
        assert_eq!(moved.cursor, Point::new(5, 4), "the aim cell moved");
        assert!(step.effects.is_empty(), "steering the cursor is free");
        let step = run(&step.state, UiKey::Cancel, &c);
        assert_eq!(step.state, UiState::Play);
        assert!(step.effects.is_empty(), "Esc submits no use and no turn");
    }

    #[test]
    fn a_confirm_on_an_empty_legal_set_submits_nothing() {
        let c = bar_ctx();
        let open = run(&UiState::Play, UiKey::Digit(2), &c);
        let step = run(&open.state, UiKey::Confirm, &c);
        assert!(step.effects.is_empty(), "no legal target, no use");
        assert!(matches!(step.state, UiState::Targeting(_)));
    }
}
