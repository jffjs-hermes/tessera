//! The read path: one owned [`UiSnapshot`] per redraw, built under the broker
//! **read** lock and copied out before any cell composition.
//!
//! This mirrors the inspector's contract exactly — take the read lock, copy the
//! native values the panels show, drop the lock, then draw from the owned
//! snapshot. The builder dispatches nothing and writes nothing: the ability
//! charge readout applies the same integer accrual formula the native spend
//! path uses as plain arithmetic on a copy, so a redraw can never advance a
//! pool, a clock or a stream.

use std::sync::RwLockReadGuard;

use hecs::Entity;
use tessera_core::abilities::{AbilityResources, PART_ABILITY_RESOURCES, ResourceState};
use tessera_core::blueprints::BlueprintLibrary;
use tessera_core::ecs::{EntityBroker, PartTypeId};
use tessera_core::effects::{
    Abilities, Derived, PART_ABILITIES, PART_ABILITY, PART_DERIVED, PART_STATUS_EFFECTS,
    StatusEffects,
};
use tessera_core::events::{Health, PART_HEALTH, PART_POSITION, Position};
use tessera_core::kinds::{Ability, AbilityKind, AbilityTarget};
use tessera_core::stats::{DerivedStat, Level, PART_LEVEL};
use tessera_core::world::World;

use crate::sim::Sim;

/// How many raw log lines the snapshot carries; the shell wraps what it needs.
pub const LOG_TAIL: usize = 32;

/// The player's projected state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlayerView {
    pub hp: i64,
    pub max_hp: i64,
    pub level: i64,
    pub x: i32,
    pub y: i32,
    /// The six computed derived stats, in their canonical order.
    pub derived: Vec<(&'static str, i64)>,
}

impl PlayerView {
    /// One derived value by its canonical name (`0` when the cache lacks it).
    pub fn derived(&self, key: &str) -> i64 {
        self.derived
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| *v)
            .unwrap_or(0)
    }
}

/// One live status instance group: id, stack count, remaining game time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusChip {
    pub id: String,
    pub stacks: i64,
    pub remaining: i64,
}

/// One selectable ability-bar entry: an ability whose declaration is active,
/// in the owner's declared grant order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AbilitySlot {
    /// Bar position, contiguous from zero: the digit that selects this slot is
    /// `slot + 1`. Only active declarations reach the bar, so this is the one
    /// order the shell draws and the input layer reads.
    pub slot: usize,
    /// Position in the granted ability list, which the native use resolves.
    /// It differs from [`Self::slot`] once a passive or reactive declaration
    /// sits earlier in the grant list.
    pub index: usize,
    /// Ability blueprint id.
    pub id: String,
    /// Display name from the ability declaration.
    pub name: String,
    /// Targeting mode: `user`, `adjacent`, `line <n>` or `area <n>`.
    pub mode: String,
    /// The same mode as the native declaration, for the input layer (which
    /// needs the mode, not its label, to open a targeting cursor).
    pub target: AbilityTarget,
    /// Resource readout: `3/3 ch`, `cd 12`, or `-` when no pool exists.
    pub state: String,
    /// Whether a use is legal right now (a charge available, no live cooldown).
    pub ready: bool,
}

/// One selectable bar entry as the input layer sees it: the granted-list index
/// the native use resolves and the declared targeting mode. Built from the
/// same filtered slot list the shell draws, so digits, cursor and drawing can
/// never disagree about which ability a slot names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BarEntry {
    /// Position in the granted ability list.
    pub index: u16,
    /// The ability's declared targeting mode.
    pub target: AbilityTarget,
}

/// A pending telegraphed action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindupView {
    pub ability: String,
    /// Game time left before the completion turn (`0` = due).
    pub remaining: i64,
}

/// Everything the shell draws, owned and detached from the broker.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UiSnapshot {
    pub player: PlayerView,
    pub statuses: Vec<StatusChip>,
    pub abilities: Vec<AbilitySlot>,
    /// The tail of the simulation log, oldest first.
    pub log_tail: Vec<String>,
    /// The scheduler's game-time clock.
    pub clock: u64,
    /// The player-turn clock (one tick per submitted action).
    pub player_turns: u64,
    pub windup: Option<WindupView>,
}

impl UiSnapshot {
    /// The selectable bar entries, in slot order: exactly the slots the shell
    /// draws, each carrying its granted-list index for the native use.
    pub fn bar(&self) -> Vec<BarEntry> {
        self.abilities
            .iter()
            .map(|slot| BarEntry {
                index: slot.index as u16,
                target: slot.target,
            })
            .collect()
    }
}

/// Build a redraw snapshot: lock the broker for reading, copy, unlock — the
/// library is read for ability names only after the broker lock is gone, so a
/// redraw never holds two content locks at once.
pub fn build(sim: &Sim, world: &World) -> UiSnapshot {
    let player = sim.player_entity();
    let now = sim.ticks() as i64;
    let (player_view, statuses, granted, resources) = {
        let guard = sim.broker().read().unwrap_or_else(|p| p.into_inner());
        read_player(&guard, player)
    };
    let abilities = ability_slots(world, &granted, resources.as_ref(), now);

    let log = sim.log();
    let start = log.len().saturating_sub(LOG_TAIL);
    UiSnapshot {
        player: player_view,
        statuses,
        abilities,
        log_tail: log[start..].to_vec(),
        clock: sim.ticks(),
        player_turns: sim.player_turns_public(),
        windup: sim
            .windup_readout()
            .map(|(ability, started_at, duration)| WindupView {
                ability,
                remaining: (started_at + duration) as i64 - now,
            }),
    }
}

/// Project one entity's readable state under the broker read lock. Pure: reads
/// parts, writes nothing, and touches no other lock.
fn read_player(
    b: &RwLockReadGuard<'_, EntityBroker>,
    player: Entity,
) -> (
    PlayerView,
    Vec<StatusChip>,
    Vec<String>,
    Option<AbilityResources>,
) {
    let hp = b
        .typed_part::<Health>(player, &PartTypeId::new(PART_HEALTH))
        .map(|h| h.hp as i64)
        .unwrap_or(0);
    let derived = b.typed_part::<Derived>(player, &PartTypeId::new(PART_DERIVED));
    let view = PlayerView {
        hp,
        max_hp: derived
            .map(|d| d.values.get(DerivedStat::MaxHp.as_str()).copied())
            .unwrap_or(None)
            .unwrap_or(hp),
        level: b
            .typed_part::<Level>(player, &PartTypeId::new(PART_LEVEL))
            .map(|l| l.level)
            .unwrap_or(1),
        x: b.typed_part::<Position>(player, &PartTypeId::new(PART_POSITION))
            .map(|p| p.x)
            .unwrap_or(0),
        y: b.typed_part::<Position>(player, &PartTypeId::new(PART_POSITION))
            .map(|p| p.y)
            .unwrap_or(0),
        derived: DerivedStat::COMPUTED
            .iter()
            .map(|s| {
                (
                    s.as_str(),
                    derived
                        .and_then(|d| d.values.get(s.as_str()).copied())
                        .unwrap_or(0),
                )
            })
            .collect(),
    };
    let statuses = b
        .typed_part::<StatusEffects>(player, &PartTypeId::new(PART_STATUS_EFFECTS))
        .map(|s| {
            s.statuses()
                .filter(|id| !s.instances(id).is_empty())
                .map(|id| StatusChip {
                    id: id.clone(),
                    stacks: s.stacks(id),
                    remaining: s
                        .instances(id)
                        .first()
                        .map(|i| i.duration_remaining)
                        .unwrap_or(0),
                })
                .collect()
        })
        .unwrap_or_default();

    let resources = b
        .typed_part::<AbilityResources>(player, &PartTypeId::new(PART_ABILITY_RESOURCES))
        .cloned();
    let granted = b
        .typed_part::<Abilities>(player, &PartTypeId::new(PART_ABILITIES))
        .map(|a| a.list.clone())
        .unwrap_or_default();
    (view, statuses, granted, resources)
}

/// Project the granted ability list into bar slots, keeping only the
/// declarations whose semantic kind is active. Passive and reactive
/// declarations (and any id whose declaration cannot be resolved) never take a
/// selectable slot, so a bar digit can only ever name an activatable ability.
/// The remaining slots are contiguous from zero and stay in declared order.
fn ability_slots(
    world: &World,
    granted: &[String],
    resources: Option<&AbilityResources>,
    now: i64,
) -> Vec<AbilitySlot> {
    let library = world.library().read().unwrap_or_else(|p| p.into_inner());
    let mut slots: Vec<AbilitySlot> = Vec::new();
    for (index, id) in granted.iter().enumerate() {
        let (name, kind, target) = declaration(&library, id);
        // Fail closed: only a declaration that plainly says active is
        // activatable from the bar.
        if kind != Some(AbilityKind::Active) {
            continue;
        }
        let (state, ready) = match resources.and_then(|r| r.state(id)) {
            Some(pool) => {
                let charges = projected_charges(pool, now);
                let cooldown_left = (pool.cd_until - now).max(0);
                let ready = (pool.max <= 0 || charges > 0) && cooldown_left == 0;
                let state = if cooldown_left > 0 {
                    format!("cd {cooldown_left}")
                } else if pool.max > 0 {
                    format!("{charges}/{} ch", pool.max)
                } else {
                    "ready".to_string()
                };
                (state, ready)
            }
            None => ("-".to_string(), false),
        };
        slots.push(AbilitySlot {
            slot: slots.len(),
            index,
            id: id.clone(),
            name,
            mode: mode_label(&target),
            target,
            state,
            ready,
        });
    }
    slots
}

/// The pool size a readout shows at `now`: the same integer accrual the native
/// spend path applies, reproduced on a copy so the read never mutates the pool.
fn projected_charges(pool: &ResourceState, now: i64) -> i64 {
    if pool.recharge <= 0 || pool.max <= 0 || pool.charges >= pool.max {
        return pool.charges;
    }
    let steps = (now - pool.acc_epoch) / pool.recharge;
    (pool.charges + steps.max(0)).min(pool.max)
}

/// An ability's display name, semantic kind and targeting mode from its
/// declaration. An unresolvable id or payload fails closed with `kind: None`,
/// so it never reaches the bar.
fn declaration(
    library: &BlueprintLibrary,
    id: &str,
) -> (String, Option<AbilityKind>, AbilityTarget) {
    let Some(blueprint) = library.get(id) else {
        return (id.to_string(), None, AbilityTarget::User);
    };
    let Some(config) = blueprint.part(PART_ABILITY) else {
        return (id.to_string(), None, AbilityTarget::User);
    };
    match config.clone().try_into::<Ability>() {
        Ok(ability) => (ability.name, Some(ability.kind), ability.target),
        Err(_) => (id.to_string(), None, AbilityTarget::User),
    }
}

fn mode_label(target: &AbilityTarget) -> String {
    match target {
        AbilityTarget::User => "user".to_string(),
        AbilityTarget::Adjacent => "adjacent".to_string(),
        AbilityTarget::Line { range } => format!("line {range}"),
        AbilityTarget::Area { radius } => format!("area {radius}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projected_charges_follow_the_accrual_formula_without_writing() {
        let mut pool = ResourceState::at_grant(3, 10, 1);
        pool.charges = 0;
        pool.acc_epoch = 100;
        // No whole step elapsed yet.
        assert_eq!(projected_charges(&pool, 109), 0);
        // Two whole steps.
        assert_eq!(projected_charges(&pool, 120), 2);
        // Capped at the pool size.
        assert_eq!(projected_charges(&pool, 10_000), 3);
        // Full pools read their stored value and the copy is untouched.
        pool.charges = 3;
        assert_eq!(projected_charges(&pool, 500), 3);
        assert_eq!(pool.charges, 3);
        assert_eq!(pool.acc_epoch, 100);
    }

    #[test]
    fn a_pool_with_no_recharge_reads_its_stored_charges() {
        let mut pool = ResourceState::at_grant(2, 0, 1);
        pool.charges = 1;
        assert_eq!(projected_charges(&pool, 1_000), 1);
    }

    #[test]
    fn mode_labels_name_the_targeting_mode() {
        assert_eq!(mode_label(&AbilityTarget::User), "user");
        assert_eq!(mode_label(&AbilityTarget::Adjacent), "adjacent");
        assert_eq!(mode_label(&AbilityTarget::Line { range: 7 }), "line 7");
        assert_eq!(mode_label(&AbilityTarget::Area { radius: 1 }), "area 1");
    }

    #[test]
    fn a_missing_ability_blueprint_falls_back_to_its_id_and_no_kind() {
        let library = BlueprintLibrary::new();
        assert_eq!(
            declaration(&library, "Ability_Missing"),
            ("Ability_Missing".to_string(), None, AbilityTarget::User),
            "an unresolved declaration never counts as activatable"
        );
    }
}
