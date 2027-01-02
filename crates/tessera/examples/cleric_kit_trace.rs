//! Headless Cleric kit trace: Mend, Warding Light, Smite, Renewal, save/load.
//!
//! Loads the shipped content pack, spawns the level-3 `Cleric` blueprint (the
//! position restore table's reference build) beside two raiders, and walks the
//! kit through the native resolution path with `Sim::use_ability_now` for the
//! casts the trace controls directly and the goblin's own turn for the incoming
//! hit the ward has to absorb. The trace prints, in order:
//!
//! - the rank-scaled effective numbers the ability rules handler wrote;
//! - Mend at low HP (applied heal, overheal clamp, charge pool);
//! - Warding Light (absorbs) and the goblin blow the pool eats;
//! - Smite (holy damage through the damage chain, charges);
//! - Renewal (the regeneration window and its ticks);
//! - the three kit metric channels (healing applied, ward absorbed, holy
//!   damage dealt) as this trace's own totals;
//! - a save, a load, and the equality of the two states.
//!
//! Deterministic: fixed seed, integer arithmetic, one line per observation.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use tessera::mods::{Overlay, apply_mod_patches, discover_sources};
use tessera::scripting::ScriptBridge;
use tessera::sim::{KitMetrics, PlayerAction, Sim};
use tessera_core::abilities::{
    AbilityEffective, AbilityResources, PART_ABILITY_EFFECTIVE, PART_ABILITY_RESOURCES, Skills,
};
use tessera_core::ecs::{EntityBroker, Part, PartTypeId};
use tessera_core::effects::{PART_DERIVED, PART_STATUS_EFFECTS, StatusEffects};
use tessera_core::events::{Health, PART_HEALTH, PART_POSITION, Point, Position};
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
    const W: usize = 20;
    const H: usize = 12;
    let mut cells = vec!["terrain.floor".to_string(); W * H];
    for y in 0..H {
        for x in 0..W {
            if x == 0 || y == 0 || x == W - 1 || y == H - 1 {
                cells[y * W + x] = "terrain.wall".to_string();
            }
        }
    }
    Zone::from_cells("cleric-trace", W, H, Point::new(1, 1), cells)
}

fn spawn_at(world: &World, broker: &mut EntityBroker, bp: &str, x: i32, y: i32) -> hecs::Entity {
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

fn hp(broker: &RwLock<EntityBroker>, e: hecs::Entity) -> i32 {
    broker
        .read()
        .unwrap()
        .typed_part::<Health>(e, &PartTypeId::new(PART_HEALTH))
        .expect("health")
        .hp
}

fn max_hp(broker: &RwLock<EntityBroker>, e: hecs::Entity) -> i32 {
    broker
        .read()
        .unwrap()
        .typed_part::<tessera_core::effects::Derived>(e, &PartTypeId::new(PART_DERIVED))
        .and_then(|d| d.values.get("max_hp").copied())
        .map(|v| v as i32)
        .expect("derived max_hp")
}

fn set_hp(broker: &RwLock<EntityBroker>, e: hecs::Entity, value: i32) {
    broker
        .write()
        .unwrap()
        .insert_part(
            e,
            PART_HEALTH,
            Box::new(Health { hp: value }) as Box<dyn Part>,
        )
        .expect("write health");
}

fn charges(broker: &RwLock<EntityBroker>, e: hecs::Entity, ability: &str) -> i64 {
    broker
        .read()
        .unwrap()
        .typed_part::<AbilityResources>(e, &PartTypeId::new(PART_ABILITY_RESOURCES))
        .and_then(|p| p.state(ability).map(|s| s.charges))
        .expect("pool")
}

fn ward_pool(broker: &RwLock<EntityBroker>, e: hecs::Entity) -> i64 {
    broker
        .read()
        .unwrap()
        .typed_part::<StatusEffects>(e, &PartTypeId::new(PART_STATUS_EFFECTS))
        .map(|s| s.instances("Status_Warded").iter().map(|i| i.value).sum())
        .unwrap_or(0)
}

fn live(broker: &RwLock<EntityBroker>, e: hecs::Entity, status: &str) -> bool {
    broker
        .read()
        .unwrap()
        .typed_part::<StatusEffects>(e, &PartTypeId::new(PART_STATUS_EFFECTS))
        .is_some_and(|s| s.has(status))
}

fn metrics(sim: &Sim) -> KitMetrics {
    sim.kit_metrics_public()
}

fn print_metrics(label: &str, sim: &Sim) {
    let m = metrics(sim);
    println!(
        "{label}: heal_applied={} ward_absorbed={} holy_damage={}",
        m.heal_applied, m.ward_absorbed, m.holy_damage
    );
}

fn main() {
    let data = data_root();
    let (world, broker, bridge) = load_world(&data);
    let (cleric, raider) = {
        let mut b = broker.write().unwrap();
        let cleric = spawn_at(&world, &mut b, "Cleric", 5, 5);
        let raider = spawn_at(&world, &mut b, "GoblinRaider", 6, 5);
        (cleric, raider)
    };
    let hooks = world.save_hooks();
    let mut sim = Sim::from_shared(
        broker.clone(),
        Some(bridge.clone()),
        open_room(),
        cleric,
        None,
    );
    sim.reseed(5);
    sim.schedule_actor(raider).expect("schedule raider");

    // ---- the build and its rank-scaled numbers -------------------------
    let skills = {
        let b = broker.read().unwrap();
        b.typed_part::<Skills>(
            cleric,
            &PartTypeId::new(tessera_core::abilities::PART_SKILLS),
        )
        .cloned()
        .expect("skills")
    };
    println!(
        "ranks: restoration={} aegis={} radiance={} devotion={}",
        skills.rank("Skill_Restoration"),
        skills.rank("Skill_Aegis"),
        skills.rank("Skill_Radiance"),
        skills.rank("Skill_Devotion")
    );
    let cache = {
        let b = broker.read().unwrap();
        b.typed_part::<AbilityEffective>(cleric, &PartTypeId::new(PART_ABILITY_EFFECTIVE))
            .cloned()
            .expect("effective cache")
    };
    for ability in [
        "Ability_Mend",
        "Ability_WardingLight",
        "Ability_Smite",
        "Ability_BlindingFlash",
        "Ability_Renewal",
        "Ability_Blessing",
        "Ability_ConsecratedWeapon",
    ] {
        // The declared pool/resource row straight out of content.
        let (max, recharge, cooldown) = {
            let lib = world.library().read().expect("library lock");
            let bp = lib.get(ability).expect("ability blueprint");
            match bp.part("Charges") {
                Some(cfg) => {
                    let charges: tessera_core::effects::Charges =
                        cfg.clone().try_into().expect("charges payload");
                    (charges.max, charges.recharge, charges.cooldown)
                }
                None => (0, 0, 0),
            }
        };
        match cache.get(ability) {
            Some(e) => println!(
                "declared {ability}: charges {max} recharge {recharge} cooldown {cooldown} | cache charges {} recharge {} cooldown {} damage {}..{} mult {} acc {} ward {}",
                e.max, e.recharge, e.cooldown, e.lo, e.hi, e.mult, e.acc_bonus, e.ward
            ),
            None => println!(
                "declared {ability}: charges {max} recharge {recharge} cooldown {cooldown} | no rank scaling"
            ),
        }
    }
    println!("max_hp={}", max_hp(&broker, cleric));
    print_metrics("after spawn", &sim);

    // ---- Mend: applied heal, the clamp at max HP, the charge pool ------
    println!("\n-- Mend (35% of max HP, clamped at the ceiling) --");
    let top = max_hp(&broker, cleric);
    set_hp(&broker, cleric, 1);
    let before = hp(&broker, cleric);
    let resolved = sim
        .use_ability_now("Ability_Mend", cleric, None)
        .expect("mend");
    println!(
        "use 1: resolved={resolved} hp {} -> {} charges={}",
        before,
        hp(&broker, cleric),
        charges(&broker, cleric, "Ability_Mend")
    );
    // A second cast from a nearly full bar shows the clamp: the requested 35%
    // is cut to the headroom, so the metric counts only what was restored.
    set_hp(&broker, cleric, top - 2);
    let before = hp(&broker, cleric);
    let resolved = sim
        .use_ability_now("Ability_Mend", cleric, None)
        .expect("mend again");
    println!(
        "use 2 (near full): resolved={resolved} hp {} -> {} charges={}",
        before,
        hp(&broker, cleric),
        charges(&broker, cleric, "Ability_Mend")
    );

    // ---- Warding Light: the absorb pool, then the blow it eats ---------
    println!("\n-- Warding Light (absorb pool, spent before HP) --");
    let resolved = sim
        .use_ability_now("Ability_WardingLight", cleric, None)
        .expect("ward");
    println!(
        "first use: resolved={resolved} warded={} pool={} charges={}",
        live(&broker, cleric, "Status_Warded"),
        ward_pool(&broker, cleric),
        charges(&broker, cleric, "Ability_WardingLight")
    );
    set_hp(&broker, cleric, top);
    let raid_before = hp(&broker, cleric);
    // Let the raider's own turn resolve: it steps into contact and strikes,
    // and the pool eats the hit before HP does.
    for _ in 0..4 {
        sim.policy_turn().expect("raider turn");
        if hp(&broker, cleric) < raid_before || ward_pool(&broker, cleric) < 8 {
            break;
        }
    }
    println!(
        "after the raider's turn: hp {} -> {} pool_left={}",
        raid_before,
        hp(&broker, cleric),
        ward_pool(&broker, cleric)
    );
    print_metrics("after the ward", &sim);

    // ---- Smite: holy damage through the chain --------------------------
    println!("\n-- Smite (holy, ignores armor, four charges) --");
    let raider_hp = hp(&broker, raider);
    let resolved = sim
        .use_ability_now("Ability_Smite", raider, Some(Point::new(6, 5)))
        .expect("smite");
    println!(
        "use 1: resolved={resolved} raider hp {} -> {} charges={}",
        raider_hp,
        hp(&broker, raider),
        charges(&broker, cleric, "Ability_Smite")
    );

    // ---- Renewal: the regeneration window and its ticks ----------------
    println!("\n-- Renewal (regeneration window, flat cooldown) --");
    // Clear the field first: the raider's tuned profile can drop a 1 HP Cleric
    // in a single blow, and a Death respawn would replace the handle this
    // demonstration is reading. With no enemy in contact the ticks below show
    // the regeneration window itself, deterministically.
    sim.despawn_entity(raider).expect("clear the raider");
    set_hp(&broker, cleric, 1);
    let resolved = sim
        .use_ability_now("Ability_Renewal", cleric, None)
        .expect("renewal");
    println!(
        "use: resolved={resolved} regenerating={}",
        live(&broker, cleric, "Status_Regenerating")
    );
    for turn in 1..=4 {
        let before = hp(&broker, cleric);
        sim.submit_action(PlayerAction::Wait).expect("wait");
        println!(
            "tick {turn}: hp {} -> {} regenerating={}",
            before,
            hp(&broker, cleric),
            live(&broker, cleric, "Status_Regenerating")
        );
    }
    print_metrics("after the renewal", &sim);

    // ---- save / load equality ------------------------------------------
    println!("\n-- save / load --");
    let saved_hp = hp(&broker, cleric);
    let saved_charges = [
        charges(&broker, cleric, "Ability_Mend"),
        charges(&broker, cleric, "Ability_WardingLight"),
        charges(&broker, cleric, "Ability_Smite"),
    ];
    let saved_statuses = {
        let b = broker.read().unwrap();
        b.typed_part::<StatusEffects>(cleric, &PartTypeId::new(PART_STATUS_EFFECTS))
            .cloned()
            .unwrap_or_default()
    };
    let saved_metrics = metrics(&sim);
    println!(
        "saved metrics: heal_applied={} ward_absorbed={} holy_damage={}",
        saved_metrics.heal_applied, saved_metrics.ward_absorbed, saved_metrics.holy_damage
    );
    let data = sim.save(&hooks).expect("save");
    let clock = data.clock;
    let bytes = tessera_core::save::save_to_bytes(&data).expect("encode");
    println!("saved {} bytes at clock {clock}", bytes.len());

    let decoded = tessera_core::save::load_from_bytes(&bytes).expect("decode");
    let mut loaded = Sim::load(decoded, open_room(), &hooks, Some(bridge.clone())).expect("load");
    let reloaded = loaded.player_entity();
    let loaded_charges = [
        charges(&broker, reloaded, "Ability_Mend"),
        charges(&broker, reloaded, "Ability_WardingLight"),
        charges(&broker, reloaded, "Ability_Smite"),
    ];
    let loaded_statuses = {
        let b = broker.read().unwrap();
        b.typed_part::<StatusEffects>(reloaded, &PartTypeId::new(PART_STATUS_EFFECTS))
            .cloned()
            .unwrap_or_default()
    };
    let loaded_metrics = metrics(&loaded);
    let hp_equal = hp(&broker, reloaded) == saved_hp;
    let charges_equal = loaded_charges == saved_charges;
    let statuses_equal = loaded_statuses == saved_statuses;
    println!(
        "loaded hp={} (saved {saved_hp}) charges={:?} (saved {:?})",
        hp(&broker, reloaded),
        loaded_charges,
        saved_charges
    );
    println!("save/load equality: hp={hp_equal} charges={charges_equal} statuses={statuses_equal}");
    // The metric channels tally what one sim resolved, so a loaded sim starts
    // its own count at zero (they are read-outs, never saved state) and starts
    // moving again as the restored window keeps ticking.
    println!(
        "loaded metrics (fresh tally): heal_applied={} ward_absorbed={} holy_damage={}",
        loaded_metrics.heal_applied, loaded_metrics.ward_absorbed, loaded_metrics.holy_damage
    );
    let before = hp(&broker, reloaded);
    loaded
        .submit_action(PlayerAction::Wait)
        .expect("resumed wait");
    let resumed_metrics = metrics(&loaded);
    println!(
        "resume: hp {} -> {} heal_applied={}",
        before,
        hp(&broker, reloaded),
        resumed_metrics.heal_applied
    );

    println!("\n-- event log tail --");
    for line in sim.log().iter().rev().take(6).rev() {
        println!("{line}");
    }

    assert!(
        hp_equal && charges_equal && statuses_equal,
        "the save/load round trip diverged"
    );
    assert!(
        resumed_metrics.heal_applied > loaded_metrics.heal_applied,
        "the restored regeneration window did not resume ticking"
    );
    println!("cleric_kit_trace: ok");
}
