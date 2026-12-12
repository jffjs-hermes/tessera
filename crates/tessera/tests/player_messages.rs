//! The player-facing combat/ability projection, end to end on shipped content.
//!
//! These tests drive the real seeded path — content loaded from the campaign
//! mod, the knight blueprint, the energy clock, the native combat pipeline and
//! the declarative ability runtime — and read the typed player channel beside
//! the unchanged raw diagnostic log. They assert the policy the channel
//! encodes: one concise combined entry per resolved action, content names with
//! stable fallbacks, defeated targets called out, and no entry for an action
//! the player neither took nor could see.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use tessera::mods::{Overlay, apply_mod_patches, discover_sources};
use tessera::scripting::ScriptBridge;
use tessera::sim::{PlayerAction, Sim};
use tessera_core::ecs::{EntityBroker, Part};
use tessera_core::events::{PART_HEALTH, PART_POSITION, Point, Position};
use tessera_core::tiles::TileRegistry;
use tessera_core::vfs::{DirVfs, Vfs};
use tessera_core::world::{RenderTile, World};
use tessera_core::zone::Zone;

const BASE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/base");
const MODS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/mods");

fn register_parts(world: &mut World) {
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
}

/// Load the shipped base pack plus every discovered mod, exactly as the binary
/// does, and return the world, broker and script bridge.
fn load_content(
    mods_root: &Path,
) -> (
    Arc<World>,
    Arc<RwLock<EntityBroker>>,
    ScriptBridge,
    TileRegistry,
) {
    let sources = discover_sources(mods_root).expect("discover mods");
    let registry = tessera_mods::ModRegistry::build(sources).expect("mod registry");
    let base_vfs = DirVfs::new(PathBuf::from(BASE));
    let overlay = Overlay::new(Box::new(base_vfs), &registry);

    let tiles = TileRegistry::load(&overlay).expect("load tiles");
    let broker = Arc::new(RwLock::new(EntityBroker::new()));
    let bridge = ScriptBridge::new(broker.clone());

    let mut world = World::new();
    register_parts(&mut world);
    for path in overlay.list("scripts").unwrap_or_default() {
        if path.ends_with(".luau") {
            let src = overlay.read_to_string(&path).expect("read script");
            bridge.load(&path, &path, &src).expect("load script");
        }
    }
    bridge.sync_schemas(&mut world).expect("sync schemas");
    world.load(&overlay).expect("load blueprints");
    apply_mod_patches(&world, &registry).expect("apply mod patches");

    let world = Arc::new(world);
    bridge.set_world(world.clone());
    (world, broker, bridge, tiles)
}

/// A bordered all-floor arena.
fn arena() -> Zone {
    const W: usize = 20;
    const H: usize = 10;
    let mut cells = vec!["terrain.floor".to_string(); W * H];
    for y in 0..H {
        for x in 0..W {
            if x == 0 || y == 0 || x == W - 1 || y == H - 1 {
                cells[y * W + x] = "terrain.wall".to_string();
            }
        }
    }
    Zone::from_cells("arena", W, H, Point::new(1, 1), cells)
}

fn spawn_at(world: &World, broker: &mut EntityBroker, bp: &str, x: i32, y: i32) -> hecs::Entity {
    let e = world.spawn_blueprint(bp, broker).expect("spawn blueprint");
    broker
        .insert_part(
            e,
            PART_POSITION,
            Box::new(Position { x, y }) as Box<dyn Part>,
        )
        .expect("position");
    e
}

/// A knight at (2,2) and a goblin at (3,2), the goblin *not* scheduled, so each
/// player action resolves alone and the channel holds exactly what the test
/// action produced.
fn duel() -> (Sim, Arc<RwLock<EntityBroker>>, hecs::Entity, hecs::Entity) {
    let (world, broker, bridge, _tiles) = load_content(Path::new(MODS));
    let (player, goblin) = {
        let mut b = broker.write().unwrap();
        let player = spawn_at(&world, &mut b, "Knight", 2, 2);
        let goblin = spawn_at(&world, &mut b, "Goblin", 3, 2);
        (player, goblin)
    };
    let sim = Sim::from_shared(broker.clone(), Some(bridge), arena(), player, None);
    (sim, broker, player, goblin)
}

fn texts(sim: &Sim) -> Vec<String> {
    sim.player_messages()
        .iter()
        .map(|m| m.text.clone())
        .collect()
}

#[test]
fn a_melee_attack_is_one_concise_player_entry() {
    let (mut sim, _broker, _player, _goblin) = duel();
    // A bump into the goblin resolves as an attack, not a move.
    sim.submit_action(PlayerAction::Move { dx: 1, dy: 0 })
        .expect("attack");

    let messages = sim.player_messages();
    assert_eq!(messages.len(), 1, "one entry per action: {messages:?}");
    assert_eq!(messages[0].kind.label(), "combat");
    assert_eq!(messages[0].actor.as_ref().unwrap().display_name(), "Knight");
    assert_eq!(
        messages[0].target.as_ref().unwrap().display_name(),
        "Goblin"
    );
    assert!(
        messages[0].text.starts_with("Knight attacks Goblin — "),
        "{:?}",
        messages[0].text
    );
    assert!(
        messages[0].text.ends_with('.') || messages[0].text.ends_with("defeated."),
        "{:?}",
        messages[0].text
    );
    // The detailed diagnostic lines are still in the raw log: the attack
    // pipeline's ordered steps survive beside the one player sentence.
    assert!(
        sim.log().iter().any(|l| l.starts_with("EVENT BeforeHit")),
        "raw log must keep the hit-chance line: {:?}",
        sim.log()
    );
    let verdict = sim
        .log()
        .iter()
        .find(|l| {
            l.starts_with("EVENT Hit ")
                || l.starts_with("EVENT Missed ")
                || l.starts_with("EVENT Blocked ")
        })
        .unwrap_or_else(|| panic!("raw log must keep the verdict line: {:?}", sim.log()));
    let outcome = messages[0].text.trim_end_matches('.');
    if verdict.starts_with("EVENT Missed ") {
        assert!(outcome.ends_with("missed"), "{:?}", messages[0].text);
    } else if verdict.starts_with("EVENT Blocked ") {
        assert!(outcome.ends_with("blocked"), "{:?}", messages[0].text);
    } else {
        // A landed hit names its final damage and type.
        assert!(
            outcome.contains("damage"),
            "a landed hit names its damage: {:?}",
            messages[0].text
        );
        assert!(
            sim.log().iter().any(|l| l.starts_with("EVENT TakeDamage")),
            "the raw log keeps the damage line: {:?}",
            sim.log()
        );
    }
}

#[test]
fn shield_bash_is_one_entry_with_damage_and_status() {
    let (mut sim, _broker, _player, goblin) = duel();
    let resolved = sim
        .use_ability_now("Ability_ShieldBash", goblin, None)
        .expect("bash");
    assert!(resolved, "the bash must resolve");

    let messages = sim.player_messages();
    assert_eq!(messages.len(), 1, "one entry per action: {messages:?}");
    assert_eq!(messages[0].kind.label(), "ability");
    assert!(
        messages[0]
            .text
            .starts_with("Knight uses Shield Bash on Goblin — "),
        "{:?}",
        messages[0].text
    );
    assert!(
        messages[0].text.contains("blunt damage"),
        "the final damage type is named: {:?}",
        messages[0].text
    );
    assert!(
        messages[0].text.contains("Staggered"),
        "the applied status is named: {:?}",
        messages[0].text
    );
}

#[test]
fn a_killing_blow_names_the_defeat_in_the_same_entry() {
    let (mut sim, broker, _player, goblin) = duel();
    // Put the goblin on one hit point so the next landed attack kills it.
    sim.set_entity_hp(goblin, 1).expect("set hp");

    sim.submit_action(PlayerAction::Move { dx: 1, dy: 0 })
        .expect("attack");
    // The seeded hit may miss; retry until a blow lands so the test is about
    // the defeat wording, not the roll.
    let mut tries = 0;
    while sim
        .player_messages()
        .last()
        .is_some_and(|m| m.kind.label() == "combat" && !m.text.contains("defeated"))
        && tries < 8
    {
        sim.submit_action(PlayerAction::Move { dx: 1, dy: 0 })
            .expect("attack");
        tries += 1;
    }
    let _ = broker;
    let last = sim.player_messages().last().expect("an attack entry");
    assert!(
        last.text.contains("Goblin is defeated"),
        "a killing blow names the defeat: {:?}",
        last.text
    );
    assert_eq!(
        last.text.matches("Goblin").count(),
        2,
        "one entry, not a second defeat message: {:?}",
        last.text
    );
}

#[test]
fn moves_and_waits_stay_out_of_the_player_channel() {
    let (mut sim, _broker, _player, _goblin) = duel();
    // Step away from the goblin: a handled move, no combat.
    sim.submit_action(PlayerAction::Move { dx: -1, dy: 0 })
        .expect("move");
    sim.submit_action(PlayerAction::Wait).expect("wait");
    assert!(
        sim.player_messages().is_empty(),
        "ordinary movement and waiting are raw-log events only: {:?}",
        texts(&sim)
    );
    assert!(
        sim.log().iter().any(|l| l.starts_with("EVENT Move")),
        "the raw log still records the move: {:?}",
        sim.log()
    );
}

#[test]
fn repeated_identical_attacks_stay_distinct_and_deterministic() {
    let run = || {
        let (mut sim, _broker, _player, _goblin) = duel();
        for _ in 0..2 {
            sim.submit_action(PlayerAction::Move { dx: 1, dy: 0 })
                .expect("attack");
        }
        (sim.log().to_vec(), texts(&sim))
    };
    let (raw_a, player_a) = run();
    let (raw_b, player_b) = run();
    assert_eq!(raw_a, raw_b, "repeated runs keep a byte-identical raw log");
    assert_eq!(
        player_a, player_b,
        "repeated runs keep a byte-identical player stream"
    );
    assert_eq!(player_a.len(), 2, "two attacks, two entries: {player_a:?}");
    for entry in &player_a {
        assert!(
            entry.starts_with("Knight attacks Goblin — "),
            "each attack is its own entry: {entry:?}"
        );
    }
}

#[test]
fn an_enemy_attack_on_the_player_is_shown_and_named() {
    let (world, broker, bridge, _tiles) = load_content(Path::new(MODS));
    let (player, goblin) = {
        let mut b = broker.write().unwrap();
        let player = spawn_at(&world, &mut b, "Knight", 2, 2);
        let goblin = spawn_at(&world, &mut b, "Goblin", 3, 2);
        (player, goblin)
    };
    let mut sim = Sim::from_shared(broker.clone(), Some(bridge), arena(), player, Some(goblin));
    // The player acts first; the following wait lets the scheduled goblin take
    // its own turn.
    sim.submit_action(PlayerAction::Wait).expect("wait");
    sim.submit_action(PlayerAction::Wait).expect("wait");

    // The scheduled goblin acts first and bumps into the knight.
    let goblin_entry = sim
        .player_messages()
        .iter()
        .find(|m| {
            m.actor
                .as_ref()
                .is_some_and(|a| a.display_name() == "Goblin")
        })
        .unwrap_or_else(|| panic!("expected the goblin's attack: {:?}", texts(&sim)));
    assert!(
        goblin_entry.text.starts_with("Goblin attacks Knight — "),
        "{:?}",
        goblin_entry.text
    );
    assert_eq!(
        goblin_entry.target.as_ref().unwrap().display_name(),
        "Knight"
    );
}

#[test]
fn off_screen_enemy_movement_never_reaches_the_player_channel() {
    // The goblin is far outside the knight's sight; its scheduled policy turn
    // resolves but the player sees none of it.
    let (world, broker, bridge, _tiles) = load_content(Path::new(MODS));
    let (player, goblin) = {
        let mut b = broker.write().unwrap();
        let player = spawn_at(&world, &mut b, "Knight", 2, 2);
        let goblin = spawn_at(&world, &mut b, "Goblin", 17, 8);
        (player, goblin)
    };
    let mut sim = Sim::from_shared(broker.clone(), Some(bridge), arena(), player, Some(goblin));
    for _ in 0..3 {
        sim.submit_action(PlayerAction::Wait).expect("wait");
    }
    assert!(
        sim.player_messages().is_empty(),
        "AI activity beyond the player's sight stays out: {:?}",
        texts(&sim)
    );
    assert!(!sim.log().is_empty(), "the raw diagnostics keep every line");
}
