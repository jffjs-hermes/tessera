//! The blueprint identity resolver against the shipped content.
//!
//! The debug tooling fingerprints a live entity by the render tile stamped from
//! its blueprint (`parts.Render.tile`). That mapping is only sound when one
//! tile belongs to one blueprint, so this test pins both halves:
//!
//! - the shipped content (base + every mod, patches applied) loads cleanly and
//!   no two loaded blueprints claim the same tile; and
//! - the console `entities` resolver names the shipped player, the demo goblin,
//!   and each shipped campaign creature correctly after a live spawn — the
//!   failure a duplicate tile would hide.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use tessera::devtools::console::{self, ConsoleContext, ConsoleOutcome};
use tessera::mods::{Overlay, apply_mod_patches, discover_sources};
use tessera::scripting::ScriptBridge;
use tessera::sim::Sim;
use tessera_core::ecs::EntityBroker;
use tessera_core::events::{PART_POSITION, Point, Position};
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
        .register_part::<tessera_core::events::Position>(PART_POSITION)
        .expect("register Position");
    world
        .register_part::<tessera_core::turns::ActorEnergy>(tessera_core::turns::PART_ENERGY)
        .expect("register ActorEnergy");
    world
        .register_part::<tessera_core::events::Health>(tessera_core::events::PART_HEALTH)
        .expect("register Health");
}

/// Load the shipped content exactly as the binary does (base + every mod under
/// `MODS`, scripts synced, blueprints resolved, then per-mod patches applied).
fn load_shipped() -> (
    Arc<World>,
    TileRegistry,
    Arc<RwLock<EntityBroker>>,
    ScriptBridge,
) {
    let sources = discover_sources(Path::new(MODS)).expect("discover mods");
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
            let source = overlay.read_to_string(&path).expect("read script");
            bridge
                .load(&path, &path, &source)
                .unwrap_or_else(|e| panic!("loading script {path}: {e}"));
        }
    }
    bridge.sync_schemas(&mut world).expect("sync schemas");
    world.load(&overlay).expect("shipped content must load");
    apply_mod_patches(&world, &registry).expect("apply mod patches");
    let world = Arc::new(world);
    bridge.set_world(world.clone());
    (world, tiles, broker, bridge)
}

fn spawn_at(world: &World, broker: &mut EntityBroker, bp: &str, x: i32, y: i32) -> hecs::Entity {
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
    let (w, h) = (16usize, 16usize);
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

/// Every authored blueprint's `parts.Render.tile`, in sorted id order.
fn authored_tiles(world: &World) -> Vec<(String, String)> {
    let lib = world.library().read().unwrap_or_else(|p| p.into_inner());
    let mut out = Vec::new();
    for id in lib.ids() {
        let Some(bp) = lib.get(id) else { continue };
        if let Some(tile) = bp
            .part("Render")
            .and_then(|v| v.get("tile"))
            .and_then(|v| v.as_str())
        {
            out.push((id.clone(), tile.to_string()));
        }
    }
    out
}

#[test]
fn shipped_content_has_one_blueprint_per_render_tile() {
    let (world, _tiles, _broker, _bridge) = load_shipped();

    let authored = authored_tiles(&world);
    assert!(
        authored.len() >= 6,
        "the shipped set includes the player, the goblin family and the campaign creatures: {authored:?}"
    );

    let mut by_tile: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (id, tile) in &authored {
        by_tile.entry(tile.as_str()).or_default().push(id.as_str());
    }
    let duplicates: Vec<_> = by_tile
        .iter()
        .filter(|(_, ids)| ids.len() > 1)
        .map(|(tile, ids)| (*tile, ids.clone()))
        .collect();
    assert!(
        duplicates.is_empty(),
        "each live-entity blueprint needs its own tile: {duplicates:?}"
    );

    // Patches change tiles too, and the sample mod moves the demo goblin to its
    // own recolor id — that move must also stay collision-free.
    let lib = world.library().read().unwrap_or_else(|p| p.into_inner());
    let goblin_tile = lib
        .get("Goblin")
        .and_then(|bp| bp.part("Render"))
        .and_then(|v| v.get("tile"))
        .and_then(|v| v.as_str());
    assert_eq!(
        goblin_tile,
        Some("creature.goblin.angry"),
        "the sample mod's Goblin recolor still lands"
    );
}

#[test]
fn resolver_names_the_shipped_player_and_every_campaign_creature() {
    let (world, _tiles, broker, bridge) = load_shipped();

    // The shipped demo pair plus one of every campaign/sample creature.
    let spawned: Vec<(&str, hecs::Entity)> = {
        let mut b = broker.write().unwrap_or_else(|p| p.into_inner());
        let mut v = Vec::new();
        for (i, bp) in [
            "Player",
            "Goblin",
            "Zapper",
            "Bogling",
            "Knight",
            "GoblinRaider",
        ]
        .iter()
        .enumerate()
        {
            v.push((*bp, spawn_at(&world, &mut b, bp, 2 + i as i32, 2)));
        }
        v
    };

    let mut sim = Sim::from_shared(broker, Some(bridge), arena(), spawned[0].1, None);
    let dir = std::env::temp_dir().join(format!("tessera-resolver-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp save dir");
    let hooks = world.save_hooks();
    let ctx = ConsoleContext {
        world: &world,
        save_hooks: &hooks,
        save_dir: &dir,
    };
    let text = match console::execute(&mut sim, &ctx, console::ConsoleCommand::Entities) {
        ConsoleOutcome::Ok(t) => t,
        other => panic!("entities failed: {other:?}"),
    };

    let mut rows: BTreeMap<u64, String> = BTreeMap::new();
    for line in text.lines() {
        let id: u64 = line
            .split_whitespace()
            .next()
            .and_then(|t| t.parse().ok())
            .unwrap_or_else(|| panic!("unexpected entities row: {line}"));
        rows.insert(id, line.to_string());
    }

    for (bp, entity) in &spawned {
        let id = tessera::scripting::entity_to_id(*entity);
        let line = rows
            .get(&id)
            .unwrap_or_else(|| panic!("{bp} missing from entities: {text}"));
        let resolved = line.split_whitespace().nth(1).expect("blueprint column");
        assert_eq!(
            resolved, *bp,
            "resolver named the wrong blueprint for a spawned {bp}: {line}"
        );
    }
}

#[test]
fn duplicate_tile_in_a_content_fixture_is_rejected() {
    // Non-vacuity: the same authored set that loads when every blueprint owns a
    // tile is refused, by name, the moment a second blueprint claims one.
    let mut world = World::new();
    register_parts(&mut world);
    let vfs = tessera_core::vfs::MemVfs::new().with(
        "blueprints/creatures.toml",
        r##"
[Humanoid]
parts.Render = { tile = "creature.humanoid" }

[Goblin]
inherits = "Humanoid"
parts.Render = { tile = "creature.goblin" }

[Zapper]
inherits = "Goblin"
parts.Render = { tile = "creature.goblin" }
"##,
    );
    let err = world
        .load(&vfs)
        .expect_err("duplicate tile must be rejected");
    let text = err.to_string();
    assert!(text.contains("render tile collision"), "{text}");
    assert!(text.contains("'creature.goblin'"), "{text}");
    assert!(text.contains("'Goblin'"), "{text}");
    assert!(text.contains("'Zapper'"), "{text}");
}
