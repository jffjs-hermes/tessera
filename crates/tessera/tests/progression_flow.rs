//! Progression flow end to end: the experience commit crosses level
//! thresholds, the progression rules script applies the grant schedule, and
//! the rank purchase seam enforces the ladder, the cap and the balance.
//!
//! Drives the real shipped content (base + campaign mod, including
//! `rules/progression.luau` and `Tuning_Progression`) through the public Sim
//! seams, so the numbers asserted here are the numbers the running game uses.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use tessera::mods::{Overlay, apply_mod_patches, discover_sources};
use tessera::scripting::ScriptBridge;
use tessera::sim::Sim;
use tessera_core::abilities::{PART_SKILLS, Skills};
use tessera_core::blueprints::BlueprintLibrary;
use tessera_core::ecs::{EntityBroker, PartTypeId};
use tessera_core::events::{PART_HEALTH, PART_POSITION, Point, Position, SkillSource, XpSource};
use tessera_core::progression::{
    Class as ClassPart, PART_PROGRESSION, Progression, ProgressionError, ProgressionTuning,
    price_for_rank, progression_of,
};
use tessera_core::stats::{Level, PART_LEVEL};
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
        .register_part::<tessera_core::events::Position>(PART_POSITION)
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

fn spawn_at(world: &World, broker: &mut EntityBroker, bp: &str, x: i32, y: i32) -> hecs::Entity {
    let e = world.spawn_blueprint(bp, broker).expect("spawn blueprint");
    broker
        .insert_part(
            e,
            PART_POSITION,
            Box::new(Position::from_point(Point::new(x, y))),
        )
        .expect("set position");
    e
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

fn tuning(world: &World) -> ProgressionTuning {
    let values = world
        .tuning_values(tessera_core::progression::TABLE_PROGRESSION)
        .expect("campaign Tuning_Progression table loads");
    ProgressionTuning::from_values(&values).expect("typed progression tuning")
}

/// The level-5 acceptance row: 1000 experience from level 1 crosses four
/// thresholds, and the rules script grants 8 skill points, 5 attribute points
/// and 4 study tenths (Intellect 11).
#[test]
fn experience_commit_crosses_thresholds_and_scripts_grant() {
    let (world, _tiles, broker, bridge) = load_real_content(Path::new(MODS));
    let mut b = broker.write().unwrap_or_else(|p| p.into_inner());
    let player = spawn_at(&world, &mut b, "Player", 2, 2);
    drop(b);
    let mut sim = Sim::from_shared(broker.clone(), Some(bridge), demo_zone(), player, None);

    sim.award_xp(player, 1000, XpSource::Console)
        .expect("experience dispatch");

    let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
    let level = broker
        .typed_part::<Level>(player, &PartTypeId::new(PART_LEVEL))
        .expect("level part");
    assert_eq!(level.level, 5, "1000 experience reaches level 5");
    let prog = broker
        .typed_part::<Progression>(player, &PartTypeId::new(PART_PROGRESSION))
        .expect("progression part");
    assert_eq!(prog.xp, 0, "1000 experience is exactly the cost to level 5");
    assert_eq!(prog.skill_points, 8, "2 points for each of four levels");
    assert_eq!(prog.attr_points, 5, "one per level plus the level-4 extra");
    assert_eq!(
        prog.study_tenths, 4,
        "one tenth per level from Intellect 11 (no whole point yet)"
    );
}

/// A single huge award fires one level-up per crossing, and the level stops at
/// the tuning cap while the experience total keeps accumulating.
#[test]
fn level_is_capped_while_experience_accumulates() {
    let (world, _tiles, broker, bridge) = load_real_content(Path::new(MODS));
    let mut b = broker.write().unwrap_or_else(|p| p.into_inner());
    let player = spawn_at(&world, &mut b, "Player", 2, 2);
    drop(b);
    let mut sim = Sim::from_shared(broker.clone(), Some(bridge), demo_zone(), player, None);

    sim.award_xp(player, 100_000, XpSource::Console)
        .expect("experience dispatch");
    let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
    let level = broker
        .typed_part::<Level>(player, &PartTypeId::new(PART_LEVEL))
        .expect("level part");
    assert_eq!(level.level, 20, "the level stops at the tuning cap");
    let prog = broker
        .typed_part::<Progression>(player, &PartTypeId::new(PART_PROGRESSION))
        .expect("progression part");
    assert_eq!(
        prog.xp, 81_000,
        "the experience total keeps the cap surplus"
    );
    assert_eq!(level.level, 20, "the level stops at the tuning cap");
    assert!(
        prog.skill_points >= 18,
        "the early levels granted points through the script, got {}",
        prog.skill_points
    );
}

/// A negative award is refused at the bus boundary and no state changes; an
/// entity without the progression parts is not a level-up candidate.
#[test]
fn negative_and_partless_awards_are_refused() {
    let (world, _tiles, broker, bridge) = load_real_content(Path::new(MODS));
    let mut b = broker.write().unwrap_or_else(|p| p.into_inner());
    let player = spawn_at(&world, &mut b, "Player", 2, 2);
    let goblin = spawn_at(&world, &mut b, "Goblin", 3, 2);
    drop(b);
    let mut sim = Sim::from_shared(
        broker.clone(),
        Some(bridge),
        demo_zone(),
        player,
        Some(goblin),
    );

    assert!(
        sim.award_xp(player, -5, XpSource::Console).is_err(),
        "a negative amount is an invalid payload"
    );
    let before = {
        let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
        progression_of(&broker, player)
            .expect("progression present")
            .xp
    };
    assert_eq!(before, 0);

    // The goblin inherits the default progression part, so strip it to model a
    // legacy entity: the guard cancels the award and no level moves.
    {
        let mut broker = sim.broker().write().unwrap_or_else(|p| p.into_inner());
        broker
            .remove_part(goblin, &PartTypeId::new(PART_PROGRESSION))
            .expect("strip progression");
    }
    let outcome = sim
        .award_xp(goblin, 500, XpSource::Console)
        .expect("dispatch succeeds");
    assert!(matches!(
        outcome,
        tessera_core::events::EventOutcome::Cancelled { .. }
    ));
}

/// The purchase seam: the discounted Knight ladder (1, 1, 2, 4, 7) deducts,
/// grants the rank-three ability at the granting rank, refuses an overdraft,
/// and refuses above the shared rank cap.
#[test]
fn rank_purchase_enforces_ladder_cap_and_balance() {
    let (world, _tiles, broker, bridge) = load_real_content(Path::new(MODS));
    let library: Arc<RwLock<BlueprintLibrary>> = world.library().clone();
    let tuning = tuning(&world);
    let class = ClassPart {
        name: "Knight".into(),
        class_skill: "Skill_Chivalry".into(),
        skills: vec![
            "Skill_Blade".into(),
            "Skill_ShieldCraft".into(),
            "Skill_Bulwark".into(),
        ],
        discount_per_rank: 1,
    };
    let mut b = broker.write().unwrap_or_else(|p| p.into_inner());
    let player = spawn_at(&world, &mut b, "Player", 2, 2);
    // A fresh build: no ranks, a full budget, and none of the rank-granted
    // abilities yet (the demo kit ships some of them already, and the grant
    // path only stamps what the owner does not carry).
    b.insert_part(player, PART_SKILLS, Box::new(Skills::default()))
        .expect("reset skills");
    b.insert_part(
        player,
        tessera_core::effects::PART_ABILITIES,
        Box::new(tessera_core::effects::Abilities { list: Vec::new() }),
    )
    .expect("reset abilities");
    b.insert_part(
        player,
        PART_PROGRESSION,
        Box::new(Progression {
            xp: 0,
            skill_points: 7,
            attr_points: 0,
            study_tenths: 0,
        }),
    )
    .expect("seed points");
    drop(b);
    let mut sim = Sim::from_shared(broker.clone(), Some(bridge), demo_zone(), player, None);

    let blade = {
        let lib = library.read().unwrap_or_else(|p| p.into_inner());
        let bp = lib.get("Skill_Blade").expect("blade blueprint");
        let skill: tessera_core::kinds::Skill = bp
            .part("Skill")
            .expect("skill part")
            .clone()
            .try_into()
            .expect("skill payload");
        skill
    };

    // Rank I and II at the discounted price (1 and 1).
    for expected in [1_i64, 1] {
        let rank = {
            let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
            broker
                .typed_part::<Skills>(player, &PartTypeId::new(PART_SKILLS))
                .map(|s| s.rank("Skill_Blade"))
                .unwrap_or(0)
        };
        let cost = price_for_rank(&blade, Some(&class), &tuning, "Skill_Blade", rank + 1)
            .expect("declared price");
        assert_eq!(cost, expected);
        let gain = sim
            .purchase_rank(player, "Skill_Blade", cost, SkillSource::Teacher)
            .expect("purchase commits");
        assert_eq!(gain.rank, rank + 1);
    }

    // Rank III grants Sweeping Cut, stamped at the granting rank.
    let rank = {
        let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
        broker
            .typed_part::<Skills>(player, &PartTypeId::new(PART_SKILLS))
            .map(|s| s.rank("Skill_Blade"))
            .unwrap_or(0)
    };
    let cost =
        price_for_rank(&blade, Some(&class), &tuning, "Skill_Blade", rank + 1).expect("price");
    assert_eq!(cost, 2);
    let gain = sim
        .purchase_rank(player, "Skill_Blade", cost, SkillSource::Teacher)
        .expect("rank three commits");
    assert_eq!(gain.rank, 3);
    assert!(
        gain.granted.contains(&"Ability_SweepingCut".to_string()),
        "rank three grants Sweeping Cut, got {:?}",
        gain.granted
    );
    {
        let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
        let owned = broker
            .typed_part::<tessera_core::effects::Abilities>(
                player,
                &PartTypeId::new(tessera_core::effects::PART_ABILITIES),
            )
            .expect("ability list");
        assert!(owned.list.contains(&"Ability_SweepingCut".to_string()));
        let pools = broker
            .typed_part::<tessera_core::abilities::AbilityResources>(
                player,
                &PartTypeId::new(tessera_core::abilities::PART_ABILITY_RESOURCES),
            )
            .expect("resource pools");
        let state = pools.state("Ability_SweepingCut").expect("pool stamped");
        assert_eq!(state.granted_rank, 3);
        let prog = progression_of(&broker, player).expect("progression");
        assert_eq!(prog.skill_points, 3, "7 - 1 - 1 - 2");
    }

    // An unaffordable purchase refuses and writes nothing.
    let before = {
        let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
        progression_of(&broker, player).expect("progression")
    };
    let err = sim
        .purchase_rank(player, "Skill_Blade", 999, SkillSource::Teacher)
        .expect_err("overdraft refused");
    assert!(matches!(err, ProgressionError::Unaffordable { .. }));
    let after = {
        let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
        progression_of(&broker, player).expect("progression")
    };
    assert_eq!(before, after, "a refused purchase leaves state untouched");

    // Walk to the cap, then the next rank is refused.
    let mut ranks = vec![];
    while ranks.len() < 10 {
        let current = {
            let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
            let prog = progression_of(&broker, player).expect("progression");
            let skills = broker
                .typed_part::<Skills>(player, &PartTypeId::new(PART_SKILLS))
                .expect("skills");
            (prog.skill_points, skills.rank("Skill_Blade"))
        };
        if current.1 >= 5 {
            break;
        }
        let cost = price_for_rank(&blade, Some(&class), &tuning, "Skill_Blade", current.1 + 1)
            .expect("price");
        if cost > current.0 {
            // Top up through a pure part write; the seam under test is the
            // purchase, not the point source.
            let mut broker = sim.broker().write().unwrap_or_else(|p| p.into_inner());
            let mut prog = progression_of(&broker, player).expect("progression");
            prog.skill_points += cost;
            broker
                .insert_part(player, PART_PROGRESSION, Box::new(prog))
                .expect("top up");
            continue;
        }
        sim.purchase_rank(player, "Skill_Blade", cost, SkillSource::Teacher)
            .expect("purchase up to the cap");
        ranks.push(current.1 + 1);
    }
    let err = sim
        .purchase_rank(player, "Skill_Blade", 0, SkillSource::Teacher)
        .expect_err("rank cap refuses");
    assert!(matches!(err, ProgressionError::RankCap { .. }));
}

/// The decided totals computed from the shipped data: an undiscounted ladder is
/// 19 points (1+2+3+5+8) and the discounted class ladder is 15 (1+1+2+4+7);
/// the campaign ships exactly the four skill blueprints.
#[test]
fn catalog_budget_totals_come_from_data() {
    let (world, _tiles, _broker, _bridge) = load_real_content(Path::new(MODS));
    let library = world.library();
    let lib = library.read().unwrap_or_else(|p| p.into_inner());
    let tuning = tuning(&world);
    let class = ClassPart {
        name: "Knight".into(),
        class_skill: "Skill_Chivalry".into(),
        skills: vec![
            "Skill_Blade".into(),
            "Skill_ShieldCraft".into(),
            "Skill_Bulwark".into(),
            "Skill_Chivalry".into(),
        ],
        discount_per_rank: 1,
    };

    let mut skills = 0;
    let mut undiscounted = 0;
    let mut discounted = 0;
    for id in [
        "Skill_Blade",
        "Skill_ShieldCraft",
        "Skill_Bulwark",
        "Skill_Chivalry",
    ] {
        let bp = lib.get(id).unwrap_or_else(|| panic!("{id} ships"));
        let skill: tessera_core::kinds::Skill = bp
            .part("Skill")
            .expect("skill part")
            .clone()
            .try_into()
            .expect("skill payload");
        skills += 1;
        for rank in 1..=5 {
            undiscounted +=
                price_for_rank(&skill, None, &tuning, id, rank).expect("declared price");
            discounted +=
                price_for_rank(&skill, Some(&class), &tuning, id, rank).expect("declared price");
        }
        // The class skill list covers all four, so both totals are per skill ×4.
        let _ = &skill;
    }
    assert_eq!(skills, 4, "the campaign ships exactly four skills");
    assert_eq!(undiscounted, 76, "four undiscounted ladders of 1+2+3+5+8");
    assert_eq!(discounted, 60, "four discounted ladders of 1+1+2+4+7");
}
