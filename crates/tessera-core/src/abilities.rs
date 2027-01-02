//! Ability schema extensions and the per-entity ability resource state.
//!
//! Native owns everything stateful here: the per-ability charge/cooldown pools
//! ([`AbilityResources`]), their lazy game-time accrual and spend timing, the
//! skill-rank read ([`Skills`]), the per-rank scaling declaration ([`Scaling`]),
//! and the shape of the script-written effective-value cache
//! ([`AbilityEffective`]). Scripts own the *rules*: the ability rules
//! handler computes the cache once at its declared dirtying points, and every
//! native resolution path reads the cache (or the raw blueprint declaration
//! when the ability declares no scaling), never calling a script.
//!
//! Determinism: every container is a `BTreeMap` (sorted iteration), and the
//! pool sweep visits abilities in id order.

use std::collections::BTreeMap;

use hecs::Entity;
use serde::{Deserialize, Deserializer, Serialize};

use crate::blueprints::BlueprintLibrary;
use crate::ecs::EntityBroker;
use crate::script_part::PartValue;

/// `parts.Skill` (the skill kind payload; the grant seam reads its rank table).
pub const PART_SKILL: &str = "Skill";
/// `parts.Skills`: the owner's current rank per skill id.
pub const PART_SKILLS: &str = "Skills";
/// `parts.Scaling`: `{ per_rank = { <key> = <delta> } }` on an ability.
pub const PART_SCALING: &str = "Scaling";
/// `parts.Reactive`: the reactive trigger declaration on an ability.
pub const PART_REACTIVE: &str = "Reactive";
/// The per-entity runtime resource state (one pool per granted ability).
pub const PART_ABILITY_RESOURCES: &str = "AbilityResources";
/// The script-written effective-value cache (never persisted; rebuilt on load).
pub const PART_ABILITY_EFFECTIVE: &str = "AbilityEffective";

/// The highest skill rank content may declare.
pub const MAX_RANK: i64 = 5;

/// The closed per-rank scaling vocabulary. A `_pct` key is a percentage delta
/// (negative = faster/cheaper); every other key is a flat integer delta.
pub const SCALING_KEYS: &[&str] = &[
    "damage",
    "mult",
    "acc_bonus",
    "recharge_pct",
    "charges",
    "ward",
];

// ---------------------------------------------------------------------------
// Scaling
// ---------------------------------------------------------------------------

/// `parts.Scaling`: the per-rank scaling steps of one ability. Unknown keys are
/// a load error (the closed vocabulary above), as are non-integer values.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Scaling {
    pub per_rank: BTreeMap<String, i64>,
    /// Rank thresholds: a one-time step that applies once the owner's rank in
    /// the granting skill reaches `rank` (e.g. "thrust max 3 -> 4 at Blade IV").
    pub thresholds: Vec<RankThreshold>,
}

/// One rank-threshold step: applied (once) when `current rank >= rank`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RankThreshold {
    pub rank: i64,
    #[serde(default)]
    pub deltas: BTreeMap<String, i64>,
}

/// Raw deserialize shape; [`Scaling`] validates the key set before it is
/// accepted, so malformed content fails at load rather than at use.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawScaling {
    #[serde(default)]
    per_rank: BTreeMap<String, i64>,
    #[serde(default)]
    thresholds: Vec<RankThreshold>,
}

impl Scaling {
    /// Fail closed on a key outside the closed scaling vocabulary.
    pub fn validate_keys(per_rank: &BTreeMap<String, i64>) -> Result<(), String> {
        for key in per_rank.keys() {
            if !SCALING_KEYS.contains(&key.as_str()) {
                return Err(format!(
                    "unknown scaling key '{key}' (expected one of {SCALING_KEYS:?})"
                ));
            }
        }
        Ok(())
    }

    /// The scaled delta for `key` after `steps` rank increments.
    pub fn delta(&self, key: &str, steps: i64) -> i64 {
        self.per_rank.get(key).copied().unwrap_or(0) * steps
    }
}

impl<'de> Deserialize<'de> for Scaling {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawScaling::deserialize(deserializer)?;
        Scaling::validate_keys(&raw.per_rank).map_err(serde::de::Error::custom)?;
        for threshold in &raw.thresholds {
            if threshold.rank < 1 || threshold.rank > MAX_RANK {
                return Err(serde::de::Error::custom(format!(
                    "scaling threshold rank {} outside 1..={MAX_RANK}",
                    threshold.rank
                )));
            }
            Scaling::validate_keys(&threshold.deltas).map_err(serde::de::Error::custom)?;
        }
        Ok(Scaling {
            per_rank: raw.per_rank,
            thresholds: raw.thresholds,
        })
    }
}

// ---------------------------------------------------------------------------
// Skills
// ---------------------------------------------------------------------------

/// `parts.Skills`: the owner's rank in each skill (`ranks = { Skill_Blade = 2 }`).
/// The rank is clamped to `[0, MAX_RANK]` at load; the grant seam reads it to
/// derive an ability's `granted_rank`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Skills {
    pub ranks: BTreeMap<String, i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSkills {
    #[serde(default)]
    ranks: BTreeMap<String, i64>,
}

impl Skills {
    pub fn rank(&self, skill: &str) -> i64 {
        self.ranks.get(skill).copied().unwrap_or(0)
    }

    /// Build the rank map from a script `set_part` payload. Non-integer values
    /// and ranks outside `[0, MAX_RANK]` fail closed.
    pub fn from_fields(fields: &BTreeMap<String, PartValue>) -> Result<Self, String> {
        let mut ranks = BTreeMap::new();
        for (skill, value) in fields {
            let rank = match value {
                PartValue::Int(v) => *v,
                other => {
                    return Err(format!(
                        "skill '{skill}' rank must be an integer, wrote {other:?}"
                    ));
                }
            };
            if !(0..=MAX_RANK).contains(&rank) {
                return Err(format!(
                    "skill '{skill}' rank {rank} is outside [0, {MAX_RANK}]"
                ));
            }
            ranks.insert(skill.clone(), rank);
        }
        Ok(Skills { ranks })
    }
}

impl<'de> Deserialize<'de> for Skills {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawSkills::deserialize(deserializer)?;
        for (id, rank) in &raw.ranks {
            if !(0..=MAX_RANK).contains(rank) {
                return Err(serde::de::Error::custom(format!(
                    "skill '{id}' declares rank {rank} outside [0, {MAX_RANK}]"
                )));
            }
        }
        Ok(Skills { ranks: raw.ranks })
    }
}

// ---------------------------------------------------------------------------
// Reactive declaration
// ---------------------------------------------------------------------------

/// One reactive trigger name. The vocabulary is closed: an unknown name is a
/// load error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReactiveTrigger {
    /// The owner's attack missed.
    Missed,
    /// The owner's attack was blocked.
    Blocked,
    /// An attack is incoming at the owner (before any draw).
    AttackIncoming,
}

impl ReactiveTrigger {
    pub fn name(self) -> &'static str {
        match self {
            ReactiveTrigger::Missed => "missed",
            ReactiveTrigger::Blocked => "blocked",
            ReactiveTrigger::AttackIncoming => "attack_incoming",
        }
    }
}

/// `parts.Reactive = { on = ["missed"], once_per_fight = false }`: which combat
/// events fire the ability's declarative resolution, and whether the
/// per-encounter counter gates it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reactive {
    #[serde(default)]
    pub on: Vec<ReactiveTrigger>,
    #[serde(default)]
    pub once_per_fight: bool,
}

impl Reactive {
    pub fn triggers(&self, trigger: ReactiveTrigger) -> bool {
        self.on.contains(&trigger)
    }
}

// ---------------------------------------------------------------------------
// Resource state
// ---------------------------------------------------------------------------

/// One ability's runtime pool: charge count, recharge/cooldown timers and the
/// grant rank that anchors per-rank scaling.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceState {
    /// Current charges (charge-pool abilities).
    #[serde(default)]
    pub charges: i64,
    /// Pool size.
    #[serde(default)]
    pub max: i64,
    /// Game-time units per regained charge; `0` = never recharges.
    #[serde(default)]
    pub recharge: i64,
    /// Game time the pool last gained a credit (lazy accrual anchor).
    #[serde(default)]
    pub acc_epoch: i64,
    /// Cooldown deadline (game time). `<= now` means ready.
    #[serde(default)]
    pub cd_until: i64,
    /// Skill rank that granted the ability (the scaling base).
    #[serde(default)]
    pub granted_rank: i64,
    /// Per-encounter counters (`once_per_fight` reactive uses).
    #[serde(default)]
    pub once: BTreeMap<String, i64>,
}

impl ResourceState {
    /// A pool stamped at grant time, full.
    pub fn at_grant(max: i64, recharge: i64, granted_rank: i64) -> Self {
        Self {
            charges: max,
            max,
            recharge,
            acc_epoch: 0,
            cd_until: 0,
            granted_rank,
            once: BTreeMap::new(),
        }
    }

    /// Lazy game-time accrual: credit `(now - acc_epoch) / recharge` steps,
    /// capped at `max`; a full pool moves the epoch to `now` so no credit is
    /// banked while full. `recharge <= 0` never accrues.
    pub fn recharge_at(&mut self, now: i64) {
        if self.recharge <= 0 || self.max <= 0 {
            return;
        }
        if self.charges >= self.max {
            self.acc_epoch = now;
            return;
        }
        let steps = (now - self.acc_epoch) / self.recharge;
        if steps <= 0 {
            return;
        }
        self.charges = (self.charges + steps).min(self.max);
        self.acc_epoch += steps * self.recharge;
        if self.charges >= self.max {
            self.acc_epoch = now;
        }
    }

    /// Whether a use is legal at `now`: a pool charge available (free for a
    /// cooldown-only ability) and no live cooldown.
    pub fn ready(&self, now: i64) -> bool {
        let has_charge = self.max <= 0 || self.charges > 0;
        has_charge && now >= self.cd_until
    }

    /// Commit one use at `now`: consume a charge (charge pools only) and, when
    /// `cooldown > 0`, start the cooldown. `false` when the pool is not ready.
    pub fn spend(&mut self, now: i64, cooldown: i64) -> bool {
        if !self.ready(now) {
            return false;
        }
        if self.max > 0 {
            self.charges -= 1;
        }
        if cooldown > 0 {
            self.cd_until = now + cooldown;
        }
        true
    }
}

/// `parts.AbilityResources`: the per-entity ability resource state, keyed by
/// ability id. Deterministic iteration: `BTreeMap`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AbilityResources {
    #[serde(default)]
    pub entries: BTreeMap<String, ResourceState>,
}

impl AbilityResources {
    pub fn state(&self, ability: &str) -> Option<&ResourceState> {
        self.entries.get(ability)
    }

    pub fn state_mut(&mut self, ability: &str) -> Option<&mut ResourceState> {
        self.entries.get_mut(ability)
    }

    /// The declaration of one ability's pool (`max`, `recharge`, `cooldown`)
    /// is authoritative from content, but the cache may scale the pool size
    /// and recharge rate; callers sync those fields on recompute.
    pub fn ready(&self, ability: &str, now: i64) -> bool {
        self.state(ability).is_some_and(|s| s.ready(now))
    }

    /// Accrue every pool at `now`, in ability-id order.
    pub fn recharge_all(&mut self, now: i64) {
        for state in self.entries.values_mut() {
            state.recharge_at(now);
        }
    }

    /// Commit one use of `ability` at `now`; `false` when no pool exists or
    /// the pool is not ready.
    pub fn spend(&mut self, ability: &str, now: i64, cooldown: i64) -> bool {
        match self.entries.get_mut(ability) {
            Some(state) => state.spend(now, cooldown),
            None => false,
        }
    }

    /// Refill every pool and clear the per-encounter counters (the encounter
    /// boundary reset).
    pub fn reset_encounter(&mut self) {
        for state in self.entries.values_mut() {
            state.charges = state.max;
            state.cd_until = 0;
            state.once.clear();
        }
    }

    /// Consume a once-per-encounter counter keyed by `counter`. `false` when
    /// the counter was already spent.
    pub fn consume_once(&mut self, ability: &str, counter: &str, limit: i64) -> bool {
        let Some(state) = self.entries.get_mut(ability) else {
            return false;
        };
        let used = state.once.get(counter).copied().unwrap_or(0);
        if used >= limit {
            return false;
        }
        state.once.insert(counter.to_string(), used + 1);
        true
    }
}

// ---------------------------------------------------------------------------
// Effective-value cache (script-written, native-read)
// ---------------------------------------------------------------------------

/// One ability's effective (rank-scaled) numbers, as written by the ability
/// rules handler.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EffectiveAbility {
    pub max: i64,
    pub recharge: i64,
    pub cooldown: i64,
    #[serde(default)]
    pub lo: i64,
    #[serde(default)]
    pub hi: i64,
    #[serde(default)]
    pub mult: i64,
    #[serde(default)]
    pub acc_bonus: i64,
    #[serde(default)]
    pub ward: i64,
}

impl EffectiveAbility {
    /// The `mult` field defaults to the neutral 100 so a cache written without
    /// it multiplies by one.
    pub fn mult_or_default(&self) -> i64 {
        if self.mult == 0 { 100 } else { self.mult }
    }
}

/// `parts.AbilityEffective`: the per-entity effective-value cache. Native code
/// never computes it; the ability rules handler writes it, and every hot-path
/// reader consults it (a missing entry falls back to the raw blueprint parts,
/// so an ability without scaling stays script-free).
///
/// The script write surface is a flat integer map keyed `"<ability id>.<field>"`
/// (the host's `set_part` payload is a flat scalar map); [`Self::from_fields`]
/// folds and validates it into the typed cache.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AbilityEffective {
    #[serde(default)]
    pub entries: BTreeMap<String, EffectiveAbility>,
}

impl AbilityEffective {
    /// Fields the rules handler may write for one ability entry.
    pub const FIELDS: &'static [&'static str] = &[
        "max",
        "recharge",
        "cooldown",
        "lo",
        "hi",
        "mult",
        "acc_bonus",
        "ward",
    ];

    /// Build the typed cache from the flat script write map. Unknown ability
    /// fields, malformed keys and non-integer values fail closed.
    pub fn from_fields(fields: &BTreeMap<String, PartValue>) -> Result<Self, String> {
        let mut entries: BTreeMap<String, EffectiveAbility> = BTreeMap::new();
        for (key, value) in fields {
            let (ability, field) = key.split_once('.').ok_or_else(|| {
                format!("effective ability key '{key}' must be '<ability id>.<field>'")
            })?;
            if ability.is_empty() {
                return Err(format!("effective ability key '{key}' has an empty id"));
            }
            if !Self::FIELDS.contains(&field) {
                return Err(format!(
                    "unknown effective ability field '{field}' (expected one of {:?})",
                    Self::FIELDS
                ));
            }
            let int = match value {
                PartValue::Int(v) => *v,
                other => {
                    return Err(format!(
                        "effective ability field '{key}' must be an integer, wrote {other:?}"
                    ));
                }
            };
            let entry = entries.entry(ability.to_string()).or_default();
            match field {
                "max" => entry.max = int,
                "recharge" => entry.recharge = int,
                "cooldown" => entry.cooldown = int,
                "lo" => entry.lo = int,
                "hi" => entry.hi = int,
                "mult" => entry.mult = int,
                "acc_bonus" => entry.acc_bonus = int,
                "ward" => entry.ward = int,
                _ => unreachable!("field checked above"),
            }
        }
        Ok(AbilityEffective { entries })
    }

    pub fn get(&self, ability: &str) -> Option<&EffectiveAbility> {
        self.entries.get(ability)
    }
}

// ---------------------------------------------------------------------------
// Blueprint bridge contract
// ---------------------------------------------------------------------------

/// The native projection of an ability blueprint the ability rules handler
/// needs to compute the cache. Native-owned so the script surface never walks
/// TOML: one call returns the declaration and its scaling steps.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AbilityDeclaration {
    pub max: i64,
    pub recharge: i64,
    pub cooldown: i64,
    pub lo: i64,
    pub hi: i64,
    pub mult: i64,
    pub acc_bonus: i64,
    /// Whether the blueprint declares a `parts.Damage` at all.
    pub has_damage: bool,
    /// Whether that damage part forces a critical (`forced_crit`).
    pub forced_crit: bool,
    /// The declared damage type (empty when there is no damage part).
    pub dtype: String,
    /// The stat the declared hit scales with (empty when there is no damage
    /// part).
    pub stat: String,
    /// Whether the declared hit bypasses the accuracy/AC term and the block
    /// step (the armor-defeating strike).
    pub ignores_ac: bool,
    pub per_rank: BTreeMap<String, i64>,
    /// The one-time rank-threshold steps (rank + deltas).
    pub thresholds: Vec<RankThreshold>,
    /// Every skill grant entry that lists this ability: `(skill id, rank)`.
    pub grants: Vec<(String, i64)>,
}

impl AbilityDeclaration {
    /// Project one resolved ability blueprint. Malformed parts yield `None`
    /// (fail closed; the caller leaves the ability on its raw declaration).
    pub fn from_blueprint(bp: &crate::blueprints::Blueprint) -> Option<Self> {
        let charges: crate::effects::Charges = bp
            .part(crate::effects::PART_CHARGES)?
            .clone()
            .try_into()
            .ok()?;
        let mut decl = AbilityDeclaration {
            max: charges.max,
            recharge: charges.recharge,
            cooldown: charges.cooldown,
            mult: 100,
            ..AbilityDeclaration::default()
        };
        if let Some(cfg) = bp.part(crate::effects::PART_DAMAGE) {
            let dmg: crate::effects::Damage = cfg.clone().try_into().ok()?;
            decl.has_damage = true;
            decl.lo = dmg.lo;
            decl.hi = dmg.hi;
            decl.mult = dmg.mult;
            decl.acc_bonus = dmg.acc_bonus;
            decl.dtype = dmg.dtype;
            decl.stat = dmg.stat;
            decl.forced_crit = dmg.forced_crit;
            decl.ignores_ac = dmg.ignores_ac;
        }
        if let Some(cfg) = bp.part(PART_SCALING) {
            let scaling: Scaling = cfg.clone().try_into().ok()?;
            decl.per_rank = scaling.per_rank;
            decl.thresholds = scaling.thresholds;
        }
        Some(decl)
    }
}

/// Read one ability's declaration from the content library, including the
/// skill grant entries that list it (the script's scaling anchor).
pub fn ability_declaration(
    library: &BlueprintLibrary,
    ability: &str,
) -> Option<AbilityDeclaration> {
    let mut decl = AbilityDeclaration::from_blueprint(library.get(ability)?)?;
    for id in library.ids() {
        let Some(bp) = library.get(id) else {
            continue;
        };
        let Some(cfg) = bp.part(PART_SKILL) else {
            continue;
        };
        let Ok(skill) = cfg.clone().try_into::<crate::kinds::Skill>() else {
            continue;
        };
        for grants in &skill.grants {
            if grants.abilities.iter().any(|a| a == ability) {
                decl.grants.push((id.clone(), grants.rank as i64));
            }
        }
    }
    decl.grants.sort();
    Some(decl)
}

/// Read one ability's `parts.Reactive`, if any.
pub fn ability_reactive(library: &BlueprintLibrary, ability: &str) -> Option<Reactive> {
    let bp = library.get(ability)?;
    bp.part(PART_REACTIVE)?.clone().try_into().ok()
}

/// Read the owner's `parts.Skills` rank table from the broker.
pub fn skills_of(broker: &EntityBroker, entity: Entity) -> Option<Skills> {
    broker
        .typed_part::<Skills>(entity, &crate::ecs::PartTypeId::new(PART_SKILLS))
        .cloned()
}

/// The skill rank that granted `ability`: the highest declared rank whose
/// `grants` table lists it. Entities with no `Skills` part grant at rank 1 with
/// no scaling (the legacy shape); an ability no skill lists also grants at 1.
pub fn granted_rank(library: &BlueprintLibrary, skills: Option<&Skills>, ability: &str) -> i64 {
    let Some(skills) = skills else {
        return 1;
    };
    let mut granted = 1;
    for (skill_id, rank) in &skills.ranks {
        let Some(bp) = library.get(skill_id) else {
            continue;
        };
        let Some(cfg) = bp.part(PART_SKILL) else {
            continue;
        };
        let Ok(skill) = cfg.clone().try_into::<crate::kinds::Skill>() else {
            continue;
        };
        for grants in &skill.grants {
            if grants.abilities.iter().any(|a| a == ability) && grants.rank as i64 <= *rank {
                granted = granted.max(grants.rank as i64);
            }
        }
    }
    granted
}

/// The rank steps to scale by: the owner's current rank in the granting skill
/// minus the rank that granted the ability, floored at zero.
pub fn rank_steps(library: &BlueprintLibrary, skills: Option<&Skills>, ability: &str) -> i64 {
    let granted = granted_rank(library, skills, ability);
    let Some(skills) = skills else {
        return 0;
    };
    let mut current = granted;
    for (skill_id, rank) in &skills.ranks {
        let Some(bp) = library.get(skill_id) else {
            continue;
        };
        let Some(cfg) = bp.part(PART_SKILL) else {
            continue;
        };
        let Ok(skill) = cfg.clone().try_into::<crate::kinds::Skill>() else {
            continue;
        };
        if skill
            .grants
            .iter()
            .any(|g| g.abilities.iter().any(|a| a == ability))
        {
            current = current.max(*rank);
        }
    }
    (current - granted).max(0)
}
