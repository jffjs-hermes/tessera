//! The divine ability set, end to end through the shipped content stack.
//!
//! These tests drive the public Sim seam over the real base + campaign content,
//! so the numbers asserted here are the numbers the running console resolves:
//! the seven authored ability rows and their pinned charges/cooldowns, the
//! authored relation policy (self-only refusals, hostile area bursts), the
//! armor-defeating holy strike, and the mace-training rule that removes the
//! untrained accuracy penalty for a wielder with the Radiance rank.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use hecs::Entity;
use tessera::mods::{Overlay, apply_mod_patches, discover_sources};
use tessera::scripting::ScriptBridge;
use tessera::sim::Sim;
use tessera_core::abilities::{AbilityResources, PART_ABILITY_RESOURCES};
use tessera_core::combat::{Combat, DamageType, PART_COMBAT, PART_WEAPON, Weapon};
use tessera_core::ecs::{EntityBroker, Part, PartTypeId};
use tessera_core::effects::{
    Abilities, PART_ABILITIES, PART_DAMAGE, PART_EFFECT, PART_STATUS_EFFECTS, StatusEffects,
};
use tessera_core::events::{Health, PART_HEALTH, PART_POSITION, Point, Position, SimContext};
use tessera_core::items::{PART_WEAPON as PART_ITEM_WEAPON, Weapon as ItemWeapon};
use tessera_core::kinds::Ability;
use tessera_core::rng::SimRng;
use tessera_core::targeting::{PART_TARGET_POLICY, RelationKind, TargetPolicy};
use tessera_core::tiles::TileRegistry;
use tessera_core::vfs::{DirVfs, Vfs};
use tessera_core::world::{RenderTile, World};
use tessera_core::zone::Zone;

const BASE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/base");
const MODS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/mods");

/// The seven playable abilities and the numbers the content pins for each.
const ABILITIES: &[(&str, i64, i64, i64)] = &[
    ("Ability_Mend", 3, 2500, 0),
    ("Ability_WardingLight", 2, 2000, 0),
    ("Ability_Renewal", 0, 0, 3500),
    ("Ability_Smite", 4, 700, 0),
    ("Ability_BlindingFlash", 0, 0, 2000),
    ("Ability_ConsecratedWeapon", 0, 0, 1500),
    ("Ability_Blessing", 0, 0, 3000),
];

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
    /// Kept so a test can re-dispatch through the same script host when needed.
    #[allow(dead_code)]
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

fn has_part(world: &World, id: &str, part: &str) -> bool {
    world
        .library()
        .read()
        .expect("library lock")
        .get(id)
        .is_some_and(|bp| bp.part(part).is_some())
}

/// Spawn the campaign raider on a cell with a live body.
fn spawn_raider(f: &Fixture, x: i32, y: i32) -> Entity {
    let mut broker = f.sim.broker().write().unwrap_or_else(|p| p.into_inner());
    let e = f
        .world
        .spawn_blueprint("GoblinRaider", &mut broker)
        .expect("spawn raider");
    broker
        .insert_part(
            e,
            PART_POSITION,
            Box::new(Position::from_point(Point::new(x, y))) as Box<dyn Part>,
        )
        .expect("position");
    broker
        .insert_part(e, PART_HEALTH, Box::new(Health { hp: 34 }) as Box<dyn Part>)
        .expect("health");
    e
}

fn health_of(f: &Fixture, entity: Entity) -> i32 {
    f.sim
        .broker()
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .typed_part::<Health>(entity, &PART_HEALTH.into())
        .map(|h| h.hp)
        .unwrap_or(0)
}

fn statuses_of(f: &Fixture, entity: Entity) -> StatusEffects {
    f.sim
        .broker()
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .typed_part::<StatusEffects>(entity, &PartTypeId::new(PART_STATUS_EFFECTS))
        .cloned()
        .unwrap_or_default()
}

fn resources_of(f: &Fixture, entity: Entity) -> AbilityResources {
    f.sim
        .broker()
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .typed_part::<AbilityResources>(entity, &PartTypeId::new(PART_ABILITY_RESOURCES))
        .cloned()
        .unwrap_or_default()
}

fn create_cleric(f: &mut Fixture) -> Entity {
    f.sim
        .create_character(&f.world, "Cleric", "Race_Dwarf", None)
        .expect("create Cleric Dwarf")
        .entity
}

/// Grant one ability outside the creation preset (the later-rank windows), the
/// same seam the skill grant table uses: the ownership list plus the stamped
/// pool from the ability's own declaration.
fn grant(f: &Fixture, entity: Entity, ability: &str) {
    let mut broker = f.sim.broker().write().unwrap_or_else(|p| p.into_inner());
    let mut list = broker
        .typed_part::<Abilities>(entity, &PartTypeId::new(PART_ABILITIES))
        .cloned()
        .unwrap_or_default();
    if !list.list.iter().any(|a| a == ability) {
        list.list.push(ability.to_string());
    }
    broker
        .insert_part(entity, PART_ABILITIES, Box::new(list))
        .expect("ability list");
    let lib = f.world.library().read().unwrap_or_else(|p| p.into_inner());
    tessera_core::effects::grant_ability_resources(&mut broker, &lib, entity, ability)
        .expect("grant ability");
}

// ---------------------------------------------------------------------------
// Content: the seven rows and their pinned numbers
// ---------------------------------------------------------------------------

#[test]
fn campaign_declares_the_seven_ability_rows_with_pinned_limits() {
    let (world, _tiles, _broker, _bridge) = load_real_content(Path::new(MODS));
    for &(id, max, recharge, cooldown) in ABILITIES {
        assert!(
            world.library().read().expect("library").get(id).is_some(),
            "{id} exists"
        );
        let charges = library_part::<tessera_core::effects::Charges>(&world, id, "Charges");
        assert_eq!(
            (charges.max, charges.recharge),
            (max, recharge),
            "{id} pool"
        );
        assert_eq!(charges.cooldown, cooldown, "{id} cooldown");
        // Every row is an active ability with an authored relation policy.
        let ability = library_part::<Ability>(&world, id, "Ability");
        assert!(
            !ability.name.is_empty() && ability.name != "Ability",
            "{id} carries its own display name"
        );
        assert!(
            has_part(&world, id, PART_TARGET_POLICY),
            "{id} declares a policy"
        );
        let policy = library_part::<TargetPolicy>(&world, id, PART_TARGET_POLICY);
        let expected = match id {
            "Ability_Smite" | "Ability_BlindingFlash" => RelationKind::Hostile,
            _ => RelationKind::Actor,
        };
        assert_eq!(policy.relation, expected, "{id} relation");
    }

    // Smite: line range 5, holy, armor-defeating.
    let smite = library_part::<Ability>(&world, "Ability_Smite", "Ability");
    assert_eq!(
        smite.target,
        tessera_core::kinds::AbilityTarget::Line { range: 5 }
    );
    let damage =
        library_part::<tessera_core::effects::Damage>(&world, "Ability_Smite", PART_DAMAGE);
    assert_eq!(damage.dtype, "holy");
    assert_eq!((damage.lo, damage.hi), (8, 10));
    assert_eq!(damage.stat, "will");
    assert!(damage.ignores_ac, "the strike bypasses armor and block");

    // Blinding Flash: the existing point-area mode at radius one, the existing
    // blind window at the pinned potency.
    let flash = library_part::<Ability>(&world, "Ability_BlindingFlash", "Ability");
    assert_eq!(
        flash.target,
        tessera_core::kinds::AbilityTarget::Area { radius: 1 }
    );
    let effect =
        library_part::<tessera_core::effects::Effect>(&world, "Ability_BlindingFlash", PART_EFFECT);
    assert_eq!(effect.applies, vec!["Status_Blinded".to_string()]);
    assert_eq!(effect.potency, 75);

    // Blessing: the accuracy buff only, no resistance terms anywhere on the
    // ability (the declared fear/curse note stays inert).
    let blessing =
        library_part::<tessera_core::effects::Effect>(&world, "Ability_Blessing", PART_EFFECT);
    assert_eq!(blessing.applies, vec!["Status_Blessing".to_string()]);
    assert!(!has_part(&world, "Ability_Blessing", "Modifiers"));
    assert!(!has_part(&world, "Ability_Blessing", "Resist"));
}

#[test]
fn radiance_rank_one_trains_the_mace_for_melee_blows() {
    let mut f = fixture();
    let cleric = create_cleric(&mut f);

    // The skill declares the family it trains, from which rank.
    let training =
        library_part::<tessera_core::combat::Training>(&f.world, "Skill_Radiance", "Training");
    assert_eq!(training.categories, vec!["mace".to_string()]);
    assert_eq!(training.rank, 1, "radiance rank I trains the mace");

    // The item and the resolved wielded profile both claim that family.
    let item = library_part::<ItemWeapon>(&f.world, "Item_Mace", PART_ITEM_WEAPON);
    assert_eq!(item.category, "mace");
    let wielded = f
        .sim
        .broker()
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .typed_part::<Weapon>(cleric, &PartTypeId::new(PART_WEAPON))
        .cloned()
        .expect("the created caster carries a wielded profile");
    assert_eq!(wielded.category, "mace");

    // The created caster holds the rank, so the family is trained and no
    // untrained penalty is owed. A read-only context over the same store gives
    // the native rule its two inputs.
    let library = f.world.library().clone();
    let ctx = SimContext::shared(f.sim.broker().clone(), demo_zone(), SimRng::from_seed(7));
    let lib = library.read().unwrap_or_else(|p| p.into_inner());
    assert!(
        tessera_core::combat::trained_in(&ctx, cleric, "mace", &lib),
        "a Radiance-trained caster is trained with the mace"
    );
    assert_eq!(
        tessera_core::combat::untrained_penalty(&ctx, cleric, &wielded, Some(&lib)),
        0
    );
}

// ---------------------------------------------------------------------------
// Behavior: refusals, the armor-defeating strike, the area burst, exhaustion
// ---------------------------------------------------------------------------

#[test]
fn self_only_abilities_refuse_a_foreign_target() {
    let mut f = fixture();
    let cleric = create_cleric(&mut f);
    let raider = spawn_raider(&f, 6, 2);
    // The rank-III windows are not part of the creation preset; grant them so
    // every self-only row is covered.
    grant(&f, cleric, "Ability_Renewal");
    grant(&f, cleric, "Ability_ConsecratedWeapon");

    for ability in [
        "Ability_Mend",
        "Ability_WardingLight",
        "Ability_Renewal",
        "Ability_ConsecratedWeapon",
        "Ability_Blessing",
    ] {
        let refused = f
            .sim
            .use_ability_now(ability, raider, None)
            .expect("dispatch");
        assert!(!refused, "{ability} refuses a foreign target");
        let allowed = f
            .sim
            .use_ability_now(ability, cleric, None)
            .expect("dispatch");
        assert!(allowed, "{ability} resolves on the caster itself");
        // Clear the cooldown the successful use started, so the next row's
        // refusal is not masked by a live cooldown.
        {
            let mut broker = f.sim.broker().write().unwrap_or_else(|p| p.into_inner());
            if let Some(pools) = broker.typed_part_mut::<AbilityResources>(
                cleric,
                &PartTypeId::new(PART_ABILITY_RESOURCES),
            ) && let Some(state) = pools.state_mut(ability)
            {
                state.cd_until = 0;
            }
        }
    }
}

#[test]
fn smite_lands_through_armor_and_block_but_keeps_resistance() {
    let mut f = fixture();
    let cleric = create_cleric(&mut f);
    let raider = spawn_raider(&f, 5, 2);
    {
        // A raised shield plus holy resistance: an ordinary strike would be
        // blocked (90%) or shrugged off, the armor-defeating strike is not.
        let mut broker = f.sim.broker().write().unwrap_or_else(|p| p.into_inner());
        broker
            .insert_part(
                raider,
                PART_COMBAT,
                Box::new(Combat {
                    block: 90,
                    resist: std::collections::BTreeMap::from([(DamageType::Holy, 50)]),
                    threshold: std::collections::BTreeMap::new(),
                }) as Box<dyn Part>,
            )
            .expect("combat cache");
    }
    let before = health_of(&f, raider);
    let resolved = f
        .sim
        .use_ability_now("Ability_Smite", raider, Some(Point::new(5, 2)))
        .expect("dispatch");
    assert!(resolved, "the holy strike resolves at range 3");
    let after = health_of(&f, raider);
    let dealt = before - after;
    // Will 13 -> +1; 8..=10 + 1 = 9..=11; halved by 50% holy resistance.
    assert!(
        (4..=5).contains(&dealt),
        "expected 4..=5 holy damage after resistance, dealt {dealt}"
    );
    assert!(
        !f.sim.log.iter().any(|line| line.contains("EVENT Blocked")),
        "no block step runs for the armor-defeating strike"
    );
    assert_eq!(
        resources_of(&f, cleric)
            .state("Ability_Smite")
            .map(|s| s.charges),
        Some(3),
        "one use spends one of the four charges"
    );
}

#[test]
fn blinding_flash_covers_the_radius_one_footprint_only() {
    let mut f = fixture();
    let cleric = create_cleric(&mut f);
    grant(&f, cleric, "Ability_BlindingFlash");
    let near = spawn_raider(&f, 6, 2);
    let neighbour = spawn_raider(&f, 6, 3);
    let far = spawn_raider(&f, 9, 2);

    let resolved = f
        .sim
        .use_ability_now("Ability_BlindingFlash", near, Some(Point::new(6, 2)))
        .expect("dispatch");
    assert!(resolved, "the burst resolves over the aim footprint");
    assert!(statuses_of(&f, near).has("Status_Blinded"));
    assert!(statuses_of(&f, neighbour).has("Status_Blinded"));
    assert!(
        !statuses_of(&f, far).has("Status_Blinded"),
        "radius 1 does not reach"
    );
    assert!(
        !statuses_of(&f, cleric).has("Status_Blinded"),
        "never the caster"
    );
}

#[test]
fn an_exhausted_pool_and_a_live_cooldown_refuse_the_use() {
    let mut f = fixture();
    let cleric = create_cleric(&mut f);

    // Mend: three charges, no recharge in the same instant.
    for expected in [true, true, true, false] {
        let resolved = f
            .sim
            .use_ability_now("Ability_Mend", cleric, None)
            .expect("dispatch");
        assert_eq!(resolved, expected, "Mend charge gate");
    }

    // Renewal: a flat cooldown window.
    grant(&f, cleric, "Ability_Renewal");
    assert!(
        f.sim
            .use_ability_now("Ability_Renewal", cleric, None)
            .expect("dispatch")
    );
    assert!(
        !f.sim
            .use_ability_now("Ability_Renewal", cleric, None)
            .expect("dispatch"),
        "a live cooldown refuses the second use"
    );
}

// ---------------------------------------------------------------------------
// The headless demonstration: all seven abilities, refusals and exhaustion
// ---------------------------------------------------------------------------

#[test]
fn deterministic_trace_exercises_all_seven_abilities() {
    let mut f = fixture();
    let cleric = create_cleric(&mut f);
    let raider = spawn_raider(&f, 5, 2);
    let bystander = spawn_raider(&f, 5, 3);
    grant(&f, cleric, "Ability_Renewal");
    grant(&f, cleric, "Ability_ConsecratedWeapon");
    grant(&f, cleric, "Ability_BlindingFlash");
    let mut trace: Vec<String> = Vec::new();

    // Mend heals the caster.
    let used = f
        .sim
        .use_ability_now("Ability_Mend", cleric, None)
        .expect("mend");
    f.sim.log.clear();
    trace.push(format!("Mend self resolved={used}"));

    // Warding Light stamps the absorb pool on the caster.
    let used = f
        .sim
        .use_ability_now("Ability_WardingLight", cleric, None)
        .expect("ward");
    f.sim.log.clear();
    trace.push(format!("WardingLight self resolved={used}"));

    // Renewal opens the heal-over-time window.
    let used = f
        .sim
        .use_ability_now("Ability_Renewal", cleric, None)
        .expect("renewal");
    f.sim.log.clear();
    trace.push(format!("Renewal self resolved={used}"));

    // Smite strikes down the ray.
    let used = f
        .sim
        .use_ability_now("Ability_Smite", raider, Some(Point::new(5, 2)))
        .expect("smite");
    f.sim.log.clear();
    trace.push(format!(
        "Smite line resolved={used} raider_hp={}",
        health_of(&f, raider)
    ));

    // Blinding Flash covers the aim footprint.
    let used = f
        .sim
        .use_ability_now("Ability_BlindingFlash", raider, Some(Point::new(5, 2)))
        .expect("flash");
    f.sim.log.clear();
    trace.push(format!(
        "BlindingFlash area resolved={used} blinded={}",
        statuses_of(&f, raider).has("Status_Blinded")
            && statuses_of(&f, bystander).has("Status_Blinded")
    ));

    // Consecrated Weapon and Blessing are the caster's windows.
    let weapon_buff = f
        .sim
        .use_ability_now("Ability_ConsecratedWeapon", cleric, None)
        .expect("consecrate");
    f.sim.log.clear();
    trace.push(format!("ConsecratedWeapon self resolved={weapon_buff}"));
    let blessing = f
        .sim
        .use_ability_now("Ability_Blessing", cleric, None)
        .expect("bless");
    f.sim.log.clear();
    trace.push(format!("Blessing self resolved={blessing}"));

    // A refusal, an exhausted pool and a live cooldown, in that order.
    let refused = f
        .sim
        .use_ability_now("Ability_Mend", raider, None)
        .expect("refusal");
    f.sim.log.clear();
    trace.push(format!("Mend foreign resolved={refused}"));
    let mut mend_uses = 0;
    while f
        .sim
        .use_ability_now("Ability_Mend", cleric, None)
        .expect("mend")
    {
        mend_uses += 1;
        if mend_uses > 4 {
            break;
        }
    }
    f.sim.log.clear();
    trace.push(format!("Mend additional_resolved={mend_uses}"));
    let renewal_again = f
        .sim
        .use_ability_now("Ability_Renewal", cleric, None)
        .expect("renewal");
    f.sim.log.clear();
    trace.push(format!("Renewal cooldown resolved={renewal_again}"));

    for line in &trace {
        println!("{line}");
    }
    assert_eq!(trace.len(), 10, "the trace covers every step");
    assert!(trace[0].contains("resolved=true"));
    assert!(
        trace[7].ends_with("resolved=false"),
        "a refusal is observable"
    );
    assert!(
        trace[9].ends_with("resolved=false"),
        "a live cooldown is observable"
    );
    println!("cleric abilities trace: ok");
}
