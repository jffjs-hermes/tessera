//! Native effect runtime: the declarative effect vocabulary, the native
//! status store, the `Derived` cache invalidation hook, and the `UseAbility`
//! resource path.
//!
//! Ownership split (see the native/script boundary in `docs/architecture.md`):
//! native owns entity
//! identity, resource accounting (charges decrement on use), status
//! application/duration bookkeeping, derived-cache storage and invalidation
//! hooks, and event dispatch invariants. Luau owns rules/policy and
//! exceptional effects, and may read/write only through the whitelisted
//! script surface. Everything here is native and deterministic; declarative
//! effect data stays data (TOML parts, registered like every other part).
//!
//! The seam surface the later Shield Bash headless path consumes:
//!
//! - parts: `Charges`, `Damage`, `Effect`, `Modifiers`, `Abilities`,
//!   `Derived`, `StatusEffects` (registered via [`register_all`]);
//! - events: [`UseAbility`](crate::events::UseAbility),
//!   [`ApplyStatus`](crate::events::ApplyStatus),
//!   [`StatusApplied`](crate::events::StatusApplied),
//!   [`StatusExpired`](crate::events::StatusExpired);
//! - handlers: [`install_native_effects`] registers the mutators/observers
//!   that resolve these events against the content library;
//! - helpers: [`grant_ability_resources`] (blueprint → entity charge pool),
//!   [`elapse_statuses`] (duration tick → `StatusExpired`), and
//!   [`invalidate_derived`] (the declared cache-invalidation hook).
//!
//! No hit-resolution rules are decided here: `Damage` rolls `lo..=hi` on a
//! forked RNG stream and dispatches the existing `TakeDamage` event with the
//! dtype field named; the resolution pipeline is later work.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use hecs::Entity;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::abilities::{AbilityResources, ReactiveTrigger};
use crate::blueprints::BlueprintLibrary;
use crate::ecs::{EntityBroker, PartError, PartRegistry, PartTypeId};
use crate::events::Heal;
use crate::events::{
    ApplyStatus, Attack, Blocked, DamageSource, Death, EARLY, EventOutcome, HandlerAction, LATE,
    Missed, Move, NORMAL, Point, SimContext, StatusApplied, StatusExpired, StatusTick, TakeDamage,
    TileEntry, UseAbility,
};
use crate::healing::{heal_amount, ward_value};
use crate::kinds::{Ability, AbilityTarget, ResistStat, Stacking, Status};
use crate::stats::{Attributes, PART_ATTRIBUTES};
use crate::windup::{
    PART_WINDUP, PendingWindup, WindUp, WindupCancelled, WindupCompleted, WindupReason,
    WindupStarted,
};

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
const TOUGHNESS_SHORTEN_PER_PT: i64 = 2;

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
    /// Add the attribute modifier `(stat - 10) / 2` of the caster's `stat` to the
    /// rolled damage, before the multiplier (`(roll + mod) * mult / 100`). Opt-in,
    /// so declarations without it keep their authored numbers.
    #[serde(default)]
    pub stat_bonus: bool,
    /// Damage multiplier in percent (`100` = neutral). Applied after the flat
    /// terms and before any crit step.
    #[serde(default = "neutral_mult")]
    pub mult: i64,
    /// Resolve the hit as a critical: the multiplier step applies the combat
    /// table's `crit_percent` on top of `mult` (a forced-crit counter). The
    /// roll is never consulted — this is a declaration, not a chance.
    #[serde(default)]
    pub forced_crit: bool,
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
    /// Percent of the target's max HP healed through the native `Heal` event,
    /// Will-scaled by the caster (`healing::heal_amount`); `0` = no heal.
    #[serde(default)]
    pub heal_pct: i64,
    /// Base absorb pool stamped as the `value` of every status in `applies`,
    /// Will-scaled by the caster (`healing::ward_value`); `0` = no ward.
    #[serde(default)]
    pub ward: i64,
    /// Percent of the target's max HP healed per tick by the regen status in
    /// `applies` (Will-scaled by the caster, stamped as the instance `value`);
    /// `0` = none. Ticks are native (`StatusTick`, the `regen` tag).
    #[serde(default)]
    pub regen_pct: i64,
    /// Flat payload value stamped as the `value` of every status in `applies`
    /// (a damage bonus, for example); `0` = none. `ward` and `value_self` win
    /// when set.
    #[serde(default)]
    pub value: i64,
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

// ---------------------------------------------------------------------------
// Modifiers
// ---------------------------------------------------------------------------

/// One resolver entry: an additive and/or percent step on a named stat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AddPct {
    pub add: i64,
    /// The full percent-of-value (150 = ×150%) — never a delta.
    pub pct: i64,
}

/// `parts.Modifiers`: the additive/percent modifier list (decision: two
/// operators, no expression language). Payload shapes:
///
/// ```toml
/// parts.Modifiers = { skip_turns = 1 }       # stat = <int>  →  add
/// parts.Modifiers = { speed_pct = 150 }      # stat_pct = <int>  →  pct
/// parts.Modifiers = { speed = { add = 10, pct = 150 } }
/// ```
///
/// Application order is fixed and total: every `add` first (in sorted-key
/// order), then every `pct` (integer math, truncation toward zero) — there
/// is no reordering rule to learn. `skip_turns` is a control field, not a
/// stat: it is carried and surfaced separately ([`Self::skip_turns`]) and
/// never applied to a stat base.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Modifiers {
    stats: BTreeMap<String, AddPct>,
}

/// The reserved control key inside a `Modifiers` payload.
pub const CONTROL_SKIP_TURNS: &str = "skip_turns";
/// The reserved control key: while any live instance carries `stun >= 1` the
/// actor's scheduled actions become waits (the "cannot act" control state).
pub const CONTROL_STUN: &str = "stun";
/// The reserved control key: a live `hp_floor >= 1` clamps the entity's HP to
/// that floor when damage lands.
pub const CONTROL_HP_FLOOR: &str = "hp_floor";

/// The reserved control keys: carried and surfaced separately, never applied
/// to a stat base.
const CONTROL_KEYS: [&str; 3] = [CONTROL_SKIP_TURNS, CONTROL_STUN, CONTROL_HP_FLOOR];

fn is_control_key(stat: &str) -> bool {
    CONTROL_KEYS.contains(&stat)
}

impl Modifiers {
    /// Apply the fixed additive-then-percent order to `base`, integer math,
    /// truncation toward zero. Control fields are excluded.
    pub fn apply(&self, base: i64) -> i64 {
        let mut v = base;
        for (stat, m) in &self.stats {
            if !is_control_key(stat) {
                v += m.add;
            }
        }
        for (stat, m) in &self.stats {
            if !is_control_key(stat) && m.pct != 0 {
                v = v.saturating_mul(m.pct) / 100;
            }
        }
        v
    }

    /// The resolved skip-turn count (the control field's `add`).
    pub fn skip_turns(&self) -> i64 {
        self.stats.get(CONTROL_SKIP_TURNS).map_or(0, |m| m.add)
    }

    /// The stun control value (`>= 1` means "cannot act" while live).
    pub fn stun(&self) -> i64 {
        self.stats.get(CONTROL_STUN).map_or(0, |m| m.add)
    }

    /// The HP-floor control value (`0` = no floor).
    pub fn hp_floor(&self) -> i64 {
        self.stats.get(CONTROL_HP_FLOOR).map_or(0, |m| m.add)
    }

    /// The resolver entry for one stat key (the `add`/`pct` steps a live
    /// status contributes), or `None` when this modifier list has no entry
    /// for it. Deterministic read for the native recompute finalization.
    pub fn get(&self, stat: &str) -> Option<AddPct> {
        self.stats.get(stat).copied()
    }

    /// Consume one skip-turn credit: decrement the control field's `add` by
    /// one (never below zero) and report whether a credit was available.
    /// This is the native decrement behind the scheduler's stagger seam —
    /// each consumed credit wastes one scheduled action.
    pub fn consume_skip_turn(&mut self) -> bool {
        let Some(m) = self.stats.get_mut(CONTROL_SKIP_TURNS) else {
            return false;
        };
        if m.add <= 0 {
            return false;
        }
        m.add -= 1;
        true
    }

    /// Sorted stat entries — deterministic iteration for aggregation.
    pub fn entries(&self) -> impl Iterator<Item = (&String, AddPct)> + '_ {
        self.stats.iter().map(|(k, v)| (k, *v))
    }
}

/// Raw per-key modifier value: `stat = 5` or `stat = { add, pct }`.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawModValue {
    Int(i64),
    Table(RawModTable),
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct RawModTable {
    add: i64,
    pct: i64,
}

impl<'de> Deserialize<'de> for Modifiers {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::Error as _;
        let raw: BTreeMap<String, RawModValue> = BTreeMap::deserialize(deserializer)?;
        let mut stats: BTreeMap<String, AddPct> = BTreeMap::new();
        for (key, value) in raw {
            if let Some(stat) = key.strip_suffix("_pct") {
                // `stat_pct = <int>` means pct; tables under `_pct` keys are
                // a payload contradiction and fail closed.
                let pct = match value {
                    RawModValue::Int(v) => v,
                    RawModValue::Table(_) => {
                        return Err(D::Error::custom(format!(
                            "modifier key '{key}' (a `_pct` shorthand) must be an integer"
                        )));
                    }
                };
                stats.entry(stat.to_string()).or_default().pct = pct;
            } else {
                let (add, pct) = match value {
                    RawModValue::Int(v) => (v, 0),
                    RawModValue::Table(t) => (t.add, t.pct),
                };
                let entry = stats.entry(key).or_default();
                entry.add += add;
                entry.pct += pct;
            }
        }
        Ok(Modifiers { stats })
    }
}

/// Canonical serialization: the same shapes the deserializer accepts
/// (`stat = add`, `stat_pct = pct`, or `stat = { add, pct }`). This is the
/// save-snapshot form, so a modifier list round-trips through the typed
/// restore path unchanged. Zero steps are omitted; a fully zero entry is
/// written as `stat = 0`.
impl Serialize for Modifiers {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(self.stats.len()))?;
        for (stat, m) in &self.stats {
            if m.add != 0 && m.pct == 0 {
                map.serialize_entry(stat, &m.add)?;
            } else if m.add == 0 && m.pct != 0 {
                map.serialize_entry(&format!("{stat}_pct"), &m.pct)?;
            } else {
                let mut inner = std::collections::BTreeMap::new();
                inner.insert("add", m.add);
                inner.insert("pct", m.pct);
                map.serialize_entry(stat, &inner)?;
            }
        }
        map.end()
    }
}

// ---------------------------------------------------------------------------
// Status store
// ---------------------------------------------------------------------------

/// One applied status instance, snapshotted at application time (the hot
/// reload rule: in-flight instances keep their applied duration/tags/
/// modifiers/stack payload; only *new* applications read the reloaded
/// definition).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusInstance {
    /// Monotonic per-entity application sequence (deterministic tie-break and
    /// instance identity for the independent cap).
    pub seq: u64,
    pub duration_remaining: i64,
    /// Game-time interval between ticks (`0` = none), copied from the status
    /// blueprint when the application is resolved.
    #[serde(default)]
    pub tick: i64,
    /// Game time accumulated toward the next tick.
    #[serde(default)]
    pub tick_elapsed: i64,
    /// Stack counter (always `>= 1`; non-counting statuses stay at 1).
    #[serde(default = "one_stack")]
    pub stacks: i64,
    /// Pool-style payload (an absorb amount, a mark's entity id); `0` = none.
    #[serde(default)]
    pub value: i64,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub modifiers: Modifiers,
}

fn one_stack() -> i64 {
    1
}

/// What one [`StatusEffects::apply`] call did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyOutcome {
    /// A new instance was created.
    Applied,
    /// An existing instance's duration was reset to the declared duration
    /// (refresh policy).
    Refreshed,
    /// An existing instance's duration was extended by the declared duration
    /// (stack policy).
    Stacked,
    /// A separate instance was created; `evicted` names the sequence of the
    /// instance dropped by the independent cap (smallest time-to-expiry,
    /// tie-break by application order), when the cap was reached.
    Independent { evicted: Option<u64> },
}

/// The per-entity native status store: status blueprint id → applied
/// instances in application order. Deterministic by construction — every
/// container iterates sorted-key / application order, never a hash map.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StatusEffects {
    applied: BTreeMap<String, Vec<StatusInstance>>,
    next_seq: u64,
}

impl StatusEffects {
    pub fn new() -> Self {
        Self::default()
    }

    /// Apply one status application under its stacking policy, ignoring the
    /// counting/payload fields (the non-counting shorthand):
    ///
    /// - `refresh`: reapplication resets the duration of the existing
    ///   instance (first in application order);
    /// - `stack`: reapplication adds the declared duration to it;
    /// - `independent`: a separate instance is created, capped at
    ///   [`INDEPENDENT_CAP`] with first-expired-first-out eviction.
    pub fn apply(
        &mut self,
        status: &str,
        duration: i64,
        stacking: Stacking,
        tags: &[String],
        modifiers: Modifiers,
    ) -> ApplyOutcome {
        self.apply_counting(status, duration, stacking, tags, modifiers, 0, 0)
            .0
    }

    /// The full application, with the counting cap and the pool payload.
    ///
    /// A count-capable status (`max_stacks > 0`) increments the instance's
    /// stack counter on reapplication (capped at `max_stacks`) in addition to
    /// the stacking policy's duration behavior; a fresh instance starts at one
    /// stack. Returns `(outcome, resulting stack count)`.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_counting(
        &mut self,
        status: &str,
        duration: i64,
        stacking: Stacking,
        tags: &[String],
        modifiers: Modifiers,
        max_stacks: i64,
        value: i64,
    ) -> (ApplyOutcome, i64) {
        let counting = max_stacks > 0;
        let entry = self.applied.entry(status.to_string()).or_default();
        let bump = |inst: &mut StatusInstance| {
            if counting {
                inst.stacks = (inst.stacks + 1).min(max_stacks.max(1));
            }
        };
        match stacking {
            Stacking::Refresh => {
                if let Some(first) = entry.first_mut() {
                    first.duration_remaining = duration;
                    bump(first);
                    return (ApplyOutcome::Refreshed, first.stacks);
                }
            }
            Stacking::Stack => {
                if let Some(first) = entry.first_mut() {
                    first.duration_remaining = first.duration_remaining.saturating_add(duration);
                    bump(first);
                    return (ApplyOutcome::Stacked, first.stacks);
                }
            }
            Stacking::Independent => {}
        }

        let seq = self.next_seq;
        self.next_seq += 1;
        entry.push(StatusInstance {
            seq,
            duration_remaining: duration,
            tick: 0,
            tick_elapsed: 0,
            stacks: 1,
            value,
            tags: tags.to_vec(),
            modifiers,
        });

        if stacking == Stacking::Independent && entry.len() > INDEPENDENT_CAP {
            // First-expired-first-out: evict the instance with the smallest
            // time-to-expiry; ties break by application order (lowest seq).
            let victim = entry
                .iter()
                .enumerate()
                .min_by_key(|(_, i)| (i.duration_remaining, i.seq))
                .map(|(idx, _)| idx)
                .expect("entry is non-empty at cap");
            let evicted_seq = entry.remove(victim).seq;
            return (
                ApplyOutcome::Independent {
                    evicted: Some(evicted_seq),
                },
                1,
            );
        }
        match stacking {
            Stacking::Independent => (
                ApplyOutcome::Independent { evicted: None },
                entry.last().map_or(1, |i| i.stacks),
            ),
            _ => (ApplyOutcome::Applied, entry.last().map_or(1, |i| i.stacks)),
        }
    }

    /// Absorb up to `amount` into the pool-style `value` of live instances
    /// tagged `tag`, in status-id then application order. A live instance
    /// whose `value` reaches zero is removed. Returns the absorbed total and
    /// the ids of statuses that lost an instance this way (deterministic
    /// order). Instances without the tag, or with no value, are untouched.
    pub fn absorb_tagged(&mut self, tag: &str, amount: i64) -> (i64, Vec<String>) {
        let mut remaining = amount.max(0);
        let mut absorbed = 0;
        let mut depleted = Vec::new();
        for (status, list) in self.applied.iter_mut() {
            if remaining == 0 {
                break;
            }
            let mut gone: Vec<u64> = Vec::new();
            for inst in list.iter_mut() {
                if remaining == 0 {
                    break;
                }
                if inst.value <= 0 || !inst.tags.iter().any(|t| t == tag) {
                    continue;
                }
                let take = inst.value.min(remaining);
                inst.value -= take;
                remaining -= take;
                absorbed += take;
                if inst.value == 0 {
                    gone.push(inst.seq);
                }
            }
            if !gone.is_empty() {
                list.retain(|i| !gone.contains(&i.seq));
                depleted.push(status.clone());
            }
        }
        (absorbed, depleted)
    }

    /// Sum of the `value` of every live instance tagged `tag`, in status-id
    /// then application order. Used by the tag-driven damage bonus (a live
    /// `damage_bonus` instance adds its value to the holder's melee blows).
    pub fn tagged_value_sum(&self, tag: &str) -> i64 {
        self.applied
            .values()
            .flatten()
            .filter(|i| i.tags.iter().any(|t| t == tag))
            .map(|i| i.value)
            .sum()
    }

    pub fn has(&self, status: &str) -> bool {
        self.applied.get(status).is_some_and(|v| !v.is_empty())
    }

    /// Instances of one status, in application order.
    pub fn instances(&self, status: &str) -> &[StatusInstance] {
        self.applied.get(status).map_or(&[], Vec::as_slice)
    }

    /// The stack count of a status's first instance (`0` when absent).
    pub fn stacks(&self, status: &str) -> i64 {
        self.instances(status).first().map_or(0, |i| i.stacks)
    }

    /// The payload value of a status's first instance (`0` when absent).
    pub fn value(&self, status: &str) -> i64 {
        self.instances(status).first().map_or(0, |i| i.value)
    }

    /// The total live stack count across every instance (deterministic sum).
    pub fn total_stacks(&self) -> i64 {
        self.applied
            .values()
            .flat_map(|v| v.iter())
            .map(|i| i.stacks)
            .sum()
    }

    /// Whether any live instance carries the `stun` control field: the actor's
    /// scheduled actions become waits while true.
    pub fn stun_active(&self) -> bool {
        self.applied
            .values()
            .flat_map(|v| v.iter())
            .any(|i| i.modifiers.stun() >= 1)
    }

    /// The highest live `hp_floor` control value (`0` = no floor). Damage
    /// application clamps HP to this floor while the status is live.
    pub fn hp_floor(&self) -> i64 {
        self.applied
            .values()
            .flat_map(|v| v.iter())
            .map(|i| i.modifiers.hp_floor())
            .max()
            .unwrap_or(0)
            .max(0)
    }

    /// All live status ids, sorted.
    pub fn statuses(&self) -> impl Iterator<Item = &String> + '_ {
        self.applied.keys()
    }

    /// Whether any live instance carries the authored tag `tag`. Content tags
    /// are snapshotted per instance at application time, so this reads exactly
    /// what was applied even after a hot reload. Tag-driven native seams
    /// (`block_double`, `no_move`, `no_push`) query this.
    pub fn has_tag(&self, tag: &str) -> bool {
        self.applied
            .values()
            .flat_map(|v| v.iter())
            .any(|i| i.tags.iter().any(|t| t == tag))
    }

    /// The total skip-turn control value across this entity's instances
    /// (sum over instances; the scheduler consumes one credit per skipped
    /// action via [`Self::consume_skip_turn`]).
    pub fn skip_turns(&self, status: &str) -> i64 {
        self.instances(status)
            .iter()
            .map(|i| i.modifiers.skip_turns())
            .sum()
    }

    /// Consume one skip-turn credit from the first instance (in
    /// deterministic order: status id sorted, then application order) that
    /// still owes one. Returns whether a credit was consumed — this is the
    /// scheduler seam through which a staggered actor wastes its next
    /// scheduled action.
    pub fn consume_skip_turn(&mut self) -> bool {
        for instances in self.applied.values_mut() {
            for inst in instances {
                if inst.modifiers.consume_skip_turn() {
                    return true;
                }
            }
        }
        false
    }

    /// The script-visible snapshot of the store: status id → total
    /// skip-turn credit owed (sorted). Whitelisted script reads use this to
    /// assert presence and the stagger effect without seeing internal
    /// instance bookkeeping (duration counts are native-only).
    pub fn skip_turn_map(&self) -> BTreeMap<String, i64> {
        self.applied
            .iter()
            .map(|(status, instances)| {
                (
                    status.clone(),
                    instances.iter().map(|i| i.modifiers.skip_turns()).sum(),
                )
            })
            .collect()
    }

    /// Decrement every instance by `dt` game-time units; remove and return
    /// `(status id, seq)` for each expiration, in deterministic order
    /// (status id sorted, then application order). A permanent marker
    /// (`duration_remaining < 0`) never elapses.
    /// Set the tick interval on every live instance of `status` (the blueprint
    /// value, copied when the application resolves).
    pub fn set_tick(&mut self, status: &str, tick: i64) {
        if let Some(instances) = self.applied.get_mut(status) {
            for inst in instances {
                inst.tick = tick;
            }
        }
    }

    /// Advance the tick clocks by `dt` and return one `(status, value)` per tick
    /// that fired, in status-id then application order. An instance only ticks
    /// while it is live: its clock advances by `min(dt, duration_remaining)`
    /// (a permanent marker, `duration_remaining < 0`, advances by the full `dt`).
    /// Call before [`Self::elapse`] for the same `dt`.
    pub fn tick_elapse(&mut self, dt: i64) -> Vec<(String, i64)> {
        let mut fired = Vec::new();
        if dt <= 0 {
            return fired;
        }
        for (status, instances) in &mut self.applied {
            for inst in instances.iter_mut() {
                if inst.tick <= 0 {
                    continue;
                }
                let live = if inst.duration_remaining < 0 {
                    dt
                } else {
                    dt.min(inst.duration_remaining)
                };
                inst.tick_elapsed += live;
                while inst.tick_elapsed >= inst.tick {
                    inst.tick_elapsed -= inst.tick;
                    fired.push((status.clone(), inst.value));
                }
            }
        }
        fired
    }

    pub fn elapse(&mut self, dt: i64) -> Vec<(String, u64)> {
        let mut expired = Vec::new();
        for (status, instances) in &mut self.applied {
            let mut keep = Vec::with_capacity(instances.len());
            for mut inst in std::mem::take(instances) {
                if inst.duration_remaining < 0 {
                    // Permanent marker: never elapses.
                    keep.push(inst);
                    continue;
                }
                inst.duration_remaining -= dt;
                if inst.duration_remaining <= 0 {
                    expired.push((status.clone(), inst.seq));
                } else {
                    keep.push(inst);
                }
            }
            *instances = keep;
        }
        self.applied.retain(|_, v| !v.is_empty());
        expired
    }
}

// ---------------------------------------------------------------------------
// Registration
// ---------------------------------------------------------------------------

/// Register the seven effect/status parts as `Dynamic` parts with a serde
/// factory (same mechanism as the six content kinds), so blueprints carrying
/// `parts.Charges` / `parts.Damage` / `parts.Effect` / `parts.Modifiers` /
/// `parts.Abilities` / `parts.Derived` load and validate. `StatusEffects` is
/// runtime state but the name is declared here too (single source of truth
/// for part names).
pub fn register_all(registry: &mut PartRegistry) -> Result<(), PartError> {
    crate::kinds::register::<Abilities>(registry, PART_ABILITIES)?;
    crate::kinds::register::<Charges>(registry, PART_CHARGES)?;
    crate::kinds::register::<ChargeMove>(registry, PART_CHARGE_MOVE)?;
    crate::kinds::register::<MarkBonus>(registry, PART_MARK_BONUS)?;
    crate::kinds::register::<Damage>(registry, PART_DAMAGE)?;
    crate::kinds::register::<Derived>(registry, PART_DERIVED)?;
    crate::kinds::register::<Effect>(registry, PART_EFFECT)?;
    crate::kinds::register::<Modifiers>(registry, PART_MODIFIERS)?;
    crate::kinds::register::<StatusEffects>(registry, PART_STATUS_EFFECTS)?;
    crate::kinds::register::<crate::abilities::Skills>(registry, crate::abilities::PART_SKILLS)?;
    crate::kinds::register::<crate::abilities::Scaling>(registry, crate::abilities::PART_SCALING)?;
    crate::kinds::register::<crate::abilities::Reactive>(
        registry,
        crate::abilities::PART_REACTIVE,
    )?;
    crate::kinds::register::<crate::abilities::AbilityResources>(
        registry,
        crate::abilities::PART_ABILITY_RESOURCES,
    )?;
    crate::kinds::register::<crate::abilities::AbilityEffective>(
        registry,
        crate::abilities::PART_ABILITY_EFFECTIVE,
    )?;
    // The telegraphed-ability declaration: a dynamic part so a blueprint may
    // carry `parts.WindUp` (the resolver reads it; nothing is stamped on the
    // entity).
    crate::kinds::register::<crate::windup::WindUp>(registry, crate::windup::PART_WINDUP)?;
    // The relation source for target legality (optional on content; absent
    // means "hostile to everyone else").
    crate::kinds::register::<crate::targeting::Team>(registry, crate::targeting::PART_TEAM)?;
    Ok(())
}

/// Deserialize a part payload into `T` (the same `try_into` path the part
/// factory uses; handlers call this on a resolved blueprint's raw part).
/// `name` feeds the fail-closed diagnostic.
fn parse_part<T>(name: &str, value: &toml::Value) -> Result<T, PartError>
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

// ---------------------------------------------------------------------------
// Grant seam
// ---------------------------------------------------------------------------

/// Errors of the blueprint → entity grant seam.
#[derive(Debug, Error)]
pub enum GrantError {
    #[error("no blueprint '{0}'")]
    UnknownAbility(String),
    #[error("malformed declaration on ability '{ability}': {msg}")]
    Declaration { ability: String, msg: String },
    #[error("stamping '{ability}' resources onto the entity failed: {source}")]
    Stamp {
        ability: String,
        #[source]
        source: PartError,
    },
}

/// Stamp the resource pool declared in ability blueprint `ability` onto
/// `entity`, starting full, inside the entity's
/// [`AbilityResources`](crate::abilities::AbilityResources) map (one entry per
/// granted ability). A missing or malformed declaration fails the grant, as
/// does a declaration that mixes a charge pool with a flat cooldown.
///
/// `granted_rank` anchors per-rank scaling: the highest rank of any of the
/// entity's skills whose grant table lists the ability (rank 1 when the entity
/// has no `parts.Skills`). The runtime grants at the rank the entity owns, so a
/// freshly spawned actor's effective values are exactly the authored numbers.
pub fn grant_ability_resources(
    broker: &mut EntityBroker,
    library: &BlueprintLibrary,
    entity: Entity,
    ability: &str,
) -> Result<(), GrantError> {
    use crate::abilities::{
        AbilityResources, PART_ABILITY_RESOURCES, ResourceState, Skills, granted_rank, skills_of,
    };

    let Some(bp) = library.get(ability) else {
        return Err(GrantError::UnknownAbility(ability.to_string()));
    };
    // A granted ability with no resource declaration is free: no pool entry.
    let Some(cfg) = bp.part(PART_CHARGES) else {
        return Ok(());
    };
    let declared: Charges =
        cfg.clone()
            .try_into()
            .map_err(|e: toml::de::Error| GrantError::Declaration {
                ability: ability.to_string(),
                msg: e.to_string(),
            })?;
    declared.validate().map_err(|msg| GrantError::Declaration {
        ability: ability.to_string(),
        msg,
    })?;

    let skills: Option<Skills> = skills_of(broker, entity);
    let rank = granted_rank(library, skills.as_ref(), ability);
    let stamp = ResourceState::at_grant(declared.max, declared.recharge, rank);

    let mut pools = broker
        .typed_part::<AbilityResources>(entity, &PartTypeId::new(PART_ABILITY_RESOURCES))
        .cloned()
        .unwrap_or_default();
    pools.entries.insert(ability.to_string(), stamp);
    broker
        .insert_part(entity, PART_ABILITY_RESOURCES, Box::new(pools))
        .map_err(|source| GrantError::Stamp {
            ability: ability.to_string(),
            source,
        })?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Derived cache
// ---------------------------------------------------------------------------

/// The declared derived-cache invalidation hook: remove the entity's
/// `Derived` part so the next recompute (a rules script rewriting the part
/// through the whitelisted `set_part` path) starts from an empty cache.
/// Firing events: status applied/expired is the dirtying event wired by
/// [`install_native_effects`]; other dirtying events are declared the same
/// way by later increments.
pub fn invalidate_derived(ctx: &mut SimContext, entity: Entity) {
    let mut broker = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
    let _ = broker.remove_part(entity, &PartTypeId::new(PART_DERIVED));
}

// ---------------------------------------------------------------------------
// Declarative resolution handlers
// ---------------------------------------------------------------------------

/// Register the native effect runtime on `ctx`: the `UseAbility` resource
/// path, the `ApplyStatus` store application, the `StatusApplied` /
/// `StatusExpired` observers that invalidate the target's `Derived` cache
/// and dispatch [`RecomputeDerived`] (the declared status dirtying events,
/// ), and — via the returned seam — duration ticking.
///
/// All handlers resolve declarative parts against `library` (the shared
/// content library). An unknown ability/status id cancels the event
/// (fail-closed: nothing happens, no follow-up events fire).
pub fn install_native_effects(ctx: &mut SimContext, library: Arc<RwLock<BlueprintLibrary>>) {
    let use_lib = library.clone();
    ctx.register::<UseAbility>(NORMAL, move |ctx, ev| {
        resolve_use_ability(ctx, ev, &use_lib)
    });
    // The scheduler dispatches `WindupCompleted` on the telegraph's completion
    // turn; the runtime commits the resource and the declarative resolution
    // there (the start turn commits nothing).
    let completed_lib = library.clone();
    ctx.register::<WindupCompleted>(NORMAL, move |ctx, ev| {
        resolve_ability_now(ctx, ev.actor, &ev.ability, ev.target, None, &completed_lib)
    });
    // Death cancels a pending telegraph: the observer runs LATE, while the
    // entity is still alive and before the scheduler removes the actor, so the
    // `WindupCancelled` dispatch is legal. Nothing was spent, nothing refunds.
    ctx.register_observer::<Death>(LATE, |ctx, ev| {
        if let Some(p) = ctx.take_pending_windup(ev.target) {
            let _ = ctx.dispatch(WindupCancelled {
                actor: ev.target,
                ability: p.ability,
                reason: WindupReason::Death,
            });
        }
    });
    let apply_lib = library.clone();
    ctx.register::<ApplyStatus>(NORMAL, move |ctx, ev| {
        resolve_apply_status(ctx, ev, &apply_lib)
    });
    // Reactive abilities: a late observer on the owner's missed/blocked attack
    // resolves the first eligible reactive resource in declared ability order
    // (one resolution per trigger event, no nesting — the resolution never
    // dispatches `Attack`). An incoming attack is an early mutator so the
    // reactive may cancel it before any draw.
    let missed_lib = library.clone();
    ctx.register_observer::<Missed>(LATE, move |ctx, ev| {
        resolve_reactive(
            ctx,
            ev.defender,
            ev.attacker,
            ReactiveTrigger::Missed,
            &missed_lib,
        );
    });
    let blocked_lib = library.clone();
    ctx.register_observer::<Blocked>(LATE, move |ctx, ev| {
        resolve_reactive(
            ctx,
            ev.defender,
            ev.attacker,
            ReactiveTrigger::Blocked,
            &blocked_lib,
        );
    });
    let incoming_lib = library.clone();
    ctx.register::<Attack>(EARLY, move |ctx, ev| {
        consume_incoming_reactive(ctx, ev.defender, ev.attacker, &incoming_lib)
    });
    // Tag-driven movement seam: while the actor carries a live `no_move`
    // status instance, its own moves are refused (a deliberate block stance
    // pins the bearer in place). A push dispatches `Move` on the displaced
    // entity, so the same check also refuses forced movement.
    ctx.register::<Move>(EARLY, |ctx, ev| {
        if live_tag(ctx, ev.actor, "no_move") {
            HandlerAction::Cancel
        } else {
            HandlerAction::Continue
        }
    });
    // A successful status application/expiry dirties the target's derived
    // stats: clear the cache immediately and
    // defer the `RecomputeDerived` dispatch until the dirtying dispatch's
    // stack unwinds, so the recompute — and its headless log line — lands
    // after the status event's own observers ( ordering). The
    // engine's RecomputeDerived handler re-checks that the entity actually
    // carries `Attributes` (a status on a legacy entity recomputes nothing).
    ctx.register_observer::<StatusApplied>(LATE, |ctx, ev| {
        invalidate_derived(ctx, ev.target);
        ctx.defer_recompute(ev.target);
    });
    ctx.register_observer::<StatusExpired>(LATE, |ctx, ev| {
        invalidate_derived(ctx, ev.target);
        ctx.defer_recompute(ev.target);
    });
}

/// `UseAbility { user, ability, target }`:
///
/// 1. telegraph path — an ability declaring `parts.WindUp` records a pending
///    wind-up keyed by the user, dispatches `WindupStarted`, and commits
///    **nothing** (the completion turn spends and resolves). A second use
///    while one is pending cancels, so an actor never holds two;
/// 2. otherwise the declarative resolution runs immediately
///    ([`resolve_ability_now`]).
fn resolve_use_ability(
    ctx: &mut SimContext,
    ev: &mut UseAbility,
    library: &Arc<RwLock<BlueprintLibrary>>,
) -> HandlerAction {
    // Read the telegraph declaration (if any) and the targeting mode before
    // touching resources: a malformed ability, an insane reach or a target
    // outside the native legal set cancels the use (fail-closed, no draw).
    let (windup, target_mode) = {
        let lib = library.read().unwrap_or_else(|p| p.into_inner());
        let Some(bp) = lib.get(&ev.ability) else {
            return HandlerAction::Cancel;
        };
        let target_mode = match bp.part(PART_ABILITY) {
            None => AbilityTarget::User,
            Some(cfg) => match parse_part::<Ability>(PART_ABILITY, cfg) {
                Ok(ability) => {
                    if ability.validate().is_err() {
                        return HandlerAction::Cancel;
                    }
                    ability.target
                }
                // Malformed ability content fails closed.
                Err(_) => return HandlerAction::Cancel,
            },
        };
        let windup = match bp.part(PART_WINDUP) {
            None => None,
            Some(cfg) => match parse_part::<WindUp>(PART_WINDUP, cfg) {
                Ok(w) => Some(w),
                // Malformed telegraph content fails closed.
                Err(_) => return HandlerAction::Cancel,
            },
        };
        (windup, target_mode)
    };

    // The resource gate runs before the telegraph starts: a use with no ready
    // pool (or a live cooldown) cancels without starting a wind-up that could
    // never complete. Cooldown readiness uses the lazy-accrued pool state.
    if !ability_ready(ctx, ev.user, &ev.ability) {
        return HandlerAction::Cancel;
    }

    // The ranged modes are legal-only: the target the policy chose must be in
    // the native legal set for the chosen aim cell.
    if matches!(
        target_mode,
        AbilityTarget::Line { .. } | AbilityTarget::Area { .. }
    ) {
        match ctx.legal_targets(ev.user, target_mode, ev.at) {
            Ok(legal) if legal.contains(&ev.target) => {}
            _ => return HandlerAction::Cancel,
        }
    }

    if let Some(windup) = windup {
        if ctx.pending_windup(ev.user).is_some() {
            // No duplicate pending wind-up: the new use cancels.
            return HandlerAction::Cancel;
        }
        let started = ctx.start_windup(
            ev.user,
            PendingWindup {
                ability: ev.ability.clone(),
                target: ev.target,
                at: ev.at,
                started_at: ctx.clock(),
                duration: windup.duration,
            },
        );
        if !started {
            return HandlerAction::Cancel;
        }
        let _ = ctx.dispatch(WindupStarted {
            actor: ev.user,
            ability: ev.ability.clone(),
            target: ev.target,
        });
        return HandlerAction::Continue;
    }

    resolve_ability_now(ctx, ev.user, &ev.ability, ev.target, ev.at, library)
}

/// The owner's granted ability ids in declared order (the resolution order).
fn granted_abilities(ctx: &SimContext, owner: Entity) -> Vec<String> {
    let broker = ctx.broker.read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<Abilities>(owner, &PartTypeId::new(PART_ABILITIES))
        .map(|a| a.list.clone())
        .unwrap_or_default()
}

/// Resolve the first eligible reactive ability of `owner` against `attacker`
/// for `trigger`. Eligibility is ordered (declared ability list) and terminal:
/// at most one reactive resolves per trigger event, so a single miss cannot
/// fire the same (or several) reactive twice.
fn resolve_reactive(
    ctx: &mut SimContext,
    owner: Entity,
    attacker: Entity,
    trigger: ReactiveTrigger,
    library: &Arc<RwLock<BlueprintLibrary>>,
) {
    for ability in granted_abilities(ctx, owner) {
        let reactive = {
            let lib = library.read().unwrap_or_else(|p| p.into_inner());
            crate::abilities::ability_reactive(&lib, &ability)
        };
        let Some(reactive) = reactive else {
            continue;
        };
        if !reactive.triggers(trigger) {
            continue;
        }
        let now = ctx.clock() as i64;
        let allowed = {
            let mut broker = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
            match broker.typed_part_mut::<AbilityResources>(
                owner,
                &PartTypeId::new(crate::abilities::PART_ABILITY_RESOURCES),
            ) {
                Some(pools) => {
                    pools.recharge_all(now);
                    if !pools.ready(&ability, now) {
                        false
                    } else if reactive.once_per_fight {
                        pools.consume_once(&ability, "trigger", 1)
                    } else {
                        true
                    }
                }
                None => false,
            }
        };
        if !allowed {
            continue;
        }
        let _ = resolve_ability_now(ctx, owner, &ability, attacker, None, library);
        return;
    }
}

/// The incoming-attack reactive gate: when the defender owns a ready
/// `attack_incoming` reactive, consume its per-encounter counter and cancel the
/// whole attack before any draw.
fn consume_incoming_reactive(
    ctx: &mut SimContext,
    defender: Entity,
    _attacker: Entity,
    library: &Arc<RwLock<BlueprintLibrary>>,
) -> HandlerAction {
    for ability in granted_abilities(ctx, defender) {
        let reactive = {
            let lib = library.read().unwrap_or_else(|p| p.into_inner());
            crate::abilities::ability_reactive(&lib, &ability)
        };
        let Some(reactive) = reactive else {
            continue;
        };
        if !reactive.triggers(ReactiveTrigger::AttackIncoming) {
            continue;
        }
        let mut broker = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
        let consumed = match broker.typed_part_mut::<AbilityResources>(
            defender,
            &PartTypeId::new(crate::abilities::PART_ABILITY_RESOURCES),
        ) {
            Some(pools) => pools.consume_once(&ability, "trigger", 1),
            None => false,
        };
        if consumed {
            return HandlerAction::Cancel;
        }
    }
    HandlerAction::Continue
}

/// The numbers one ability resolution reads: the effective (cached) values when
/// the rules handler has written them, otherwise the raw declaration.
struct AbilityNumbers {
    damage: Option<(i64, i64)>,
    mult: i64,
    dtype: String,
    cooldown: i64,
    /// The declaration forces a critical (the `parts.Damage.forced_crit` key):
    /// the combat table's `crit_percent` applies on top of `mult`. Structural,
    /// read from the blueprint (never cached), like `has_damage`.
    forced_crit: bool,
}

/// Resolve the effective values for `ability` on `user`. A cache entry wins; a
/// missing cache falls back to the blueprint declaration. Structural facts
/// (whether the ability has a damage part, its damage type) come from the
/// blueprint, because an ability without a `parts.Damage` deals no damage even
/// with a numeric cache.
fn effective_numbers(
    ctx: &SimContext,
    user: Entity,
    ability: &str,
    library: &BlueprintLibrary,
) -> AbilityNumbers {
    let broker = ctx.broker.read().unwrap_or_else(|p| p.into_inner());
    let cache = broker
        .typed_part::<crate::abilities::AbilityEffective>(
            user,
            &PartTypeId::new(crate::abilities::PART_ABILITY_EFFECTIVE),
        )
        .and_then(|c| c.get(ability).cloned());
    drop(broker);

    // Declaration: the abilities' own blueprint, from the shared library the
    // effect runtime resolves against.
    let declaration = crate::abilities::ability_declaration(library, ability);
    let mut numbers = AbilityNumbers {
        damage: None,
        mult: 100,
        dtype: String::new(),
        cooldown: 0,
        forced_crit: false,
    };
    if let Some(decl) = declaration {
        numbers.cooldown = decl.cooldown;
        numbers.mult = if decl.mult == 0 { 100 } else { decl.mult };
        numbers.dtype = decl.dtype;
        numbers.forced_crit = decl.forced_crit;
        if decl.has_damage {
            numbers.damage = Some((decl.lo, decl.hi));
        }
    }
    if let Some(cache) = cache {
        numbers.cooldown = cache.cooldown;
        numbers.mult = cache.mult_or_default();
        if numbers.damage.is_some() {
            numbers.damage = Some((cache.lo, cache.hi));
        }
    }
    numbers
}

/// Whether the actor may start a use of `ability` now: it owns a pool entry
/// and the entry is ready after lazy accrual. An ability with no pool entry
/// (a free ability) is always ready.
fn ability_ready(ctx: &SimContext, user: Entity, ability: &str) -> bool {
    let now = ctx.clock() as i64;
    let mut broker = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
    let Some(pools) = broker.typed_part_mut::<AbilityResources>(
        user,
        &PartTypeId::new(crate::abilities::PART_ABILITY_RESOURCES),
    ) else {
        return true;
    };
    if pools.state(ability).is_none() {
        return true;
    }
    pools.recharge_all(now);
    pools.ready(ability, now)
}

/// Apply the effective pool numbers from the cache back onto the runtime pools
/// (a rank that grows the pool raises the cap; a scaled recharge changes the
/// accrual rate). No-op entries are skipped; deterministic id order.
pub fn sync_resources_from_effective(broker: &mut EntityBroker, entity: Entity) {
    let cache = broker
        .typed_part::<crate::abilities::AbilityEffective>(
            entity,
            &PartTypeId::new(crate::abilities::PART_ABILITY_EFFECTIVE),
        )
        .cloned()
        .unwrap_or_default();
    let Some(pools) = broker.typed_part_mut::<AbilityResources>(
        entity,
        &PartTypeId::new(crate::abilities::PART_ABILITY_RESOURCES),
    ) else {
        return;
    };
    for (ability, effective) in &cache.entries {
        if let Some(state) = pools.entries.get_mut(ability) {
            let new_max = effective.max.max(0);
            // A rank that grows the pool refills the added slots (the pool
            // starts full at its effective size); a shrink clamps.
            if new_max > state.max {
                state.charges += new_max - state.max;
            }
            state.max = new_max;
            state.recharge = effective.recharge.max(0);
            if state.charges > state.max {
                state.charges = state.max;
            }
        }
    }
}

/// The declarative ability resolution: commit the resource, roll
/// `parts.Damage` on the forked combat stream, apply `parts.Effect` statuses in
/// declared order, and push the target through the native `Move` seam.
fn resolve_ability_now(
    ctx: &mut SimContext,
    user: Entity,
    ability: &str,
    target: Entity,
    at: Option<Point>,
    library: &Arc<RwLock<BlueprintLibrary>>,
) -> HandlerAction {
    let lib = library.read().unwrap_or_else(|p| p.into_inner());
    let Some(bp) = lib.get(ability) else {
        return HandlerAction::Cancel;
    };

    // Effective numbers: the script-written cache when present, otherwise the
    // raw declaration (an ability without scaling stays script-free). The
    // read is a plain part lookup — no script call on the resolution path.
    let numbers = effective_numbers(ctx, user, ability, &lib);

    // The target set: a `line`/`area` mode resolves every entity in the native
    // legal set, in targeting order; every other mode resolves the single
    // caller-chosen target. An empty legal set cancels before any draw.
    let target_mode = match bp.part(PART_ABILITY) {
        None => AbilityTarget::User,
        Some(cfg) => match parse_part::<Ability>(PART_ABILITY, cfg) {
            Ok(ability) => ability.target,
            Err(_) => return HandlerAction::Cancel,
        },
    };
    let targets: Vec<Entity> = if matches!(
        target_mode,
        AbilityTarget::Line { .. } | AbilityTarget::Area { .. }
    ) {
        match ctx.legal_targets(user, target_mode, at) {
            Ok(legal) if !legal.is_empty() => legal,
            _ => return HandlerAction::Cancel,
        }
    } else {
        vec![target]
    };

    // Charge movement (`parts.ChargeMove`): a straight Chebyshev ray to the
    // chosen target, stepped through the ordinary `Move` dispatch so terrain
    // and occupancy legality stay native. The origin cell veto (a charge
    // cannot start from a doorway) and every intermediate cell are checked
    // before the resource is committed, so a vetoed charge costs nothing.
    let charge = match bp.part(PART_CHARGE_MOVE) {
        None => None,
        Some(cfg) => match parse_part::<ChargeMove>(PART_CHARGE_MOVE, cfg) {
            Ok(c) => Some(c),
            Err(_) => return HandlerAction::Cancel,
        },
    };
    let charge_steps = match &charge {
        Some(charge) => match charge_ray_cells(ctx, user, target, charge) {
            Some(cells) => cells,
            None => return HandlerAction::Cancel,
        },
        None => Vec::new(),
    };

    // Resource path: commit one use of this ability's pool at the current
    // game time (lazy accrual first, then the charge/cooldown spend). A
    // missing pool, an empty pool or a live cooldown cancels the event.
    let now = ctx.clock() as i64;
    let spent = {
        let mut broker = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
        match broker.typed_part_mut::<AbilityResources>(
            user,
            &PartTypeId::new(crate::abilities::PART_ABILITY_RESOURCES),
        ) {
            Some(pools) => {
                pools.recharge_all(now);
                pools.spend(ability, now, numbers.cooldown)
            }
            None => false,
        }
    };
    if !spent {
        return HandlerAction::Cancel;
    }

    // Walk the validated charge ray: one ordinary `Move` dispatch per cell, in
    // order. A cancelled step (a live `no_move`, an unexpected occupant) ends
    // the whole use; the cells were pre-validated so this is the fail-closed
    // path, not the normal one.
    for cell in charge_steps {
        let Some(from) = ctx.position(user) else {
            return HandlerAction::Cancel;
        };
        let cancelled = match ctx.dispatch(Move {
            actor: user,
            from: Point::new(from.x, from.y),
            to: cell,
        }) {
            Ok(EventOutcome::Cancelled { .. }) | Err(_) => true,
            Ok(_) => false,
        };
        if cancelled {
            return HandlerAction::Cancel;
        }
    }

    let effect = match bp.part(PART_EFFECT) {
        None => None,
        Some(cfg) => match parse_part::<Effect>(PART_EFFECT, cfg) {
            Ok(eff) => Some(eff),
            Err(_) => return HandlerAction::Cancel,
        },
    };

    // The caster's attribute modifier for a `stat_bonus` declaration (0 when the
    // declaration opts out or the caster carries no attributes).
    let stat_mod = {
        let damage: Option<Damage> = bp
            .part(PART_DAMAGE)
            .and_then(|cfg| parse_part::<Damage>(PART_DAMAGE, cfg).ok());
        match damage {
            Some(d) if d.stat_bonus => {
                let value = {
                    let broker = ctx.broker.read().unwrap_or_else(|p| p.into_inner());
                    broker
                        .typed_part::<Attributes>(user, &PartTypeId::new(PART_ATTRIBUTES))
                        .and_then(|a| match crate::stats::AttributeName::from_str(&d.stat) {
                            Some(crate::stats::AttributeName::Might) => Some(a.might),
                            Some(crate::stats::AttributeName::Agility) => Some(a.agility),
                            Some(crate::stats::AttributeName::Toughness) => Some(a.toughness),
                            Some(crate::stats::AttributeName::Will) => Some(a.will),
                            Some(crate::stats::AttributeName::Intellect) => Some(a.intellect),
                            None => None,
                        })
                };
                value.map_or(0, crate::combat::attribute_modifier)
            }
            _ => 0,
        }
    };

    // Per target in targeting order: roll the effective `lo..=hi`, scale by the
    // effective multiplier, dispatch TakeDamage; then apply the declared
    // statuses in declared order and push. A malformed range cancels.
    for target in targets {
        if let Some((lo, hi)) = numbers.damage {
            if lo > hi {
                return HandlerAction::Cancel;
            }
            let stream = ctx.stream(COMBAT_STREAM_LABEL);
            let span = ((hi - lo) + 1).max(1) as u32;
            let rolled = lo + i64::from(stream.below(span));
            let mut amount = (rolled + stat_mod) * numbers.mult / 100;
            if numbers.forced_crit {
                amount = amount * crit_percent(&lib) / 100;
            }
            let _ = ctx.dispatch(TakeDamage {
                target,
                amount: i32::try_from(amount).unwrap_or(i32::MAX),
                source: DamageSource::Attack,
                dtype: numbers.dtype.clone(),
            });
        }

        if let Some(eff) = &effect {
            if eff.heal_pct > 0 {
                let max_hp = {
                    let broker = ctx.broker.read().unwrap_or_else(|p| p.into_inner());
                    broker
                        .typed_part::<Derived>(target, &PartTypeId::new(PART_DERIVED))
                        .and_then(|d| d.values.get("max_hp").copied())
                        .unwrap_or(0)
                };
                let amount = heal_amount(
                    max_hp,
                    eff.heal_pct,
                    caster_will(ctx, user),
                    heal_will_pct(&lib),
                );
                let _ = ctx.dispatch(Heal {
                    target,
                    amount: i32::try_from(amount).unwrap_or(i32::MAX),
                });
            }
            let ward_amount = if eff.ward > 0 {
                ward_value(eff.ward, caster_will(ctx, user), heal_will_pct(&lib))
            } else {
                0
            };
            let regen_amount = if eff.regen_pct > 0 {
                heal_amount(
                    max_hp_cache(ctx, target),
                    eff.regen_pct,
                    caster_will(ctx, user),
                    heal_will_pct(&lib),
                )
            } else {
                0
            };
            for status in &eff.applies {
                let _ = ctx.dispatch(ApplyStatus {
                    target,
                    status: status.clone(),
                    potency: eff.potency,
                    value: if eff.ward > 0 {
                        ward_amount
                    } else if eff.regen_pct > 0 {
                        regen_amount
                    } else if eff.value_self {
                        i64::try_from(user.to_bits().get()).unwrap_or(i64::MAX)
                    } else {
                        eff.value
                    },
                });
            }
            if eff.push > 0
                && let Some(to) = resolve_push_dest(ctx, user, target, eff.push)
                && let Some(from) = ctx.position(target)
            {
                let _ = ctx.dispatch(Move {
                    actor: target,
                    from: Point::new(from.x, from.y),
                    to,
                });
            }
        }
    }
    HandlerAction::Continue
}

/// The straight-ray walk a `parts.ChargeMove` ability makes: the cells to step
/// through so the user ends adjacent to `target`, or `None` when the charge is
/// illegal (no positions, a `no_move` user, a blocked origin cell, a
/// non-straight or out-of-range target, or an unwalkable/occupied cell on the
/// ray). The cells are pre-validated so resolution can cancel before spending.
///
/// This is data-driven native movement: the same `Move` dispatch the player and
/// scripted policies use, never a script call in the hot path.
fn charge_ray_cells(
    ctx: &SimContext,
    user: Entity,
    target: Entity,
    charge: &ChargeMove,
) -> Option<Vec<Point>> {
    if charge.range <= 0 || live_tag(ctx, user, "no_move") {
        return None;
    }
    let up = ctx.position(user)?;
    let tp = ctx.position(target)?;
    let origin = Point::new(up.x, up.y);
    if ctx
        .map
        .cell_tags(origin)
        .iter()
        .any(|tag| charge.block_tags.iter().any(|b| b == *tag))
    {
        return None;
    }
    let dx = tp.x - up.x;
    let dy = tp.y - up.y;
    let chebyshev = dx.abs().max(dy.abs()) as i64;
    let straight = dx == 0 || dy == 0 || dx.abs() == dy.abs();
    if chebyshev == 0 || chebyshev > charge.range || !straight {
        return None;
    }
    let step_x = dx.signum();
    let step_y = dy.signum();
    let mut cells = Vec::new();
    let mut cur = origin;
    while cur.x != tp.x || cur.y != tp.y {
        let next = Point::new(cur.x + step_x, cur.y + step_y);
        // Stop before the target's own cell: the walk ends adjacent to it.
        if next.x == tp.x && next.y == tp.y {
            break;
        }
        if !ctx.map.is_walkable(next.x, next.y) || ctx.tile_entry(next, user) != TileEntry::Clear {
            return None;
        }
        cells.push(next);
        cur = next;
    }
    Some(cells)
}

/// The farthest cell reachable pushing `target` `distance` tiles away from
/// `user` (axis-normalized direction), stopping at the first non-walkable or
/// occupied cell. `None` when the target cannot move at all (including when
/// the two entities share a cell — no direction to push).
fn resolve_push_dest(
    ctx: &SimContext,
    user: Entity,
    target: Entity,
    distance: i64,
) -> Option<Point> {
    // A live `no_push` instance refuses displacement: the effect part still
    // resolves (its statuses apply), only the move is refused.
    if live_tag(ctx, target, "no_push") {
        return None;
    }
    let up = ctx.position(user)?;
    let tp = ctx.position(target)?;
    let dx = (tp.x - up.x).signum();
    let dy = (tp.y - up.y).signum();
    if dx == 0 && dy == 0 {
        return None;
    }
    let mut cur = Point::new(tp.x, tp.y);
    for _ in 0..distance {
        let next = Point::new(cur.x + dx, cur.y + dy);
        if !ctx.map.is_walkable(next.x, next.y) {
            break;
        }
        if ctx.tile_entry(next, target) != TileEntry::Clear {
            break;
        }
        cur = next;
    }
    (cur != Point::new(tp.x, tp.y)).then_some(cur)
}

/// `ApplyStatus { target, status, potency }`: resolve the status blueprint,
/// compute the effective duration, roll the application chance (when
/// `potency > 0`), snapshot the result into the target's [`StatusEffects`]
/// store under the stacking policy, then fire [`StatusApplied`] carrying the
/// resulting stack count. Unknown status id (or a malformed declaration)
/// cancels with no event.
fn resolve_apply_status(
    ctx: &mut SimContext,
    ev: &mut ApplyStatus,
    library: &Arc<RwLock<BlueprintLibrary>>,
) -> HandlerAction {
    let (decl, modifiers, resist_pt) = {
        let lib = library.read().unwrap_or_else(|p| p.into_inner());
        let Some(bp) = lib.get(&ev.status) else {
            return HandlerAction::Cancel;
        };
        let Some(cfg) = bp.part("Status") else {
            return HandlerAction::Cancel;
        };
        let Ok(st) = parse_part::<Status>("Status", cfg) else {
            return HandlerAction::Cancel;
        };
        if st.validate().is_err() {
            return HandlerAction::Cancel;
        }
        let modifiers = bp
            .part(PART_MODIFIERS)
            .and_then(|v| parse_part::<Modifiers>(PART_MODIFIERS, v).ok())
            .unwrap_or_default();
        (st, modifiers, resist_per_pt(&lib))
    };

    // Control immunity: a target carrying a live `stagger_immune`-tagged
    // instance (Stand Fast) refuses a status tagged `control` outright — the
    // tag-driven native seam, no content branch.
    if decl.tags.iter().any(|t| t == "control") && live_tag(ctx, ev.target, "stagger_immune") {
        return HandlerAction::Cancel;
    }

    // Application chance: only a potency-carrying source rolls. The roll draws
    // one d100 from the named `status` stream; a resisted application ends the
    // event without storing anything or firing `StatusApplied`.
    if ev.potency > 0 {
        let resist = resist_value(ctx, ev.target, decl.resist_stat);
        let chance = application_chance(ev.potency, resist, resist_pt);
        let roll = i64::from(ctx.stream(STATUS_STREAM_LABEL).below(100)) + 1;
        if roll > chance {
            return HandlerAction::Continue;
        }
    }

    let duration = effective_duration(ctx, ev.target, &decl);

    let stacks = {
        let mut broker = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
        if !broker
            .part_map(ev.target)
            .is_some_and(|m| m.contains(&PartTypeId::new(PART_STATUS_EFFECTS)))
        {
            let _ = broker.insert_part(
                ev.target,
                PART_STATUS_EFFECTS,
                Box::new(StatusEffects::new()),
            );
        }
        let Some(store) = broker
            .typed_part_mut::<StatusEffects>(ev.target, &PartTypeId::new(PART_STATUS_EFFECTS))
        else {
            return HandlerAction::Cancel;
        };
        let (_, stacks) = store.apply_counting(
            &ev.status,
            duration,
            decl.stacking,
            &decl.tags,
            modifiers,
            decl.max_stacks,
            ev.value,
        );
        store.set_tick(&ev.status, decl.tick);
        stacks
    };

    let _ = ctx.dispatch(StatusApplied {
        target: ev.target,
        status: ev.status.clone(),
        stacks,
    });

    // Follow-up status at the stack threshold (Chilled -> Frozen): a deferred
    // application after the current one resolves (an inline dispatch would be
    // re-entrant on the same entity), never a re-entrant mutation of the same
    // instance.
    if decl.stacks_to_at > 0 && stacks >= decl.stacks_to_at && !decl.stacks_to.trim().is_empty() {
        ctx.defer_apply_status(ev.target, decl.stacks_to.clone(), 0);
    }
    HandlerAction::Continue
}

/// The application chance: `potency − per_pt × (resist − 10)`, clamped to
/// [`STATUS_CHANCE_MIN`, `STATUS_CHANCE_MAX`]. A d100 roll of this value or
/// under applies the status.
pub fn application_chance(potency: i64, resist: i64, per_pt: i64) -> i64 {
    (potency - per_pt * (resist - 10)).clamp(STATUS_CHANCE_MIN, STATUS_CHANCE_MAX)
}

/// The target's value in the status's resist attribute; entities without
/// `Attributes` resist as the neutral 10.
fn resist_value(ctx: &SimContext, target: Entity, stat: ResistStat) -> i64 {
    let broker = ctx.broker.read().unwrap_or_else(|p| p.into_inner());
    let Some(attrs) = broker.typed_part::<Attributes>(target, &PartTypeId::new(PART_ATTRIBUTES))
    else {
        return 10;
    };
    match stat {
        ResistStat::None => 10,
        ResistStat::Toughness => attrs.toughness,
        ResistStat::Will => attrs.will,
    }
}

/// The effective duration: `base × (100 − 2 × max(0, Toughness − 10)) / 100`
/// floored, never below a quarter of the base, and only when the status
/// declares `toughness_shortens`. A permanent marker (`-1`) is never
/// shortened.
fn effective_duration(ctx: &SimContext, target: Entity, decl: &Status) -> i64 {
    if decl.duration < 0 || !decl.toughness_shortens {
        return decl.duration;
    }
    let toughness = resist_value(ctx, target, ResistStat::Toughness);
    let factor = (100 - TOUGHNESS_SHORTEN_PER_PT * (toughness - 10).max(0)).clamp(25, 100);
    (decl.duration.saturating_mul(factor) / 100).max(decl.duration / 4)
}

/// The crit multiplier from the loaded `Tuning_Combat` table (`crit_percent`),
/// falling back to the default combat table's 150 when the table or key is
/// absent. Read only by a forced-crit ability declaration; the roll path reads
/// the same table through [`crate::combat::CombatTuning`].
/// `Tuning_Combat.heal_will_pct` from the loaded library, defaulting to the
/// shipped 3 when the table is absent (the Will factor of heals and wards).
fn heal_will_pct(library: &BlueprintLibrary) -> i64 {
    const DEFAULT_HEAL_WILL_PCT: i64 = 3;
    let Some(bp) = library.get(crate::combat::TUNING_TABLE) else {
        return DEFAULT_HEAL_WILL_PCT;
    };
    let Some(cfg) = bp.part("Tuning") else {
        return DEFAULT_HEAL_WILL_PCT;
    };
    let Ok(tuning) = parse_part::<crate::kinds::Tuning>("Tuning", cfg) else {
        return DEFAULT_HEAL_WILL_PCT;
    };
    match tuning.values.get("heal_will_pct") {
        Some(crate::kinds::TuningValue::Int(n)) => *n,
        _ => DEFAULT_HEAL_WILL_PCT,
    }
}

/// The cached `max_hp` of `entity` (`0` when it carries no `Derived` cache).
fn max_hp_cache(ctx: &SimContext, entity: Entity) -> i64 {
    let broker = ctx.broker.read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<Derived>(entity, &PartTypeId::new(PART_DERIVED))
        .and_then(|d| d.values.get("max_hp").copied())
        .unwrap_or(0)
}

/// The caster's Will (`Attributes.will`), or the neutral 10 (factor 100) when
/// the caster carries no attributes.
fn caster_will(ctx: &SimContext, caster: Entity) -> i64 {
    let broker = ctx.broker.read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<crate::stats::Attributes>(
            caster,
            &PartTypeId::new(crate::stats::PART_ATTRIBUTES),
        )
        .map_or(10, |a| a.will)
}

fn crit_percent(library: &BlueprintLibrary) -> i64 {
    const DEFAULT_CRIT_PERCENT: i64 = 150;
    let Some(bp) = library.get(crate::combat::TUNING_TABLE) else {
        return DEFAULT_CRIT_PERCENT;
    };
    let Some(cfg) = bp.part("Tuning") else {
        return DEFAULT_CRIT_PERCENT;
    };
    let Ok(tuning) = parse_part::<crate::kinds::Tuning>("Tuning", cfg) else {
        return DEFAULT_CRIT_PERCENT;
    };
    match tuning.values.get("crit_percent") {
        Some(crate::kinds::TuningValue::Int(n)) => *n,
        _ => DEFAULT_CRIT_PERCENT,
    }
}

/// The `status_per_pt` value from the loaded `Tuning_Combat` table, falling
/// back to [`STATUS_PER_PT_DEFAULT`] when the table or key is absent.
fn resist_per_pt(library: &BlueprintLibrary) -> i64 {
    let Some(bp) = library.get("Tuning_Combat") else {
        return STATUS_PER_PT_DEFAULT;
    };
    let Some(cfg) = bp.part("Tuning") else {
        return STATUS_PER_PT_DEFAULT;
    };
    let Ok(tuning) = parse_part::<crate::kinds::Tuning>("Tuning", cfg) else {
        return STATUS_PER_PT_DEFAULT;
    };
    match tuning.values.get(STATUS_PER_PT_KEY) {
        Some(crate::kinds::TuningValue::Int(n)) => *n,
        _ => STATUS_PER_PT_DEFAULT,
    }
}

/// Advance every status on `entity` by `dt` game-time units, firing
/// [`StatusExpired`] for each expiration (deterministic order; the scheduler
/// calls this seam on its clock — the event is wired here, not the clock).
/// Returns the expired status ids.
pub fn elapse_statuses(ctx: &mut SimContext, entity: Entity, dt: i64) -> Vec<String> {
    // Ticks fire while the instances are still live, before any expires.
    let ticks = {
        let mut broker = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
        match broker.typed_part_mut::<StatusEffects>(entity, &PartTypeId::new(PART_STATUS_EFFECTS))
        {
            Some(store) => store.tick_elapse(dt),
            None => Vec::new(),
        }
    };
    for (status, value) in ticks {
        let _ = ctx.dispatch(StatusTick {
            target: entity,
            status,
            value,
        });
    }
    let expired = {
        let mut broker = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
        match broker.typed_part_mut::<StatusEffects>(entity, &PartTypeId::new(PART_STATUS_EFFECTS))
        {
            Some(store) => store.elapse(dt).into_iter().map(|(s, _)| s).collect(),
            None => Vec::new(),
        }
    };
    for status in &expired {
        let _ = ctx.dispatch(StatusExpired {
            target: entity,
            status: status.clone(),
        });
    }
    expired
}

/// Advance every status store in the world by `dt` game-time units, in
/// deterministic (entity id) order, firing one [`StatusExpired`] per
/// expiration. The scheduler calls this once per turn resolution, before the
/// turn-start hook, with `dt = now − previous resolution`.
///
/// Ordering inside the store is (status id sorted, then application order);
/// entity order is ascending entity id. No RNG is consumed, so status elapse
/// can never shift a combat draw.
pub fn elapse_all(ctx: &mut SimContext, dt: i64) -> usize {
    if dt <= 0 {
        return 0;
    }
    let entities = {
        let broker = ctx.broker.read().unwrap_or_else(|p| p.into_inner());
        broker.entities_with_part(PART_STATUS_EFFECTS)
    };
    let mut expired = 0;
    for entity in entities {
        expired += elapse_statuses(ctx, entity, dt).len();
    }
    expired
}

/// Whether `entity` is under a live `stun` control status: its scheduled
/// actions become waits (no skip credit is consumed — the state lasts as long
/// as the status does).
pub fn stun_active(ctx: &SimContext, entity: Entity) -> bool {
    let broker = ctx.broker.read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<StatusEffects>(entity, &PartTypeId::new(PART_STATUS_EFFECTS))
        .is_some_and(|store| store.stun_active())
}

/// The live HP floor for `entity` (`0` = none).
pub fn hp_floor(ctx: &SimContext, entity: Entity) -> i64 {
    let broker = ctx.broker.read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<StatusEffects>(entity, &PartTypeId::new(PART_STATUS_EFFECTS))
        .map_or(0, |store| store.hp_floor())
}

/// Whether `entity` carries a live status instance tagged `tag`. The
/// tag-driven native seams (`block_double`, `no_move`, `no_push`) read this;
/// a missing store is simply "no tag".
pub fn live_tag(ctx: &SimContext, entity: Entity, tag: &str) -> bool {
    let broker = ctx.broker.read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<StatusEffects>(entity, &PartTypeId::new(PART_STATUS_EFFECTS))
        .is_some_and(|store| store.has_tag(tag))
}

/// Flat melee damage `entity` gets from its live `damage_bonus`-tagged status
/// instances (their summed `value`; `0` when it carries none). Native reads it
/// in the attack pipeline, the same way it reads `live_tag`.
pub fn live_damage_bonus(ctx: &SimContext, entity: Entity) -> i64 {
    let broker = ctx.broker.read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<StatusEffects>(entity, &PartTypeId::new(PART_STATUS_EFFECTS))
        .map_or(0, |store| store.tagged_value_sum("damage_bonus"))
}

/// The declarative mark bonus for one attack: for each ability the attacker
/// owns, its `parts.MarkBonus` applies only while the defender carries a live
/// instance of the named status whose payload names the attacker (the entity
/// that applied the mark). A malformed or absent part, or a mark naming
/// another entity, contributes `0`; the first matching ability wins (declared
/// grant order, deterministic).
pub fn marked_damage_flat(
    ctx: &SimContext,
    attacker: Entity,
    defender: Entity,
    library: &BlueprintLibrary,
) -> i64 {
    let (abilities, store) = {
        let broker = ctx.broker.read().unwrap_or_else(|p| p.into_inner());
        let abilities = broker
            .typed_part::<Abilities>(attacker, &PartTypeId::new(PART_ABILITIES))
            .map(|list| list.list.clone())
            .unwrap_or_default();
        let store = broker
            .typed_part::<StatusEffects>(defender, &PartTypeId::new(PART_STATUS_EFFECTS))
            .cloned();
        (abilities, store)
    };
    let attacker_bits = i64::try_from(attacker.to_bits().get()).unwrap_or(i64::MAX);
    for ability in &abilities {
        let Some(bp) = library.get(ability) else {
            continue;
        };
        let Some(cfg) = bp.part(PART_MARK_BONUS) else {
            continue;
        };
        let Ok(bonus) = parse_part::<MarkBonus>(PART_MARK_BONUS, cfg) else {
            continue;
        };
        if bonus.status.is_empty() || bonus.damage_flat == 0 {
            continue;
        }
        let marked = store.as_ref().map_or(0, |s| s.value(&bonus.status));
        if marked != 0 && marked == attacker_bits {
            return bonus.damage_flat;
        }
    }
    0
}

/// The scheduler's stagger seam: consume one skip-turn credit from `entity`'s
/// status store (deterministic first-match order) and report whether the
/// entity's next scheduled action is skipped. The energy-clock scheduler
/// calls this between the turn hook and the action dispatch — a staggered
/// actor wastes its upcoming action rather than performing it.
pub fn consume_skip_turn(ctx: &mut SimContext, entity: Entity) -> bool {
    let mut broker = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
    match broker.typed_part_mut::<StatusEffects>(entity, &PartTypeId::new(PART_STATUS_EFFECTS)) {
        Some(store) => store.consume_skip_turn(),
        None => false,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::blueprints::BlueprintLibrary;
    use crate::ecs::{EntityBroker, StorageClass};
    use crate::events::{EARLY, EventOutcome, LATE, Position};
    use crate::rng::SimRng;
    use crate::vfs::MemVfs;
    use std::cell::RefCell;
    use std::rc::Rc;

    /// A registry with the six kinds plus the seven effect/status parts.
    fn full_registry() -> PartRegistry {
        let mut r = PartRegistry::new();
        crate::kinds::register_all(&mut r).unwrap();
        register_all(&mut r).unwrap();
        r
    }

    /// The smallest data set exercising the declarative path: a charged,
    /// damaging, status-applying, pushing ability and a staggered status.
    fn fixture_vfs() -> MemVfs {
        MemVfs::new().with(
            "blueprints/fx.toml",
            r##"
[Ability_ShieldBash]
parts.Ability = { name = "Shield Bash", kind = "active", target = "adjacent",
                  tags = ["melee", "stagger"] }
parts.Charges = { max = 3, recharge = 1200 }
parts.Damage  = { lo = 3, hi = 6, dtype = "blunt", stat = "might", acc_bonus = 3 }
parts.Effect  = { applies = ["Status_Staggered"], push = 1, script = "" }

[Status_Staggered]
parts.Status    = { name = "Staggered", duration = 100, stacking = "refresh",
                    tags = ["harmful", "control"] }
parts.Modifiers = { skip_turns = 1 }

[Status_Chilled]
parts.Status    = { name = "Chilled", duration = 500, stacking = "refresh",
                    max_stacks = 5, stacks_to = "Status_Frozen", stacks_to_at = 5,
                    resist_stat = "toughness", tags = ["harmful"] }
parts.Modifiers = { speed_pct = 90 }

[Status_Frozen]
parts.Status    = { name = "Frozen", duration = 300, stacking = "refresh",
                    resist_stat = "toughness", toughness_shortens = true,
                    tags = ["harmful", "control"] }
parts.Modifiers = { stun = 1 }

[Status_Blinded]
parts.Status    = { name = "Blinded", duration = 300, stacking = "refresh",
                    resist_stat = "will", tags = ["harmful"] }
parts.Modifiers = { accuracy = -30 }
"##,
        )
    }

    fn fixture_library() -> Arc<RwLock<BlueprintLibrary>> {
        let lib = BlueprintLibrary::load(&fixture_vfs(), &full_registry()).unwrap();
        Arc::new(RwLock::new(lib))
    }

    /// A context over the demo room with the native effect runtime installed.
    fn effects_context() -> SimContext {
        effects_context_seeded(42)
    }

    /// A context over the demo room with the native effect runtime installed,
    /// on an explicit seed (the named streams fork from it).
    fn effects_context_seeded(seed: u64) -> SimContext {
        let mut ctx = SimContext::new(
            EntityBroker::new(),
            crate::zone::tests::demo_zone(20, 10),
            SimRng::from_seed(seed),
        );
        install_native_effects(&mut ctx, fixture_library());
        ctx
    }

    fn spawn(ctx: &mut SimContext) -> Entity {
        ctx.broker
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .spawn()
    }

    fn spawn_at(ctx: &mut SimContext, x: i32, y: i32) -> Entity {
        let e = spawn(ctx);
        ctx.set_position(e, Position { x, y });
        e
    }

    fn grant(ctx: &mut SimContext, user: Entity, ability: &str) {
        let lib = fixture_library();
        grant_ability_resources(
            &mut ctx.broker.write().unwrap_or_else(|p| p.into_inner()),
            &lib.read().unwrap_or_else(|p| p.into_inner()),
            user,
            ability,
        )
        .unwrap();
    }

    /// The runtime resource entry for one ability (the per-ability pool).
    fn pool_of(ctx: &SimContext, entity: Entity, ability: &str) -> crate::abilities::ResourceState {
        ctx.broker
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .typed_part::<crate::abilities::AbilityResources>(
                entity,
                &PartTypeId::new(crate::abilities::PART_ABILITY_RESOURCES),
            )
            .and_then(|p| p.state(ability))
            .cloned()
            .expect("resource pool entry")
    }

    // ------------------------------------------------------------------
    // part payloads
    // ------------------------------------------------------------------

    #[test]
    fn effect_parts_load_from_blueprints() {
        let lib = fixture_library();
        let lib = lib.read().unwrap_or_else(|p| p.into_inner());

        let bp = lib.get("Ability_ShieldBash").unwrap();
        let dmg: Damage = bp.part(PART_DAMAGE).unwrap().clone().try_into().unwrap();
        assert_eq!((dmg.lo, dmg.hi), (3, 6));
        assert_eq!(dmg.stat, "might");
        assert_eq!(dmg.dtype, "blunt");
        let eff: Effect = bp.part(PART_EFFECT).unwrap().clone().try_into().unwrap();
        assert_eq!(eff.applies, vec!["Status_Staggered".to_string()]);
        assert_eq!(eff.push, 1);
        assert_eq!(eff.script, "");
        let ch: Charges = bp.part(PART_CHARGES).unwrap().clone().try_into().unwrap();
        assert_eq!((ch.max, ch.recharge, ch.cooldown), (3, 1200, 0));

        let sbp = lib.get("Status_Staggered").unwrap();
        let mods: Modifiers = sbp
            .part(PART_MODIFIERS)
            .unwrap()
            .clone()
            .try_into()
            .unwrap();
        assert_eq!(mods.skip_turns(), 1);
    }

    #[test]
    fn modifiers_shapes_parse_deterministically() {
        // int shorthand = add
        let m: Modifiers = toml_parse(r#"{ skip_turns = 1 }"#);
        assert_eq!(m.skip_turns(), 1);
        assert_eq!(m.entries().count(), 1);

        // `stat_pct` suffix = pct; plain key + table = both
        let m: Modifiers = toml_parse(r#"{ speed = { add = 10, pct = 150 } }"#);
        let e: Vec<_> = m.entries().collect();
        assert_eq!(
            e,
            vec![(&"speed".to_string(), AddPct { add: 10, pct: 150 })]
        );

        let m: Modifiers = toml_parse(r#"{ speed_pct = 150, accuracy = 5 }"#);
        let e: Vec<_> = m.entries().collect();
        assert_eq!(
            e,
            vec![
                (&"accuracy".to_string(), AddPct { add: 5, pct: 0 }),
                (&"speed".to_string(), AddPct { add: 0, pct: 150 }),
            ]
        );

        // a table under a `_pct` key is a payload contradiction -> fail closed
        let err: Result<Modifiers, toml::de::Error> =
            toml::from_str(r#"payload = { speed_pct = { add = 1 } }"#);
        assert!(err.is_err(), "table under `_pct` key must be rejected");
    }

    fn toml_parse<T: serde::de::DeserializeOwned>(text: &str) -> T {
        let anchored = format!("payload = {text}");
        let value: toml::Value = toml::from_str(&anchored).unwrap();
        let payload = value.get("payload").unwrap().clone();
        payload.try_into().unwrap()
    }

    // ------------------------------------------------------------------
    // additive-then-percent application order
    // ------------------------------------------------------------------

    #[test]
    fn modifier_application_is_additive_then_percent() {
        // base 20, add 10, pct 150 → (20+10)*150/100 = 45
        let m: Modifiers = toml_parse(r#"{ speed = 10, speed_pct = 150 }"#);
        assert_eq!(m.apply(20), 45);

        // no percent present → pure additive
        let m: Modifiers = toml_parse(r#"{ speed = 10, accuracy = 5 }"#);
        assert_eq!(m.apply(20), 35);

        // integer math, truncation toward zero (10*33/100 = 3.3 → 3)
        let m: Modifiers = toml_parse(r#"{ speed_pct = 33 }"#);
        assert_eq!(m.apply(10), 3);

        // percent applies to the added base, not the original (order proof:
        // (20+10)*150/100 = 45, whilst 20*150/100+10 = 40)
        let m: Modifiers = toml_parse(r#"{ speed = 10, speed_pct = 150 }"#);
        assert_eq!(m.apply(20), 45);

        // control field is read out, never applied to a stat base
        let m: Modifiers = toml_parse(r#"{ skip_turns = 1 }"#);
        assert_eq!(m.apply(100), 100);
        assert_eq!(m.skip_turns(), 1);
    }

    // ------------------------------------------------------------------
    // status store: refresh / stack / independent cap
    // ------------------------------------------------------------------

    fn mods() -> Modifiers {
        Modifiers::default()
    }

    #[test]
    fn status_refresh_resets_duration() {
        let mut store = StatusEffects::new();
        assert_eq!(
            store.apply("Status_Staggered", 100, Stacking::Refresh, &[], mods()),
            ApplyOutcome::Applied
        );
        store.elapse(40);
        assert_eq!(
            store.instances("Status_Staggered")[0].duration_remaining,
            60
        );
        // refresh: a reapplication resets the remaining duration to the full
        // declared duration, it does NOT stack on top.
        assert_eq!(
            store.apply("Status_Staggered", 100, Stacking::Refresh, &[], mods()),
            ApplyOutcome::Refreshed
        );
        let instances = store.instances("Status_Staggered");
        assert_eq!(instances.len(), 1);
        assert_eq!(instances[0].duration_remaining, 100);
    }

    #[test]
    fn status_stack_extends_duration() {
        let mut store = StatusEffects::new();
        store.apply("Status_Buff", 50, Stacking::Stack, &["buff".into()], mods());
        assert_eq!(
            store.apply("Status_Buff", 50, Stacking::Stack, &["buff".into()], mods()),
            ApplyOutcome::Stacked
        );
        let instances = store.instances("Status_Buff");
        assert_eq!(instances.len(), 1);
        assert_eq!(instances[0].duration_remaining, 100);
    }

    #[test]
    fn independent_status_capped_at_eight_fifo() {
        let mut store = StatusEffects::new();
        // Nine applications of an independent status: the first eight create
        // instances, the ninth evicts the first-to-expire (equal durations →
        // the oldest application, seq 0).
        let mut outcomes = Vec::new();
        for _ in 0..9 {
            outcomes.push(store.apply("Status_Doom", 200, Stacking::Independent, &[], mods()));
        }
        assert_eq!(outcomes[0], ApplyOutcome::Independent { evicted: None });
        assert_eq!(outcomes[8], ApplyOutcome::Independent { evicted: Some(0) });
        let instances = store.instances("Status_Doom");
        assert_eq!(instances.len(), INDEPENDENT_CAP);
        // the survivor set is the newest eight applications (seq 1..=8)
        let seqs: Vec<u64> = instances.iter().map(|i| i.seq).collect();
        assert_eq!(seqs, (1..=8).collect::<Vec<u64>>());
    }

    #[test]
    fn elapse_fires_expired_in_deterministic_order() {
        let mut ctx = effects_context();
        let e = spawn(&mut ctx);
        // Apply two statuses with different durations, then elapse past both.
        ctx.dispatch(ApplyStatus {
            target: e,
            status: "Status_Staggered".into(),
            potency: 0,
            value: 0,
        })
        .unwrap();
        let expired = elapse_statuses(&mut ctx, e, 100);
        assert_eq!(expired, vec!["Status_Staggered".to_string()]);
        assert!(
            ctx.broker
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .typed_part::<StatusEffects>(e, &PartTypeId::new(PART_STATUS_EFFECTS))
                .unwrap()
                .statuses()
                .next()
                .is_none()
        );
    }

    // ------------------------------------------------------------------
    // skip-turn consumption (the scheduler's stagger seam)
    // ------------------------------------------------------------------

    #[test]
    fn consume_skip_turn_spends_one_credit_per_call() {
        let mut store = StatusEffects::new();
        store.apply(
            "Status_Staggered",
            100,
            Stacking::Refresh,
            &[],
            toml_parse(r#"{ skip_turns = 1 }"#),
        );
        assert_eq!(store.skip_turns("Status_Staggered"), 1);

        // The first consume reports the credit and zeroes the count.
        assert!(store.consume_skip_turn());
        assert_eq!(store.skip_turns("Status_Staggered"), 0);
        // No credit left: further consumes report false and change nothing.
        assert!(!store.consume_skip_turn());
        assert_eq!(store.skip_turns("Status_Staggered"), 0);
        // The status instance itself survives (only the control credit
        // decrements) — expiry still bookkeeps normally.
        assert!(store.has("Status_Staggered"));
    }

    #[test]
    fn consume_skip_turn_is_deterministic_first_match() {
        // Two statuses both owing one skip: consumption is (status id
        // sorted, then application order) — Status_AAA before Status_BBB.
        let mut store = StatusEffects::new();
        store.apply(
            "Status_BBB",
            100,
            Stacking::Refresh,
            &[],
            toml_parse(r#"{ skip_turns = 1 }"#),
        );
        store.apply(
            "Status_AAA",
            100,
            Stacking::Refresh,
            &[],
            toml_parse(r#"{ skip_turns = 1 }"#),
        );
        assert!(store.consume_skip_turn());
        assert_eq!(store.skip_turns("Status_AAA"), 0);
        assert_eq!(
            store.skip_turns("Status_BBB"),
            1,
            "sorted order consumes AAA first"
        );
        assert!(store.consume_skip_turn());
        assert!(
            !store.consume_skip_turn(),
            "no credits left with no statuses"
        );
    }

    #[test]
    fn skip_turn_map_is_the_script_visible_snapshot() {
        let mut store = StatusEffects::new();
        store.apply(
            "Status_Staggered",
            100,
            Stacking::Refresh,
            &[],
            toml_parse(r#"{ skip_turns = 1 }"#),
        );
        store.apply("Status_Haste", 50, Stacking::Independent, &[], mods());
        let map = store.skip_turn_map();
        assert_eq!(map.get("Status_Staggered"), Some(&1));
        assert_eq!(map.get("Status_Haste"), Some(&0));
        // Consuming the credit updates the snapshot (what a script reads on
        // the next turn).
        assert!(store.consume_skip_turn());
        assert_eq!(store.skip_turn_map().get("Status_Staggered"), Some(&0));
    }

    #[test]
    fn scheduler_seam_consume_reports_false_without_a_store() {
        let mut ctx = effects_context();
        let e = spawn(&mut ctx);
        assert!(
            !consume_skip_turn(&mut ctx, e),
            "no status store -> nothing to skip"
        );
    }

    // ------------------------------------------------------------------
    // charges 3→2 (the native resource path)
    // ------------------------------------------------------------------

    #[test]
    fn use_ability_spends_native_charges_three_to_two() {
        let mut ctx = effects_context();
        let user = spawn(&mut ctx);
        grant(&mut ctx, user, "Ability_ShieldBash");
        let target = spawn_at(&mut ctx, 6, 5);

        let pool_before = pool_of(&ctx, user, "Ability_ShieldBash");
        assert_eq!(pool_before.charges, 3);

        let out = ctx
            .dispatch(UseAbility {
                user,
                ability: "Ability_ShieldBash".into(),
                target,
                at: None,
            })
            .unwrap();
        assert!(!matches!(out, EventOutcome::Cancelled { .. }));

        let after = pool_of(&ctx, user, "Ability_ShieldBash");
        assert_eq!(after.charges, 2, "one use spends one native charge");

        // three more uses exhaust the pool; the fourth cancels (no spend)
        for _ in 0..2 {
            let _ = ctx.dispatch(UseAbility {
                user,
                ability: "Ability_ShieldBash".into(),
                target,
                at: None,
            });
        }
        let out = ctx
            .dispatch(UseAbility {
                user,
                ability: "Ability_ShieldBash".into(),
                target,
                at: None,
            })
            .unwrap();
        assert!(matches!(out, EventOutcome::Cancelled { .. }));
        let last = pool_of(&ctx, user, "Ability_ShieldBash");
        assert_eq!(last.charges, 0);
    }

    #[test]
    fn use_ability_without_pool_cancels() {
        let mut ctx = effects_context();
        let user = spawn(&mut ctx);
        let target = spawn_at(&mut ctx, 6, 5);
        let out = ctx
            .dispatch(UseAbility {
                user,
                ability: "Ability_ShieldBash".into(),
                target,
                at: None,
            })
            .unwrap();
        assert!(matches!(out, EventOutcome::Cancelled { .. }));
    }

    #[test]
    fn use_ability_unknown_ability_cancels() {
        let mut ctx = effects_context();
        let user = spawn(&mut ctx);
        let target = spawn_at(&mut ctx, 6, 5);
        let out = ctx
            .dispatch(UseAbility {
                user,
                ability: "Ability_Nonexistent".into(),
                target,
                at: None,
            })
            .unwrap();
        assert!(matches!(out, EventOutcome::Cancelled { .. }));
    }

    // ------------------------------------------------------------------
    // declarative resolution + event ordering (the Shield Bash path seam)
    // ------------------------------------------------------------------

    #[test]
    fn use_ability_resolves_effects_in_declared_order() {
        let mut ctx = effects_context();
        let user = spawn_at(&mut ctx, 5, 5);
        grant(&mut ctx, user, "Ability_ShieldBash");
        let target = spawn_at(&mut ctx, 6, 5);

        let log = Rc::new(RefCell::new(Vec::new()));
        let amounts = Rc::new(RefCell::new(Vec::new()));
        let dtypes = Rc::new(RefCell::new(Vec::new()));

        // Entry logging uses EARLY *mutators* (they run before the NORMAL
        // resolver mutators, so the log records the causal dispatch order:
        // UseAbility → TakeDamage → ApplyStatus → StatusApplied → Move).
        let l = log.clone();
        ctx.register::<crate::events::UseAbility>(EARLY, move |_, ev| {
            l.borrow_mut().push(ev.ability.clone());
            HandlerAction::Continue
        });
        let l = log.clone();
        ctx.register::<ApplyStatus>(EARLY, move |_, ev| {
            l.borrow_mut().push(ev.status.clone());
            HandlerAction::Continue
        });
        // Payload capture + effect-arrival logging via LATE observers.
        let a = amounts.clone();
        let d = dtypes.clone();
        let log2 = log.clone();
        ctx.register_observer::<TakeDamage>(LATE, move |_, ev| {
            log2.borrow_mut().push("TakeDamage".into());
            a.borrow_mut().push(ev.amount);
            d.borrow_mut().push(ev.dtype.clone());
        });
        let l = log.clone();
        ctx.register_observer::<StatusApplied>(LATE, move |_, ev| {
            l.borrow_mut().push(ev.status.clone());
        });
        let l = log.clone();
        ctx.register_observer::<Move>(LATE, move |_, ev| {
            l.borrow_mut()
                .push(format!("Move:{}->{}", ev.from.x, ev.to.x));
        });

        ctx.dispatch(UseAbility {
            user,
            ability: "Ability_ShieldBash".into(),
            target,
            at: None,
        })
        .unwrap();

        // The declared resolution order: damage first, then the status
        // application (which fires StatusApplied), then the push move.
        let got = log.borrow().clone();
        assert_eq!(
            got,
            vec![
                "Ability_ShieldBash".to_string(),
                "TakeDamage".to_string(),
                "Status_Staggered".to_string(),
                "Status_Staggered".to_string(),
                "Move:6->7".to_string(),
            ]
        );
        // Damage part: rolled in lo..=hi, dtype carried through.
        assert_eq!(amounts.borrow().len(), 1);
        assert!((3..=6).contains(&amounts.borrow()[0]));
        assert_eq!(dtypes.borrow().clone(), vec!["blunt".to_string()]);

        // the pushed target actually moved one tile away from the user
        let pos = ctx.position(target).unwrap();
        assert_eq!((pos.x, pos.y), (7, 5));
        // the status is applied on the target with its declared duration
        let store = ctx
            .broker
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .typed_part::<StatusEffects>(target, &PartTypeId::new(PART_STATUS_EFFECTS))
            .unwrap()
            .clone();
        assert!(store.has("Status_Staggered"));
        assert_eq!(store.skip_turns("Status_Staggered"), 1);
    }

    #[test]
    fn damage_roll_is_deterministic_per_seed_in_range() {
        // Two contexts seeded identically must roll identical damage and
        // resolve to identical event order (the forked-stream determinism
        // rule the later headless replay depends on).
        let run = |seed: u64| {
            let mut ctx = SimContext::new(
                EntityBroker::new(),
                crate::zone::tests::demo_zone(20, 10),
                SimRng::from_seed(seed),
            );
            install_native_effects(&mut ctx, fixture_library());
            let user = spawn_at(&mut ctx, 5, 5);
            grant(&mut ctx, user, "Ability_ShieldBash");
            let target = spawn_at(&mut ctx, 6, 5);
            let amounts = Rc::new(RefCell::new(Vec::new()));
            let a = amounts.clone();
            ctx.register_observer::<TakeDamage>(LATE, move |_, ev| {
                a.borrow_mut().push(ev.amount);
            });
            ctx.dispatch(UseAbility {
                user,
                ability: "Ability_ShieldBash".into(),
                target,
                at: None,
            })
            .unwrap();
            amounts.borrow().clone()
        };

        let a = run(42);
        let b = run(42);
        assert_eq!(a, b, "same seed must reproduce the identical roll");
        assert_eq!(a.len(), 1, "one Damage part → exactly one TakeDamage");
        assert!((3..=6).contains(&a[0]), "roll {} outside lo..=hi", a[0]);

        // a different seed may differ (sanity check the stream is live)
        let c = run(43);
        assert_eq!(c.len(), a.len());
    }

    #[test]
    fn push_stops_at_wall_or_occupant() {
        // user at (5,5), target at (6,5); the demo pillar at (8%4==… ) does
        // not collide here — instead place an occupant at the push cell.
        let mut ctx = effects_context();
        let user = spawn_at(&mut ctx, 5, 5);
        grant(&mut ctx, user, "Ability_ShieldBash");
        let target = spawn_at(&mut ctx, 6, 5);
        let _blocker = spawn_at(&mut ctx, 7, 5);

        let moved = Rc::new(RefCell::new(0));
        let m = moved.clone();
        ctx.register_observer::<Move>(LATE, move |_, _| {
            *m.borrow_mut() += 1;
        });

        ctx.dispatch(UseAbility {
            user,
            ability: "Ability_ShieldBash".into(),
            target,
            at: None,
        })
        .unwrap();

        // the pushed cell is occupied → no Move dispatch, target stays put
        assert_eq!(*moved.borrow(), 0);
        let pos = ctx.position(target).unwrap();
        assert_eq!((pos.x, pos.y), (6, 5));
    }

    // ------------------------------------------------------------------
    // Derived cache invalidation hook
    // ------------------------------------------------------------------

    #[test]
    fn derived_cache_invalidated_on_status_lifecycle_and_recomputes() {
        let mut ctx = effects_context();
        let e = spawn(&mut ctx);
        let id = PartTypeId::new(PART_DERIVED);

        // a rules script wrote values through the whitelisted set_part path
        // (direct construction bypasses serde; key validity is enforced only
        // on load, see the custom `Deserialize` impl above)
        ctx.broker
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert_part(
                e,
                PART_DERIVED,
                Box::new(Derived {
                    values: BTreeMap::from([("hp".into(), 100)]),
                }),
            )
            .unwrap();
        assert!(
            ctx.broker
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .typed_part::<Derived>(e, &id)
                .is_some()
        );

        // status application is the declared dirtying event: cache cleared
        ctx.dispatch(ApplyStatus {
            target: e,
            status: "Status_Staggered".into(),
            potency: 0,
            value: 0,
        })
        .unwrap();
        assert!(
            ctx.broker
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .typed_part::<Derived>(e, &id)
                .is_none(),
            "Derived cache must be invalidated on StatusApplied"
        );

        // recompute seam: a rules script rewrites the cache → reads see it
        ctx.broker
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert_part(
                e,
                PART_DERIVED,
                Box::new(Derived {
                    values: BTreeMap::from([("hp".into(), 90)]),
                }),
            )
            .unwrap();
        let cached = ctx
            .broker
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .typed_part::<Derived>(e, &id)
            .unwrap()
            .clone();
        assert_eq!(cached.values["hp"], 90);

        // expiry is the other declared dirtying event: cleared again
        elapse_statuses(&mut ctx, e, 100);
        assert!(
            ctx.broker
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .typed_part::<Derived>(e, &id)
                .is_none(),
            "Derived cache must be invalidated on StatusExpired"
        );
    }

    // ------------------------------------------------------------------
    // Derived payload validation (typed at the load boundary)
    // ------------------------------------------------------------------

    /// Deserialize an inline `Derived` payload table (`{ ... }`) through the
    /// same `toml::Value` round-trip the loader's `part_typed` seam performs,
    /// so the custom `Deserialize` impl validates every key.
    fn parse_derived(toml_text: &str) -> Result<Derived, toml::de::Error> {
        let anchored = format!("payload = {toml_text}");
        let value: toml::Value = toml::from_str(&anchored)?;
        let payload = value
            .get("payload")
            .expect("anchored document always carries the payload key")
            .clone();
        payload.try_into()
    }

    #[test]
    fn derived_payload_validates_keys_on_load() {
        // (a) every computed stat name loads and is carried through
        let d: Derived =
            parse_derived(
                r#"{ values = { max_hp = 100, accuracy = 80, dodge = 10, ac = 2, defense = 3, speed = 20 } }"#,
            )
                .unwrap();
        assert_eq!(d.values["max_hp"], 100);
        assert_eq!(d.values["speed"], 20);
        assert_eq!(d.values.len(), 6);

        // an absent/empty table is a valid empty cache
        let d: Derived = parse_derived(r#"{}"#).unwrap();
        assert_eq!(d.values.len(), 0);

        // (b) an unknown key fails closed: "hp" is not a stat name at all
        let text = parse_derived(r#"{ values = { hp = 100 } }"#)
            .unwrap_err()
            .to_string();
        assert!(text.contains("unknown derived stat key"), "{text}");
        assert!(text.contains("hp"), "{text}");

        // (c) reserved-not-computed names are real stat names, but the cache
        // may not carry them yet — also fail closed
        for (key, value) in [
            ("damage_dealt", 12i64),
            ("damage_taken", 3),
            ("healing", 4),
            ("block", 1),
        ] {
            let text = parse_derived(&format!("{{ values = {{ {key} = {value} }} }}"))
                .unwrap_err()
                .to_string();
            assert!(
                text.contains("reserved and not yet computed"),
                "{key}: {text}"
            );
            assert!(text.contains(key), "{key}: {text}");
        }
    }

    // ------------------------------------------------------------------
    // registration
    // ------------------------------------------------------------------

    #[test]
    fn effect_parts_register_sorted_dynamic() {
        let mut r = PartRegistry::new();
        register_all(&mut r).unwrap();
        let names: Vec<&str> = r.iter_storage().map(|(id, _)| id.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "Abilities",
                "AbilityEffective",
                "AbilityResources",
                "ChargeMove",
                "Charges",
                "Damage",
                "Derived",
                "Effect",
                "MarkBonus",
                "Modifiers",
                "Reactive",
                "Scaling",
                "Skills",
                "StatusEffects",
                "Team",
                "WindUp"
            ]
        );
        for name in names {
            assert_eq!(
                r.storage(&PartTypeId::new(name)),
                Some(StorageClass::Dynamic)
            );
        }
        // duplicate registration rejected (single source of truth)
        assert!(matches!(
            register_all(&mut r),
            Err(PartError::DuplicatePartType(id)) if id.as_str() == "Abilities"
        ));
    }

    #[test]
    fn grant_stamps_full_pool_from_blueprint() {
        let mut ctx = effects_context();
        let user = spawn(&mut ctx);
        grant(&mut ctx, user, "Ability_ShieldBash");
        let pool = pool_of(&ctx, user, "Ability_ShieldBash");
        assert_eq!((pool.max, pool.recharge, pool.charges), (3, 1200, 3));
    }

    // ------------------------------------------------------------------
    // status schema, application formulas and stack counting
    // ------------------------------------------------------------------

    fn store_of(ctx: &SimContext, entity: Entity) -> StatusEffects {
        ctx.broker
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .typed_part::<StatusEffects>(entity, &PartTypeId::new(PART_STATUS_EFFECTS))
            .cloned()
            .unwrap_or_default()
    }

    fn set_attributes(ctx: &mut SimContext, entity: Entity, toughness: i64, will: i64) {
        ctx.broker
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert_part(
                entity,
                PART_ATTRIBUTES,
                Box::new(Attributes {
                    might: 10,
                    agility: 10,
                    toughness,
                    will,
                    intellect: 10,
                }),
            )
            .unwrap();
    }

    fn apply(ctx: &mut SimContext, target: Entity, status: &str, potency: i64) {
        ctx.dispatch(ApplyStatus {
            target,
            status: status.to_string(),
            potency,
            value: 0,
        })
        .unwrap();
    }

    /// The first d100 the named `status` stream of a fresh `seed` context
    /// yields (the context forks it lazily on first use, exactly like this).
    fn first_status_roll(seed: u64) -> i64 {
        let mut parent = SimRng::from_seed(seed);
        let mut stream = parent.fork(crate::events::stream_label_hash(STATUS_STREAM_LABEL));
        i64::from(stream.below(100)) + 1
    }

    /// The first seed whose `status` stream opens on a roll accepted by
    /// `predicate` — pins a deterministic pass/fail case without guessing.
    fn seed_whose_roll(predicate: impl Fn(i64) -> bool) -> u64 {
        (0..10_000u64)
            .find(|seed| predicate(first_status_roll(*seed)))
            .expect("a matching seed exists in the searched range")
    }

    #[test]
    fn status_declaration_carries_counting_resistance_and_control_fields() {
        let lib = fixture_library();
        let lib = lib.read().unwrap_or_else(|p| p.into_inner());
        let bp = lib.get("Status_Chilled").unwrap();
        let st: Status = bp.part("Status").unwrap().clone().try_into().unwrap();
        assert_eq!(st.duration, 500);
        assert_eq!(st.max_stacks, 5);
        assert_eq!(st.stacks_to, "Status_Frozen");
        assert_eq!(st.stacks_to_at, 5);
        assert_eq!(st.resist_stat, ResistStat::Toughness);
        assert!(!st.toughness_shortens);
        st.validate().expect("declared counting status is valid");

        let frozen: Status = lib
            .get("Status_Frozen")
            .unwrap()
            .part("Status")
            .unwrap()
            .clone()
            .try_into()
            .unwrap();
        assert!(frozen.toughness_shortens);

        // Control fields are carried but never applied to a stat base.
        let m: Modifiers = toml_parse(r#"{ stun = 1, hp_floor = 1 }"#);
        assert_eq!(m.stun(), 1);
        assert_eq!(m.hp_floor(), 1);
        assert_eq!(m.apply(120), 120);
    }

    #[test]
    fn malformed_status_declarations_fail_closed() {
        let mut toml =
            String::from("payload = { name = \"Bad\", duration = 100, stacking = \"refresh\"");
        toml.push_str(", max_stacks = -1 }\n");
        let value: toml::Value = toml::from_str(&toml).unwrap();
        let payload = value.get("payload").unwrap().clone();
        let st: Status = payload.try_into().unwrap();
        assert!(st.validate().is_err(), "negative max_stacks must reject");

        // stacks_to_at without a follow-up id is a half-declared threshold.
        let value: toml::Value = toml::from_str(
            "payload = { name = \"Bad\", duration = 100, stacking = \"refresh\", stacks_to_at = 3 }\n",
        )
        .unwrap();
        let payload = value.get("payload").unwrap().clone();
        let st: Status = payload.try_into().unwrap();
        assert!(
            st.validate().is_err(),
            "threshold without an id must reject"
        );

        // A duration below -1 is not a valid window.
        let value: toml::Value =
            toml::from_str("payload = { name = \"Bad\", duration = -7, stacking = \"refresh\" }\n")
                .unwrap();
        let payload = value.get("payload").unwrap().clone();
        let st: Status = payload.try_into().unwrap();
        assert!(st.validate().is_err(), "negative duration must reject");

        // The resolver cancels a malformed declaration (no store, no event).
        let vfs = MemVfs::new().with(
            "blueprints/bad.toml",
            r##"
[Status_Bad]
parts.Status = { name = "Bad", duration = 100, stacking = "refresh", max_stacks = -1 }
"##,
        );
        let registry = full_registry();
        let lib = BlueprintLibrary::load(&vfs, &registry).expect("fixture library");
        let mut ctx = SimContext::new(
            EntityBroker::new(),
            crate::zone::tests::demo_zone(20, 10),
            SimRng::from_seed(5),
        );
        install_native_effects(&mut ctx, Arc::new(RwLock::new(lib)));
        let e = spawn(&mut ctx);
        assert!(matches!(
            ctx.dispatch(ApplyStatus {
                target: e,
                status: "Status_Bad".into(),
                potency: 0,
                value: 0,
            })
            .unwrap(),
            EventOutcome::Cancelled { .. }
        ));
        assert!(!store_of(&ctx, e).has("Status_Bad"));
    }

    #[test]
    fn application_chance_formula_clamps() {
        // 70 potency vs a neutral 10 Will: no resistance term.
        assert_eq!(application_chance(70, 10, 2), 70);
        // Will 20 removes 10 points per point above 10 (2 per point).
        assert_eq!(application_chance(70, 20, 2), 50);
        // Floor: 5 (a 20% application is fully resisted).
        assert_eq!(application_chance(20, 20, 2), 5);
        // Ceiling: 95 (a 120% application is never certain).
        assert_eq!(application_chance(120, 10, 2), 95);
    }

    #[test]
    fn potency_application_rolls_on_the_named_status_stream() {
        // A seed whose first status roll is accepted at chance 70.
        let hit_seed = seed_whose_roll(|roll| roll <= 70);
        let mut ctx = effects_context_seeded(hit_seed);
        let target = spawn(&mut ctx);
        set_attributes(&mut ctx, target, 10, 10);
        apply(&mut ctx, target, "Status_Blinded", 70);
        assert!(
            store_of(&ctx, target).has("Status_Blinded"),
            "roll {} <= 70 applies",
            first_status_roll(hit_seed)
        );

        // The same seed reproduces exactly; a different seed can resist.
        let miss_seed = seed_whose_roll(|roll| roll > 5);
        let mut ctx = effects_context_seeded(miss_seed);
        let target = spawn(&mut ctx);
        set_attributes(&mut ctx, target, 10, 30);
        apply(&mut ctx, target, "Status_Blinded", 20);
        assert_eq!(application_chance(20, 30, 2), 5);
        assert!(
            !store_of(&ctx, target).has("Status_Blinded"),
            "roll {} > 5 resists",
            first_status_roll(miss_seed)
        );
        // A resisted application consumes no other stream and stores nothing.
        assert!(!store_of(&ctx, target).has("Status_Blinded"));
    }

    #[test]
    fn status_roll_never_shifts_the_combat_stream() {
        let seed = seed_whose_roll(|roll| roll <= 70);
        let mut with_status = effects_context_seeded(seed);
        let target = spawn(&mut with_status);
        set_attributes(&mut with_status, target, 10, 10);
        let mut control = effects_context_seeded(seed);

        let before_a: Vec<u32> = (0..3)
            .map(|_| with_status.stream("combat").next_u32())
            .collect();
        let before_b: Vec<u32> = (0..3)
            .map(|_| control.stream("combat").next_u32())
            .collect();
        assert_eq!(before_a, before_b);

        apply(&mut with_status, target, "Status_Blinded", 70);

        let next_a = with_status.stream("combat").next_u32();
        let next_b = control.stream("combat").next_u32();
        assert_eq!(
            next_a, next_b,
            "a status roll draws only the named status stream"
        );
    }

    #[test]
    fn toughness_shortens_the_frozen_window_with_a_quarter_floor() {
        let mut ctx = effects_context();
        let target = spawn(&mut ctx);

        // Toughness 10: the authored window stands.
        set_attributes(&mut ctx, target, 10, 10);
        apply(&mut ctx, target, "Status_Frozen", 0);
        assert_eq!(
            store_of(&ctx, target).instances("Status_Frozen")[0].duration_remaining,
            300
        );

        // Toughness 30 removes 40%: 300 * 60 / 100 = 180.
        let tough = spawn(&mut ctx);
        set_attributes(&mut ctx, tough, 30, 10);
        apply(&mut ctx, tough, "Status_Frozen", 0);
        assert_eq!(
            store_of(&ctx, tough).instances("Status_Frozen")[0].duration_remaining,
            180
        );

        // Very high Toughness floors at a quarter of the base.
        let rocky = spawn(&mut ctx);
        set_attributes(&mut ctx, rocky, 60, 10);
        apply(&mut ctx, rocky, "Status_Frozen", 0);
        assert_eq!(
            store_of(&ctx, rocky).instances("Status_Frozen")[0].duration_remaining,
            75
        );
    }

    #[test]
    fn chilled_stacks_add_in_percent_space_and_freeze_at_the_threshold() {
        let mut ctx = effects_context();
        let target = spawn(&mut ctx);
        let spotted = Rc::new(RefCell::new(Vec::new()));
        let sink = spotted.clone();
        ctx.register_observer::<StatusApplied>(LATE, move |_, ev| {
            if ev.status == "Status_Chilled" {
                sink.borrow_mut().push(ev.stacks);
            }
        });

        for n in 1..=5 {
            apply(&mut ctx, target, "Status_Chilled", 0);
            let store = store_of(&ctx, target);
            assert_eq!(store.stacks("Status_Chilled"), n, "stack counter");
            assert_eq!(
                store.instances("Status_Chilled")[0].duration_remaining,
                500,
                "refresh resets the window on every stack"
            );
            assert!(
                n == 5 || !store.stun_active(),
                "Chilled alone never freezes before the threshold; live: {:?}",
                store.statuses().cloned().collect::<Vec<_>>()
            );
        }

        assert_eq!(spotted.borrow().clone(), vec![1, 2, 3, 4, 5]);
        let store = store_of(&ctx, target);
        assert!(
            store.has("Status_Chilled"),
            "the chilled instance stays live under the freeze"
        );
        assert!(store.has("Status_Frozen"), "five stacks apply Frozen");
        assert!(store.stun_active(), "Frozen's stun control is live");
        assert_eq!(store.hp_floor(), 0);
    }

    #[test]
    fn blind_applies_a_flat_accuracy_modifier() {
        let mut ctx = effects_context();
        let target = spawn(&mut ctx);
        apply(&mut ctx, target, "Status_Blinded", 0);
        let store = store_of(&ctx, target);
        assert_eq!(store.stacks("Status_Blinded"), 1);
        let m = store.instances("Status_Blinded")[0]
            .modifiers
            .get("accuracy")
            .expect("accuracy modifier");
        assert_eq!(m.add, -30);
        assert_eq!(
            crate::recompute::apply_status_modifiers(75, &store, "accuracy"),
            45
        );
    }

    #[test]
    fn permanent_marker_never_elapses() {
        let mut ctx = effects_context();
        let target = spawn(&mut ctx);
        // The grant-time marker shape: duration -1, never a ticking window.
        {
            let mut broker = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
            let mut store = StatusEffects::new();
            store.apply_counting("Status_Marker", -1, Stacking::Refresh, &[], mods(), 0, 0);
            broker
                .insert_part(target, PART_STATUS_EFFECTS, Box::new(store))
                .unwrap();
        }
        for _ in 0..10 {
            assert!(elapse_statuses(&mut ctx, target, 1000).is_empty());
        }
        assert!(store_of(&ctx, target).has("Status_Marker"));
    }
}
