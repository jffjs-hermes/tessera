//! Cleric Restoration and Aegis content, end to end.
//!
//! Mend (self-heal, Will-scaled) and Warding Light (self-ward) ship as
//! declarative campaign data. These tests load that content through the real
//! rules and prove:
//!
//! 1. **Content:** the ability numbers and the Warded status match the authored
//!    values. The Restoration and Aegis skill tables are not shipped yet: the
//!    progression budget pins the campaign skill catalog, so they land with the
//!    Cleric class blueprint.
//! 2. **Behavior:** Mend heals the Will-scaled amount (clamped to max HP) and
//!    spends one charge; Warding Light stamps the Will-scaled ward pool onto the
//!    Warded instance.
//!
//! The caster is a Knight body with Will raised to 13 and the Mend and Warding
//! Light abilities granted. This stands in for the Cleric blueprint, which lands
//! with the Cleric class blueprint.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use hecs::Entity;
use tessera::mods::{Overlay, apply_mod_patches, discover_sources};
use tessera::scripting::ScriptBridge;
use tessera::sim::{PlayerAction, Sim};
use tessera_core::abilities::{AbilityResources, PART_ABILITY_RESOURCES};
use tessera_core::ecs::{EntityBroker, Part, PartTypeId};
use tessera_core::effects::{
    Abilities, Charges, Derived, Effect, PART_ABILITIES, PART_CHARGES, PART_DERIVED, PART_EFFECT,
    PART_STATUS_EFFECTS, StatusEffects,
};
use tessera_core::events::{Health, PART_HEALTH, PART_POSITION, Point, Position};
use tessera_core::healing::{WARD_TAG, heal_amount, ward_value};
use tessera_core::kinds::{Ability, AbilityTarget, Status};
use tessera_core::stats::{Attributes, PART_ATTRIBUTES};
use tessera_core::vfs::{DirVfs, Vfs};
use tessera_core::world::{RenderTile, World};
use tessera_core::zone::Zone;

const BASE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/base");
const MODS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/mods");

/// The Will the test caster is given (the Cleric reference Will, 13).
const CASTER_WILL: i64 = 13;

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

fn load_content_world() -> (Arc<World>, Arc<RwLock<EntityBroker>>, ScriptBridge) {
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
    let world = Arc::new(world);
    bridge.set_world(world.clone());
    (world, broker, bridge)
}

fn arena_zone() -> Zone {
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
    Zone::from_cells("cleric-arena", W, H, Point::new(1, 1), cells)
}

fn spawn_at(world: &World, broker: &mut EntityBroker, bp: &str, x: i32, y: i32) -> Entity {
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

struct Arena {
    sim: Sim,
    world: Arc<World>,
    caster: Entity,
    foe: Entity,
    broker: Arc<RwLock<EntityBroker>>,
}

fn arena() -> Arena {
    let (world, broker, bridge) = load_content_world();
    let mut b = broker.write().unwrap();
    // A Knight body stands in for the Cleric; its Will is raised below.
    let caster = spawn_at(&world, &mut b, "Knight", 5, 5);
    let foe = spawn_at(&world, &mut b, "Goblin", 6, 5);
    drop(b);
    let sim = Sim::from_shared(
        broker.clone(),
        Some(bridge),
        arena_zone(),
        caster,
        Some(foe),
    );
    let mut a = Arena {
        sim,
        world,
        caster,
        foe,
        broker,
    };
    a.set_will(CASTER_WILL);
    a.grant("Ability_Mend");
    a.grant("Ability_WardingLight");
    a.grant("Ability_Smite");
    a.grant("Ability_BlindingFlash");
    a.grant("Ability_ConsecratedWeapon");
    a.grant("Ability_Renewal");
    a
}

impl Arena {
    fn set_will(&mut self, will: i64) {
        let mut b = self.broker.write().unwrap();
        let mut attrs = b
            .typed_part::<Attributes>(self.caster, &PartTypeId::new(PART_ATTRIBUTES))
            .cloned()
            .expect("caster attributes");
        attrs.will = will;
        b.insert_part(self.caster, PART_ATTRIBUTES, Box::new(attrs))
            .unwrap();
    }

    fn grant(&mut self, ability: &str) {
        let mut b = self.broker.write().unwrap();
        let mut list = b
            .typed_part::<Abilities>(self.caster, &PartTypeId::new(PART_ABILITIES))
            .cloned()
            .unwrap_or_default();
        if !list.list.iter().any(|a| a == ability) {
            list.list.push(ability.to_string());
        }
        b.insert_part(self.caster, PART_ABILITIES, Box::new(list))
            .unwrap();
        let lib = self.world.library().read().expect("library lock");
        tessera_core::effects::grant_ability_resources(&mut b, &lib, self.caster, ability)
            .expect("grant ability");
    }

    fn max_hp(&self) -> i64 {
        let b = self.broker.read().unwrap();
        b.typed_part::<Derived>(self.caster, &PartTypeId::new(PART_DERIVED))
            .and_then(|d| d.values.get("max_hp").copied())
            .expect("caster max_hp cache")
    }

    fn set_hp(&self, hp: i32) {
        let mut b = self.broker.write().unwrap();
        b.typed_part_mut::<Health>(self.caster, &PartTypeId::new(PART_HEALTH))
            .expect("health")
            .hp = hp;
    }

    fn hp(&self) -> i32 {
        self.hp_of(self.caster)
    }

    fn hp_of(&self, e: Entity) -> i32 {
        let b = self.broker.read().unwrap();
        b.typed_part::<Health>(e, &PartTypeId::new(PART_HEALTH))
            .expect("health")
            .hp
    }

    fn has_status(&self, e: Entity, status: &str) -> bool {
        let b = self.broker.read().unwrap();
        b.typed_part::<StatusEffects>(e, &PartTypeId::new(PART_STATUS_EFFECTS))
            .is_some_and(|s| s.has(status))
    }

    fn charges(&self, ability: &str) -> i64 {
        let b = self.broker.read().unwrap();
        b.typed_part::<AbilityResources>(self.caster, &PartTypeId::new(PART_ABILITY_RESOURCES))
            .and_then(|p| p.state(ability).map(|s| s.charges))
            .expect("resource pool")
    }

    /// The Warded instance's (present?, value, tags) on the caster.
    fn ward(&self) -> Option<(i64, Vec<String>)> {
        let b = self.broker.read().unwrap();
        let store =
            b.typed_part::<StatusEffects>(self.caster, &PartTypeId::new(PART_STATUS_EFFECTS))?;
        let inst = store.instances("Status_Warded").first()?;
        Some((inst.value, inst.tags.clone()))
    }
}

// ---------------------------------------------------------------------------
// 1. Content
// ---------------------------------------------------------------------------

#[test]
fn restoration_and_aegis_content_matches_the_authored_values() {
    let (world, _broker, _bridge) = load_content_world();

    let mend: Ability = library_part(&world, "Ability_Mend", "Ability");
    assert_eq!(mend.name, "Mend");
    assert_eq!(mend.target, AbilityTarget::User);
    let mend_charges: Charges = library_part(&world, "Ability_Mend", PART_CHARGES);
    assert_eq!((mend_charges.max, mend_charges.recharge), (3, 2500));
    let mend_effect: Effect = library_part(&world, "Ability_Mend", PART_EFFECT);
    assert_eq!(mend_effect.heal_pct, 35);
    assert_eq!(mend_effect.ward, 0);

    let ward: Ability = library_part(&world, "Ability_WardingLight", "Ability");
    assert_eq!(ward.name, "Warding Light");
    assert_eq!(ward.target, AbilityTarget::User);
    let ward_charges: Charges = library_part(&world, "Ability_WardingLight", PART_CHARGES);
    assert_eq!((ward_charges.max, ward_charges.recharge), (2, 2000));
    let ward_effect: Effect = library_part(&world, "Ability_WardingLight", PART_EFFECT);
    assert_eq!(ward_effect.applies, vec!["Status_Warded".to_string()]);
    assert_eq!(ward_effect.ward, 8);

    let warded: Status = library_part(&world, "Status_Warded", "Status");
    assert_eq!(warded.duration, 800);
    assert!(warded.tags.iter().any(|t| t == WARD_TAG));
}

// ---------------------------------------------------------------------------
// 2. Behavior
// ---------------------------------------------------------------------------

#[test]
fn mend_heals_the_will_scaled_amount_and_spends_a_charge() {
    let mut a = arena();
    let max = a.max_hp();
    a.set_hp((max - 20) as i32);
    let before = a.hp();

    // The same formula the native resolver applies: 35% of max, Will 13 factor.
    let expected = heal_amount(max, 35, CASTER_WILL, 3);
    assert!(expected > 0);

    assert!(
        a.sim
            .use_ability_now("Ability_Mend", a.caster, None)
            .unwrap()
    );
    assert_eq!(
        a.hp() as i64,
        (before as i64 + expected).min(max),
        "Mend heals {expected} (35% x Will 13) and clamps to max {max}"
    );
    assert_eq!(a.charges("Ability_Mend"), 2, "one of three charges spent");
}

#[test]
fn mend_never_heals_past_max_hp() {
    let mut a = arena();
    let max = a.max_hp();
    a.set_hp((max - 1) as i32);
    assert!(
        a.sim
            .use_ability_now("Ability_Mend", a.caster, None)
            .unwrap()
    );
    assert_eq!(a.hp() as i64, max, "heal clamps at max HP");
}

#[test]
fn warding_light_stamps_the_will_scaled_ward_pool() {
    let mut a = arena();
    assert!(a.ward().is_none());
    assert!(
        a.sim
            .use_ability_now("Ability_WardingLight", a.caster, None)
            .unwrap()
    );
    let (value, tags) = a.ward().expect("Status_Warded applied to the caster");
    assert_eq!(
        value,
        ward_value(8, CASTER_WILL, 3),
        "base 8 x Will 13 factor"
    );
    assert!(tags.iter().any(|t| t == WARD_TAG));
    assert_eq!(
        a.charges("Ability_WardingLight"),
        1,
        "one of two charges spent"
    );
}

#[test]
fn smite_hits_the_line_for_holy_damage_plus_the_will_modifier() {
    let mut a = arena();
    let before = a.hp_of(a.foe);
    // The policy picks the foe; it must be in the native legal set for the aim.
    assert!(
        a.sim
            .use_ability_now("Ability_Smite", a.foe, Some(Point::new(6, 5)))
            .unwrap()
    );
    let dropped = before - a.hp_of(a.foe);
    // 8..=10 rolled, plus the Will 13 modifier (13 - 10) / 2 = 1.
    assert!(
        (9..=11).contains(&dropped),
        "holy roll {dropped} outside 9..=11"
    );
    assert_eq!(a.charges("Ability_Smite"), 3, "one of four charges spent");
}

#[test]
fn blinding_flash_targets_neighbours_and_spares_the_caster() {
    let mut a = arena();
    assert!(
        a.sim
            .use_ability_now("Ability_BlindingFlash", a.foe, None)
            .unwrap()
    );
    assert!(
        !a.has_status(a.caster, "Status_Blinded"),
        "the caster is not in its own area"
    );
    // The blind is a Will-resisted roll (potency 75); the foe is adjacent, in the
    // radius-one area. The seeded roll in this arena lands the blind.
    assert!(
        a.has_status(a.foe, "Status_Blinded"),
        "the adjacent foe is blinded"
    );
    assert_eq!(
        a.charges("Ability_BlindingFlash"),
        0,
        "cooldown, no charges"
    );
}

#[test]
fn consecrated_weapon_stamps_a_live_damage_bonus_of_four() {
    let mut a = arena();
    assert!(
        a.sim
            .use_ability_now("Ability_ConsecratedWeapon", a.caster, None)
            .unwrap()
    );
    let b = a.broker.read().unwrap();
    let store = b
        .typed_part::<StatusEffects>(a.caster, &PartTypeId::new(PART_STATUS_EFFECTS))
        .expect("status store");
    assert!(store.has("Status_ConsecratedWeapon"));
    assert_eq!(
        store.tagged_value_sum("damage_bonus"),
        4,
        "the melee blow bonus is the stamped value"
    );
}

#[test]
fn renewal_regenerates_over_time_and_never_exceeds_max_hp() {
    let mut a = arena();
    let max = a.max_hp();
    a.set_hp((max - 40) as i32);
    assert!(
        a.sim
            .use_ability_now("Ability_Renewal", a.caster, None)
            .unwrap()
    );
    assert!(a.has_status(a.caster, "Status_Regenerating"));
    let per_tick = heal_amount(max, 5, CASTER_WILL, 3);
    let start = a.hp() as i64;
    // Wait through the status's full duration (1000 GT) with margin.
    for _ in 0..40 {
        if a.sim.submit_action(PlayerAction::Wait).is_err() {
            break;
        }
    }
    let healed = a.hp() as i64 - start;
    assert!(healed > 0, "regen ticks healed the caster");
    assert!(a.hp() as i64 <= max, "regen never exceeds max HP");
    assert!(
        healed % per_tick == 0 || a.hp() as i64 == max,
        "healing comes in whole ticks of {per_tick} (or clamps at max)"
    );
    assert!(
        !a.has_status(a.caster, "Status_Regenerating"),
        "regen expires after its duration"
    );
}

#[test]
fn tick_clock_fires_only_while_the_instance_is_live() {
    use tessera_core::effects::{Modifiers, StatusEffects};
    use tessera_core::kinds::Stacking;
    let mut store = StatusEffects::default();
    store.apply_counting(
        "Status_Regenerating",
        150,
        Stacking::Refresh,
        &["regen".to_string()],
        Modifiers::default(),
        0,
        7,
    );
    store.set_tick("Status_Regenerating", 100);
    // The instance is live for 150 of the 300 units: one tick at 100, none after.
    let fired = store.tick_elapse(300);
    assert_eq!(fired, vec![("Status_Regenerating".to_string(), 7)]);
    // Expired by elapse; a later window fires nothing.
    let _ = store.elapse(300);
    assert!(store.tick_elapse(300).is_empty());
}
