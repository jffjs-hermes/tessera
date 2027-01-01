use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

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
/// The reserved control key: a live `heal_percent >= 1` is the percent of the
/// owner's maximum HP a status tick restores (the heal-over-time magnitude).
/// Spelled out rather than `<stat>_pct`: that suffix is the modifier
/// percent-of-value shorthand, so a control key must not use it.
pub const CONTROL_HEAL_PCT: &str = "heal_percent";
/// The reserved control key: a live `damage_flat` adds to the owner's melee
/// damage on the native flat-bonus seam (a temporary buff, not a stat).
pub const CONTROL_DAMAGE_FLAT: &str = "damage_flat";

/// The reserved control keys: carried and surfaced separately, never applied
/// to a stat base.
const CONTROL_KEYS: [&str; 5] = [
    CONTROL_SKIP_TURNS,
    CONTROL_STUN,
    CONTROL_HP_FLOOR,
    CONTROL_HEAL_PCT,
    CONTROL_DAMAGE_FLAT,
];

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

    /// The heal-over-time control value: the percent of maximum HP a status
    /// tick restores (`0` = not a healing tick).
    pub fn heal_percent(&self) -> i64 {
        self.stats.get(CONTROL_HEAL_PCT).map_or(0, |m| m.add)
    }

    /// The flat-damage control value a live instance adds to the owner's melee
    /// blows (`0` = none).
    pub fn damage_flat(&self) -> i64 {
        self.stats.get(CONTROL_DAMAGE_FLAT).map_or(0, |m| m.add)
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
