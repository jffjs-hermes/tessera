//! The combat and ability projection: turns the typed events a resolved action
//! produced into the one sentence a player reads.
//!
//! The capture half of this module ([`Subevent`]) is a typed record of each
//! event the action dispatched — the hit roll, the damage, the applied status,
//! the death, the ability use and the telegraph lifecycle. Observers append
//! these records to a per-turn sink; nothing here parses an `EVENT` line, so
//! grouping a hit with its damage and its status needs no string matching.
//!
//! The projection half ([`project_action`]) is pure: it takes one action and
//! the records the action's dispatch boundary produced, and returns at most one
//! [`PlayerMessage`]. A hit, its damage, the status it applied and the death it
//! caused therefore read as one sentence instead of four, while the raw log
//! keeps every line it always had.
//!
//! Policy encoded here:
//!
//! * one entry per resolved action, aggregating its causal subevents;
//! * names resolve from content (the actor's blueprint, the ability's and the
//!   status's declared `name`) with a stable fallback, never an entity id;
//! * a failure reads generically ("no effect") unless the event carried a
//!   trustworthy typed reason (a telegraph interruption/cancellation reason);
//! * an action is shown when it involves the player or when the player can see
//!   a participant at the event's own cell, so AI activity off-screen never
//!   reaches the player channel;
//! * a move, a wait or a bookkeeping step never produces a player entry on its
//!   own — but when the same turn's boundary captured a resolved attack or
//!   ability (a scripted turn hook resolving combat), that resolution is
//!   projected from the events rather than from the action label.

use hecs::Entity;
use tessera_core::events::Point;
use tessera_core::turns::TurnAction;

use crate::player_log::{ActorRef, MessageKind, PlayerMessage};

/// The separator between an actor clause and its outcome in every
/// player-visible template. It is printable ASCII: the UI atlas carries no
/// typographic dash glyph, so an unsupported rune would draw as the unknown
/// square. One constant keeps every message consistent.
const MESSAGE_SEPARATOR: &str = " - ";

/// One typed record of an event the current action dispatched.
///
/// Each variant carries only what its wording needs plus the participants'
/// cells *at the event's own point* (a pushed or moved actor's later cell must
/// not decide whether the event happened in view). Order in the sink is
/// dispatch order, which is causal order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Subevent {
    Hit {
        attacker: Entity,
        defender: Entity,
        cells: Vec<Point>,
    },
    Missed {
        attacker: Entity,
        defender: Entity,
        cells: Vec<Point>,
    },
    Blocked {
        attacker: Entity,
        defender: Entity,
        cells: Vec<Point>,
    },
    Damage {
        target: Entity,
        amount: i32,
        dtype: String,
        cells: Vec<Point>,
    },
    Status {
        target: Entity,
        status: String,
        cells: Vec<Point>,
    },
    Death {
        target: Entity,
        cells: Vec<Point>,
    },
    Ability {
        user: Entity,
        ability: String,
        target: Entity,
        cells: Vec<Point>,
    },
    WindupStarted {
        actor: Entity,
        ability: String,
        target: Entity,
        cells: Vec<Point>,
    },
    WindupCompleted {
        actor: Entity,
        ability: String,
        target: Entity,
        cells: Vec<Point>,
    },
    WindupInterrupted {
        actor: Entity,
        ability: String,
        reason: String,
        cells: Vec<Point>,
    },
    WindupCancelled {
        actor: Entity,
        ability: String,
        reason: String,
        cells: Vec<Point>,
    },
    /// A heal that landed on `target`: `requested` was the heal the effect
    /// asked for, `applied` what the native applicator actually restored. The
    /// difference is the overheal the player sees as wasted.
    Heal {
        target: Entity,
        requested: i32,
        applied: i32,
        cells: Vec<Point>,
    },
    /// A live ward pool absorbing part of a hit: `absorbed` came out of the
    /// pool and `remaining` is the pool left after the step.
    Ward {
        target: Entity,
        absorbed: i32,
        remaining: i32,
        cells: Vec<Point>,
    },
}

impl Subevent {
    /// The participants' cells at the event's point, for the visibility gate.
    pub fn cells(&self) -> &[Point] {
        match self {
            Subevent::Hit { cells, .. }
            | Subevent::Missed { cells, .. }
            | Subevent::Blocked { cells, .. }
            | Subevent::Damage { cells, .. }
            | Subevent::Status { cells, .. }
            | Subevent::Death { cells, .. }
            | Subevent::Ability { cells, .. }
            | Subevent::WindupStarted { cells, .. }
            | Subevent::WindupCompleted { cells, .. }
            | Subevent::WindupInterrupted { cells, .. }
            | Subevent::WindupCancelled { cells, .. }
            | Subevent::Heal { cells, .. }
            | Subevent::Ward { cells, .. } => cells,
        }
    }

    /// Whether `entity` takes part in this event (either side of a verdict, the
    /// effected target, the ability's user or its target, the actor of a
    /// telegraph phase). The visibility gate uses it so a resolution the player
    /// participates in is always observable, whatever the cells say.
    pub fn involves(&self, entity: Entity) -> bool {
        match self {
            Subevent::Hit {
                attacker, defender, ..
            }
            | Subevent::Missed {
                attacker, defender, ..
            }
            | Subevent::Blocked {
                attacker, defender, ..
            } => *attacker == entity || *defender == entity,
            Subevent::Damage { target, .. }
            | Subevent::Status { target, .. }
            | Subevent::Heal { target, .. }
            | Subevent::Ward { target, .. }
            | Subevent::Death { target, .. } => *target == entity,
            Subevent::Ability { user, target, .. }
            | Subevent::WindupStarted {
                actor: user,
                target,
                ..
            }
            | Subevent::WindupCompleted {
                actor: user,
                target,
                ..
            } => *user == entity || *target == entity,
            Subevent::WindupInterrupted { actor, .. } | Subevent::WindupCancelled { actor, .. } => {
                *actor == entity
            }
        }
    }
}

/// The content names the projection renders. An id that content does not
/// resolve falls back to the id itself (a content label, never a runtime
/// entity id), and an entity with no resolvable blueprint falls back to
/// [`crate::player_log::UNNAMED_ACTOR`].
pub trait ContentNames {
    fn entity(&self, entity: Entity) -> Option<String>;
    fn ability(&self, id: &str) -> Option<String>;
    fn status(&self, id: &str) -> Option<String>;
}

/// One target's aggregated outcome within a single action.
#[derive(Debug)]
struct TargetOutcome {
    target: Entity,
    /// `(damage type, summed amount)` in first-seen order.
    damages: Vec<(String, i32)>,
    /// Display names in first-seen order, deduplicated.
    statuses: Vec<String>,
    /// The summed `(requested, applied)` heal on this target, when one landed.
    heal: Option<(i32, i32)>,
    /// The summed `(absorbed, remaining)` ward step on this target, when a live
    /// pool paid part of a hit.
    ward: Option<(i32, i32)>,
    died: bool,
}

impl TargetOutcome {
    fn new(target: Entity) -> Self {
        Self {
            target,
            damages: Vec::new(),
            statuses: Vec::new(),
            heal: None,
            ward: None,
            died: false,
        }
    }

    fn damage_phrase(&self) -> Option<String> {
        phrase_damages(&self.damages)
    }

    /// What the heal restored, and the overheal the target could not use: the
    /// applied amount first, because that is what the player sees on the HP
    /// chip, then the wasted remainder when there is one.
    fn heal_phrase(&self) -> Option<String> {
        self.heal
            .map(|(requested, applied)| phrase_heal(requested, applied))
    }

    /// What a live ward absorbed, and the pool left over.
    fn ward_phrase(&self) -> Option<String> {
        self.ward
            .map(|(absorbed, remaining)| phrase_ward(absorbed, remaining))
    }
}

/// `restores 8 HP`, `restores 3 HP, 5 wasted`, or `restores no HP, 8 wasted`
/// when the target was already at its ceiling.
fn phrase_heal(requested: i32, applied: i32) -> String {
    let wasted = (requested - applied).max(0);
    let restored = if applied > 0 {
        format!("restores {applied} HP")
    } else {
        "restores no HP".to_string()
    };
    if wasted > 0 {
        format!("{restored}, {wasted} wasted")
    } else {
        restored
    }
}

/// `ward absorbs 5 (7 remaining)`, or `ward absorbs 5 and is spent` when the
/// pool took the hit and ran out.
fn phrase_ward(absorbed: i32, remaining: i32) -> String {
    if remaining > 0 {
        format!("ward absorbs {absorbed} ({remaining} remaining)")
    } else {
        format!("ward absorbs {absorbed} and is spent")
    }
}

/// `4 slash damage`, `4 slash, 2 electric damage`, or `4 damage` for the
/// untagged compatibility type.
fn phrase_damages(damages: &[(String, i32)]) -> Option<String> {
    if damages.is_empty() {
        return None;
    }
    let typed: Vec<String> = damages
        .iter()
        .map(|(dtype, amount)| {
            if dtype == "generic" {
                format!("{amount}")
            } else {
                format!("{amount} {dtype}")
            }
        })
        .collect();
    Some(format!("{} damage", typed.join(", ")))
}

/// Join human-facing segments with the sentence punctuation the player reads:
/// `a; b; c.` — an empty list renders an empty string.
fn sentence(segments: &[String]) -> String {
    let mut out = String::new();
    for (i, segment) in segments.iter().enumerate() {
        if i > 0 {
            out.push_str("; ");
        }
        out.push_str(segment);
    }
    if !out.is_empty() {
        out.push('.');
    }
    out
}

fn display(names: &dyn ContentNames, entity: Entity) -> String {
    names
        .entity(entity)
        .unwrap_or_else(|| crate::player_log::UNNAMED_ACTOR.to_string())
}

fn ability_display(names: &dyn ContentNames, id: &str) -> String {
    names.ability(id).unwrap_or_else(|| id.to_string())
}

fn status_display(names: &dyn ContentNames, id: &str) -> String {
    names.status(id).unwrap_or_else(|| id.to_string())
}

/// One resolved action's projection input.
///
/// `named_ability` resolves the ability id the turn action referred to (by
/// granted-list slot) even when the use cancelled before the runtime could
/// record its own `UseAbility` event.
pub struct ActionContext<'a> {
    pub actor: Entity,
    pub action: TurnAction,
    pub charged: bool,
    pub subevents: &'a [Subevent],
    pub player: Entity,
    pub names: &'a dyn ContentNames,
    pub named_ability: Option<&'a str>,
}

/// Project one resolved action into zero or one player message.
///
/// `is_visible` answers "can the player see this cell at the event's point?";
/// it is consulted only when the action involves neither the actor being the
/// player nor the player being the target, which is exactly the AI-versus-AI
/// case the channel must keep quiet about.
pub fn project_action(
    context: &ActionContext<'_>,
    is_visible: &dyn Fn(Point) -> bool,
) -> Option<PlayerMessage> {
    let actor = context.actor;
    let charged = context.charged;
    let subevents = context.subevents;
    let player = context.player;
    let names = context.names;
    let (target, ability_use) = match context.action {
        TurnAction::Attack(defender) => (defender, false),
        TurnAction::UseAbility { target } => (target, true),
        TurnAction::UseAbilityNamed { target, .. } => (target, true),
        // Moves, waits and bookkeeping actions are not player-channel events by
        // themselves. The capture is still the authority: a scripted turn hook
        // can resolve an attack or an ability at this same boundary, so the
        // projection reads those events instead of the action label.
        TurnAction::MoveTo(_) | TurnAction::Wait | TurnAction::Costed { .. } => {
            return project_resolution(
                &ResolutionContext {
                    subevents,
                    player,
                    names,
                },
                is_visible,
            );
        }
    };

    // Off-screen AI activity stays out of the channel: an action nobody the
    // player can see participated in is not observable to them.
    let involved = actor == player || target == player;
    if !involved
        && !subevents
            .iter()
            .any(|s| s.cells().iter().any(|c| is_visible(*c)))
    {
        return None;
    }

    if ability_use {
        project_ability(
            actor,
            target,
            charged,
            subevents,
            names,
            context.named_ability,
        )
    } else {
        project_attack(actor, target, charged, subevents, names)
    }
}

/// One turn's captured resolution events, read on their own.
///
/// A turn's *scheduled action* and the *resolutions its dispatch boundary
/// recorded* are two different facts. A scripted turn hook can resolve an
/// attack while the actor's scheduled action is a move, a wait or a
/// bookkeeping step, so the player channel reads these captured events rather
/// than the action label. Nothing here infers an action from `Wait`, and
/// nothing parses a raw log line: the sink the boundary drains is already
/// typed and causal.
pub struct ResolutionContext<'a> {
    pub subevents: &'a [Subevent],
    pub player: Entity,
    pub names: &'a dyn ContentNames,
}

/// Project the resolution a turn's captured events recorded, independent of
/// the turn's scheduled-action label.
///
/// Returns at most one message: the first resolution the boundary captured (a
/// melee verdict or an ability use, in dispatch order — one actor resolves one
/// action per turn), rendered by the same wording [`project_action`] uses for a
/// labelled combat action. `None` when the capture holds no resolved action, so
/// a plain move or wait stays silent exactly as before.
///
/// The visibility policy is [`project_action`]'s: shown when the player takes
/// part in the resolution or when a participant's own event-time cell is in the
/// player's sight; off-screen AI-versus-AI activity stays out.
pub fn project_resolution(
    context: &ResolutionContext<'_>,
    is_visible: &dyn Fn(Point) -> bool,
) -> Option<PlayerMessage> {
    let subevents = context.subevents;
    let names = context.names;
    let player = context.player;
    let anchor = subevents.iter().find(|s| {
        matches!(
            s,
            Subevent::Hit { .. }
                | Subevent::Missed { .. }
                | Subevent::Blocked { .. }
                | Subevent::Ability { .. }
                | Subevent::WindupStarted { .. }
                | Subevent::WindupCompleted { .. }
                | Subevent::WindupInterrupted { .. }
                | Subevent::WindupCancelled { .. }
                | Subevent::Heal { .. }
                | Subevent::Ward { .. }
        )
    })?;
    let involved = subevents.iter().any(|s| s.involves(player));
    if !involved
        && !subevents
            .iter()
            .any(|s| s.cells().iter().any(|c| is_visible(*c)))
    {
        return None;
    }
    match anchor {
        Subevent::Hit {
            attacker, defender, ..
        }
        | Subevent::Missed {
            attacker, defender, ..
        }
        | Subevent::Blocked {
            attacker, defender, ..
        } => project_attack(*attacker, *defender, true, subevents, names),
        Subevent::Ability { user, target, .. } => {
            project_ability(*user, *target, true, subevents, names, None)
        }
        Subevent::WindupStarted { actor, target, .. }
        | Subevent::WindupCompleted { actor, target, .. } => {
            project_ability(*actor, *target, true, subevents, names, None)
        }
        Subevent::WindupInterrupted { actor, .. } | Subevent::WindupCancelled { actor, .. } => {
            project_ability(*actor, *actor, true, subevents, names, None)
        }
        // An effect the turn boundary resolved without a recorded use: a live
        // regeneration tick or a ward that paid a hit on its own. The target
        // reads as the subject because no actor is recorded for it.
        //
        // A tick that restored nothing (the target is already at its ceiling)
        // is not observable: nothing changed on any readout, so the channel
        // stays quiet instead of repeating a wasted-heal line every tick.
        Subevent::Heal {
            target,
            requested,
            applied,
            ..
        } if *applied > 0 => Some(
            PlayerMessage::new(
                MessageKind::Ability,
                format!(
                    "{}{MESSAGE_SEPARATOR}{}.",
                    display(names, *target),
                    phrase_heal(*requested, *applied)
                ),
            )
            .with_target(actor_ref(names, *target)),
        ),
        Subevent::Ward {
            target,
            absorbed,
            remaining,
            ..
        } => Some(
            PlayerMessage::new(
                MessageKind::Ability,
                format!(
                    "{}{MESSAGE_SEPARATOR}{}.",
                    display(names, *target),
                    phrase_ward(*absorbed, *remaining)
                ),
            )
            .with_target(actor_ref(names, *target)),
        ),
        _ => None,
    }
}

/// A melee resolution: the hit/miss/block verdict, then the damage its hit
/// caused, the statuses it applied and the defeat it produced — one sentence.
fn project_attack(
    actor: Entity,
    defender: Entity,
    _charged: bool,
    subevents: &[Subevent],
    names: &dyn ContentNames,
) -> Option<PlayerMessage> {
    let actor_name = display(names, actor);
    let defender_name = display(names, defender);

    let blocked = subevents
        .iter()
        .any(|s| matches!(s, Subevent::Blocked { attacker, defender: d, .. } if *attacker == actor && *d == defender));
    let missed = subevents
        .iter()
        .any(|s| matches!(s, Subevent::Missed { attacker, defender: d, .. } if *attacker == actor && *d == defender));
    let landed = subevents
        .iter()
        .any(|s| matches!(s, Subevent::Hit { attacker, defender: d, .. } if *attacker == actor && *d == defender));

    let mut outcomes = collect_outcomes(defender, subevents, names);
    let primary: Option<TargetOutcome> = outcomes
        .iter()
        .position(|o| o.target == defender)
        .map(|i| outcomes.remove(i));

    let damages = primary.as_ref().and_then(|o| o.damage_phrase());
    let statuses = primary
        .as_ref()
        .map(|o| o.statuses.clone())
        .unwrap_or_default();
    let heal = primary.as_ref().and_then(|o| o.heal_phrase());
    let ward = primary.as_ref().and_then(|o| o.ward_phrase());
    let died = primary.as_ref().map(|o| o.died).unwrap_or(false);

    let result = if blocked {
        "blocked".to_string()
    } else if missed {
        "missed".to_string()
    } else if let Some(damage) = damages {
        damage
    } else if landed {
        "no damage".to_string()
    } else {
        // No typed verdict was recorded: say so generically rather than guess a
        // reason the simulation never produced.
        "no effect".to_string()
    };

    let mut segments = vec![result];
    if !statuses.is_empty() {
        segments.push(statuses.join(", "));
    }
    if let Some(heal) = heal {
        segments.push(heal);
    }
    if let Some(ward) = ward {
        segments.push(ward);
    }
    if died {
        segments.push(format!("{defender_name} is defeated"));
    }
    let text = format!(
        "{actor_name} attacks {defender_name}{MESSAGE_SEPARATOR}{}",
        sentence(&segments)
    );
    Some(
        PlayerMessage::new(MessageKind::Combat, text)
            .with_actor(actor_ref(names, actor))
            .with_target(actor_ref(names, defender)),
    )
}

/// An ability resolution: the use (or telegraph phase), then the damage, the
/// statuses and the defeat it produced across its targets, in deterministic
/// targeting order.
fn project_ability(
    actor: Entity,
    target: Entity,
    charged: bool,
    subevents: &[Subevent],
    names: &dyn ContentNames,
    named_ability: Option<&str>,
) -> Option<PlayerMessage> {
    let actor_name = display(names, actor);

    // The ability id the runtime recorded, else the id the turn action named.
    let recorded = subevents.iter().find_map(|s| match s {
        Subevent::Ability { ability, .. }
        | Subevent::WindupStarted { ability, .. }
        | Subevent::WindupCompleted { ability, .. }
        | Subevent::WindupInterrupted { ability, .. }
        | Subevent::WindupCancelled { ability, .. } => Some(ability.clone()),
        _ => None,
    });
    let ability_id = recorded.or_else(|| named_ability.map(str::to_string));
    let ability_name = ability_id
        .as_deref()
        .map(|id| ability_display(names, id))
        .unwrap_or_else(|| "an ability".to_string());

    let target_of = subevents
        .iter()
        .find_map(|s| match s {
            Subevent::Ability { target, .. }
            | Subevent::WindupStarted { target, .. }
            | Subevent::WindupCompleted { target, .. } => Some(*target),
            _ => None,
        })
        .unwrap_or(target);
    let on_target = if target_of == actor {
        String::new()
    } else {
        format!(" on {}", display(names, target_of))
    };

    // The telegraph lifecycle: its own phases are single-entry turns.
    if let Some(interrupt) = subevents.iter().find_map(|s| match s {
        Subevent::WindupInterrupted { reason, .. } => Some(("interrupted", reason)),
        Subevent::WindupCancelled { reason, .. } => Some(("cancelled", reason)),
        _ => None,
    }) {
        let (verb, reason) = interrupt;
        let detail = if reason.trim().is_empty() {
            "no effect".to_string()
        } else {
            reason.clone()
        };
        let text = format!("{actor_name}'s {ability_name} is {verb}{MESSAGE_SEPARATOR}{detail}.");
        return Some(
            PlayerMessage::new(MessageKind::Ability, text).with_actor(actor_ref(names, actor)),
        );
    }
    let started = subevents
        .iter()
        .any(|s| matches!(s, Subevent::WindupStarted { .. }));
    if started
        && !subevents
            .iter()
            .any(|s| matches!(s, Subevent::Damage { .. } | Subevent::Status { .. }))
    {
        let text = format!("{actor_name} begins {ability_name}{on_target}.");
        return Some(
            PlayerMessage::new(MessageKind::Ability, text)
                .with_actor(actor_ref(names, actor))
                .with_target(actor_ref(names, target_of)),
        );
    }
    let completed = subevents
        .iter()
        .any(|s| matches!(s, Subevent::WindupCompleted { .. }));
    let verb = if completed { "completes" } else { "uses" };

    // Aggregate every damaged/statused/dead target in first-seen order.
    let outcomes = collect_outcomes(target_of, subevents, names);
    let mut segments: Vec<String> = Vec::new();
    if outcomes.is_empty() {
        segments.push("no effect".to_string());
    } else if outcomes.len() == 1 {
        let outcome = &outcomes[0];
        if let Some(damage) = outcome.damage_phrase() {
            segments.push(damage);
        }
        if !outcome.statuses.is_empty() {
            segments.push(outcome.statuses.join(", "));
        }
        if let Some(heal) = outcome.heal_phrase() {
            segments.push(heal);
        }
        if let Some(ward) = outcome.ward_phrase() {
            segments.push(ward);
        }
        if outcome.died {
            segments.push(format!("{} is defeated", display(names, outcome.target)));
        }
        if segments.is_empty() {
            segments.push("no effect".to_string());
        }
    } else {
        for outcome in &outcomes {
            let mut segment = format!("{} takes", display(names, outcome.target));
            match outcome.damage_phrase() {
                Some(damage) => segment.push_str(&format!(" {damage}")),
                None => segment.push_str(" no damage"),
            }
            if !outcome.statuses.is_empty() {
                segment.push_str(&format!(" and is {}", outcome.statuses.join(", ")));
            }
            if let Some(heal) = outcome.heal_phrase() {
                segment.push_str(&format!("; {heal}"));
            }
            if let Some(ward) = outcome.ward_phrase() {
                segment.push_str(&format!("; {ward}"));
            }
            if outcome.died {
                segment.push_str(" and is defeated");
            }
            segments.push(segment);
        }
    }
    if !charged {
        // A cancelled use with no recorded effect already reads as the generic
        // "no effect"; the event carried no trustworthy typed reason, so none
        // is invented here.
        let _ = charged;
    }
    let text = format!(
        "{actor_name} {verb} {ability_name}{on_target}{MESSAGE_SEPARATOR}{}",
        sentence(&segments)
    );
    Some(
        PlayerMessage::new(MessageKind::Ability, text)
            .with_actor(actor_ref(names, actor))
            .with_target(actor_ref(names, target_of)),
    )
}

fn actor_ref(names: &dyn ContentNames, entity: Entity) -> ActorRef {
    ActorRef::from_entity(entity, names.entity(entity).unwrap_or_default())
}

/// Collapse the damage/status/death records into per-target outcomes, in the
/// order the targets first appear (deterministic targeting order).
fn collect_outcomes(
    primary: Entity,
    subevents: &[Subevent],
    names: &dyn ContentNames,
) -> Vec<TargetOutcome> {
    let mut outcomes: Vec<TargetOutcome> = Vec::new();
    for subevent in subevents {
        match subevent {
            Subevent::Damage {
                target,
                amount,
                dtype,
                ..
            } => {
                let outcome = outcome_mut(&mut outcomes, *target);
                match outcome.damages.iter_mut().find(|(t, _)| t == dtype) {
                    Some(entry) => entry.1 += *amount,
                    None => outcome.damages.push((dtype.clone(), *amount)),
                }
            }
            Subevent::Status { target, status, .. } => {
                let name = status_display(names, status);
                let outcome = outcome_mut(&mut outcomes, *target);
                if !outcome.statuses.contains(&name) {
                    outcome.statuses.push(name);
                }
            }
            Subevent::Heal {
                target,
                requested,
                applied,
                ..
            } => {
                let outcome = outcome_mut(&mut outcomes, *target);
                let (was_requested, was_applied) = outcome.heal.unwrap_or((0, 0));
                outcome.heal = Some((was_requested + requested, was_applied + applied));
            }
            Subevent::Ward {
                target,
                absorbed,
                remaining,
                ..
            } => {
                // A second absorption in one action keeps the last pool
                // reading: that is the value the status chip shows afterwards.
                outcome_mut(&mut outcomes, *target).ward = Some((*absorbed, *remaining));
            }
            Subevent::Death { target, .. } => outcome_mut(&mut outcomes, *target).died = true,
            _ => {}
        }
    }
    // The primary target leads when it has any outcome, so a self/primary
    // effect reads first; other targets keep their first-seen order.
    if let Some(index) = outcomes.iter().position(|o| o.target == primary)
        && index > 0
    {
        let primary_outcome = outcomes.remove(index);
        outcomes.insert(0, primary_outcome);
    }
    outcomes
}

/// The (possibly new) aggregated outcome for `target`, in first-seen order.
fn outcome_mut(outcomes: &mut Vec<TargetOutcome>, target: Entity) -> &mut TargetOutcome {
    let index = match outcomes.iter().position(|o| o.target == target) {
        Some(i) => i,
        None => {
            outcomes.push(TargetOutcome::new(target));
            outcomes.len() - 1
        }
    };
    &mut outcomes[index]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use tessera_render::atlas::Atlas;

    /// The pre-`ActionContext` call shape, so each case reads as one call.
    #[allow(clippy::too_many_arguments)]
    fn project_action(
        actor: Entity,
        action: TurnAction,
        charged: bool,
        subevents: &[Subevent],
        player: Entity,
        names: &dyn ContentNames,
        is_visible: &dyn Fn(Point) -> bool,
        named_ability: Option<&str>,
    ) -> Option<PlayerMessage> {
        super::project_action(
            &ActionContext {
                actor,
                action,
                charged,
                subevents,
                player,
                names,
                named_ability,
            },
            is_visible,
        )
    }

    /// A fake content table: abilities and statuses by id, entity names by id.
    struct Names {
        entities: BTreeMap<u64, String>,
        abilities: BTreeMap<String, String>,
        statuses: BTreeMap<String, String>,
    }

    impl Names {
        fn new() -> Self {
            let mut entities = BTreeMap::new();
            entities.insert(entity_id(entity(1)), "Knight".to_string());
            entities.insert(entity_id(entity(2)), "Goblin".to_string());
            entities.insert(entity_id(entity(3)), "Rat".to_string());
            let mut abilities = BTreeMap::new();
            abilities.insert("Ability_ShieldBash".to_string(), "Shield Bash".to_string());
            abilities.insert(
                "Ability_SweepingCut".to_string(),
                "Sweeping Cut".to_string(),
            );
            abilities.insert(
                "Ability_RaiseShield".to_string(),
                "Raise Shield".to_string(),
            );
            abilities.insert("Ability_Mend".to_string(), "Mend".to_string());
            let mut statuses = BTreeMap::new();
            statuses.insert("Status_Staggered".to_string(), "Staggered".to_string());
            statuses.insert("Status_Raised".to_string(), "Raised".to_string());
            statuses.insert("Status_Blinded".to_string(), "Blinded".to_string());
            Self {
                entities,
                abilities,
                statuses,
            }
        }
    }

    impl ContentNames for Names {
        fn entity(&self, entity: Entity) -> Option<String> {
            self.entities.get(&entity_id(entity)).cloned()
        }
        fn ability(&self, id: &str) -> Option<String> {
            self.abilities.get(id).cloned()
        }
        fn status(&self, id: &str) -> Option<String> {
            self.statuses.get(id).cloned()
        }
    }

    fn entity_id(entity: Entity) -> u64 {
        entity.to_bits().get()
    }

    fn entity(id: u64) -> Entity {
        // hecs stores a nonzero generation above the id; generation 1 keeps the
        // test ids readable and the bits valid.
        Entity::from_bits((1u64 << 32) | id).expect("valid entity bits")
    }

    fn everything_visible(_: Point) -> bool {
        true
    }

    fn nothing_visible(_: Point) -> bool {
        false
    }

    const PLAYER: u64 = 1;
    const GOBLIN: u64 = 2;
    const RAT: u64 = 3;

    fn p(x: i32, y: i32) -> Point {
        Point::new(x, y)
    }

    fn project(
        action: TurnAction,
        charged: bool,
        subevents: &[Subevent],
        visible: bool,
    ) -> Option<PlayerMessage> {
        let names = Names::new();
        let sees: &dyn Fn(Point) -> bool = if visible {
            &everything_visible
        } else {
            &nothing_visible
        };
        project_action(
            entity(PLAYER),
            action,
            charged,
            subevents,
            entity(PLAYER),
            &names,
            sees,
            None,
        )
    }

    #[test]
    fn a_landed_hit_reads_as_one_sentence_with_its_damage() {
        let msg = project(
            TurnAction::Attack(entity(GOBLIN)),
            true,
            &[
                Subevent::Hit {
                    attacker: entity(PLAYER),
                    defender: entity(GOBLIN),
                    cells: vec![p(2, 2), p(3, 2)],
                },
                Subevent::Damage {
                    target: entity(GOBLIN),
                    amount: 4,
                    dtype: "slash".to_string(),
                    cells: vec![p(3, 2)],
                },
            ],
            true,
        )
        .expect("a visible attack projects");
        assert_eq!(msg.kind, MessageKind::Combat);
        assert_eq!(msg.text, "Knight attacks Goblin - 4 slash damage.");
        assert_eq!(msg.actor.unwrap().display_name(), "Knight");
        assert_eq!(msg.target.unwrap().display_name(), "Goblin");
    }

    #[test]
    fn a_hit_status_and_defeat_read_as_one_entry() {
        let msg = project(
            TurnAction::Attack(entity(GOBLIN)),
            true,
            &[
                Subevent::Hit {
                    attacker: entity(PLAYER),
                    defender: entity(GOBLIN),
                    cells: vec![p(2, 2), p(3, 2)],
                },
                Subevent::Damage {
                    target: entity(GOBLIN),
                    amount: 7,
                    dtype: "slash".to_string(),
                    cells: vec![p(3, 2)],
                },
                Subevent::Status {
                    target: entity(GOBLIN),
                    status: "Status_Staggered".to_string(),
                    cells: vec![p(3, 2)],
                },
                Subevent::Death {
                    target: entity(GOBLIN),
                    cells: vec![p(3, 2)],
                },
            ],
            true,
        )
        .expect("projected");
        assert_eq!(
            msg.text,
            "Knight attacks Goblin - 7 slash damage; Staggered; Goblin is defeated."
        );
        assert_eq!(
            msg.text.matches("Goblin").count(),
            2,
            "the defeat clause is the only repeat, never a second message"
        );
    }

    #[test]
    fn miss_block_and_zero_damage_have_distinct_wording() {
        let miss = project(
            TurnAction::Attack(entity(GOBLIN)),
            true,
            &[Subevent::Missed {
                attacker: entity(PLAYER),
                defender: entity(GOBLIN),
                cells: vec![p(3, 2)],
            }],
            true,
        )
        .unwrap();
        assert_eq!(miss.text, "Knight attacks Goblin - missed.");

        let block = project(
            TurnAction::Attack(entity(GOBLIN)),
            true,
            &[Subevent::Blocked {
                attacker: entity(PLAYER),
                defender: entity(GOBLIN),
                cells: vec![p(3, 2)],
            }],
            true,
        )
        .unwrap();
        assert_eq!(block.text, "Knight attacks Goblin - blocked.");

        let zero = project(
            TurnAction::Attack(entity(GOBLIN)),
            true,
            &[
                Subevent::Hit {
                    attacker: entity(PLAYER),
                    defender: entity(GOBLIN),
                    cells: vec![p(3, 2)],
                },
                Subevent::Damage {
                    target: entity(GOBLIN),
                    amount: 0,
                    dtype: "slash".to_string(),
                    cells: vec![p(3, 2)],
                },
            ],
            true,
        )
        .unwrap();
        assert_eq!(zero.text, "Knight attacks Goblin - 0 slash damage.");
    }

    #[test]
    fn a_failed_action_uses_generic_wording() {
        let msg = project(TurnAction::Attack(entity(GOBLIN)), false, &[], true).unwrap();
        assert_eq!(
            msg.text, "Knight attacks Goblin - no effect.",
            "a cancelled action never invents a reason"
        );
    }

    #[test]
    fn a_successful_ability_combines_damage_and_status() {
        let names = Names::new();
        let sees = everything_visible;
        let msg = project_action(
            entity(PLAYER),
            TurnAction::UseAbilityNamed {
                index: 4,
                target: entity(GOBLIN),
                at: None,
            },
            true,
            &[
                Subevent::Damage {
                    target: entity(GOBLIN),
                    amount: 4,
                    dtype: "blunt".to_string(),
                    cells: vec![p(3, 2)],
                },
                Subevent::Status {
                    target: entity(GOBLIN),
                    status: "Status_Staggered".to_string(),
                    cells: vec![p(3, 2)],
                },
                Subevent::Ability {
                    user: entity(PLAYER),
                    ability: "Ability_ShieldBash".to_string(),
                    target: entity(GOBLIN),
                    cells: vec![p(2, 2), p(3, 2)],
                },
            ],
            entity(PLAYER),
            &names,
            &sees,
            Some("Ability_ShieldBash"),
        )
        .unwrap();
        assert_eq!(msg.kind, MessageKind::Ability);
        assert_eq!(
            msg.text,
            "Knight uses Shield Bash on Goblin - 4 blunt damage; Staggered."
        );
    }

    #[test]
    fn a_self_ability_does_not_name_itself_as_a_target() {
        let names = Names::new();
        let msg = project_action(
            entity(PLAYER),
            TurnAction::UseAbility {
                target: entity(PLAYER),
            },
            true,
            &[
                Subevent::Status {
                    target: entity(PLAYER),
                    status: "Status_Raised".to_string(),
                    cells: vec![p(2, 2)],
                },
                Subevent::Ability {
                    user: entity(PLAYER),
                    ability: "Ability_RaiseShield".to_string(),
                    target: entity(PLAYER),
                    cells: vec![p(2, 2)],
                },
            ],
            entity(PLAYER),
            &names,
            &everything_visible,
            None,
        )
        .unwrap();
        assert_eq!(msg.text, "Knight uses Raise Shield - Raised.");
    }

    #[test]
    fn an_area_ability_keeps_deterministic_target_order() {
        let names = Names::new();
        let msg = project_action(
            entity(PLAYER),
            TurnAction::UseAbilityNamed {
                index: 2,
                target: entity(GOBLIN),
                at: Some(p(3, 2)),
            },
            true,
            &[
                Subevent::Damage {
                    target: entity(GOBLIN),
                    amount: 4,
                    dtype: "slash".to_string(),
                    cells: vec![p(3, 2)],
                },
                Subevent::Damage {
                    target: entity(RAT),
                    amount: 3,
                    dtype: "slash".to_string(),
                    cells: vec![p(3, 3)],
                },
                Subevent::Status {
                    target: entity(RAT),
                    status: "Status_Blinded".to_string(),
                    cells: vec![p(3, 3)],
                },
                Subevent::Ability {
                    user: entity(PLAYER),
                    ability: "Ability_SweepingCut".to_string(),
                    target: entity(GOBLIN),
                    cells: vec![p(2, 2)],
                },
            ],
            entity(PLAYER),
            &names,
            &everything_visible,
            None,
        )
        .unwrap();
        assert_eq!(
            msg.text,
            "Knight uses Sweeping Cut on Goblin - Goblin takes 4 slash damage; \
             Rat takes 3 slash damage and is Blinded."
        );
    }

    #[test]
    fn a_telegraph_start_and_interrupt_have_their_own_wording() {
        let names = Names::new();
        let start = project_action(
            entity(PLAYER),
            TurnAction::UseAbility {
                target: entity(GOBLIN),
            },
            true,
            &[Subevent::WindupStarted {
                actor: entity(PLAYER),
                ability: "Ability_ShieldBash".to_string(),
                target: entity(GOBLIN),
                cells: vec![p(2, 2), p(3, 2)],
            }],
            entity(PLAYER),
            &names,
            &everything_visible,
            None,
        )
        .unwrap();
        assert_eq!(start.text, "Knight begins Shield Bash on Goblin.");

        let interrupted = project_action(
            entity(PLAYER),
            TurnAction::UseAbility {
                target: entity(GOBLIN),
            },
            false,
            &[Subevent::WindupInterrupted {
                actor: entity(PLAYER),
                ability: "Ability_ShieldBash".to_string(),
                reason: "staggered".to_string(),
                cells: vec![p(2, 2)],
            }],
            entity(PLAYER),
            &names,
            &everything_visible,
            None,
        )
        .unwrap();
        assert_eq!(
            interrupted.text, "Knight's Shield Bash is interrupted - staggered.",
            "a typed reason is trustworthy, so it is the one failure detail shown"
        );
    }

    #[test]
    fn unknown_names_fall_back_to_stable_labels() {
        // An actor with no blueprint and an ability/status id content does not
        // resolve: the labels are the fallbacks, never an entity id.
        let names = Names {
            entities: BTreeMap::new(),
            abilities: BTreeMap::new(),
            statuses: BTreeMap::new(),
        };
        let msg = project_action(
            entity(PLAYER),
            TurnAction::UseAbilityNamed {
                index: 1,
                target: entity(GOBLIN),
                at: None,
            },
            true,
            &[
                Subevent::Damage {
                    target: entity(GOBLIN),
                    amount: 2,
                    dtype: "blunt".to_string(),
                    cells: vec![p(3, 2)],
                },
                Subevent::Status {
                    target: entity(GOBLIN),
                    status: "Status_Unknown".to_string(),
                    cells: vec![p(3, 2)],
                },
                Subevent::Ability {
                    user: entity(PLAYER),
                    ability: "Ability_Unknown".to_string(),
                    target: entity(GOBLIN),
                    cells: vec![p(2, 2)],
                },
            ],
            entity(PLAYER),
            &names,
            &everything_visible,
            None,
        )
        .unwrap();
        assert_eq!(
            msg.text,
            "someone uses Ability_Unknown on someone - 2 blunt damage; Status_Unknown."
        );
        assert!(!msg.text.contains(&entity_id(entity(GOBLIN)).to_string()));
    }

    #[test]
    fn off_screen_ai_activity_never_reaches_the_channel() {
        // A goblin hits another goblin across the map: neither is the player,
        // and the player cannot see either cell.
        let names = Names::new();
        let hidden = project_action(
            entity(GOBLIN),
            TurnAction::Attack(entity(RAT)),
            true,
            &[
                Subevent::Hit {
                    attacker: entity(GOBLIN),
                    defender: entity(RAT),
                    cells: vec![p(15, 8)],
                },
                Subevent::Damage {
                    target: entity(RAT),
                    amount: 3,
                    dtype: "slash".to_string(),
                    cells: vec![p(16, 8)],
                },
            ],
            entity(PLAYER),
            &names,
            &nothing_visible,
            None,
        );
        assert!(hidden.is_none(), "off-screen combat stays out");

        // The same action in view is shown.
        let shown = project_action(
            entity(GOBLIN),
            TurnAction::Attack(entity(RAT)),
            true,
            &[Subevent::Damage {
                target: entity(RAT),
                amount: 3,
                dtype: "slash".to_string(),
                cells: vec![p(3, 2)],
            }],
            entity(PLAYER),
            &names,
            &everything_visible,
            None,
        );
        assert!(shown.is_some(), "observable combat is shown");
    }

    #[test]
    fn actions_the_player_did_not_take_or_see_never_leak_and_moves_are_silent() {
        let msg = project(TurnAction::MoveTo(p(3, 2)), true, &[], true);
        assert!(msg.is_none(), "a move is not a player-channel event");
        let msg = project(TurnAction::Wait, true, &[], true);
        assert!(msg.is_none(), "a wait is not a player-channel event");
        let msg = project(TurnAction::Costed { cost: 2 }, true, &[], true);
        assert!(msg.is_none(), "bookkeeping is not a player-channel event");
    }

    #[test]
    fn repeated_identical_actions_stay_distinct_entries() {
        let names = Names::new();
        let attack = TurnAction::Attack(entity(GOBLIN));
        let subevents = [Subevent::Damage {
            target: entity(GOBLIN),
            amount: 4,
            dtype: "slash".to_string(),
            cells: vec![p(3, 2)],
        }];
        let first = project_action(
            entity(PLAYER),
            attack,
            true,
            &subevents,
            entity(PLAYER),
            &names,
            &everything_visible,
            None,
        )
        .unwrap();
        let second = project_action(
            entity(PLAYER),
            attack,
            true,
            &subevents,
            entity(PLAYER),
            &names,
            &everything_visible,
            None,
        )
        .unwrap();
        assert_eq!(first, second, "identical actions read identically");
        assert_eq!(
            first.text.matches("Knight attacks Goblin").count(),
            1,
            "one entry per action, never two"
        );
    }

    /// The projection helper for a turn's captured resolution, so each case
    /// reads as one call.
    fn project_resolution(
        subevents: &[Subevent],
        player: Entity,
        visible: bool,
    ) -> Option<PlayerMessage> {
        let names = Names::new();
        let sees: &dyn Fn(Point) -> bool = if visible {
            &everything_visible
        } else {
            &nothing_visible
        };
        super::project_resolution(
            &ResolutionContext {
                subevents,
                player,
                names: &names,
            },
            sees,
        )
    }

    #[test]
    fn a_resolved_attack_projects_even_when_the_turn_is_a_wait() {
        // The dispatch boundary recorded a goblin's attack on the player; the
        // actor's scheduled action was a wait. The channel reads the captured
        // verdict, so the attack is not lost with the label.
        let subevents = [
            Subevent::Hit {
                attacker: entity(GOBLIN),
                defender: entity(PLAYER),
                cells: vec![p(2, 2), p(3, 2)],
            },
            Subevent::Damage {
                target: entity(PLAYER),
                amount: 3,
                dtype: "slash".to_string(),
                cells: vec![p(2, 2)],
            },
        ];
        let msg = project_resolution(&subevents, entity(PLAYER), true)
            .expect("a captured resolution projects");
        assert_eq!(msg.kind.label(), "combat");
        assert_eq!(
            msg.text, "Goblin attacks Knight - 3 slash damage.",
            "the verdict is the anchor, the damage its outcome"
        );
        assert_eq!(
            msg.actor.as_ref().unwrap().display_name(),
            "Goblin",
            "the attacker is named, not the actor the label described"
        );
        assert_eq!(msg.target.as_ref().unwrap().display_name(), "Knight");

        // The same turn read through its scheduled-action label: a wait alone
        // is silent, but a wait that carried this capture yields the very same
        // single entry — never two, and never a message inferred from `Wait`.
        let via_label = project(TurnAction::Wait, true, &subevents, true)
            .expect("the label path reads the capture");
        assert_eq!(via_label, msg, "one entry whichever path reads the turn");
        assert!(
            project(TurnAction::Wait, true, &[], true).is_none(),
            "a wait with no captured resolution stays silent"
        );
    }

    #[test]
    fn a_resolved_ability_projects_even_when_the_turn_is_a_move() {
        let subevents = [
            Subevent::Damage {
                target: entity(PLAYER),
                amount: 4,
                dtype: "blunt".to_string(),
                cells: vec![p(3, 2)],
            },
            Subevent::Ability {
                user: entity(GOBLIN),
                ability: "Ability_ShieldBash".to_string(),
                target: entity(PLAYER),
                cells: vec![p(2, 2), p(3, 2)],
            },
        ];
        let msg = project_resolution(&subevents, entity(PLAYER), true)
            .expect("a captured ability resolves");
        assert_eq!(msg.kind.label(), "ability");
        assert_eq!(
            msg.text,
            "Goblin uses Shield Bash on Knight - 4 blunt damage."
        );
    }

    #[test]
    fn off_screen_scripted_combat_stays_silent_in_the_event_path() {
        // Neither participant is the player and no captured cell is in sight:
        // the AI-versus-AI resolution never reaches the player channel.
        let subevents = [
            Subevent::Hit {
                attacker: entity(GOBLIN),
                defender: entity(RAT),
                cells: vec![p(15, 8), p(16, 8)],
            },
            Subevent::Damage {
                target: entity(RAT),
                amount: 2,
                dtype: "slash".to_string(),
                cells: vec![p(16, 8)],
            },
        ];
        assert!(
            project_resolution(&subevents, entity(PLAYER), false).is_none(),
            "off-screen scripted combat is silent"
        );
        // In sight, the same resolution is shown.
        assert!(
            project_resolution(&subevents, entity(PLAYER), true).is_some(),
            "observable scripted combat is shown"
        );
        // Involving the player is observable even if the cells say otherwise
        // (a participant's cell the viewer cannot see is not a reason to hide
        // combat the player took part in).
        let on_player = [Subevent::Hit {
            attacker: entity(GOBLIN),
            defender: entity(PLAYER),
            cells: vec![p(15, 8), p(16, 8)],
        }];
        assert!(project_resolution(&on_player, entity(PLAYER), false).is_some());
    }

    #[test]
    fn an_empty_capture_stays_silent() {
        assert!(
            project_resolution(&[], entity(PLAYER), true).is_none(),
            "no captured resolution, no entry"
        );
        // Effect-only captures (a stray damage with no verdict or ability)
        // carry no resolvable action, so nothing is invented.
        let orphan = [Subevent::Damage {
            target: entity(PLAYER),
            amount: 1,
            dtype: "generic".to_string(),
            cells: vec![p(2, 2)],
        }];
        assert!(project_resolution(&orphan, entity(PLAYER), true).is_none());
    }

    /// A heal the applicator resolved: what the effect asked for and what it
    /// restored, on `target`.
    fn heal(target: Entity, requested: i32, applied: i32) -> Subevent {
        Subevent::Heal {
            target,
            requested,
            applied,
            cells: vec![p(2, 2)],
        }
    }

    /// A live ward pool paying part of a hit on `target`.
    fn ward(target: Entity, absorbed: i32, remaining: i32) -> Subevent {
        Subevent::Ward {
            target,
            absorbed,
            remaining,
            cells: vec![p(2, 2)],
        }
    }

    #[test]
    fn a_self_heal_reads_the_applied_amount_and_the_overheal_it_wasted() {
        let msg = project(
            TurnAction::UseAbility {
                target: entity(PLAYER),
            },
            true,
            &[
                Subevent::Ability {
                    user: entity(PLAYER),
                    ability: "Ability_Mend".to_string(),
                    target: entity(PLAYER),
                    cells: vec![p(2, 2)],
                },
                heal(entity(PLAYER), 8, 5),
            ],
            true,
        )
        .expect("a visible heal projects");
        assert_eq!(
            msg.text, "Knight uses Mend - restores 5 HP, 3 wasted.",
            "the applied amount leads and the overheal is named"
        );
        assert_eq!(msg.kind, MessageKind::Ability);

        // A heal into a full pool restored nothing and wasted all of it.
        let wasted = project(
            TurnAction::UseAbility {
                target: entity(PLAYER),
            },
            true,
            &[
                Subevent::Ability {
                    user: entity(PLAYER),
                    ability: "Ability_Mend".to_string(),
                    target: entity(PLAYER),
                    cells: vec![p(2, 2)],
                },
                heal(entity(PLAYER), 8, 0),
            ],
            true,
        )
        .expect("projected");
        assert_eq!(wasted.text, "Knight uses Mend - restores no HP, 8 wasted.");

        // A heal that fit entirely reads without a wasted clause.
        let clean = project(
            TurnAction::UseAbility {
                target: entity(PLAYER),
            },
            true,
            &[
                Subevent::Ability {
                    user: entity(PLAYER),
                    ability: "Ability_Mend".to_string(),
                    target: entity(PLAYER),
                    cells: vec![p(2, 2)],
                },
                heal(entity(PLAYER), 4, 4),
            ],
            true,
        )
        .expect("projected");
        assert_eq!(clean.text, "Knight uses Mend - restores 4 HP.");
    }

    #[test]
    fn a_ward_reads_what_it_absorbed_and_the_pool_it_has_left() {
        let msg = project(
            TurnAction::Attack(entity(GOBLIN)),
            true,
            &[
                Subevent::Hit {
                    attacker: entity(PLAYER),
                    defender: entity(GOBLIN),
                    cells: vec![p(2, 2), p(3, 2)],
                },
                Subevent::Damage {
                    target: entity(GOBLIN),
                    amount: 5,
                    dtype: "blunt".to_string(),
                    cells: vec![p(3, 2)],
                },
                ward(entity(GOBLIN), 5, 7),
            ],
            true,
        )
        .expect("projected");
        assert_eq!(
            msg.text,
            "Knight attacks Goblin - 5 blunt damage; ward absorbs 5 (7 remaining)."
        );

        // A pool that took the whole hit and ran out says it is spent.
        let spent = project(
            TurnAction::Attack(entity(GOBLIN)),
            true,
            &[
                Subevent::Hit {
                    attacker: entity(PLAYER),
                    defender: entity(GOBLIN),
                    cells: vec![p(2, 2), p(3, 2)],
                },
                ward(entity(GOBLIN), 4, 0),
            ],
            true,
        )
        .expect("projected");
        assert_eq!(
            spent.text, "Knight attacks Goblin - no damage; ward absorbs 4 and is spent.",
            "the absorb step is reported even when no HP damage landed"
        );
    }

    #[test]
    fn a_standalone_heal_tick_reads_only_when_it_restored_hp() {
        // A regeneration tick resolves with no recorded use: the target reads
        // as the subject.
        let names = Names::new();
        let tick = [heal(entity(PLAYER), 4, 4)];
        let msg = project_resolution(&tick, entity(PLAYER), true).expect("a live tick projects");
        assert_eq!(msg.text, "Knight - restores 4 HP.");
        assert!(names.entity(entity(PLAYER)).is_some());

        // A tick into a full pool changed nothing, so it stays silent.
        let wasted = [heal(entity(PLAYER), 4, 0)];
        assert!(
            project_resolution(&wasted, entity(PLAYER), true).is_none(),
            "a tick that restored nothing is not observable"
        );

        // A standalone ward step (no recorded attacker use) reads as its own
        // line, so an absorption is never silently lost.
        let absorbed = [ward(entity(PLAYER), 3, 9)];
        let msg =
            project_resolution(&absorbed, entity(PLAYER), true).expect("an absorption projects");
        assert_eq!(msg.text, "Knight - ward absorbs 3 (9 remaining).");
    }

    /// Every player-visible message must draw in the game UI. The atlas the UI
    /// panels build carries printable ASCII plus the box glyphs; an unsupported
    /// rune (a typographic dash, say) would fall back to the unknown-glyph
    /// square. This battery projects one message from every template and checks
    /// each character against the real UI charset, so a template cannot
    /// reintroduce an unsupported separator.
    #[test]
    fn player_messages_use_only_glyphs_the_ui_atlas_carries() {
        let names = Names::new();
        let atlas = Atlas::build(&crate::ui::ui_chars());

        assert_eq!(MESSAGE_SEPARATOR, " - ", "one shared ASCII separator");
        for ch in MESSAGE_SEPARATOR.chars() {
            assert!(
                ch.is_ascii_graphic() || ch == ' ',
                "separator is ASCII: {ch:?}"
            );
            assert_ne!(atlas.slot(ch), 0, "separator {ch:?} has no atlas bitmap");
        }

        let attack = |subevents: &[Subevent]| {
            project(TurnAction::Attack(entity(GOBLIN)), true, subevents, true)
        };
        let ability = |subevents: &[Subevent], named: Option<&str>, target: Entity| {
            project_action(
                entity(PLAYER),
                TurnAction::UseAbility { target },
                true,
                subevents,
                entity(PLAYER),
                &names,
                &everything_visible,
                named,
            )
        };

        let hit = |defender: Entity| Subevent::Hit {
            attacker: entity(PLAYER),
            defender,
            cells: vec![p(3, 2)],
        };
        let damage = |target: Entity, amount: i32, dtype: &str| Subevent::Damage {
            target,
            amount,
            dtype: dtype.to_string(),
            cells: vec![p(3, 2)],
        };
        let status = |target: Entity, id: &str| Subevent::Status {
            target,
            status: id.to_string(),
            cells: vec![p(3, 2)],
        };
        let used = |ability: &str, target: Entity| Subevent::Ability {
            user: entity(PLAYER),
            ability: ability.to_string(),
            target,
            cells: vec![p(2, 2), p(3, 2)],
        };

        let cases: [Option<PlayerMessage>; 15] = [
            attack(&[hit(entity(GOBLIN)), damage(entity(GOBLIN), 4, "slash")]),
            attack(&[Subevent::Missed {
                attacker: entity(PLAYER),
                defender: entity(GOBLIN),
                cells: vec![p(3, 2)],
            }]),
            attack(&[Subevent::Blocked {
                attacker: entity(PLAYER),
                defender: entity(GOBLIN),
                cells: vec![p(3, 2)],
            }]),
            attack(&[hit(entity(GOBLIN))]),
            attack(&[]),
            ability(
                &[
                    damage(entity(GOBLIN), 4, "blunt"),
                    status(entity(GOBLIN), "Status_Staggered"),
                    used("Ability_ShieldBash", entity(GOBLIN)),
                ],
                Some("Ability_ShieldBash"),
                entity(GOBLIN),
            ),
            ability(
                &[Subevent::WindupStarted {
                    actor: entity(PLAYER),
                    ability: "Ability_ShieldBash".to_string(),
                    target: entity(GOBLIN),
                    cells: vec![p(2, 2), p(3, 2)],
                }],
                None,
                entity(GOBLIN),
            ),
            ability(
                &[Subevent::WindupCompleted {
                    actor: entity(PLAYER),
                    ability: "Ability_ShieldBash".to_string(),
                    target: entity(GOBLIN),
                    cells: vec![p(2, 2), p(3, 2)],
                }],
                None,
                entity(GOBLIN),
            ),
            ability(
                &[Subevent::WindupInterrupted {
                    actor: entity(PLAYER),
                    ability: "Ability_ShieldBash".to_string(),
                    reason: "staggered".to_string(),
                    cells: vec![p(2, 2)],
                }],
                None,
                entity(GOBLIN),
            ),
            ability(
                &[Subevent::WindupCancelled {
                    actor: entity(PLAYER),
                    ability: "Ability_ShieldBash".to_string(),
                    reason: String::new(),
                    cells: vec![p(2, 2)],
                }],
                None,
                entity(GOBLIN),
            ),
            ability(
                &[
                    damage(entity(GOBLIN), 4, "slash"),
                    Subevent::Damage {
                        target: entity(RAT),
                        amount: 3,
                        dtype: "slash".to_string(),
                        cells: vec![p(3, 3)],
                    },
                    status(entity(RAT), "Status_Blinded"),
                    used("Ability_SweepingCut", entity(GOBLIN)),
                ],
                None,
                entity(GOBLIN),
            ),
            ability(
                &[status(entity(PLAYER), "Status_Raised")],
                None,
                entity(PLAYER),
            ),
            // The heal/ward templates: applied plus wasted, and the absorb
            // step with the pool it leaves.
            ability(
                &[
                    used("Ability_Mend", entity(PLAYER)),
                    heal(entity(PLAYER), 8, 5),
                ],
                Some("Ability_Mend"),
                entity(PLAYER),
            ),
            attack(&[hit(entity(GOBLIN)), ward(entity(GOBLIN), 4, 0)]),
            project_resolution(&[ward(entity(PLAYER), 3, 9)], entity(PLAYER), true),
        ];

        let mut checked = 0;
        for message in cases.into_iter().flatten() {
            for ch in message.text.chars() {
                assert!(
                    ch.is_ascii_graphic() || ch == ' ',
                    "{ch:?} in {:?} is not printable ASCII",
                    message.text
                );
                assert_ne!(
                    atlas.slot(ch),
                    0,
                    "{ch:?} in {:?} has no atlas bitmap, so it would draw as the \
                     unknown square",
                    message.text
                );
            }
            checked += 1;
        }
        assert_eq!(checked, 15, "every player template is covered");
    }
}
