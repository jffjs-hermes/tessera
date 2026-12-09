//! Headless Knight kit trace: Blade and Shield Craft at the reference ranks.
//!
//! Loads the shipped content pack, spawns the `Knight` blueprint (Blade II,
//! Shield Craft III) beside two raiders, and walks the kit through the native
//! resolution path with `Sim::use_ability_now`. The trace prints, in order:
//!
//! - the rank-scaled effective numbers the ability rules handler wrote;
//! - a Sweeping Cut over the neighbours (target trace + hit trace);
//! - a Shield Bash (hit / status / push + the charge pool);
//! - a Point Thrust and an emptied pool (`cancelled` on the fourth use);
//! - Raise Shield applied, its live cooldown refusing a second use
//!   (the cancelled stance case), and the stance refusing movement.
//!
//! Deterministic: fixed seed, integer arithmetic, one line per observation.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use tessera::mods::{Overlay, apply_mod_patches, discover_sources};
use tessera::scripting::ScriptBridge;
use tessera::sim::{PlayerAction, Sim};
use tessera_core::abilities::{
    AbilityEffective, AbilityResources, PART_ABILITY_EFFECTIVE, PART_ABILITY_RESOURCES, Skills,
};
use tessera_core::combat::Combat;
use tessera_core::ecs::{EntityBroker, Part, PartTypeId};
use tessera_core::effects::{PART_STATUS_EFFECTS, StatusEffects};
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
    Zone::from_cells("knight-trace", W, H, Point::new(1, 1), cells)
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

/// Grant one extra ability beyond the build's rank table (the reference Knight
/// is Blade II, so the Blade III area sweep is added for the area trace).
fn grant_extra(world: &World, broker: &mut EntityBroker, e: hecs::Entity, ability: &str) {
    let mut list = broker
        .typed_part::<tessera_core::effects::Abilities>(
            e,
            &PartTypeId::new(tessera_core::effects::PART_ABILITIES),
        )
        .cloned()
        .unwrap_or_default();
    list.list.push(ability.to_string());
    broker
        .insert_part(
            e,
            tessera_core::effects::PART_ABILITIES,
            Box::new(list) as Box<dyn Part>,
        )
        .unwrap();
    let lib = world.library().read().expect("library lock");
    tessera_core::effects::grant_ability_resources(broker, &lib, e, ability).expect("grant");
}

fn hp(broker: &RwLock<EntityBroker>, e: hecs::Entity) -> i32 {
    broker
        .read()
        .unwrap()
        .typed_part::<Health>(e, &PartTypeId::new(PART_HEALTH))
        .expect("health")
        .hp
}

fn charges(broker: &RwLock<EntityBroker>, e: hecs::Entity, ability: &str) -> i64 {
    broker
        .read()
        .unwrap()
        .typed_part::<AbilityResources>(e, &PartTypeId::new(PART_ABILITY_RESOURCES))
        .and_then(|p| p.state(ability).map(|s| s.charges))
        .expect("pool")
}

fn pos(broker: &RwLock<EntityBroker>, e: hecs::Entity) -> (i32, i32) {
    let b = broker.read().unwrap();
    let p = b
        .typed_part::<Position>(e, &PartTypeId::new(PART_POSITION))
        .expect("position");
    (p.x, p.y)
}

fn live(broker: &RwLock<EntityBroker>, e: hecs::Entity, status: &str) -> bool {
    broker
        .read()
        .unwrap()
        .typed_part::<StatusEffects>(e, &PartTypeId::new(PART_STATUS_EFFECTS))
        .is_some_and(|s| s.has(status))
}

fn main() {
    let data = data_root();
    let (world, broker, bridge) = load_world(&data);
    let mut b = broker.write().unwrap();
    let knight = spawn_at(&world, &mut b, "Knight", 5, 5);
    let raider_a = spawn_at(&world, &mut b, "Goblin", 6, 5);
    let raider_b = spawn_at(&world, &mut b, "Goblin", 5, 6);
    // The area sweep is Blade III content; grant it explicitly so the trace can
    // show the multi-target resolution at the reference build's ranks.
    grant_extra(&world, &mut b, knight, "Ability_SweepingCut");
    drop(b);

    let mut sim = Sim::from_shared(
        broker.clone(),
        Some(bridge),
        open_room(),
        knight,
        Some(raider_a),
    );

    // The skill ranks the build owns and the rank-scaled numbers the rules
    // handler wrote into the native cache.
    let skills = {
        let b = broker.read().unwrap();
        b.typed_part::<Skills>(
            knight,
            &PartTypeId::new(tessera_core::abilities::PART_SKILLS),
        )
        .cloned()
        .expect("skills")
    };
    println!(
        "ranks: blade={} shield_craft={}",
        skills.rank("Skill_Blade"),
        skills.rank("Skill_ShieldCraft")
    );
    let cache = {
        let b = broker.read().unwrap();
        b.typed_part::<AbilityEffective>(knight, &PartTypeId::new(PART_ABILITY_EFFECTIVE))
            .cloned()
            .expect("effective cache")
    };
    for ability in [
        "Ability_ShieldBash",
        "Ability_PointThrust",
        "Ability_Riposte",
        "Ability_RaiseShield",
    ] {
        if let Some(e) = cache.get(ability) {
            println!(
                "effective {ability}: damage {}..{} mult {} max {} recharge {} cooldown {} acc {}",
                e.lo, e.hi, e.mult, e.max, e.recharge, e.cooldown, e.acc_bonus
            );
        }
    }

    println!("\n-- Sweeping Cut (area radius 1, targets in cell order) --");
    println!(
        "before: knight at {:?}, raiders hp {} / {} at {:?} / {:?}",
        pos(&broker, knight),
        hp(&broker, raider_a),
        hp(&broker, raider_b),
        pos(&broker, raider_a),
        pos(&broker, raider_b)
    );
    let resolved = sim
        .use_ability_now("Ability_SweepingCut", raider_a, None)
        .expect("sweep");
    println!(
        "resolved={resolved} charges={} raider hp {} / {}",
        charges(&broker, knight, "Ability_SweepingCut"),
        hp(&broker, raider_a),
        hp(&broker, raider_b)
    );

    println!("\n-- Shield Bash (charge pool, blunt hit, stagger, push) --");
    let resolved = sim
        .use_ability_now("Ability_ShieldBash", raider_a, None)
        .expect("bash");
    println!(
        "resolved={resolved} charges={} raider hp={} staggered={} pushed_to={:?}",
        charges(&broker, knight, "Ability_ShieldBash"),
        hp(&broker, raider_a),
        live(&broker, raider_a, "Status_Staggered"),
        pos(&broker, raider_a)
    );

    println!("\n-- Point Thrust (three charges, 130%, +15 accuracy) --");
    for n in 1..=4 {
        let resolved = sim
            .use_ability_now("Ability_PointThrust", raider_b, None)
            .expect("thrust");
        println!(
            "use {n}: resolved={resolved} charges={} raider hp={}",
            charges(&broker, knight, "Ability_PointThrust"),
            hp(&broker, raider_b)
        );
    }

    println!("\n-- Raise Shield (stance, cooldown, refused move) --");
    let resolved = sim
        .use_ability_now("Ability_RaiseShield", knight, None)
        .expect("raise");
    let block = {
        let b = broker.read().unwrap();
        b.typed_part::<Combat>(knight, &PartTypeId::new(tessera_core::combat::PART_COMBAT))
            .map(|c| c.block)
            .unwrap_or(0)
    };
    println!(
        "first use: resolved={resolved} raised={} block={block}",
        live(&broker, knight, "Status_Raised")
    );
    let resolved = sim
        .use_ability_now("Ability_RaiseShield", knight, None)
        .expect("raise again");
    println!("second use inside the cooldown: resolved={resolved} (cancelled)");
    let before = pos(&broker, knight);
    let report = sim
        .submit_action(PlayerAction::Move { dx: 0, dy: -1 })
        .expect("move");
    println!(
        "move under the stance: charged={} at {:?} (was {:?})",
        report.charged,
        pos(&broker, knight),
        before
    );

    println!("\n-- event log tail --");
    for line in sim.log().iter().rev().take(6).rev() {
        println!("{line}");
    }
}
