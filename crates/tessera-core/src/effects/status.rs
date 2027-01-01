use std::collections::BTreeMap;

use hecs::Entity;
use serde::{Deserialize, Serialize};

use crate::blueprints::BlueprintLibrary;
use crate::ecs::PartTypeId;
use crate::events::{Healed, SimContext, StatusExpired};
use crate::kinds::{ResistStat, Stacking, Status};
use crate::stats::{Attributes, PART_ATTRIBUTES};

use super::modifiers::Modifiers;
use super::types::{
    Abilities, Derived, INDEPENDENT_CAP, MarkBonus, PART_ABILITIES, PART_DERIVED, PART_MARK_BONUS,
    PART_STATUS_EFFECTS, STATUS_CHANCE_MAX, STATUS_CHANCE_MIN, STATUS_PER_PT_DEFAULT,
    STATUS_PER_PT_KEY, TOUGHNESS_SHORTEN_PER_PT, parse_part,
};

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
    /// The heal-over-time interval snapshotted at application time (`0` = the
    /// instance does not tick). Like the duration and tags, the interval is
    /// frozen with the instance, so a hot reload never rewrites a live cadence.
    #[serde(default)]
    pub tick: i64,
}

fn one_stack() -> i64 {
    1
}

/// The tag that marks a status instance as an absorb-pool ward: incoming
/// damage consumes the instance's `value` pool before HP is reduced, and the
/// pool's exhaustion removes the instance.
pub const WARD_TAG: &str = "ward";

/// What one [`StatusEffects::absorb_ward`] call did: the pool's status id,
/// the amount absorbed, the remaining pool, and whether the arm ran dry (the
/// instance was removed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WardAbsorb {
    pub status: String,
    pub absorbed: i64,
    pub remaining: i64,
    pub exhausted: bool,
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
        self.apply_counting(status, duration, stacking, tags, modifiers, 0, 0, 0)
            .0
    }

    /// The full application, with the counting cap, the pool payload and the
    /// heal-over-time tick interval (`tick = 0` for a status that does not
    /// tick).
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
        tick: i64,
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
                    // A recast resets the pool payload too, so a refreshed
                    // absorb pool starts at the newly supplied value and a
                    // re-applied mark names its new owner. The tick interval
                    // follows the recast declaration for the same reason.
                    first.value = value;
                    first.tick = tick;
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
            stacks: 1,
            value,
            tags: tags.to_vec(),
            modifiers,
            tick,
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

    /// Consume up to `amount` from the first live ward-tagged instance, in
    /// deterministic order (status id sorted, then application order). The
    /// instance's `value` is its absorb pool: the pool pays `min(pool, amount)`,
    /// its `value` drops by that absorbed amount, and a pool reaching zero is
    /// removed from the store (its status id is returned with `exhausted`).
    /// `None` when nothing absorbs (no live ward, a zero pool, or a
    /// non-positive amount).
    pub fn absorb_ward(&mut self, amount: i64) -> Option<WardAbsorb> {
        if amount <= 0 {
            return None;
        }
        let mut found: Option<(String, usize)> = None;
        for (status, instances) in &self.applied {
            if let Some(index) = instances
                .iter()
                .position(|i| i.tags.iter().any(|t| t == WARD_TAG) && i.value > 0)
            {
                found = Some((status.clone(), index));
                break;
            }
        }
        let (status, index) = found?;
        let instances = self.applied.get_mut(&status)?;
        let absorbed = instances[index].value.min(amount);
        instances[index].value -= absorbed;
        let remaining = instances[index].value;
        let exhausted = remaining <= 0;
        if exhausted {
            instances.remove(index);
        }
        if instances.is_empty() {
            self.applied.remove(&status);
        }
        Some(WardAbsorb {
            status,
            absorbed,
            remaining,
            exhausted,
        })
    }

    /// The heals the live ticking instances owe for the game-time window
    /// `(from, to]`, in deterministic order (status id sorted, then
    /// application order): one `(status id, heal percent, tick count)` entry
    /// per instance that has both a positive interval and a positive heal
    /// percent. Instances with no payload heal nothing and are skipped, so a
    /// non-healing status never consumes a boundary.
    pub fn heal_ticks(&self, from: u64, to: u64) -> Vec<(String, i64, u64)> {
        let mut out = Vec::new();
        for (status, instances) in &self.applied {
            for inst in instances {
                let percent = inst.modifiers.heal_percent();
                if percent <= 0 {
                    continue;
                }
                let ticks = tick_boundaries(from, to, inst.tick);
                if ticks == 0 {
                    continue;
                }
                out.push((status.clone(), percent, ticks));
            }
        }
        out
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

    /// The flat damage every live instance contributes to its owner's blows
    /// (deterministic sum over instances).
    pub fn live_damage_flat(&self) -> i64 {
        self.applied
            .values()
            .flat_map(|v| v.iter())
            .map(|i| i.modifiers.damage_flat())
            .sum()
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

/// The application chance: `potency − per_pt × (resist − 10)`, clamped to
/// [`STATUS_CHANCE_MIN`, `STATUS_CHANCE_MAX`]. A d100 roll of this value or
/// under applies the status.
pub fn application_chance(potency: i64, resist: i64, per_pt: i64) -> i64 {
    (potency - per_pt * (resist - 10)).clamp(STATUS_CHANCE_MIN, STATUS_CHANCE_MAX)
}

/// The target's value in the status's resist attribute; entities without
/// `Attributes` resist as the neutral 10.
pub(super) fn resist_value(ctx: &SimContext, target: Entity, stat: ResistStat) -> i64 {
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
pub(super) fn effective_duration(ctx: &SimContext, target: Entity, decl: &Status) -> i64 {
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
pub(super) fn crit_percent(library: &BlueprintLibrary) -> i64 {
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
pub(super) fn resist_per_pt(library: &BlueprintLibrary) -> i64 {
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

/// The number of `tick`-sized boundaries a game-time window `(from, to]`
/// crosses: the heal-over-time cadence lands on absolute multiples of the
/// interval, so a tick is clock-driven and never a frame delta. A window that
/// ends exactly on a boundary includes it; one that starts on a boundary does
/// not (each boundary heals once).
pub fn tick_boundaries(from: u64, to: u64, tick: i64) -> u64 {
    if tick <= 0 || to <= from {
        return 0;
    }
    let unit = u64::try_from(tick).unwrap_or(u64::MAX).max(1);
    to / unit - from / unit
}

/// The heal one tick restores out of `max_hp` at `percent` of the maximum:
/// integer math, and never zero for a positive percent on a positive pool (a
/// live tick always restores at least one point when there is room).
pub fn tick_heal_amount(max_hp: i64, percent: i64) -> i64 {
    if max_hp <= 0 || percent <= 0 {
        return 0;
    }
    (max_hp.saturating_mul(percent) / 100).max(1)
}

/// Fire the heal-over-time ticks owed for the game-time window `(from, to]`.
///
/// Every live ticking status instance heals its owner once per interval
/// boundary crossed, in deterministic order (entities by id, then status id
/// sorted and application order). The heal is the declared percent of the
/// owner's cached maximum HP (at least one point), requested as a [`Healed`]
/// event so the native heal applicator stays the single clamp point. An entity
/// with no cached maximum HP is skipped (fail closed: nothing is guessed); no
/// RNG is consumed, so a tick can never shift a combat draw.
///
/// Returns the number of heal requests dispatched.
pub fn tick_regeneration(ctx: &mut SimContext, from: u64, to: u64) -> usize {
    if to <= from {
        return 0;
    }
    let entities = {
        let broker = ctx.broker.read().unwrap_or_else(|p| p.into_inner());
        broker.entities_with_part(PART_STATUS_EFFECTS)
    };
    let mut fired = 0;
    for entity in entities {
        let owed = {
            let broker = ctx.broker.read().unwrap_or_else(|p| p.into_inner());
            broker
                .typed_part::<StatusEffects>(entity, &PartTypeId::new(PART_STATUS_EFFECTS))
                .map(|store| store.heal_ticks(from, to))
                .unwrap_or_default()
        };
        if owed.is_empty() {
            continue;
        }
        let Some(cap) = max_hp(ctx, entity) else {
            continue;
        };
        for (_status, percent, ticks) in owed {
            let per = tick_heal_amount(i64::from(cap), percent);
            if per <= 0 {
                continue;
            }
            let amount = i32::try_from(per).unwrap_or(i32::MAX);
            for _ in 0..ticks {
                if ctx
                    .dispatch(Healed {
                        target: entity,
                        amount,
                    })
                    .is_ok()
                {
                    fired += 1;
                }
            }
        }
    }
    fired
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

/// The cached `Derived.max_hp` for `entity`, when the rules script has written
/// the cache. `None` means no maximum HP is declared for the entity (the heal
/// applicator fails closed on it: nothing is applied).
pub fn max_hp(ctx: &SimContext, entity: Entity) -> Option<i32> {
    let broker = ctx.broker.read().unwrap_or_else(|p| p.into_inner());
    let derived = broker.typed_part::<Derived>(entity, &PartTypeId::new(PART_DERIVED))?;
    let value = *derived.values.get("max_hp")?;
    Some(i32::try_from(value).unwrap_or(i32::MAX))
}

/// The HP a damage hit leaves behind, with the live `hp_floor` applied.
///
/// The damage result is first clamped at zero (a hit can never drive HP
/// negative), then raised to `floor` — the clamp the floor status wants, and
/// the reason a lethal hit cannot kill while the floor is live. Two guards keep
/// the floor from doing anything but holding an actor up:
///
/// - a target already at zero HP stays at zero, so the floor never revives a
///   dead actor;
/// - the floor is capped at the pre-damage HP, so a floor authored above the
///   actor's current HP cannot turn incoming damage into healing.
pub fn hp_after_damage(hp: i32, amount: i32, floor: i64) -> i32 {
    if hp <= 0 {
        return hp.max(0);
    }
    let after = hp.saturating_sub(amount).max(0);
    let floor = floor.clamp(0, i64::from(hp)) as i32;
    after.max(floor)
}

/// The applied portion of a heal: `amount` clamped to the room between `hp`
/// and `max_hp`, never negative and never applied to a target at or below zero
/// HP (healing never revives — a dead actor stays dead). A `max_hp` below the
/// current `hp` leaves no room, so a heal never lowers HP. The caller adds the
/// returned amount to `hp`; the discarded overflow is dropped, never banked.
pub fn heal_applied(hp: i32, amount: i32, max_hp: i32) -> i32 {
    if hp <= 0 || amount <= 0 {
        return 0;
    }
    let ceiling = i64::from(max_hp).max(i64::from(hp));
    let room = ceiling - i64::from(hp);
    i32::try_from(i64::from(amount).min(room.max(0))).unwrap_or(i32::MAX)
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

/// The flat damage the live status instances add to `entity`'s blows: the sum
/// of every instance's `damage_flat` control value, in deterministic order.
/// Content declares it on the status (a temporary weapon buff); the native
/// damage chain reads it beside the authored bonus, so no engine constant is
/// involved.
pub fn live_damage_flat(ctx: &SimContext, entity: Entity) -> i64 {
    let broker = ctx.broker.read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<StatusEffects>(entity, &PartTypeId::new(PART_STATUS_EFFECTS))
        .map(|store| store.live_damage_flat())
        .unwrap_or(0)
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
