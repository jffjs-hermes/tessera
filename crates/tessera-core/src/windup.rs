//! Telegraphed wind-ups: the pending-action state, the first-class lifecycle
//! events, and the deterministic completion/interrupt seam.
//!
//! # Model
//!
//! An ability blueprint that declares `parts.WindUp = { duration }` is
//! *telegraphed*: using it does not resolve the ability on the use turn.
//! [`crate::effects`]'s `UseAbility` resolver records a [`PendingWindup`]
//! keyed by the actor and dispatches [`WindupStarted`]; the scheduler then
//! owns the timing from that point on.
//!
//! The pending state lives on [`SimContext`] rather than inside
//! [`crate::turns::Scheduler`] because only the content-aware `UseAbility`
//! resolver can read a blueprint's `WindUp` part, while the scheduler owns the
//! clock. Both are `tessera-core`, both are native, and the split keeps the
//! scheduler free of blueprint lookups: the resolver *starts* a wind-up, the
//! scheduler *completes, interrupts or cancels* it. The table is a
//! `BTreeMap<Entity, PendingWindup>`, so iteration (and the save snapshot built
//! from it) is in entity-id order — no hashing, no wall clock, no RNG.
//!
//! # Timing
//!
//! The start turn charges one turn and commits **no** resource. The wind-up
//! completes on the actor's first scheduled turn at or after
//! `started_at + duration`: that turn dispatches [`WindupCompleted`] instead of
//! the actor's chosen action, charges one turn, and the native effect runtime
//! spends the resource and resolves the declarative `Damage`/`Effect` parts.
//! A turn consumed by the skip seam (Staggered) or by death ends the wind-up
//! without completing it ([`WindupInterrupted`] / [`WindupCancelled`]) and
//! commits nothing — nothing was spent at the start, so there is no refund
//! question.
//!
//! # Determinism
//!
//! Every entry is keyed by entity id and compared with plain integers; the
//! deadline is `started_at.saturating_add(duration)` so pathological content
//! cannot overflow. `started_at` is the scheduler-published tick at the start
//! turn ([`SimContext::clock`]), so a replay that repeats the same actions
//! produces the same deadlines and the same event order.

use std::collections::BTreeMap;

use hecs::Entity;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::events::{Event, SimContext};

/// Blueprint part name declaring a telegraph on an ability.
pub const PART_WINDUP: &str = "WindUp";

/// `parts.WindUp` payload: how long the telegraph lasts, in game ticks. A
/// duration of `n` means "complete on the first scheduled turn whose tick is
/// at or after `started_at + n`", not "after n ticks".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindUp {
    pub duration: u64,
}

/// Why a pending wind-up ended without completing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum WindupReason {
    /// The actor's turn was consumed by the stagger skip seam.
    Staggered,
    /// The actor's turn was consumed by a `stun` control status.
    Stunned,
    /// The actor died with the wind-up pending.
    Death,
    /// The actor left combat/turned to flee.
    Flee,
}

impl WindupReason {
    /// The stable, log-friendly name (`WindupCancelled reason=staggered`).
    pub fn as_str(self) -> &'static str {
        match self {
            WindupReason::Staggered => "staggered",
            WindupReason::Stunned => "stunned",
            WindupReason::Death => "death",
            WindupReason::Flee => "flee",
        }
    }
}

impl std::fmt::Display for WindupReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A telegraphed action waiting for its completion turn.
///
/// `ability` and `target` are the declaration made on the start turn; `at` is
/// the aimed cell (unused until the targeting increment, kept in the payload so
/// the save format does not change again). `started_at` is the scheduler tick
/// of the start turn and `duration` the blueprint's `parts.WindUp.duration`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingWindup {
    pub ability: String,
    pub target: Entity,
    pub at: Option<crate::events::Point>,
    pub started_at: u64,
    pub duration: u64,
}

impl PendingWindup {
    /// The tick at or after which the wind-up completes.
    pub fn deadline(&self) -> u64 {
        self.started_at.saturating_add(self.duration)
    }

    /// Whether a turn resolved at `clock` should complete this wind-up.
    pub fn is_due(&self, clock: u64) -> bool {
        clock >= self.deadline()
    }
}

/// The serialized shape of a pending wind-up: `hecs::Entity` has no serde
/// support, so the entity round-trips as its `to_bits` id, exactly like
/// `SaveData::actors`/`player`.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPendingWindup {
    ability: String,
    target: u64,
    #[serde(default)]
    at: Option<(i32, i32)>,
    started_at: u64,
    duration: u64,
}

/// A saved pending wind-up carried an entity id that does not resolve.
#[derive(Debug, Error, PartialEq, Eq)]
#[error("pending wind-up target entity id {0:#x} does not resolve")]
pub struct BadWindupEntity(pub u64);

impl From<PendingWindup> for RawPendingWindup {
    fn from(p: PendingWindup) -> Self {
        Self {
            ability: p.ability,
            target: p.target.to_bits().get(),
            at: p.at.map(|p| (p.x, p.y)),
            started_at: p.started_at,
            duration: p.duration,
        }
    }
}

impl TryFrom<RawPendingWindup> for PendingWindup {
    type Error = BadWindupEntity;

    fn try_from(raw: RawPendingWindup) -> Result<Self, Self::Error> {
        let target = Entity::from_bits(raw.target).ok_or(BadWindupEntity(raw.target))?;
        Ok(Self {
            ability: raw.ability,
            target,
            at: raw.at.map(|(x, y)| crate::events::Point::new(x, y)),
            started_at: raw.started_at,
            duration: raw.duration,
        })
    }
}

impl Serialize for PendingWindup {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        RawPendingWindup::from(self.clone()).serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for PendingWindup {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawPendingWindup::deserialize(deserializer)?;
        PendingWindup::try_from(raw).map_err(serde::de::Error::custom)
    }
}

// ---------------------------------------------------------------------------
// Lifecycle events
// ---------------------------------------------------------------------------

/// The start turn of a telegraphed action: the pending entry is recorded and
/// no resource is committed. Observer-visible (logs, scripts, renderer).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindupStarted {
    pub actor: Entity,
    pub ability: String,
    pub target: Entity,
}

impl Event for WindupStarted {
    const NAME: &'static str = "WindupStarted";

    fn entity(&self) -> Entity {
        self.actor
    }
}

/// The completion turn: the telegraph resolved *instead of* the actor's
/// chosen action. The native effect runtime spends the resource and resolves
/// the declarative parts on this event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindupCompleted {
    pub actor: Entity,
    pub ability: String,
    pub target: Entity,
}

impl Event for WindupCompleted {
    const NAME: &'static str = "WindupCompleted";

    fn entity(&self) -> Entity {
        self.actor
    }
}

/// The actor's scheduled turn was consumed (stagger/stun) while a wind-up was
/// pending: the telegraph is dropped, nothing is spent, and the consumed turn
/// is the actor's wasted action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindupInterrupted {
    pub actor: Entity,
    pub ability: String,
    pub reason: WindupReason,
}

impl Event for WindupInterrupted {
    const NAME: &'static str = "WindupInterrupted";

    fn entity(&self) -> Entity {
        self.actor
    }
}

/// The pending wind-up was cancelled outright (the actor died, fled, or the
/// ability can no longer be resolved): nothing is spent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindupCancelled {
    pub actor: Entity,
    pub ability: String,
    pub reason: WindupReason,
}

impl Event for WindupCancelled {
    const NAME: &'static str = "WindupCancelled";

    fn entity(&self) -> Entity {
        self.actor
    }
}

// ---------------------------------------------------------------------------
// The pending table on the simulation context
// ---------------------------------------------------------------------------

impl SimContext {
    /// The tick the scheduler published for the turn currently resolving. The
    /// wind-up resolver stamps `started_at` from it; handlers that run outside
    /// a turn see the last published tick.
    pub fn clock(&self) -> u64 {
        self.clock
    }

    /// Publish the scheduler's tick for the turn about to resolve.
    pub fn set_clock(&mut self, clock: u64) {
        self.clock = clock;
    }

    /// The pending wind-up of `actor`, if any.
    pub fn pending_windup(&self, actor: Entity) -> Option<&PendingWindup> {
        self.pending_windups.get(&actor)
    }

    /// The whole pending table, in entity-id order.
    pub fn pending_windups(&self) -> &BTreeMap<Entity, PendingWindup> {
        &self.pending_windups
    }

    /// Record a pending wind-up. Returns `false` (and keeps the existing
    /// entry) when the actor already has one: an actor can never hold two
    /// telegraphs, which is the no-duplicate-pending rule.
    pub fn start_windup(&mut self, actor: Entity, pending: PendingWindup) -> bool {
        if self.pending_windups.contains_key(&actor) {
            return false;
        }
        self.pending_windups.insert(actor, pending);
        true
    }

    /// Remove and return the actor's pending wind-up (completion/interrupt
    /// path).
    pub fn take_pending_windup(&mut self, actor: Entity) -> Option<PendingWindup> {
        self.pending_windups.remove(&actor)
    }

    /// Restore pending wind-ups from a save. Fails closed on an entity id that
    /// no longer resolves; entries are inserted in the given order.
    pub fn restore_pending_windups(
        &mut self,
        pending: Vec<(u64, PendingWindup)>,
    ) -> Result<(), BadWindupEntity> {
        for (bits, p) in pending {
            let actor = Entity::from_bits(bits).ok_or(BadWindupEntity(bits))?;
            self.pending_windups.insert(actor, p);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::Point;

    #[test]
    fn deadline_is_started_at_plus_duration() {
        let p = PendingWindup {
            ability: "Ability_TestSlam".into(),
            target: Entity::from_bits(1 << 32).expect("entity"),
            at: None,
            started_at: 100,
            duration: 100,
        };
        assert_eq!(p.deadline(), 200);
        assert!(!p.is_due(199));
        assert!(p.is_due(200));
        assert!(p.is_due(201));
    }

    #[test]
    fn deadline_saturates_instead_of_overflowing() {
        let p = PendingWindup {
            ability: "A".into(),
            target: Entity::from_bits(1 << 32).expect("entity"),
            at: None,
            started_at: u64::MAX - 5,
            duration: 100,
        };
        assert_eq!(p.deadline(), u64::MAX);
    }

    #[test]
    fn windup_part_rejects_unknown_fields_and_requires_duration() {
        let ok: WindUp = toml::from_str("duration = 100").expect("parses");
        assert_eq!(ok.duration, 100);
        assert!(toml::from_str::<WindUp>("duration = 100\ntyop = 1").is_err());
        assert!(toml::from_str::<WindUp>("").is_err());
    }

    #[test]
    fn pending_windup_round_trips_through_serde_with_entity_bits() {
        let actor = Entity::from_bits(7 << 32).expect("entity");
        let target = Entity::from_bits(9 << 32).expect("entity");
        let p = PendingWindup {
            ability: "Ability_TestSlam".into(),
            target,
            at: Some(Point::new(4, 6)),
            started_at: 300,
            duration: 100,
        };
        let text = toml::Value::try_from(&p).expect("serialize");
        let back: PendingWindup = text.try_into().expect("deserialize");
        assert_eq!(back, p);
        // An unresolvable saved entity id fails closed.
        let bad = toml::from_str::<PendingWindup>(
            "ability = \"A\"\ntarget = 0\nstarted_at = 0\nduration = 100",
        );
        assert!(bad.is_err(), "entity id 0 cannot resolve");
        let _ = actor;
    }

    #[test]
    fn no_duplicate_pending_windup() {
        use crate::ecs::EntityBroker;
        use crate::events::SimContext;
        use crate::rng::SimRng;
        let mut broker = EntityBroker::new();
        let actor = broker.spawn();
        let target = broker.spawn();
        let mut ctx = SimContext::new(
            broker,
            crate::zone::tests::demo_zone(10, 10),
            SimRng::from_seed(1),
        );
        let mk = || PendingWindup {
            ability: "A".into(),
            target,
            at: None,
            started_at: 0,
            duration: 100,
        };
        assert!(ctx.start_windup(actor, mk()));
        assert!(!ctx.start_windup(actor, mk()), "second start is rejected");
        assert_eq!(ctx.pending_windups().len(), 1);
        assert!(ctx.take_pending_windup(actor).is_some());
        assert!(ctx.pending_windups().is_empty());
    }
}
