//! The player-facing message channel: a typed, ordered projection kept beside
//! the raw diagnostic stream.
//!
//! A [`Sim`](crate::sim::Sim) carries two independent ordered collections:
//!
//! * the **raw** log (`Sim::log`) — one line per event, `EVENT ...` / `CMD ...`
//!   / `SCRIPT ...`, deterministic and byte-for-byte stable. It is the replay
//!   seed and the dev-console record, and its consumers (headless transcript,
//!   golden files, console panel) read it exactly as before;
//! * the **player** channel (this module) — the same events rendered for a
//!   human: a category, a sentence, and the typed participants it is about.
//!
//! The two never touch. Appending to the player channel cannot reorder, rewrite
//! or renumber a raw line, because it appends to a different `Vec` and nothing
//! in the raw path reads it. That separation is what lets a later projection
//! (combat and ability wording, suppression policy) change what the player
//! reads without moving the replay format a single byte.
//!
//! The seam is narrow on purpose: [`PlayerLog::push`] appends one message and
//! returns its index, [`PlayerLog::messages`] reads the whole ordered run, and
//! [`PlayerLog::since`] reads only the tail a redraw has not consumed yet.
//! Messages are built from typed event data — actor and target are stable
//! entity ids with the name resolved at append time — never by scraping an
//! `EVENT`/`CMD` string prefix.
//!
//! The channel is presentation state: it is rebuilt from events, it is never
//! saved, and the save format does not mention it. A loaded world starts with
//! an empty channel.

use hecs::Entity;

use crate::scripting::entity_to_id;

/// The name rendered for a participant whose content carried none, so a
/// projection never prints a bare id or a blank name.
pub const UNNAMED_ACTOR: &str = "someone";

/// What a player message is about. The category is what a later projection and
/// the message panel filter on — it is a closed native enum, never data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MessageKind {
    /// Attack resolution: hit, miss, block, damage.
    Combat,
    /// Ability use and the telegraphed wind-up lifecycle.
    Ability,
    /// A status effect applied, stacked, or expired.
    Status,
    /// A move that happened, or one that was refused.
    Movement,
    /// Experience, a level crossing, a rank purchase.
    Progression,
    /// The game speaking about itself (zone entry, saves, console replies).
    System,
}

impl MessageKind {
    /// The stable lowercase label, for compact readouts and tests. Never shown
    /// as prose; the rendered sentence is the message text.
    pub fn label(self) -> &'static str {
        match self {
            MessageKind::Combat => "combat",
            MessageKind::Ability => "ability",
            MessageKind::Status => "status",
            MessageKind::Movement => "movement",
            MessageKind::Progression => "progression",
            MessageKind::System => "system",
        }
    }
}

/// A typed participant of a player message: the stable entity id the sim
/// already uses for wiring, plus the display name resolved when the message was
/// appended. Keeping the id means a later projection can group, compare or
/// re-word messages about the same actor without re-reading any raw line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActorRef {
    /// The deterministic entity id (`entity_to_id`), the same value scripts see.
    pub id: u64,
    /// The display name, or `None` when the content has none for this entity.
    pub name: Option<String>,
}

impl ActorRef {
    /// A participant with a name. A blank or whitespace-only name is normalized
    /// to `None`, so [`Self::display_name`] always has a fallback.
    pub fn new(id: u64, name: impl Into<String>) -> Self {
        let name = name.into();
        let name = name.trim();
        Self {
            id,
            name: (!name.is_empty()).then(|| name.to_string()),
        }
    }

    /// A participant whose content carries no name.
    pub fn unnamed(id: u64) -> Self {
        Self { id, name: None }
    }

    /// The live entity this participant refers to, by its stable id.
    pub fn from_entity(entity: Entity, name: impl Into<String>) -> Self {
        Self::new(entity_to_id(entity), name)
    }

    /// The name to render: the resolved name, else [`UNNAMED_ACTOR`].
    pub fn display_name(&self) -> &str {
        self.name.as_deref().unwrap_or(UNNAMED_ACTOR)
    }
}

/// One player-facing message: its category, the sentence a player reads, and
/// the typed participants it is about (either may be absent — a zone-entry
/// line is about no entity at all).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerMessage {
    pub kind: MessageKind,
    /// The rendered sentence. Kept verbatim: an empty or whitespace-only text
    /// is stored as written — suppressing blank lines is a rendering policy
    /// that belongs to the consumer, not to the record.
    pub text: String,
    /// The actor the message is about, when there is one.
    pub actor: Option<ActorRef>,
    /// The target of the message (the defender of an attack, the teacher of a
    /// rank purchase), when there is one.
    pub target: Option<ActorRef>,
}

impl PlayerMessage {
    /// A message about no particular entity.
    pub fn new(kind: MessageKind, text: impl Into<String>) -> Self {
        Self {
            kind,
            text: text.into(),
            actor: None,
            target: None,
        }
    }

    /// Attach the acting participant.
    pub fn with_actor(mut self, actor: ActorRef) -> Self {
        self.actor = Some(actor);
        self
    }

    /// Attach the target participant.
    pub fn with_target(mut self, target: ActorRef) -> Self {
        self.target = Some(target);
        self
    }

    /// Whether the rendered text carries nothing but whitespace.
    pub fn is_text_blank(&self) -> bool {
        self.text.trim().is_empty()
    }
}

/// The ordered player-message channel. Append-only and empty until a projection
/// populates it; insertion order *is* causal order, so iteration is
/// deterministic for a fixed event sequence.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlayerLog {
    messages: Vec<PlayerMessage>,
}

impl PlayerLog {
    /// An empty channel.
    pub fn new() -> Self {
        Self {
            messages: Vec::new(),
        }
    }

    /// How many messages the channel holds.
    pub fn len(&self) -> usize {
        self.messages.len()
    }

    /// Whether the channel holds nothing yet (true for every simulation until a
    /// projection appends its first message).
    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }

    /// Every message, oldest first.
    pub fn messages(&self) -> &[PlayerMessage] {
        &self.messages
    }

    /// The newest message, if any.
    pub fn last(&self) -> Option<&PlayerMessage> {
        self.messages.last()
    }

    /// Append one message and return the index it was stored at. Appending is
    /// the only mutation: the index is stable for the life of the channel, so a
    /// reader can remember it and ask for [`Self::since`] next redraw.
    pub fn push(&mut self, message: PlayerMessage) -> usize {
        let index = self.messages.len();
        self.messages.push(message);
        index
    }

    /// The convenience append for a message with no typed participants.
    pub fn push_text(&mut self, kind: MessageKind, text: impl Into<String>) -> usize {
        self.push(PlayerMessage::new(kind, text))
    }

    /// Every message from `index` on. An index past the end yields an empty
    /// slice (a stale cursor is safe), so a reader never needs to bounds-check.
    pub fn since(&self, index: usize) -> &[PlayerMessage] {
        let start = index.min(self.messages.len());
        &self.messages[start..]
    }

    /// Drop every message (a fresh run or a reload rebuilds the channel).
    pub fn clear(&mut self) {
        self.messages.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_index(log: &PlayerLog, needle: &str) -> usize {
        log.messages()
            .iter()
            .position(|m| m.text.contains(needle))
            .unwrap_or_else(|| panic!("no message containing {needle:?}"))
    }

    #[test]
    fn a_new_channel_is_empty() {
        let log = PlayerLog::new();
        assert!(log.is_empty());
        assert_eq!(log.len(), 0);
        assert!(log.messages().is_empty());
        assert!(log.last().is_none());
        assert_eq!(log, PlayerLog::default());
    }

    #[test]
    fn append_keeps_insertion_order_and_stable_indices() {
        let mut log = PlayerLog::new();
        let a = log.push_text(MessageKind::Combat, "You hit the goblin.");
        let b = log.push_text(MessageKind::Combat, "The goblin hits you.");
        let c = log.push_text(MessageKind::System, "You enter the caves.");
        assert_eq!((a, b, c), (0, 1, 2), "indices follow append order");
        assert_eq!(log.len(), 3);
        let texts: Vec<&str> = log.messages().iter().map(|m| m.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "You hit the goblin.",
                "The goblin hits you.",
                "You enter the caves."
            ],
            "iteration is append order, never sorted or rewritten"
        );
        assert_eq!(text_index(&log, "enter"), 2);
        assert_eq!(log.last().unwrap().kind, MessageKind::System);
    }

    #[test]
    fn kinds_have_stable_labels() {
        assert_eq!(MessageKind::Combat.label(), "combat");
        assert_eq!(MessageKind::Ability.label(), "ability");
        assert_eq!(MessageKind::Status.label(), "status");
        assert_eq!(MessageKind::Movement.label(), "movement");
        assert_eq!(MessageKind::Progression.label(), "progression");
        assert_eq!(MessageKind::System.label(), "system");
    }

    #[test]
    fn a_message_carries_typed_participants() {
        let msg = PlayerMessage::new(MessageKind::Ability, "You bash the goblin.")
            .with_actor(ActorRef::new(7, "You"))
            .with_target(ActorRef::new(9, "goblin"));
        assert_eq!(msg.kind, MessageKind::Ability);
        assert_eq!(msg.actor.as_ref().unwrap().id, 7);
        assert_eq!(msg.actor.as_ref().unwrap().display_name(), "You");
        assert_eq!(msg.target.as_ref().unwrap().display_name(), "goblin");
        assert!(!msg.is_text_blank());
    }

    #[test]
    fn unnamed_and_blank_participants_fall_back() {
        // No name at all.
        let unnamed = ActorRef::unnamed(4);
        assert_eq!(unnamed.name, None);
        assert_eq!(unnamed.display_name(), UNNAMED_ACTOR);
        // A name that is only whitespace normalizes to "no name".
        let blank = ActorRef::new(5, "   ");
        assert_eq!(blank.name, None);
        assert_eq!(blank.display_name(), UNNAMED_ACTOR);
        // A padded name is trimmed, not dropped.
        let padded = ActorRef::new(6, "  goblin  ");
        assert_eq!(padded.display_name(), "goblin");
        // A message about nobody is a valid message.
        let msg = PlayerMessage::new(MessageKind::System, "You rest.");
        assert!(msg.actor.is_none() && msg.target.is_none());
    }

    #[test]
    fn empty_and_blank_text_is_kept_as_written() {
        let mut log = PlayerLog::new();
        log.push(PlayerMessage::new(MessageKind::Combat, ""));
        log.push(PlayerMessage::new(MessageKind::Combat, "   "));
        assert_eq!(log.len(), 2, "the record never drops content silently");
        assert!(log.messages()[0].is_text_blank());
        assert!(log.messages()[1].is_text_blank());
        assert!(
            log.messages().iter().all(|m| m.actor.is_none()),
            "an unattributed message stays unattributed"
        );
    }

    #[test]
    fn since_reads_the_unconsumed_tail_and_clamps() {
        let mut log = PlayerLog::new();
        log.push_text(MessageKind::Movement, "You step east.");
        let cursor = log.len();
        log.push_text(MessageKind::Combat, "You hit the goblin.");
        log.push_text(MessageKind::Status, "The goblin is staggered.");
        assert_eq!(log.since(cursor).len(), 2);
        assert_eq!(log.since(cursor)[0].text, "You hit the goblin.");
        assert!(log.since(log.len()).is_empty(), "nothing new");
        assert!(log.since(usize::MAX).is_empty(), "a stale cursor is safe");
        assert_eq!(log.since(0), log.messages(), "from zero is the whole run");
    }

    #[test]
    fn clear_empties_the_channel() {
        let mut log = PlayerLog::new();
        log.push_text(MessageKind::System, "You enter the caves.");
        assert!(!log.is_empty());
        log.clear();
        assert!(log.is_empty());
        assert_eq!(log.push_text(MessageKind::System, "next"), 0);
    }
}
