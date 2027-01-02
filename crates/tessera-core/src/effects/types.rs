use std::collections::BTreeMap;

use serde::Deserialize;

use crate::ecs::PartError;

// ---------------------------------------------------------------------------
// Part names
// ---------------------------------------------------------------------------

/// `parts.Ability` (the content-kind part name; targeting reads it).
pub const PART_ABILITY: &str = "Ability";
/// `parts.Abilities`: the ownership stub — the ability ids an entity is
/// granted (`list = ["Ability_ShieldBash"]`). The grant seam
/// ([`grant_ability_resources`]) resolves each id's `parts.Charges` into an
/// entity charge pool.
pub const PART_ABILITIES: &str = "Abilities";
/// `parts.Charges`: `{ max, recharge }` declared on an ability blueprint, or
/// the runtime pool `{ max, recharge, charges }` stamped on its owner.
pub const PART_CHARGES: &str = "Charges";
/// `parts.Damage`: `{ lo, hi, dtype, stat, acc_bonus }` — a declarative hit.
pub const PART_DAMAGE: &str = "Damage";
/// `parts.Effect`: `{ applies = [...], push = N, script = "" }` — declarative
/// consequences of an ability use.
pub const PART_EFFECT: &str = "Effect";
/// `parts.Modifiers`: the additive/percent modifier list of a status.
pub const PART_MODIFIERS: &str = "Modifiers";
/// `parts.ChargeMove`: `{ range = 7, block_tags = ["chokepoint"] }` — the
/// declarative movement half of a line-charging ability. Native owns the walk
/// (straight Chebyshev ray, occupancy legality, the origin-cell veto).
pub const PART_CHARGE_MOVE: &str = "ChargeMove";
/// `parts.MarkBonus`: `{ status = "Status_X", damage_flat = 2 }` — the flat
/// damage an ability adds against its own marked target.
pub const PART_MARK_BONUS: &str = "MarkBonus";
/// `parts.Derived`: the rebuild-only derived-stat cache (never computed by
/// native code; invalidation clears it, rules scripts rewrite it).
pub const PART_DERIVED: &str = "Derived";
/// The per-entity applied-status store (runtime state, not content).
pub const PART_STATUS_EFFECTS: &str = "StatusEffects";

/// Independent stacking is capped at a fixed 8 instances per status id,
/// first-expired-first-out (a deterministic cap, not an open knob).
pub const INDEPENDENT_CAP: usize = 8;

/// Label of the combat RNG stream. Both the native attack resolver and the
/// declarative `Damage` roll draw from this one persistent named stream (the
/// same one the script-visible `engine.rng("combat")` names), never from the
/// parent context stream.
pub const COMBAT_STREAM_LABEL: &str = "combat";

/// Label of the status RNG stream: every application-chance roll draws from
/// this one persistent named stream, so adding a roll here can never shift a
/// combat draw.
pub const STATUS_STREAM_LABEL: &str = "status";

/// `Tuning_Combat` key: resistance points per attribute point above 10.
pub const STATUS_PER_PT_KEY: &str = "status_per_pt";
/// Fallback when the tuning table does not carry the key.
pub const STATUS_PER_PT_DEFAULT: i64 = 2;
/// The application-chance clamp.
pub const STATUS_CHANCE_MIN: i64 = 5;
/// The application-chance clamp.
pub const STATUS_CHANCE_MAX: i64 = 95;
/// Toughness points that remove one percent of a shortenable duration.
pub(super) const TOUGHNESS_SHORTEN_PER_PT: i64 = 2;

// ---------------------------------------------------------------------------
// Declarative effect parts
// ---------------------------------------------------------------------------

/// `parts.Charges`: an ability's resource declaration. Blueprints author
/// `{ max = 3, recharge = 1200 }` (game-time units per charge) for a charge
/// pool or `{ max = 0, recharge = 0, cooldown = 1500 }` for a flat cooldown.
/// The two limits are exclusive in data: declaring `max > 0` and
/// `cooldown > 0` together is a load error. The native grant seam stamps the
/// entity's [`crate::abilities::AbilityResources`] pool from this declaration.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Charges {
    pub max: i64,
    pub recharge: i64,
    /// Flat cooldown in game time; `0` = none. Exclusive with a charge pool.
    #[serde(default)]
    pub cooldown: i64,
}

impl Charges {
    /// Fail-closed declaration validation: a charge pool and a flat cooldown
    /// cannot both be declared, and negative numbers are content errors.
    pub fn validate(&self) -> Result<(), String> {
        if self.max < 0 || self.recharge < 0 || self.cooldown < 0 {
            return Err(format!(
                "charge declaration has a negative value (max {}, recharge {}, cooldown {})",
                self.max, self.recharge, self.cooldown
            ));
        }
        if self.max > 0 && self.cooldown > 0 {
            return Err(format!(
                "charge declaration declares both a pool (max {}) and a cooldown ({}); the limits are exclusive",
                self.max, self.cooldown
            ));
        }
        Ok(())
    }
}

/// `parts.Damage`: a declarative hit `lo..=hi` of `dtype`, scaled by `stat`,
/// with a to-hit bonus. The roll consumes a forked RNG stream and is
/// dispatched as the existing `TakeDamage` event; accuracy/armor resolution
/// is later work.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Damage {
    pub lo: i64,
    pub hi: i64,
    /// Damage type tag carried through `TakeDamage` (`"blunt"`, ...).
    pub dtype: String,
    /// The stat the hit scales with (reserved for later resolution).
    pub stat: String,
    #[serde(default)]
    pub acc_bonus: i64,
    /// Damage multiplier in percent (`100` = neutral). Applied after the flat
    /// terms and before any crit step.
    #[serde(default = "neutral_mult")]
    pub mult: i64,
    /// Resolve the hit as a critical: the multiplier step applies the combat
    /// table's `crit_percent` on top of `mult` (a forced-crit counter). The
    /// roll is never consulted — this is a declaration, not a chance.
    #[serde(default)]
    pub forced_crit: bool,
    /// Resolve the strike as one that cannot be defended against by armor:
    /// no accuracy/AC hit term and no block step, so the declared range lands
    /// on its own. Resistance, threshold and a declared critical still apply
    /// through the ordinary damage chain. `false` keeps the plain declarative
    /// roll unchanged.
    #[serde(default)]
    pub ignores_ac: bool,
}

/// The neutral damage multiplier for a `parts.Damage` that omits `mult`.
pub fn neutral_mult() -> i64 {
    100
}

/// `parts.Effect`: declarative consequences — status ids to apply (in
/// declared order), a push distance in tiles, the application-chance potency
/// carried to each applied status (`0` = a direct application), and an
/// optional script name for exceptional effects (`""` = none; scripts *add*
/// behavior, they never replace the declarative parts).
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Effect {
    #[serde(default)]
    pub applies: Vec<String>,
    #[serde(default)]
    pub push: i64,
    #[serde(default)]
    pub potency: i64,
    /// Stamp the applying entity's id into each applied instance's `value`
    /// (the Challenge mark carries its challenger; policies read it back).
    #[serde(default)]
    pub value_self: bool,
    /// Restore this percent of each target's maximum HP (at least one point)
    /// through the native heal applicator; `0` = the ability does not heal.
    #[serde(default)]
    pub heal_pct: i64,
    /// The base absorb pool stamped into the `value` of each applied status
    /// (the ward shield); the ability's rank-scaled `ward` step is added to
    /// this base, so both the starting pool and its growth are content data.
    #[serde(default)]
    pub ward_pool: i64,
    #[serde(default)]
    pub script: String,
}

/// `parts.Abilities`: the ownership stub — granted ability ids in declared
/// order. `UseAbility` spends the pool stamped from the matching ability
/// blueprint; multiple granted abilities key off the same pool name for now
/// (one charge pool per entity; multi-pool ownership is later work).
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Abilities {
    #[serde(default)]
    pub list: Vec<String>,
}

/// `parts.ChargeMove`: the declarative movement half of a line-charging
/// ability (Charge). `range` is the maximum straight-line distance to the
/// target; `block_tags` are cell tags that veto the whole use from the origin
/// cell (a charge cannot start from a doorway). The walk itself is native: a
/// straight Chebyshev ray stepped through the ordinary `Move` dispatch, so
/// occupancy and terrain legality stay the engine's.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChargeMove {
    #[serde(default)]
    pub range: i64,
    #[serde(default)]
    pub block_tags: Vec<String>,
}

/// `parts.MarkBonus`: flat damage an ability adds against a target it has
/// marked. `status` names the mark status id; the bonus applies only while the
/// defender carries a live instance of it whose payload (`value`) names the
/// attacking entity — i.e. the attacker is the one who applied the mark. The
/// native damage chain reads it through `BeforeHit.damage_flat`; the numbers
/// stay content-declared.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarkBonus {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub damage_flat: i64,
}

/// `parts.Derived`: the rebuild-only derived-stat cache. Native code never
/// computes values here — it stores whatever the rules script wrote through
/// the whitelisted `set_part` path and clears the part on invalidation (see
/// [`invalidate_derived`]). Reads (native or script) never recompute.
///
/// Deserialization validates every key against [`DerivedStat`]: keys that
/// are not stat names, or stat names outside the computed set, are load
/// errors (fail closed), so the cache is typed at the boundary even though
/// scripts write it through the generic part path.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Derived {
    pub values: BTreeMap<String, i64>,
}

impl Derived {
    /// Validate a candidate cache payload against the closed `DerivedStat`
    /// vocabulary: every key must be a known stat name and in the computed
    /// set. `Ok(())` means the payload may be stored; anything else fails
    /// closed (an unknown or reserved key is an error, never silently
    /// dropped). Single source of truth for the deserialize path and the
    /// script `set_part` write path alike.
    pub fn validate_keys(values: &BTreeMap<String, i64>) -> Result<(), String> {
        for key in values.keys() {
            let stat = crate::stats::DerivedStat::from_str(key).ok_or_else(|| {
                format!("unknown derived stat key '{key}' (expected one of the stat names)")
            })?;
            if !stat.is_computed() {
                return Err(format!(
                    "derived stat '{key}' is reserved and not yet computed; \
                     the cache may not carry it"
                ));
            }
        }
        Ok(())
    }

    /// Build a cache payload from a script-written field map, validating
    /// every key first (fail closed). `values` may be empty; missing keys
    /// are absent, they are never defaulted.
    pub fn from_values(values: BTreeMap<String, i64>) -> Result<Self, String> {
        Self::validate_keys(&values)?;
        Ok(Derived { values })
    }
}

impl<'de> Deserialize<'de> for Derived {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct RawDerived {
            #[serde(default)]
            values: BTreeMap<String, i64>,
        }
        let raw = RawDerived::deserialize(deserializer)?;
        Derived::from_values(raw.values).map_err(serde::de::Error::custom)
    }
}

/// Deserialize a part payload into `T` (the same `try_into` path the part
/// factory uses; handlers call this on a resolved blueprint's raw part).
/// `name` feeds the fail-closed diagnostic.
pub(super) fn parse_part<T>(name: &str, value: &toml::Value) -> Result<T, PartError>
where
    T: serde::de::DeserializeOwned + std::fmt::Debug + Send + Sync + 'static,
{
    value
        .clone()
        .try_into()
        .map_err(|e: toml::de::Error| PartError::BuildFailed {
            name: name.to_string(),
            msg: e.to_string(),
        })
}
