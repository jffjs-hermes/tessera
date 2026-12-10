//! Progression schema and invariant tests: fail-closed part loads, the typed
//! tuning table, the policy data readers, and the experience event's ordering.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use tessera_core::ecs::{EntityBroker, PartTypeId};
use tessera_core::events::{EARLY, EventOutcome, LATE, Point, SimContext, Xp, XpSource};
use tessera_core::kinds::TuningValue;
use tessera_core::progression::{
    Class, PART_PROGRESSION, PART_RACE, PART_TEACHER, Progression, ProgressionTuning, Race,
    Teacher, TeacherTier, install_xp_guard,
};
use tessera_core::rng::SimRng;
use tessera_core::stats::{Level, PART_LEVEL};
use tessera_core::zone::Zone;

const MODS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/mods");

#[test]
fn progression_counters_reject_negative_and_unknown_fields() {
    for field in ["xp", "skill_points", "attr_points", "study_tenths"] {
        let text = format!("[p]\n{field} = -1\n");
        let value: toml::Value = toml::from_str(&text).expect("toml");
        let payload = value.get("p").expect("table").clone();
        let err = payload
            .try_into::<Progression>()
            .expect_err("negative refused");
        assert!(
            err.to_string().contains(field),
            "the error names the offending field: {err}"
        );
    }
    let text = "[p]\nxp = 10\nbogus = 1\n";
    let value: toml::Value = toml::from_str(text).expect("toml");
    assert!(
        value
            .get("p")
            .expect("table")
            .clone()
            .try_into::<Progression>()
            .is_err(),
        "an unknown field fails closed"
    );
    assert!(
        toml::from_str::<Progression>("xp = 0\nskill_points = 3\n").is_ok(),
        "a flat four-field payload loads"
    );
}

#[test]
fn scripted_progression_fields_fail_closed() {
    let mut fields = BTreeMap::new();
    fields.insert(
        "skill_points".to_string(),
        tessera_core::script_part::PartValue::Int(-2),
    );
    assert!(Progression::from_fields(&fields).is_err());
    fields.insert(
        "skill_points".to_string(),
        tessera_core::script_part::PartValue::Int(4),
    );
    fields.insert(
        "mystery".to_string(),
        tessera_core::script_part::PartValue::Int(1),
    );
    assert!(Progression::from_fields(&fields).is_err());
    fields.remove("mystery");
    let ok = Progression::from_fields(&fields).expect("valid counters");
    assert_eq!(ok.skill_points, 4);
}

#[test]
fn teacher_tier_is_a_closed_vocabulary() {
    let value: toml::Value = toml::from_str(
        "[t]\nname = \"Blade Master\"\ntier = \"master\"\nskills = [\"Skill_Blade\"]\n",
    )
    .expect("toml");
    let teacher: Teacher = value
        .get("t")
        .expect("table")
        .clone()
        .try_into()
        .expect("teacher payload");
    assert_eq!(teacher.tier, TeacherTier::Master);
    assert!(teacher.teaches("Skill_Blade"));
    assert!(!teacher.teaches("Skill_ShieldCraft"));

    let bad: toml::Value = toml::from_str("[t]\ntier = \"archmage\"\n").expect("toml");
    assert!(
        bad.get("t")
            .expect("table")
            .clone()
            .try_into::<Teacher>()
            .is_err(),
        "an unknown tier is a load error"
    );
}

#[test]
fn race_adjustment_keys_are_the_native_attribute_names() {
    let value: toml::Value = toml::from_str(
        "[r]\nname = \"Elf\"\nattribute_adjustments = { agility = 2, toughness = -1 }\nskill_points_bonus = 0\ntraits = [\"keen_sight\"]\n",
    )
    .expect("toml");
    let race: Race = value
        .get("r")
        .expect("table")
        .clone()
        .try_into()
        .expect("race payload");
    assert_eq!(
        race.attribute_adjustments
            .get(&tessera_core::stats::AttributeName::Agility),
        Some(&2)
    );

    let bad: toml::Value =
        toml::from_str("[r]\nname = \"X\"\nattribute_adjustments = { luck = 1 }\n").expect("toml");
    let err = bad
        .get("r")
        .expect("table")
        .clone()
        .try_into::<Race>()
        .expect_err("unknown attribute refused");
    assert!(err.to_string().contains("luck"));
}

#[test]
fn class_discount_applies_only_to_listed_skills() {
    let value: toml::Value = toml::from_str(
        "[c]\nname = \"Knight\"\nclass_skill = \"Skill_Chivalry\"\nskills = [\"Skill_Blade\"]\ndiscount_per_rank = 1\n",
    )
    .expect("toml");
    let class: Class = value
        .get("c")
        .expect("table")
        .clone()
        .try_into()
        .expect("class payload");
    assert_eq!(class.discount_for("Skill_Blade"), 1);
    assert_eq!(class.discount_for("Skill_Pyromancy"), 0);
}

#[test]
fn shipped_tuning_table_carries_every_decided_value() {
    let text = std::fs::read_to_string(format!(
        "{MODS}/tessera-campaign/blueprints/tuning-progression.toml"
    ))
    .expect("read the campaign tuning table");
    let doc: toml::Value = toml::from_str(&text).expect("tuning toml");
    let table = doc
        .get("Tuning_Progression")
        .and_then(|t| t.get("parts"))
        .and_then(|p| p.get("Tuning"))
        .and_then(|t| t.as_table())
        .expect("parts.Tuning payload");
    let mut values = BTreeMap::new();
    for (key, value) in table {
        let typed: TuningValue = value
            .clone()
            .try_into()
            .expect("every tuning value is a typed integer");
        values.insert(key.clone(), typed);
    }
    let tuning = ProgressionTuning::from_values(&values).expect("typed progression tuning");
    assert_eq!(tuning.start_skill_points, 6);
    assert_eq!(tuning.human_skill_point_bonus, 2);
    assert_eq!(tuning.xp_per_level_base, 100);
    assert_eq!(tuning.level_cap, 20);
    assert_eq!(tuning.min_rank_cost, 1);
    assert_eq!(tuning.first_rank_refund, 1);
    assert_eq!(tuning.tome_max_rank, 2);
    assert_eq!(tuning.points_for_level(10), 2);
    assert_eq!(tuning.points_for_level(11), 3);
    assert_eq!(tuning.attr_points_for_level(4), 2, "the every-fourth bonus");
    assert_eq!(tuning.attr_points_for_level(5), 1);
    assert_eq!(
        TeacherTier::Village.max_rank(&tuning),
        2,
        "the village tier's cap"
    );
    assert_eq!(TeacherTier::Master.max_rank(&tuning), 4);
    assert_eq!(TeacherTier::Legendary.max_rank(&tuning), 5);

    // A missing key is a fail-closed load error, never a silent zero.
    values.remove("level_cap");
    assert!(ProgressionTuning::from_values(&values).is_err());
}

fn bare_zone() -> Zone {
    let mut cells = vec!["terrain.floor".to_string(); 4 * 4];
    for y in 0..4 {
        for x in 0..4 {
            if x == 0 || y == 0 || x == 3 || y == 3 {
                cells[y * 4 + x] = "terrain.wall".to_string();
            }
        }
    }
    Zone::from_cells("tiny", 4, 4, Point::new(1, 1), cells)
}

/// The experience commit fires one `LevelUp` per crossing, in ascending level
/// order, after the writes; the observer sees the committed level.
#[test]
fn experience_crossings_are_ordered_and_committed() {
    let mut broker = EntityBroker::new();
    let entity = broker.spawn();
    broker
        .insert_part(entity, PART_PROGRESSION, Box::new(Progression::default()))
        .expect("progression");
    broker
        .insert_part(entity, PART_LEVEL, Box::new(Level { level: 1 }))
        .expect("level");

    let mut ctx = SimContext::new(broker, bare_zone(), SimRng::from_seed(7));
    ctx.progression_tuning = ProgressionTuning::default();
    let _guard = install_xp_guard(&mut ctx);
    let seen = Arc::new(RwLock::new(Vec::new()));
    let log = seen.clone();
    ctx.register_observer::<tessera_core::events::LevelUp>(LATE, move |ctx, ev| {
        let level = ctx
            .broker
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .typed_part::<Level>(ev.target, &PartTypeId::new(PART_LEVEL))
            .map(|l| l.level)
            .unwrap_or(0);
        log.write()
            .unwrap_or_else(|p| p.into_inner())
            .push((ev.old_level, ev.new_level, level));
    });

    let outcome = ctx
        .dispatch(Xp {
            target: entity,
            amount: 300,
            source: XpSource::Console,
        })
        .expect("dispatch");
    assert!(matches!(outcome, EventOutcome::Handled));
    let seen = seen.read().unwrap_or_else(|p| p.into_inner()).clone();
    assert_eq!(
        seen,
        vec![(1, 2, 2), (2, 3, 3)],
        "one crossing per threshold"
    );
}

/// The guard cancels the award for an entity without the progression part.
#[test]
fn experience_guard_requires_the_part() {
    let mut broker = EntityBroker::new();
    let entity = broker.spawn();
    broker
        .insert_part(entity, PART_LEVEL, Box::new(Level { level: 1 }))
        .expect("level");
    let mut ctx = SimContext::new(broker, bare_zone(), SimRng::from_seed(7));
    let _guard = install_xp_guard(&mut ctx);
    let outcome = ctx
        .dispatch(Xp {
            target: entity,
            amount: 50,
            source: XpSource::Console,
        })
        .expect("dispatch");
    assert!(matches!(outcome, EventOutcome::Cancelled { .. }));
}

/// The native spend seams refuse overdrafts and negatives.
#[test]
fn spends_refuse_overdraft() {
    let mut p = Progression {
        xp: 0,
        skill_points: 3,
        attr_points: 1,
        study_tenths: 0,
    };
    assert!(p.spend_skill_points(4).is_err());
    assert!(p.spend_attr_points(2).is_err());
    assert!(p.spend_skill_points(-1).is_err());
    p.spend_skill_points(3).expect("exact balance is allowed");
    assert_eq!(p.skill_points, 0);
}

#[test]
fn part_names_are_the_documented_spellings() {
    assert_eq!(PART_PROGRESSION, "Progression");
    assert_eq!(PART_TEACHER, "Teacher");
    assert_eq!(PART_RACE, "Race");
    let _ = EARLY;
}
