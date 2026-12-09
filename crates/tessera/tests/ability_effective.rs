//! End-to-end ability scaling through the real script bridge.
//!
//! The ability rules handler (`rules/abilities.luau`) computes the per-rank
//! effective cache from the authored declaration at the sim's declared
//! dirtying point; the native resolver then reads that cache and resolves the
//! use without any script call.

use std::sync::{Arc, RwLock};

use hecs::Entity;
use tessera::scripting::ScriptBridge;
use tessera::sim::{PlayerAction, Sim};
use tessera_core::abilities::{
    AbilityEffective, AbilityResources, PART_ABILITY_EFFECTIVE, PART_ABILITY_RESOURCES,
};
use tessera_core::ecs::{EntityBroker, Part, PartTypeId};
use tessera_core::events::{PART_POSITION, Point, Position};
use tessera_core::vfs::{MemVfs, Vfs};
use tessera_core::world::World;
use tessera_core::zone::Zone;

const BLUEPRINTS: &str = r##"
[Ability]
parts.Ability = { name = "Ability", kind = "active", target = "adjacent" }

[Ability_Thrust]
inherits = "Ability"
parts.Ability = { name = "Point Thrust", kind = "active", target = "adjacent" }
parts.Charges = { max = 3, recharge = 1000 }
parts.Scaling = { per_rank = { damage = 2, charges = 1, recharge_pct = -10 } }
parts.Damage  = { lo = 3, hi = 6, dtype = "blunt", stat = "might", mult = 130 }

[Skill_Blade]
parts.Skill = { name = "Blade", family = "weapon", grants = [
  { rank = 1, abilities = ["Ability_Thrust"] },
] }

[Hero]
parts.Health  = { hp = 50 }
parts.Abilities = { list = ["Ability_Thrust"] }
parts.Skills = { ranks = { Skill_Blade = 2 } }

[Target]
parts.Health = { hp = 50 }
"##;

fn zone() -> Zone {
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
    Zone::from_cells("ability-bridge", W, H, Point::new(1, 1), cells)
}

fn build_world(bridge: &ScriptBridge) -> World {
    let mut world = World::new();
    world
        .register_component::<tessera_core::world::RenderTile>("Render")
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
    bridge
        .sync_schemas(&mut world)
        .expect("sync script schemas");
    world
}

#[test]
fn the_rules_handler_writes_the_cache_and_native_resolution_reads_it() {
    let vfs = MemVfs::new()
        .with(
            "scripts/rules/stats.luau",
            include_str!("../../../data/base/scripts/rules/stats.luau"),
        )
        .with(
            "scripts/rules/abilities.luau",
            include_str!("../../../data/base/scripts/rules/abilities.luau"),
        )
        .with("blueprints/abilities.toml", BLUEPRINTS);
    let broker: Arc<RwLock<EntityBroker>> = Arc::new(RwLock::new(EntityBroker::new()));
    let bridge = ScriptBridge::new(broker.clone());
    let mut world = build_world(&bridge);
    for path in vfs.list("scripts").expect("list scripts") {
        if path.ends_with(".luau") {
            let src = vfs.read_to_string(&path).expect("read script");
            bridge.load(&path, &path, &src).expect("load script");
        }
    }
    println!(
        "abilities handler: {}",
        bridge.has_event_handler("RecomputeAbilities")
    );
    bridge.sync_schemas(&mut world).expect("sync schemas");
    world.load(&vfs).expect("load blueprints");
    let world = Arc::new(world);
    bridge.set_world(world.clone());

    let (hero, target) = {
        let mut b = broker.write().unwrap_or_else(|p| p.into_inner());
        let hero = world.spawn_blueprint("Hero", &mut b).expect("hero");
        b.insert_part(
            hero,
            PART_POSITION,
            Box::new(Position { x: 5, y: 5 }) as Box<dyn Part>,
        )
        .unwrap();
        let target = world.spawn_blueprint("Target", &mut b).expect("target");
        b.insert_part(
            target,
            PART_POSITION,
            Box::new(Position { x: 6, y: 5 }) as Box<dyn Part>,
        )
        .unwrap();
        (hero, target)
    };
    let mut sim = Sim::from_shared(broker.clone(), Some(bridge), zone(), hero, Some(target));

    let cache = sim
        .broker()
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .typed_part::<AbilityEffective>(hero, &PartTypeId::new(PART_ABILITY_EFFECTIVE))
        .cloned()
        .expect("effective cache written by the rules handler");
    let entry = cache.get("Ability_Thrust").cloned().expect("thrust entry");
    assert_eq!((entry.lo, entry.hi), (5, 8), "damage += 2 per rank");
    assert_eq!(entry.max, 4, "charges += 1 per rank");
    assert_eq!(entry.recharge, 900, "recharge 10% faster");
    assert_eq!(entry.mult, 130);

    // Native resolution reads the cache: the Bash action spends one charge and
    // resolves the scaled strike.
    let before = {
        let b = sim.broker().read().unwrap_or_else(|p| p.into_inner());
        b.typed_part::<AbilityResources>(hero, &PartTypeId::new(PART_ABILITY_RESOURCES))
            .and_then(|p| p.state("Ability_Thrust").cloned())
            .expect("pool")
    };
    assert_eq!(before.charges, 4, "the pool grew with the scaled max");
    sim.submit_action(PlayerAction::Bash).expect("thrust");
    let after = {
        let b = sim.broker().read().unwrap_or_else(|p| p.into_inner());
        b.typed_part::<AbilityResources>(hero, &PartTypeId::new(PART_ABILITY_RESOURCES))
            .and_then(|p| p.state("Ability_Thrust").cloned())
            .expect("pool")
    };
    assert_eq!(after.charges, 3, "one charge spent on the native use");
    // The scaled damage range lands in the event log (5..=8 at 130% -> 6..=10).
    let log = sim.log().join("\n");
    assert!(log.contains("EVENT UseAbility"), "{log}");
    let amount: i32 = log
        .lines()
        .find_map(|line| {
            line.strip_prefix("EVENT TakeDamage")
                .and_then(|rest| rest.split("amount=").nth(1))
                .and_then(|n| n.split_whitespace().next())
                .and_then(|n| n.parse().ok())
        })
        .unwrap_or_else(|| panic!("no damage event in {log}"));
    assert!((6..=10).contains(&amount), "scaled damage was {amount}");
    let _hero: Entity = hero;
}
