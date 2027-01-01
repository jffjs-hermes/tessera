//! Headless acceptance tests for the menu/panel increment: the dialog state
//! machine's capture and Esc semantics, the save listing, the seam parity
//! between a UI action and its console twin, the native equipment refusal, and
//! the save → continue round trip (including the drawn tiles).
//!
//! Everything here drives the shipped content (base pack + campaign mod) through
//! the public seams — no window, no egui, no private hooks.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use hecs::Entity;
use tessera::devtools::console::{self, ConsoleCommand, ConsoleContext, ConsoleOutcome};
use tessera::mods::{Overlay, apply_mod_patches, discover_sources};
use tessera::scripting::ScriptBridge;
use tessera::sim::{PlayerAction, Sim, build_cells_at};
use tessera::ui::dialog;
use tessera::ui::layout::WORLD_RECT;
use tessera::ui::state::{self, StepCtx, UiEffect, UiKey, UiState};
use tessera::ui::ui_chars;
use tessera_core::ecs::{EntityBroker, PartTypeId};
use tessera_core::events::{PART_HEALTH, PART_POSITION, Point, Position};
use tessera_core::save::list_saves;
use tessera_core::stats::{Attributes, PART_ATTRIBUTES};
use tessera_core::tiles::TileRegistry;
use tessera_core::vfs::{DirVfs, Vfs};
use tessera_core::world::{RenderTile, World};
use tessera_core::zone::Zone;
use tessera_render::atlas::Atlas;

const BASE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/base");
const MODS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/mods");

struct Harness {
    world: Arc<World>,
    broker: Arc<RwLock<EntityBroker>>,
    sim: Sim,
    tiles: TileRegistry,
    atlas: Atlas,
    save_dir: PathBuf,
}

impl Harness {
    fn new(tag: &str) -> Self {
        let sources = discover_sources(Path::new(MODS)).expect("discover mods");
        let registry = tessera_mods::ModRegistry::build(sources).expect("mod registry");
        let base_vfs = DirVfs::new(PathBuf::from(BASE));
        let overlay = Overlay::new(Box::new(base_vfs), &registry);

        let tiles = TileRegistry::load(&overlay).expect("load tiles");
        let mut chars = tiles.glyph_chars();
        chars.push('?');
        chars.extend(ui_chars());

        let broker: Arc<RwLock<EntityBroker>> = Arc::new(RwLock::new(EntityBroker::new()));
        let bridge = ScriptBridge::new(broker.clone());
        let mut world = World::new();
        world
            .register_component::<RenderTile>("Render")
            .expect("register Render");
        world
            .register_part::<Position>(PART_POSITION)
            .expect("register Position");
        world
            .register_part::<tessera_core::turns::ActorEnergy>(tessera_core::turns::PART_ENERGY)
            .expect("register ActorEnergy");
        world
            .register_part::<tessera_core::events::Health>(PART_HEALTH)
            .expect("register Health");
        for path in overlay.list("scripts").unwrap_or_default() {
            if path.ends_with(".luau") {
                let source = overlay.read_to_string(&path).expect("read script");
                bridge
                    .load(&path, &path, &source)
                    .unwrap_or_else(|e| panic!("loading script {path}: {e}"));
            }
        }
        bridge.sync_schemas(&mut world).expect("sync schemas");
        world.load(&overlay).expect("load blueprints");
        apply_mod_patches(&world, &registry).expect("apply patches");
        let world = Arc::new(world);
        bridge.set_world(world.clone());

        let player = {
            let mut b = broker.write().unwrap();
            spawn_at(&world, &mut b, "Player", 1, 1)
        };
        let world_state = {
            let mut b = broker.write().unwrap();
            b.spawn()
        };
        bridge.set_world_state_entity(world_state);
        let sim = Sim::from_shared(broker.clone(), Some(bridge.clone()), arena(), player, None);

        let save_dir =
            std::env::temp_dir().join(format!("tessera-ui-menus-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&save_dir);

        Harness {
            world,
            broker,
            sim,
            tiles,
            atlas: Atlas::build(&chars),
            save_dir,
        }
    }

    /// Run one console command and return its outcome, exactly as the UI does.
    fn run(&mut self, command: ConsoleCommand) -> ConsoleOutcome {
        let hooks = self.world.save_hooks();
        let ctx = ConsoleContext {
            world: &self.world,
            save_hooks: &hooks,
            save_dir: &self.save_dir,
        };
        console::execute(&mut self.sim, &ctx, command)
    }

    /// Run one console line (the console's own parse + execute path).
    fn run_line(&mut self, line: &str) -> ConsoleOutcome {
        let command = console::parse(line).unwrap_or_else(|e| panic!("parse {line:?}: {e}"));
        self.run(command)
    }

    /// The state machine's context, built from the same read seams the panels use.
    fn step_ctx(&self) -> StepCtx {
        let gear = dialog::gear_rows(&self.sim, &self.world);
        StepCtx {
            classes: dialog::class_ids(&self.world),
            races: dialog::race_options(&self.world),
            equipped: gear.equipped.iter().map(|r| r.slot.clone()).collect(),
            pack: gear.pack.iter().map(|r| r.item.clone()).collect(),
            saves: list_saves(&self.save_dir)
                .into_iter()
                .map(|entry| entry.name)
                .collect(),
            ..StepCtx::default()
        }
    }

    fn attributes(&self) -> Attributes {
        self.broker
            .read()
            .unwrap()
            .typed_part::<Attributes>(self.sim.player_entity(), &PartTypeId::new(PART_ATTRIBUTES))
            .cloned()
            .expect("the player carries attributes")
    }

    /// The world viewport cells the desktop build draws.
    fn world_cells(&self) -> Vec<(u32, u32, u32)> {
        let targets = self.sim.renderables();
        let cells = build_cells_at(self.sim.map(), &self.tiles, &self.atlas, &targets, (0, 0));
        cells
            .into_iter()
            .filter(|c| WORLD_RECT.contains(c.x, c.y))
            .map(|c| (c.x, c.y, c.glyph))
            .collect()
    }
}

fn spawn_at(world: &World, broker: &mut EntityBroker, bp: &str, x: i32, y: i32) -> Entity {
    let e = world.spawn_blueprint(bp, broker).expect("spawn blueprint");
    broker
        .insert_part(
            e,
            PART_POSITION,
            Box::new(Position::from_point(Point::new(x, y))),
        )
        .expect("set position");
    e
}

fn arena() -> Zone {
    let (w, h) = (24, 16);
    let mut cells = vec!["terrain.floor".to_string(); w * h];
    for y in 0..h {
        for x in 0..w {
            if x == 0 || y == 0 || x == w - 1 || y == h - 1 {
                cells[y * w + x] = "terrain.wall".to_string();
            }
        }
    }
    Zone::from_cells("arena", w, h, Point::new(1, 1), cells)
}

/// One step of the state machine, executed against the harness's real context.
fn advance(ui: &mut UiState, key: UiKey, h: &Harness) -> Vec<UiEffect> {
    let step = state::step(ui, key, &h.step_ctx());
    *ui = step.state;
    step.effects
}

/// The command(s) a run of keys produces, panicking on a non-command effect.
fn commands(ui: &mut UiState, keys: &[UiKey], h: &Harness) -> Vec<ConsoleCommand> {
    let mut out = Vec::new();
    for key in keys {
        for effect in advance(ui, *key, h) {
            match effect {
                UiEffect::Command(command) => out.push(command),
                other => panic!("expected a console command, got {other:?}"),
            }
        }
    }
    out
}

/// Nothing reaches the simulation while the title screen or a panel is open, and
/// Esc walks the state machine back out instead of quitting the game.
#[test]
fn menus_capture_input_and_esc_unwinds_the_state() {
    let h = Harness::new("capture");
    let turns = h.sim.player_turns_public();

    // The title screen swallows a movement key: no turn is spent.
    let mut ui = UiState::title();
    let effects = advance(&mut ui, UiKey::Move(0, 1), &h);
    assert!(effects.is_empty(), "the title screen submits nothing");
    assert_eq!(ui, UiState::Title { selection: 1 });
    assert_eq!(h.sim.player_turns_public(), turns, "no turn was spent");

    // Esc on the title screen is Quit, not a pause menu.
    let effects = advance(&mut ui, UiKey::Cancel, &h);
    assert_eq!(effects, vec![UiEffect::Quit]);

    // In play the same movement key does reach the sim...
    let mut play = UiState::Play;
    let effects = advance(&mut play, UiKey::Move(0, 1), &h);
    assert_eq!(
        effects,
        vec![UiEffect::Player(PlayerAction::Move { dx: 0, dy: 1 })]
    );
    // ...and Esc opens the pause menu instead of quitting.
    let effects = advance(&mut play, UiKey::Cancel, &h);
    assert!(effects.is_empty());
    assert_eq!(play, UiState::Pause { selection: 0 });

    // An inventory panel captures movement and Esc closes it back to play.
    let effects = advance(&mut play, UiKey::Cancel, &h);
    assert!(effects.is_empty());
    assert_eq!(play, UiState::Play);
    let effects = advance(&mut play, UiKey::OpenInventory, &h);
    assert!(effects.is_empty());
    assert!(matches!(play, UiState::Dialog(_)));
    let effects = advance(&mut play, UiKey::Move(0, 1), &h);
    assert!(effects.is_empty(), "arrows select rows, not the player");
    let effects = advance(&mut play, UiKey::Cancel, &h);
    assert!(effects.is_empty());
    assert_eq!(play, UiState::Play);
}

/// Selecting the pause menu's Quit row leaves the process through the same
/// effect the title screen's Quit/Esc emit, and spends no turn doing it.
#[test]
fn the_pause_menu_quit_row_emits_one_quit_and_no_turn() {
    let h = Harness::new("pause-quit");
    let turns = h.sim.player_turns_public();
    let mut ui = UiState::Pause { selection: 0 };

    // Walk the pause cursor down to its last row: the Quit item.
    for _ in 1..state::PAUSE_ITEMS.len() {
        let effects = advance(&mut ui, UiKey::Move(0, 1), &h);
        assert!(
            effects.is_empty(),
            "moving the pause cursor submits nothing"
        );
    }
    let UiState::Pause { selection } = ui else {
        panic!("the pause menu stays open while the cursor moves");
    };
    assert_eq!(selection, state::PAUSE_ITEMS.len() - 1);
    assert_eq!(state::PAUSE_ITEMS[selection], "Quit");

    let effects = advance(&mut ui, UiKey::Confirm, &h);
    assert_eq!(
        effects,
        vec![UiEffect::Quit],
        "the Quit row emits exactly one Quit effect"
    );
    assert_eq!(
        h.sim.player_turns_public(),
        turns,
        "quitting spends no turn"
    );

    // The panel only closes back to play on Esc — no hidden quit there.
    let mut pause = UiState::Pause { selection };
    let effects = advance(&mut pause, UiKey::Cancel, &h);
    assert!(effects.is_empty(), "Esc unwinds instead of quitting");
    assert_eq!(pause, UiState::Play);
}

/// The pause menu's Save item writes `quick.tess` through the console seam and
/// the continue list then offers it; temp/backup files are never listed.
#[test]
fn the_save_list_offers_written_saves_only() {
    let mut h = Harness::new("saves");
    assert!(list_saves(&h.save_dir).is_empty(), "no saves yet");

    let mut ui = UiState::Pause { selection: 0 };
    let produced = commands(&mut ui, &[UiKey::Move(0, 1), UiKey::Confirm], &h);
    assert_eq!(produced.len(), 1, "one save command");
    let outcome = h.run(produced[0].clone());
    assert!(matches!(outcome, ConsoleOutcome::Ok(_)), "{outcome:?}");

    let names: Vec<String> = list_saves(&h.save_dir)
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    assert_eq!(names, vec!["quick".to_string()]);

    // A crashed write leaves fragments behind; they are not saves.
    std::fs::write(h.save_dir.join("quick.tess.tmp.42"), b"x").expect("tmp");
    std::fs::write(h.save_dir.join("quick.tess.bak"), b"x").expect("bak");
    let names: Vec<String> = list_saves(&h.save_dir)
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    assert_eq!(names, vec!["quick".to_string()], "fragments are skipped");

    // And the panel's continue list shows exactly that row.
    let ctx = h.step_ctx();
    assert_eq!(ctx.saves, vec!["quick".to_string()]);
}

/// A UI equip is the console equip: the same command, the same output, the same
/// resulting gear and load line.
#[test]
fn a_ui_equip_matches_the_console_equip() {
    // Console path.
    let mut console_harness = Harness::new("equip-console");
    console_harness.run_line("give Item_Longsword");
    let console_out = console_harness.run_line("equip Item_Longsword");
    let console_gear = console_harness
        .sim
        .gear_line(&console_harness.world, console_harness.sim.player_entity());

    // UI path: open the inventory, select the pack row, confirm twice.
    let mut ui_harness = Harness::new("equip-ui");
    ui_harness.run_line("give Item_Longsword");
    let mut ui = UiState::Play;
    advance(&mut ui, UiKey::OpenInventory, &ui_harness);
    let produced = commands(&mut ui, &[UiKey::Confirm, UiKey::Confirm], &ui_harness);
    assert_eq!(produced.len(), 1, "one equip command");
    let ui_out = ui_harness.run(produced[0].clone());
    let ui_gear = ui_harness
        .sim
        .gear_line(&ui_harness.world, ui_harness.sim.player_entity());

    assert_eq!(
        format!("{console_out:?}"),
        format!("{ui_out:?}"),
        "same seam"
    );
    assert_eq!(console_gear, ui_gear, "same resulting gear line");
    assert!(
        ui_gear.unwrap_or_default().contains("Longsword"),
        "the item is worn"
    );
}

/// A UI unequip is the console unequip, in both directions.
#[test]
fn a_ui_unequip_matches_the_console_unequip() {
    let mut h = Harness::new("unequip");
    h.run_line("give Item_Longsword");
    h.run_line("equip Item_Longsword");

    let console_out = h.run_line("unequip main_hand");

    // Re-equip, then take it off from the panel with `r`.
    h.run_line("equip Item_Longsword");
    let mut ui = UiState::Play;
    advance(&mut ui, UiKey::OpenInventory, &h);
    let produced = commands(&mut ui, &[UiKey::Unequip], &h);
    assert_eq!(produced.len(), 1);
    let ui_out = h.run(produced[0].clone());
    assert_eq!(format!("{console_out:?}"), format!("{ui_out:?}"));
}

/// A UI creation is the console creation: byte-identical summary and the same
/// attributes on the replacement player.
#[test]
fn a_ui_creation_matches_the_console_creation() {
    let mut console_harness = Harness::new("create-console");
    let console_out = console_harness.run_line("create Knight Human might");
    let console_attrs = console_harness.attributes();

    let mut ui_harness = Harness::new("create-ui");
    // Title → New Game → creation screen.
    let mut ui = UiState::title();
    let new_game: Vec<UiEffect> = advance(&mut ui, UiKey::Confirm, &ui_harness);
    assert_eq!(
        new_game,
        vec![UiEffect::NewGame],
        "New Game rebuilds the sim"
    );
    // Class → race (the Human row) → attribute → create.
    let ctx = ui_harness.step_ctx();
    let knight_row = ctx
        .classes
        .iter()
        .position(|class| class == "Knight")
        .expect("the Knight class preset is shipped");
    let human_row = ctx
        .races
        .iter()
        .position(|race| race.name == "Human")
        .expect("the Human race preset is shipped");
    for _ in 0..knight_row {
        advance(&mut ui, UiKey::Move(0, 1), &ui_harness); // scroll to Knight
    }
    advance(&mut ui, UiKey::Confirm, &ui_harness); // class
    for _ in 0..human_row {
        advance(&mut ui, UiKey::Move(0, 1), &ui_harness); // scroll to Human
    }
    let produced = commands(
        &mut ui,
        &[UiKey::Confirm, UiKey::Digit(1), UiKey::Confirm],
        &ui_harness,
    );
    assert_eq!(produced.len(), 1, "one create command: {produced:?}");
    match &produced[0] {
        ConsoleCommand::Create {
            class,
            race,
            attribute,
        } => {
            assert_eq!(class, "Knight");
            assert_eq!(race.as_deref(), Some("Race_Human"));
            assert_eq!(attribute.as_deref(), Some("might"));
        }
        other => panic!("expected a create command, got {other:?}"),
    }
    let ui_out = ui_harness.run(produced[0].clone());
    let ui_attrs = ui_harness.attributes();

    assert_eq!(
        format!("{console_out:?}"),
        format!("{ui_out:?}"),
        "same seam"
    );
    assert_eq!(ui_attrs, console_attrs, "same attribute spread");
    assert_eq!(ui_attrs.might, 15, "the Human +1 landed on might");
    assert_eq!(ui, UiState::Play, "creation returns to play");
}

/// The panel shows the native equipment refusal verbatim: the two-handed rule is
/// `items::equip`'s, not a UI-side check.
#[test]
fn the_panel_surfaces_the_native_equipment_refusal() {
    let mut h = Harness::new("refusal");
    h.run_line("give Item_Greatsword");
    h.run_line("give Item_RoundShield");
    h.run_line("equip Item_Greatsword");

    // The native refusal, straight from the seam the panel calls.
    let native = h
        .sim
        .equip_console(&h.world, h.sim.player_entity(), "Item_RoundShield", None)
        .expect_err("a two-handed main hand leaves no off hand");

    // The UI path reaches the same refusal: row 0 is main_hand, row 1 the shield.
    let mut ui = UiState::Play;
    advance(&mut ui, UiKey::OpenInventory, &h);
    let produced = commands(
        &mut ui,
        &[UiKey::Move(0, 1), UiKey::Confirm, UiKey::Confirm],
        &h,
    );
    assert_eq!(produced.len(), 1);
    let outcome = h.run(produced[0].clone());
    let ConsoleOutcome::Err(shown) = outcome else {
        panic!("expected the refusal, got {outcome:?}");
    };
    assert!(
        shown.ends_with(&native),
        "the panel must show the native line verbatim: {shown:?} vs {native:?}"
    );
    // And the pack still owns the shield: nothing was mutated.
    assert!(
        h.sim
            .inventory_text(&h.world, h.sim.player_entity())
            .unwrap_or_default()
            .contains("Item_RoundShield")
    );
}

/// Save from the pause menu, then Continue: the same entities are drawn and the
/// same map cells are composed — visibility, not only stats.
#[test]
fn save_then_continue_restores_the_drawn_frame() {
    let mut h = Harness::new("round-trip");
    h.run_line("give Item_Longsword");
    for _ in 0..3 {
        h.sim.submit_action(PlayerAction::Wait).expect("wait");
    }
    let target = h.sim.player_entity();
    h.sim
        .equip_console(&h.world, target, "Item_Longsword", None)
        .expect("equip before saving");

    let renderables_before = h.sim.renderables();
    let cells_before = h.world_cells();
    let hp_before = h.sim.player_health();
    let pos_before = h.sim.position();
    assert!(!renderables_before.is_empty(), "something is drawn");
    assert!(
        renderables_before
            .iter()
            .any(|r| r.tile == "creature.player"),
        "the player's tile is drawn: {renderables_before:?}"
    );

    // Pause → Save (the fixed quick save).
    let mut ui = UiState::Pause { selection: 0 };
    let produced = commands(&mut ui, &[UiKey::Move(0, 1), UiKey::Confirm], &h);
    assert_eq!(produced.len(), 1);
    assert!(matches!(h.run(produced[0].clone()), ConsoleOutcome::Ok(_)));
    assert_eq!(ui, UiState::Play, "saving resumes play");

    // Pause → Continue → the quick save.
    let mut ui = UiState::Pause { selection: 0 };
    let produced = commands(
        &mut ui,
        &[
            UiKey::Move(0, 1),
            UiKey::Move(0, 1),
            UiKey::Confirm,
            UiKey::Confirm,
        ],
        &h,
    );
    assert_eq!(produced.len(), 1, "one load command: {produced:?}");
    let outcome = h.run(produced[0].clone());
    assert!(
        matches!(outcome, ConsoleOutcome::ReloadWorld),
        "the load replaces live state: {outcome:?}"
    );

    assert_eq!(
        h.sim.renderables(),
        renderables_before,
        "the same entities draw"
    );
    assert_eq!(h.world_cells(), cells_before, "the same map cells compose");
    assert_eq!(
        h.sim.player_health(),
        hp_before,
        "hp survives the round trip"
    );
    assert_eq!(h.sim.position(), pos_before, "position survives");
    let gear = h
        .sim
        .gear_line(&h.world, h.sim.player_entity())
        .unwrap_or_default();
    assert!(gear.contains("Longsword"), "gear survives: {gear}");
}

/// The dialog view is drawn from the state, so the title panel is what the
/// window shows before the game starts.
#[test]
fn the_drawn_panel_follows_the_state() {
    let h = Harness::new("panel-view");
    let data = dialog::data(&h.sim, &h.world, vec!["quick".to_string()], None);
    let title = dialog::view(&UiState::title(), &data).expect("a title panel");
    assert_eq!(title.title, "TESSERA");
    assert_eq!(title.lines[0].text, "New Game");
    assert!(dialog::view(&UiState::Play, &data).is_none());

    let mut ui = UiState::Play;
    advance(&mut ui, UiKey::OpenSheet, &h);
    let sheet = dialog::view(&ui, &data).expect("a character sheet");
    assert!(!sheet.lines.is_empty());
    assert!(
        sheet
            .lines
            .iter()
            .any(|line| line.text.contains("progression")),
        "the sheet carries the progression read: {:?}",
        sheet.lines
    );
}
