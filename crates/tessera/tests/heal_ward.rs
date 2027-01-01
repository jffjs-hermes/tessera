//! Warded status content, end to end through the real content stack.
//!
//! The campaign mod ships `Status_Warded` as declarative data: a refresh
//! window whose instance `value` is the absorb pool consumed by the native
//! damage applicator. This test loads that content through the real mods
//! overlay and pins the authored declaration the native ward seam reads.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use tessera::mods::{Overlay, apply_mod_patches, discover_sources};
use tessera::scripting::ScriptBridge;
use tessera_core::ecs::EntityBroker;
use tessera_core::effects::{StatusEffects, WARD_TAG};
use tessera_core::events::{Health, PART_HEALTH, PART_POSITION, Position};
use tessera_core::kinds::{Stacking, Status};
use tessera_core::vfs::{DirVfs, Vfs};
use tessera_core::world::{RenderTile, World};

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
        .register_part::<Health>(PART_HEALTH)
        .expect("register Health");
}

fn load_content_world() -> Arc<World> {
    let sources = discover_sources(Path::new(MODS)).expect("discover mods");
    let registry = tessera_mods::ModRegistry::build(sources).expect("mod registry");
    let base_vfs = DirVfs::new(PathBuf::from(BASE));
    let overlay = Overlay::new(Box::new(base_vfs), &registry);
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
    Arc::new(world)
}

fn library_part<T: serde::de::DeserializeOwned + std::fmt::Debug + 'static>(
    world: &World,
    id: &str,
    part: &str,
) -> T {
    let lib = world.library().read().expect("library lock");
    let bp = lib.get(id).unwrap_or_else(|| panic!("blueprint '{id}'"));
    bp.part(part)
        .unwrap_or_else(|| panic!("'{id}' has no parts.{part}"))
        .clone()
        .try_into()
        .unwrap_or_else(|e| panic!("'{id}' parts.{part} does not parse: {e}"))
}

#[test]
fn campaign_warded_status_declares_the_absorb_window() {
    let world = load_content_world();
    let warded: Status = library_part(&world, "Status_Warded", "Status");
    assert_eq!(warded.name, "Warded");
    assert_eq!(warded.duration, 800, "the absorb window is 800 game-time");
    assert_eq!(warded.stacking, Stacking::Refresh, "a recast refreshes");
    assert!(
        warded.tags.iter().any(|t| t == WARD_TAG),
        "the native ward seam is tag-driven: {warded:?}"
    );
    assert!(
        warded.tags.iter().any(|t| t == "buff"),
        "the absorb is a self-buff tag: {warded:?}"
    );
    assert!(
        !warded.toughness_shortens,
        "a self-buff is not shortened by Toughness"
    );
    assert_eq!(warded.max_stacks, 0, "ward pools do not stack-count");

    let lib = world.library().read().expect("library lock");
    let bp = lib.get("Status_Warded").expect("Status_Warded blueprint");
    assert!(
        bp.part("Modifiers").is_none(),
        "the pool rides the instance value, not a stat modifier"
    );
}

#[test]
fn ward_pool_rides_the_persisted_status_value_without_a_save_change() {
    // The pool is the already-persisted `StatusInstance.value`: applying a
    // ward with a pool and saving is covered by the status store's existing
    // round trip; here we pin that the store reads the pool back by tag.
    let world = load_content_world();
    let warded: Status = library_part(&world, "Status_Warded", "Status");
    let mut store = StatusEffects::new();
    store.apply_counting(
        "Status_Warded",
        800,
        warded.stacking,
        &warded.tags,
        Default::default(),
        warded.max_stacks,
        8,
        0,
    );
    assert_eq!(store.value("Status_Warded"), 8);
}
