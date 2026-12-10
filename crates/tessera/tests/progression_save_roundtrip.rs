//! Save → load round-trip for progression state.
//!
//! The progression parts are whitelisted persistent build state: a snapshot
//! carries experience, points, learned ranks, level and the derived ability
//! state, and a load restores them bit-for-bit, rebuilding the caches. These
//! tests drive the public `Sim::save` / `Sim::load` seams over the shipped
//! content, and pin the format contract (a prior save version is rejected).
//!
//! The round trip also asserts the drawn state survives: the render tile is a
//! world component stamped at spawn, not a packageable part, so a save that
//! restores stats but draws nothing would be a regression a headless stat check
//! cannot see.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use tessera::mods::{Overlay, apply_mod_patches, discover_sources};
use tessera::scripting::ScriptBridge;
use tessera::sim::{RenderTarget, Sim};
use tessera_core::abilities::{AbilityResources, PART_ABILITY_RESOURCES, PART_SKILLS, Skills};
use tessera_core::ecs::{EntityBroker, PartTypeId};
use tessera_core::effects::{Modifiers, PART_STATUS_EFFECTS, StatusEffects};
use tessera_core::events::{PART_HEALTH, PART_POSITION, Point, Position, XpSource};
use tessera_core::kinds::Stacking;
use tessera_core::progression::{PART_PROGRESSION, Progression};
use tessera_core::save::{SAVE_FORMAT_VERSION, SaveError, load_from_bytes, save_to_bytes};
use tessera_core::stats::{AttributeName, Level, PART_LEVEL};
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

fn load_real_content(
    mods_root: &Path,
) -> (
    Arc<World>,
    TileRegistry,
    Arc<RwLock<EntityBroker>>,
    ScriptBridge,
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
    (world, tiles, broker, bridge)
}

fn demo_zone() -> Zone {
    let mut cells = vec!["terrain.floor".to_string(); 12 * 12];
    for y in 0..12 {
        for x in 0..12 {
            if x == 0 || y == 0 || x == 11 || y == 11 {
                cells[y * 12 + x] = "terrain.wall".to_string();
            }
        }
    }
    Zone::from_cells("arena", 12, 12, Point::new(1, 1), cells)
}

struct Fixture {
    world: Arc<World>,
    sim: Sim,
    bridge: ScriptBridge,
}

fn fixture() -> Fixture {
    let (world, _tiles, broker, bridge) = load_real_content(Path::new(MODS));
    let mut b = broker.write().unwrap_or_else(|p| p.into_inner());
    let player = world
        .spawn_blueprint("Player", &mut b)
        .expect("spawn player");
    b.insert_part(
        player,
        PART_POSITION,
        Box::new(Position::from_point(Point::new(2, 2))),
    )
    .expect("set position");
    drop(b);
    let sim = Sim::from_shared(
        broker.clone(),
        Some(bridge.clone()),
        demo_zone(),
        player,
        None,
    );
    Fixture { world, sim, bridge }
}

fn progression(sim: &Sim, entity: hecs::Entity) -> Progression {
    let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<Progression>(entity, &PartTypeId::new(PART_PROGRESSION))
        .cloned()
        .expect("progression part")
}

fn level(sim: &Sim, entity: hecs::Entity) -> i64 {
    let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<Level>(entity, &PartTypeId::new(PART_LEVEL))
        .map(|l| l.level)
        .expect("level part")
}

fn skills(sim: &Sim, entity: hecs::Entity) -> Skills {
    let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<Skills>(entity, &PartTypeId::new(PART_SKILLS))
        .cloned()
        .expect("skills part")
}

fn abilities(sim: &Sim, entity: hecs::Entity) -> Vec<String> {
    let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<tessera_core::effects::Abilities>(
            entity,
            &PartTypeId::new(tessera_core::effects::PART_ABILITIES),
        )
        .map(|a| a.list.clone())
        .expect("abilities part")
}

fn ability_resources(sim: &Sim, entity: hecs::Entity) -> AbilityResources {
    let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<AbilityResources>(entity, &PartTypeId::new(PART_ABILITY_RESOURCES))
        .cloned()
        .expect("ability resources part")
}

fn status_effects(sim: &Sim, entity: hecs::Entity) -> StatusEffects {
    let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<StatusEffects>(entity, &PartTypeId::new(PART_STATUS_EFFECTS))
        .cloned()
        .expect("status effects part")
}

/// Establish the deterministic acceptance build: a Human Knight at level 5 with
/// the four class skills trained to rank III, one attribute spent, a tome read
/// and a live status applied. Every field is non-default so the round trip
/// proves the state is carried, not just present.
fn populated(f: &mut Fixture) -> hecs::Entity {
    let created = f
        .sim
        .create_character(&f.world, "Knight", "Race_Human", Some("might"))
        .expect("create");
    let player = created.entity;
    f.sim
        .award_xp(player, 1000, XpSource::Console)
        .expect("experience");
    for skill in [
        "Skill_Blade",
        "Skill_ShieldCraft",
        "Skill_Bulwark",
        "Skill_Chivalry",
    ] {
        for _ in 0..2 {
            f.sim
                .train_rank(&f.world, "Teacher_MasterBlade", skill)
                .expect("teacher purchase");
        }
    }
    f.sim
        .spend_attribute(AttributeName::Intellect)
        .expect("attribute step");
    f.sim
        .give_console(&f.world, player, "Item_Tome_Basics")
        .expect("give tome");
    f.sim
        .read_tome(&f.world, "Item_Tome_Basics")
        .expect("read tome");
    {
        let mut statuses = StatusEffects::new();
        statuses.apply(
            "Status_Bleed",
            5,
            Stacking::Refresh,
            &["physical".to_string()],
            Modifiers::default(),
        );
        let mut b = f.sim.broker().write().unwrap_or_else(|p| p.into_inner());
        b.insert_part(player, PART_STATUS_EFFECTS, Box::new(statuses))
            .expect("apply status");
    }
    player
}

fn renderables(sim: &Sim) -> Vec<RenderTarget> {
    sim.renderables()
}

#[test]
fn progression_state_round_trips_through_a_save() {
    let mut f = fixture();
    let player = populated(&mut f);

    let pre_progression = progression(&f.sim, player);
    let pre_level = level(&f.sim, player);
    let pre_skills = skills(&f.sim, player);
    let pre_abilities = abilities(&f.sim, player);
    let pre_resources = ability_resources(&f.sim, player);
    let pre_statuses = status_effects(&f.sim, player);
    let pre_render = renderables(&f.sim);

    // The fixture really carries non-default progression state.
    assert_eq!(pre_level, 5);
    assert_eq!(
        pre_progression.xp, 0,
        "level 5 costs exactly the 1000 spent"
    );
    assert_eq!(pre_progression.study_tenths, 4, "one tenth per level");
    assert!(pre_progression.skill_points > 0);
    assert!(pre_resources.entries.contains_key("Ability_SweepingCut"));
    assert!(!pre_render.is_empty(), "the player is drawn");

    let hooks = f.world.save_hooks();
    let data = f.sim.save(&hooks).expect("save");
    assert_eq!(SAVE_FORMAT_VERSION, 5, "the progression snapshot version");
    let bytes = save_to_bytes(&data).expect("encode");

    // The snapshot carries the progression part and never the derived cache.
    let player_bits = player.to_bits().get();
    let saved = load_from_bytes(&bytes).expect("decode");
    let parts = saved
        .entities
        .iter()
        .find(|e| e.bits == player_bits)
        .expect("player snapshot")
        .parts
        .clone();
    let names: Vec<&str> = parts.iter().map(|(n, _)| n.as_str()).collect();
    assert!(
        names.contains(&"Progression"),
        "progression is whitelisted: {names:?}"
    );
    assert!(names.contains(&"Skills"));
    assert!(
        !names.contains(&"Derived"),
        "the cache is rebuilt, never saved"
    );

    let hooks = f.world.save_hooks();
    let loaded = Sim::load(data, demo_zone(), &hooks, Some(f.bridge.clone())).expect("load");
    let player2 = loaded.player_entity();

    assert_eq!(
        progression(&loaded, player2),
        pre_progression,
        "experience and points"
    );
    assert_eq!(level(&loaded, player2), pre_level, "level");
    assert_eq!(skills(&loaded, player2), pre_skills, "learned ranks");
    assert_eq!(
        abilities(&loaded, player2),
        pre_abilities,
        "granted abilities"
    );
    assert_eq!(
        ability_resources(&loaded, player2),
        pre_resources,
        "ability resource pools"
    );
    assert_eq!(
        status_effects(&loaded, player2),
        pre_statuses,
        "live status instances"
    );
    assert_eq!(
        renderables(&loaded),
        pre_render,
        "the drawn state (render tiles) survives the round trip"
    );
}

#[test]
fn save_load_then_purchase_matches_the_pre_save_purchase() {
    let mut f = fixture();
    let player = populated(&mut f);

    // Save the mid-build state, then advance one more rank on the live sim.
    let hooks = f.world.save_hooks();
    let data = f.sim.save(&hooks).expect("save");
    let blade_four = f
        .sim
        .train_rank(&f.world, "Teacher_MasterBlade", "Skill_Blade")
        .expect("Blade IV before the save point");
    let after_live = progression(&f.sim, player);
    let ranks_live = skills(&f.sim, player);

    // Load the pre-purchase snapshot and make the same decision: the committed
    // outcome and the resulting state must be identical.
    let hooks = f.world.save_hooks();
    let mut loaded = Sim::load(data, demo_zone(), &hooks, Some(f.bridge.clone())).expect("load");
    let player2 = loaded.player_entity();
    let blade_four_loaded = loaded
        .train_rank(&f.world, "Teacher_MasterBlade", "Skill_Blade")
        .expect("Blade IV after the load");
    assert_eq!(blade_four_loaded, blade_four, "same purchase decision");
    assert_eq!(
        progression(&loaded, player2),
        after_live,
        "same budget after"
    );
    assert_eq!(skills(&loaded, player2), ranks_live, "same ranks after");
}

/// A prior save version is rejected as `UnsupportedVersion` — the named
/// pre-release contract, not a silent load that would drop the progression
/// part.
#[test]
fn prior_version_saves_are_rejected() {
    let mut f = fixture();
    let _player = populated(&mut f);
    let hooks = f.world.save_hooks();
    let data = f.sim.save(&hooks).expect("save");
    let mut bytes = save_to_bytes(&data).expect("encode");

    // Rewind the format-version field to the previous version. The header is
    // `TESS <u32 LE version> <u32 LE length> <frame>`.
    bytes[4..8].copy_from_slice(&4u32.to_le_bytes());
    match load_from_bytes(&bytes) {
        Err(SaveError::UnsupportedVersion { found, supported }) => {
            assert_eq!(found, 4);
            assert_eq!(supported, SAVE_FORMAT_VERSION);
        }
        other => panic!("expected UnsupportedVersion for a prior save, got {other:?}"),
    }
}
