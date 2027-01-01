//! Scripted divine progression demo: create, inspect, train, tick, save/load.
//!
//! Loads the shipped content pack and walks a caster through the divine
//! progression path, printing one line per observation:
//!
//! 1. create a Cleric and inspect the kit (equipment, carried items) and the
//!    four rank-I skills with the abilities they grant;
//! 2. train Restoration and Radiance to rank III through the divine tutor,
//!    which is where the Renewal and Consecrated Weapon windows arrive;
//! 3. cast-aritmetic: apply the Renewal window by hand at one point of health
//!    and wait turns, printing the health the heal-over-time ticks restore;
//! 4. save, load, and print the trace comparison of ranks, abilities, charge
//!    pools and live status state.
//!
//! Deterministic: fixed seed, integer arithmetic, one line per observation.
//! Run with `cargo run -p tessera --example cleric_progression_trace`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use tessera::mods::{Overlay, apply_mod_patches, discover_sources};
use tessera::scripting::ScriptBridge;
use tessera::sim::{PlayerAction, Sim};
use tessera_core::abilities::{AbilityResources, PART_ABILITY_RESOURCES, PART_SKILLS, Skills};
use tessera_core::ecs::{EntityBroker, PartTypeId};
use tessera_core::effects::{
    Abilities, Derived, Modifiers, PART_ABILITIES, PART_DERIVED, PART_STATUS_EFFECTS, StatusEffects,
};
use tessera_core::events::{Health, PART_HEALTH, PART_POSITION, Point, Position, XpSource};
use tessera_core::items::{Equipment, Inventory, PART_EQUIPMENT, PART_INVENTORY};
use tessera_core::kinds::Status;
use tessera_core::vfs::{DirVfs, Vfs};
use tessera_core::world::{RenderTile, World};
use tessera_core::zone::Zone;

fn data_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data")
}

fn load_world(data: &Path) -> (Arc<World>, Arc<RwLock<EntityBroker>>, ScriptBridge) {
    let sources = discover_sources(&data.join("mods")).expect("discover mods");
    let registry = tessera_mods::ModRegistry::build(sources).expect("mod registry");
    let overlay = Overlay::new(Box::new(DirVfs::new(data.join("base"))), &registry);
    let broker = Arc::new(RwLock::new(EntityBroker::new()));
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
            let src = overlay.read_to_string(&path).expect("read script");
            bridge.load(&path, &path, &src).expect("load script");
        }
    }
    bridge.sync_schemas(&mut world).expect("sync schemas");
    world.load(&overlay).expect("load blueprints");
    apply_mod_patches(&world, &registry).expect("apply patches");
    let world = Arc::new(world);
    bridge.set_world(world.clone());
    (world, broker, bridge)
}

fn open_room() -> Zone {
    const W: usize = 16;
    const H: usize = 12;
    let mut cells = vec!["terrain.floor".to_string(); W * H];
    for y in 0..H {
        for x in 0..W {
            if x == 0 || y == 0 || x == W - 1 || y == H - 1 {
                cells[y * W + x] = "terrain.wall".to_string();
            }
        }
    }
    Zone::from_cells("divine-trace", W, H, Point::new(1, 1), cells)
}

fn skills_of(sim: &Sim, e: hecs::Entity) -> Skills {
    sim.broker()
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .typed_part::<Skills>(e, &PartTypeId::new(PART_SKILLS))
        .cloned()
        .unwrap_or_default()
}

fn abilities_of(sim: &Sim, e: hecs::Entity) -> Vec<String> {
    sim.broker()
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .typed_part::<Abilities>(e, &PartTypeId::new(PART_ABILITIES))
        .map(|a| a.list.clone())
        .unwrap_or_default()
}

fn resources_of(sim: &Sim, e: hecs::Entity) -> AbilityResources {
    sim.broker()
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .typed_part::<AbilityResources>(e, &PartTypeId::new(PART_ABILITY_RESOURCES))
        .cloned()
        .unwrap_or_default()
}

fn statuses_of(sim: &Sim, e: hecs::Entity) -> StatusEffects {
    sim.broker()
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .typed_part::<StatusEffects>(e, &PartTypeId::new(PART_STATUS_EFFECTS))
        .cloned()
        .unwrap_or_default()
}

fn hp_of(sim: &Sim, e: hecs::Entity) -> i32 {
    sim.broker()
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .typed_part::<Health>(e, &PART_HEALTH.into())
        .map(|h| h.hp)
        .unwrap_or(0)
}

fn max_hp_of(sim: &Sim, e: hecs::Entity) -> i64 {
    sim.broker()
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .typed_part::<Derived>(e, &PartTypeId::new(PART_DERIVED))
        .and_then(|d| d.values.get("max_hp").copied())
        .unwrap_or(0)
}

fn set_hp(sim: &Sim, e: hecs::Entity, hp: i32) {
    let mut broker = sim.broker().write().unwrap_or_else(|p| p.into_inner());
    broker
        .insert_part(e, PART_HEALTH, Box::new(Health { hp }))
        .expect("write health");
}

/// Stamp the declared window onto the caster: window length, tick interval and
/// payload all come from the status blueprint.
fn apply_window(world: &World, sim: &Sim, e: hecs::Entity, status_id: &str, value: i64) {
    let lib = world.library().read().expect("library lock");
    let bp = lib.get(status_id).expect("status blueprint");
    let decl: Status = bp
        .part("Status")
        .expect("status part")
        .clone()
        .try_into()
        .expect("status payload");
    let modifiers: Modifiers = bp
        .part("Modifiers")
        .map(|cfg| cfg.clone().try_into().expect("modifiers"))
        .unwrap_or_default();
    drop(lib);
    let mut store = statuses_of(sim, e);
    store.apply_counting(
        status_id,
        decl.duration,
        decl.stacking,
        &decl.tags,
        modifiers,
        decl.max_stacks,
        value,
        decl.tick,
    );
    sim.broker()
        .write()
        .unwrap_or_else(|p| p.into_inner())
        .insert_part(e, PART_STATUS_EFFECTS, Box::new(store))
        .expect("write status store");
}

fn main() {
    let data = data_root();
    let (world, broker, bridge) = load_world(&data);
    let player = {
        let mut b = broker.write().unwrap_or_else(|p| p.into_inner());
        let e = world
            .spawn_blueprint("Player", &mut b)
            .expect("spawn player");
        b.insert_part(
            e,
            PART_POSITION,
            Box::new(Position::from_point(Point::new(2, 2))),
        )
        .expect("position");
        e
    };
    let mut sim = Sim::from_shared(
        broker.clone(),
        Some(bridge.clone()),
        open_room(),
        player,
        None,
    );
    sim.reseed(7);

    println!("== create ==");
    let created = sim
        .create_character(&world, "Cleric", "Race_Human", Some("will"))
        .expect("create Cleric Human");
    let caster = created.entity;
    println!(
        "class={} race={} level={} hp={}/{} points={}",
        created.blueprint,
        created.race,
        created.level,
        created.hp,
        created.max_hp,
        created.skill_points
    );
    println!("attributes={:?}", created.attributes);

    println!("== kit ==");
    {
        let lib = world.library().read().expect("library lock");
        let equipment: Equipment = {
            let b = sim.broker().read().unwrap_or_else(|p| p.into_inner());
            b.typed_part::<Equipment>(caster, &PartTypeId::new(PART_EQUIPMENT))
                .cloned()
                .unwrap_or_default()
        };
        for (slot, item) in equipment.iter() {
            if item.is_empty() {
                continue;
            }
            let name = lib
                .get(item)
                .map(|bp| bp.id.clone())
                .unwrap_or_else(|| "<missing>".to_string());
            println!("equipped {:?}={}", slot, name);
        }
        let inventory: Inventory = {
            let b = sim.broker().read().unwrap_or_else(|p| p.into_inner());
            b.typed_part::<Inventory>(caster, &PartTypeId::new(PART_INVENTORY))
                .cloned()
                .unwrap_or_default()
        };
        println!("carried={:?}", inventory.items);
    }

    println!("== starting kit ==");
    for (skill, rank) in &created.skills {
        println!("skill {skill}={rank}");
    }
    for ability in &created.abilities {
        println!("granted {ability}");
    }

    println!("== training ==");
    sim.award_xp(caster, 1000, XpSource::Console)
        .expect("experience");
    for skill in ["Skill_Restoration", "Skill_Radiance"] {
        for step in 1..=2 {
            let gain = sim
                .train_rank(&world, "Teacher_DivineTutor", skill)
                .expect("teacher purchase");
            println!(
                "train {skill} -> rank {} cost {} granted {:?}",
                gain.rank, gain.cost, gain.granted
            );
            let _ = step;
        }
    }
    println!("ranks={:?}", skills_of(&sim, caster).ranks);
    println!("abilities={:?}", abilities_of(&sim, caster));

    println!("== renewal tick ==");
    let max_hp = max_hp_of(&sim, caster);
    set_hp(&sim, caster, 1);
    apply_window(&world, &sim, caster, "Status_Regenerating", 0);
    let per_tick = (max_hp * 4 / 100).max(1);
    println!("max_hp={max_hp} per_tick={per_tick} hp_start=1");
    for turn in 1..=6 {
        let before = hp_of(&sim, caster);
        sim.submit_action(PlayerAction::Wait)
            .expect("wait resolves");
        println!(
            "turn {turn}: hp {} -> {} regenerating={}",
            before,
            hp_of(&sim, caster),
            statuses_of(&sim, caster).has("Status_Regenerating")
        );
    }

    println!("== save / load ==");
    let hooks = world.save_hooks();
    let before_ranks = skills_of(&sim, caster);
    let before_abilities = abilities_of(&sim, caster);
    let before_resources = resources_of(&sim, caster);
    let before_statuses = statuses_of(&sim, caster);
    let before_hp = hp_of(&sim, caster);
    let data = sim.save(&hooks).expect("save");
    let clock = data.clock;
    let saved = tessera_core::save::save_to_bytes(&data).expect("encode");
    println!("saved {} bytes at clock {clock}", saved.len());

    let decoded = tessera_core::save::load_from_bytes(&saved).expect("decode");
    let mut loaded = Sim::load(decoded, open_room(), &hooks, Some(bridge.clone())).expect("load");
    let reloaded = loaded.player_entity();
    println!(
        "loaded hp={} (saved {}) ranks_match={} abilities_match={} resources_match={} statuses_match={}",
        hp_of(&loaded, reloaded),
        before_hp,
        skills_of(&loaded, reloaded) == before_ranks,
        abilities_of(&loaded, reloaded) == before_abilities,
        resources_of(&loaded, reloaded) == before_resources,
        statuses_of(&loaded, reloaded) == before_statuses
    );

    // The ticks resume from the restored window: the saved instance keeps its
    // remaining duration and interval, so continuing the clock heals on the
    // same cadence.
    let resumed_before = hp_of(&loaded, reloaded);
    loaded
        .submit_action(PlayerAction::Wait)
        .expect("resumed wait");
    println!(
        "resume: hp {} -> {} regenerating={}",
        resumed_before,
        hp_of(&loaded, reloaded),
        statuses_of(&loaded, reloaded).has("Status_Regenerating")
    );

    let consistent = hp_of(&loaded, reloaded) >= resumed_before
        && skills_of(&loaded, reloaded) == before_ranks
        && abilities_of(&loaded, reloaded) == before_abilities;
    println!("trace consistent: {consistent}");
    assert!(consistent, "the save/load round trip diverged");
}
