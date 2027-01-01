//! Headless tests for the native screen shell: the read-only snapshot the panels
//! project from, and the composed frame the renderer uploads.
//!
//! Everything here runs without a window. The sim is the shipped demo pack
//! (player + goblin, scripts loaded), so the assertions are about the real read
//! seams — HP and the derived stats from their parts, status chips from the
//! status store, the player-message log tail, the player-turn clock — and about
//! the frame the desktop build actually draws, including where entities land.

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use hecs::Entity;
use tessera::MessageKind;
use tessera::scripting::ScriptBridge;
use tessera::sim::{PlayerAction, Sim, build_cells_at};
use tessera::ui::layout::{UI_H, UI_RECT, UI_W, dense};
use tessera::ui::shell::Frame;
use tessera::ui::{layout, panel, shell, snapshot, ui_chars};
use tessera_core::ecs::EntityBroker;
use tessera_core::ecs::Part;
use tessera_core::effects::{PART_STATUS_EFFECTS, StatusEffects};
use tessera_core::events::{PART_POSITION, Point, Position};
use tessera_core::kinds::Stacking;
use tessera_core::tiles::{TileRegistry, TileVisual};
use tessera_core::vfs::{DirVfs, Vfs};
use tessera_core::world::{RenderTile, World};
use tessera_core::zone::Zone;
use tessera_render::Cell;
use tessera_render::atlas::Atlas;

const DATA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/base");

struct Harness {
    sim: Sim,
    world: Arc<World>,
    broker: Arc<RwLock<EntityBroker>>,
    tiles: TileRegistry,
    atlas: Atlas,
}

/// Build the world exactly as the binary does: register engine parts, load the
/// shipped scripts, sync schemas, load the blueprints.
fn build_world(vfs: &DirVfs, bridge: &ScriptBridge) -> World {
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
        .register_part::<tessera_core::events::Health>(tessera_core::events::PART_HEALTH)
        .expect("register Health");
    for path in vfs.list("scripts").expect("list scripts") {
        if path.ends_with(".luau") {
            let src = vfs.read_to_string(&path).expect("read script");
            bridge.load(&path, &path, &src).expect("load script");
        }
    }
    bridge.sync_schemas(&mut world).expect("sync schemas");
    world.load(vfs).expect("load blueprints");
    world
}

fn demo_zone(width: usize, height: usize) -> Zone {
    let mut cells = vec!["terrain.floor".to_string(); width * height];
    for y in 0..height {
        for x in 0..width {
            if x == 0 || y == 0 || x == width - 1 || y == height - 1 {
                cells[y * width + x] = "terrain.wall".to_string();
            }
        }
    }
    Zone::from_cells("test", width, height, Point::new(1, 1), cells)
}

fn spawn_actor(world: &World, broker: &mut EntityBroker, bp: &str, x: i32, y: i32) -> Entity {
    let e = world.spawn_blueprint(bp, broker).expect("spawn blueprint");
    broker
        .insert_part(
            e,
            PART_POSITION,
            Box::new(Position { x, y }) as Box<dyn Part>,
        )
        .unwrap();
    e
}

/// The shipped pack with a player at (1,1) and a goblin at (3,1), the same
/// layout the other draw tests use.
fn harness() -> Harness {
    build_harness(true)
}

/// The same layout, but the goblin is not the scheduled hostile anchor, so each
/// submitted action resolves alone and the player channel holds exactly what
/// that action produced.
fn quiet_harness() -> Harness {
    build_harness(false)
}

fn build_harness(hostile: bool) -> Harness {
    let vfs = DirVfs::new(PathBuf::from(DATA));
    let broker: Arc<RwLock<EntityBroker>> = Arc::new(RwLock::new(EntityBroker::new()));
    let bridge = ScriptBridge::new(broker.clone());
    let world = Arc::new(build_world(&vfs, &bridge));
    bridge.set_world(world.clone());

    let (player, goblin) = {
        let mut b = broker.write().unwrap();
        let player = spawn_actor(&world, &mut b, "Player", 1, 1);
        let goblin = spawn_actor(&world, &mut b, "Goblin", 3, 1);
        (player, goblin)
    };
    let world_state = {
        let mut b = broker.write().unwrap();
        b.spawn()
    };
    bridge.set_world_state_entity(world_state);

    let sim = Sim::from_shared(
        broker.clone(),
        Some(bridge),
        demo_zone(layout::WORLD_W as usize, layout::WORLD_H as usize),
        player,
        if hostile { Some(goblin) } else { None },
    );
    let tiles = TileRegistry::load(&vfs).expect("load tiles");
    let mut chars = tiles.glyph_chars();
    chars.push('?');
    chars.extend(ui_chars());
    let atlas = Atlas::build(&chars);
    Harness {
        sim,
        world,
        broker,
        tiles,
        atlas,
    }
}

fn compose_frame(h: &Harness) -> Frame {
    let targets = h.sim.renderables();
    let world = build_cells_at(h.sim.map(), &h.tiles, &h.atlas, &targets, (0, 0));
    let snap = snapshot::build(&h.sim, &h.world);
    shell::compose(&world, &snap, &h.atlas)
}

/// The world-profile cell at a tile coordinate.
fn cell_at(frame: &Frame, x: u32, y: u32) -> &Cell {
    frame
        .world
        .iter()
        .find(|c| c.x == x && c.y == y)
        .expect("every viewport cell is drawn")
}

/// The UI-profile cell at a UI-grid coordinate.
fn ui_cell_at(frame: &Frame, x: u32, y: u32) -> &Cell {
    frame
        .ui
        .iter()
        .find(|c| c.x == x && c.y == y)
        .expect("the UI regions are fully composed")
}

fn text_of(cells: &[Cell], atlas: &Atlas, x: u32, y: u32, len: u32) -> String {
    (x..x + len)
        .map(|cx| {
            let glyph = cells
                .iter()
                .find(|c| c.x == cx && c.y == y)
                .map(|c| c.glyph)
                .unwrap_or_else(|| atlas.slot(' '));
            (0x20u8..=0x7e)
                .map(|b| b as char)
                .chain(tessera::ui::BOX_CHARS.iter().copied())
                .find(|ch| atlas.slot(*ch) == glyph)
                .unwrap_or('?')
        })
        .collect()
}

/// Read a UI-profile row starting at a UI-grid coordinate.
fn read_text(frame: &Frame, atlas: &Atlas, x: u32, y: u32, len: u32) -> String {
    text_of(&frame.ui, atlas, x, y, len)
}

/// Read one accepted logical row span: the UI profile draws it at `dense(y)`
/// starting at `dense(x)`, so the same span carries twice the characters.
fn read_row(frame: &Frame, atlas: &Atlas, x: u32, y: u32, len: u32) -> String {
    read_text(frame, atlas, dense(x), dense(y), dense(len))
}

#[test]
fn the_snapshot_projects_the_player_parts() {
    let h = harness();
    let snap = snapshot::build(&h.sim, &h.world);
    assert_eq!(sim_hp(&h), snap.player.hp as i32);
    assert!(snap.player.max_hp > 0, "max_hp must come from the cache");
    assert_eq!(snap.player.max_hp, snap.player.derived("max_hp"));
    assert_eq!(snap.player.level, 1);
    assert_eq!((snap.player.x, snap.player.y), (1, 1));
    // The computed stats are all projected, in canonical order.
    let keys: Vec<&str> = snap.player.derived.iter().map(|(k, _)| *k).collect();
    assert_eq!(
        keys,
        vec![
            "max_hp", "accuracy", "dodge", "ac", "defense", "speed", "healing"
        ]
    );
    assert!(snap.player.derived("speed") > 0, "speed is computed");
    assert!(snap.player.derived("healing") > 0, "healing is computed");
    // A pristine session has no statuses, no wind-up and an empty turn clock.
    assert!(snap.statuses.is_empty());
    assert!(snap.windup.is_none());
    assert_eq!(snap.player_turns, 0);
    assert_eq!(snap.clock, h.sim.ticks());
}

fn sim_hp(h: &Harness) -> i32 {
    h.sim.player_health()
}

#[test]
fn the_snapshot_tracks_the_player_log_tail_and_the_turn_clock() {
    let mut h = quiet_harness();
    h.sim.submit_action(PlayerAction::Wait).expect("wait");
    let snap = snapshot::build(&h.sim, &h.world);
    assert_eq!(snap.player_turns, 1);
    // A wait writes raw diagnostic lines but nothing a player should read: the
    // gameplay column is the player channel, not `Sim::log()`.
    assert!(
        !h.sim.log().is_empty(),
        "the raw log keeps its lines for the console and replays"
    );
    assert!(
        snap.log_tail.is_empty(),
        "routine chatter stays out of the gameplay log: {:?}",
        snap.log_tail
    );
    assert_eq!(snap.clock, h.sim.ticks());
}

/// The gameplay log is the typed player channel: routine movement and wait
/// lines stay in the raw log and never reach the column, and no `EVENT`/`CMD`
/// prefix is filtered — the UI simply reads a different stream.
#[test]
fn routine_moves_and_waits_never_touch_the_gameplay_log() {
    let mut h = quiet_harness();
    for _ in 0..3 {
        h.sim
            .submit_action(PlayerAction::Move { dx: 0, dy: 1 })
            .expect("step");
        h.sim.submit_action(PlayerAction::Wait).expect("wait");
    }
    let snap = snapshot::build(&h.sim, &h.world);
    assert!(
        snap.log_tail.is_empty(),
        "no movement or wait entry may reach the log: {:?}",
        snap.log_tail
    );
    // The same actions left the raw stream intact and detailed.
    let raw = h.sim.log();
    for needle in ["EVENT Move", "EVENT Wait", "EVENT RecomputeDerived"] {
        assert!(
            raw.iter().any(|l| l.starts_with(needle)),
            "raw log must keep the routine {needle:?} line: {raw:?}"
        );
    }
}

/// One melee bump produces exactly one player entry, typed as combat and worded
/// for a player — the many raw subevents behind it are neither copied into the
/// column nor duplicated by it.
#[test]
fn a_melee_attack_shows_one_combat_entry_beside_the_raw_events() {
    let mut h = quiet_harness();
    // Step next to the goblin: the only line this writes is a routine move.
    h.sim
        .submit_action(PlayerAction::Move { dx: 1, dy: 0 })
        .expect("step");
    let before = snapshot::build(&h.sim, &h.world);
    assert!(before.log_tail.is_empty(), "{:?}", before.log_tail);

    // Bumping the goblin resolves as an attack.
    h.sim
        .submit_action(PlayerAction::Move { dx: 1, dy: 0 })
        .expect("attack");
    let snap = snapshot::build(&h.sim, &h.world);
    assert_eq!(
        snap.log_tail.len(),
        1,
        "one entry per action, no raw subevents: {:?}",
        snap.log_tail
    );
    let entry = &snap.log_tail[0];
    assert_eq!(entry.kind, MessageKind::Combat);
    assert!(
        entry.text.contains("Goblin"),
        "the entry names the target: {:?}",
        entry.text
    );
    assert!(
        !entry.text.starts_with("EVENT ") && !entry.text.starts_with("CMD "),
        "the column shows player prose, not a raw line: {:?}",
        entry.text
    );
    let raw = h.sim.log();
    assert!(
        raw.iter().any(|l| l.starts_with("EVENT BeforeHit")),
        "the raw log keeps the hit-chance step: {raw:?}"
    );
    assert!(
        raw.iter().any(|l| l.starts_with("EVENT TakeDamage")
            || l.starts_with("EVENT Missed")
            || l.starts_with("EVENT Blocked")),
        "the raw log keeps the verdict step: {raw:?}"
    );
    assert!(
        !raw.iter().any(|l| l == &entry.text),
        "the player sentence is not a raw line, so it cannot be duplicated: {:?}",
        entry.text
    );
}

/// The snapshot carries only the newest window of the player channel, oldest
/// first, so a long session cannot grow the column's read model.
#[test]
fn the_player_log_tail_keeps_the_newest_entries_in_order() {
    let mut h = quiet_harness();
    for i in 0..(snapshot::LOG_TAIL + 8) {
        h.sim.push_player_message(tessera::PlayerMessage::new(
            MessageKind::Combat,
            format!("message {i}"),
        ));
    }
    let snap = snapshot::build(&h.sim, &h.world);
    assert_eq!(snap.log_tail.len(), snapshot::LOG_TAIL);
    assert_eq!(
        snap.log_tail[0].text, "message 8",
        "the oldest entries beyond the bound are dropped"
    );
    assert_eq!(snap.log_tail[snapshot::LOG_TAIL - 1].text, "message 39");
    let texts: Vec<&str> = snap.log_tail.iter().map(|e| e.text.as_str()).collect();
    for (i, text) in texts.iter().enumerate() {
        assert_eq!(
            *text,
            format!("message {}", i + 8),
            "the tail stays in causal (append) order"
        );
    }
}

/// A blank player message is a rendering decision, not a row: it never takes a
/// log line and never shifts the others.
#[test]
fn blank_player_messages_never_take_a_log_row() {
    let mut h = quiet_harness();
    h.sim
        .push_player_message(tessera::PlayerMessage::new(MessageKind::System, "   "));
    h.sim.push_player_message(tessera::PlayerMessage::new(
        MessageKind::System,
        "You enter the caves.",
    ));
    h.sim
        .push_player_message(tessera::PlayerMessage::new(MessageKind::System, ""));
    let snap = snapshot::build(&h.sim, &h.world);
    assert_eq!(snap.log_tail.len(), 1, "{:?}", snap.log_tail);
    assert_eq!(snap.log_tail[0].text, "You enter the caves.");
    assert_eq!(snap.log_tail[0].kind, MessageKind::System);
}

/// Building the snapshot is a pure read: the raw log is byte-identical before
/// and after, and two builds of the same state agree exactly.
#[test]
fn a_snapshot_read_never_touches_the_raw_log_and_is_deterministic() {
    let mut h = quiet_harness();
    h.sim
        .submit_action(PlayerAction::Move { dx: 1, dy: 0 })
        .expect("step");
    h.sim
        .submit_action(PlayerAction::Move { dx: 1, dy: 0 })
        .expect("attack");
    let raw_before = h.sim.log().to_vec();

    let first = snapshot::build(&h.sim, &h.world);
    let second = snapshot::build(&h.sim, &h.world);
    assert_eq!(first.log_tail, second.log_tail, "same state, same entries");
    assert!(!first.log_tail.is_empty(), "the attack left an entry");
    assert_eq!(
        h.sim.log(),
        raw_before.as_slice(),
        "the UI read must not add, drop or rewrite a raw line"
    );

    // The composed frame is a pure function of the snapshot too.
    let render = |snap: &snapshot::UiSnapshot| {
        let targets = h.sim.renderables();
        let world = build_cells_at(h.sim.map(), &h.tiles, &h.atlas, &targets, (0, 0));
        shell::compose(&world, snap, &h.atlas)
    };
    let a = render(&first);
    let b = render(&second);
    let cell = |c: &Cell| (c.x, c.y, c.glyph, c.fg, c.bg);
    assert_eq!(
        a.world.iter().map(cell).collect::<Vec<_>>(),
        b.world.iter().map(cell).collect::<Vec<_>>(),
        "world layer is deterministic"
    );
    assert_eq!(
        a.ui.iter().map(cell).collect::<Vec<_>>(),
        b.ui.iter().map(cell).collect::<Vec<_>>(),
        "UI layer is deterministic"
    );
}

#[test]
fn the_snapshot_projects_live_status_chips() {
    let h = harness();
    let mut effects = StatusEffects::new();
    effects.apply_counting(
        "Status_Staggered",
        12,
        Stacking::Stack,
        &[],
        Default::default(),
        3,
        0,
        0,
    );
    {
        let mut broker = h.broker.write().unwrap();
        broker
            .insert_part(
                h.sim.player_entity(),
                PART_STATUS_EFFECTS.to_string(),
                Box::new(effects),
            )
            .expect("write StatusEffects");
    }
    let snap = snapshot::build(&h.sim, &h.world);
    assert_eq!(snap.statuses.len(), 1);
    let chip = &snap.statuses[0];
    assert_eq!(chip.id, "Status_Staggered");
    assert_eq!(chip.stacks, 1);
    assert_eq!(chip.remaining, 12);
    // Reading the snapshot never mutates the store.
    let store = h
        .broker
        .read()
        .unwrap()
        .typed_part::<StatusEffects>(
            h.sim.player_entity(),
            &PART_STATUS_EFFECTS.to_string().into(),
        )
        .cloned()
        .expect("status store");
    let again = snapshot::build(&h.sim, &h.world);
    assert_eq!(again.statuses, snap.statuses);
    assert_eq!(store.stacks("Status_Staggered"), 1);
}

#[test]
fn reading_the_snapshot_does_not_advance_the_clock_or_the_pools() {
    let h = harness();
    let before = (h.sim.ticks(), h.sim.player_turns_public(), sim_hp(&h));
    for _ in 0..3 {
        let _ = snapshot::build(&h.sim, &h.world);
    }
    let after = (h.sim.ticks(), h.sim.player_turns_public(), sim_hp(&h));
    assert_eq!(before, after);
}

#[test]
fn the_frame_draws_the_world_entities_inside_the_viewport() {
    let h = harness();
    let frame = compose_frame(&h);
    let TileVisual::Glyph { ch: player_ch } = h.tiles.get("creature.player").visual;
    let TileVisual::Glyph { ch: goblin_ch } = h.tiles.get("creature.goblin").visual;
    // The player and goblin are drawn at their cells, not just in the log.
    assert_eq!(cell_at(&frame, 1, 1).glyph, h.atlas.slot(player_ch));
    assert_eq!(cell_at(&frame, 3, 1).glyph, h.atlas.slot(goblin_ch));
    // The log column and the HUD panel start where the viewport ends, on the
    // UI profile at their doubled origins.
    assert_eq!(
        ui_cell_at(&frame, dense(layout::LOG_X), 0).glyph,
        h.atlas.slot('┌')
    );
    assert_eq!(
        ui_cell_at(&frame, 0, dense(layout::PANEL_Y)).glyph,
        h.atlas.slot('┌')
    );
    // The world layer never reaches into either region.
    assert!(
        frame
            .world
            .iter()
            .all(|c| c.x < layout::WORLD_W && c.y < layout::WORLD_H)
    );
}

#[test]
fn the_hud_and_log_show_live_values() {
    let mut h = quiet_harness();
    h.sim.submit_action(PlayerAction::Wait).expect("wait");
    let frame = compose_frame(&h);
    let hp = sim_hp(&h);
    let hud = read_row(&frame, &h.atlas, 2, layout::HUD_ROW, 10);
    assert!(
        hud.starts_with(&format!("HP {hp}/")),
        "HUD HP readout: {hp} -> {hud:?}"
    );
    let clock = read_row(&frame, &h.atlas, 86, layout::HUD_ROW, 8);
    assert!(clock.starts_with("turn 1"), "turn clock: {clock:?}");
    let inner = layout::LOG_RECT.inner();
    let last_row = |frame: &Frame, h: &Harness| {
        read_text(
            frame,
            &h.atlas,
            dense(inner.x),
            dense(inner.y + inner.h - 1),
            dense(inner.w),
        )
    };
    // A wait is routine: the raw log grows, the gameplay column stays quiet.
    assert_eq!(
        last_row(&frame, &h).trim(),
        "",
        "routine wait chatter must not reach the log"
    );

    // Step beside the goblin and bump it: the newest player entry is drawn on
    // the column's last interior row.
    h.sim
        .submit_action(PlayerAction::Move { dx: 1, dy: 0 })
        .expect("step");
    h.sim
        .submit_action(PlayerAction::Move { dx: 1, dy: 0 })
        .expect("attack");
    let frame = compose_frame(&h);
    let newest = snapshot::build(&h.sim, &h.world)
        .log_tail
        .last()
        .expect("the attack left a player entry")
        .text
        .clone();
    let drawn = last_row(&frame, &h);
    assert!(
        newest.starts_with(drawn.trim_end()) || drawn.trim_end().starts_with(&newest[..10]),
        "drawn log row {drawn:?} vs player entry {newest:?}"
    );
}

#[test]
fn a_redraw_of_an_unchanged_sim_is_byte_identical() {
    let h = harness();
    let first = compose_frame(&h);
    let second = compose_frame(&h);
    assert_eq!(first.world.len(), second.world.len());
    assert_eq!(first.ui.len(), second.ui.len());
    for (a, b) in first.world.iter().zip(second.world.iter()) {
        assert_eq!(
            (a.x, a.y, a.glyph, a.fg, a.bg),
            (b.x, b.y, b.glyph, b.fg, b.bg)
        );
    }
    for (a, b) in first.ui.iter().zip(second.ui.iter()) {
        assert_eq!(
            (a.x, a.y, a.glyph, a.fg, a.bg),
            (b.x, b.y, b.glyph, b.fg, b.bg)
        );
    }
}

#[test]
fn each_profile_covers_its_own_area_exactly_once() {
    let h = harness();
    let frame = compose_frame(&h);
    // The world pass covers the tile viewport, one instance per tile.
    assert_eq!(
        frame.world.len(),
        (layout::WORLD_W * layout::WORLD_H) as usize
    );
    let mut seen = vec![false; (layout::WORLD_W * layout::WORLD_H) as usize];
    for c in &frame.world {
        assert!(
            c.x < layout::WORLD_W && c.y < layout::WORLD_H,
            "({},{})",
            c.x,
            c.y
        );
        let i = (c.y * layout::WORLD_W + c.x) as usize;
        assert!(!seen[i], "world cell ({},{}) composed twice", c.x, c.y);
        seen[i] = true;
    }
    assert!(
        seen.iter().all(|s| *s),
        "a viewport cell was never composed"
    );

    // The UI pass covers the log column and the HUD panel, nothing else: the
    // world viewport's area of the UI grid stays unwritten so the tile pass
    // shows through.
    let mut seen_ui = vec![false; (UI_W * UI_H) as usize];
    for c in &frame.ui {
        assert!(
            UI_RECT.contains(c.x, c.y),
            "({},{}) escapes the UI grid",
            c.x,
            c.y
        );
        assert!(
            !layout::WORLD_RECT_UI.contains(c.x, c.y),
            "the UI layer must not paint over the world viewport: ({},{})",
            c.x,
            c.y
        );
        let i = (c.y * UI_W + c.x) as usize;
        assert!(!seen_ui[i], "UI cell ({},{}) composed twice", c.x, c.y);
        seen_ui[i] = true;
    }
    for rect in [layout::LOG_RECT_UI, layout::PANEL_RECT_UI] {
        for y in rect.y..rect.y + rect.h {
            for x in rect.x..rect.x + rect.w {
                assert!(seen_ui[(y * UI_W + x) as usize], "({x},{y}) never composed");
            }
        }
    }
}

/// Compose a frame from hand-written log entries, so the message-log layout can
/// be asserted without driving the simulation.
fn compose_log(h: &Harness, entries: Vec<snapshot::LogEntry>) -> Frame {
    let snap = snapshot::UiSnapshot {
        log_tail: entries,
        ..snapshot::UiSnapshot::default()
    };
    shell::compose(&[], &snap, &h.atlas)
}

/// The log column keeps the approved logical width without stealing from the
/// world viewport, and its text area is twice as wide in UI cells.
#[test]
fn the_log_column_is_wider_but_the_world_viewport_is_unchanged() {
    assert_eq!(layout::WORLD_W, 80, "the world viewport keeps its 80 cells");
    assert!(
        (32..=36).contains(&layout::LOG_W),
        "log column {} is outside the approved 32-36 band",
        layout::LOG_W
    );
    assert_eq!(
        layout::LOG_RECT.inner().w,
        32,
        "the log's logical text width"
    );
    assert_eq!(
        dense(layout::LOG_RECT.inner().w),
        64,
        "the log's text width in UI cells"
    );
    assert_eq!(layout::SCREEN_W, layout::WORLD_W + layout::LOG_W);
    assert_eq!(layout::LOG_RECT.x, layout::WORLD_W);

    let h = harness();
    let frame = compose_frame(&h);
    // The log panel's border is where the viewport ends, and reaches the UI
    // grid's edge, so no world cell can leak into the text area.
    assert_eq!(
        ui_cell_at(&frame, dense(layout::LOG_X), 0).glyph,
        h.atlas.slot('┌')
    );
    assert_eq!(
        ui_cell_at(&frame, dense(layout::SCREEN_W) - 1, 0).glyph,
        h.atlas.slot('┐')
    );
}

/// Two long adjacent entries wrap into their own row groups with a blank row
/// between them, and nothing is drawn twice in the log column.
#[test]
fn wrapped_log_entries_are_separated_and_never_overlap() {
    let h = harness();
    let first = snapshot::LogEntry::new(
        MessageKind::Combat,
        "the goblin screams and throws itself at you across the corridor",
    );
    let second = snapshot::LogEntry::new(
        MessageKind::Combat,
        "you strike a glancing blow; the goblin staggers but keeps its feet",
    );
    let frame = compose_log(&h, vec![first.clone(), second.clone()]);
    let inner = layout::LOG_RECT.inner();
    let width = dense(inner.w);

    let rows = shell::log_rows(&[first.clone(), second.clone()], width, inner.h);
    assert!(rows.len() > 2, "both entries wrap: {rows:?}");
    assert_eq!(rows[0].kind, shell::LogRowKind::Entry);
    assert!(
        rows.iter().any(|r| r.kind == shell::LogRowKind::Separator),
        "adjacent entries are separated: {rows:?}"
    );
    assert_eq!(
        rows.iter()
            .filter(|r| r.kind == shell::LogRowKind::Entry)
            .count(),
        2,
        "one first row per entry"
    );

    let top = inner.y + inner.h - rows.len() as u32;
    let mut blank_rows = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let y = top + i as u32;
        let drawn = read_text(&frame, &h.atlas, dense(inner.x), dense(y), width);
        match row.kind {
            shell::LogRowKind::Separator => {
                assert_eq!(drawn.trim(), "", "separator row is blank");
                blank_rows.push(y);
            }
            shell::LogRowKind::Entry => {
                assert_eq!(
                    drawn,
                    format!("{:width$}", row.text, width = width as usize),
                    "entry row"
                );
            }
            shell::LogRowKind::Continuation => {
                assert!(
                    drawn.starts_with("  "),
                    "continuation is indented: {drawn:?}"
                );
                // Dimmed, so a wrapped tail never reads as a fresh entry.
                assert_eq!(
                    ui_cell_at(&frame, dense(inner.x) + 2, dense(y)).fg,
                    panel::DIM
                );
            }
        }
    }
    assert_eq!(
        blank_rows.len(),
        1,
        "exactly one boundary between the entries"
    );
    // The separator sits between the two entries, not at either end.
    assert!(blank_rows[0] > top && blank_rows[0] < top + rows.len() as u32 - 1);

    // The world's terrain glyph never appears inside the log's text area.
    let terrain = h.atlas.slot('.');
    for y in inner.y..inner.y + inner.h {
        for x in inner.x..inner.x + inner.w {
            assert_ne!(
                ui_cell_at(&frame, dense(x), dense(y)).glyph,
                terrain,
                "log cell ({x},{y})"
            );
        }
    }
}

/// A full column keeps the newest entries and drops older ones whole, so the
/// newest message is always the last drawn row.
#[test]
fn the_newest_log_entry_stays_visible_when_the_column_fills_up() {
    let h = harness();
    let entries: Vec<snapshot::LogEntry> = (0..40)
        .map(|i| {
            snapshot::LogEntry::new(
                MessageKind::Combat,
                format!("entry-{i:02} alpha bravo charlie delta echo foxtrot"),
            )
        })
        .collect();
    let frame = compose_log(&h, entries.clone());
    let inner = layout::LOG_RECT.inner();
    let width = dense(inner.w);

    let rows = shell::log_rows(&entries, width, inner.h);
    assert!(
        rows.len() <= inner.h as usize,
        "never more rows than the column has: {} > {}",
        rows.len(),
        inner.h
    );
    let drawn: Vec<String> = (0..inner.h)
        .map(|row| {
            read_text(
                &frame,
                &h.atlas,
                dense(inner.x),
                dense(inner.y + row),
                width,
            )
        })
        .collect();
    let newest_row = drawn.last().expect("a row").clone();
    assert!(
        newest_row.contains("foxtrot"),
        "the newest entry occupies the last row: {newest_row:?}"
    );
    let all = drawn.join("\n");
    assert!(all.contains("entry-39"), "newest entry drawn: {all}");
    assert!(
        !all.contains("entry-00"),
        "the oldest entry is dropped whole"
    );
}
