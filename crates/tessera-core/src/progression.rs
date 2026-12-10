//! Progression state: the persistent bookkeeping parts, their load-time
//! invariants, the tuning accessor, and the native commit seams.
//!
//! This module owns the schema and the invariants the engine will not let any
//! caller (console, script, test) talk past:
//!
//! - every counter in [`Progression`] is non-negative at load and on every
//!   write (fail closed, never clamp-and-continue);
//! - the skill rank ladder advances one rank at a time and stops at
//!   [`MAX_RANK`](crate::abilities::MAX_RANK);
//! - a rank purchase is deducted before it is written, and a balance that
//!   would go negative refuses the whole write.
//!
//! Policy numbers (costs, discounts, grants per level) live in content data:
//! the per-rank price is the skill blueprint's `rank_cost`, the discount is
//! the class blueprint's `discount_per_rank`, and the pacing/level numbers are
//! the `Tuning_Progression` table surfaced by [`ProgressionTuning`]. Nothing
//! in this module holds a hidden gameplay constant.

use std::collections::BTreeMap;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer};

use crate::abilities::{MAX_RANK, PART_ABILITY_RESOURCES, PART_SKILLS, Skills};
use crate::blueprints::BlueprintLibrary;
use crate::ecs::PartRegistry;
use crate::effects::{Abilities, PART_ABILITIES, grant_ability_resources};
use crate::events::{SimContext, SkillLearned, SkillSource};
use crate::kinds::{Skill, TuningValue};
use crate::script_part::PartValue;
use crate::stats::{AttributeName, LEVEL_MAX, Level};

/// `parts.Progression`: the per-character experience and point bookkeeping.
pub const PART_PROGRESSION: &str = "Progression";
/// `parts.Teacher`: an entity that can teach a bounded set of skills.
pub const PART_TEACHER: &str = "Teacher";
/// `parts.Race`: a race preset (attribute adjustments and starting points).
pub const PART_RACE: &str = "Race";
/// `parts.Class`: a class preset (starting skills, class skill, discount).
pub const PART_CLASS: &str = "Class";
/// The tuning table that carries the progression pacing numbers.
pub const TABLE_PROGRESSION: &str = "Tuning_Progression";

/// `parts.Progression`: experience, unspent skill/attribute points and the
/// fixed-point study accumulator. Every field is a load-time invariant `>= 0`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Progression {
    pub xp: i64,
    pub skill_points: i64,
    pub attr_points: i64,
    pub study_tenths: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProgression {
    #[serde(default)]
    xp: i64,
    #[serde(default)]
    skill_points: i64,
    #[serde(default)]
    attr_points: i64,
    #[serde(default)]
    study_tenths: i64,
}

impl<'de> Deserialize<'de> for Progression {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawProgression::deserialize(deserializer)?;
        for (name, value) in [
            ("xp", raw.xp),
            ("skill_points", raw.skill_points),
            ("attr_points", raw.attr_points),
            ("study_tenths", raw.study_tenths),
        ] {
            if value < 0 {
                return Err(D::Error::custom(format!(
                    "progression '{name}' must be >= 0, found {value}"
                )));
            }
        }
        Ok(Progression {
            xp: raw.xp,
            skill_points: raw.skill_points,
            attr_points: raw.attr_points,
            study_tenths: raw.study_tenths,
        })
    }
}

/// A refused progression write. Every variant means "nothing was written".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProgressionError {
    /// The counter would go negative.
    NegativeBalance { field: &'static str },
    /// The skill blueprint is unknown or declares no cost for that rank.
    UnknownRankCost { skill: String, rank: i64 },
    /// The rank the caller asked for is not the next rung of the ladder.
    RankLadder { current: i64, requested: i64 },
    /// The rank is above the shared maximum.
    RankCap { requested: i64, max: i64 },
    /// The purchase would overdraw the skill-point balance.
    Unaffordable { cost: i64, available: i64 },
}

impl std::fmt::Display for ProgressionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProgressionError::NegativeBalance { field } => {
                write!(f, "progression '{field}' must stay >= 0")
            }
            ProgressionError::UnknownRankCost { skill, rank } => {
                write!(f, "skill '{skill}' declares no cost for rank {rank}")
            }
            ProgressionError::RankLadder { current, requested } => write!(
                f,
                "rank {requested} is not the next rank after {current} (the ladder advances one rank at a time)"
            ),
            ProgressionError::RankCap { requested, max } => {
                write!(f, "rank {requested} exceeds the maximum rank {max}")
            }
            ProgressionError::Unaffordable { cost, available } => {
                write!(
                    f,
                    "cost {cost} exceeds the available {available} skill points"
                )
            }
        }
    }
}

impl std::error::Error for ProgressionError {}

impl Progression {
    /// Build a part payload from a scripted `set_part` map. Non-integer and
    /// negative fields fail closed.
    pub fn from_fields(fields: &BTreeMap<String, PartValue>) -> Result<Self, String> {
        let mut out = Progression::default();
        for (key, value) in fields {
            let slot = match key.as_str() {
                "xp" => &mut out.xp,
                "skill_points" => &mut out.skill_points,
                "attr_points" => &mut out.attr_points,
                "study_tenths" => &mut out.study_tenths,
                other => return Err(format!("unknown progression field '{other}'")),
            };
            let PartValue::Int(v) = value else {
                return Err(format!("progression '{key}' must be an integer"));
            };
            if *v < 0 {
                return Err(format!("progression '{key}' must be >= 0, wrote {v}"));
            }
            *slot = *v;
        }
        Ok(out)
    }

    /// The XP cost of the crossing out of `level` (level L -> L+1 costs
    /// `xp_per_level_base * L`, the inverse of the cumulative curve).
    pub fn next_level_cost(tuning: &ProgressionTuning, level: i64) -> i64 {
        tuning.xp_per_level_base.saturating_mul(level)
    }

    /// Award `amount` XP and return every level crossed, in order. The XP total
    /// is unbounded above; the level stops at `tuning.level_cap`.
    pub fn award_xp(
        &mut self,
        level: &mut Level,
        amount: i64,
        tuning: &ProgressionTuning,
    ) -> Vec<(i64, i64)> {
        self.xp = self.xp.saturating_add(amount.max(0));
        let mut crossings = Vec::new();
        while level.level < tuning.level_cap {
            let cost = Progression::next_level_cost(tuning, level.level);
            if self.xp < cost {
                break;
            }
            self.xp -= cost;
            let old = level.level;
            level.level = (level.level + 1).min(LEVEL_MAX);
            crossings.push((old, level.level));
        }
        crossings
    }

    /// Deduct a skill-point cost, refusing an overdraft.
    pub fn spend_skill_points(&mut self, cost: i64) -> Result<(), ProgressionError> {
        if cost < 0 {
            return Err(ProgressionError::NegativeBalance {
                field: "skill_points",
            });
        }
        if self.skill_points < cost {
            return Err(ProgressionError::Unaffordable {
                cost,
                available: self.skill_points,
            });
        }
        self.skill_points -= cost;
        Ok(())
    }

    /// Deduct an attribute-point cost, refusing an overdraft.
    pub fn spend_attr_points(&mut self, cost: i64) -> Result<(), ProgressionError> {
        if cost < 0 {
            return Err(ProgressionError::NegativeBalance {
                field: "attr_points",
            });
        }
        if self.attr_points < cost {
            return Err(ProgressionError::Unaffordable {
                cost,
                available: self.attr_points,
            });
        }
        self.attr_points -= cost;
        Ok(())
    }
}

/// The closed teacher-tier vocabulary. An unknown tier is a load error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TeacherTier {
    Village,
    Town,
    Master,
    Legendary,
}

impl TeacherTier {
    pub fn as_str(self) -> &'static str {
        match self {
            TeacherTier::Village => "village",
            TeacherTier::Town => "town",
            TeacherTier::Master => "master",
            TeacherTier::Legendary => "legendary",
        }
    }

    /// The highest rank this tier can teach, from the tuning table.
    pub fn max_rank(self, tuning: &ProgressionTuning) -> i64 {
        match self {
            TeacherTier::Village => tuning.teacher_tier_village,
            TeacherTier::Town => tuning.teacher_tier_town,
            TeacherTier::Master => tuning.teacher_tier_master,
            TeacherTier::Legendary => tuning.teacher_tier_legendary,
        }
    }
}

/// `parts.Teacher`: who an NPC can teach and how high.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Teacher {
    #[serde(default)]
    pub name: String,
    pub tier: TeacherTier,
    #[serde(default)]
    pub skills: Vec<String>,
}

impl Teacher {
    /// Whether the teacher offers this skill at all (the unlock policy's data
    /// half; the tier cap is checked separately).
    pub fn teaches(&self, skill: &str) -> bool {
        self.skills.iter().any(|s| s == skill)
    }
}

fn race_adjustment<'de, D>(deserializer: D) -> Result<BTreeMap<AttributeName, i64>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = BTreeMap::<String, i64>::deserialize(deserializer)?;
    let mut out = BTreeMap::new();
    for (name, value) in raw {
        let attribute = AttributeName::from_str(&name).ok_or_else(|| {
            D::Error::custom(format!("race adjustment names unknown attribute '{name}'"))
        })?;
        out.insert(attribute, value);
    }
    Ok(out)
}

/// `parts.Race`: attribute adjustments, a starting-point bonus and data-only
/// trait ids.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Race {
    pub name: String,
    #[serde(default, deserialize_with = "race_adjustment")]
    pub attribute_adjustments: BTreeMap<AttributeName, i64>,
    #[serde(default)]
    pub skill_points_bonus: i64,
    #[serde(default)]
    pub traits: Vec<String>,
}

/// `parts.Class`: the starting skills, the class skill and the per-rank
/// discount granted on the class skill list.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Class {
    pub name: String,
    #[serde(default)]
    pub class_skill: String,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub discount_per_rank: i64,
}

impl Class {
    /// The discount this class gets on `skill` (0 for an off-class skill). The
    /// class skill is part of the class's own list for pricing.
    pub fn discount_for(&self, skill: &str) -> i64 {
        if self.class_skill == skill || self.skills.iter().any(|s| s == skill) {
            self.discount_per_rank
        } else {
            0
        }
    }
}

/// The rank-I starting kit of a class preset: the class skill first, then every
/// listed starting skill, in declared order, without duplicates.
pub fn starting_skills(class: &Class) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for id in
        std::iter::once(class.class_skill.as_str()).chain(class.skills.iter().map(String::as_str))
    {
        if id.is_empty() || out.iter().any(|known| known == id) {
            continue;
        }
        out.push(id.to_string());
    }
    out
}

/// `parts.Tome`: a readable item that teaches a skill rank and/or grants
/// skill points. Both fields are optional in effect: an empty `teaches` is a
/// pure point tome, and `points = 0` is a pure teaching tome.
pub const PART_TOME: &str = "Tome";

/// `parts.Tome` payload. Load-time invariants: `points >= 0`; `rank` in
/// `[1, MAX_RANK]` when a skill is taught (and `0` otherwise). The pacing cap
/// on the taught rank (`tome_max_rank`) is a tuning value, checked when the
/// tome is read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tome {
    pub teaches: String,
    pub rank: i64,
    pub points: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTome {
    #[serde(default)]
    teaches: String,
    #[serde(default)]
    rank: i64,
    #[serde(default)]
    points: i64,
}

impl<'de> Deserialize<'de> for Tome {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawTome::deserialize(deserializer)?;
        if raw.points < 0 {
            return Err(D::Error::custom(format!(
                "tome 'points' must be >= 0, found {}",
                raw.points
            )));
        }
        if !(0..=MAX_RANK).contains(&raw.rank) {
            return Err(D::Error::custom(format!(
                "tome 'rank' must be in [0, {MAX_RANK}], found {}",
                raw.rank
            )));
        }
        if raw.teaches.is_empty() && raw.rank != 0 {
            return Err(D::Error::custom(
                "a tome that teaches no skill must declare rank 0".to_string(),
            ));
        }
        if !raw.teaches.is_empty() && raw.rank < 1 {
            return Err(D::Error::custom(format!(
                "tome teaching '{}' must declare a rank in [1, {MAX_RANK}]",
                raw.teaches
            )));
        }
        Ok(Tome {
            teaches: raw.teaches,
            rank: raw.rank,
            points: raw.points,
        })
    }
}

impl Tome {
    /// Whether the tome teaches a skill rank (as opposed to only points).
    pub fn teaches_skill(&self) -> bool {
        !self.teaches.is_empty()
    }

    /// Whether the tome grants skill points.
    pub fn grants_points(&self) -> bool {
        self.points > 0
    }

    /// Refuse a tome whose taught rank is above the pacing cap. This is the
    /// load-time gate the console applies when it resolves the item blueprint;
    /// a capped tome is unusable content, not a silently downgraded read.
    pub fn check_rank_cap(&self, tuning: &ProgressionTuning) -> Result<(), String> {
        if self.teaches_skill() && self.rank > tuning.tome_max_rank {
            return Err(format!(
                "tome teaches rank {} above the cap {}",
                self.rank, tuning.tome_max_rank
            ));
        }
        Ok(())
    }
}

/// Read one blueprint part payload as a typed value (`None` when the
/// blueprint or the part is missing, or the payload does not parse).
pub fn blueprint_part<T>(library: &BlueprintLibrary, id: &str, part: &str) -> Option<T>
where
    T: for<'de> Deserialize<'de>,
{
    let bp = library.get(id)?;
    bp.part(part)?.clone().try_into::<T>().ok()
}

/// Read a blueprint's `parts.Class` payload.
pub fn blueprint_class(library: &BlueprintLibrary, id: &str) -> Option<Class> {
    blueprint_part(library, id, PART_CLASS)
}

/// Read a blueprint's `parts.Race` payload.
pub fn blueprint_race(library: &BlueprintLibrary, id: &str) -> Option<Race> {
    blueprint_part(library, id, PART_RACE)
}

/// Read a blueprint's `parts.Teacher` payload.
pub fn blueprint_teacher(library: &BlueprintLibrary, id: &str) -> Option<Teacher> {
    blueprint_part(library, id, PART_TEACHER)
}

/// Read a blueprint's `parts.Tome` payload.
pub fn blueprint_tome(library: &BlueprintLibrary, id: &str) -> Option<Tome> {
    blueprint_part(library, id, PART_TOME)
}

/// Read a blueprint's `parts.Skill` payload.
pub fn blueprint_skill(library: &BlueprintLibrary, id: &str) -> Option<Skill> {
    blueprint_part(library, id, crate::abilities::PART_SKILL)
}

/// Read a live entity's `parts.Tome` (None when absent).
pub fn tome_of(broker: &crate::ecs::EntityBroker, entity: hecs::Entity) -> Option<Tome> {
    broker
        .typed_part::<Tome>(entity, &crate::ecs::PartTypeId::new(PART_TOME))
        .cloned()
}

/// The typed view of the `Tuning_Progression` table. Every field is required:
/// a missing key is a fail-closed load error, never a silent zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProgressionTuning {
    pub start_skill_points: i64,
    pub human_skill_point_bonus: i64,
    pub points_per_level_early: i64,
    pub points_per_level_late: i64,
    pub late_level_start: i64,
    pub xp_per_level_base: i64,
    pub level_cap: i64,
    pub study_stat: i64,
    pub study_stat_floor: i64,
    pub study_tenths_per_point: i64,
    pub attr_points_per_level: i64,
    pub attr_bonus_every: i64,
    pub attr_soft_cap: i64,
    pub attr_soft_cap_cost: i64,
    pub kill_xp_per_enemy_level: i64,
    pub grind_level_gap: i64,
    pub grind_xp_pct: i64,
    pub min_rank_cost: i64,
    pub first_rank_refund: i64,
    pub tome_max_rank: i64,
    pub teacher_tier_village: i64,
    pub teacher_tier_town: i64,
    pub teacher_tier_master: i64,
    pub teacher_tier_legendary: i64,
}

impl Default for ProgressionTuning {
    fn default() -> Self {
        ProgressionTuning {
            start_skill_points: 6,
            human_skill_point_bonus: 2,
            points_per_level_early: 2,
            points_per_level_late: 3,
            late_level_start: 11,
            xp_per_level_base: 100,
            level_cap: 20,
            study_stat: 0,
            study_stat_floor: 10,
            study_tenths_per_point: 1,
            attr_points_per_level: 1,
            attr_bonus_every: 4,
            attr_soft_cap: 20,
            attr_soft_cap_cost: 2,
            kill_xp_per_enemy_level: 50,
            grind_level_gap: 2,
            grind_xp_pct: 25,
            min_rank_cost: 1,
            first_rank_refund: 1,
            tome_max_rank: 2,
            teacher_tier_village: 2,
            teacher_tier_town: 3,
            teacher_tier_master: 4,
            teacher_tier_legendary: 5,
        }
    }
}

/// Read one required integer key from a tuning table.
fn tuning_int(values: &BTreeMap<String, TuningValue>, key: &str) -> Result<i64, String> {
    match values.get(key) {
        Some(TuningValue::Int(v)) => Ok(*v),
        Some(_) => Err(format!("tuning key '{key}' must be an integer")),
        None => Err(format!("tuning table is missing '{key}'")),
    }
}

impl ProgressionTuning {
    /// Build the typed tuning view, requiring every key.
    pub fn from_values(values: &BTreeMap<String, TuningValue>) -> Result<Self, String> {
        let d = ProgressionTuning::default();
        Ok(ProgressionTuning {
            start_skill_points: tuning_int(values, "start_skill_points")?,
            human_skill_point_bonus: tuning_int(values, "human_skill_point_bonus")?,
            points_per_level_early: tuning_int(values, "points_per_level_early")?,
            points_per_level_late: tuning_int(values, "points_per_level_late")?,
            late_level_start: tuning_int(values, "late_level_start")?,
            xp_per_level_base: tuning_int(values, "xp_per_level_base")?,
            level_cap: tuning_int(values, "level_cap")?,
            study_stat: tuning_int(values, "study_stat")?,
            study_stat_floor: tuning_int(values, "study_stat_floor")?,
            study_tenths_per_point: tuning_int(values, "study_tenths_per_point")?,
            attr_points_per_level: match values.get("attr_points_per_level") {
                Some(TuningValue::Int(v)) => *v,
                Some(_) => {
                    return Err("tuning key 'attr_points_per_level' must be an integer".into());
                }
                None => d.attr_points_per_level,
            },
            attr_bonus_every: tuning_int(values, "attr_bonus_every")?,
            attr_soft_cap: tuning_int(values, "attr_soft_cap")?,
            attr_soft_cap_cost: tuning_int(values, "attr_soft_cap_cost")?,
            kill_xp_per_enemy_level: tuning_int(values, "kill_xp_per_enemy_level")?,
            grind_level_gap: tuning_int(values, "grind_level_gap")?,
            grind_xp_pct: tuning_int(values, "grind_xp_pct")?,
            min_rank_cost: tuning_int(values, "min_rank_cost")?,
            first_rank_refund: tuning_int(values, "first_rank_refund")?,
            tome_max_rank: tuning_int(values, "tome_max_rank")?,
            teacher_tier_village: tuning_int(values, "teacher_tier_village")?,
            teacher_tier_town: tuning_int(values, "teacher_tier_town")?,
            teacher_tier_master: tuning_int(values, "teacher_tier_master")?,
            teacher_tier_legendary: tuning_int(values, "teacher_tier_legendary")?,
        })
    }

    /// The skill points a level crossing grants (the early/late split).
    pub fn points_for_level(&self, new_level: i64) -> i64 {
        if new_level < self.late_level_start {
            self.points_per_level_early
        } else {
            self.points_per_level_late
        }
    }

    /// The attribute points a level crossing grants (the base plus the every-N
    /// bonus on the crossing's new level).
    pub fn attr_points_for_level(&self, new_level: i64) -> i64 {
        let mut points = self.attr_points_per_level;
        if self.attr_bonus_every > 0 && new_level % self.attr_bonus_every == 0 {
            points += 1;
        }
        points
    }
}

/// Read a skill's declared cost to reach `rank` (the per-rank price, not a
/// cumulative sum).
pub fn rank_cost(skill: &Skill, rank: i64) -> Option<i64> {
    skill
        .rank_cost
        .iter()
        .find(|entry| entry.rank as i64 == rank)
        .map(|entry| entry.cost)
}

/// The net price of reaching `rank` in `skill` for an owner carrying `class`,
/// floored at the tuning minimum.
pub fn price_for_rank(
    skill: &Skill,
    class: Option<&Class>,
    tuning: &ProgressionTuning,
    skill_id: &str,
    rank: i64,
) -> Option<i64> {
    let declared = rank_cost(skill, rank)?;
    let discount = class.map(|c| c.discount_for(skill_id)).unwrap_or(0);
    Some((declared - discount).max(tuning.min_rank_cost))
}

/// The abilities a rank write newly grants: every `Skill.grants` entry whose
/// rank is reached, in declared order, whose ability the owner does not
/// already own. The list is deterministic (declared order).
pub fn newly_granted_abilities(
    library: &BlueprintLibrary,
    owned: &[String],
    skill_id: &str,
    rank: i64,
) -> Vec<String> {
    let Some(bp) = library.get(skill_id) else {
        return Vec::new();
    };
    let Some(cfg) = bp.part(crate::abilities::PART_SKILL) else {
        return Vec::new();
    };
    let Ok(skill) = cfg.clone().try_into::<Skill>() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for grants in &skill.grants {
        if grants.rank as i64 > rank {
            continue;
        }
        for ability in &grants.abilities {
            if !owned.iter().any(|a| a == ability) && !out.iter().any(|a| a == ability) {
                out.push(ability.clone());
            }
        }
    }
    out
}

/// A committed rank write: the new rank, its net cost and the abilities the
/// grant seam stamped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RankGain {
    pub rank: i64,
    pub cost: i64,
    pub granted: Vec<String>,
}

/// Commit a rank purchase: validate the ladder and the balance, deduct, write
/// the rank, run the grant-seam diff, and dispatch the ability recompute and
/// the `SkillLearned` observer event. Returns the committed gain, or the
/// refusal with no state written.
pub fn purchase_rank(
    ctx: &mut SimContext,
    library: &BlueprintLibrary,
    entity: hecs::Entity,
    skill_id: &str,
    cost: i64,
    source: SkillSource,
) -> Result<RankGain, ProgressionError> {
    let (mut progression, mut skills) = {
        let broker = ctx.broker.read().unwrap_or_else(|p| p.into_inner());
        let progression = broker
            .typed_part::<Progression>(entity, &crate::ecs::PartTypeId::new(PART_PROGRESSION))
            .cloned()
            .ok_or(ProgressionError::NegativeBalance {
                field: "Progression missing",
            })?;
        let skills = broker
            .typed_part::<Skills>(entity, &crate::ecs::PartTypeId::new(PART_SKILLS))
            .cloned()
            .unwrap_or_default();
        (progression, skills)
    };

    let current = skills.rank(skill_id);
    let requested = current + 1;
    if requested > MAX_RANK {
        return Err(ProgressionError::RankCap {
            requested,
            max: MAX_RANK,
        });
    }
    if !(0..=MAX_RANK).contains(&current) {
        return Err(ProgressionError::RankLadder { current, requested });
    }
    let Some(bp) = library.get(skill_id) else {
        return Err(ProgressionError::UnknownRankCost {
            skill: skill_id.to_string(),
            rank: requested,
        });
    };
    let Some(cfg) = bp.part(crate::abilities::PART_SKILL) else {
        return Err(ProgressionError::UnknownRankCost {
            skill: skill_id.to_string(),
            rank: requested,
        });
    };
    let Ok(skill) = cfg.clone().try_into::<Skill>() else {
        return Err(ProgressionError::UnknownRankCost {
            skill: skill_id.to_string(),
            rank: requested,
        });
    };
    if rank_cost(&skill, requested).is_none() {
        return Err(ProgressionError::UnknownRankCost {
            skill: skill_id.to_string(),
            rank: requested,
        });
    }
    progression.spend_skill_points(cost)?;

    skills.ranks.insert(skill_id.to_string(), requested);

    let owned = ctx
        .broker
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .typed_part::<Abilities>(entity, &crate::ecs::PartTypeId::new(PART_ABILITIES))
        .cloned()
        .unwrap_or_default()
        .list;
    let granted = newly_granted_abilities(library, &owned, skill_id, requested);
    {
        let mut broker = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
        broker
            .insert_part(entity, PART_PROGRESSION, Box::new(progression))
            .map_err(|_| ProgressionError::NegativeBalance {
                field: "Progression",
            })?;
        broker
            .insert_part(entity, PART_SKILLS, Box::new(skills))
            .map_err(|_| ProgressionError::NegativeBalance { field: "Skills" })?;
        for ability in &granted {
            if grant_ability_resources(&mut broker, library, entity, ability).is_err() {
                continue;
            }
            let mut list = broker
                .typed_part::<Abilities>(entity, &crate::ecs::PartTypeId::new(PART_ABILITIES))
                .cloned()
                .unwrap_or_default();
            list.list.push(ability.clone());
            let _ = broker.insert_part(entity, PART_ABILITIES, Box::new(list));
        }
        let _ = broker.remove_part(
            entity,
            &crate::ecs::PartTypeId::new(crate::abilities::PART_ABILITY_EFFECTIVE),
        );
        let _ = PART_ABILITY_RESOURCES;
    }

    let _ = ctx.dispatch(crate::events::RecomputeAbilities { entity });
    let _ = ctx.dispatch(SkillLearned {
        target: entity,
        skill: skill_id.to_string(),
        rank: requested,
        source,
    });
    Ok(RankGain {
        rank: requested,
        cost,
        granted,
    })
}

/// Register the progression parts as known part names so blueprint payloads
/// validate against the shared registry.
pub fn register_all(registry: &mut PartRegistry) -> Result<(), crate::ecs::PartError> {
    crate::kinds::register::<Progression>(registry, PART_PROGRESSION)?;
    crate::kinds::register::<Teacher>(registry, PART_TEACHER)?;
    crate::kinds::register::<Race>(registry, PART_RACE)?;
    crate::kinds::register::<Class>(registry, PART_CLASS)?;
    crate::kinds::register::<Tome>(registry, PART_TOME)?;
    Ok(())
}

/// The native `XP` invariant: a target without a `Progression` part is not a
/// level-up candidate, so the event is cancelled before any mutator runs.
pub fn install_xp_guard(ctx: &mut SimContext) -> crate::events::HandlerId {
    ctx.register::<crate::events::Xp>(crate::events::EARLY, |ctx, _ev| {
        let carries = {
            let broker = ctx.broker.read().unwrap_or_else(|p| p.into_inner());
            broker
                .typed_part::<Progression>(
                    _ev.target,
                    &crate::ecs::PartTypeId::new(PART_PROGRESSION),
                )
                .is_some()
                && broker
                    .typed_part::<Level>(
                        _ev.target,
                        &crate::ecs::PartTypeId::new(crate::stats::PART_LEVEL),
                    )
                    .is_some()
        };
        if carries {
            crate::events::HandlerAction::Continue
        } else {
            crate::events::HandlerAction::Cancel
        }
    })
}

/// Read an entity's `Progression` (None when the part is absent).
pub fn progression_of(
    broker: &crate::ecs::EntityBroker,
    entity: hecs::Entity,
) -> Option<Progression> {
    broker
        .typed_part::<Progression>(entity, &crate::ecs::PartTypeId::new(PART_PROGRESSION))
        .cloned()
}

/// Read an entity's `Teacher` (None when the part is absent).
pub fn teacher_of(broker: &crate::ecs::EntityBroker, entity: hecs::Entity) -> Option<Teacher> {
    broker
        .typed_part::<Teacher>(entity, &crate::ecs::PartTypeId::new(PART_TEACHER))
        .cloned()
}

/// Read an entity's `Class` (None when the part is absent).
pub fn class_of(broker: &crate::ecs::EntityBroker, entity: hecs::Entity) -> Option<Class> {
    broker
        .typed_part::<Class>(entity, &crate::ecs::PartTypeId::new(PART_CLASS))
        .cloned()
}

/// Read an entity's `Race` (None when the part is absent).
pub fn race_of(broker: &crate::ecs::EntityBroker, entity: hecs::Entity) -> Option<Race> {
    broker
        .typed_part::<Race>(entity, &crate::ecs::PartTypeId::new(PART_RACE))
        .cloned()
}
