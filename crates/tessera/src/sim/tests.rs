use super::*;
use crate::player_log::{ActorRef, MessageKind, PlayerMessage};
use tessera_core::events::{Health, PART_HEALTH, PART_POSITION, Position};
use tessera_core::turns::TURN_THRESHOLD;
use tessera_core::world::RenderTile;
use tessera_core::zone::Zone;

/// The demo room the fixture() runs in: bordered all-floor grid with a pillar
/// at `x % 8 == 4 && y % 6 == 3`, matching the legacy hardcoded map.
fn demo_zone(width: usize, height: usize) -> Zone {
    let mut cells = vec!["terrain.floor".to_string(); width * height];
    for y in 0..height {
        for x in 0..width {
            let edge = x == 0 || y == 0 || x == width - 1 || y == height - 1;
            let pillar = x % 8 == 4 && y % 6 == 3;
            if edge || pillar {
                cells[y * width + x] = "terrain.wall".to_string();
            }
        }
    }
    Zone::from_cells("test", width, height, Point::new(1, 1), cells)
}

/// A demo fixture: one positioned, scheduled player in a demo room, with a
/// spawn-order entity id and a `Position` part.
fn fixture() -> Sim {
    let mut broker = EntityBroker::new();
    let player = broker.spawn();
    broker
        .insert_part(player, PART_ENERGY, Box::new(ActorEnergy::new(100)))
        .unwrap();
    broker
        .insert_part(player, tessera_core::events::PART_POSITION, {
            use tessera_core::ecs::Part;
            Box::new(Position { x: 1, y: 1 }) as Box<dyn Part>
        })
        .unwrap();
    let mut sim = Sim::new(broker, demo_zone(20, 10), player);
    sim.log.clear(); // the harness doesn't log setup
    sim
}

#[test]
fn ordinary_move_is_handled_and_commits_position() {
    let mut sim = fixture();
    sim.submit_action(PlayerAction::Move { dx: 1, dy: 0 })
        .unwrap();
    assert_eq!(sim.position(), (2, 1), "player moved one cell right");
    let line = &sim.log[0];
    assert!(line.contains("Move") && line.contains("handled"), "{line}");
}

#[test]
fn wall_blocked_move_is_cancelled_no_position_change() {
    let mut sim = fixture();
    // (0,?) is out of bounds to the left -> wall block at EARLY.
    sim.submit_action(PlayerAction::Move { dx: -1, dy: 0 })
        .unwrap();
    assert_eq!(sim.position(), (1, 1), "cancelled move leaves position");
    let line = &sim.log[0];
    assert!(
        line.contains("Move") && line.contains("cancelled"),
        "{line}"
    );
}

#[test]
fn wait_records_a_turn() {
    let mut sim = fixture();
    sim.submit_action(PlayerAction::Wait).unwrap();
    assert_eq!(sim.position(), (1, 1));
    assert!(sim.log[0].contains("Wait"), "{}", sim.log[0]);
}

// ---- the dual-stream boundary: raw log vs player channel -----------

/// Run a short scripted prefix that exercises both a handled move and a
/// cancelled one, so the raw transcript has more than one line shape.
fn run_prefix(sim: &mut Sim) {
    for action in [
        PlayerAction::Move { dx: 1, dy: 0 },
        PlayerAction::Move { dx: 1, dy: 0 },
        PlayerAction::Wait,
        PlayerAction::Move { dx: -1, dy: 0 },
    ] {
        sim.submit_action(action).unwrap();
    }
}

#[test]
fn ordinary_turns_stay_out_of_the_player_channel() {
    let mut sim = fixture();
    assert!(sim.player_log().is_empty());
    assert!(sim.player_messages().is_empty());
    run_prefix(&mut sim);
    assert!(!sim.log().is_empty(), "the raw stream still records turns");
    assert!(
        sim.player_messages().is_empty(),
        "moves and waits are raw-log events, never player-channel entries"
    );
}

#[test]
fn appending_player_messages_never_changes_the_raw_stream() {
    // Two identical worlds: one is told what happened, one is not. Every
    // raw line — text, count and order — must stay identical, and the
    // clocks with it (an extra RNG draw or state write would diverge the
    // combat rolls and the scheduler).
    let mut control = fixture();
    let mut projected = fixture();
    let player = projected.player_entity();
    let script = [
        PlayerAction::Move { dx: 1, dy: 0 },
        PlayerAction::Move { dx: 1, dy: 0 },
        PlayerAction::Wait,
        PlayerAction::Move { dx: -1, dy: 0 },
    ];
    for (step, action) in script.into_iter().enumerate() {
        control.submit_action(action).unwrap();
        projected.submit_action(action).unwrap();
        let index = projected.push_player_message(
            PlayerMessage::new(MessageKind::Movement, format!("step {step}"))
                .with_actor(ActorRef::from_entity(player, "You")),
        );
        assert_eq!(index, step, "append order is deterministic");
    }
    assert_eq!(
        control.log(),
        projected.log(),
        "the raw diagnostics and their order are unchanged by the channel"
    );
    assert_eq!(
        control.player_turns_public(),
        projected.player_turns_public()
    );
    assert_eq!(control.ticks(), projected.ticks());
    assert_eq!(control.position(), projected.position());
    assert_eq!(projected.player_messages().len(), script.len());
    assert!(
        projected.log()[0].starts_with("EVENT Move tick="),
        "the turn line format is unchanged: {}",
        projected.log()[0]
    );
}

#[test]
fn a_recorded_turn_line_is_byte_identical_after_appends() {
    let mut sim = fixture();
    sim.submit_action(PlayerAction::Wait).unwrap();
    let raw_before: Vec<String> = sim.log().to_vec();
    assert_eq!(raw_before.len(), 1);
    assert!(
        raw_before[0].starts_with("EVENT Wait tick="),
        "{}",
        raw_before[0]
    );
    for kind in [MessageKind::Combat, MessageKind::Status] {
        sim.push_player_message(PlayerMessage::new(kind, "already shown"));
    }
    assert_eq!(sim.log(), raw_before, "no raw line was rewritten");
    assert_eq!(sim.player_messages().len(), 2);
    assert!(sim.log()[0].contains("tick="), "{}", sim.log()[0]);
}

#[test]
fn appended_messages_keep_categories_names_and_order() {
    let mut sim = fixture();
    let player = sim.player_entity();
    sim.push_player_message(
        PlayerMessage::new(MessageKind::Combat, "You hit the goblin for 4.")
            .with_actor(ActorRef::from_entity(player, "You"))
            .with_target(ActorRef::unnamed(99)),
    );
    sim.push_player_message(PlayerMessage::new(MessageKind::System, "  "));
    let messages = sim.player_messages();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].kind, MessageKind::Combat);
    assert_eq!(messages[0].actor.as_ref().unwrap().display_name(), "You");
    assert_eq!(
        messages[0].target.as_ref().unwrap().display_name(),
        crate::player_log::UNNAMED_ACTOR,
        "an unknown name renders the fallback, never a bare id"
    );
    assert_eq!(messages[1].kind, MessageKind::System);
    assert!(messages[1].is_text_blank(), "blank text is kept as written");
    assert!(messages[1].actor.is_none());
}

#[test]
fn the_player_channel_is_not_saved() {
    let hooks = roundtrip_hooks();
    let (mut sim, _p, _g) = populated_sim(5);
    sim.submit_action(PlayerAction::Wait).unwrap();
    sim.push_player_message(PlayerMessage::new(MessageKind::Combat, "You are hit."));
    assert_eq!(sim.player_messages().len(), 1);
    let data = sim.save(&hooks).expect("save");
    let loaded = Sim::load(data, demo_zone(20, 10), &hooks, None).expect("load");
    assert!(
        loaded.player_messages().is_empty(),
        "the UI-facing channel is rebuilt from events, never persisted"
    );
    assert!(loaded.player_log().is_empty());
    assert!(
        loaded.log().is_empty(),
        "the raw log also starts empty on load, exactly as before"
    );
}

#[test]
fn headless_run_is_deterministic_and_covers_all_paths() {
    let tiles = TileRegistry::new();
    let run = || {
        let mut sim = fixture();
        let map = sim.run_headless(&tiles, 12);
        (map, sim.log.to_vec())
    };
    let (map_a, log_a) = run();
    let (map_b, log_b) = run();
    assert_eq!(map_a, map_b, "final map identical across runs");
    assert_eq!(log_a, log_b, "event log identical across runs");

    // Full coverage of the demo obligation in one headless run:
    // ordinary handled move, wall cancellation, and Wait.
    assert!(
        log_a
            .iter()
            .any(|l| l.contains("Move") && l.contains("handled")),
        "expected a handled Move, got {log_a:?}"
    );
    assert!(
        log_a
            .iter()
            .any(|l| l.contains("Move") && l.contains("cancelled")),
        "expected a cancelled wall Move, got {log_a:?}"
    );
    assert!(
        log_a.iter().any(|l| l.contains("Wait")),
        "expected a Wait, got {log_a:?}"
    );
}

#[test]
fn log_lines_are_stable_one_event_per_line() {
    let mut sim = fixture();
    for _ in 0..5 {
        sim.submit_action(PlayerAction::Move { dx: 1, dy: 0 })
            .unwrap();
    }
    for line in sim.log {
        assert!(line.starts_with("EVENT "), "unexpected log line: {line}");
    }
}

// ---- Caves-of-Qud bump combat ------------------------------------------

/// A fixture() with a living player (Health 20) and an adjacent live goblin
/// (Health `goblin_hp`) in the demo room. Only the player is scheduled
/// (a goblin's independent turns would inject nondeterminism into these
/// focused tests). Returns the sim, the player, and the goblin entity.
fn combat_fixture(goblin_hp: i32) -> (Sim, hecs::Entity, hecs::Entity) {
    use tessera_core::ecs::Part;
    let mut broker = EntityBroker::new();
    let player = broker.spawn();
    broker
        .insert_part(player, PART_ENERGY, Box::new(ActorEnergy::new(100)))
        .unwrap();
    broker
        .insert_part(
            player,
            PART_POSITION,
            Box::new(Position { x: 2, y: 2 }) as Box<dyn Part>,
        )
        .unwrap();
    broker
        .insert_part(
            player,
            PART_HEALTH,
            Box::new(Health { hp: 20 }) as Box<dyn Part>,
        )
        .unwrap();
    let goblin = broker.spawn();
    broker
        .insert_part(goblin, PART_ENERGY, Box::new(ActorEnergy::new(100)))
        .unwrap();
    broker
        .insert_part(
            goblin,
            PART_POSITION,
            Box::new(Position { x: 3, y: 2 }) as Box<dyn Part>,
        )
        .unwrap();
    broker
        .insert_part(
            goblin,
            PART_HEALTH,
            Box::new(Health { hp: goblin_hp }) as Box<dyn Part>,
        )
        .unwrap();
    let mut sim = Sim::new(broker, demo_zone(20, 10), player);
    sim.log.clear();
    (sim, player, goblin)
}

#[test]
fn move_onto_health_actor_bumps_and_charges_attack_energy() {
    let (mut sim, _player, _goblin) = combat_fixture(3);
    let report = sim
        .submit_action(PlayerAction::Move { dx: 1, dy: 0 })
        .unwrap();
    // (2,2) -> (3,2) is the goblin's tile: it becomes an Attack, not a move.
    assert_eq!(sim.position(), (2, 2), "a bump must NOT move the mover");
    assert!(
        report.charged,
        "a bump attack charges the normal attack energy"
    );
    assert_eq!(
        report.energy_after, 0,
        "one normal attack costs exactly one threshold from fresh energy"
    );
    assert!(
        sim.log.iter().any(|l| l.contains("EVENT Attack")),
        "expected an Attack log line, got {:?}",
        sim.log
    );
}

#[test]
fn move_onto_non_health_blocking_actor_is_cancelled_free() {
    use tessera_core::ecs::Part;
    let mut broker = EntityBroker::new();
    let player = broker.spawn();
    broker
        .insert_part(player, PART_ENERGY, Box::new(ActorEnergy::new(100)))
        .unwrap();
    broker
        .insert_part(
            player,
            PART_POSITION,
            Box::new(Position { x: 2, y: 2 }) as Box<dyn Part>,
        )
        .unwrap();
    // A blocking actor that carries a Position but no Health (a non-combat
    // obstacle), standing where the player tries to move.
    let blocker = broker.spawn();
    broker
        .insert_part(
            blocker,
            PART_POSITION,
            Box::new(Position { x: 3, y: 2 }) as Box<dyn Part>,
        )
        .unwrap();
    let mut sim = Sim::new(broker, demo_zone(20, 10), player);
    sim.log.clear();

    let report = sim
        .submit_action(PlayerAction::Move { dx: 1, dy: 0 })
        .unwrap();
    assert_eq!(sim.position(), (2, 2), "blocked move leaves position");
    assert!(!report.charged, "a blocked move costs no energy");
    assert_eq!(report.energy_after, TURN_THRESHOLD, "energy untouched");
    let line = &sim.log[0];
    assert!(
        line.contains("Move") && line.contains("cancelled"),
        "{line}"
    );
}

#[test]
fn scripted_step_onto_player_becomes_bump_attack() {
    let (mut sim, player, goblin) = combat_fixture(3);
    // A scripted goblin step aimed at the player's tile (2,2) resolves as
    // an Attack on the player, never an overlapping move.
    let goblin_id = crate::scripting::entity_to_id(goblin);
    let action = sim.pending_to_turn_action(
        goblin,
        &[tessera_script::PendingAction::Step {
            entity: goblin_id,
            x: 2,
            y: 2,
        }],
    );
    assert_eq!(action, Some(TurnAction::Attack(player)));
}

// ---- save/load round-trip ------------------------------------------

/// Hooks covering the whitelist (Position/Health/ActorEnergy/Stats native,
/// registered unconditionally by `build_save_hooks`) plus a `Charge` script
/// part, mirroring the shipped demo. `build_save_hooks` only uses the
/// registry to identify script-part names, so we register just the script
/// schema.
fn roundtrip_hooks() -> SaveHooks {
    use std::collections::BTreeMap;
    use tessera_core::ecs::PartRegistry;
    use tessera_core::script_part::{FieldDef, PartValue, ScriptPartType};
    let mut reg = PartRegistry::new();
    let mut schema = BTreeMap::new();
    schema.insert(
        "charges".to_string(),
        FieldDef::int().default(PartValue::Int(1)),
    );
    reg.register_script_part(ScriptPartType::new("Charge", schema))
        .unwrap();
    tessera_core::save::build_save_hooks(&reg).0
}

/// A populated boxed world: player + scheduled goblin carrying Health,
/// Position, ActorEnergy and a `Charge` script part. Returns the sim and its
/// player/goblin entities (scheduled together, no script bridge — native
/// deterministic behavior only).
fn populated_sim(hp: i32) -> (Sim, hecs::Entity, hecs::Entity) {
    use tessera_core::ecs::Part;
    use tessera_core::script_part::ScriptPart;
    let mut broker = EntityBroker::new();
    let player = broker.spawn();
    broker
        .insert_part(player, PART_ENERGY, Box::new(ActorEnergy::new(100)))
        .unwrap();
    broker
        .insert_part(
            player,
            PART_POSITION,
            Box::new(Position { x: 2, y: 2 }) as Box<dyn Part>,
        )
        .unwrap();
    broker
        .insert_part(
            player,
            PART_HEALTH,
            Box::new(Health { hp: 20 }) as Box<dyn Part>,
        )
        .unwrap();
    broker
        .world_mut()
        .insert_one(
            player,
            RenderTile {
                tile: "creature.player()".into(),
            },
        )
        .unwrap();
    let goblin = broker.spawn();
    broker
        .insert_part(goblin, PART_ENERGY, Box::new(ActorEnergy::new(100)))
        .unwrap();
    broker
        .insert_part(
            goblin,
            PART_POSITION,
            Box::new(Position { x: 3, y: 2 }) as Box<dyn Part>,
        )
        .unwrap();
    broker
        .insert_part(
            goblin,
            PART_HEALTH,
            Box::new(Health { hp }) as Box<dyn Part>,
        )
        .unwrap();
    broker
        .world_mut()
        .insert_one(
            goblin,
            RenderTile {
                tile: "creature.goblin".into(),
            },
        )
        .unwrap();
    let mut sp = ScriptPart::default();
    sp.insert(
        "charges".into(),
        tessera_core::script_part::PartValue::Int(3),
    );
    broker.insert_part(goblin, "Charge", Box::new(sp)).unwrap();
    let zone = demo_zone(20, 10);
    // Shared broker so the goblin is scheduled alongside the player (enemy).
    let broker = Arc::new(RwLock::new(broker));
    let sim = Sim::from_shared(broker, None, zone, player, Some(goblin));
    (sim, player, goblin)
}

#[test]
fn save_load_round_trip_preserves_state_and_continues_identically() {
    let hooks = roundtrip_hooks();
    let (mut sim, _player, _goblin) = populated_sim(3);

    // Play a deterministic prefix: a couple of player moves (some wall
    // blocked, one handled) and waits.
    for a in [
        PlayerAction::Move { dx: 1, dy: 0 },
        PlayerAction::Move { dx: 1, dy: 0 },
        PlayerAction::Wait,
        PlayerAction::Move { dx: -1, dy: 0 }, // wall-blocked
    ] {
        sim.submit_action(a).unwrap();
    }
    let before = sim.save(&hooks).expect("save");
    let log_len_at_save = sim.log.len();
    let renderables_before = sim.renderables();

    // Build an identical-controls world and run it the same way, from the
    // same fresh state, and confirm the pre-save logs match (so the two
    // worlds are deterministically comparable before we continue).
    let (mut reference, _, _) = populated_sim(3);
    for a in [
        PlayerAction::Move { dx: 1, dy: 0 },
        PlayerAction::Move { dx: 1, dy: 0 },
        PlayerAction::Wait,
        PlayerAction::Move { dx: -1, dy: 0 },
    ] {
        reference.submit_action(a).unwrap();
    }
    assert_eq!(
        reference.log, sim.log,
        "two same-built worlds match pre-save"
    );

    // Load the save into a fresh sim.
    let zone = demo_zone(20, 10);
    let mut loaded = Sim::load(before, zone, &hooks, None).expect("load");
    assert_eq!(loaded.renderables(), renderables_before);

    // State restored: same entity ids in same (deterministic) order.
    let orig_ids: Vec<u64> = sim
        .ctx
        .broker
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .entities()
        .into_iter()
        .map(|e| e.to_bits().get())
        .collect();
    let loaded_ids: Vec<u64> = loaded
        .ctx
        .broker
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .entities()
        .into_iter()
        .map(|e| e.to_bits().get())
        .collect();
    assert_eq!(loaded_ids, orig_ids, "entity ids restored in exact order");
    assert_eq!(
        loaded.position(),
        sim.position(),
        "player position restored"
    );
    assert_eq!(
        loaded.player_turns_public(),
        sim.player_turns_public(),
        "player turn clock restored"
    );

    // Continue both worlds with the same script; the loaded world's fresh
    // log must exactly equal the original's post-save continuation.
    let continue_script = [
        PlayerAction::Move { dx: 0, dy: 1 },
        PlayerAction::Wait,
        PlayerAction::Move { dx: 1, dy: -1 },
        PlayerAction::Wait,
        PlayerAction::Move { dx: 0, dy: 1 },
    ];
    for a in continue_script {
        reference.submit_action(a).unwrap();
        loaded.submit_action(a).unwrap();
    }
    assert_eq!(
        &reference.log[log_len_at_save..],
        loaded.log,
        "loaded world continues with an identical event log"
    );
}

#[test]
fn zone_mismatch_is_rejected() {
    let hooks = roundtrip_hooks();
    let (mut sim, _p, _g) = populated_sim(3);
    for a in [PlayerAction::Wait, PlayerAction::Move { dx: 1, dy: 0 }] {
        sim.submit_action(a).unwrap();
    }
    let data = sim.save(&hooks).expect("save");
    // Wrong zone id: the save belongs to "test" but we load into "other".
    let other = Zone::from_cells("other", 20, 10, Point::new(1, 1), {
        let mut cells = vec!["terrain.floor".to_string(); 20 * 10];
        for y in 0..10 {
            for x in 0..20 {
                if x == 0 || y == 0 || x == 19 || y == 9 {
                    cells[y * 20 + x] = "terrain.wall".to_string();
                }
            }
        }
        cells
    });
    match Sim::load(data, other, &hooks, None) {
        Err(SaveError::ZoneMismatch { saved, current }) => {
            assert_eq!(saved, "test");
            assert_eq!(current, "other");
        }
        Ok(_) => panic!("expected ZoneMismatch, but load succeeded"),
        Err(e) => panic!("expected ZoneMismatch, got {e:?}"),
    }
}

#[test]
fn save_fails_closed_on_unknown_part() {
    use tessera_core::ecs::Part;
    let hooks = roundtrip_hooks();
    let mut broker = EntityBroker::new();
    let player = broker.spawn();
    broker
        .insert_part(player, PART_ENERGY, Box::new(ActorEnergy::new(100)))
        .unwrap();
    broker
        .insert_part(
            player,
            PART_POSITION,
            Box::new(Position { x: 1, y: 1 }) as Box<dyn Part>,
        )
        .unwrap();
    // A part outside the whitelist: the snapshot must fail closed.
    broker
        .insert_part(player, "NotWhitelisted", Box::new(1u32))
        .unwrap();
    let sim = Sim::new(broker, demo_zone(20, 10), player);
    match sim.save(&hooks) {
        Err(SaveError::UnserializablePart { name }) => assert_eq!(name, "NotWhitelisted"),
        other => panic!("expected UnserializablePart, got {other:?}"),
    }
}

#[test]
fn rng_state_round_trips_after_save() {
    let hooks = roundtrip_hooks();
    let (mut sim, _p, _g) = populated_sim(5);
    for a in [
        PlayerAction::Wait,
        PlayerAction::Wait,
        PlayerAction::Move { dx: 1, dy: 0 },
    ] {
        sim.submit_action(a).unwrap();
    }
    let before = sim.save(&hooks).expect("save");
    let loaded = Sim::load(before.clone(), demo_zone(20, 10), &hooks, None).expect("load");
    // The ChaCha8 stream state round-trips through the save: post-load draws
    // match the pre-save continuation.
    let mut orig = before.rng.clone();
    let mut rel = loaded.ctx.rng.clone();
    for _ in 0..8 {
        assert_eq!(
            orig.next_u32(),
            rel.next_u32(),
            "RNG stream continues identically"
        );
    }
    // The named per-system streams are part of the snapshot too. The
    // goblin's attacks draw on the "combat" stream, so if the prefix
    // trained one, the load must resume it at the same word position —
    // otherwise a reloaded mid-fight world would replay different rolls
    // even though the parent stream matched.
    let label = tessera_core::combat::COMBAT_STREAM;
    let saved_stream = before
        .streams
        .get(label)
        .unwrap_or_else(|| panic!("the prefix must have drawn on {label:?}"));
    let restored = loaded
        .ctx
        .streams()
        .get(label)
        .unwrap_or_else(|| panic!("the loaded context must carry {label:?}"));
    assert_eq!(
        saved_stream, restored,
        "named stream state survives the save"
    );
    let mut orig_stream = saved_stream.clone();
    let mut rel_stream = restored.clone();
    for _ in 0..8 {
        assert_eq!(
            orig_stream.next_u32(),
            rel_stream.next_u32(),
            "named combat stream continues identically"
        );
    }
}
