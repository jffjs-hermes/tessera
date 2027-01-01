use std::sync::{Arc, RwLock};

use hecs::Entity;
use tessera_core::ecs::{EntityBroker, PartTypeId};
use tessera_core::events::{Health, PART_HEALTH, PART_POSITION, Point, Position, RecomputeDerived};
use tessera_core::save::{SaveData, SaveError, SaveHooks};
use tessera_core::turns::{ActorEnergy, BASE_SPEED, PART_ENERGY};
use tessera_core::world::World;

use crate::scripting::entity_to_id;

use super::Sim;
use super::handlers::drain_event_lines;

#[allow(dead_code)]
impl Sim {
    // ---- console/devtools support -------------------------------------
    //
    // Small public surfaces the headless console (`devtools/console.rs`)
    // executes against, added to satisfy the debug console contract without
    // leaking the whole broker/scheduler. Each returns a deterministic,
    // human-readable line the executor turns into a `CMD ...` event-log line.

    /// Read-only shared handle to the live broker (console reads: `print`,
    /// `entities`). The executor holds the read lock only for the duration of
    /// one command — it never spans turns or event dispatch.
    pub fn broker(&self) -> &Arc<RwLock<EntityBroker>> {
        &self.ctx.broker
    }

    /// The scheduler's current tick count (for `CMD ... tick=..` lines).
    pub fn ticks(&self) -> u64 {
        self.scheduler
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .ticks()
    }

    /// Append one deterministic event-log line (a `CMD ...` console line).
    pub fn log_push(&mut self, line: String) {
        self.log.push(line);
    }

    /// Spawn a blueprint into the live world at `at` (default: the zone start
    /// tile), stamp a `Position`, and schedule it as an actor if it carries an
    /// `ActorEnergy` part (console `spawn`). Fail-closed: unknown blueprint or
    /// a build error despawns the husk and returns the diagnostic, never a
    /// partial entity.
    pub fn spawn_blueprint_console(
        &mut self,
        world: &World,
        bp: &str,
        at: Option<(i32, i32)>,
    ) -> Result<hecs::Entity, String> {
        let (x, y) = at.unwrap_or((self.ctx.map.start.x, self.ctx.map.start.y));
        let entity = {
            let mut broker = self
                .ctx
                .broker
                .write()
                .map_err(|_| "broker poisoned".to_string())?;
            let e = world
                .spawn_blueprint(bp, &mut broker)
                .map_err(|e| e.to_string())?;
            broker
                .insert_part(
                    e,
                    PART_POSITION,
                    Box::new(Position::from_point(Point::new(x, y)))
                        as Box<dyn tessera_core::ecs::Part>,
                )
                .map_err(|e| e.to_string())?;
            e
        };
        // Fail-closed spawn : a stat-ful entity requires a
        // registered rules script — a formula-less stat is an
        // unrepresentable state, not a silently slow goblin.
        let statful = {
            let broker = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
            tessera_core::recompute::carries_attributes(&broker, entity)
        };
        if statful && !self.stats_armed {
            let _ = self.despawn_entity(entity);
            return Err(format!(
                "spawn {bp}: entity carries parts.Attributes but no rules/stats.luau \
                 handler is registered (fail-closed)"
            ));
        }
        let speed = self
            .ctx
            .broker
            .read()
            .map_err(|_| "broker poisoned".to_string())?
            .typed_part::<ActorEnergy>(entity, &PART_ENERGY.into())
            .map(|a| a.speed)
            .unwrap_or(BASE_SPEED);
        self.scheduler
            .lock()
            .map_err(|_| "scheduler poisoned".to_string())?
            .add_actor(entity, ActorEnergy::at_threshold(speed));
        // Spawn-after-stamp dirtying : the recompute lands the
        // cache (and the scheduler speed sync) before the next scheduled
        // action.
        let _ = self.ctx.dispatch(RecomputeDerived { entity });
        self.log.extend(drain_event_lines(&self.event_lines));
        Ok(entity)
    }

    /// Write a stat part directly (console `setpart`; debug mutation between
    /// turns). Only the persistent stat parts (`Attributes`/`Level`) are
    /// writable — this is the declared console dirtying path: a write to
    /// either dispatches `RecomputeDerived` so the cache reflects the new
    /// values before the next action . Bounds are the native
    /// load invariants; an out-of-range write fails closed.
    pub fn set_part_console(
        &mut self,
        entity: hecs::Entity,
        name: &str,
        fields: &std::collections::BTreeMap<String, i64>,
    ) -> Result<(), String> {
        use tessera_core::stats::{ATTRIBUTE_MAX, ATTRIBUTE_MIN, LEVEL_MAX, LEVEL_MIN};
        {
            let mut broker = self
                .ctx
                .broker
                .write()
                .map_err(|_| "broker poisoned".to_string())?;
            match name {
                tessera_core::stats::PART_ATTRIBUTES => {
                    let get = |key: &str| fields.get(key).copied().unwrap_or(10);
                    for (key, value) in [
                        ("might", get("might")),
                        ("agility", get("agility")),
                        ("toughness", get("toughness")),
                        ("will", get("will")),
                        ("intellect", get("intellect")),
                    ] {
                        if !(ATTRIBUTE_MIN..=ATTRIBUTE_MAX).contains(&value) {
                            return Err(format!(
                                "attribute '{key}' must be in [{ATTRIBUTE_MIN}, {ATTRIBUTE_MAX}], wrote {value}"
                            ));
                        }
                    }
                    broker
                        .insert_part(
                            entity,
                            tessera_core::stats::PART_ATTRIBUTES.to_string(),
                            Box::new(tessera_core::stats::Attributes {
                                might: get("might"),
                                agility: get("agility"),
                                toughness: get("toughness"),
                                will: get("will"),
                                intellect: get("intellect"),
                            }),
                        )
                        .map_err(|e| format!("setpart Attributes: {e}"))?;
                }
                tessera_core::stats::PART_LEVEL => {
                    let level = fields.get("level").copied().unwrap_or(1);
                    if !(LEVEL_MIN..=LEVEL_MAX).contains(&level) {
                        return Err(format!(
                            "level must be in [{LEVEL_MIN}, {LEVEL_MAX}], wrote {level}"
                        ));
                    }
                    broker
                        .insert_part(
                            entity,
                            tessera_core::stats::PART_LEVEL.to_string(),
                            Box::new(tessera_core::stats::Level { level }),
                        )
                        .map_err(|e| format!("setpart Level: {e}"))?;
                }
                other => {
                    return Err(format!(
                        "setpart: '{other}' is not writable; only Attributes/Level are"
                    ));
                }
            }
        }
        // The console dirtying path: recompute the cache immediately (the
        // values settle before the next scheduled action).
        let _ = self.ctx.dispatch(RecomputeDerived { entity });
        self.log.extend(drain_event_lines(&self.event_lines));
        Ok(())
    }

    /// Give one item blueprint id to the player's pack (console `give`).
    /// Capacity (`10 × Might`) is a native invariant: over-capacity pickups
    /// are refused with the load/capacity numbers, never silently dropped.
    pub fn give_console(
        &mut self,
        world: &World,
        entity: Entity,
        item_id: &str,
    ) -> Result<String, String> {
        let might = {
            let broker = self
                .ctx
                .broker
                .read()
                .map_err(|_| "broker poisoned".to_string())?;
            broker
                .typed_part::<tessera_core::stats::Attributes>(
                    entity,
                    &PartTypeId::new(tessera_core::stats::PART_ATTRIBUTES),
                )
                .map(|a| a.might)
                .unwrap_or(10)
        };
        let mut broker = self
            .ctx
            .broker
            .write()
            .map_err(|_| "broker poisoned".to_string())?;
        let mut inventory = broker
            .typed_part::<tessera_core::items::Inventory>(
                entity,
                &PartTypeId::new(tessera_core::items::PART_INVENTORY),
            )
            .cloned()
            .unwrap_or_default();
        tessera_core::items::give(&mut inventory, might, item_id, world)
            .map_err(|e| e.to_string())?;
        broker
            .insert_part(
                entity,
                tessera_core::items::PART_INVENTORY.to_string(),
                Box::new(inventory.clone()),
            )
            .map_err(|e| format!("give {item_id}: {e}"))?;
        Ok(format!(
            "gave {item_id}  pack {}/{}",
            tessera_core::items::inventory_weight(&inventory, world),
            tessera_core::items::pack_capacity(might)
        ))
    }

    /// Move an owned item into a slot (console `equip`). Dispatches the same
    /// `RecomputeDerived` the stat writes dispatch — the gear dirtying event —
    /// so the cache (and the scheduler speed) settles before the next action.
    pub fn equip_console(
        &mut self,
        world: &World,
        entity: Entity,
        item_id: &str,
        slot: Option<&str>,
    ) -> Result<String, String> {
        let slot = match slot {
            Some(name) => Some(tessera_core::items::slot_arg(name).map_err(|e| e.to_string())?),
            None => None,
        };
        let target = {
            let mut broker = self
                .ctx
                .broker
                .write()
                .map_err(|_| "broker poisoned".to_string())?;
            let mut equipment = broker
                .typed_part::<tessera_core::items::Equipment>(
                    entity,
                    &PartTypeId::new(tessera_core::items::PART_EQUIPMENT),
                )
                .cloned()
                .unwrap_or_default();
            let mut inventory = broker
                .typed_part::<tessera_core::items::Inventory>(
                    entity,
                    &PartTypeId::new(tessera_core::items::PART_INVENTORY),
                )
                .cloned()
                .unwrap_or_default();
            let target =
                tessera_core::items::equip(&mut equipment, &mut inventory, item_id, slot, world)
                    .map_err(|e| e.to_string())?;
            broker
                .insert_part(
                    entity,
                    tessera_core::items::PART_EQUIPMENT.to_string(),
                    Box::new(equipment.clone()),
                )
                .map_err(|e| format!("equip {item_id}: {e}"))?;
            broker
                .insert_part(
                    entity,
                    tessera_core::items::PART_INVENTORY.to_string(),
                    Box::new(inventory.clone()),
                )
                .map_err(|e| format!("equip {item_id}: {e}"))?;
            target
        };
        let _ = self.ctx.dispatch(RecomputeDerived { entity });
        self.log.extend(drain_event_lines(&self.event_lines));
        Ok(format!("equipped {item_id} in {}", target.as_str()))
    }

    /// Move an equipped item back to the pack (console `unequip`), then
    /// recompute (the same gear dirtying event).
    pub fn unequip_console(
        &mut self,
        world: &World,
        entity: Entity,
        slot: &str,
    ) -> Result<String, String> {
        let slot = tessera_core::items::slot_arg(slot).map_err(|e| e.to_string())?;
        let item = {
            let mut broker = self
                .ctx
                .broker
                .write()
                .map_err(|_| "broker poisoned".to_string())?;
            let mut equipment = broker
                .typed_part::<tessera_core::items::Equipment>(
                    entity,
                    &PartTypeId::new(tessera_core::items::PART_EQUIPMENT),
                )
                .cloned()
                .ok_or_else(|| {
                    tessera_core::items::EquipError::NotEquipped {
                        slot: slot.as_str().to_string(),
                    }
                    .to_string()
                })?;
            let mut inventory = broker
                .typed_part::<tessera_core::items::Inventory>(
                    entity,
                    &PartTypeId::new(tessera_core::items::PART_INVENTORY),
                )
                .cloned()
                .unwrap_or_default();
            let item = tessera_core::items::unequip(&mut equipment, &mut inventory, slot)
                .map_err(|e| e.to_string())?;
            broker
                .insert_part(
                    entity,
                    tessera_core::items::PART_EQUIPMENT.to_string(),
                    Box::new(equipment),
                )
                .map_err(|e| format!("unequip {}: {e}", slot.as_str()))?;
            broker
                .insert_part(
                    entity,
                    tessera_core::items::PART_INVENTORY.to_string(),
                    Box::new(inventory),
                )
                .map_err(|e| format!("unequip {}: {e}", slot.as_str()))?;
            item
        };
        let _ = world;
        let _ = self.ctx.dispatch(RecomputeDerived { entity });
        self.log.extend(drain_event_lines(&self.event_lines));
        Ok(format!("unequipped {item} from {}", slot.as_str()))
    }

    /// The console `inventory` listing: the pack in pickup order plus the gear
    /// load summary (the same numbers the inspector row shows).
    pub fn inventory_text(&self, world: &World, entity: Entity) -> Result<String, String> {
        let broker = self
            .ctx
            .broker
            .read()
            .map_err(|_| "broker poisoned".to_string())?;
        let inventory = broker
            .typed_part::<tessera_core::items::Inventory>(
                entity,
                &PartTypeId::new(tessera_core::items::PART_INVENTORY),
            )
            .cloned()
            .unwrap_or_default();
        drop(broker);
        let mut lines = vec![
            self.gear_line(world, entity)
                .unwrap_or_else(|| "no equipment".to_string()),
        ];
        if inventory.is_empty() {
            lines.push("pack: empty".to_string());
        } else {
            for id in &inventory.items {
                let name = tessera_core::items::item_info(world, id)
                    .map(|i| i.name)
                    .unwrap_or_else(|| id.clone());
                lines.push(format!("pack: {id} ({name})"));
            }
        }
        Ok(lines.join("\n"))
    }

    /// The one-line gear summary (inspector row + console `inventory` head).
    pub fn gear_line(&self, world: &World, entity: Entity) -> Option<String> {
        let broker = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
        let equipment = broker
            .typed_part::<tessera_core::items::Equipment>(
                entity,
                &PartTypeId::new(tessera_core::items::PART_EQUIPMENT),
            )
            .cloned()?;
        let inventory = broker
            .typed_part::<tessera_core::items::Inventory>(
                entity,
                &PartTypeId::new(tessera_core::items::PART_INVENTORY),
            )
            .cloned()
            .unwrap_or_default();
        let might = broker
            .typed_part::<tessera_core::stats::Attributes>(
                entity,
                &PartTypeId::new(tessera_core::stats::PART_ATTRIBUTES),
            )
            .map(|a| a.might)
            .unwrap_or(10);
        drop(broker);
        let tuning = world.tuning_values("Tuning_Combat").unwrap_or_default();
        let threshold = tuning
            .get("armor_threshold_per_might")
            .and_then(|v| match v {
                tessera_core::kinds::TuningValue::Int(n) => Some(*n),
                _ => None,
            })
            .unwrap_or(2);
        let per_weight = tuning
            .get("armor_speed_per_weight")
            .and_then(|v| match v {
                tessera_core::kinds::TuningValue::Int(n) => Some(*n),
                _ => None,
            })
            .unwrap_or(1);
        Some(tessera_core::items::load_summary(
            &equipment, &inventory, might, threshold, per_weight, world,
        ))
    }

    /// The scheduler speed of an actor (the row the recompute sync keeps in
    /// step with the derived cache). Mainly for tests and read-only seams.
    pub fn actor_speed(&self, entity: Entity) -> Option<u32> {
        self.scheduler
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .speed(entity)
    }

    /// Resolve a console entity id (the `CMD ...`/`entities` decimal `u64`
    /// bits) to a live broker entity, if any.
    pub fn entity_from_id(&self, id: u64) -> Option<hecs::Entity> {
        let e = hecs::Entity::from_bits(id)?;
        self.ctx
            .broker
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .is_alive(e)
            .then_some(e)
    }

    /// The sim's player entity (the `stats player` console alias and the
    /// demo readout's anchor).
    pub fn player_entity(&self) -> hecs::Entity {
        self.player
    }

    /// Despawn a live entity and unregister it from the scheduler (console
    /// `kill`). A gone id is an error.
    pub fn despawn_entity(&mut self, entity: hecs::Entity) -> Result<(), String> {
        {
            let mut broker = self
                .ctx
                .broker
                .write()
                .map_err(|_| "broker poisoned".to_string())?;
            broker.despawn(entity).map_err(|e| e.to_string())?;
        }
        self.scheduler
            .lock()
            .map_err(|_| "scheduler poisoned".to_string())?
            .remove_actor(entity);
        Ok(())
    }

    /// Write the `Health.hp` part directly (console `sethp`; a debug mutation,
    /// executed between turns, never during dispatch). No event is emitted —
    /// the `CMD` log line is the record.
    pub fn set_entity_hp(&mut self, entity: hecs::Entity, hp: i32) -> Result<(), String> {
        let mut broker = self
            .ctx
            .broker
            .write()
            .map_err(|_| "broker poisoned".to_string())?;
        let h = broker
            .typed_part_mut::<Health>(entity, &PART_HEALTH.into())
            .ok_or_else(|| format!("no Health part on {}", entity_to_id(entity)))?;
        h.hp = hp;
        Ok(())
    }

    /// Write the `Position` part directly (console `tp`; debug mutation,
    /// between turns). No event is emitted — same rule as `sethp`.
    pub fn set_entity_position(
        &mut self,
        entity: hecs::Entity,
        x: i32,
        y: i32,
    ) -> Result<(), String> {
        let mut broker = self
            .ctx
            .broker
            .write()
            .map_err(|_| "broker poisoned".to_string())?;
        let pos = broker
            .typed_part_mut::<Position>(entity, &PART_POSITION.into())
            .ok_or_else(|| format!("no Position part on {}", entity_to_id(entity)))?;
        pos.x = x;
        pos.y = y;
        Ok(())
    }

    /// Replace this sim's live state from a saved snapshot (console `load` and
    /// the `--load` startup flag). Preserves the current zone (which must match
    /// the save's, else [`SaveError::ZoneMismatch`]) and the script bridge.
    pub fn restore_from_save(
        &mut self,
        data: SaveData,
        hooks: &SaveHooks,
    ) -> Result<(), SaveError> {
        let zone = self.ctx.map.clone();
        let bridge = self.bridge.clone();
        *self = Self::load(data, zone, hooks, bridge)?;
        Ok(())
    }
}
