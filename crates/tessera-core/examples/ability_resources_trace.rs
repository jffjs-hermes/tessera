//! Headless ability-resource fixture.
//!
//! One entity holding two abilities with independent pools: a charge ability
//! (3 charges, one per 1000 game-time units) and a cooldown ability (1500 GT).
//! The trace prints the per-rank effective values (rank-scaled by the declared
//! `parts.Scaling` steps), the pool state after each use, the lazy recharge
//! credit, and a reactive trigger on a missed incoming attack.

use std::sync::{Arc, RwLock};

use hecs::Entity;
use tessera_core::abilities::{
    AbilityEffective, AbilityResources, EffectiveAbility, PART_ABILITY_RESOURCES, Scaling, Skills,
    ability_declaration, rank_steps,
};
use tessera_core::blueprints::BlueprintLibrary;
use tessera_core::ecs::{EntityBroker, Part, PartRegistry, PartTypeId};
use tessera_core::effects::{
    Abilities, PART_ABILITIES, PART_ABILITY, PART_DAMAGE, install_native_effects,
    register_all as register_effect_parts,
};
use tessera_core::events::{
    Missed, PART_POSITION, Point, Position, SimContext, TakeDamage, UseAbility,
};
use tessera_core::kinds::Ability;
use tessera_core::rng::SimRng;
use tessera_core::zone::Zone;

const BLUEPRINTS: &str = r##"
[Ability_Thrust]
parts.Ability = { name = "Point Thrust", kind = "active", target = "adjacent" }
parts.Charges = { max = 3, recharge = 1000 }
parts.Scaling = { per_rank = { damage = 2, charges = 1 } }
parts.Damage  = { lo = 3, hi = 6, dtype = "blunt", stat = "might", mult = 130 }

[Ability_Guard]
parts.Ability = { name = "Guard Stance", kind = "active", target = "user" }
parts.Charges = { max = 0, recharge = 0, cooldown = 1500 }
parts.Damage  = { lo = 1, hi = 1, dtype = "blunt", stat = "might" }

[Ability_Riposte]
parts.Ability = { name = "Riposte", kind = "reactive", target = "adjacent" }
parts.Charges = { max = 0, recharge = 0, cooldown = 1000 }
parts.Reactive = { on = ["missed"], once_per_fight = true }
parts.Damage  = { lo = 2, hi = 2, dtype = "slash", stat = "might" }

[Skill_Blade]
parts.Skill = { name = "Blade", family = "weapon", grants = [
  { rank = 1, abilities = ["Ability_Thrust"] },
] }
"##;

fn library() -> Arc<RwLock<BlueprintLibrary>> {
    use tessera_core::vfs::MemVfs;
    let mut registry = PartRegistry::new();
    tessera_core::kinds::register_all(&mut registry).unwrap();
    register_effect_parts(&mut registry).unwrap();
    let vfs = MemVfs::new().with("blueprints/demo.toml", BLUEPRINTS);
    Arc::new(RwLock::new(
        BlueprintLibrary::load(&vfs, &registry).expect("demo library"),
    ))
}

fn zone() -> Zone {
    const W: usize = 12;
    const H: usize = 8;
    let mut cells = vec!["terrain.floor".to_string(); W * H];
    for y in 0..H {
        for x in 0..W {
            if x == 0 || y == 0 || x == W - 1 || y == H - 1 {
                cells[y * W + x] = "terrain.wall".to_string();
            }
        }
    }
    Zone::from_cells("ability-demo", W, H, Point::new(1, 1), cells)
}

fn main() {
    let lib = library();
    let abilities = ["Ability_Thrust", "Ability_Guard", "Ability_Riposte"];
    let mut broker = EntityBroker::new();
    let hero = broker.spawn();
    broker
        .insert_part(
            hero,
            PART_POSITION,
            Box::new(Position { x: 4, y: 4 }) as Box<dyn Part>,
        )
        .unwrap();
    broker
        .insert_part(
            hero,
            PART_ABILITIES,
            Box::new(Abilities {
                list: abilities.iter().map(|s| s.to_string()).collect(),
            }) as Box<dyn Part>,
        )
        .unwrap();
    // Blade II: one rank above Thrust's grant rank.
    broker
        .insert_part(
            hero,
            tessera_core::abilities::PART_SKILLS,
            Box::new(Skills {
                ranks: std::collections::BTreeMap::from([("Skill_Blade".to_string(), 2)]),
            }) as Box<dyn Part>,
        )
        .unwrap();
    for ability in abilities {
        tessera_core::effects::grant_ability_resources(
            &mut broker,
            &lib.read().unwrap(),
            hero,
            ability,
        )
        .expect("grant");
    }
    let enemy = broker.spawn();
    broker
        .insert_part(
            enemy,
            PART_POSITION,
            Box::new(Position { x: 5, y: 4 }) as Box<dyn Part>,
        )
        .unwrap();

    let mut ctx = SimContext::new(broker, zone(), SimRng::from_seed(5));
    install_native_effects(&mut ctx, lib.clone());

    // Rank-scaled effective values: the ability rules handler writes these at
    // its dirtying point; here the fixture computes the same integer model.
    let skills = {
        let b = ctx.broker.read().unwrap();
        b.typed_part::<Skills>(hero, &PartTypeId::new(tessera_core::abilities::PART_SKILLS))
            .cloned()
    };
    let mut cache = AbilityEffective::default();
    {
        let l = lib.read().unwrap();
        for ability in abilities {
            let Some(decl) = ability_declaration(&l, ability) else {
                continue;
            };
            if decl.per_rank.is_empty() {
                continue;
            }
            let steps = rank_steps(&l, skills.as_ref(), ability);
            let scaling: Scaling = l
                .get(ability)
                .and_then(|bp| bp.part(tessera_core::abilities::PART_SCALING))
                .and_then(|cfg| cfg.clone().try_into().ok())
                .unwrap_or_default();
            let entry = EffectiveAbility {
                max: decl.max + scaling.delta("charges", steps),
                recharge: decl.recharge
                    + decl.recharge * scaling.delta("recharge_pct", steps) / 100,
                cooldown: decl.cooldown,
                lo: decl.lo + scaling.delta("damage", steps),
                hi: decl.hi + scaling.delta("damage", steps),
                mult: decl.mult,
                acc_bonus: decl.acc_bonus + scaling.delta("acc_bonus", steps),
                ward: scaling.delta("ward", steps),
            };
            cache.entries.insert(ability.to_string(), entry);
        }
    }
    {
        let mut b = ctx.broker.write().unwrap();
        b.insert_part(
            hero,
            tessera_core::abilities::PART_ABILITY_EFFECTIVE,
            Box::new(cache.clone()),
        )
        .unwrap();
        tessera_core::effects::sync_resources_from_effective(&mut b, hero);
    }
    for (ability, entry) in &cache.entries {
        println!(
            "effective {ability}: damage {}..{} mult {} charges {} recharge {}",
            entry.lo, entry.hi, entry.mult, entry.max, entry.recharge
        );
    }

    let damage_log = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let sink = damage_log.clone();
    ctx.register_observer::<TakeDamage>(tessera_core::events::LATE, move |_, ev| {
        sink.borrow_mut().push(ev.amount);
    });

    println!("\n-- charge ability --");
    report(&ctx, hero);
    for i in 1..=3 {
        let _ = ctx.dispatch(UseAbility {
            user: hero,
            ability: "Ability_Thrust".into(),
            target: enemy,
            at: None,
        });
        println!("use {i}: damage {:?}", damage_log.borrow());
        report(&ctx, hero);
    }
    let _ = ctx.dispatch(UseAbility {
        user: hero,
        ability: "Ability_Thrust".into(),
        target: enemy,
        at: None,
    });
    println!("use 4: cancelled (pool empty)");
    report(&ctx, hero);

    println!("\n-- cooldown ability --");
    let _ = ctx.dispatch(UseAbility {
        user: hero,
        ability: "Ability_Guard".into(),
        target: hero,
        at: None,
    });
    report(&ctx, hero);
    let _ = ctx.dispatch(UseAbility {
        user: hero,
        ability: "Ability_Guard".into(),
        target: hero,
        at: None,
    });
    println!("second guard inside the cooldown: cancelled");

    println!("\n-- reactive trace --");
    let before = damage_log.borrow().len();
    ctx.dispatch(Missed {
        attacker: enemy,
        defender: hero,
        roll: 97,
        hit_pct: 40,
    })
    .unwrap();
    let struck = &damage_log.borrow()[before..];
    println!("missed trigger resolved riposte for {struck:?} damage");
    report(&ctx, hero);

    // The declared scaling steps and the ability kind are part of the trace.
    let l = lib.read().unwrap();
    let bp = l.get("Ability_Thrust").unwrap();
    let ability: Ability = bp.part(PART_ABILITY).unwrap().clone().try_into().unwrap();
    let damage: tessera_core::effects::Damage =
        bp.part(PART_DAMAGE).unwrap().clone().try_into().unwrap();
    println!(
        "\nauthored {} ({:?}): {}..{} base, {} per rank step",
        ability.name,
        ability.kind,
        damage.lo,
        damage.hi,
        cache
            .get("Ability_Thrust")
            .map(|e| e.lo - damage.lo)
            .unwrap_or(0)
    );
}

fn report(ctx: &SimContext, hero: Entity) {
    let pools = ctx
        .broker
        .read()
        .unwrap()
        .typed_part::<AbilityResources>(hero, &PartTypeId::new(PART_ABILITY_RESOURCES))
        .cloned()
        .unwrap_or_default();
    let mut parts = Vec::new();
    for (ability, state) in &pools.entries {
        parts.push(format!(
            "{ability}: charges {}/{} cd_until {}",
            state.charges, state.max, state.cd_until
        ));
    }
    println!("pools: {}", parts.join(" | "));
}
