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
use tessera_core::kinds::{Ability, AbilityKind, AbilityTarget, Status};
use tessera_core::stats::{DerivedStat, Level, PART_LEVEL};
use tessera_core::turns::TURN_THRESHOLD;
use tessera_core::world::World;

use crate::player_log::{MessageKind, PlayerMessage};
use crate::sim::Sim;

/// How many player-channel entries the snapshot carries; the shell wraps what
/// it needs.
pub const LOG_TAIL: usize = 32;

/// One row-entry of the player-facing message log: the message's own category
/// plus the sentence a player reads.
///
/// The entry is typed, not a scraped string. It comes from
/// [`crate::player_log::PlayerMessage`], which the simulation's projection
/// appends beside — never inside — the raw diagnostic log, so the gameplay
/// column can change without moving a replay line. The raw `EVENT`/`CMD`/
/// `SCRIPT` lines stay on [`crate::sim::Sim::log`] for the dev console, the
/// headless transcript and the golden files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogEntry {
    /// What the message is about (combat, ability, system, ...).
    pub kind: MessageKind,
    /// The rendered sentence, exactly as the player channel wrote it.
    pub text: String,
}

impl LogEntry {
    /// An entry with an explicit category.
    pub fn new(kind: MessageKind, text: impl Into<String>) -> Self {
        Self {
            kind,
            text: text.into(),
        }
    }
}

impl From<&crate::player_log::PlayerMessage> for LogEntry {
    fn from(message: &crate::player_log::PlayerMessage) -> Self {
        Self::new(message.kind, message.text.clone())
    }
}

/// The player's projected state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlayerView {
    pub hp: i64,
    pub max_hp: i64,
    pub level: i64,
    pub x: i32,
    pub y: i32,
    /// The absorb pool left on the player's live ward status (`0` when no ward
    /// is up). Read-only: the damage applicator is the only writer.
    pub ward: i64,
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

/// One live status instance group: id, display name, stack count, remaining
/// game time and any pool-style payload the chip shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusChip {
    /// The status blueprint id (`Status_Blinded`).
    pub id: String,
    /// The display name content declares (`Blinded`).
    pub name: String,
    pub stacks: i64,
    pub remaining: i64,
    /// The instance's pool payload: the absorb pool left on a ward, else `0`.
    pub value: i64,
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
    /// Player-facing resource readout: `3/3 ch` for a charge pool, `ready` for
    /// an unlimited ability, `available again in N player turns` while a
    /// cooldown is live, or `-` when no pool exists. Never a raw game-time
    /// value: the scheduler's clock is an implementation detail.
    pub state: String,
    /// Nominal player turns the live cooldown still covers, rounded up (`0`
    /// when the ability is available). The slot itself is only ~14 cells wide,
    /// so the shell draws this as a short form and the full [`Self::state`]
    /// phrase on the panel's detail row.
    pub cooldown_turns: i64,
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
    /// The tail of the **player** message channel, oldest first.
    ///
    /// Never the raw diagnostic log: routine movement/wait/recompute chatter and
    /// off-screen events are not in the channel at all, because the simulation's
    /// projection never writes a message for them. The shell wraps these
    /// entries; the raw `EVENT`/`CMD`/`SCRIPT` lines stay on
    /// [`crate::sim::Sim::log`] for the dev console, headless transcripts and
    /// replay goldens.
    pub log_tail: Vec<LogEntry>,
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
    // Status chip labels come from content, read after the broker lock is
    // released so a redraw never holds two content locks at once.
    let statuses = with_status_names(world, statuses);
    let abilities = ability_slots(
        world,
        &granted,
        resources.as_ref(),
        now,
        player_view.derived("speed"),
    );

    UiSnapshot {
        player: player_view,
        statuses,
        abilities,
        log_tail: player_log_tail(sim.player_messages()),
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

/// The player-facing tail the gameplay column draws: the newest [`LOG_TAIL`]
/// messages of the projection, oldest first, with blank sentences dropped.
///
/// This reads the player channel only — never [`crate::sim::Sim::log`] — and
/// applies no text filtering: a message is absent because the projection never
/// wrote it (an off-screen event, a routine move), not because the UI matched a
/// string prefix. A blank sentence is a rendering decision, so the consumer
/// drops it here rather than letting it take a row.
fn player_log_tail(messages: &[PlayerMessage]) -> Vec<LogEntry> {
    let start = messages.len().saturating_sub(LOG_TAIL);
    messages[start..]
        .iter()
        .filter(|message| !message.is_text_blank())
        .map(|message| LogEntry::new(message.kind, message.text.clone()))
        .collect()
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
    let store = b
        .typed_part::<StatusEffects>(player, &PartTypeId::new(PART_STATUS_EFFECTS))
        .cloned()
        .unwrap_or_default();
    let view = PlayerView {
        hp,
        max_hp: derived
            .map(|d| d.values.get(DerivedStat::MaxHp.as_str()).copied())
            .unwrap_or(None)
            .unwrap_or(hp),
        ward: store.value(WARD_STATUS),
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
    let statuses = store
        .statuses()
        .filter(|id| !store.instances(id).is_empty())
        .map(|id| StatusChip {
            id: id.clone(),
            name: String::new(),
            stacks: store.stacks(id),
            remaining: store
                .instances(id)
                .first()
                .map(|i| i.duration_remaining)
                .unwrap_or(0),
            value: store.value(id),
        })
        .collect();

    let resources = b
        .typed_part::<AbilityResources>(player, &PartTypeId::new(PART_ABILITY_RESOURCES))
        .cloned();
    let granted = b
        .typed_part::<Abilities>(player, &PartTypeId::new(PART_ABILITIES))
        .map(|a| a.list.clone())
        .unwrap_or_default();
    (view, statuses, granted, resources)
}

/// The status id whose pool payload is the absorb pool the HUD reads.
const WARD_STATUS: &str = "Status_Warded";

/// Copy the declared display name onto every chip. An id content does not
/// resolve keeps the id itself, so a chip never draws blank.
fn with_status_names(world: &World, mut chips: Vec<StatusChip>) -> Vec<StatusChip> {
    let library = world.library().read().unwrap_or_else(|p| p.into_inner());
    for chip in &mut chips {
        chip.name = status_name(&library, &chip.id);
    }
    chips
}

/// A status id's declared display name, else the id itself.
fn status_name(library: &BlueprintLibrary, id: &str) -> String {
    let Some(blueprint) = library.get(id) else {
        return id.to_string();
    };
    let Some(config) = blueprint.part("Status") else {
        return id.to_string();
    };
    config
        .clone()
        .try_into::<Status>()
        .map(|status| status.name)
        .unwrap_or_else(|_| id.to_string())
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
    player_speed: i64,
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
        let (state, cooldown_turns, ready) = match resources.and_then(|r| r.state(id)) {
            Some(pool) => {
                let charges = projected_charges(pool, now);
                let cooldown_left = (pool.cd_until - now).max(0);
                let turns = cooldown_player_turns(cooldown_left, player_speed);
                let ready = (pool.max <= 0 || charges > 0) && cooldown_left == 0;
                let state = if turns > 0 {
                    cooldown_phrase(turns)
                } else if pool.max > 0 {
                    format!("{charges}/{} ch", pool.max)
                } else {
                    "ready".to_string()
                };
                (state, turns, ready)
            }
            None => ("-".to_string(), 0, false),
        };
        slots.push(AbilitySlot {
            slot: slots.len(),
            index,
            id: id.clone(),
            name,
            mode: mode_label(&target),
            target,
            state,
            cooldown_turns,
            ready,
        });
    }
    slots
}

/// The player-facing cooldown sentence: the only form a cooldown takes on
/// screen, so the scheduler's game-time numbers never leak into the UI. The
/// unit is singular at one turn, which is the common case for a short cooldown.
pub fn cooldown_phrase(turns: i64) -> String {
    let unit = if turns == 1 {
        "player turn"
    } else {
        "player turns"
    };
    format!("available again in {turns} {unit}")
}

/// Nominal player turns a live cooldown still covers: the remaining game-time
/// distance to the player's own next turn, rounded up, and never less than one
/// whole turn while any cooldown is left. `0` means the ability is available.
///
/// A turn costs `TURN_THRESHOLD` game time, so `player_speed` game time accrues
/// per tick; `turn` is therefore `ceil(remaining * speed / TURN_THRESHOLD)`. The
/// product is taken in `i128` so a long cooldown at a high speed cannot wrap.
/// A player without a readable speed (a missing derived cache) is read at the
/// standard-speed baseline, so the sentence stays sensible instead of reading
/// every cooldown as one turn.
pub fn cooldown_player_turns(remaining_gt: i64, player_speed: i64) -> i64 {
    if remaining_gt <= 0 {
        return 0;
    }
    let speed = if player_speed > 0 {
        player_speed
    } else {
        STANDARD_SPEED
    };
    let threshold = i128::from(TURN_THRESHOLD);
    let product = i128::from(remaining_gt) * i128::from(speed);
    let turns = (product + threshold - 1) / threshold;
    turns.max(1).min(i128::from(i64::MAX)) as i64
}

/// The speed a standard actor carries, used when the derived cache is missing.
const STANDARD_SPEED: i64 = 100;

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
    fn a_status_chip_label_falls_back_to_its_id_when_content_lacks_it() {
        let library = BlueprintLibrary::new();
        assert_eq!(status_name(&library, "Status_Missing"), "Status_Missing");
        let chips = with_status_names(
            &World::new(),
            vec![StatusChip {
                id: "Status_Blinded".to_string(),
                name: String::new(),
                stacks: 1,
                remaining: 300,
                value: 0,
            }],
        );
        assert_eq!(chips[0].name, "Status_Blinded");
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

    /// One turn costs `TURN_THRESHOLD` game time, so an actor at `speed` covers
    /// `remaining * speed / threshold` turns: rounded up, and never zero while
    /// any cooldown is left.
    #[test]
    fn a_cooldown_reads_as_whole_player_turns_rounded_up() {
        // Ready: nothing left to wait for.
        assert_eq!(cooldown_player_turns(0, 100), 0);
        assert_eq!(cooldown_player_turns(-1, 100), 0);
        assert_eq!(cooldown_player_turns(-1_500, 100), 0);

        // Any positive remainder is at least one whole turn as far as the
        // player is concerned, however small.
        assert_eq!(cooldown_player_turns(1, 100), 1, "1 gt is still a turn");
        assert_eq!(cooldown_player_turns(99, 100), 1);

        // Exactly one turn, and the rounding either side of it.
        assert_eq!(cooldown_player_turns(100, 100), 1, "one whole turn");
        assert_eq!(cooldown_player_turns(101, 100), 2, "just past one turn");
        assert_eq!(cooldown_player_turns(200, 100), 2, "two whole turns");
        assert_eq!(cooldown_player_turns(300, 100), 3, "an exact multiple");

        // The demo knight is faster than the baseline, so a cooldown covers
        // fewer of his turns: 94 gt is short of 100 gt, 95 gt is past it.
        assert_eq!(cooldown_player_turns(94, 106), 1);
        assert_eq!(cooldown_player_turns(95, 106), 2);

        // A slower actor needs the same game time to take longer.
        assert_eq!(cooldown_player_turns(133, 75), 1);
        assert_eq!(cooldown_player_turns(134, 75), 2);
        assert_eq!(cooldown_player_turns(266, 75), 2, "just short of two");
        assert_eq!(cooldown_player_turns(267, 75), 3, "just past two");

        // A missing derived cache reads at the standard baseline instead of
        // collapsing every cooldown to the one-turn floor.
        assert_eq!(cooldown_player_turns(100, 0), 1);
        assert_eq!(cooldown_player_turns(101, 0), 2);
    }

    #[test]
    fn a_long_cooldown_at_a_high_speed_does_not_overflow() {
        let turns = cooldown_player_turns(i64::MAX / 2, i64::MAX / 2);
        assert!(turns > 0, "the product is taken wide enough to stay finite");
    }

    #[test]
    fn the_cooldown_sentence_names_player_turns() {
        assert_eq!(
            cooldown_phrase(3),
            "available again in 3 player turns".to_string()
        );
        assert_eq!(
            cooldown_phrase(1),
            "available again in 1 player turn".to_string(),
            "one turn is singular; the sentence keeps one shape otherwise"
        );
    }
}
