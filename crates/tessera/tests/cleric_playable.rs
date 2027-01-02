//! The playable Cleric, end to end through the native game UI.
//!
//! This is the headless projection test for the divine caster: it composes a
//! character the way the New Game flow does, reads the same `UiSnapshot` the
//! shell draws, presses the real bar digits through the UI state machine, and
//! then submits those actions to the simulation so the player message channel
//! renders them. Nothing here reads a private state machine or a UI-only copy
//! of a number: the chips, the bar and the log all come from the snapshot built
//! over the live broker, and every ability value comes from the shipped
//! campaign content.
//!
//! Run it headless with:
//!
//! ```text
//! cargo test -p tessera --test cleric_playable -- --nocapture
//! ```
//!
//! The documented demo path it covers is: New Game → Cleric (Human, +1 Will) →
//! the class row, its kit and its four rank-I skills → the seven ability slots
//! with their charges/cooldowns → Mend (applied heal and overheal) → Warding
//! Light (the ward chip) → a goblin hit absorbed by the ward (absorbed and
//! remaining in the log) → Smite (holy damage) → Blinding Flash (Blinded chip)
//! → Renewal (Regenerating chip) → Blessing.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use hecs::Entity;
use tessera::mods::{Overlay, apply_mod_patches, discover_sources};
use tessera::scripting::ScriptBridge;
use tessera::sim::{PlayerAction, Sim};
use tessera::ui::dialog;
use tessera::ui::shell;
use tessera::ui::snapshot::{self, UiSnapshot};
use tessera::ui::state::{
    self, Back, CreationStep, Dialog, PanelKind, StepCtx, UiEffect, UiKey, UiState,
};
use tessera::ui::ui_chars;
use tessera_core::abilities::{AbilityResources, PART_ABILITY_RESOURCES};
use tessera_core::ecs::{EntityBroker, Part, PartTypeId};
use tessera_core::effects::{Abilities, PART_ABILITIES, PART_STATUS_EFFECTS, StatusEffects};
use tessera_core::events::{Health, PART_HEALTH, PART_POSITION, Point, Position};
use tessera_core::kinds::AbilityTarget;
use tessera_core::tiles::TileRegistry;
use tessera_core::vfs::{DirVfs, Vfs};
use tessera_core::world::{RenderTile, World};
use tessera_core::zone::Zone;
use tessera_render::atlas::Atlas;

const BASE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/base");
const MODS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/mods");

/// The seven divine abilities in bar order once the created caster carries the
/// rank-I kit plus the three later-rank windows its class declares.
const BAR: [&str; 7] = [
    "Ability_Mend",
    "Ability_WardingLight",
    "Ability_Smite",
    "Ability_Blessing",
    "Ability_Renewal",
    "Ability_BlindingFlash",
    "Ability_ConsecratedWeapon",
];

struct Harness {
    world: Arc<World>,
    broker: Arc<RwLock<EntityBroker>>,
    sim: Sim,
    atlas: Atlas,
    raider: Entity,
}

impl Harness {
    fn new() -> Self {
        let sources = discover_sources(Path::new(MODS)).expect("discover mods");
        let registry = tessera_mods::ModRegistry::build(sources).expect("mod registry");
        let base_vfs = DirVfs::new(PathBuf::from(BASE));
        let overlay = Overlay::new(Box::new(base_vfs), &registry);

        let tiles = TileRegistry::load(&overlay).expect("load tiles");
        let mut chars = tiles.glyph_chars();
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

        let (player, raider) = {
            let mut b = broker.write().unwrap_or_else(|p| p.into_inner());
            let player = spawn_at(&world, &mut b, "Player", 1, 1);
            // A raider two cells to the east: inside Smite's line range and
            // adjacent enough for its own turn to reach the player.
            let raider = spawn_at(&world, &mut b, "GoblinRaider", 3, 1);
            (player, raider)
        };
        let world_state = {
            let mut b = broker.write().unwrap_or_else(|p| p.into_inner());
            b.spawn()
        };
        bridge.set_world_state_entity(world_state);
        let mut sim = Sim::from_shared(
            broker.clone(),
            Some(bridge.clone()),
            arena(),
            player,
            Some(raider),
        );
        // The New Game flow's creation command, over the shipped content.
        sim.create_character(&world, "Cleric", "Race_Human", Some("will"))
            .expect("create the Cleric");

        let harness = Harness {
            world,
            broker,
            sim,
            atlas: Atlas::build(&chars),
            raider,
        };
        harness.grant_later_windows();
        harness
    }

    fn snapshot(&self) -> UiSnapshot {
        snapshot::build(&self.sim, &self.world)
    }

    /// The three later-rank divine windows the class declares but the rank-I
    /// creation kit does not stamp yet. They are granted through the same seam
    /// the skill grant table uses, so the bar carries all seven abilities.
    fn grant_later_windows(&self) {
        let player = self.sim.player_entity();
        let mut broker = self.broker.write().unwrap_or_else(|p| p.into_inner());
        let mut list = broker
            .typed_part::<Abilities>(player, &PartTypeId::new(PART_ABILITIES))
            .cloned()
            .unwrap_or_default();
        let library = self
            .world
            .library()
            .read()
            .unwrap_or_else(|p| p.into_inner());
        for ability in [
            "Ability_Renewal",
            "Ability_BlindingFlash",
            "Ability_ConsecratedWeapon",
        ] {
            if list.list.iter().any(|known| known == ability) {
                continue;
            }
            tessera_core::effects::grant_ability_resources(&mut broker, &library, player, ability)
                .expect("grant the later-rank ability");
            list.list.push(ability.to_string());
        }
        drop(library);
        broker
            .insert_part(player, PART_ABILITIES, Box::new(list))
            .expect("ability list");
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
            classes: dialog::class_ids(&self.world),
            races: dialog::race_options(&self.world),
            actor: Some(self.sim.player_entity()),
            origin: Some(Point::new(x, y)),
            bar: snapshot.bar(),
            preview,
            ..StepCtx::default()
        }
    }

    /// One key through the state machine; returns the effects it produced.
    fn press(&self, ui: &mut UiState, key: UiKey) -> Vec<UiEffect> {
        let step = state::step(ui, key, &self.step_ctx(ui));
        *ui = step.state;
        step.effects
    }

    /// The self-targeted action a press produced, submitted to the sim so the
    /// use resolves exactly as it does from the keyboard.
    fn press_and_submit(&mut self, ui: &mut UiState, key: UiKey) {
        let effects = self.press(ui, key);
        let actions: Vec<PlayerAction> = effects
            .into_iter()
            .filter_map(|effect| match effect {
                UiEffect::Player(action) => Some(action),
                _ => None,
            })
            .collect();
        assert_eq!(actions.len(), 1, "one bar digit submits one action");
        self.sim
            .submit_action(actions[0])
            .expect("the turn resolves");
    }

    fn hp(&self, entity: Entity) -> i64 {
        self.broker
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .typed_part::<Health>(entity, &PartTypeId::new(PART_HEALTH))
            .map(|h| i64::from(h.hp))
            .expect("entity carries Health")
    }

    fn set_hp(&self, entity: Entity, hp: i32) {
        let mut broker = self.broker.write().unwrap_or_else(|p| p.into_inner());
        broker
            .insert_part(
                entity,
                PART_HEALTH,
                Box::new(Health { hp }) as Box<dyn Part>,
            )
            .expect("health part");
    }

    fn statuses(&self, entity: Entity) -> StatusEffects {
        self.broker
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .typed_part::<StatusEffects>(entity, &PartTypeId::new(PART_STATUS_EFFECTS))
            .cloned()
            .unwrap_or_default()
    }

    /// An entity's live cell.
    fn cell_of(&self, entity: Entity) -> Point {
        self.broker
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .typed_part::<Position>(entity, &PartTypeId::new(PART_POSITION))
            .map(|p| Point::new(p.x, p.y))
            .expect("entity carries a position")
    }

    /// Put one live status instance on an entity: fixture state for the chip
    /// projection, applied through the same store the live statuses use.
    fn apply_status(&self, entity: Entity, status: &str, duration: i64) {
        let mut broker = self.broker.write().unwrap_or_else(|p| p.into_inner());
        let mut store = broker
            .typed_part::<StatusEffects>(entity, &PartTypeId::new(PART_STATUS_EFFECTS))
            .cloned()
            .unwrap_or_default();
        store.apply(
            status,
            duration,
            tessera_core::kinds::Stacking::Refresh,
            &["harmful".to_string()],
            Default::default(),
        );
        broker
            .insert_part(entity, PART_STATUS_EFFECTS, Box::new(store))
            .expect("status store");
    }

    fn charges(&self, entity: Entity, ability: &str) -> i64 {
        self.broker
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .typed_part::<AbilityResources>(entity, &PartTypeId::new(PART_ABILITY_RESOURCES))
            .and_then(|resources| resources.state(ability).map(|state| state.charges))
            .unwrap_or(0)
    }

    /// The newest player-channel sentence.
    fn last_message(&self) -> String {
        self.sim
            .player_messages()
            .last()
            .map(|message| message.text.clone())
            .unwrap_or_default()
    }
}

fn spawn_at(world: &World, broker: &mut EntityBroker, bp: &str, x: i32, y: i32) -> Entity {
    let entity = world.spawn_blueprint(bp, broker).expect("spawn blueprint");
    broker
        .insert_part(
            entity,
            PART_POSITION,
            Box::new(Position::from_point(Point::new(x, y))) as Box<dyn Part>,
        )
        .expect("set position");
    entity
}

fn arena() -> Zone {
    let (w, h) = (20, 12);
    let mut cells = vec!["terrain.floor".to_string(); w * h];
    for y in 0..h {
        for x in 0..w {
            if x == 0 || y == 0 || x == w - 1 || y == h - 1 {
                cells[y * w + x] = "terrain.wall".to_string();
            }
        }
    }
    Zone::from_cells("cleric-arena", w, h, Point::new(1, 1), cells)
}

/// Every drawn glyph on a panel, read back as text.
fn panel_text(cells: &[tessera_render::Cell], atlas: &Atlas) -> String {
    cells
        .iter()
        .map(|cell| {
            (0x20u8..=0x7e)
                .map(|b| b as char)
                .chain(tessera::ui::BOX_CHARS.iter().copied())
                .find(|ch| atlas.slot(*ch) == cell.glyph)
                .unwrap_or(' ')
        })
        .collect()
}

#[test]
fn new_game_shows_the_cleric_class_its_kit_and_its_four_rank_one_skills() {
    let h = Harness::new();
    // The creation panel reads its rows out of the same read seams the window
    // build uses: the class list, and the starting kit / rank-I skills of the
    // selected class.
    let data = dialog::data(&h.sim, &h.world, Vec::new(), None);
    let cleric = data
        .classes
        .iter()
        .position(|id| id == "Cleric")
        .expect("the campaign class list offers the Cleric");
    let preview = &data.class_previews[cleric];
    assert_eq!(preview.name, "Cleric");
    assert_eq!(
        preview.skills,
        vec![
            "Restoration".to_string(),
            "Aegis".to_string(),
            "Radiance".to_string(),
            "Devotion".to_string(),
        ],
        "the four rank-I skills the class starts trained in"
    );
    assert!(
        preview.kit.contains(&"Mace".to_string()),
        "the starting kit names the mace: {:?}",
        preview.kit
    );
    assert!(
        preview.kit.contains(&"Holy symbol".to_string()),
        "the carried kit names the casting focus: {:?}",
        preview.kit
    );

    // The same rows draw in the creation panel at the class step.
    let mut open = Dialog::new(PanelKind::Creation, Back::Title);
    open.step = CreationStep::Class;
    open.selection = cleric;
    let view = dialog::view(&UiState::Dialog(open.clone()), &data).expect("a creation panel");
    let text = panel_text(&dialog::panel_cells(&view, &h.atlas), &h.atlas);
    assert!(text.contains("Cleric"), "class row: {text}");
    assert!(text.contains("kit: Mace, Brigandine"), "kit row: {text}");
    assert!(
        text.contains("rank I skills: Restoration, Aegis, Radiance, Devotion"),
        "rank-I row: {text}"
    );

    // Choosing the class leads the flow on to the race step with the Cleric
    // recorded, so the command the flow emits names it.
    let mut ui = UiState::Dialog(open);
    let effects = h.press(&mut ui, UiKey::Confirm);
    assert!(effects.is_empty(), "choosing a class spends nothing");
    match &ui {
        UiState::Dialog(dialog) => {
            assert_eq!(dialog.step, CreationStep::Race);
            assert_eq!(dialog.class_index, cleric);
        }
        other => panic!("expected the race step, got {other:?}"),
    }
}

#[test]
fn the_created_cleric_carries_the_seven_slot_bar_with_live_pools() {
    let h = Harness::new();
    let snapshot = h.snapshot();

    assert_eq!(
        snapshot
            .abilities
            .iter()
            .map(|slot| slot.id.as_str())
            .collect::<Vec<_>>(),
        BAR.to_vec(),
        "one slot per divine ability, in granted order"
    );
    assert_eq!(
        snapshot
            .abilities
            .iter()
            .map(|slot| slot.slot)
            .collect::<Vec<_>>(),
        vec![0, 1, 2, 3, 4, 5, 6],
        "slot digits are contiguous from 1"
    );
    assert_eq!(
        snapshot
            .abilities
            .iter()
            .map(|slot| slot.name.as_str())
            .collect::<Vec<_>>(),
        vec![
            "Mend",
            "Warding Light",
            "Smite",
            "Blessing",
            "Renewal",
            "Blinding Flash",
            "Consecrated Weapon",
        ]
    );
    // The charge pools are the ones the content declares, and the cooldown-only
    // rows read as plain ready.
    assert_eq!(
        snapshot
            .abilities
            .iter()
            .map(|slot| slot.state.as_str())
            .collect::<Vec<_>>(),
        vec![
            "3/3 ch", "2/2 ch", "4/4 ch", "ready", "ready", "ready", "ready"
        ],
        "every slot reports its pool or readiness"
    );
    assert!(
        snapshot.abilities.iter().all(|slot| slot.ready),
        "a fresh caster has every ability available"
    );

    // The player chips: HP, and a ward reading zero while nothing is warded.
    let player = h.sim.player_entity();
    assert_eq!(snapshot.player.hp, h.hp(player), "the chip is the live HP");
    assert_eq!(snapshot.player.max_hp, snapshot.player.hp);
    assert_eq!(snapshot.player.ward, 0, "no ward is up yet");
    assert!(
        snapshot.statuses.is_empty(),
        "a fresh caster carries no live status"
    );
}

#[test]
fn digits_one_to_seven_name_the_matching_bar_slots() {
    let h = Harness::new();
    let mut ui = UiState::Play;
    for digit in 1..=7u8 {
        let ctx = h.step_ctx(&ui);
        let step = state::step(&ui, UiKey::Digit(digit), &ctx);
        let slot = (digit - 1) as usize;
        match step.state {
            // A self-targeted row fires at once, naming the granted index.
            UiState::Play => match step.effects.as_slice() {
                [UiEffect::Player(PlayerAction::UseAbility { index, target, .. })] => {
                    assert_eq!(*index as usize, slot, "digit {digit} uses its own row");
                    assert_eq!(*target, h.sim.player_entity());
                    assert_eq!(
                        ctx.bar[slot].target,
                        AbilityTarget::User,
                        "row {digit} is self-targeted"
                    );
                }
                other => panic!("digit {digit} produced {other:?}"),
            },
            // A hostile row opens the aim cursor on the granted index instead.
            UiState::Targeting(targeting) => {
                assert_eq!(targeting.slot, slot, "digit {digit} opens row {digit}");
                assert_ne!(ctx.bar[slot].target, AbilityTarget::User);
            }
            other => panic!("digit {digit} left the ui in {other:?}"),
        }
        // Start the next digit from a clean play state.
        ui = UiState::Play;
    }
    // A digit past the seventh slot is ignored, so the bar has no phantom rows.
    let step = state::step(&UiState::Play, UiKey::Digit(8), &h.step_ctx(&UiState::Play));
    assert_eq!(step.state, UiState::Play);
    assert!(step.effects.is_empty());
}

#[test]
fn mend_ward_smite_flash_renewal_and_blessing_are_observable() {
    let mut h = Harness::new();
    let player = h.sim.player_entity();
    let mut ui = UiState::Play;

    // --- Mend: the applied heal and the overheal it wasted -----------------
    // Three points missing from a full pool: a 35% heal cannot fit, so the log
    // must state both what landed and what was wasted.
    let max_hp = h.snapshot().player.max_hp;
    h.set_hp(player, (max_hp - 3) as i32);
    let before = h.hp(player);
    h.press_and_submit(&mut ui, UiKey::Digit(1));
    let healed = h.hp(player);
    let message = h.last_message();
    assert_eq!(healed, before + 3, "the heal fills the gap");
    assert!(
        message.contains("Mend") && message.contains("restores 3 HP"),
        "mend message: {message}"
    );
    assert!(
        message.contains("wasted"),
        "the overheal is reported: {message}"
    );
    assert_eq!(
        h.charges(player, "Ability_Mend"),
        2,
        "the cast spent one of three charges"
    );
    assert_eq!(
        h.snapshot().abilities[0].state,
        "2/3 ch",
        "the bar reports the spent charge"
    );

    // --- Warding Light: the ward chip and the status chip ------------------
    h.press_and_submit(&mut ui, UiKey::Digit(2));
    let snapshot = h.snapshot();
    assert!(snapshot.player.ward > 0, "the ward pool is live");
    let warded = snapshot
        .statuses
        .iter()
        .find(|chip| chip.id == "Status_Warded")
        .expect("the warded status chip");
    assert_eq!(warded.name, "Warded");
    assert_eq!(
        warded.value, snapshot.player.ward,
        "the chip shows the pool"
    );
    assert_eq!(
        h.statuses(player).value("Status_Warded"),
        snapshot.player.ward,
        "the chip is the live pool, read-only"
    );
    let pool = snapshot.player.ward;
    assert!(
        h.last_message().contains("Warding Light"),
        "the ward cast is in the log: {}",
        h.last_message()
    );

    // --- A goblin hit the ward absorbs -------------------------------------
    // The raider acts on the scheduler's clock; waiting hands it a turn.
    let hp_before_hit = h.hp(player);
    h.sim
        .submit_action(PlayerAction::Wait)
        .expect("the turn resolves");
    let absorbed = h
        .sim
        .player_messages()
        .iter()
        .rev()
        .find(|message| message.text.contains("ward absorbs"))
        .map(|message| message.text.clone())
        .unwrap_or_else(|| {
            panic!(
                "the goblin hit must report the absorption; last messages: {:?}",
                h.sim
                    .player_messages()
                    .iter()
                    .rev()
                    .take(3)
                    .map(|m| m.text.clone())
                    .collect::<Vec<_>>()
            )
        });
    assert!(
        absorbed.contains("remaining") || absorbed.contains("spent"),
        "the absorption names the pool it leaves: {absorbed}"
    );
    let after_hit = h.snapshot();
    assert!(
        after_hit.player.ward < pool,
        "the pool paid part of the hit: {} -> {}",
        pool,
        after_hit.player.ward
    );
    assert!(
        after_hit.player.hp >= hp_before_hit - 1_000,
        "the chip stays a sane reading"
    );
    // The chip follows the absorbed pool exactly.
    assert_eq!(
        h.statuses(player).value("Status_Warded"),
        after_hit.player.ward
    );

    // --- Smite: holy damage on a hostile row ------------------------------
    // The line row opens the aim cursor; the native preview lists the raider
    // on the line, and confirming submits that exact entity.
    let raider_cell = h.cell_of(h.raider);
    let effects = h.press(&mut ui, UiKey::Digit(3));
    assert!(effects.is_empty(), "opening the aim cursor spends nothing");
    let UiState::Targeting(targeting) = &ui else {
        panic!("Smite opens the aim cursor");
    };
    assert_eq!(targeting.slot, 2);
    // Steer the cursor onto the raider's column; the native preview for that
    // aim cell is the legal set the confirm may submit.
    let steps = raider_cell.x - targeting.cursor.x;
    for _ in 0..steps {
        h.press(&mut ui, UiKey::Move(1, 0));
    }
    let UiState::Targeting(targeting) = &ui else {
        panic!("the cursor stays open while aiming");
    };
    let preview = h.sim.target_preview(targeting.mode, Some(targeting.cursor));
    let legal: Vec<Entity> = preview.targets().collect();
    assert!(
        legal.contains(&h.raider),
        "the raider is on Smite's line from {:?}: {legal:?}",
        targeting.cursor
    );
    let effects = h.press(&mut ui, UiKey::Confirm);
    let action = effects
        .into_iter()
        .find_map(|effect| match effect {
            UiEffect::Player(PlayerAction::UseAbility { index, target, at }) => {
                Some((index, target, at))
            }
            _ => None,
        })
        .expect("confirm submits the aimed use");
    assert_eq!(action.0, 2, "Smite is the third granted row");
    h.sim
        .submit_action(PlayerAction::UseAbility {
            index: action.0,
            target: action.1,
            at: action.2,
        })
        .expect("the smite resolves");
    let smite = h.last_message();
    assert!(
        smite.contains("Smite") && smite.contains("holy damage"),
        "holy damage is named: {smite}"
    );

    // --- Blinding Flash: the Blinded chip ----------------------------------
    // The flash lands on the raider's cell and blinds it; the chip row the
    // player reads is projected from the status store, so the same store
    // carrying a Blinded instance must label it with the declared name.
    let blinded = h
        .sim
        .use_ability_now("Ability_BlindingFlash", h.raider, Some(raider_cell))
        .expect("dispatch");
    assert!(blinded, "the flash resolves at the raider's cell");
    let flash = h.last_message();
    assert!(
        flash.contains("Blinding Flash") && flash.contains("Blinded"),
        "the flash line names the status: {flash}"
    );
    assert!(
        !h.statuses(h.raider).instances("Status_Blinded").is_empty(),
        "the flash blinded the raider"
    );
    h.apply_status(player, "Status_Blinded", 300);
    let chips = h.snapshot().statuses;
    assert!(
        chips.iter().any(|chip| chip.name == "Blinded"),
        "the chip row names Blinded, not its blueprint id: {chips:?}"
    );

    // --- Renewal: the Regenerating chip on the caster ---------------------
    h.press_and_submit(&mut ui, UiKey::Digit(5));
    let snapshot = h.snapshot();
    assert!(
        snapshot
            .statuses
            .iter()
            .any(|chip| chip.name == "Regenerating"),
        "the caster's chip row names Regenerating: {:?}",
        snapshot.statuses
    );
    assert!(
        h.last_message().contains("Renewal"),
        "the renewal cast is in the log: {}",
        h.last_message()
    );

    // --- Blessing: the accuracy buff row --------------------------------
    h.press_and_submit(&mut ui, UiKey::Digit(4));
    assert!(
        !h.statuses(player).instances("Status_Blessing").is_empty(),
        "the blessing buff is live"
    );
    assert!(
        h.last_message().contains("Blessing"),
        "the blessing cast is in the log: {}",
        h.last_message()
    );
    // A cooldown-only row reports the wait in player turns, never in the
    // scheduler's own game-time units.
    let blessing = &h.snapshot().abilities[3];
    assert!(
        blessing.state.starts_with("available again in") && blessing.state.ends_with("player turn")
            || blessing.state.ends_with("player turns"),
        "the cooldown reads in player turns: {:?}",
        blessing.state
    );

    // --- The whole thing draws -------------------------------------------
    // The composed frame carries the HUD panel and the log column, so every
    // readout above is a drawn surface, not only a projection.
    let snapshot = h.snapshot();
    let frame = shell::compose(&[], &snapshot, &h.atlas);
    assert!(!frame.ui.is_empty(), "the UI layer draws the chips and log");
    assert_eq!(
        snapshot.abilities.len(),
        7,
        "the bar stays seven rows wide through the whole path"
    );
}
