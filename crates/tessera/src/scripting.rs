//! Script integration: bridge the `tessera-script` host's [`WorldAccess`] to
//! the live sim broker, and drive script handlers from within the native event
//! bus.
//!
//! The broker is shared via `Arc<RwLock<EntityBroker>>` (the same handle the
//! [`SimContext`] was built with), so script snapshots and native handlers
//! observe the *same* live entity state — the "one dispatch path" seam.
//! Entity ids cross the boundary as `Entity::to_bits.get` values
//! and are recovered with [`hecs::Entity::from_bits`], so no side table is
//! needed.
//!
//! The world slice adds a **shared sim snapshot** ([`SharedSim`]) the native
//! sim populates after construction (zone, scheduler, player id, player-turn
//! clock, blueprint world). The script bridge holds it and both implements the
//! `WorldAccess` apply seam (`set_part`, `spawn_at`, ...) and publishes a
//! [`tessera_script::WorldRead`] handle into every `engine.*` closure, so
//! scripts answer map/nav queries with one native call each — the "no map
//! loops in scripts" rule. Everything is a pure read returning owned data; no
//! borrow of the world crosses into Luau (the value boundary).
//!
//! Script-declared schemas are registered into the host's own registry at
//! script load (via `engine.define_part`); this module additionally mirrors
//! every host-registered script part into the [`World`] registry so that
//! blueprint `parts.<ScriptPart>` keys validate against the same registry the
//! loader checks (this is a hard ordering requirement: the world registry must
//! know `Charge` before `zapper.toml`'s `parts.Charge` is validated).

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use anyhow::Result;
use hecs::Entity;
use tessera_core::ecs::{EntityBroker, Part, PartTypeId};
use tessera_core::events::Health;
use tessera_core::kinds::TuningValue;
use tessera_core::script_part::{PartValue, ScriptPart};
use tessera_core::turns::Scheduler;
use tessera_core::world::World;
use tessera_core::zone::Zone;
use tessera_script::{HostRng, ScriptError, ScriptHost, WorldAccess, WorldRead};

/// Typed work queued across the script/simulation boundary when a caller
/// cannot dispatch synchronously (for example while the scheduler lock is held
/// during a turn, or during a `set_part` pending write that lacks a
/// [`tessera_core::events::SimContext`]).
///
/// The simulation has two deferred-flush tiers:
/// 1. **Intra-dispatch (depth 0):** `SimContext` flushes its own
///    `pending_recompute` and `pending_status` queues before returning.
/// 2. **Post-dispatch / post-unlock:** `SharedSim` holds this single FIFO queue
///    so `Sim` drains recomputes at turn boundaries and forwards `Death` only
///    after releasing the `scheduler` lock (avoiding re-entrant locking when
///    respawn/despawn handlers mutate the scheduler).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeferredEvent {
    Death(u64),
    RecomputeDerived(u64),
    RecomputeAbilities(u64),
}

/// Live, shared simulation state both the native sim and the script bridge's
/// read/apply impls reference. Populated by [`crate::sim::Sim`] after it is
/// built (the zone, scheduler and player are not known earlier), except for
/// `world`, which the loader sets once blueprints are ready.
///
/// All fields are interior-mutable (`AtomicU64` / `RwLock`) so the state is
/// cheaply shared as an `Arc` between the host's writer box and the `WorldRead`
/// handle published into engine closures.
///
/// # Lock ordering
/// Never hold the `scheduler` mutex while calling `ctx.dispatch`,
/// `host.dispatch`, or [`ScriptBridge::drain_deaths`]: scripted death/respawn
/// handlers re-acquire `scheduler` through `spawn_at`/`despawn`.
pub struct SharedSim {
    /// The zone currently simulated (read-only after load).
    zone: RwLock<Option<Zone>>,
    /// The sim's energy-clock scheduler, shared so a `spawn_at` actor with
    /// `ActorEnergy` lands on the *same* schedule the sim drives.
    scheduler: RwLock<Option<Arc<Mutex<Scheduler>>>>,
    /// The demo player's entity id, as script-facing bits (0 = none).
    player: AtomicU64,
    /// The sim's player-turn clock (increments once per submitted player
    /// action, cancelled or not).
    player_turns: AtomicU64,
    /// Script-facing id of the world-state singleton entity (the respawn /
    /// policy anchor scripts read and write parts on it), 0 = not installed.
    world_state: AtomicU64,
    /// The blueprint `World` used to resolve and stamp `engine.spawn_at`.
    world: RwLock<Option<Arc<World>>>,
    /// Script-facing entity id -> real broker entity bits. `engine.spawn_at`
    /// hands a script a host-assigned id; the actual entity is created by the
    /// broker at its own sequential low id (hecs ids are bounded and can't be
    /// forced high), so reads translate through this map. Deterministic
    /// (`BTreeMap`).
    script_entities: RwLock<BTreeMap<u64, u64>>,
    /// Single FIFO queue of cross-boundary deferred work (deaths observed
    /// while a scheduler turn held its lock, and script-triggered stat/skill
    /// recomputes queued from `set_part`). Replaced three separate queues so
    /// drain points share one mutex and one typed representation.
    deferred: Mutex<Vec<DeferredEvent>>,
    /// Whether a `rules/stats.luau` handler was registered by the engine at
    /// install time (the fail-closed spawn gate; set by the sim, read by the
    /// scripted spawn path which has no host access).
    stats_armed: AtomicBool,
}

#[allow(dead_code)] // exported seams (stats_armed/scheduler accessors)
impl SharedSim {
    pub fn new() -> Self {
        Self::default()
    }

    /// Push a typed deferred event onto the shared FIFO queue.
    pub fn push_deferred(&self, ev: DeferredEvent) {
        self.deferred
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(ev);
    }

    /// Drain only the queued items matching `extract`, preserving FIFO order
    /// for both extracted items and items left in the queue for another phase.
    fn drain_matching(&self, mut extract: impl FnMut(DeferredEvent) -> Option<u64>) -> Vec<u64> {
        let mut queue = self.deferred.lock().unwrap_or_else(|p| p.into_inner());
        let mut out = Vec::new();
        let mut kept = Vec::new();
        for ev in queue.drain(..) {
            if let Some(id) = extract(ev) {
                out.push(id);
            } else {
                kept.push(ev);
            }
        }
        *queue = kept;
        out
    }

    /// Queue a script-facing entity id for a `RecomputeDerived` dispatch once
    /// the current dispatch returns (the scripted `set_part` write to
    /// `Attributes`/`Level` path).
    pub fn push_recompute(&self, id: u64) {
        self.push_deferred(DeferredEvent::RecomputeDerived(id));
    }

    /// Drain the queued recompute ids, in queue order (deterministic).
    pub fn drain_recompute(&self) -> Vec<u64> {
        self.drain_matching(|ev| match ev {
            DeferredEvent::RecomputeDerived(id) => Some(id),
            _ => None,
        })
    }

    /// Queue a script-facing entity id for an ability-cache rebuild.
    pub fn push_ability_recompute(&self, id: u64) {
        self.push_deferred(DeferredEvent::RecomputeAbilities(id));
    }

    /// Drain the queued ability-recompute ids, in queue order.
    pub fn drain_ability_recompute(&self) -> Vec<u64> {
        self.drain_matching(|ev| match ev {
            DeferredEvent::RecomputeAbilities(id) => Some(id),
            _ => None,
        })
    }

    /// Record whether the engine registered the stats rules handler at install
    /// time (the fail-closed spawn gate).
    pub fn set_stats_armed(&self, armed: bool) {
        self.stats_armed.store(armed, Ordering::Relaxed);
    }

    /// True when the engine's stats rules handler is registered (spawns of
    /// stat-ful entities fail closed when false, ).
    pub fn stats_armed(&self) -> bool {
        self.stats_armed.load(Ordering::Relaxed)
    }

    /// Set the pieces known only after the sim is constructed. `scheduler` is
    /// the *same* `Arc<Mutex<Scheduler>>` the sim drives, so scripted spawns
    /// register on the live clock.
    pub fn set_world_state(&self, zone: Zone, scheduler: Arc<Mutex<Scheduler>>, player: Entity) {
        *self.zone.write().unwrap_or_else(|p| p.into_inner()) = Some(zone);
        *self.scheduler.write().unwrap_or_else(|p| p.into_inner()) = Some(scheduler);
        self.player.store(entity_to_id(player), Ordering::Relaxed);
    }

    /// Install the blueprint `World` once it is loaded.
    pub fn set_world(&self, world: Arc<World>) {
        *self.world.write().unwrap_or_else(|p| p.into_inner()) = Some(world);
    }

    pub fn read_zone(&self) -> Zone {
        self.zone
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
            .unwrap_or_default()
    }

    /// The shared scheduler handle, if installed. Callers lock it to add or
    /// remove actors (the scripted spawn/despawn path).
    pub fn scheduler(&self) -> Option<Arc<Mutex<Scheduler>>> {
        self.scheduler
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn read_world(&self) -> Option<Arc<World>> {
        self.world.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Record a script-facing id -> real broker entity id mapping established
    /// by a successful scripted `spawn_at`.
    pub fn map_script_entity(&self, script_id: u64, real: u64) {
        self.script_entities
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert(script_id, real);
    }

    /// Remove a script id mapping when its real entity is despawned.
    pub fn unmap_script_entity(&self, script_id: u64) {
        self.script_entities
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&script_id);
    }

    /// Translate a script-facing entity id (one a script learned from
    /// `engine.spawn_at`) to the real broker entity, if it exists.
    pub fn resolve_script_entity(&self, script_id: u64) -> Option<Entity> {
        let mapped = self
            .script_entities
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(&script_id)
            .copied()?;
        Entity::from_bits(mapped)
    }

    pub fn player(&self) -> Option<u64> {
        let p = self.player.load(Ordering::Relaxed);
        (p != 0).then_some(p)
    }

    pub fn player_turns(&self) -> u64 {
        self.player_turns.load(Ordering::Relaxed)
    }

    pub fn set_player_turns(&self, n: u64) {
        self.player_turns.store(n, Ordering::Relaxed);
    }

    /// Install the script-facing id of the world-state singleton entity (the
    /// respawn anchor), set once at load wiring.
    pub fn set_world_state_id(&self, id: u64) {
        self.world_state.store(id, Ordering::Relaxed);
    }

    pub fn world_state(&self) -> Option<u64> {
        let w = self.world_state.load(Ordering::Relaxed);
        (w != 0).then_some(w)
    }

    /// Update the shared player id (used when a scripted `Player` respawn
    /// replaces the live player entity).
    pub fn set_player_id(&self, id: u64) {
        self.player.store(id, Ordering::Relaxed);
    }

    /// Queue a death for forwarding once the scheduler lock is released.
    pub fn push_death(&self, id: u64) {
        self.push_deferred(DeferredEvent::Death(id));
    }

    /// Drain the queued deaths (caller must not hold the scheduler lock).
    pub fn drain_deaths(&self) -> Vec<u64> {
        self.drain_matching(|ev| match ev {
            DeferredEvent::Death(id) => Some(id),
            _ => None,
        })
    }

    /// The current occupancy predicate over the shared broker: a `Position`
    /// part whose cell matches `(x, y)`.
    pub fn occupied(&self, broker: &EntityBroker, x: i32, y: i32) -> bool {
        broker
            .entities_with_part(tessera_core::events::PART_POSITION)
            .iter()
            .any(|e| {
                broker
                    .typed_part::<tessera_core::events::Position>(
                        *e,
                        &PartTypeId::new(tessera_core::events::PART_POSITION),
                    )
                    .map(|p| p.x == x && p.y == y)
                    .unwrap_or(false)
            })
    }
}

impl Default for SharedSim {
    fn default() -> Self {
        Self {
            zone: RwLock::new(None),
            scheduler: RwLock::new(None),
            player: AtomicU64::new(0),
            player_turns: AtomicU64::new(0),
            world_state: AtomicU64::new(0),
            world: RwLock::new(None),
            script_entities: RwLock::new(BTreeMap::new()),
            deferred: Mutex::new(Vec::new()),
            stats_armed: AtomicBool::new(false),
        }
    }
}

/// A [`WorldAccess`] over the live, shared broker + [`SharedSim`] snapshot.
/// Immutable reads lock the broker's read guard per call; mutations take the
/// write guard per call. No handles must be held across a call into the host
/// (value boundary).
#[derive(Clone)]
struct SimWorldAccess {
    broker: Arc<RwLock<EntityBroker>>,
    shared: Arc<SharedSim>,
}

impl SimWorldAccess {
    /// Serialize a part's visible fields into the plain `PartValue` form the
    /// host snapshot and `engine.get_part` consume. A scripted `ScriptPart`
    /// returns its closed field map; the demo's writable native part
    /// (`Health`) returns its `hp` field; the effect runtime's native
    /// parts expose read-only snapshots: `Charges` (max/recharge/charges)
    /// and `StatusEffects` (status id → skip-turn credit owed). Other native
    /// parts read as `None` (invisible to scripts in v1).
    fn serialize(part: &dyn Part) -> Option<BTreeMap<String, PartValue>> {
        if let Some(sp) = part.as_any().downcast_ref::<ScriptPart>() {
            return Some(sp.0.clone());
        }
        if let Some(h) = part.as_any().downcast_ref::<Health>() {
            return Some(BTreeMap::from([(
                "hp".to_string(),
                PartValue::Int(h.hp as i64),
            )]));
        }
        if let Some(a) = part
            .as_any()
            .downcast_ref::<tessera_core::effects::Abilities>()
        {
            return Some(BTreeMap::from([(
                "list".to_string(),
                PartValue::List(a.list.iter().map(|id| PartValue::Str(id.clone())).collect()),
            )]));
        }
        if let Some(pools) = part
            .as_any()
            .downcast_ref::<tessera_core::abilities::AbilityResources>()
        {
            let mut fields = BTreeMap::new();
            for (ability, state) in &pools.entries {
                for (key, value) in [
                    ("charges", state.charges),
                    ("max", state.max),
                    ("recharge", state.recharge),
                    ("acc_epoch", state.acc_epoch),
                    ("cd_until", state.cd_until),
                    ("granted_rank", state.granted_rank),
                ] {
                    fields.insert(format!("{ability}.{key}"), PartValue::Int(value));
                }
            }
            return Some(fields);
        }
        if let Some(skills) = part
            .as_any()
            .downcast_ref::<tessera_core::abilities::Skills>()
        {
            return Some(
                skills
                    .ranks
                    .iter()
                    .map(|(k, v)| (k.clone(), PartValue::Int(*v)))
                    .collect(),
            );
        }
        if let Some(p) = part
            .as_any()
            .downcast_ref::<tessera_core::progression::Progression>()
        {
            return Some(BTreeMap::from([
                ("xp".to_string(), PartValue::Int(p.xp)),
                ("skill_points".to_string(), PartValue::Int(p.skill_points)),
                ("attr_points".to_string(), PartValue::Int(p.attr_points)),
                ("study_tenths".to_string(), PartValue::Int(p.study_tenths)),
            ]));
        }
        if let Some(st) = part
            .as_any()
            .downcast_ref::<tessera_core::effects::StatusEffects>()
        {
            let mut fields: BTreeMap<String, PartValue> = st
                .skip_turn_map()
                .into_iter()
                .map(|(k, v)| (k, PartValue::Int(v)))
                .collect();
            // A mark carries its source in the instance `value` (the Challenge
            // policy reads the challenger's id back as `<status id>.value`).
            for status in st.statuses() {
                for instance in st.instances(status) {
                    if instance.value != 0 {
                        fields.insert(format!("{status}.value"), PartValue::Int(instance.value));
                    }
                }
            }
            return Some(fields);
        }
        if let Some(a) = part
            .as_any()
            .downcast_ref::<tessera_core::stats::Attributes>()
        {
            return Some(BTreeMap::from([
                ("might".to_string(), PartValue::Int(a.might)),
                ("agility".to_string(), PartValue::Int(a.agility)),
                ("toughness".to_string(), PartValue::Int(a.toughness)),
                ("will".to_string(), PartValue::Int(a.will)),
                ("intellect".to_string(), PartValue::Int(a.intellect)),
            ]));
        }
        if let Some(l) = part.as_any().downcast_ref::<tessera_core::stats::Level>() {
            return Some(BTreeMap::from([(
                "level".to_string(),
                PartValue::Int(l.level),
            )]));
        }
        if let Some(b) = part.as_any().downcast_ref::<tessera_core::stats::Bonuses>() {
            return Some(BTreeMap::from([
                ("accuracy".to_string(), PartValue::Int(b.accuracy)),
                ("dodge".to_string(), PartValue::Int(b.dodge)),
                ("ac".to_string(), PartValue::Int(b.ac)),
                ("damage_flat".to_string(), PartValue::Int(b.damage_flat)),
                ("block".to_string(), PartValue::Int(b.block)),
            ]));
        }
        if let Some(eq) = part
            .as_any()
            .downcast_ref::<tessera_core::items::Equipment>()
        {
            return Some(
                tessera_core::items::EquipmentSlot::ALL
                    .into_iter()
                    .map(|slot| {
                        (
                            slot.as_str().to_string(),
                            PartValue::Str(eq.slot(slot).to_string()),
                        )
                    })
                    .collect(),
            );
        }
        if let Some(inv) = part
            .as_any()
            .downcast_ref::<tessera_core::items::Inventory>()
        {
            return Some(BTreeMap::from([(
                "items".to_string(),
                PartValue::List(
                    inv.items
                        .iter()
                        .map(|id| PartValue::Str(id.clone()))
                        .collect(),
                ),
            )]));
        }
        if let Some(d) = part
            .as_any()
            .downcast_ref::<tessera_core::effects::Derived>()
        {
            return Some(
                d.values
                    .iter()
                    .map(|(k, v)| (k.clone(), PartValue::Int(*v)))
                    .collect(),
            );
        }
        None
    }

    /// Resolve an id the host/snapshot hands us to the live broker entity. A
    /// script-facing id from `spawn_at` maps through [`SharedSim`]; ordinary
    /// entity bits resolve directly.
    fn resolve(&self, id: u64) -> Option<Entity> {
        if let Some(e) = self.shared.resolve_script_entity(id) {
            return Some(e);
        }
        Entity::from_bits(id)
    }

    /// The cell of an entity, if it carries a `Position` part.
    fn cell_of(&self, entity: u64) -> Option<(i32, i32)> {
        let e = self.resolve(entity)?;
        let b = self.broker.read().unwrap_or_else(|p| p.into_inner());
        let pos = b.typed_part::<tessera_core::events::Position>(
            e,
            &PartTypeId::new(tessera_core::events::PART_POSITION),
        )?;
        Some((pos.x, pos.y))
    }
}

impl WorldAccess for SimWorldAccess {
    fn try_entity(&self, entity: u64) -> bool {
        let Some(e) = self.resolve(entity) else {
            return false;
        };
        self.broker
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .is_alive(e)
    }

    fn snapshot_part(&self, entity: u64, part: &str) -> Option<BTreeMap<String, PartValue>> {
        let e = self.resolve(entity)?;
        let id = PartTypeId::new(part);
        let p = self.broker.read().unwrap_or_else(|p| p.into_inner());
        let part_obj = p.part_map(e)?.get(&id)?;
        Self::serialize(part_obj)
    }

    fn entity_parts(&self, entity: u64) -> Vec<String> {
        let Some(e) = self.resolve(entity) else {
            return Vec::new();
        };
        let p = self.broker.read().unwrap_or_else(|p| p.into_inner());
        p.part_map(e)
            .map(|m| m.names().map(|n| n.to_string()).collect())
            .unwrap_or_default()
    }

    fn apply_set_part(
        &mut self,
        entity: u64,
        name: &str,
        fields: BTreeMap<String, PartValue>,
    ) -> Result<(), ScriptError> {
        let e = self
            .resolve(entity)
            .ok_or(ScriptError::UnknownEntity { entity })?;
        let mut b = self.broker.write().unwrap_or_else(|p| p.into_inner());
        let id = PartTypeId::new(name);
        if let Some(sp) = b.typed_part_mut::<ScriptPart>(e, &id) {
            sp.0 = fields;
            return Ok(());
        }
        if name == tessera_core::events::PART_HEALTH {
            if let Some(h) = b.typed_part_mut::<Health>(e, &id) {
                if let Some(PartValue::Int(hp)) = fields.get("hp") {
                    h.hp = (*hp).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
                }
                return Ok(());
            }
            return Err(ScriptError::ImmutablePart {
                entity,
                name: name.to_string(),
            });
        }
        // stats stat parts: a scripted write to `Attributes`/`Level` mutates the
        // typed part (whole-part replace) and queues a recompute —
        // this is the declared "write to Attributes/Level" dirtying event
        // . Bounds stay native load-time invariants; an
        // out-of-range write fails closed here just like a bad load.
        if name == tessera_core::stats::PART_ATTRIBUTES {
            use tessera_core::stats::{ATTRIBUTE_MAX, ATTRIBUTE_MIN, Attributes as Attrs};
            let get = |key: &str, fallback: i64| -> Result<i64, ScriptError> {
                match fields.get(key) {
                    None => Ok(fallback),
                    Some(PartValue::Int(v)) => Ok(*v),
                    Some(_) => Err(ScriptError::Internal(format!(
                        "attribute '{key}' must be an integer"
                    ))),
                }
            };
            let attrs = Attrs {
                might: get("might", 10)?,
                agility: get("agility", 10)?,
                toughness: get("toughness", 10)?,
                will: get("will", 10)?,
                intellect: get("intellect", 10)?,
            };
            for (key, value) in [
                ("might", attrs.might),
                ("agility", attrs.agility),
                ("toughness", attrs.toughness),
                ("will", attrs.will),
                ("intellect", attrs.intellect),
            ] {
                if !(ATTRIBUTE_MIN..=ATTRIBUTE_MAX).contains(&value) {
                    return Err(ScriptError::Internal(format!(
                        "attribute '{key}' must be in [{ATTRIBUTE_MIN}, {ATTRIBUTE_MAX}], wrote {value}"
                    )));
                }
            }
            b.insert_part(e, id.clone(), Box::new(attrs))
                .map_err(|er| ScriptError::Internal(format!("set_part Attributes: {er}")))?;
            self.shared.push_recompute(entity);
            return Ok(());
        }
        if name == tessera_core::stats::PART_LEVEL {
            use tessera_core::stats::{LEVEL_MAX, LEVEL_MIN, Level as Lvl};
            let level = match fields.get("level") {
                None => 1,
                Some(PartValue::Int(v)) => *v,
                Some(_) => return Err(ScriptError::Internal("level must be an integer".into())),
            };
            if !(LEVEL_MIN..=LEVEL_MAX).contains(&level) {
                return Err(ScriptError::Internal(format!(
                    "level must be in [{LEVEL_MIN}, {LEVEL_MAX}], wrote {level}"
                )));
            }
            b.insert_part(e, id.clone(), Box::new(Lvl { level }))
                .map_err(|er| ScriptError::Internal(format!("set_part Level: {er}")))?;
            self.shared.push_recompute(entity);
            return Ok(());
        }
        // The combat cache: written only by the rules script, validated here
        // with the same fail-closed rules as the derived cache (non-integer
        // fields and unknown damage types are errors).
        if name == tessera_core::combat::PART_COMBAT {
            let combat = tessera_core::combat::Combat::from_fields(fields)
                .map_err(|msg| ScriptError::Internal(format!("Combat write rejected: {msg}")))?;
            b.insert_part(e, id.clone(), Box::new(combat))
                .map_err(|er| ScriptError::Internal(format!("set_part Combat: {er}")))?;
            return Ok(());
        }
        // The derived cache: the rules script's single write path. Built
        // through `Derived::from_values`, which validates every key against
        // the closed stat vocabulary (unknown/reserved keys fail closed).
        if name == tessera_core::effects::PART_DERIVED {
            let mut values = std::collections::BTreeMap::new();
            for (key, value) in fields {
                match value {
                    PartValue::Int(v) => {
                        values.insert(key, v);
                    }
                    other => {
                        return Err(ScriptError::Internal(format!(
                            "Derived values must be integers, wrote {other:?}"
                        )));
                    }
                }
            }
            let derived = tessera_core::effects::Derived::from_values(values)
                .map_err(|msg| ScriptError::Internal(format!("Derived write rejected: {msg}")))?;
            b.insert_part(e, id.clone(), Box::new(derived))
                .map_err(|er| ScriptError::Internal(format!("set_part Derived: {er}")))?;
            return Ok(());
        }
        // The ability-effective cache: written only by the ability rules
        // handler, validated natively when the write commits (unknown fields,
        // malformed keys and non-integer values fail closed).
        if name == tessera_core::abilities::PART_ABILITY_EFFECTIVE {
            let effective = tessera_core::abilities::AbilityEffective::from_fields(&fields)
                .map_err(|msg| {
                    ScriptError::Internal(format!("AbilityEffective write rejected: {msg}"))
                })?;
            b.insert_part(e, id.clone(), Box::new(effective))
                .map_err(|er| ScriptError::Internal(format!("set_part AbilityEffective: {er}")))?;
            return Ok(());
        }
        // Progression bookkeeping: a scripted write replaces the whole part
        // (bounded non-negative counters, fail closed). The native experience
        // commit reads and writes the same typed part.
        if name == tessera_core::progression::PART_PROGRESSION {
            let progression = tessera_core::progression::Progression::from_fields(&fields)
                .map_err(|msg| {
                    ScriptError::Internal(format!("Progression write rejected: {msg}"))
                })?;
            b.insert_part(e, id.clone(), Box::new(progression))
                .map_err(|er| ScriptError::Internal(format!("set_part Progression: {er}")))?;
            return Ok(());
        }
        // Skill ranks are build state: a scripted write replaces the whole rank
        // map (bounded ranks) and dirties the ability cache, because the rank
        // is the scaling base.
        if name == tessera_core::abilities::PART_SKILLS {
            let skills = tessera_core::abilities::Skills::from_fields(&fields)
                .map_err(|msg| ScriptError::Internal(format!("Skills write rejected: {msg}")))?;
            b.insert_part(e, id.clone(), Box::new(skills))
                .map_err(|er| ScriptError::Internal(format!("set_part Skills: {er}")))?;
            self.shared.push_ability_recompute(entity);
            return Ok(());
        }
        // Gear build state: a scripted write to `Equipment` replaces the whole
        // slot map (strings only, fixed slot vocabulary) and queues the same
        // recompute the console equip/unequip path dispatches. `Inventory` is
        // a whole-list replace. Ownership/hands invariants are enforced by the
        // equip seam, not by a raw build-state write (which is how a spawn
        // kit is authored).
        if name == tessera_core::items::PART_EQUIPMENT {
            let mut equipment = tessera_core::items::Equipment::default();
            for (key, value) in fields {
                let slot = tessera_core::items::EquipmentSlot::from_str(&key).ok_or_else(|| {
                    ScriptError::Internal(format!("unknown equipment slot '{key}'"))
                })?;
                match value {
                    PartValue::Str(id) => equipment.set(slot, id),
                    other => {
                        return Err(ScriptError::Internal(format!(
                            "equipment slot '{key}' must be a string, wrote {other:?}"
                        )));
                    }
                }
            }
            b.insert_part(e, id.clone(), Box::new(equipment))
                .map_err(|er| ScriptError::Internal(format!("set_part Equipment: {er}")))?;
            self.shared.push_recompute(entity);
            return Ok(());
        }
        if name == tessera_core::items::PART_INVENTORY {
            let mut inventory = tessera_core::items::Inventory::default();
            for (key, value) in fields {
                if key != "items" {
                    return Err(ScriptError::Internal(format!(
                        "unknown Inventory field '{key}'"
                    )));
                }
                match value {
                    PartValue::List(items) => {
                        for item in items {
                            match item {
                                PartValue::Str(id) => inventory.push(id),
                                other => {
                                    return Err(ScriptError::Internal(format!(
                                        "inventory items must be strings, wrote {other:?}"
                                    )));
                                }
                            }
                        }
                    }
                    other => {
                        return Err(ScriptError::Internal(format!(
                            "Inventory.items must be a list, wrote {other:?}"
                        )));
                    }
                }
            }
            b.insert_part(e, id.clone(), Box::new(inventory))
                .map_err(|er| ScriptError::Internal(format!("set_part Inventory: {er}")))?;
            return Ok(());
        }
        // Not a currently-held part: treat as a scripted upsert (the host
        // already validated against its schema).
        b.insert_part(e, id, Box::new(ScriptPart(fields)))
            .map_err(|er| ScriptError::Internal(format!("insert_part: {er}")))?;
        Ok(())
    }

    fn apply_spawn(&mut self, _id: u64, _blueprint: &str) -> Result<(), ScriptError> {
        // `engine.spawn()` (the earlier positionless spawn) has no defined
        // placement in the world slice; the positioned `engine.spawn_at` is
        // the real path.
        Err(ScriptError::Internal(
            "scripted spawn without a position is not wired; use engine.spawn_at(blueprint, x?, y?)".into(),
        ))
    }

    fn apply_spawn_at(
        &mut self,
        id: u64,
        blueprint: &str,
        x: Option<i32>,
        y: Option<i32>,
    ) -> Result<(), ScriptError> {
        let world = self
            .shared
            .read_world()
            .ok_or_else(|| ScriptError::Internal("no blueprint world loaded".into()))?;
        let entity = {
            let mut b = self.broker.write().unwrap_or_else(|p| p.into_inner());
            // Create a real broker entity (its own sequential low id — hecs ids
            // cannot be forced high) and stamp the blueprint onto it.
            let e = b.spawn();
            world
                .spawn_blueprint_at(blueprint, &mut b, e)
                .map_err(|er| ScriptError::Internal(format!("spawn_at '{blueprint}': {er}")))?;
            e
        };
        // Record the script-facing id -> real entity mapping so every read the
        // script performs on the id it was told resolves to this live entity.
        self.shared.map_script_entity(id, entity_to_id(entity));
        // A scripted `Player` respawn replaces the live player: keep the
        // shared player id in sync so `engine.player()` and the sim's
        // turn resolution follow the new entity (the old one is despawned by
        // the policy's Death handler first).
        if blueprint == "Player" {
            self.shared.set_player_id(entity_to_id(entity));
        }

        // Place the `Position` part: at the caller's cell, or a seeded random
        // walkable empty cell when none was given (the positionless spawn used
        // by respawn policy). A full-map fallback is `None`, which the caller
        // retries on the next player turn.
        if let (Some(x), Some(y)) = (x, y) {
            let mut b = self.broker.write().unwrap_or_else(|p| p.into_inner());
            b.insert_part(
                entity,
                tessera_core::events::PART_POSITION,
                Box::new(tessera_core::events::Position { x, y }),
            )
            .map_err(|er| ScriptError::Internal(format!("set_position: {er}")))?;
        } else {
            use tessera_core::path;
            let zone = self.shared.read_zone();
            let to = {
                let b = self.broker.read().unwrap_or_else(|p| p.into_inner());
                let occupied = |cx: i32, cy: i32| self.shared.occupied(&b, cx, cy);
                path::random_walkable_empty(&zone, &occupied, &mut new_spawn_rng(&zone.id))
            };
            if let Some(p) = to {
                let mut b = self.broker.write().unwrap_or_else(|p| p.into_inner());
                b.insert_part(
                    entity,
                    tessera_core::events::PART_POSITION,
                    Box::new(tessera_core::events::Position { x: p.x, y: p.y }),
                )
                .map_err(|er| ScriptError::Internal(format!("set_position: {er}")))?;
            }
        }
        // Fail-closed spawn : a stat-ful spawn without a
        // registered rules script is a spawn error — a formula-less stat is
        // an unrepresentable state, not a silently slow goblin.
        let statful = {
            let b = self.broker.read().unwrap_or_else(|p| p.into_inner());
            tessera_core::recompute::carries_attributes(&b, entity)
        };
        if statful && !self.shared.stats_armed.load(Ordering::SeqCst) {
            let _ = self.apply_despawn(id);
            return Err(ScriptError::Internal(format!(
                "spawn {blueprint}: entity carries parts.Attributes but no \
                 rules/stats.luau handler is registered (fail-closed)"
            )));
        }
        // Spawn completion dirtying: queue the recompute for this entity (the
        // sim dispatches it once the current dispatch returns).
        if statful {
            self.shared.push_recompute(id);
        }
        // Register with the scheduler if the new entity carries `ActorEnergy`
        // (spawning with an energy part makes it schedulable).
        {
            let b = self.broker.read().unwrap_or_else(|p| p.into_inner());
            if let Some(ae) = b.typed_part::<tessera_core::turns::ActorEnergy>(
                entity,
                &PartTypeId::new(tessera_core::turns::PART_ENERGY),
            ) && let Some(sched) = self
                .shared
                .scheduler
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .as_ref()
                && let Ok(mut s) = sched.lock()
            {
                s.add_actor(entity, ae.clone());
            }
        }
        Ok(())
    }

    fn apply_despawn(&mut self, entity: u64) -> Result<(), ScriptError> {
        let e = self
            .resolve(entity)
            .ok_or(ScriptError::UnknownEntity { entity })?;
        let mut b = self.broker.write().unwrap_or_else(|p| p.into_inner());
        b.despawn(e)
            .map_err(|er| ScriptError::Internal(format!("despawn: {er}")))?;
        // Keep the scheduler in lockstep: a despawned scheduled actor must not
        // remain on the clock.
        if let Some(sched) = self
            .shared
            .scheduler
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            && let Ok(mut s) = sched.lock()
        {
            s.remove_actor(e);
        }
        // Drop any script-facing alias for this entity.
        if self.shared.resolve_script_entity(entity).is_some() {
            self.shared.unmap_script_entity(entity);
        }
        Ok(())
    }
}

impl WorldRead for SimWorldAccess {
    fn map_size(&self) -> (u32, u32) {
        let z = self.shared.read_zone();
        (z.width as u32, z.height as u32)
    }

    fn is_walkable(&self, x: i32, y: i32) -> bool {
        self.shared.read_zone().is_walkable(x, y)
    }

    fn is_occupied(&self, x: i32, y: i32) -> bool {
        let b = self.broker.read().unwrap_or_else(|p| p.into_inner());
        self.shared.occupied(&b, x, y)
    }

    fn position(&self, entity: u64) -> Option<(i32, i32)> {
        self.cell_of(entity)
    }

    fn player(&self) -> Option<u64> {
        self.shared.player()
    }

    fn is_alive(&self, entity: u64) -> bool {
        self.try_entity(entity)
    }

    /// Authored cell tags: read from the live zone copy the bridge holds. The
    /// same query native targeting uses (`Zone::cell_tag`), bounds-safe.
    fn cell_tag(&self, x: i32, y: i32, tag: &str) -> bool {
        self.shared
            .read_zone()
            .cell_tag(tessera_core::events::Point::new(x, y), tag)
    }

    /// Native resource-invariant readiness for one granted ability: lazy
    /// accrual is folded in without mutating the pool, then the pool's own
    /// `ready` rule answers (charge available, no live cooldown).
    fn ability_ready(&self, entity: u64, ability: &str) -> bool {
        let Some(e) = self.resolve(entity) else {
            return false;
        };
        let now = match self.shared.scheduler() {
            Some(sched) => match sched.lock() {
                Ok(s) => s.ticks() as i64,
                Err(_) => return false,
            },
            None => return false,
        };
        let broker = self.broker.read().unwrap_or_else(|p| p.into_inner());
        let Some(pools) = broker.typed_part::<tessera_core::abilities::AbilityResources>(
            e,
            &PartTypeId::new(tessera_core::abilities::PART_ABILITY_RESOURCES),
        ) else {
            return false;
        };
        let Some(state) = pools.state(ability) else {
            return false;
        };
        if now < state.cd_until {
            return false;
        }
        if state.max <= 0 {
            return true;
        }
        if state.charges >= state.max {
            return true;
        }
        state.recharge > 0 && state.charges + (now - state.acc_epoch) / state.recharge > 0
    }

    /// Every placed entity, ascending: the dispatch snapshot's battlefield.
    /// `entities_with_part` is broker-ordered (hecs), so the result is sorted
    /// here to make the script-visible list order a declared contract.
    fn positioned_entities(&self) -> Vec<u64> {
        let broker = self.broker.read().unwrap_or_else(|p| p.into_inner());
        let mut ids: Vec<u64> = broker
            .entities_with_part(tessera_core::events::PART_POSITION)
            .into_iter()
            .map(|e| u64::from(e.to_bits()))
            .collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    fn distance(&self, a: u64, b: u64) -> Option<u32> {
        let (ax, ay) = self.cell_of(a)?;
        let (bx, by) = self.cell_of(b)?;
        use tessera_core::events::Point;
        Some(tessera_core::path::dist2(
            Point::new(ax, ay),
            Point::new(bx, by),
        ))
    }

    /// The viewer's authored sight radius: the `Sight` part is blueprint data,
    /// and the host clamps it, so widening or narrowing perception never needs
    /// a native change.
    fn sight_radius(&self, entity: u64) -> u32 {
        let Some(e) = self.resolve(entity) else {
            return tessera_core::fov::DEFAULT_SIGHT_RADIUS;
        };
        let broker = self.broker.read().unwrap_or_else(|p| p.into_inner());
        crate::sim::sight_radius_in(&broker, e)
    }

    /// One native line-of-sight query per decision: the same shadowcast the
    /// renderer's visible set is built from, evaluated against one cell.
    fn visible(&self, from: u64, x: i32, y: i32) -> bool {
        let Some((fx, fy)) = self.cell_of(from) else {
            return false;
        };
        let radius = self.sight_radius(from);
        let zone = self.shared.read_zone();
        tessera_core::fov::is_visible(
            &zone,
            tessera_core::events::Point::new(fx, fy),
            radius,
            tessera_core::events::Point::new(x, y),
        )
    }

    /// The per-target form: resolve the target's cell natively so a policy
    /// needs no coordinate plumbing, and fail closed when it has none.
    fn can_see(&self, from: u64, target: u64) -> bool {
        let Some((tx, ty)) = self.cell_of(target) else {
            return false;
        };
        self.visible(from, tx, ty)
    }

    /// The full derived visible set in the primitive's sorted `Point` order.
    fn visible_cells(&self, from: u64) -> Option<Vec<(i32, i32)>> {
        let (x, y) = self.cell_of(from)?;
        let radius = self.sight_radius(from);
        let zone = self.shared.read_zone();
        Some(
            tessera_core::fov::visible_cells(&zone, tessera_core::events::Point::new(x, y), radius)
                .into_iter()
                .map(|p| (p.x, p.y))
                .collect(),
        )
    }

    fn path(&self, from: u64, to: u64) -> Option<Vec<(i32, i32)>> {
        let (fx, fy) = self.cell_of(from)?;
        let (tx, ty) = self.cell_of(to)?;
        use tessera_core::events::Point;
        use tessera_core::path;
        let zone = self.shared.read_zone();
        let b = self.broker.read().unwrap_or_else(|p| p.into_inner());
        // Occupancy-aware A*: other actors are impassable (except the goal,
        // which stays reachable so the final step can bump an adjacent foe).
        // A blocker on the path therefore means wait or route around — never a
        // bump-attack on a packmate, and never a single-file queue in an open
        // room. The single-cell doorway still serializes the pack.
        let occupied = |cx: i32, cy: i32| self.shared.occupied(&b, cx, cy);
        path::path_avoiding(
            &zone,
            Point::new(fx, fy),
            Point::new(tx, ty),
            4096,
            &occupied,
        )
        .map(|pts| pts.into_iter().map(|p| (p.x, p.y)).collect())
    }

    fn nearest_walkable(&self, x: i32, y: i32) -> Option<(i32, i32)> {
        use tessera_core::path;
        let zone = self.shared.read_zone();
        let b = self.broker.read().unwrap_or_else(|p| p.into_inner());
        let occupied = |cx: i32, cy: i32| self.shared.occupied(&b, cx, cy);
        path::nearest_walkable_empty(&zone, &occupied, x, y).map(|p| (p.x, p.y))
    }

    fn random_walkable_tile(&self, rng: &mut HostRng) -> Option<(i32, i32)> {
        let zone = self.shared.read_zone();
        let b = self.broker.read().unwrap_or_else(|p| p.into_inner());
        let occupied = |cx: i32, cy: i32| self.shared.occupied(&b, cx, cy);
        let mut cells: Vec<(i32, i32)> = Vec::new();
        for y in 0..zone.height as i32 {
            for x in 0..zone.width as i32 {
                if zone.is_walkable(x, y) && !occupied(x, y) {
                    cells.push((x, y));
                }
            }
        }
        if cells.is_empty() {
            return None;
        }
        let idx = rng.below(cells.len() as u64) as usize;
        Some(cells[idx])
    }

    fn player_turns(&self) -> u64 {
        self.shared.player_turns()
    }

    fn zone_start(&self) -> Option<(i32, i32)> {
        Some((
            self.shared.read_zone().start.x,
            self.shared.read_zone().start.y,
        ))
    }

    fn world_state(&self) -> Option<u64> {
        self.shared.world_state()
    }

    fn tuning_table(&self, table: &str) -> Option<BTreeMap<String, TuningValue>> {
        let world = self.shared.read_world()?;
        world.tuning_values(table)
    }

    fn item_info(&self, id: &str) -> Option<tessera_core::items::ItemInfo> {
        let world = self.shared.read_world()?;
        tessera_core::items::item_info(&world, id)
    }

    fn ability_declaration(&self, id: &str) -> Option<tessera_core::abilities::AbilityDeclaration> {
        let world = self.shared.read_world()?;
        let lib = world.library().read().ok()?;
        tessera_core::abilities::ability_declaration(&lib, id)
    }
}

/// A deterministic seed for `engine.spawn_at(blueprint)` random placement.
/// Derives from the zone id string so two runs with the same pack place the
/// respawn on the same seeded cell (determinism: one seeded call, stable for a
/// zone). An entity's own per-entity AI stream is a later refinement; the base
/// contract here is "one seeded call, deterministic for a zone".
fn new_spawn_rng(zone_id: &str) -> tessera_core::rng::SimRng {
    let mut acc: u64 = 0x6a09_e667;
    for b in zone_id.bytes() {
        acc = acc
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .wrapping_add(b as u64);
    }
    tessera_core::rng::SimRng::from_seed(acc)
}

/// Owns the [`ScriptHost`] and its schema-sync to the [`World`] registry.
#[derive(Clone)]
pub struct ScriptBridge {
    /// The host is single-threaded (the sim drives it synchronously on one
    /// thread; mlua's `Lua` is not `Send`/`Sync`), so an `Rc` — not `Arc` —
    /// is the correct shared wrapper. Cloning the bridge shares the handle.
    pub host: Rc<Mutex<ScriptHost>>,
    /// The broker handle shared by every host world-access view.
    broker: Arc<RwLock<EntityBroker>>,
    /// The shared simulation snapshot the world access + reader reference.
    shared: Arc<SharedSim>,
}

impl ScriptBridge {
    /// Create the bridge over a shared broker. The host is empty until
    /// [`Self::load`] is called; the sim's world state is installed via
    /// [`Self::set_sim_world_state`] once the sim is built.
    pub fn new(broker: Arc<RwLock<EntityBroker>>) -> ScriptBridge {
        let shared = Arc::new(SharedSim::new());
        let wa = SimWorldAccess {
            broker: broker.clone(),
            shared: shared.clone(),
        };
        let read: Arc<dyn WorldRead> = Arc::new(wa.clone());
        let host = ScriptHost::with_reader(Box::new(wa), read.clone());
        ScriptBridge {
            host: Rc::new(Mutex::new(host)),
            broker,
            shared,
        }
    }

    /// Install the sim's live world state (zone, scheduler, player id) into the
    /// shared snapshot. `scheduler` is the same `Arc<Mutex<Scheduler>>` the sim
    /// drives. Called by the sim after construction; must precede any script
    /// dispatch that reads the map/nav API.
    pub fn set_sim_world_state(
        &self,
        zone: Zone,
        scheduler: Arc<Mutex<Scheduler>>,
        player: Entity,
    ) {
        self.shared.set_world_state(zone, scheduler, player);
    }

    /// Return the broker handle used by script world access.
    pub fn broker(&self) -> Arc<RwLock<EntityBroker>> {
        self.broker.clone()
    }

    /// Replace broker contents without changing the shared handle.
    pub fn replace_broker(&self, broker: EntityBroker) {
        *self.broker.write().unwrap_or_else(|p| p.into_inner()) = broker;
    }

    /// Install the blueprint `World` (once loaded) for `engine.spawn_at`.
    pub fn set_world(&self, world: Arc<World>) {
        self.shared.set_world(world);
    }

    /// The currently installed blueprint `World` (hot-reloadable; the native
    /// effect runtime resolves through its library, so reloads swap the
    /// definitions new applications see).
    pub fn world(&self) -> Option<Arc<World>> {
        self.shared.read_world()
    }

    /// Bump the shared player-turn clock (once per submitted player action).
    pub fn set_player_turns(&self, n: u64) {
        self.shared.set_player_turns(n);
    }

    /// The script-facing id of the installed world-state singleton entity.
    pub fn world_state_id(&self) -> Option<u64> {
        self.shared.world_state()
    }

    /// Install the world-state singleton entity (the respawn / policy anchor)
    /// into the shared snapshot. The demo creates this non-scheduled entity at
    /// load and the goblin policy reads/writes its parts through
    /// `engine.world_state()`.
    pub fn set_world_state_entity(&self, entity: Entity) {
        self.shared.set_world_state_id(entity_to_id(entity));
    }

    /// The current shared player entity id (as stored by the sim's
    /// `set_sim_world_state`, updated on player respawn).
    pub fn player_id(&self) -> Option<u64> {
        self.shared.player()
    }

    /// Queue a native `Death` observation to be forwarded to scripts once the
    /// scheduler lock is released (avoids re-entrant scheduler locking).
    pub fn push_death(&self, target: u64) {
        self.shared.push_death(target);
    }

    /// Forward every queued death to the script host (safe without the
    /// scheduler lock, since the respawn policy mutates the scheduler).
    pub fn drain_deaths(&self) {
        let deaths = self.shared.drain_deaths();
        for target in deaths {
            self.forward_death(target);
        }
    }

    /// Forward a native `Death` event (target entity id) to the script host so
    /// `engine.on("Death", ...)` handlers can react. Deterministic event
    /// dispatch, same value boundary as every other script dispatch. Passes
    /// the world-state singleton id as a param so it is in the handler's read
    /// snapshot (`engine.get_part` on the respawn anchor works).
    pub fn forward_death(&self, target: u64) {
        let host = self.host.clone();
        let ws = self.shared.world_state().map(|w| w as i64);
        let mut params = int_params(&[("target", target as i64)]);
        if let Some(w) = ws {
            params.push(("world_state", mlua::Value::Integer(w)));
        }
        let mut h = match host.lock() {
            Ok(h) => h,
            Err(_) => return,
        };
        let _ = h.dispatch("Death", target, &params);
    }

    /// Translate a script-facing entity id (returned by `engine.spawn_at`) to the
    /// live broker entity, if it exists. Used by tests and by the turn seam.
    pub fn resolve_script_entity(&self, script_id: u64) -> Option<Entity> {
        self.shared.resolve_script_entity(script_id)
    }

    /// Load one script (registers its `define_part` schemas + `engine.on`
    /// handlers). Fail-closed like the host.
    pub fn load(&self, script: &str, blueprint: &str, source: &str) -> Result<(), ScriptError> {
        let mut h = self
            .host
            .lock()
            .map_err(|e| ScriptError::Internal(format!("host lock: {e}")))?;
        h.load_script(script, blueprint, source)
    }

    /// Mirror every script-declared part schema from the host registry into the
    /// world registry (required *before* `World::load` so blueprint
    /// `parts.<Name>` validates). Deterministic (sorted names).
    pub fn sync_schemas(&self, world: &mut World) -> Result<(), anyhow::Error> {
        let h = self
            .host
            .lock()
            .map_err(|e| anyhow::anyhow!("host lock: {e}"))?;
        let reg = h
            .registry()
            .lock()
            .map_err(|e| anyhow::anyhow!("registry lock: {e}"))?;
        let names: Vec<PartTypeId> = reg
            .iter_storage()
            .filter(|(id, _)| reg.script_schema(id).is_some())
            .map(|(id, _)| id.clone())
            .collect();
        for name in names {
            if let Some(schema) = reg.script_schema(&name) {
                world
                    .register_script_part(schema.clone())
                    .map_err(|e| anyhow::anyhow!("registering scripted part {name}: {e}"))?;
            }
        }
        Ok(())
    }

    /// Access the wrapped host.
    #[allow(dead_code)] // documented host-handle accessor (the shared-sim seam)
    pub fn host(&self) -> &Rc<Mutex<ScriptHost>> {
        &self.host
    }

    /// True when a scripted handler is registered for `event` in the host
    /// (the engine's fail-closed spawn check — a stat-ful entity needs the
    /// `RecomputeDerived` rules handler, ).
    pub fn has_event_handler(&self, event: &str) -> bool {
        let h = self
            .host
            .lock()
            .map_err(|e| ScriptError::Internal(format!("host lock: {e}")))
            .expect("host lock");
        h.has_event_handler(event)
    }

    /// Record whether the stats rules handler is registered (the fail-closed
    /// spawn gate; mirrors `has_event_handler` into the shared state the
    /// scripted spawn path can read without touching the host).
    pub fn set_stats_armed(&self, armed: bool) {
        self.shared.set_stats_armed(armed);
    }

    /// Drain the scripted stat-write recompute queue (ids queued by pending
    /// `set_part` writes to `Attributes`/`Level`; the sim dispatches each).
    pub fn drain_recompute(&self) -> Vec<u64> {
        self.shared.drain_recompute()
    }

    /// Drain the scripted `Skills`-write ability-recompute queue.
    pub fn drain_ability_recompute(&self) -> Vec<u64> {
        self.shared.drain_ability_recompute()
    }
}

/// Convert a core entity to its script-facing u64 id (stable for a live
/// entity; matches what the `WorldAccess` recovers via `from_bits`).
pub fn entity_to_id(e: Entity) -> u64 {
    e.to_bits().get()
}

/// Build mlua `Value` params for [`ScriptHost::dispatch`] from integer fields
/// (the script surface passes entity ids and integer scalars as integers).
pub fn int_params<'a>(pairs: &[(&'a str, i64)]) -> Vec<(&'a str, mlua::Value)> {
    pairs
        .iter()
        .map(|(k, v)| (*k, mlua::Value::Integer(*v)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deferred_queue_drains_per_kind_in_fifo_order() {
        let shared = SharedSim::new();
        shared.push_recompute(1);
        shared.push_death(10);
        shared.push_ability_recompute(100);
        shared.push_recompute(2);
        shared.push_death(20);
        shared.push_ability_recompute(200);

        assert_eq!(shared.drain_deaths(), vec![10, 20]);
        assert_eq!(shared.drain_recompute(), vec![1, 2]);
        assert_eq!(shared.drain_ability_recompute(), vec![100, 200]);
        assert!(shared.drain_deaths().is_empty());
        assert!(shared.drain_recompute().is_empty());
        assert!(shared.drain_ability_recompute().is_empty());
    }
}
