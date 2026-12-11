//! End-to-end tests for the ability bar's aim cursor, driven through the shipped
//! campaign content.
//!
//! The demo player's granted kit carries one ability of each targeting mode, so
//! these tests exercise the real chain: a bar digit opens a cursor, movement
//! keys steer it, `Enter` submits `PlayerAction::UseAbility { index, target,
//! at }`, `Sim::submit_action` turns that into a scheduled named use carrying
//! the aim cell, and the native effect runtime resolves it. The preview cells
//! are read back from the composed frame, so a preview that draws nothing fails
//! here even when the resolution logic is right.
//!
//! The cancellation cases are the free ones: an aim whose legal set is empty, a
//! slot past the granted list, and a spent charge pool all cancel without
//! charging a turn. Cooldown cancellation is covered where that behaviour lives
//! (the ability-layer tests), because the demo kit's three slots are all
//! charge-pool abilities.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use hecs::Entity;
use tessera::mods::{Overlay, apply_mod_patches, discover_sources};
use tessera::scripting::ScriptBridge;
use tessera::sim::{PlayerAction, Sim, build_cells_at};
use tessera::ui::layout::{SLOT_DETAIL_ROW, SLOT_ROW, SLOT_STATE_ROW, WORLD_RECT, dense};
use tessera::ui::shell;
use tessera::ui::snapshot::{self, BarEntry};
use tessera::ui::state::{self, StepCtx, UiEffect, UiKey, UiState};
use tessera::ui::targeting::{self, CURSOR_CHAR, FOOTPRINT_CHAR, TARGET_CHAR};
use tessera::ui::ui_chars;
use tessera_core::abilities::{AbilityResources, PART_ABILITY_RESOURCES};
use tessera_core::ecs::{EntityBroker, PartTypeId};
use tessera_core::effects::{Abilities, PART_ABILITIES};
use tessera_core::events::{Health, PART_HEALTH, PART_POSITION, Point, Position};
use tessera_core::kinds::AbilityTarget;
use tessera_core::tiles::TileRegistry;
use tessera_core::vfs::{DirVfs, Vfs};
use tessera_core::world::{RenderTile, World};
use tessera_core::zone::Zone;
use tessera_render::atlas::Atlas;

const BASE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/base");
const MODS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/mods");

const GOBLIN_HP: i32 = 20;

struct Harness {
    world: Arc<World>,
    broker: Arc<RwLock<EntityBroker>>,
    sim: Sim,
    tiles: TileRegistry,
    atlas: Atlas,
    goblin: Entity,
}

impl Harness {
    /// A 20x12 arena with a wall border, one interior pillar at `pillar` and the
    /// goblin standing at `goblin_at`. The player starts at (1, 1).
    fn new(pillar: Option<(i32, i32)>, goblin_at: (i32, i32)) -> Self {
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
            .register_part::<Health>(PART_HEALTH)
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

        let (player, goblin) = {
            let mut b = broker.write().unwrap();
            let player = spawn_at(&world, &mut b, "Player", 1, 1);
            let goblin = spawn_at(&world, &mut b, "Goblin", goblin_at.0, goblin_at.1);
            (player, goblin)
        };
        let world_state = {
            let mut b = broker.write().unwrap();
            b.spawn()
        };
        bridge.set_world_state_entity(world_state);
        let sim = Sim::from_shared(
            broker.clone(),
            Some(bridge.clone()),
            arena(pillar),
            player,
            // The goblin is deliberately NOT the scheduled enemy: these tests
            // drive one player action at a time and the reference enemy's own
            // scripted turns would advance the board under them.
            None,
        );

        Harness {
            world,
            broker,
            sim,
            tiles,
            atlas: Atlas::build(&chars),
            goblin,
        }
    }

    fn snapshot(&self) -> snapshot::UiSnapshot {
        snapshot::build(&self.sim, &self.world)
    }

    /// The state machine's context, built the way the window build builds it.
    fn step_ctx(&self, ui: &UiState) -> StepCtx {
        let snapshot = self.snapshot();
        let (x, y) = self.sim.position();
        let preview = match ui {
            UiState::Targeting(targeting) => self
                .sim
                .target_preview(targeting.mode, Some(targeting.cursor)),
            _ => Default::default(),
        };
        StepCtx {
            actor: Some(self.sim.player_entity()),
            origin: Some(Point::new(x, y)),
            bar: snapshot.bar(),
            preview,
            ..StepCtx::default()
        }
    }

    /// One key through the state machine; returns the new state and the effects.
    fn press(&self, ui: &mut UiState, key: UiKey) -> Vec<UiEffect> {
        let step = state::step(ui, key, &self.step_ctx(ui));
        *ui = step.state;
        step.effects
    }

    fn hp(&self, entity: Entity) -> i32 {
        self.broker
            .read()
            .unwrap()
            .typed_part::<Health>(entity, &PartTypeId::new(PART_HEALTH))
            .map(|h| h.hp)
            .expect("entity carries Health")
    }

    fn charges(&self, entity: Entity, ability: &str) -> i64 {
        self.broker
            .read()
            .unwrap()
            .typed_part::<AbilityResources>(entity, &PartTypeId::new(PART_ABILITY_RESOURCES))
            .and_then(|r| r.state(ability).map(|s| s.charges))
            .unwrap_or(0)
    }

    /// Replace the player's granted ability list, so a fixture can mix active,
    /// passive and reactive declarations in one declared order.
    fn grant(&self, abilities: &[&str]) {
        let mut b = self.broker.write().unwrap();
        b.insert_part(
            self.sim.player_entity(),
            PART_ABILITIES,
            Box::new(Abilities {
                list: abilities.iter().map(|id| id.to_string()).collect(),
            }),
        )
        .expect("grant abilities");
    }
}

/// A declared kit with two non-activatable declarations ahead of the active
/// ones: passive Swordsmanship, reactive Riposte, then Shield Bash, passive
/// Shield Training, Piercing Thrust and Sweeping Cut.
const MIXED_KIT: [&str; 6] = [
    "Ability_Swordsmanship",
    "Ability_Riposte",
    "Ability_ShieldBash",
    "Ability_ShieldTraining",
    "Ability_PiercingThrust",
    "Ability_SweepingCut",
];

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

fn arena(pillar: Option<(i32, i32)>) -> Zone {
    let (w, h) = (20, 12);
    let mut cells = vec!["terrain.floor".to_string(); w * h];
    for y in 0..h {
        for x in 0..w {
            let border = x == 0 || y == 0 || x == w - 1 || y == h - 1;
            if border || pillar == Some((x as i32, y as i32)) {
                cells[y * w + x] = "terrain.wall".to_string();
            }
        }
    }
    Zone::from_cells("targeting-arena", w, h, Point::new(1, 1), cells)
}

/// The one `PlayerAction` a press produced, if any.
fn submitted(effects: &[UiEffect]) -> Option<PlayerAction> {
    match effects {
        [UiEffect::Player(action)] => Some(*action),
        _ => None,
    }
}

#[test]
fn the_bar_shows_one_slot_per_targeting_mode_with_its_live_pool() {
    let h = Harness::new(None, (2, 2));
    let snapshot = h.snapshot();
    let slots: Vec<(&str, &str, &str)> = snapshot
        .abilities
        .iter()
        .map(|s| (s.name.as_str(), s.mode.as_str(), s.state.as_str()))
        .collect();
    assert_eq!(
        slots,
        vec![
            ("Shield Bash", "adjacent", "3/3 ch"),
            ("Piercing Thrust", "line 5", "2/2 ch"),
            ("Sweeping Cut", "area 1", "3/3 ch"),
        ]
    );
    assert!(snapshot.abilities.iter().all(|s| s.ready));
    // The declared modes reach the input layer as their native form.
    assert_eq!(
        snapshot
            .abilities
            .iter()
            .map(|s| s.target)
            .collect::<Vec<_>>(),
        vec![
            AbilityTarget::Adjacent,
            AbilityTarget::Line { range: 5 },
            AbilityTarget::Area { radius: 1 },
        ]
    );
}

#[test]
fn an_adjacent_slot_lists_the_legal_set_and_the_confirm_lands_the_use() {
    let mut h = Harness::new(None, (2, 2));
    let before = h.hp(h.goblin);
    let mut ui = UiState::Play;

    // Digit 1 opens the cursor on the player's own cell for the adjacent slot.
    assert!(
        h.press(&mut ui, UiKey::Digit(1)).is_empty(),
        "opening is free"
    );
    let UiState::Targeting(targeting) = &ui else {
        panic!("an adjacent slot opens the cursor");
    };
    assert_eq!(targeting.slot, 0);
    assert_eq!(targeting.cursor, Point::new(1, 1));
    let preview = h.sim.target_preview(targeting.mode, Some(targeting.cursor));
    assert_eq!(
        preview.targets().collect::<Vec<_>>(),
        vec![h.goblin],
        "the diagonal neighbour is the native legal set"
    );

    // Enter submits exactly the entity the native query listed.
    let action = submitted(&h.press(&mut ui, UiKey::Confirm)).expect("a submitted action");
    assert_eq!(
        action,
        PlayerAction::UseAbility {
            index: 0,
            target: h.goblin,
            at: None
        }
    );
    assert_eq!(ui, UiState::Play, "the confirm closes the cursor");

    let report = h.sim.submit_action(action).expect("turn resolves");
    assert!(report.charged, "a resolved use charges the turn");
    assert_eq!(h.charges(h.sim.player_entity(), "Ability_ShieldBash"), 2);
    assert!(h.hp(h.goblin) < before, "the bash landed");
    // The log names the slot and the outcome, so the bar's use is observable.
    let log = h.sim.log().join("\n");
    assert!(
        log.contains("EVENT UseAbility") && log.contains("slot=1") && log.contains("handled"),
        "log: {log}"
    );
}

#[test]
fn a_line_aim_previews_the_ray_truncated_by_a_wall() {
    let h = Harness::new(Some((5, 1)), (18, 10));
    let mut ui = UiState::Play;
    h.press(&mut ui, UiKey::Digit(2));
    let UiState::Targeting(opened) = &ui else {
        panic!("a line slot opens the cursor");
    };
    assert_eq!(opened.mode, AbilityTarget::Line { range: 5 });
    let mut targeting = *opened;

    // Walk the cursor east: the preview is the native ray, which stops before
    // the pillar at x = 5 and therefore never reaches the cells behind it.
    for _ in 0..3 {
        let _ = h.press(&mut ui, UiKey::Move(1, 0));
        let UiState::Targeting(next) = &ui else {
            panic!("the cursor stays open");
        };
        targeting = *next;
    }
    assert_eq!(targeting.cursor, Point::new(4, 1));
    let preview = h.sim.target_preview(targeting.mode, Some(targeting.cursor));
    assert_eq!(
        preview.cells,
        vec![Point::new(2, 1), Point::new(3, 1), Point::new(4, 1)],
        "the wall at (5,1) is never traversed"
    );
    assert!(preview.legal.is_empty(), "nothing stands on the ray");

    // A confirm with an empty legal set submits nothing and keeps the cursor.
    assert!(
        h.press(&mut ui, UiKey::Confirm).is_empty(),
        "no legal entity, no action"
    );
    assert!(matches!(ui, UiState::Targeting(_)));
}

#[test]
fn a_line_aim_carries_the_cell_through_submit_action_to_the_target() {
    let mut h = Harness::new(Some((9, 1)), (3, 1));
    let before = h.hp(h.goblin);
    let mut ui = UiState::Play;
    h.press(&mut ui, UiKey::Digit(2));
    // Aim past the body: the ray still stops on the goblin's cell, which is the
    // only legal target, and the aim cell rides along as submitted.
    h.press(&mut ui, UiKey::Move(1, 0));
    h.press(&mut ui, UiKey::Move(1, 0));
    let action = submitted(&h.press(&mut ui, UiKey::Confirm)).expect("a submitted action");
    let PlayerAction::UseAbility { index, target, at } = action else {
        panic!("the confirm submits an ability use");
    };
    assert_eq!((index, target, at), (1, h.goblin, Some(Point::new(3, 1))));

    let report = h.sim.submit_action(action).expect("turn resolves");
    assert!(report.charged);
    assert!(h.hp(h.goblin) < before, "the thrust landed on the ray");
    assert_eq!(
        h.charges(h.sim.player_entity(), "Ability_PiercingThrust"),
        1
    );
    let log = h.sim.log().join("\n");
    assert!(
        log.contains("slot=2") && log.contains("at=(3,1)"),
        "the aim cell is logged: {log}"
    );
}

#[test]
fn an_area_aim_previews_the_footprint_and_hits_every_legal_entity_in_it() {
    let mut h = Harness::new(Some((5, 3)), (6, 3));
    let before = h.hp(h.goblin);
    let mut ui = UiState::Play;
    h.press(&mut ui, UiKey::Digit(3));
    let UiState::Targeting(opened) = &ui else {
        panic!("an area slot opens the cursor");
    };
    let cursor = opened.cursor;
    assert_eq!(
        cursor,
        Point::new(1, 1),
        "the cursor opens under the player"
    );
    // Walk the aim cell onto the goblin's own cell.
    for _ in 0..5 {
        h.press(&mut ui, UiKey::Move(1, 0));
    }
    for _ in 0..2 {
        h.press(&mut ui, UiKey::Move(0, 1));
    }
    let UiState::Targeting(targeting) = &ui else {
        panic!("the cursor stays open");
    };
    assert_eq!(targeting.cursor, Point::new(6, 3));
    let preview = h.sim.target_preview(targeting.mode, Some(targeting.cursor));
    assert_eq!(preview.cells.len(), 9, "radius one is a 3x3 footprint");
    assert!(
        preview.cells.contains(&Point::new(5, 3)),
        "the footprint covers the pillar cell too: a wall does not block an area"
    );
    assert_eq!(
        preview.targets().collect::<Vec<_>>(),
        vec![h.goblin],
        "the goblin inside the footprint is the legal set"
    );

    let action = submitted(&h.press(&mut ui, UiKey::Confirm)).expect("a submitted action");
    let report = h.sim.submit_action(action).expect("turn resolves");
    assert!(report.charged);
    assert!(h.hp(h.goblin) < before, "the sweep landed");
    assert_eq!(h.charges(h.sim.player_entity(), "Ability_SweepingCut"), 2);
}

#[test]
fn an_empty_legal_aim_and_an_unknown_slot_both_cancel_without_a_turn() {
    let mut h = Harness::new(None, (2, 2));
    let turns = h.sim.player_turns_public();

    // A line aim into an empty stretch of floor has no legal entity: the native
    // gate cancels the use, so the turn is not charged.
    let empty_aim = h
        .sim
        .submit_action(PlayerAction::UseAbility {
            index: 1,
            target: h.goblin,
            at: Some(Point::new(18, 1)),
        })
        .expect("turn resolves");
    assert!(!empty_aim.charged, "an empty legal set cancels free");
    assert_eq!(
        h.charges(h.sim.player_entity(), "Ability_PiercingThrust"),
        2,
        "the pool is untouched by a cancelled use"
    );

    // A slot past the granted list is the same free cancellation.
    let unknown = h
        .sim
        .submit_action(PlayerAction::UseAbility {
            index: 9,
            target: h.goblin,
            at: None,
        })
        .expect("turn resolves");
    assert!(!unknown.charged, "an unknown slot cancels free");
    assert_eq!(h.sim.player_turns_public(), turns + 2);
    assert_eq!(h.hp(h.goblin), GOBLIN_HP, "nothing landed");
}

#[test]
fn a_spent_charge_pool_cancels_the_next_use_free() {
    let mut h = Harness::new(None, (3, 1));
    // Keep the target alive through both charges so the pool, not a death, is
    // what ends the sequence.
    {
        let mut b = h.broker.write().unwrap();
        b.insert_part(h.goblin, PART_HEALTH, Box::new(Health { hp: 500 }))
            .expect("raise hp");
    }
    let player = h.sim.player_entity();
    for _ in 0..2 {
        let report = h
            .sim
            .submit_action(PlayerAction::UseAbility {
                index: 1,
                target: h.goblin,
                at: Some(Point::new(3, 1)),
            })
            .expect("turn resolves");
        assert!(report.charged, "a pooled use charges the turn");
    }
    assert_eq!(h.charges(player, "Ability_PiercingThrust"), 0);
    let spent = h
        .sim
        .submit_action(PlayerAction::UseAbility {
            index: 1,
            target: h.goblin,
            at: Some(Point::new(3, 1)),
        })
        .expect("turn resolves");
    assert!(!spent.charged, "an empty pool cancels free");
}

#[test]
fn esc_leaves_the_cursor_without_submitting_or_spending_a_turn() {
    let h = Harness::new(None, (2, 2));
    let turns = h.sim.player_turns_public();
    let mut ui = UiState::Play;
    h.press(&mut ui, UiKey::Digit(2));
    h.press(&mut ui, UiKey::Move(1, 0));
    assert!(matches!(ui, UiState::Targeting(_)));
    assert!(
        h.press(&mut ui, UiKey::Cancel).is_empty(),
        "Esc submits nothing"
    );
    assert_eq!(ui, UiState::Play);
    assert_eq!(h.sim.player_turns_public(), turns, "no turn was spent");
    assert_eq!(h.hp(h.goblin), GOBLIN_HP);
}

#[test]
fn only_active_declarations_take_a_contiguous_bar_slot() {
    let h = Harness::new(None, (2, 2));
    h.grant(&MIXED_KIT);
    let snapshot = h.snapshot();
    let slots: Vec<(usize, usize, &str, &str)> = snapshot
        .abilities
        .iter()
        .map(|s| (s.slot, s.index, s.name.as_str(), s.mode.as_str()))
        .collect();
    assert_eq!(
        slots,
        vec![
            (0, 2, "Shield Bash", "adjacent"),
            (1, 4, "Piercing Thrust", "line 5"),
            (2, 5, "Sweeping Cut", "area 1"),
        ],
        "only the active declarations become slots, numbered contiguously"
    );
    assert_eq!(
        snapshot.bar(),
        vec![
            BarEntry {
                index: 2,
                target: AbilityTarget::Adjacent
            },
            BarEntry {
                index: 4,
                target: AbilityTarget::Line { range: 5 }
            },
            BarEntry {
                index: 5,
                target: AbilityTarget::Area { radius: 1 }
            },
        ],
        "the input layer sees the same filtered order"
    );

    // The drawn bar numbers the same slots the digits select: exactly 1..3.
    let targets = h.sim.renderables();
    let world = build_cells_at(h.sim.map(), &h.tiles, &h.atlas, &targets, (0, 0));
    let frame = shell::compose(&world, &snapshot, &h.atlas);
    let drawn: Vec<char> = {
        let mut row: Vec<(u32, char)> = frame
            .ui
            .iter()
            .filter(|c| c.y == dense(SLOT_ROW) && c.x >= dense(2))
            .filter_map(|c| h.atlas.char_of(c.glyph).map(|ch| (c.x, ch)))
            .filter(|(_, ch)| ch.is_ascii_digit())
            .collect();
        row.sort_by_key(|(x, _)| *x);
        row.into_iter().map(|(_, ch)| ch).collect()
    };
    assert_eq!(drawn, vec!['1', '2', '3'], "the bar draws 1..3, no more");
}

#[test]
fn a_displayed_digit_targets_the_matching_active_ability_after_filtering() {
    let mut h = Harness::new(None, (2, 2));
    h.grant(&MIXED_KIT);
    let turns = h.sim.player_turns_public();

    // Slot 1 is the third granted ability: the two declarations ahead of it are
    // passive and reactive, so they never reached the bar.
    let mut ui = UiState::Play;
    assert!(h.press(&mut ui, UiKey::Digit(1)).is_empty());
    let UiState::Targeting(targeting) = &ui else {
        panic!("slot 1 opens the cursor");
    };
    assert_eq!(targeting.slot, 2, "the use names the granted entry");
    assert_eq!(targeting.cursor, Point::new(1, 1));
    let preview = h.sim.target_preview(targeting.mode, Some(targeting.cursor));
    assert_eq!(preview.targets().collect::<Vec<_>>(), vec![h.goblin]);

    let before = h.hp(h.goblin);
    let action = submitted(&h.press(&mut ui, UiKey::Confirm)).expect("a submitted action");
    assert_eq!(
        action,
        PlayerAction::UseAbility {
            index: 2,
            target: h.goblin,
            at: None
        }
    );
    let report = h.sim.submit_action(action).expect("turn resolves");
    assert!(report.charged, "a displayed digit spends the turn");
    assert_eq!(h.charges(h.sim.player_entity(), "Ability_ShieldBash"), 2);
    assert!(h.hp(h.goblin) < before, "the bash landed");
    assert_eq!(
        h.sim.player_turns_public(),
        turns + 1,
        "exactly one turn, from the displayed slot"
    );

    // A digit past the filtered bar cannot name an excluded declaration.
    let turns = h.sim.player_turns_public();
    for digit in 4..=6 {
        let mut ui = UiState::Play;
        assert!(
            h.press(&mut ui, UiKey::Digit(digit)).is_empty(),
            "digit {digit} is past the last slot"
        );
        assert_eq!(ui, UiState::Play);
    }
    assert_eq!(h.sim.player_turns_public(), turns, "no turn was spent");
}

#[test]
fn an_owner_with_no_active_abilities_renders_safely_and_no_digit_selects() {
    let h = Harness::new(None, (2, 2));
    // Only a passive and a reactive declaration: the bar has no slots at all.
    h.grant(&["Ability_Swordsmanship", "Ability_Riposte"]);
    let snapshot = h.snapshot();
    assert!(snapshot.abilities.is_empty(), "no activatable ability");
    assert!(snapshot.bar().is_empty());

    let turns = h.sim.player_turns_public();
    for digit in 1..=3 {
        let mut ui = UiState::Play;
        assert!(h.press(&mut ui, UiKey::Digit(digit)).is_empty());
        assert_eq!(ui, UiState::Play, "no cursor, no use");
    }
    assert_eq!(h.sim.player_turns_public(), turns, "no turn was spent");

    // The empty bar still composes a full frame and draws no slot digits.
    let targets = h.sim.renderables();
    let world = build_cells_at(h.sim.map(), &h.tiles, &h.atlas, &targets, (0, 0));
    let frame = shell::compose(&world, &snapshot, &h.atlas);
    assert!(!frame.ui.is_empty());
    let digits = frame
        .ui
        .iter()
        .filter(|c| c.y == dense(SLOT_ROW) && c.x >= dense(2))
        .filter_map(|c| h.atlas.char_of(c.glyph))
        .filter(|ch| ch.is_ascii_digit())
        .count();
    assert_eq!(digits, 0, "an empty bar draws no slot digits");
}

#[test]
fn the_aim_preview_reaches_the_drawn_frame() {
    let h = Harness::new(None, (2, 2));
    let mut ui = UiState::Play;
    h.press(&mut ui, UiKey::Digit(3));
    for _ in 0..2 {
        h.press(&mut ui, UiKey::Move(1, 0));
    }
    let UiState::Targeting(targeting) = ui else {
        panic!("the cursor is open");
    };
    let preview = h.sim.target_preview(targeting.mode, Some(targeting.cursor));
    let overlay = targeting::preview_cells(&targeting, &preview, &h.atlas);

    let targets = h.sim.renderables();
    let world = build_cells_at(h.sim.map(), &h.tiles, &h.atlas, &targets, (0, 0));
    let frame = shell::compose_targeting(&world, &h.snapshot(), &overlay, &h.atlas);
    let glyph = |x: u32, y: u32| {
        frame
            .world
            .iter()
            .find(|c| (c.x, c.y) == (x, y))
            .map(|c| c.glyph)
            .expect("cell in the tile viewport")
    };
    // The cursor sits where the aim cell was walked to, the footprint covers the
    // cells around it, and the goblin's own cell is marked as the target.
    assert_eq!(glyph(3, 1), h.atlas.slot(CURSOR_CHAR));
    assert_eq!(glyph(2, 1), h.atlas.slot(FOOTPRINT_CHAR));
    assert_eq!(glyph(2, 2), h.atlas.slot(TARGET_CHAR));
    // A cell outside the preview keeps the terrain it had.
    assert_ne!(glyph(10, 8), h.atlas.slot(FOOTPRINT_CHAR));
    // Everything stays inside the world viewport.
    for cell in &overlay {
        assert!(
            WORLD_RECT.contains(cell.x, cell.y),
            "overlay left the viewport"
        );
    }
}

/// Read one accepted UI row back as text, resolved through the atlas, so a
/// drawn sentence can be asserted instead of only the snapshot that fed it.
/// The row is drawn at `dense(y)`; the whole UI row is read.
fn row_text(h: &Harness, frame: &shell::Frame, y: u32) -> String {
    frame
        .ui
        .iter()
        .filter(|c| c.y == dense(y))
        .filter_map(|c| h.atlas.char_of(c.glyph))
        .collect()
}

/// Stamp the pools a granted ability needs, the way the spawn grant seam does.
fn stamp_pools(h: &Harness, abilities: &[&str]) {
    let library = h.world.library();
    let lib = library.read().unwrap_or_else(|p| p.into_inner());
    let mut broker = h.broker.write().unwrap_or_else(|p| p.into_inner());
    for id in abilities {
        tessera_core::effects::grant_ability_resources(
            &mut broker,
            &lib,
            h.sim.player_entity(),
            id,
        )
        .unwrap_or_else(|e| panic!("granting a pool for {id}: {e}"));
    }
}

#[test]
fn a_live_cooldown_reads_in_player_turns_and_clears_back_to_ready() {
    let mut h = Harness::new(None, (2, 2));
    let kit = ["Ability_ShieldBash", "Ability_RaiseShield"];
    h.grant(&kit);
    stamp_pools(&h, &kit);

    // Raise Shield is the cooldown-only ability of the shipped knight kit.
    let snapshot = h.snapshot();
    let shield = snapshot
        .abilities
        .iter()
        .find(|s| s.id == "Ability_RaiseShield")
        .expect("the bar carries Raise Shield")
        .clone();
    assert_eq!(shield.state, "ready", "a fresh pool is available");
    assert_eq!(shield.cooldown_turns, 0);
    assert!(shield.ready);

    // Use it through the native path, so the cooldown the readout reports is
    // the one the simulation actually committed.
    h.sim
        .submit_action(PlayerAction::UseAbility {
            index: shield.index as u16,
            target: h.sim.player_entity(),
            at: None,
        })
        .expect("raise shield");

    let snapshot = h.snapshot();
    let speed = snapshot.player.derived("speed");
    let expected_turns = snapshot::cooldown_player_turns(1_500, speed);
    let shield = snapshot
        .abilities
        .iter()
        .find(|s| s.id == "Ability_RaiseShield")
        .expect("the bar carries Raise Shield")
        .clone();
    assert!(expected_turns > 1, "1500 gt is more than one knight turn");
    assert_eq!(
        shield.cooldown_turns, expected_turns,
        "the readout is the declared cooldown in the player's own turns"
    );
    assert!(!shield.ready, "a live cooldown is not ready");
    assert_eq!(
        shield.state,
        format!("available again in {expected_turns} player turns"),
        "the readout is the player-facing sentence, not a clock value"
    );
    for banned in ["GT", "cd ", "gt"] {
        assert!(
            !shield.state.contains(banned),
            "the cooldown readout leaked {banned:?}: {:?}",
            shield.state
        );
    }

    // The drawn frame carries the sentence on the detail row and the short
    // count in the slot itself.
    let targets = h.sim.renderables();
    let world = build_cells_at(h.sim.map(), &h.tiles, &h.atlas, &targets, (0, 0));
    let frame = shell::compose(&world, &snapshot, &h.atlas);
    let detail = row_text(&h, &frame, SLOT_DETAIL_ROW);
    assert!(
        detail.contains(&format!("Raise Shield: {}", shield.state)),
        "the detail row is missing the cooldown sentence: {detail:?}"
    );
    let states = row_text(&h, &frame, SLOT_STATE_ROW);
    assert!(
        states.contains(&format!("{expected_turns} turns")),
        "the slot is missing the cooldown count: {states:?}"
    );

    // Each player action shortens the wait, and the slot flips back to ready
    // on its own: nothing clears the cooldown but elapsed game time.
    let mut previous = expected_turns;
    let mut turns_taken = 0;
    loop {
        h.sim.submit_action(PlayerAction::Wait).expect("wait");
        turns_taken += 1;
        let snapshot = h.snapshot();
        let shield = snapshot
            .abilities
            .iter()
            .find(|s| s.id == "Ability_RaiseShield")
            .expect("the bar carries Raise Shield")
            .clone();
        assert!(
            shield.cooldown_turns <= previous,
            "the count never grows back: {} then {}",
            previous,
            shield.cooldown_turns
        );
        previous = shield.cooldown_turns;
        if shield.ready {
            assert_eq!(shield.cooldown_turns, 0);
            assert_eq!(shield.state, "ready", "an available ability says so");
            break;
        }
        assert!(
            turns_taken < 40,
            "the cooldown never cleared after {turns_taken} player turns"
        );
    }
    assert!(
        turns_taken <= expected_turns + 1,
        "the readout promised {expected_turns} turns but took {turns_taken}"
    );

    // A charge pool keeps its charge count while the same bar is on screen.
    let snapshot = h.snapshot();
    let bash = snapshot
        .abilities
        .iter()
        .find(|s| s.id == "Ability_ShieldBash")
        .expect("the bar carries Shield Bash")
        .clone();
    assert_eq!(
        bash.state, "3/3 ch",
        "a pool reads its charges, not a clock"
    );
    assert_eq!(bash.cooldown_turns, 0);
}
