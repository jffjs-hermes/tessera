//! Divine content, progression and the heal-over-time window, end to end
//! through the shipped content stack.
//!
//! These tests drive the public Sim seam over the real base + campaign content,
//! so the numbers asserted here are the numbers the running console shows: the
//! rank-I kit a created caster starts with, the teacher and tome caps the
//! pacing table sets, the tick cadence of the heal-over-time window on absolute
//! game-time boundaries, and the save/load round trip of progression, charges
//! and live status state.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use tessera::mods::{Overlay, apply_mod_patches, discover_sources};
use tessera::scripting::ScriptBridge;
use tessera::sim::{PlayerAction, Sim};
use tessera_core::abilities::{AbilityResources, PART_ABILITY_RESOURCES, PART_SKILLS, Skills};
use tessera_core::ecs::{EntityBroker, PartTypeId};
use tessera_core::effects::{
    Abilities, Modifiers, PART_ABILITIES, PART_DERIVED, PART_STATUS_EFFECTS, StatusEffects,
};
use tessera_core::events::{PART_HEALTH, PART_POSITION, Point, Position, XpSource};
use tessera_core::items::{Equipment, Inventory, PART_EQUIPMENT, PART_INVENTORY};
use tessera_core::kinds::Status;
use tessera_core::progression::{
    Class, PART_CLASS, PART_TEACHER, ProgressionTuning, TABLE_PROGRESSION, Teacher, Tome,
    blueprint_skill, starting_skills,
};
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

fn skills_of(sim: &Sim, entity: hecs::Entity) -> Skills {
    let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<Skills>(entity, &PartTypeId::new(PART_SKILLS))
        .cloned()
        .unwrap_or_default()
}

fn abilities_of(sim: &Sim, entity: hecs::Entity) -> Vec<String> {
    let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<Abilities>(entity, &PartTypeId::new(PART_ABILITIES))
        .map(|a| a.list.clone())
        .unwrap_or_default()
}

fn resources_of(sim: &Sim, entity: hecs::Entity) -> AbilityResources {
    let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<AbilityResources>(entity, &PartTypeId::new(PART_ABILITY_RESOURCES))
        .cloned()
        .unwrap_or_default()
}

fn statuses_of(sim: &Sim, entity: hecs::Entity) -> StatusEffects {
    let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<StatusEffects>(entity, &PartTypeId::new(PART_STATUS_EFFECTS))
        .cloned()
        .unwrap_or_default()
}

fn health_of(sim: &Sim, entity: hecs::Entity) -> i32 {
    let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<tessera_core::events::Health>(entity, &PART_HEALTH.into())
        .map(|h| h.hp)
        .unwrap_or(0)
}

fn max_hp_of(sim: &Sim, entity: hecs::Entity) -> i64 {
    let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<tessera_core::effects::Derived>(entity, &PartTypeId::new(PART_DERIVED))
        .and_then(|d| d.values.get("max_hp").copied())
        .unwrap_or(0)
}

fn set_health(sim: &Sim, entity: hecs::Entity, hp: i32) {
    let mut broker = sim.broker().write().unwrap_or_else(|p| p.into_inner());
    let mut health = broker
        .typed_part::<tessera_core::events::Health>(entity, &PART_HEALTH.into())
        .cloned()
        .expect("health part");
    health.hp = hp;
    broker
        .insert_part(entity, PART_HEALTH, Box::new(health))
        .expect("write health");
}

/// Apply the declared status through the store the way the resolution path
/// does: the window, the tick interval and the payload all come from the
/// blueprint, never from a literal in the test.
fn apply_declared_status(f: &Fixture, entity: hecs::Entity, status_id: &str, value: i64) {
    let decl: Status = library_part(&f.world, status_id, "Status");
    let modifiers: Modifiers = f
        .world
        .library()
        .read()
        .expect("library lock")
        .get(status_id)
        .and_then(|bp| bp.part("Modifiers"))
        .cloned()
        .map(|cfg| cfg.try_into().expect("modifiers"))
        .unwrap_or_default();
    let mut store = statuses_of(&f.sim, entity);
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
    let mut broker = f.sim.broker().write().unwrap_or_else(|p| p.into_inner());
    broker
        .insert_part(entity, PART_STATUS_EFFECTS, Box::new(store))
        .expect("write status store");
}

/// The scheduler clock of record, read through the public save snapshot (the
/// snapshot carries the clock, so the test never needs a private accessor).
fn clock_of(f: &Fixture) -> u64 {
    let hooks = f.world.save_hooks();
    f.sim.save(&hooks).expect("save for the clock").clock
}

// ---------------------------------------------------------------------------
// Content
// ---------------------------------------------------------------------------

#[test]
fn campaign_cleric_declares_the_four_rank_one_grants() {
    let (world, _tiles, _broker, _bridge) = load_real_content(Path::new(MODS));

    let class: Class = library_part(&world, "Cleric", PART_CLASS);
    assert_eq!(class.name, "Cleric");
    assert_eq!(
        starting_skills(&class),
        vec![
            "Skill_Restoration".to_string(),
            "Skill_Aegis".to_string(),
            "Skill_Radiance".to_string(),
            "Skill_Devotion".to_string(),
        ],
        "the class skill then the listed skills, in declared order"
    );

    // Every rank-I grant resolves to a real ability blueprint, and the four of
    // them are exactly the starting kit.
    let lib = world.library().read().expect("library lock");
    let mut rank_one: Vec<String> = Vec::new();
    for skill_id in starting_skills(&class) {
        let skill = blueprint_skill(&lib, &skill_id).expect("skill blueprint");
        let grants_one: Vec<String> = skill
            .grants
            .iter()
            .filter(|g| g.rank == 1)
            .flat_map(|g| g.abilities.clone())
            .collect();
        assert!(
            !grants_one.is_empty(),
            "{skill_id} grants nothing at rank I"
        );
        for ability in &grants_one {
            assert!(
                lib.get(ability).is_some(),
                "{skill_id} grants '{ability}', which has no blueprint"
            );
            rank_one.push(ability.clone());
        }
    }
    rank_one.sort();
    assert_eq!(
        rank_one,
        vec![
            "Ability_Blessing".to_string(),
            "Ability_Mend".to_string(),
            "Ability_Smite".to_string(),
            "Ability_WardingLight".to_string(),
        ],
        "the four rank-I grants, data-driven from the skill tables"
    );

    // The rank-III windows exist and are granted only at rank III.
    for (skill_id, ability) in [
        ("Skill_Restoration", "Ability_Renewal"),
        ("Skill_Radiance", "Ability_ConsecratedWeapon"),
    ] {
        let skill = blueprint_skill(&lib, skill_id).expect("skill blueprint");
        let granting: Vec<u32> = skill
            .grants
            .iter()
            .filter(|g| g.abilities.iter().any(|a| a == ability))
            .map(|g| g.rank)
            .collect();
        assert_eq!(
            granting,
            vec![3u32],
            "{ability} is granted at rank III only"
        );
        assert!(lib.get(ability).is_some(), "'{ability}' has no blueprint");
    }
}

#[test]
fn campaign_cleric_kit_items_all_resolve() {
    let (world, _tiles, _broker, _bridge) = load_real_content(Path::new(MODS));
    let equipment: Equipment = library_part(&world, "Cleric", PART_EQUIPMENT);
    let inventory: Inventory = library_part(&world, "Cleric", PART_INVENTORY);
    let lib = world.library().read().expect("library lock");

    for (slot, item) in equipment.iter() {
        if item.is_empty() {
            continue;
        }
        assert!(
            lib.get(item).is_some(),
            "{slot:?} holds missing item '{item}'"
        );
    }
    assert_eq!(equipment.main_hand, "Item_Mace", "the mace is the weapon");
    assert_eq!(
        inventory.items,
        vec![
            "Item_HolySymbol".to_string(),
            "Item_Bandages".to_string(),
            "Item_HealingPotion".to_string(),
            "Item_CoinPurse".to_string(),
        ],
        "symbol, bandages, potion and the coin purse, in pack order"
    );
    for item in &inventory.items {
        assert!(lib.get(item).is_some(), "missing carried item '{item}'");
    }
}

// ---------------------------------------------------------------------------
// Creation and the rank ladder
// ---------------------------------------------------------------------------

#[test]
fn creating_a_cleric_stamps_only_the_rank_one_kit() {
    let mut f = fixture();
    let report = f
        .sim
        .create_character(&f.world, "Cleric", "Race_Dwarf", None)
        .expect("create Cleric Dwarf");

    assert_eq!(report.blueprint, "Cleric");
    assert_eq!(report.level, 1);
    assert_eq!(report.hp, report.max_hp, "a created caster starts full");
    assert_eq!(
        report.skills,
        vec![
            ("Skill_Aegis".to_string(), 1),
            ("Skill_Devotion".to_string(), 1),
            ("Skill_Radiance".to_string(), 1),
            ("Skill_Restoration".to_string(), 1),
        ],
        "rank I on the four divine skills"
    );
    // Class skill first, then the declared list — the grant seam's order.
    assert_eq!(
        report.abilities,
        vec![
            "Ability_Mend".to_string(),
            "Ability_WardingLight".to_string(),
            "Ability_Smite".to_string(),
            "Ability_Blessing".to_string(),
        ],
        "the four rank-I grants and nothing else"
    );
    assert!(
        !report.abilities.contains(&"Ability_Renewal".to_string())
            && !report
                .abilities
                .contains(&"Ability_ConsecratedWeapon".to_string()),
        "rank-III abilities are never on a starting kit"
    );
    assert!(
        f.sim
            .renderables()
            .iter()
            .any(|r| r.tile == "creature.cleric"),
        "the created caster is drawn at its own tile"
    );
}

#[test]
fn training_reaches_the_rank_three_windows_under_the_teacher_cap() {
    let mut f = fixture();
    let created = f
        .sim
        .create_character(&f.world, "Cleric", "Race_Human", Some("will"))
        .expect("create Cleric Human");
    let player = created.entity;
    f.sim
        .award_xp(player, 1000, XpSource::Console)
        .expect("experience");

    let teacher: Teacher = library_part(&f.world, "Teacher_DivineTutor", PART_TEACHER);
    assert_eq!(teacher.name, "Divine Tutor");
    for skill in [
        "Skill_Restoration",
        "Skill_Aegis",
        "Skill_Radiance",
        "Skill_Devotion",
    ] {
        assert!(teacher.teaches(skill), "the tutor covers {skill}");
    }

    // Rank I -> II -> III through the tutor; Renewal arrives with rank III.
    let second = f
        .sim
        .train_rank(&f.world, "Teacher_DivineTutor", "Skill_Restoration")
        .expect("Restoration II");
    assert_eq!(second.rank, 2);
    assert!(
        second.granted.is_empty(),
        "rank II of Restoration grants none"
    );
    let third = f
        .sim
        .train_rank(&f.world, "Teacher_DivineTutor", "Skill_Restoration")
        .expect("Restoration III");
    assert_eq!(third.rank, 3);
    assert_eq!(third.granted, vec!["Ability_Renewal".to_string()]);
    assert!(
        abilities_of(&f.sim, player).contains(&"Ability_Renewal".to_string()),
        "the grant seam stamped the window"
    );

    // The town tier caps the tutor at rank III: the next rung is refused.
    let refusal = f
        .sim
        .train_rank(&f.world, "Teacher_DivineTutor", "Skill_Restoration")
        .expect_err("rank IV is past the town tier");
    assert!(
        refusal.to_lowercase().contains("rank") || refusal.to_lowercase().contains("cap"),
        "the refusal names the cap: {refusal}"
    );
    assert_eq!(
        skills_of(&f.sim, player).rank("Skill_Restoration"),
        3,
        "a refused purchase writes nothing"
    );
}

#[test]
fn tome_and_teacher_caps_follow_the_pacing_table() {
    let (world, _tiles, _broker, _bridge) = load_real_content(Path::new(MODS));
    let tuning_part: tessera_core::kinds::Tuning =
        library_part(&world, TABLE_PROGRESSION, "Tuning");
    let tuning = ProgressionTuning::from_values(&tuning_part.values).expect("pacing table");
    assert_eq!(tuning.tome_max_rank, 2, "tomes stop at rank II");
    assert_eq!(
        tuning.teacher_tier_town, 3,
        "a town teacher reaches rank III"
    );

    // A tome declaring rank III is refused by the pacing cap; rank II passes.
    let over: Tome = toml_tome(3);
    assert!(over.check_rank_cap(&tuning).is_err());
    let within: Tome = toml_tome(2);
    assert!(within.check_rank_cap(&tuning).is_ok());
}

fn toml_tome(rank: i64) -> Tome {
    let cfg: toml::Value =
        format!("{{ teaches = \"Skill_Restoration\", rank = {rank}, points = 0 }}")
            .parse::<toml::Value>()
            .expect("tome payload");
    cfg.try_into().expect("tome")
}

// ---------------------------------------------------------------------------
// The heal-over-time window
// ---------------------------------------------------------------------------

#[test]
fn renewal_heals_a_percent_per_turn_on_absolute_boundaries_and_clamps() {
    let mut f = fixture();
    let created = f
        .sim
        .create_character(&f.world, "Cleric", "Race_Dwarf", None)
        .expect("create Cleric");
    let player = created.entity;
    let max_hp = max_hp_of(&f.sim, player);
    assert!(max_hp > 0, "the caster has a computed maximum");

    let decl: Status = library_part(&f.world, "Status_Regenerating", "Status");
    assert_eq!(decl.duration, 1000, "a ten-turn window");
    assert_eq!(decl.tick, 100, "one tick per turn of game time");
    assert!(!decl.toughness_shortens, "a self-buff is never shortened");

    // Start low so the first ticks are visible, and apply the declared window.
    set_health(&f.sim, player, 1);
    apply_declared_status(&f, player, "Status_Regenerating", 0);

    let per_tick = (max_hp * 4 / 100).max(1);
    let mut expected = 1i64;
    let mut previous_clock = clock_of(&f);
    let start_clock = previous_clock;

    // Inside the window every resolved turn advances the clock; each 100-tick
    // boundary crossed in that window pays exactly one tick.
    for turn in 0..9 {
        assert!(
            statuses_of(&f.sim, player).has("Status_Regenerating"),
            "the window is still live on turn {turn}"
        );
        f.sim
            .submit_action(PlayerAction::Wait)
            .expect("a waiting turn resolves");
        let clock = clock_of(&f);
        let boundaries = clock / 100 - previous_clock / 100;
        previous_clock = clock;
        expected = (expected + boundaries as i64 * per_tick).min(max_hp);
        assert_eq!(
            i64::from(health_of(&f.sim, player)),
            expected,
            "healed {per_tick} per boundary crossed up to {clock}"
        );
    }

    // The window is a ten-turn clock: keep waiting past its end and the heals
    // stop with it.
    while previous_clock < start_clock + 1000 {
        f.sim
            .submit_action(PlayerAction::Wait)
            .expect("a waiting turn resolves");
        previous_clock = clock_of(&f);
    }
    assert!(
        !statuses_of(&f.sim, player).has("Status_Regenerating"),
        "the window expired on its clock"
    );
    let settled = i64::from(health_of(&f.sim, player));
    for _ in 0..3 {
        f.sim
            .submit_action(PlayerAction::Wait)
            .expect("a waiting turn resolves");
    }
    assert_eq!(
        i64::from(health_of(&f.sim, player)),
        settled,
        "an expired window never ticks again"
    );
}

#[test]
fn the_tick_never_overheals_and_never_banks_the_overflow() {
    let mut f = fixture();
    let created = f
        .sim
        .create_character(&f.world, "Cleric", "Race_Dwarf", None)
        .expect("create Cleric");
    let player = created.entity;
    let max_hp = max_hp_of(&f.sim, player);

    // One point below full: a tick may only fill the last point.
    set_health(&f.sim, player, max_hp as i32 - 1);
    apply_declared_status(&f, player, "Status_Regenerating", 0);
    for _ in 0..4 {
        f.sim
            .submit_action(PlayerAction::Wait)
            .expect("a waiting turn resolves");
        assert!(
            i64::from(health_of(&f.sim, player)) <= max_hp,
            "healing never passes the maximum"
        );
    }
    assert_eq!(
        i64::from(health_of(&f.sim, player)),
        max_hp,
        "the clamp stops the pool at full"
    );
}

// ---------------------------------------------------------------------------
// Save / load
// ---------------------------------------------------------------------------

#[test]
fn save_round_trip_preserves_divine_progression_and_live_statuses() {
    let mut f = fixture();
    let created = f
        .sim
        .create_character(&f.world, "Cleric", "Race_Human", Some("will"))
        .expect("create Cleric Human");
    let player = created.entity;
    f.sim
        .award_xp(player, 1000, XpSource::Console)
        .expect("experience");
    for _ in 0..2 {
        f.sim
            .train_rank(&f.world, "Teacher_DivineTutor", "Skill_Restoration")
            .expect("Restoration rank");
        f.sim
            .train_rank(&f.world, "Teacher_DivineTutor", "Skill_Radiance")
            .expect("Radiance rank");
    }
    // Live state of both new shapes: an absorb pool and a ticking window.
    apply_declared_status(&f, player, "Status_Warded", 8);
    apply_declared_status(&f, player, "Status_Regenerating", 0);

    let before_class: Class = {
        let broker = f.sim.broker().read().unwrap_or_else(|p| p.into_inner());
        broker
            .typed_part::<Class>(player, &PartTypeId::new(PART_CLASS))
            .cloned()
            .expect("class part")
    };
    let before_skills = skills_of(&f.sim, player);
    let before_abilities = abilities_of(&f.sim, player);
    let before_resources = resources_of(&f.sim, player);
    let before_statuses = statuses_of(&f.sim, player);
    assert!(
        before_abilities.contains(&"Ability_Renewal".to_string())
            && before_abilities.contains(&"Ability_ConsecratedWeapon".to_string()),
        "the rank-III windows were earned before the save: {before_abilities:?}"
    );
    assert_eq!(before_statuses.value("Status_Warded"), 8);
    assert_eq!(
        before_statuses.instances("Status_Regenerating")[0].tick,
        100,
        "the live window carries its interval"
    );

    let hooks = f.world.save_hooks();
    let data = f.sim.save(&hooks).expect("save");
    let loaded = Sim::load(data, demo_zone(), &hooks, Some(f.bridge.clone())).expect("load");
    let player2 = loaded.player_entity();

    assert_eq!(skills_of(&loaded, player2), before_skills, "learned ranks");
    assert_eq!(
        abilities_of(&loaded, player2),
        before_abilities,
        "granted abilities"
    );
    assert_eq!(
        resources_of(&loaded, player2),
        before_resources,
        "charge pools and cooldowns"
    );
    assert_eq!(
        statuses_of(&loaded, player2),
        before_statuses,
        "live status state, pools and tick intervals, bit for bit"
    );
    let after_class: Class = {
        let broker = loaded.broker().read().unwrap_or_else(|p| p.into_inner());
        broker
            .typed_part::<Class>(player2, &PartTypeId::new(PART_CLASS))
            .cloned()
            .expect("class part")
    };
    assert_eq!(after_class, before_class, "the class row survives");
}
