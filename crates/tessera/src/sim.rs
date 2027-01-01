//! Demo simulation harness (energy-clock, deterministic event bus).
//!
//! Wires the core event bus and energy scheduler into the demo: the player is
//! the single scheduled actor, keyboard input is converted to a
//! [`PlayerAction`] and submitted to [`Sim::submit_action`], which runs the
//! scheduler until the player's turn then dispatches the action event through
//! the bus. A wall-collision `EARLY` handler on [`Move`] cancels any move
//! whose target is not walkable — the first content-level handler in the
//! shipped demo, and the path that proves event cancellation outside tests.
//!
//! The renderer is a strict reader: [`Sim::text_map`] / `build_cells` only
//! *read* sim state (map + player position); they never dispatch events or
//! mutate state. Redraw on hot reload is unchanged.
//!
//! # Headless
//!
//! [`Sim::run_headless`] advances the sim through `n` scripted actions with no
//! window and returns the final map + a stable, one-event-per-line event log
//! (KEY <NAME> tick=.. [fields]) suitable as the seed of the future replay
//! format. Deterministic for a fixed script and map (the sim consumes no
//! randomness — no AI, no f32, integer-only energy).

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, RwLock};

use hecs::Entity;
use tessera_core::ecs::{EntityBroker, PartTypeId};
use tessera_core::events::{
    EARLY, EventOutcome, HandlerAction, HandlerId, Health, LATE, Move, NORMAL, PART_HEALTH,
    PART_POSITION, Point, Position, RecomputeAbilities, RecomputeDerived, SimContext, TakeDamage,
    TileEntry, UseAbility,
};
use tessera_core::rng::SimRng;
use tessera_core::save::SAVE_FORMAT_VERSION;
use tessera_core::save::{SaveData, SaveError, SaveHooks, restore_broker, snapshot_entities};
use tessera_core::stats::PART_ATTRIBUTES;
use tessera_core::tiles::{Rgb, Tile, TileRegistry, TileVisual};
use tessera_core::turns::{
    ActorEnergy, BASE_SPEED, PART_ENERGY, Scheduler, TurnAction, TurnReport,
};
use tessera_core::world::{RenderTile, World};
use tessera_core::zone::Zone;
use tessera_render::Cell;
use tessera_render::atlas::Atlas;

use crate::player_projection::{ActionContext, ContentNames, Subevent, project_action};
use crate::scripting::{ScriptBridge, entity_to_id, int_params};

/// Deterministic seed for the demo's forked RNG streams. The sim never reads
/// randomness (no AI), so this keeps headless output identical run to
/// run for a fixed script.
const SIM_SEED: u64 = 20_260_317;

/// An action the player can submit to the simulation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayerAction {
    /// Try to move one cell in a direction (dx, dy ∈ {-1, 0, 1}).
    Move { dx: i32, dy: i32 },
    /// The scripted `Zap` (E): dispatch `Attack` toward the currently faced
    /// direction. A wall/no-target cell is a no-op (the attack cancels or the
    /// scripted handler vetoes when out of charges).
    Zap,
    /// The scripted `Bash` (X): use the player's first granted ability (the
    /// campaign's `Ability_ShieldBash`) on the reference enemy — the
    /// declarative ability path (charge spend -> damage/status/push -> Luau
    /// assertion), with no ability script involved.
    Bash,
    /// Use the player's granted ability at `index` (the ability bar's slot, in
    /// declared order) on `target`, aiming at `at` for the ranged modes. The
    /// scheduler charges one turn exactly as the other ability actions do; an
    /// invalid index, an empty pool, a live cooldown or an aim cell with no
    /// legal target cancels without charge.
    UseAbility {
        index: u16,
        target: hecs::Entity,
        at: Option<Point>,
    },
    /// Do nothing this turn.
    Wait,
}

/// A positioned entity the renderer draws: a data-driven tile id at a grid
/// cell, resolved against the tile registry at draw time (never a hardcoded
/// glyph). Drawn in the deterministic (entity-id) order the caller supplies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderTarget {
    pub x: i32,
    pub y: i32,
    pub tile: String,
}

/// The composed build decisions of one created character: the preset plus the
/// race adjustments, the rank-I kit and the starting budget. Echoed in the
/// creation summary line and asserted by tests.
#[derive(Debug, Clone, PartialEq)]
pub struct CreationReport {
    pub entity: Entity,
    pub blueprint: String,
    pub race: String,
    pub attributes: Vec<(String, i64)>,
    pub level: i64,
    pub hp: i64,
    pub max_hp: i64,
    pub skill_points: i64,
    pub skills: Vec<(String, i64)>,
    pub abilities: Vec<String>,
}

/// One committed teacher purchase: the rank reached, its net price, what the
/// grant seam stamped, and the budget left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrainOutcome {
    pub skill: String,
    pub rank: i64,
    pub cost: i64,
    pub remaining: i64,
    pub granted: Vec<String>,
}

/// One applied tome: the points granted, the rank taught (if any), and the
/// budget left after the read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TomeOutcome {
    pub item: String,
    pub points: i64,
    pub taught: Option<(String, i64)>,
    pub remaining: i64,
}

/// The demo simulation harness: entity broker + map + rng + typed event bus +
/// energy scheduler, plus the deterministic event log.
pub struct Sim {
    ctx: SimContext,
    /// The energy-clock scheduler, wrapped in the shared handle so scripted
    /// `spawn_at` / `despawn` register/remove actors on the *same* clock the
    /// sim drives.
    scheduler: Arc<Mutex<Scheduler>>,
    player: Entity,
    /// Script host + world-access bridge sharing `ctx`'s broker
    /// (one-dispatch-path). When present, `take_turn` forwards the actor's
    /// scripted events to the host so `engine.on` handlers share the dispatch.
    bridge: Option<ScriptBridge>,
    /// Optional AI-controlled enemy (the demo Zapper) scheduled alongside the
    /// player, attacking the player on its turns.
    enemy: Option<Entity>,
    /// Last facing direction (dx, dy), for the E=Zap scripted action.
    facing: (i32, i32),
    pub log: Vec<String>,
    /// The player-facing message channel: the typed, ordered projection of the
    /// same events this sim logs raw. It is a *separate* collection, so
    /// appending to it never moves a raw line — see [`crate::player_log`]. Empty
    /// until the combat/ability projection appends to it; never saved.
    player_log: crate::player_log::PlayerLog,
    /// Typed records of the combat/ability events the action now resolving
    /// dispatched. The turn boundary drains them in causal order and projects
    /// them into the player channel (see [`crate::player_projection`]); nothing
    /// in the raw log path reads this sink.
    player_events: Arc<Mutex<Vec<Subevent>>>,
    /// Shared sink for the deterministic native event lines dispatched during
    /// a turn (`UseAbility`, `TakeDamage`, `ApplyStatus` — the headless
    /// event-log mapping). The LATE observers push here; the turn loop drains
    /// the lines into `log` right after each turn so nested events appear in
    /// causal order.
    event_lines: Arc<Mutex<Vec<String>>>,
    /// Player-turn clock: increments once per submitted player action
    /// (cancelled or not). Exposed to scripts via `engine.player_turns()`.
    player_turns: u64,
    /// Batch metrics: every non-player scheduled turn resolved, and how many
    /// of those the stagger skip seam consumed (the no-stun-lock numerator).
    enemy_turns: u64,
    enemy_skips: u64,
    /// The registered `RecomputeDerived` handler id (unregistered/replaced on
    /// a rules reload so the new bridge's handler takes over without stacking).
    #[allow(dead_code)] // registered handler id, kept for reload wiring
    recompute_handler: HandlerId,
    /// The registered `RecomputeAbilities` handler id (same reload discipline).
    #[allow(dead_code)] // registered handler id, kept for reload wiring
    ability_recompute_handler: HandlerId,
    /// Whether a `rules/stats.luau` handler was registered at install time —
    /// the fail-closed spawn gate (a stat-ful entity without a formula owner
    /// is a spawn error, ).
    stats_armed: bool,
}

#[allow(dead_code)] // stats-slice contract seams: actor_speed/reload_rules/log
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

    /// Award experience through the native `XP` event (the public action seam
    /// the console and tests drive). Returns the dispatch outcome; a negative
    /// amount or an entity without the progression parts is refused.
    pub fn award_xp(
        &mut self,
        target: Entity,
        amount: i64,
        source: tessera_core::events::XpSource,
    ) -> Result<
        tessera_core::events::EventOutcome<tessera_core::events::Xp>,
        tessera_core::events::EventError,
    > {
        self.ctx.dispatch(tessera_core::events::Xp {
            target,
            amount,
            source,
        })
    }

    /// The cumulative experience required to reach `level` from level 1 (the
    /// inverse of the per-crossing cost curve). `0` for level 1 or below.
    pub fn xp_to_reach_level(&self, level: i64) -> i64 {
        if level <= 1 {
            return 0;
        }
        let tuning = self.ctx.progression_tuning;
        // Each crossing L -> L+1 costs base * L, so the cumulative total is
        // base * (1 + 2 + ... + (level - 1)) = base * level * (level - 1) / 2.
        tuning
            .xp_per_level_base
            .saturating_mul(level)
            .saturating_mul(level - 1)
            / 2
    }

    /// Commit a rank purchase through the native invariant seam. `cost` is the
    /// policy-computed net price; the engine validates the ladder, the rank cap
    /// and the balance before anything is written.
    pub fn purchase_rank(
        &mut self,
        target: Entity,
        skill: &str,
        cost: i64,
        source: tessera_core::events::SkillSource,
    ) -> Result<tessera_core::progression::RankGain, tessera_core::progression::ProgressionError>
    {
        let library = self
            .bridge
            .as_ref()
            .and_then(|b| b.world())
            .map(|w| w.library().clone())
            .ok_or(
                tessera_core::progression::ProgressionError::UnknownRankCost {
                    skill: skill.to_string(),
                    rank: 0,
                },
            )?;
        let lib = library.read().unwrap_or_else(|p| p.into_inner());
        tessera_core::progression::purchase_rank(&mut self.ctx, &lib, target, skill, cost, source)
    }

    // ---- class/race creation and the teacher/tome console path ------------
    //
    // Every composition below reads its numbers from content data: the class
    // preset (starting kit, discount), the race preset (adjustments, starting
    // bonus), the skill rank tables, and the progression tuning table. The
    // engine validates every write (non-negative budget, one-rung ladder,
    // shared rank cap, attribute and level bounds) before anything lands.

    /// Compose a created character: resolve the class and race presets, replace
    /// the current player with the class blueprint at its tile, apply the race
    /// adjustments and the single attribute choice, stamp the level-1 rank-I
    /// kit and the starting budget, and recompute the derived cache. The
    /// reference build data on the class blueprint itself is never modified.
    pub fn create_character(
        &mut self,
        world: &World,
        class_id: &str,
        race_id: &str,
        attribute: Option<&str>,
    ) -> Result<CreationReport, String> {
        let tuning = self.ctx.progression_tuning;
        let library = world.library().clone();
        let (_, race, starting) = {
            let lib = library.read().unwrap_or_else(|p| p.into_inner());
            let class = tessera_core::progression::blueprint_class(&lib, class_id)
                .ok_or_else(|| format!("create: '{class_id}' is not a class preset"))?;
            let race = resolve_race(&lib, race_id)
                .ok_or_else(|| format!("create: '{race_id}' is not a race preset"))?;
            let starting = tessera_core::progression::starting_skills(&class);
            (class, race, starting)
        };
        let chosen = match attribute {
            Some(name) => Some(
                tessera_core::stats::AttributeName::from_str(name).ok_or_else(|| {
                    format!(
                        "create: unknown attribute '{name}' \
                         (might, agility, toughness, will, intellect)"
                    )
                })?,
            ),
            None => None,
        };
        let is_human = race.name == "Human";
        if is_human && chosen.is_none() {
            return Err("create: a Human character chooses one attribute \
                        (create <class> Human <attribute>)"
                .to_string());
        }
        if !is_human && chosen.is_some() {
            return Err(format!(
                "create: race '{}' takes no attribute choice",
                race.name
            ));
        }

        // Replace the player at its current tile (the respawn semantics the
        // scheduler and bridge bookkeeping already handle).
        let (x, y) = self.position();
        let _ = self.despawn_entity(self.player);
        let entity = self.spawn_blueprint_console(world, class_id, Some((x, y)))?;

        let mut granted: Vec<String> = Vec::new();
        {
            let lib = library.read().unwrap_or_else(|p| p.into_inner());
            let mut broker = self
                .ctx
                .broker
                .write()
                .map_err(|_| "broker poisoned".to_string())?;
            let mut attributes = broker
                .typed_part::<tessera_core::stats::Attributes>(
                    entity,
                    &PartTypeId::new(tessera_core::stats::PART_ATTRIBUTES),
                )
                .cloned()
                .ok_or_else(|| format!("create: '{class_id}' carries no attributes"))?;
            for (name, delta) in &race.attribute_adjustments {
                let slot = attribute_mut(&mut attributes, *name);
                *slot = (*slot + delta).clamp(
                    tessera_core::stats::ATTRIBUTE_MIN,
                    tessera_core::stats::ATTRIBUTE_MAX,
                );
            }
            if let Some(name) = chosen {
                let slot = attribute_mut(&mut attributes, name);
                *slot = (*slot + 1).clamp(
                    tessera_core::stats::ATTRIBUTE_MIN,
                    tessera_core::stats::ATTRIBUTE_MAX,
                );
            }
            broker
                .insert_part(
                    entity,
                    tessera_core::stats::PART_ATTRIBUTES,
                    Box::new(attributes),
                )
                .map_err(|e| e.to_string())?;
            broker
                .insert_part(
                    entity,
                    tessera_core::stats::PART_LEVEL,
                    Box::new(tessera_core::stats::Level { level: 1 }),
                )
                .map_err(|e| e.to_string())?;
            let mut ranks = std::collections::BTreeMap::new();
            for skill in &starting {
                ranks.insert(skill.clone(), 1);
            }
            broker
                .insert_part(
                    entity,
                    tessera_core::abilities::PART_SKILLS,
                    Box::new(tessera_core::abilities::Skills { ranks }),
                )
                .map_err(|e| e.to_string())?;
            broker
                .insert_part(
                    entity,
                    tessera_core::progression::PART_PROGRESSION,
                    Box::new(tessera_core::progression::Progression {
                        xp: 0,
                        skill_points: tuning.start_skill_points + race.skill_points_bonus,
                        attr_points: 0,
                        study_tenths: 0,
                    }),
                )
                .map_err(|e| e.to_string())?;
            // The rank-I kit is stamped from the same grant tables a purchase
            // reads, so creation and training produce identical ability state.
            let _ = broker.insert_part(
                entity,
                tessera_core::effects::PART_ABILITIES,
                Box::new(tessera_core::effects::Abilities::default()),
            );
            let _ = broker.remove_part(
                entity,
                &PartTypeId::new(tessera_core::abilities::PART_ABILITY_RESOURCES),
            );
            let _ = broker.remove_part(
                entity,
                &PartTypeId::new(tessera_core::abilities::PART_ABILITY_EFFECTIVE),
            );
            for skill in &starting {
                for ability in
                    tessera_core::progression::newly_granted_abilities(&lib, &granted, skill, 1)
                {
                    if tessera_core::effects::grant_ability_resources(
                        &mut broker,
                        &lib,
                        entity,
                        &ability,
                    )
                    .is_ok()
                    {
                        granted.push(ability);
                    }
                }
            }
            broker
                .insert_part(
                    entity,
                    tessera_core::effects::PART_ABILITIES,
                    Box::new(tessera_core::effects::Abilities {
                        list: granted.clone(),
                    }),
                )
                .map_err(|e| e.to_string())?;
        }

        // Level and attribute writes dispatch the derived recompute; the health
        // pool then fills to the freshly computed maximum (a level-1 character
        // never inherits the reference build's level-3 pool).
        let _ = self
            .ctx
            .dispatch(tessera_core::events::RecomputeDerived { entity });
        let _ = self.ctx.dispatch(RecomputeAbilities { entity });
        {
            let mut broker = self
                .ctx
                .broker
                .write()
                .map_err(|_| "broker poisoned".to_string())?;
            let max_hp = broker
                .typed_part::<tessera_core::effects::Derived>(
                    entity,
                    &PartTypeId::new(tessera_core::effects::PART_DERIVED),
                )
                .and_then(|d| d.values.get("max_hp").copied())
                .unwrap_or(0);
            let hp = broker
                .typed_part_mut::<Health>(entity, &PART_HEALTH.into())
                .ok_or_else(|| "create: the class preset carries no health part".to_string())?;
            hp.hp = max_hp.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        }
        for skill in &starting {
            let _ = self.ctx.dispatch(tessera_core::events::SkillLearned {
                target: entity,
                skill: skill.clone(),
                rank: 1,
                source: tessera_core::events::SkillSource::Creation,
            });
        }

        // The new player is the scheduled actor and the bridge's player anchor.
        self.player = entity;
        if let Some(b) = &self.bridge {
            b.set_sim_world_state(self.ctx.map.clone(), self.scheduler.clone(), entity);
        }
        self.log.extend(drain_event_lines(&self.event_lines));

        let broker = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
        let attributes = broker
            .typed_part::<tessera_core::stats::Attributes>(
                entity,
                &PartTypeId::new(tessera_core::stats::PART_ATTRIBUTES),
            )
            .cloned()
            .ok_or_else(|| "create: attributes vanished".to_string())?;
        let level = broker
            .typed_part::<tessera_core::stats::Level>(
                entity,
                &PartTypeId::new(tessera_core::stats::PART_LEVEL),
            )
            .map(|l| l.level)
            .unwrap_or(1);
        let hp = broker
            .typed_part::<Health>(entity, &PART_HEALTH.into())
            .map(|h| h.hp)
            .unwrap_or(0);
        let max_hp = broker
            .typed_part::<tessera_core::effects::Derived>(
                entity,
                &PartTypeId::new(tessera_core::effects::PART_DERIVED),
            )
            .and_then(|d| d.values.get("max_hp").copied())
            .unwrap_or(0);
        let skill_points = broker
            .typed_part::<tessera_core::progression::Progression>(
                entity,
                &PartTypeId::new(tessera_core::progression::PART_PROGRESSION),
            )
            .map(|p| p.skill_points)
            .unwrap_or(0);
        let skills = broker
            .typed_part::<tessera_core::abilities::Skills>(
                entity,
                &PartTypeId::new(tessera_core::abilities::PART_SKILLS),
            )
            .map(|s| {
                s.ranks
                    .iter()
                    .map(|(k, v)| (k.clone(), *v))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        Ok(CreationReport {
            entity,
            blueprint: class_id.to_string(),
            race: race.name.clone(),
            attributes: tessera_core::stats::AttributeName::ALL
                .iter()
                .map(|name| {
                    (
                        name.as_str().to_string(),
                        attribute_value(&attributes, *name),
                    )
                })
                .collect(),
            level,
            hp: hp as i64,
            max_hp,
            skill_points,
            skills,
            abilities: granted,
        })
    }

    /// Buy the next rank of one skill from a teacher. The teacher may be named
    /// by blueprint id or by live entity id; the tier cap comes from the
    /// tuning table and the net price from the skill's rank table less the
    /// class discount. Refusals name the reason and write nothing.
    pub fn train_rank(
        &mut self,
        world: &World,
        teacher_ref: &str,
        skill_id: &str,
    ) -> Result<TrainOutcome, String> {
        let tuning = self.ctx.progression_tuning;
        let library = world.library().clone();
        let (skill, teacher, class) = {
            let lib = library.read().unwrap_or_else(|p| p.into_inner());
            let skill = tessera_core::progression::blueprint_skill(&lib, skill_id)
                .ok_or_else(|| format!("train: '{skill_id}' is not a skill blueprint"))?;
            let teacher = self.resolve_teacher(&lib, teacher_ref)?;
            let class = {
                let broker = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
                tessera_core::progression::class_of(&broker, self.player)
            };
            (skill, teacher, class)
        };
        if !teacher.teaches(skill_id) {
            return Err(format!("train: {} does not teach {skill_id}", teacher.name));
        }
        let current = {
            let broker = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
            broker
                .typed_part::<tessera_core::abilities::Skills>(
                    self.player,
                    &PartTypeId::new(tessera_core::abilities::PART_SKILLS),
                )
                .map(|s| s.rank(skill_id))
                .unwrap_or(0)
        };
        let rank = current + 1;
        let cap = teacher.tier.max_rank(&tuning);
        if rank > cap {
            return Err(format!(
                "train: the {} teacher reaches rank {cap} in {skill_id}",
                teacher.tier.as_str()
            ));
        }
        let price = tessera_core::progression::price_for_rank(
            &skill,
            class.as_ref(),
            &tuning,
            skill_id,
            rank,
        )
        .ok_or_else(|| format!("train: skill '{skill_id}' declares no cost for rank {rank}"))?;
        let cost = if rank == 1 {
            (price - tuning.first_rank_refund).max(0)
        } else {
            price
        };
        let gain = self
            .purchase_rank(
                self.player,
                skill_id,
                cost,
                tessera_core::events::SkillSource::Teacher,
            )
            .map_err(|e| format!("train {skill_id}: {e}"))?;
        let remaining = {
            let broker = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
            broker
                .typed_part::<tessera_core::progression::Progression>(
                    self.player,
                    &PartTypeId::new(tessera_core::progression::PART_PROGRESSION),
                )
                .map(|p| p.skill_points)
                .unwrap_or(0)
        };
        Ok(TrainOutcome {
            skill: skill_id.to_string(),
            rank: gain.rank,
            cost: gain.cost,
            remaining,
            granted: gain.granted,
        })
    }

    /// Resolve a teacher reference: a live entity id carrying the teacher part,
    /// or a blueprint that carries it.
    fn resolve_teacher(
        &self,
        library: &tessera_core::blueprints::BlueprintLibrary,
        reference: &str,
    ) -> Result<tessera_core::progression::Teacher, String> {
        if let Ok(id) = reference.parse::<u64>()
            && let Some(entity) = self.entity_from_id(id)
        {
            let broker = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
            if let Some(teacher) = tessera_core::progression::teacher_of(&broker, entity) {
                return Ok(teacher);
            }
            return Err(format!("train: entity {id} is not a teacher"));
        }
        tessera_core::progression::blueprint_teacher(library, reference)
            .ok_or_else(|| format!("train: no teacher '{reference}'"))
    }

    /// Read a tome from the pack: teach its rank (through the same ladder and
    /// grant seams a purchase uses) and grant its points, then consume it. A
    /// refused read consumes nothing.
    pub fn read_tome(&mut self, world: &World, item_id: &str) -> Result<TomeOutcome, String> {
        let tuning = self.ctx.progression_tuning;
        let library = world.library().clone();
        let tome = {
            let lib = library.read().unwrap_or_else(|p| p.into_inner());
            tessera_core::progression::blueprint_tome(&lib, item_id)
                .ok_or_else(|| format!("read: '{item_id}' is not a tome"))?
        };
        tome.check_rank_cap(&tuning)?;
        let owned = {
            let broker = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
            broker
                .typed_part::<tessera_core::items::Inventory>(
                    self.player,
                    &PartTypeId::new(tessera_core::items::PART_INVENTORY),
                )
                .map(|pack| pack.items.iter().any(|id| id == item_id))
                .unwrap_or(false)
        };
        if !owned {
            return Err(format!("read: {item_id} is not in the pack"));
        }
        let mut taught = None;
        if tome.teaches_skill() {
            let gain = self
                .purchase_rank(
                    self.player,
                    &tome.teaches,
                    0,
                    tessera_core::events::SkillSource::Tome,
                )
                .map_err(|e| format!("read {item_id}: {e}"))?;
            taught = Some((tome.teaches.clone(), gain.rank));
        }
        let remaining = {
            let mut broker = self
                .ctx
                .broker
                .write()
                .map_err(|_| "broker poisoned".to_string())?;
            let mut progression = broker
                .typed_part::<tessera_core::progression::Progression>(
                    self.player,
                    &PartTypeId::new(tessera_core::progression::PART_PROGRESSION),
                )
                .cloned()
                .ok_or_else(|| "read: the player carries no progression state".to_string())?;
            progression.skill_points = progression.skill_points.saturating_add(tome.points);
            broker
                .insert_part(
                    self.player,
                    tessera_core::progression::PART_PROGRESSION,
                    Box::new(progression.clone()),
                )
                .map_err(|e| e.to_string())?;
            let mut pack = broker
                .typed_part::<tessera_core::items::Inventory>(
                    self.player,
                    &PartTypeId::new(tessera_core::items::PART_INVENTORY),
                )
                .cloned()
                .unwrap_or_default();
            pack.take(item_id);
            broker
                .insert_part(
                    self.player,
                    tessera_core::items::PART_INVENTORY,
                    Box::new(pack),
                )
                .map_err(|e| e.to_string())?;
            progression.skill_points
        };
        Ok(TomeOutcome {
            item: item_id.to_string(),
            points: tome.points,
            taught,
            remaining,
        })
    }

    /// Spend one attribute point step on `attribute` (two points above the
    /// soft cap), re-clamping the value and recomputing the derived cache.
    /// Returns the new value and the attribute points left.
    pub fn spend_attribute(
        &mut self,
        attribute: tessera_core::stats::AttributeName,
    ) -> Result<(i64, i64), String> {
        let tuning = self.ctx.progression_tuning;
        let (mut attributes, mut progression) = {
            let broker = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
            let attributes = broker
                .typed_part::<tessera_core::stats::Attributes>(
                    self.player,
                    &PartTypeId::new(tessera_core::stats::PART_ATTRIBUTES),
                )
                .cloned()
                .ok_or_else(|| "spend: the player carries no attributes".to_string())?;
            let progression = broker
                .typed_part::<tessera_core::progression::Progression>(
                    self.player,
                    &PartTypeId::new(tessera_core::progression::PART_PROGRESSION),
                )
                .cloned()
                .ok_or_else(|| "spend: the player carries no progression state".to_string())?;
            (attributes, progression)
        };
        let current = attribute_value(&attributes, attribute);
        if current >= tessera_core::stats::ATTRIBUTE_MAX {
            return Err(format!(
                "spend: {} is already at the hard cap {}",
                attribute.as_str(),
                tessera_core::stats::ATTRIBUTE_MAX
            ));
        }
        let step = if current >= tuning.attr_soft_cap {
            tuning.attr_soft_cap_cost
        } else {
            1
        };
        progression
            .spend_attr_points(step)
            .map_err(|e| format!("spend {}: {e}", attribute.as_str()))?;
        *attribute_mut(&mut attributes, attribute) = current + 1;
        {
            let mut broker = self
                .ctx
                .broker
                .write()
                .map_err(|_| "broker poisoned".to_string())?;
            broker
                .insert_part(
                    self.player,
                    tessera_core::stats::PART_ATTRIBUTES,
                    Box::new(attributes.clone()),
                )
                .map_err(|e| e.to_string())?;
            broker
                .insert_part(
                    self.player,
                    tessera_core::progression::PART_PROGRESSION,
                    Box::new(progression.clone()),
                )
                .map_err(|e| e.to_string())?;
        }
        let _ = self.ctx.dispatch(tessera_core::events::RecomputeDerived {
            entity: self.player,
        });
        self.log.extend(drain_event_lines(&self.event_lines));
        Ok((
            attribute_value(&attributes, attribute),
            progression.attr_points,
        ))
    }

    /// The read-only one-line progression segment (`level 5  xp 0/500  skill
    /// points 16  attr points 5  study 4/10  ranks: Blade III, ...`) for the
    /// `stats` transcript and the inspector row summary. `None` when the entity
    /// carries no progression state.
    pub fn progression_summary(&self, world: &World, entity: Entity) -> Option<String> {
        let broker = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
        progression_summary_from(&broker, world, entity, &self.ctx.progression_tuning)
    }

    /// The read-only budget table: level and experience, the point balances,
    /// and per-skill owned rank, next-rank price with the class discount and
    /// the pacing caps.
    pub fn progression_text(&self, world: &World) -> Result<String, String> {
        let tuning = self.ctx.progression_tuning;
        let library = world.library().clone();
        let lib = library.read().unwrap_or_else(|p| p.into_inner());
        let broker = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
        let progression = broker
            .typed_part::<tessera_core::progression::Progression>(
                self.player,
                &PartTypeId::new(tessera_core::progression::PART_PROGRESSION),
            )
            .cloned()
            .ok_or_else(|| "progression: the player carries no progression state".to_string())?;
        let level = broker
            .typed_part::<tessera_core::stats::Level>(
                self.player,
                &PartTypeId::new(tessera_core::stats::PART_LEVEL),
            )
            .map(|l| l.level)
            .unwrap_or(1);
        let skills = broker
            .typed_part::<tessera_core::abilities::Skills>(
                self.player,
                &PartTypeId::new(tessera_core::abilities::PART_SKILLS),
            )
            .cloned()
            .unwrap_or_default();
        let class = tessera_core::progression::class_of(&broker, self.player);
        let next_cost = if level >= tuning.level_cap {
            "capped".to_string()
        } else {
            tessera_core::progression::Progression::next_level_cost(&tuning, level).to_string()
        };
        let mut lines = vec![format!(
            "progression: level {level}  xp {}/{}  skill points {}  attr points {}  study {}/10",
            progression.xp,
            next_cost,
            progression.skill_points,
            progression.attr_points,
            progression.study_tenths
        )];
        lines.push(format!(
            "  caps: teacher master={}  tome={}",
            tuning.teacher_tier_master, tuning.tome_max_rank
        ));
        for id in lib.ids() {
            let Some(skill) = tessera_core::progression::blueprint_skill(&lib, id) else {
                continue;
            };
            let rank = skills.rank(id);
            if rank == 0 && class.as_ref().is_none_or(|c| c.discount_for(id) == 0) {
                continue;
            }
            let next = match tessera_core::progression::price_for_rank(
                &skill,
                class.as_ref(),
                &tuning,
                id,
                rank + 1,
            ) {
                Some(cost) => format!("next {} cost {cost}", rank + 1),
                None => "maxed".to_string(),
            };
            let discount = class.as_ref().map(|c| c.discount_for(id)).unwrap_or(0);
            lines.push(format!(
                "  {id:<20} rank {rank} -> {next:<18} discount {discount}"
            ));
        }
        Ok(lines.join("\n"))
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

    /// Build the harness around an already-spawned `player` whose broker
    /// carries a `Position` part (no script host / no enemy).
    #[cfg_attr(not(test), allow(dead_code))] // used by the sim test fixture()
    pub fn new(broker: EntityBroker, zone: Zone, player: Entity) -> Self {
        let broker = Arc::new(RwLock::new(broker));
        Self::from_shared(broker, None, zone, player, None)
    }

    /// Build the harness around a *shared* broker handle (the same one a
    /// [`ScriptBridge`] was created over, so native handlers and script
    /// handlers observe one live broker). Optionally installs the reference
    /// demo combat (base `TakeDamage` → `Health.hp` reduction), the script
    /// bridge forwarding, and an enemy actor that attacks the player.
    pub fn from_shared(
        broker: Arc<RwLock<EntityBroker>>,
        bridge: Option<ScriptBridge>,
        zone: Zone,
        player: Entity,
        enemy: Option<Entity>,
    ) -> Self {
        let mut ctx = SimContext::shared(broker.clone(), zone, SimRng::from_seed(SIM_SEED));
        // Content-level handlers (collision, base combat, script death forward)
        // are re-registered identically on every construction — a save captures
        // *state*, not wiring, and load re-runs them exactly as zone start.
        let event_lines = Arc::new(Mutex::new(Vec::new()));
        let player_events = Arc::new(Mutex::new(Vec::new()));
        install_default_handlers(
            &mut ctx,
            bridge.as_ref(),
            event_lines.clone(),
            player_events.clone(),
        );

        let speed = ctx
            .broker
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .typed_part::<ActorEnergy>(player, &PART_ENERGY.into())
            .map(|a| a.speed)
            .unwrap_or(BASE_SPEED);
        let mut scheduler = Scheduler::new();
        scheduler.add_actor(player, ActorEnergy::at_threshold(speed));
        if let Some(e) = enemy {
            let espeed = ctx
                .broker
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .typed_part::<ActorEnergy>(e, &PART_ENERGY.into())
                .map(|a| a.speed)
                .unwrap_or(BASE_SPEED);
            scheduler.add_actor(e, ActorEnergy::at_threshold(espeed));
        }
        let scheduler = Arc::new(Mutex::new(scheduler));
        // The stats recompute pipeline: register the `RecomputeDerived` handler
        // (native invalidate -> rules script forward -> native finalize ->
        // scheduler speed sync), then recompute every live stat-ful entity in
        // deterministic entity-id order so the cache exists before the first
        // scheduled action. Entities already carrying a `Derived` cache are
        // recomputed too (spawn-completion dirtying, ).
        let recompute_handler =
            install_recompute_derived(&mut ctx, bridge.as_ref(), scheduler.clone());
        let ability_recompute_handler = install_recompute_abilities(&mut ctx, bridge.as_ref());
        let stats_armed = bridge
            .as_ref()
            .is_some_and(|b| b.has_event_handler("RecomputeDerived"));
        // Entity-carried abilities get their effective cache before the first
        // scheduled action (rank scaling is read by the native resolver).
        let able: Vec<Entity> = {
            let broker = ctx.broker.read().unwrap_or_else(|p| p.into_inner());
            broker.entities_with_part(tessera_core::effects::PART_ABILITIES)
        };
        for entity in able {
            let _ = ctx.dispatch(RecomputeAbilities { entity });
        }
        // Install the live world state into the shared bridge snapshot so the
        // script host's map/nav reads and `spawn_at` resolve against the same
        // zone, scheduler and player this sim drives.
        if let Some(b) = &bridge {
            b.set_sim_world_state(ctx.map.clone(), scheduler.clone(), player);
            b.set_stats_armed(stats_armed);
        }
        let mut sim = Sim {
            ctx,
            scheduler,
            player,
            bridge,
            enemy,
            facing: (1, 0),
            log: Vec::new(),
            player_log: crate::player_log::PlayerLog::new(),
            player_events,
            event_lines,
            player_turns: 0,
            enemy_turns: 0,
            enemy_skips: 0,
            recompute_handler,
            ability_recompute_handler,
            stats_armed,
        };
        sim.recompute_live();
        sim
    }

    /// The stats headless demo mapping for the recompute pipeline: dispatch
    /// `RecomputeDerived` for every live stat-ful entity in deterministic
    /// (entity-id) order. Called at sim construction (spawn completion for
    /// entities stamped before the sim existed) and after a rules/tuning
    /// reload; the dirtying events dispatched inside a turn (statuses,
    /// part writes) are wired separately.
    pub fn recompute_live(&mut self) {
        let entities = {
            let broker = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
            broker.entities_with_part(PART_ATTRIBUTES)
        };
        for entity in entities {
            let _ = self.ctx.dispatch(RecomputeDerived { entity });
        }
        let able = {
            let broker = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
            broker.entities_with_part(tessera_core::effects::PART_ABILITIES)
        };
        for entity in able {
            let _ = self.ctx.dispatch(RecomputeAbilities { entity });
        }
        self.log.extend(drain_event_lines(&self.event_lines));
    }

    /// Bring every scheduled stat-ful actor's scheduler row in step with its
    /// `Derived` cache (the post-turn safety net: status dirtying recomputes
    /// run *under* `take_turn`'s scheduler lock, where the handler's inline
    /// sync skips via `try_lock`). Called right after the lock is released,
    /// before the next scheduled action; entity-id order, deterministic.
    fn sync_derived_speeds(&mut self) {
        let entities = {
            let broker = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
            broker.entities_with_part(PART_ATTRIBUTES)
        };
        for entity in entities {
            let speed = tessera_core::recompute::derived_or_energy_speed(&self.ctx, entity);
            if let Ok(mut s) = self.scheduler.try_lock() {
                s.set_speed(entity, speed);
            }
        }
    }

    /// Drain the scripted-write recompute queue (an `Attributes`/`Level`
    /// write applied by a pending `set_part` during the previous dispatch) and
    /// dispatch each queued recompute before the next scheduled action.
    fn drain_recompute_queue(&mut self) {
        let Some(b) = &self.bridge else {
            return;
        };
        let ids = b.drain_recompute();
        for id in ids {
            // The id may be a script-facing (host-assigned) id from a
            // scripted spawn; resolve through the mapping first, then the
            // plain broker bits.
            let entity = b
                .resolve_script_entity(id)
                .or_else(|| Entity::from_bits(id));
            let Some(entity) = entity else {
                continue;
            };
            let _ = self.ctx.dispatch(RecomputeDerived { entity });
        }
        let ids = b.drain_ability_recompute();
        for id in ids {
            let entity = b
                .resolve_script_entity(id)
                .or_else(|| Entity::from_bits(id));
            let Some(entity) = entity else {
                continue;
            };
            let _ = self.ctx.dispatch(RecomputeAbilities { entity });
        }
        self.log.extend(drain_event_lines(&self.event_lines));
    }

    /// Replace the rules handler with a freshly built script bridge's (the
    /// deterministic tuning/script reload seam: a content reload re-registers
    /// `rules/stats.luau` from the new library and recomputes every live
    /// stat-ful entity in entity-id order, so the cache reflects the new
    /// tuning before the next scheduled action — ).
    pub fn reload_rules(&mut self, bridge: Option<ScriptBridge>) {
        self.ctx
            .unregister::<RecomputeDerived>(self.recompute_handler);
        self.recompute_handler =
            install_recompute_derived(&mut self.ctx, bridge.as_ref(), self.scheduler.clone());
        self.ability_recompute_handler =
            install_recompute_abilities(&mut self.ctx, bridge.as_ref());
        self.stats_armed = bridge
            .as_ref()
            .is_some_and(|b| b.has_event_handler("RecomputeDerived"));
        self.bridge = bridge;
        if let Some(b) = &self.bridge {
            b.set_stats_armed(self.stats_armed);
        }
        self.recompute_live();
    }

    /// The player's current grid position (from the `Position` part).
    pub fn position(&self) -> (i32, i32) {
        match self.ctx.position(self.player) {
            Some(p) => (p.x, p.y),
            None => (0, 0),
        }
    }

    /// Read-only zone access (renderer / headless output).
    pub fn map(&self) -> &Zone {
        &self.ctx.map
    }

    /// Every live entity carrying both a `RenderTile` (the `Render` part) and
    /// a `Position`, as a positioned tile id to draw on top of the terrain.
    /// Deterministic draw order: sorted by entity id (never hash order), so the
    /// resulting cells are stable frame to frame. Meant for the renderer, which
    /// stays a pure reader — this never dispatches events or mutates state.
    pub fn renderables(&self) -> Vec<RenderTarget> {
        use tessera_core::events::{PART_POSITION, Position};
        let b = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
        let mut targets: Vec<(Entity, RenderTarget)> = Vec::new();
        for e in b.entities_with_part(PART_POSITION) {
            let Some(pos) = b.typed_part::<Position>(e, &PART_POSITION.into()) else {
                continue;
            };
            let Ok(rt) = b.world().get::<&RenderTile>(e) else {
                continue;
            };
            targets.push((
                e,
                RenderTarget {
                    x: pos.x,
                    y: pos.y,
                    tile: rt.tile.clone(),
                },
            ));
        }
        targets.sort_by_key(|(e, _)| *e);
        targets.into_iter().map(|(_, t)| t).collect()
    }

    /// The sight radius this entity's derived visibility is computed with.
    ///
    /// The radius is authored content — the entity's `Sight` part `radius`
    /// field, clamped to the reach cap — so widening or narrowing perception
    /// is a blueprint/tuning change, never a native one. An entity carrying no
    /// `Sight` part falls back to the fixed default, so every positioned
    /// entity has a well-defined reach.
    pub fn sight_radius(&self, entity: Entity) -> u32 {
        let broker = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
        sight_radius_in(&broker, entity)
    }

    /// The entity's derived visible tile set: the native shadowcast applied to
    /// the live zone at the entity's cell and sight radius.
    ///
    /// A pure reader, exactly like [`Sim::renderables`]: it never dispatches
    /// events, mutates state, consumes randomness or calls a script. The set is
    /// sorted (`Point` order, `x` then `y`), so a consumer that walks it draws
    /// in a stable order. `None` when the entity has no live position — an
    /// absent entity sees nothing rather than defaulting to the map origin.
    ///
    /// Visibility is derived on demand and never persisted: there is no
    /// visible-set component, no dirty flag and no save field.
    pub fn visible_cells(&self, entity: Entity) -> Option<BTreeSet<Point>> {
        let origin = {
            let broker = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
            cell_in(&broker, entity)?
        };
        let radius = self.sight_radius(entity);
        Some(tessera_core::fov::visible_cells(
            &self.ctx.map,
            origin,
            radius,
        ))
    }

    /// Whether the entity can see one specific cell right now: the per-cell
    /// form of [`Sim::visible_cells`], early-exiting without building the set.
    ///
    /// This is the query detection policy consumes — one native call per
    /// actor per decision, no set allocation and no script round trip. False
    /// when the viewer has no position, when the cell is out of the zone, or
    /// when terrain occludes it.
    pub fn is_visible(&self, from: Entity, x: i32, y: i32) -> bool {
        let origin = {
            let broker = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
            match cell_in(&broker, from) {
                Some(p) => p,
                None => return false,
            }
        };
        let radius = self.sight_radius(from);
        tessera_core::fov::is_visible(&self.ctx.map, origin, radius, Point::new(x, y))
    }

    /// The player's turn clock (increments once per submitted player action).
    pub fn player_turns_public(&self) -> u64 {
        self.player_turns
    }

    /// The player's pending telegraphed action, as a read-only copy:
    /// `(ability id, started_at tick, duration ticks)`. `None` when nothing is
    /// pending. Never takes the pending state — the completion turn does that.
    pub fn windup_readout(&self) -> Option<(String, u64, u64)> {
        self.ctx
            .pending_windup(self.player)
            .map(|p| (p.ability.clone(), p.started_at, p.duration))
    }

    /// Batch metrics: non-player scheduled turns resolved and the subset the
    /// stagger skip seam consumed (the no-stun-lock ratio numerator).
    pub fn enemy_turns_public(&self) -> (u64, u64) {
        (self.enemy_turns, self.enemy_skips)
    }

    /// The accumulated event log, one entry per player action. Deterministic
    /// for a fixed script and map. This is the seed of the replay format.
    pub fn log(&self) -> &[String] {
        &self.log
    }

    // ---- the player-facing channel ------------------------------------
    //
    // A second, independent ordered stream: the same events rendered for the
    // player, typed rather than stringly. It is empty for every simulation
    // until a projection appends to it, and appending never touches the raw
    // log above — no reordering, no rewriting, no extra line. The seam is
    // deliberately two calls deep (`push` / `messages`), so the raw consumers
    // and the player projection cannot accidentally share a buffer.

    /// The whole player-message channel, oldest first. An ordinary move or wait
    /// never appends to it; a resolved combat or ability action appends one
    /// entry.
    pub fn player_log(&self) -> &crate::player_log::PlayerLog {
        &self.player_log
    }

    /// The player messages in causal (append) order.
    pub fn player_messages(&self) -> &[crate::player_log::PlayerMessage] {
        self.player_log.messages()
    }

    /// Append one player message and return the index it was stored at. This
    /// writes the player channel *only*: the raw log, its lines, their order,
    /// the clocks, the scheduler and the RNG streams are all untouched, so a
    /// replay of this sim is unchanged by what a projection says to the player.
    pub fn push_player_message(&mut self, message: crate::player_log::PlayerMessage) -> usize {
        self.player_log.push(message)
    }

    /// Drain the typed records the action now resolving dispatched. This is
    /// the correlation seam: the boundary that drains the raw event lines drains
    /// these too, so a record here belongs to exactly one action and never
    /// needs timestamp or string heuristics.
    fn drain_player_subevents(&mut self) -> Vec<Subevent> {
        let mut guard = self.player_events.lock().unwrap_or_else(|p| p.into_inner());
        std::mem::take(&mut *guard)
    }

    /// Render one resolved turn into the player channel: at most one message,
    /// built from the action's typed subevents. The raw log, the clocks and the
    /// RNG streams are untouched — only the player channel grows.
    ///
    /// The message's source is the *captured resolution*, not the action label:
    /// a turn whose scheduled action is a move, a wait or a bookkeeping step can
    /// still have resolved a scripted attack or ability at this same boundary
    /// (the scripted turn hook runs here), so a labelled combat action reads the
    /// action and anything else reads the events the boundary drained.
    fn project_player_action(
        &mut self,
        actor: Entity,
        action: TurnAction,
        charged: bool,
        named_ability: Option<String>,
    ) {
        let subevents = self.drain_player_subevents();
        let message = {
            let world = self.bridge.as_ref().and_then(|b| b.world());
            let broker = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
            let names = SimContentNames {
                world: world.as_deref(),
                broker: &broker,
            };
            let origin = cell_in(&broker, self.player);
            let radius = sight_radius_in(&broker, self.player);
            let sees = |cell: Point| match origin {
                Some(origin) => tessera_core::fov::is_visible(&self.ctx.map, origin, radius, cell),
                None => false,
            };
            project_action(
                &ActionContext {
                    actor,
                    action,
                    charged,
                    subevents: &subevents,
                    player: self.player,
                    names: &names,
                    named_ability: named_ability.as_deref(),
                },
                &sees,
            )
        };
        if let Some(message) = message {
            self.push_player_message(message);
        }
    }

    /// The granted ability id at `index`, for a use that cancelled before the
    /// runtime recorded its own `UseAbility` event.
    fn ability_id_at(&self, actor: Entity, index: u16) -> Option<String> {
        let broker = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
        broker
            .typed_part::<tessera_core::effects::Abilities>(
                actor,
                &PartTypeId::new(tessera_core::effects::PART_ABILITIES),
            )?
            .list
            .get(index as usize)
            .cloned()
    }

    /// The actor's first granted ability id (the unnamed-use turn action).
    fn first_ability_id(&self, actor: Entity) -> Option<String> {
        self.ability_id_at(actor, 0)
    }

    /// The player's current `Health.hp` (0 if absent), for the smoke test.
    #[allow(dead_code)] // used by the integration smoke test (crates/tessera/tests)
    pub fn player_health(&self) -> i32 {
        use tessera_core::events::PART_HEALTH;
        self.ctx
            .broker
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .typed_part::<tessera_core::events::Health>(self.player, &PART_HEALTH.into())
            .map(|h| h.hp)
            .unwrap_or(0)
    }

    /// Whether `entity` is currently registered with the scheduler (i.e.
    /// scheduled). Exposed for integration tests of scripted `spawn_at`.
    #[allow(dead_code)] // used by the integration smoke test (crates/tessera/tests)
    pub fn has_scheduled(&self, entity: Entity) -> bool {
        self.scheduler
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .actors()
            .any(|e| e == entity)
    }

    /// Translate the script-facing id returned by `engine.spawn_at` to the
    /// live broker entity (via the shared bridge snapshot). `None` when the id
    /// does not correspond to a scripted spawn.
    #[allow(dead_code)] // used by the integration smoke test (crates/tessera/tests)
    pub fn resolve_script_entity(&self, script_id: u64) -> Option<Entity> {
        self.bridge.as_ref()?.resolve_script_entity(script_id)
    }

    /// The enemy (Zapper)'s current `Health.hp` (0 if absent), for the
    /// smoke test of the player's `Zap` action.
    #[allow(dead_code)] // used by the integration smoke test (crates/tessera/tests)
    pub fn enemy_health(&self) -> i32 {
        let Some(enemy) = self.enemy else {
            return 0;
        };
        use tessera_core::events::PART_HEALTH;
        self.ctx
            .broker
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .typed_part::<tessera_core::events::Health>(enemy, &PART_HEALTH.into())
            .map(|h| h.hp)
            .unwrap_or(0)
    }

    /// The enemy (Zapper)'s scripted `Charge` count, if it carries one.
    #[allow(dead_code)] // used by the integration smoke test (crates/tessera/tests)
    pub fn enemy_charge(&self) -> Option<i64> {
        let enemy = self.enemy?;
        use tessera_core::ecs::PartTypeId;
        use tessera_core::script_part::PartValue;
        let b = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
        let part = b.get_part(enemy, &PartTypeId::new("Charge"))?;
        let sp = part
            .as_any()
            .downcast_ref::<tessera_core::script_part::ScriptPart>()?;
        match sp.0.get("charges") {
            Some(PartValue::Int(n)) => Some(*n),
            _ => None,
        }
    }

    /// Snapshot the sim's full live state into a [`SaveData`] via the hook
    /// registry. Fail-closed: any entity part not in the whitelist returns
    /// [`SaveError::UnserializablePart`]. A save captures *state*, not event
    /// handlers or blueprint wiring — those are re-registered on load exactly
    /// as at zone start ([`Sim::load`]).
    // NB: exercised by the unit/integration tests and the snapshot_smoke
    // example; the CLI --save binding lands with the headless console work.
    #[allow(dead_code)]
    pub fn save(&self, hooks: &SaveHooks) -> Result<SaveData, SaveError> {
        let broker = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
        let snapshot = snapshot_entities(&broker, hooks)?;
        let scheduler = self.scheduler.lock().unwrap_or_else(|p| p.into_inner());
        let actors = scheduler
            .actors()
            .map(|e| {
                (
                    e.to_bits().get(),
                    scheduler.energy(e).unwrap_or(0),
                    scheduler.speed(e).unwrap_or(BASE_SPEED),
                )
            })
            .collect();
        Ok(SaveData {
            version: SAVE_FORMAT_VERSION,
            zone_id: self.ctx.map.id.clone(),
            next_entity_bits: snapshot.next_entity_bits,
            entities: snapshot.entities,
            player: Some(self.player.to_bits().get()),
            clock: scheduler.ticks(),
            actors,
            rng: self.ctx.rng.clone(),
            streams: self.ctx.streams().clone(),
            player_turns: self.player_turns,
            facing: self.facing,
            pending_windups: self
                .ctx
                .pending_windups()
                .iter()
                .map(|(e, p)| (e.to_bits().get(), p.clone()))
                .collect(),
        })
    }

    /// Rebuild a sim from a saved snapshot. The zone is *not* serialized (it is
    /// a pure function of the pack), so the caller provides it — and the saved
    /// `zone_id` must match it or this returns
    /// [`SaveError::ZoneMismatch`] (saves are pack-specific; fail closed
    /// rather than teleport entities into a different map).
    ///
    /// Re-registers the demo world's default handlers exactly as [`Sim::new()`] /
    /// [`Sim::from_shared`] do at zone start (event handlers are wiring, not
    /// state, and are never saved), restores the exact entity ids so
    /// deterministic id-ordering is preserved, and restores the scheduler
    /// clock/actor energies, the ChaCha8 RNG stream, the player, facing and
    /// player-turn clock. On load the event log starts empty.
    #[allow(dead_code)] // exercised by tests + the snapshot_smoke example
    pub fn load(
        data: SaveData,
        zone: Zone,
        hooks: &SaveHooks,
        bridge: Option<ScriptBridge>,
    ) -> Result<Self, SaveError> {
        if data.zone_id != zone.id {
            return Err(SaveError::ZoneMismatch {
                saved: data.zone_id.clone(),
                current: zone.id,
            });
        }
        // Restore the broker at exact saved entity ids with all parts. Keep a
        // bridge's existing Arc and replace its contents in place: all of the
        // host's WorldAccess clones then observe the same broker as the sim.
        let restored_broker = restore_broker(&data, hooks)?;
        let broker = bridge
            .as_ref()
            .map(ScriptBridge::broker)
            .unwrap_or_else(|| Arc::new(RwLock::new(EntityBroker::new())));

        // Restore the scheduler state of record: clock + (entity, energy,
        // speed). Fail closed on an entity id that no longer resolves.
        let mut sched_actors = Vec::new();
        for (bits, energy, speed) in &data.actors {
            let e = Entity::from_bits(*bits).ok_or_else(|| SaveError::PartRestore {
                name: "ActorEnergy".into(),
                msg: format!("saved actor entity id {bits:#x} does not resolve"),
            })?;
            sched_actors.push((
                e,
                ActorEnergy {
                    speed: *speed,
                    energy: *energy,
                },
            ));
        }
        let scheduler = Arc::new(Mutex::new(Scheduler::restore(data.clock, sched_actors)));

        // Player entity: the saved handle, restored into the live broker.
        let player =
            data.player
                .and_then(Entity::from_bits)
                .ok_or_else(|| SaveError::PartRestore {
                    name: "Player".into(),
                    msg: "save has no valid player entity".into(),
                })?;

        if let Some(b) = &bridge {
            b.replace_broker(restored_broker);
        } else {
            *broker.write().unwrap_or_else(|p| p.into_inner()) = restored_broker;
        }

        // Live context over the restored broker, re-registering the default
        // handlers (never saved — wiring is re-created at zone start).
        let mut ctx = SimContext::shared(broker.clone(), zone, data.rng);
        // Restore every named stream exactly where it stood, so a save taken
        // mid-fight resumes combat draws from the same point.
        ctx.restore_streams(data.streams.clone());
        // Restore pending telegraphed wind-ups exactly: the entry carries the
        // start tick and duration, so a save taken mid-telegraph completes on
        // the same turn after a load.
        ctx.restore_pending_windups(data.pending_windups.clone())
            .map_err(|e| SaveError::PartRestore {
                name: "PendingWindup".into(),
                msg: e.to_string(),
            })?;
        let event_lines = Arc::new(Mutex::new(Vec::new()));
        let player_events = Arc::new(Mutex::new(Vec::new()));
        install_default_handlers(
            &mut ctx,
            bridge.as_ref(),
            event_lines.clone(),
            player_events.clone(),
        );
        let recompute_handler =
            install_recompute_derived(&mut ctx, bridge.as_ref(), scheduler.clone());
        let ability_recompute_handler = install_recompute_abilities(&mut ctx, bridge.as_ref());
        let stats_armed = bridge
            .as_ref()
            .is_some_and(|b| b.has_event_handler("RecomputeDerived"));

        // The reference enemy is the first scheduled non-player actor
        // (deterministic entity-id order); matches how `from_shared` treats the
        // demo's single scheduled goblin after a reload.
        let enemy = {
            let s = scheduler.lock().unwrap_or_else(|p| p.into_inner());
            s.actors().find(|e| *e != player)
        };
        if let Some(b) = &bridge {
            b.set_sim_world_state(ctx.map.clone(), scheduler.clone(), player);
            b.set_stats_armed(stats_armed);
        }

        let mut sim = Sim {
            ctx,
            scheduler,
            player,
            bridge,
            enemy,
            facing: data.facing,
            log: Vec::new(),
            // A loaded world starts with an empty player channel: the stream is
            // presentation state rebuilt from events, so it is not part of the
            // save and never was.
            player_log: crate::player_log::PlayerLog::new(),
            player_events,
            event_lines,
            player_turns: data.player_turns,
            enemy_turns: 0,
            enemy_skips: 0,
            recompute_handler,
            ability_recompute_handler,
            stats_armed,
        };
        // Restore-recompute : a loaded world gets live derived
        // values for every restored stat-ful entity, in entity-id order,
        // before the next scheduled action.
        sim.recompute_live();
        Ok(sim)
    }

    /// Draw `n` values from a named RNG stream. Deterministic replay tooling and
    /// tests use this to compare stream positions across runs; the stream is the
    /// same one the simulation draws from for its label.
    pub fn stream_draw(&mut self, label: &str, n: u32) -> Vec<u32> {
        (0..n).map(|_| self.ctx.stream(label).next_u32()).collect()
    }

    /// Submit one player action: run the scheduler until the player's turn
    /// comes up, then dispatch the corresponding event. A wall-blocked move is
    /// cancelled by the EARLY handler (no energy charged, position unchanged).
    ///
    /// `Zap` operators the player's scripted strike: `Attack` toward the last
    /// faced direction (matching the reference demo mapping). When an
    /// enemy is scheduled, any enemy turns that become ready ahead of the
    /// player's are resolved first (the enemy attacks the player), so the
    /// shared dispatch path is exercised for both sides.
    pub fn submit_action(&mut self, action: PlayerAction) -> anyhow::Result<TurnReport> {
        // A scripted `Attributes`/`Level` write from the previous turn's
        // dispatch recomputes before this action resolves (the dirtying
        // table's "pending set_part path", ).
        self.drain_recompute_queue();
        // The player may have respawned since the last action: re-sync the
        // live player entity from the shared bridge snapshot (a scripted
        // respawn creates a *new* Player entity).
        self.sync_player();
        // Advance until the player is ready. If a non-player actor becomes
        // ready first, resolve its turn via the script policy (ActorTurnStart
        // -> Step/Attack/Wander) and keep going. This lets the goblin act on
        // the scheduler's clock (chase, attack, wander, respawned goblins too)
        // while preserving the exactly-once player-action contract.
        loop {
            let mut sched = self
                .scheduler
                .lock()
                .map_err(|_| anyhow::anyhow!("scheduler lock poisoned"))?;
            if let Err(stalled) = sched.advance_until_ready() {
                anyhow::bail!("{stalled}");
            }
            let player_ready = sched.ready().contains(&self.player);
            if player_ready {
                break;
            }
            // Resolve the turn of the first ready non-player actor. This is
            // the general rule (works for the original enemy and for a
            // respawned goblin scheduled later), not a fixed-entity shortcut.
            let other = sched.ready().into_iter().find(|e| *e != self.player);
            if let Some(actor) = other {
                drop(sched);
                self.take_scripted_turn(actor)?;
                self.sync_player();
                continue;
            }
            // No non-player actor and player not ready: can't happen (advance
            // guarantees somebody is ready), but bail rather than spin.
            anyhow::bail!("no actor became ready");
        }
        let from = self
            .ctx
            .position(self.player)
            .map(|p| (p.x, p.y))
            .unwrap_or((0, 0));
        let turn = match action {
            PlayerAction::Move { dx, dy } => {
                self.facing = (dx, dy);
                self.step_or_bump(self.player, Point::new(from.0 + dx, from.1 + dy))
            }
            PlayerAction::Wait => TurnAction::Wait,
            PlayerAction::Zap => {
                // The player's scripted strike: Attack a target in the last
                // faced cell. With no live target there the Attack cancels (or
                // the scripted handler vetoes when out of charges).
                let (dx, dy) = self.facing;
                let target = Point::new(from.0 + dx, from.1 + dy);
                TurnAction::Attack(self.target_at(target))
            }
            PlayerAction::Bash => match self.enemy {
                // Shield Bash the reference enemy (the ability path: the
                // scheduler resolves the player's first granted ability and
                // the native effect runtime spends a charge and resolves the
                // declarative damage/status/push).
                Some(e) => TurnAction::UseAbility { target: e },
                // No reference enemy to bash: the turn is a no-op.
                None => TurnAction::Wait,
            },
            // A bar slot the player picked: the scheduler resolves the index
            // against the granted list and the native runtime enforces pool,
            // cooldown and legality. The aim cell rides along untouched.
            PlayerAction::UseAbility { index, target, at } => {
                TurnAction::UseAbilityNamed { index, target, at }
            }
        };
        let report = {
            // Player-turn clock: increment *before* the player's turn resolves
            // so the turn's ActorTurnStart handler observes the incremented
            // count; "after N player turns" is defined on submitted actions,
            // cancelled or not. Mirrored into the shared bridge snapshot so
            // scripts read the same clock via `engine.player_turns()`.
            self.player_turns += 1;
            if let Some(b) = &self.bridge {
                b.set_player_turns(self.player_turns);
            }
            self.take_turn(self.player, turn)?
        };
        Ok(report)
    }

    /// Re-point `self.player` at the live player entity. A scripted respawn
    /// (goblin policy on `Death`) despawns the old player and spawns a fresh
    /// one via `engine.spawn_at("Player", ...)`, so `self.player` must follow
    /// the shared snapshot's current player id between actions.
    fn sync_player(&mut self) {
        let Some(bridge) = &self.bridge else {
            return;
        };
        let Some(id) = bridge.player_id() else {
            return;
        };
        // The shared player id is the real broker entity bits; `from_bits`
        // reconstructs it exactly like `entity_to_id` produced it.
        if let Some(e) = Entity::from_bits(id) {
            self.player = e;
        }
    }

    /// The native targeting preview for `mode` aimed at `at`: the legal entity
    /// set and the ray/footprint cells the native queries return. A pure read —
    /// it dispatches nothing and never advances a clock or a stream, so the
    /// input layer can draw a preview every frame.
    pub fn target_preview(
        &self,
        mode: tessera_core::kinds::AbilityTarget,
        at: Option<Point>,
    ) -> tessera_core::targeting::TargetPreview {
        self.ctx.target_preview(self.player, mode, at)
    }

    /// The live player's granted ability ids, in declared order (the ability
    /// bar's slot order).
    pub fn player_ability_ids(&self) -> Vec<String> {
        let b = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
        b.typed_part::<tessera_core::effects::Abilities>(
            self.player,
            &tessera_core::ecs::PartTypeId::new(tessera_core::effects::PART_ABILITIES),
        )
        .map(|a| a.list.clone())
        .unwrap_or_default()
    }

    /// The live entity (enemy, then player) standing at a grid cell, if any.
    /// Deterministic prioritization is not content-dependent: the demo enemy
    /// is the only other scheduled actor, so this resolves the Zapper.
    fn target_at(&self, cell: Point) -> hecs::Entity {
        let mut at = Vec::new();
        for (e, _p) in self.entities_at(cell) {
            if self.enemy == Some(e) {
                return e;
            }
            if e == self.player {
                return e;
            }
            at.push(e);
        }
        at.first().copied().unwrap_or(self.player)
    }

    /// All live entities carrying a `Position` at the given cell.
    fn entities_at(&self, cell: Point) -> Vec<(Entity, Point)> {
        use tessera_core::events::PART_POSITION;
        let b = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
        let mut out = Vec::new();
        for entity in {
            let sched = self.scheduler.lock().unwrap_or_else(|p| p.into_inner());
            sched.actors().collect::<Vec<_>>()
        } {
            if let Some(pos) =
                b.typed_part::<tessera_core::events::Position>(entity, &PART_POSITION.into())
                && pos.x == cell.x
                && pos.y == cell.y
            {
                out.push((entity, Point::new(pos.x, pos.y)));
            }
        }
        out
    }
    /// Resolve one actor's scheduled turn, logging the event line, then forward
    /// the scripted event to the host (if a bridge is attached) so `engine.on`
    /// handlers share this dispatch. Used for both the player (in
    /// `submit_action`) and the enemy (Zapper).
    fn take_turn(&mut self, actor: Entity, action: TurnAction) -> anyhow::Result<TurnReport> {
        self.take_turn_inner(actor, action, true)
    }

    /// [`Self::take_turn`] with control over the `ActorTurnStart` forwarding:
    /// the policy-driven player turn has already dispatched the hook to derive
    /// its action and must not run it twice.
    fn take_turn_inner(
        &mut self,
        actor: Entity,
        action: TurnAction,
        forward_start: bool,
    ) -> anyhow::Result<TurnReport> {
        let from = self
            .ctx
            .position(actor)
            .map(|p| (p.x, p.y))
            .unwrap_or((0, 0));
        let report = {
            let mut sched = self.scheduler.lock().unwrap_or_else(|p| p.into_inner());
            sched.take_turn(&mut self.ctx, actor, action)?
        };
        // Post-turn derived-speed net: status dirtying recomputed during the
        // turn (under the scheduler lock); sync the rows now that the lock is
        // free so the next accumulation uses the cache .
        self.sync_derived_speeds();
        self.log.push(self.format_log_line(&report, from));
        // Nested native event lines for this turn (the headless mapping:
        // `UseAbility`'s turn line, then the causal `TakeDamage`/`ApplyStatus`
        // lines the LATE observers queued during dispatch).
        self.log.extend(drain_event_lines(&self.event_lines));
        let named = match report.action {
            TurnAction::UseAbilityNamed { index, .. } => self.ability_id_at(actor, index),
            TurnAction::UseAbility { .. } => self.first_ability_id(actor),
            _ => None,
        };
        self.project_player_action(actor, report.action, report.charged, named);
        // Drains any deaths observed during the turn *after* the scheduler
        // lock is released, so the respawn policy's spawn/despawn can mutate
        // the scheduler without re-entering the lock.
        if let Some(b) = &self.bridge {
            b.drain_deaths();
        }
        // Scripted dispatch: the host's `engine.on` handlers share the same
        // broker, so e.g. a Zapper's scripted LATE Attack handler stacks its
        // zap on the native base hit, and a goblin AI acting on the exposed
        // `ActorTurnStart` hook can read the world. We forward the hook for
        // every actor turn, then the actor's own action event.
        if self.bridge.is_some() {
            if forward_start {
                self.forward_actor_turn_start(actor);
            }
            self.forward_scripted_action(actor, action);
        }
        Ok(report)
    }

    /// Resolve a **non-player** actor's turn through the script policy: run the
    /// `ActorTurnStart` hook (forwarding to the host and collecting the queued
    /// Step/Attack/Wander turn actions), translate the first one into a
    /// scheduler [`TurnAction`], and take the turn. When no script handler
    /// queues an action (e.g. a Zapper whose script only hooks `Attack`, or a
    /// goblin with no AI script in a test), fall back to the legacy default —
    /// attack the player — so the existing Zapper / no-AI interactions are
    /// unchanged.
    fn take_scripted_turn(&mut self, actor: Entity) -> anyhow::Result<TurnReport> {
        // Same pre-turn recompute drain as the player path (a scripted stat
        // write during the player's turn recomputes before the enemy acts).
        self.drain_recompute_queue();
        let pending = self.forward_actor_turn_start(actor);
        let action = self
            .pending_to_turn_action(actor, &pending)
            .unwrap_or(TurnAction::Attack(self.player));
        let from = self
            .ctx
            .position(actor)
            .map(|p| (p.x, p.y))
            .unwrap_or((0, 0));
        let mut report = {
            let mut sched = self.scheduler.lock().unwrap_or_else(|p| p.into_inner());
            sched.take_turn(&mut self.ctx, actor, action)?
        };
        // Progress rule for scheduled actors: an action the native pipeline
        // rejects (out of weapon reach, a wall, a blocking occupant) charges
        // no energy, so the scheduler would hand this actor the same turn
        // again on the next pass and the clock would never advance past it —
        // the player would never act again. A scheduled turn is always a step
        // of the clock, so an actor whose action was rejected waits that turn
        // out instead. (The player's own cancelled actions stay free: the
        // player is externally driven, so nothing spins on them.)
        if !report.charged {
            report = {
                let mut sched = self.scheduler.lock().unwrap_or_else(|p| p.into_inner());
                sched.take_turn(&mut self.ctx, actor, TurnAction::Wait)?
            };
        }
        // Post-turn derived-speed net (same as the player path).
        self.sync_derived_speeds();
        self.enemy_turns += 1;
        if report.skipped {
            self.enemy_skips += 1;
        }
        self.log.push(self.format_log_line(&report, from));
        // Nested native event lines for this actor's turn (same mapping as the
        // player path — a staggered goblin, for instance, logs no Attack line).
        self.log.extend(drain_event_lines(&self.event_lines));
        let named = match report.action {
            TurnAction::UseAbilityNamed { index, .. } => self.ability_id_at(actor, index),
            TurnAction::UseAbility { .. } => self.first_ability_id(actor),
            _ => None,
        };
        self.project_player_action(actor, report.action, report.charged, named);
        // Drain deaths observed during the turn once the scheduler lock is
        // released (the respawn policy mutates the scheduler).
        if let Some(b) = &self.bridge {
            b.drain_deaths();
        }
        // Forward the *resolved* action (the scheduler may have replaced it —
        // e.g. a staggered actor's skip turns an Attack into a Wait), so
        // scripted LATE handlers only see what actually happened.
        if self.bridge.is_some() {
            self.forward_scripted_action(actor, report.action);
        }
        Ok(report)
    }

    /// Translate the first turn-action pending for `actor` into a scheduler
    /// [`TurnAction`]. Step -> MoveTo; Attack -> resolve defender and Attack;
    /// Wander -> a native seeded walkable-empty neighbor step (or Wait when the
    /// actor is boxed in). Actions queued for other entities are skipped.
    fn pending_to_turn_action(
        &mut self,
        actor: Entity,
        pending: &[tessera_script::PendingAction],
    ) -> Option<TurnAction> {
        use tessera_script::PendingAction;
        let actor_id = entity_to_id(actor);
        for pa in pending {
            match pa {
                PendingAction::Step { entity, x, y } if *entity == actor_id => {
                    return Some(self.step_or_bump(actor, Point::new(*x, *y)));
                }
                PendingAction::Attack { attacker, defender } if *attacker == actor_id => {
                    if let Some(bridge) = &self.bridge
                        && let Some(e) = bridge.resolve_script_entity(*defender)
                    {
                        return Some(TurnAction::Attack(e));
                    }
                    if let Some(e) = Entity::from_bits(*defender) {
                        return Some(TurnAction::Attack(e));
                    }
                    return None;
                }
                PendingAction::Wander { entity } if *entity == actor_id => {
                    return Some(self.native_wander(actor));
                }
                PendingAction::Ability {
                    entity,
                    ability,
                    target,
                } if *entity == actor_id => {
                    // The policy names the ability; native maps it to the
                    // actor's granted-list index (the turn action is Copy and
                    // carries no string). An ability the actor does not own
                    // resolves to no action (the turn waits).
                    let index = {
                        let b = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
                        b.typed_part::<tessera_core::effects::Abilities>(
                            actor,
                            &tessera_core::ecs::PartTypeId::new(
                                tessera_core::effects::PART_ABILITIES,
                            ),
                        )
                        .and_then(|a| a.list.iter().position(|id| id == ability))
                    };
                    let target = self
                        .bridge
                        .as_ref()
                        .and_then(|b| b.resolve_script_entity(*target))
                        .or_else(|| Entity::from_bits(*target))?;
                    return index.map(|i| TurnAction::UseAbilityNamed {
                        index: i as u16,
                        target,
                        // A scripted use names an entity only; the aim cell is
                        // the player-input path's.
                        at: None,
                    });
                }
                _ => {}
            }
        }
        None
    }

    /// Build the turn action for `actor` entering `to`: a Caves-of-Qud bump. A
    /// live, attackable actor at the destination makes it an `Attack` on that
    /// defender (the mover does NOT move, and the attack costs the normal
    /// attack energy); any other target is a plain `MoveTo`, which a wall or a
    /// blocking non-combat occupant cancels downstream with no energy cost.
    /// Used by both the player's move action and the scripted goblin `Step`,
    /// so a goblin stepping onto the player bumps it instead of overlapping.
    fn step_or_bump(&self, actor: Entity, to: Point) -> TurnAction {
        match self.ctx.tile_entry(to, actor) {
            TileEntry::Bump(defender) => TurnAction::Attack(defender),
            _ => TurnAction::MoveTo(to),
        }
    }

    /// Dispatch one named ability use for the player outside the energy
    /// scheduler: a fixed ability id, an explicit target and an optional aim
    /// cell, with no turn charged. The native effect runtime resolves it
    /// exactly as a scheduled use does, so a headless trace can walk a whole
    /// kit deterministically. Returns whether the use resolved (a cancelled
    /// use — empty pool, live cooldown, no legal target — returns `false`).
    pub fn use_ability_now(
        &mut self,
        ability: &str,
        target: Entity,
        at: Option<Point>,
    ) -> anyhow::Result<bool> {
        let outcome = self.ctx.dispatch(UseAbility {
            user: self.player,
            ability: ability.to_string(),
            target,
            at,
        })?;
        self.drain_recompute_queue();
        self.log.extend(drain_event_lines(&self.event_lines));
        let charged = !matches!(outcome, EventOutcome::Cancelled { .. });
        self.project_player_action(
            self.player,
            TurnAction::UseAbility { target },
            charged,
            Some(ability.to_string()),
        );
        Ok(charged)
    }

    /// Native seeded wander primitive: pick one of the actor's walkable-empty
    /// neighbours (fixed order) via a deterministic per-entity fork of the
    /// sim RNG, or `Wait` when none exists. This is the "one native call"
    /// behind `engine.wander` (the host surfaces the request as a pending
    /// Wander action; the sim owns the seeded pick).
    fn native_wander(&mut self, actor: Entity) -> TurnAction {
        use tessera_core::events::Position;
        let Some(pos) = self.ctx.position(actor) else {
            return TurnAction::Wait;
        };
        // Fixed 8-neighbour order (row-major by dy, then dx).
        const NB: [(i32, i32); 8] = [
            (0, -1),
            (1, -1),
            (1, 0),
            (1, 1),
            (0, 1),
            (-1, 1),
            (-1, 0),
            (-1, -1),
        ];
        let zone = self.ctx.map.clone();
        let mut opts: Vec<(i32, i32)> = Vec::new();
        for (dx, dy) in NB {
            let (nx, ny) = (pos.x + dx, pos.y + dy);
            if !zone.is_walkable(nx, ny) {
                continue;
            }
            let b = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
            let occ = b
                .entities_with_part(tessera_core::events::PART_POSITION)
                .iter()
                .any(|e| {
                    b.typed_part::<Position>(
                        *e,
                        &tessera_core::ecs::PartTypeId::new(tessera_core::events::PART_POSITION),
                    )
                    .map(|p| p.x == nx && p.y == ny)
                    .unwrap_or(false)
                });
            if !occ {
                opts.push((nx, ny));
            }
        }
        if opts.is_empty() {
            return TurnAction::Wait;
        }
        let mut rng = self.ctx.rng.fork(entity_to_id(actor));
        let i = rng.below(opts.len() as u32) as usize;
        let (ox, oy) = opts[i];
        TurnAction::MoveTo(Point::new(ox, oy))
    }

    /// Forward the actor's `ActorTurnStart` to the script host: the exposed
    /// turn hook (`engine.on("ActorTurnStart", ...)`) that lets a script
    /// policy react to any actor's turn with the read/nav API. Returns the
    /// turn actions the handlers queued (Step/Attack/Wander), so the caller can
    /// resolve the goblin's turn from script policy instead of a hardcoded one.
    fn forward_actor_turn_start(&mut self, actor: Entity) -> Vec<tessera_script::PendingAction> {
        let Some(bridge) = &self.bridge else {
            return Vec::new();
        };
        let host = bridge.host.clone();
        let actor_id = entity_to_id(actor);
        let mut params = int_params(&[("actor", actor_id as i64)]);
        if let Some(w) = bridge.world_state_id() {
            params.push(("world_state", mlua::Value::Integer(w as i64)));
        }
        // The player lands in the dispatch snapshot too, so handlers can read
        // the player's parts (e.g. the Shield Bash assertion reads the
        // attacker's native `Charges` pool via `engine.get_part`).
        if let Some(p) = bridge.player_id() {
            params.push(("player", mlua::Value::Integer(p as i64)));
        }
        let mut h = match host.lock() {
            Ok(h) => h,
            Err(_) => return Vec::new(),
        };
        let res = h.dispatch("ActorTurnStart", actor_id, &params);
        for line in h.drain_log() {
            self.log.push(line);
        }
        res.pending_actions
    }

    /// Forward an actor's action event to the script host and append
    /// deterministic evidence of each script-handler outcome to the event log.
    fn forward_scripted_action(&mut self, actor: Entity, action: TurnAction) {
        let TurnAction::Attack(defender) = action else {
            return;
        };
        let Some(bridge) = &self.bridge else {
            return;
        };
        let host = bridge.host.clone();
        let attacker_id = entity_to_id(actor);
        let defender_id = entity_to_id(defender);
        let params = int_params(&[
            ("attacker", attacker_id as i64),
            ("defender", defender_id as i64),
        ]);
        let mut h = match host.lock() {
            Ok(h) => h,
            Err(_) => return,
        };
        let res = h.dispatch("Attack", defender_id, &params);
        for ev in &res.outcomes {
            let line = match ev {
                tessera_script::HandlerOutcome::Passed => {
                    format!("SCRIPT Attack attacker={attacker_id} defender={defender_id} passed")
                }
                tessera_script::HandlerOutcome::Vetoed => {
                    format!("SCRIPT Attack defender={defender_id} veto")
                }
                tessera_script::HandlerOutcome::Errored { error } => {
                    format!("SCRIPT Attack ERROR {error}")
                }
                tessera_script::HandlerOutcome::Quarantined { script, event } => {
                    format!("SCRIPT Attack QUARANTINE {script}/{event}")
                }
            };
            self.log.push(line);
        }
        for err in &res.apply_errors {
            self.log.push(format!("SCRIPT Attack APPLY_ERROR {err}"));
        }
        // Capture this dispatch's `engine.log` messages (e.g. the Zapper's
        // "zapper zaps <id>") into the same event log, so `--headless` prints
        // observable script evidence alongside the native event lines.
        for line in h.drain_log() {
            self.log.push(line);
        }
    }

    /// Pretty-print one event-log line: stable one-event-per-line format
    /// `KEY <Event::NAME> tick=..` with the outcome for moves and ability
    /// uses.
    fn format_log_line(&self, report: &TurnReport, from: (i32, i32)) -> String {
        match report.action {
            TurnAction::MoveTo(to) => {
                let outcome = if report.charged {
                    "handled"
                } else {
                    "cancelled"
                };
                format!(
                    "EVENT Move tick={} from=({},{}) to=({},{}) {}",
                    report.tick, from.0, from.1, to.x, to.y, outcome
                )
            }
            TurnAction::UseAbility { target } => {
                let outcome = if report.charged {
                    "handled"
                } else {
                    "cancelled"
                };
                format!(
                    "EVENT UseAbility tick={} target={} {}",
                    report.tick,
                    entity_to_id(target),
                    outcome
                )
            }
            TurnAction::UseAbilityNamed { index, target, at } => {
                let outcome = if report.charged {
                    "handled"
                } else {
                    "cancelled"
                };
                let aim = match at {
                    Some(p) => format!("({},{})", p.x, p.y),
                    None => "-".to_string(),
                };
                format!(
                    "EVENT UseAbility tick={} slot={} target={} at={} {}",
                    report.tick,
                    index + 1,
                    entity_to_id(target),
                    aim,
                    outcome
                )
            }
            TurnAction::Wait => format!("EVENT Wait tick={}", report.tick),
            _ => format!("EVENT {:?} tick={}", report.action, report.tick),
        }
    }

    /// The headless map text: terrain grid with every renderable entity's
    /// tile glyph drawn on top at its cell (deterministic entity-id order).
    /// The player keeps `@` (its `creature.player` glyph); the goblin is
    /// visibly `g` at its position — the demo's draw mapping, not just a log
    /// entry. A pure reader like [`Self::renderables`].
    pub fn text_map(&self, tiles: &TileRegistry) -> String {
        let floor = tile_glyph(tiles, "terrain.floor");
        let wall = tile_glyph(tiles, "terrain.wall");
        let width = self.ctx.map.width;
        let height = self.ctx.map.height;
        let mut grid: Vec<char> = vec![floor; width * height];
        for y in 0..height {
            for x in 0..width {
                if !self.ctx.map.is_walkable(x as i32, y as i32) {
                    grid[y * width + x] = wall;
                }
            }
        }
        for t in self.renderables() {
            let (x, y) = (t.x as usize, t.y as usize);
            if x < width && y < height {
                grid[y * width + x] = tile_glyph(tiles, &t.tile);
            }
        }
        let mut s = String::with_capacity(grid.len() + height);
        for y in 0..height {
            s.extend(&grid[y * width..(y + 1) * width]);
            s.push('\n');
        }
        s
    }

    /// One line per rendered entity for the headless demo readout — the text
    /// that names the map's glyphs and their live numbers:
    ///
    /// `@ creature.player id=3 (2,2) HP 20/36  Acc 0  Dodge 0  Def 0  Spd 98`
    ///
    /// Glyph, draw tile, id and position come from the live parts; `HP
    /// cur/max` plus the five derived stats come from the cached [`Derived`]
    /// part (absent on legacy entities, which print `HP <hp>` only).
    /// Read-only: never dispatches, never mutates.
    pub fn demo_entity_lines(&self, tiles: &TileRegistry) -> String {
        use tessera_core::effects::{Derived, PART_DERIVED};
        use tessera_core::events::{Health, PART_HEALTH, PART_POSITION, Position};
        use tessera_core::world::RenderTile;
        let b = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
        let mut rows: Vec<(u64, String)> = b
            .entities_with_part(PART_POSITION)
            .into_iter()
            .filter_map(|e| {
                let id = e.to_bits().get();
                let pos = b.typed_part::<Position>(e, &PART_POSITION.into())?;
                let rt = b.world().get::<&RenderTile>(e).ok()?;
                let tile = rt.tile.clone();
                let glyph = match tiles.get(&tile).visual {
                    tessera_core::tiles::TileVisual::Glyph { ch } => ch,
                };
                let hp = b
                    .typed_part::<Health>(e, &PART_HEALTH.into())
                    .map(|h| h.hp)
                    .unwrap_or(0);
                let line = match b.typed_part::<Derived>(e, &tessera_core::ecs::PartTypeId::new(PART_DERIVED)) {
                    Some(d) => {
                        let max = d.values.get("max_hp").copied().unwrap_or(0);
                        let v = |k: &str| d.values.get(k).copied().unwrap_or(0);
                        format!(
                            "{glyph} {tile} id={id} ({},{}) HP {hp}/{max}  Acc {}  Dodge {}  Def {}  Spd {}",
                            pos.x,
                            pos.y,
                            v("accuracy"),
                            v("dodge"),
                            v("defense"),
                            v("speed")
                        )
                    }
                    None => format!("{glyph} {tile} id={id} ({},{}) HP {hp}", pos.x, pos.y),
                };
                Some((id, line))
            })
            .collect();
        rows.sort_by_key(|(id, _)| *id);
        if rows.is_empty() {
            return "(no renderable entities)".to_string();
        }
        rows.into_iter()
            .map(|(_, line)| line)
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The headless twin of the windowed draw path: the frame's cells for the
    /// player's current view — visible terrain, and the entities standing on
    /// visible cells, in row-major order. Everything outside the player's
    /// derived visible set is omitted, so this returns fewer than
    /// `width * height` cells whenever the map is partly out of sight.
    ///
    /// A pure reader, like [`Sim::visible_cells`]. It exists so the renderer
    /// and the headless frame consumer take their visibility from the same
    /// native query and cannot drift apart.
    pub fn drawn_cells(&self, tiles: &TileRegistry, atlas: &Atlas) -> Vec<Cell> {
        let visible = self.visible_cells(self.player).unwrap_or_default();
        build_visible_cells_at(
            &self.ctx.map,
            tiles,
            atlas,
            &self.renderables(),
            &visible,
            (0, 0),
        )
    }

    /// The map as the player's view draws it: a glyph where a cell is visible,
    /// a space where it is not. The drawn cells of [`Sim::drawn_cells`] and
    /// this text agree cell for cell, which is what makes a headless run
    /// evidence of what the windowed frame shows.
    pub fn text_map_visible(&self, tiles: &TileRegistry) -> String {
        let floor = tile_glyph(tiles, "terrain.floor");
        let wall = tile_glyph(tiles, "terrain.wall");
        let width = self.ctx.map.width;
        let height = self.ctx.map.height;
        let visible = self.visible_cells(self.player).unwrap_or_default();
        let mut grid: Vec<char> = vec![' '; width * height];
        for y in 0..height {
            for x in 0..width {
                if !visible.contains(&Point::new(x as i32, y as i32)) {
                    continue;
                }
                grid[y * width + x] = if self.ctx.map.is_walkable(x as i32, y as i32) {
                    floor
                } else {
                    wall
                };
            }
        }
        for t in self.renderables() {
            let (x, y) = (t.x as usize, t.y as usize);
            if x < width && y < height && visible.contains(&Point::new(t.x, t.y)) {
                grid[y * width + x] = tile_glyph(tiles, &t.tile);
            }
        }
        let mut s = String::with_capacity(grid.len() + height);
        for y in 0..height {
            s.extend(&grid[y * width..(y + 1) * width]);
            s.push('\n');
        }
        s
    }

    /// One line per positioned entity naming what the two native sight queries
    /// report right now: whether the player can see it, and whether it can see
    /// the player. These are the same per-cell questions the detection policy
    /// consumes, so the line shows occlusion standing in front of detection
    /// rather than a proximity reading.
    pub fn demo_sight_lines(&self) -> String {
        use tessera_core::events::{PART_POSITION as PART_POS, Position as Pos};
        let mut positions: Vec<(u64, Entity, i32, i32)> = {
            let b = self.ctx.broker.read().unwrap_or_else(|p| p.into_inner());
            b.entities_with_part(PART_POS)
                .into_iter()
                .filter_map(|e| {
                    let id = e.to_bits().get();
                    let pos = b.typed_part::<Pos>(e, &PART_POS.into())?;
                    Some((id, e, pos.x, pos.y))
                })
                .collect()
        };
        positions.sort_by_key(|(id, _, _, _)| *id);
        if positions.is_empty() {
            return "(no positioned entities)".to_string();
        }
        let (px, py) = self.position();
        let mut rows: Vec<String> = Vec::with_capacity(positions.len());
        for (id, entity, x, y) in positions {
            let sees = self.is_visible(self.player, x, y);
            // Whether the entity's own view covers the player's cell, i.e. the
            // question the detection policy asks before it reacts.
            let seen_by = self.is_visible(entity, px, py);
            rows.push(format!(
                "sight id={id} ({x},{y}) drawn={sees} sees_player={seen_by}"
            ));
        }
        rows.join("\n")
    }

    /// Schedule an already-spawned entity as a clock actor (the batch-runner
    /// seam: a scenario spawns several enemies before the clock starts, and
    /// each of them takes ordinary scheduled turns through its policy).
    pub fn schedule_actor(&mut self, entity: Entity) -> Result<(), String> {
        let speed = self
            .ctx
            .broker
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .typed_part::<ActorEnergy>(entity, &PART_ENERGY.into())
            .map(|a| a.speed)
            .unwrap_or(BASE_SPEED);
        let mut sched = self
            .scheduler
            .lock()
            .map_err(|_| "scheduler lock poisoned".to_string())?;
        sched.add_actor(entity, ActorEnergy::at_threshold(speed));
        Ok(())
    }

    /// Re-seed the context's master RNG (the per-run determinism seam: a batch
    /// runner builds a fresh sim per run and seeds it from the run's named
    /// stream, so every run is reproducible on its own). No named stream
    /// exists yet at construction time, so this cannot strand cached state.
    pub fn reseed(&mut self, seed: u64) {
        self.ctx.rng = SimRng::from_seed(seed);
    }

    /// Take the player's turn from its own script policy: advance the clock
    /// until the player is ready (resolving other actors' policy turns on the
    /// way), run the player's `ActorTurnStart` handlers, and resolve the first
    /// queued action. A policy that queues nothing waits — the deliberate
    /// "hold position" branch of the reference policy.
    pub fn policy_turn(&mut self) -> anyhow::Result<TurnReport> {
        self.drain_recompute_queue();
        self.sync_player();
        loop {
            let mut sched = self
                .scheduler
                .lock()
                .map_err(|_| anyhow::anyhow!("scheduler lock poisoned"))?;
            if let Err(stalled) = sched.advance_until_ready() {
                anyhow::bail!("{stalled}");
            }
            if sched.ready().contains(&self.player) {
                break;
            }
            let other = sched.ready().into_iter().find(|e| *e != self.player);
            match other {
                Some(actor) => {
                    drop(sched);
                    self.take_scripted_turn(actor)?;
                    self.sync_player();
                }
                None => anyhow::bail!("no actor became ready"),
            }
        }
        let pending = self.forward_actor_turn_start(self.player);
        let action = self
            .pending_to_turn_action(self.player, &pending)
            .unwrap_or(TurnAction::Wait);
        self.player_turns += 1;
        if let Some(b) = &self.bridge {
            b.set_player_turns(self.player_turns);
        }
        // The start hook already ran above; the turn resolution must not
        // dispatch it a second time.
        self.take_turn_inner(self.player, action, false)
    }

    /// Run `n` scripted actions headlessly (no window), returning the final
    /// map text. The event log is available via [`Self::log`]. The script
    /// deterministically exercises ordinary handled movement, a wall-collision
    /// cancellation, and Wait — the full demo obligation — so CI can assert on
    /// it without a display.
    pub fn run_headless(&mut self, tiles: &TileRegistry, n: u32) -> String {
        for i in 0..n {
            let action = headless_script(i as usize);
            // A wall block or other bus error is a content bug: surface it as
            // part of the run rather than silently swallowing (a cancelled move
            // must never look like it cost energy).
            if let Err(e) = self.submit_action(action) {
                let tick = self
                    .scheduler
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .ticks();
                self.log.push(format!("ERROR tick={tick} {e}"));
                break;
            }
        }
        self.text_map(tiles)
    }
}

/// The named-attribute read/write pair the creation and spend compositions use
/// (the five attribute names are a closed native enum, never data).
fn attribute_mut(
    attributes: &mut tessera_core::stats::Attributes,
    name: tessera_core::stats::AttributeName,
) -> &mut i64 {
    use tessera_core::stats::AttributeName;
    match name {
        AttributeName::Might => &mut attributes.might,
        AttributeName::Agility => &mut attributes.agility,
        AttributeName::Toughness => &mut attributes.toughness,
        AttributeName::Will => &mut attributes.will,
        AttributeName::Intellect => &mut attributes.intellect,
    }
}

fn attribute_value(
    attributes: &tessera_core::stats::Attributes,
    name: tessera_core::stats::AttributeName,
) -> i64 {
    use tessera_core::stats::AttributeName;
    match name {
        AttributeName::Might => attributes.might,
        AttributeName::Agility => attributes.agility,
        AttributeName::Toughness => attributes.toughness,
        AttributeName::Will => attributes.will,
        AttributeName::Intellect => attributes.intellect,
    }
}

/// Resolve a race token: a blueprint id, the `Race_`-prefixed id, or a
/// blueprint whose declared race name matches (case-insensitive).
fn resolve_race(
    library: &tessera_core::blueprints::BlueprintLibrary,
    token: &str,
) -> Option<tessera_core::progression::Race> {
    use tessera_core::progression::{Race, blueprint_race};
    if let Some(race) = blueprint_race(library, token) {
        return Some(race);
    }
    let prefixed = format!("Race_{token}");
    if let Some(race) = blueprint_race(library, &prefixed) {
        return Some(race);
    }
    let mut found: Option<Race> = None;
    for id in library.ids() {
        let Some(race) = blueprint_race(library, id) else {
            continue;
        };
        if race.name.eq_ignore_ascii_case(token) && found.is_none() {
            found = Some(race);
        }
    }
    found
}

/// The roman numeral for one skill rank (the read-only progression segment).
fn roman(rank: i64) -> &'static str {
    match rank {
        1 => "I",
        2 => "II",
        3 => "III",
        4 => "IV",
        5 => "V",
        _ => "?",
    }
}

/// The script-part name carrying a viewer's authored sight radius.
pub const PART_SIGHT: &str = "Sight";

/// One entity's grid cell from an already-locked broker guard, if it has a
/// live `Position` part.
///
/// Shared by the native readers and the script world view so both resolve an
/// entity's origin exactly the same way.
pub fn cell_in(broker: &EntityBroker, entity: Entity) -> Option<Point> {
    let pos = broker.typed_part::<Position>(entity, &PART_POSITION.into())?;
    Some(Point::new(pos.x, pos.y))
}

/// One entity's sight radius from an already-locked broker guard.
///
/// Reads the authored `Sight.radius` field and clamps it to the native reach
/// cap; a missing part, a missing field or a non-integer value falls back to
/// the fixed default, so the query is always well-defined and fail-closed.
pub fn sight_radius_in(broker: &EntityBroker, entity: Entity) -> u32 {
    use tessera_core::script_part::{PartValue, ScriptPart};
    let Some(part) = broker.typed_part::<ScriptPart>(entity, &PART_SIGHT.into()) else {
        return tessera_core::fov::DEFAULT_SIGHT_RADIUS;
    };
    match part.get("radius") {
        Some(PartValue::Int(r)) if *r >= 0 => tessera_core::fov::clamp_sight_radius(*r as u32),
        _ => tessera_core::fov::DEFAULT_SIGHT_RADIUS,
    }
}

/// The read-only progression segment for one entity, from an already-locked
/// broker guard: level, experience toward the next level, the point balances,
/// and the learned ranks. Shared by the `stats` transcript and the inspector
/// summary; `None` when the entity carries no progression state.
pub fn progression_summary_from(
    broker: &EntityBroker,
    world: &World,
    entity: Entity,
    tuning: &tessera_core::progression::ProgressionTuning,
) -> Option<String> {
    let library = world.library().clone();
    let lib = library.read().unwrap_or_else(|p| p.into_inner());
    let progression = broker
        .typed_part::<tessera_core::progression::Progression>(
            entity,
            &PartTypeId::new(tessera_core::progression::PART_PROGRESSION),
        )
        .cloned()?;
    let level = broker
        .typed_part::<tessera_core::stats::Level>(
            entity,
            &PartTypeId::new(tessera_core::stats::PART_LEVEL),
        )
        .map(|l| l.level)
        .unwrap_or(1);
    let next = if level >= tuning.level_cap {
        "capped".to_string()
    } else {
        tessera_core::progression::Progression::next_level_cost(tuning, level).to_string()
    };
    let mut ranks: Vec<String> = broker
        .typed_part::<tessera_core::abilities::Skills>(
            entity,
            &PartTypeId::new(tessera_core::abilities::PART_SKILLS),
        )
        .map(|skills| {
            skills
                .ranks
                .iter()
                .filter(|(_, rank)| **rank > 0)
                .map(|(id, rank)| {
                    let name = tessera_core::progression::blueprint_skill(&lib, id)
                        .map(|s| s.name)
                        .unwrap_or_else(|| id.clone());
                    format!("{name} {}", roman(*rank))
                })
                .collect()
        })
        .unwrap_or_default();
    ranks.sort();
    Some(format!(
        "level {level}  xp {}/{}  skill points {}  attr points {}  study {}/10  ranks: {}",
        progression.xp,
        next,
        progression.skill_points,
        progression.attr_points,
        progression.study_tenths,
        if ranks.is_empty() {
            "none".to_string()
        } else {
            ranks.join(", ")
        }
    ))
}

/// Build one frame's draw cells: terrain everywhere, then every renderable
/// entity drawn on top at its cell. The player keeps its behavior — its
/// background falls through to the terrain tile under it (an entity tile with
/// no `bg` inherits the terrain's). A pure reader: no event dispatch, no sim
/// mutation; `targets` must already be in deterministic (entity-id) order.
#[allow(dead_code)] // the viewport-offset form is the draw path; this is its origin
pub fn build_cells(
    map: &Zone,
    tiles: &TileRegistry,
    atlas: &Atlas,
    targets: &[RenderTarget],
) -> Vec<Cell> {
    build_cells_at(map, tiles, atlas, targets, (0, 0))
}

/// [`build_cells`] with the world viewport shifted by `origin`: the same cells,
/// their coordinates offset into the screen grid the UI composes over.
pub fn build_cells_at(
    map: &Zone,
    tiles: &TileRegistry,
    atlas: &Atlas,
    targets: &[RenderTarget],
    origin: (u32, u32),
) -> Vec<Cell> {
    let mut cells: Vec<Option<Cell>> = vec![None; map.width * map.height];
    let mut set = |x: usize, y: usize, id: &str, under: Option<&Tile>| {
        let t = tiles.get(id);
        let TileVisual::Glyph { ch } = t.visual;
        let bg = t.bg.or(under.and_then(|u| u.bg)).unwrap_or(Rgb::BLACK);
        let (f, b) = (t.fg.to_f32(), bg.to_f32());
        cells[y * map.width + x] = Some(Cell {
            x: x as u32 + origin.0,
            y: y as u32 + origin.1,
            glyph: atlas.slot(ch),
            fg: [f[0], f[1], f[2], 1.0],
            bg: [b[0], b[1], b[2], 1.0],
        });
    };
    for y in 0..map.height {
        for x in 0..map.width {
            set(x, y, map.tile_id(x, y), None);
        }
    }
    for t in targets {
        let (x, y) = (t.x as usize, t.y as usize);
        if x >= map.width || y >= map.height {
            continue;
        }
        let under = tiles.get(map.tile_id(x, y)).clone();
        set(x, y, &t.tile, Some(&under));
    }
    cells
        .into_iter()
        .map(|c| c.expect("every cell is set after terrain + overlay"))
        .collect()
}

/// [`build_cells_at`] restricted to a viewer's visible set: a cell outside the
/// set emits nothing at all, so unseen terrain and unseen entities never reach
/// the renderer.
///
/// `visible` is the native shadowcast result for the viewer (see
/// [`Sim::visible_cells`]); this function neither derives nor widens it and
/// consults no script. An entity is drawn only when the cell it stands on is
/// visible, and it still replaces the terrain tile beneath it, exactly as in
/// the unfiltered form.
///
/// The emitted cells are in row-major order (`y`, then `x`), which keeps the
/// draw order stable across frames for an unchanged view and makes the frame a
/// pure function of (map, tiles, targets, visible set).
pub fn build_visible_cells_at(
    map: &Zone,
    tiles: &TileRegistry,
    atlas: &Atlas,
    targets: &[RenderTarget],
    visible: &BTreeSet<Point>,
    origin: (u32, u32),
) -> Vec<Cell> {
    let mut cells: Vec<Option<Cell>> = vec![None; map.width * map.height];
    let mut set = |x: usize, y: usize, id: &str, under: Option<&Tile>| {
        let t = tiles.get(id);
        let TileVisual::Glyph { ch } = t.visual;
        let bg = t.bg.or(under.and_then(|u| u.bg)).unwrap_or(Rgb::BLACK);
        let (f, b) = (t.fg.to_f32(), bg.to_f32());
        cells[y * map.width + x] = Some(Cell {
            x: x as u32 + origin.0,
            y: y as u32 + origin.1,
            glyph: atlas.slot(ch),
            fg: [f[0], f[1], f[2], 1.0],
            bg: [b[0], b[1], b[2], 1.0],
        });
    };
    let sees = |x: usize, y: usize| visible.contains(&Point::new(x as i32, y as i32));
    for y in 0..map.height {
        for x in 0..map.width {
            if sees(x, y) {
                set(x, y, map.tile_id(x, y), None);
            }
        }
    }
    for t in targets {
        let (x, y) = (t.x as usize, t.y as usize);
        if x >= map.width || y >= map.height || !sees(x, y) {
            continue;
        }
        let under = tiles.get(map.tile_id(x, y)).clone();
        set(x, y, &t.tile, Some(&under));
    }
    cells.into_iter().flatten().collect()
}

/// Deterministic headless action script. One 12-step cycle: `[right, right,
/// down, down, wait, bash, right, wait × 5]`. Within a few steps the player
/// walks into a map collision (the pillar at x%8==4 && y%6==3) exercising
/// the cancellation path, and exactly one turn uses the Shield Bash ability —
/// the headless event-log mapping (`UseAbility` → `TakeDamage(blunt)` →
/// `ApplyStatus(Status_Staggered)` in order). One bash per run keeps the
/// goblin's HP inside the single-bash declared range the assertion script
/// checks (a second bash would deal cumulative damage past one bash's range).
fn headless_script(i: usize) -> PlayerAction {
    match i % 12 {
        0 => PlayerAction::Move { dx: 1, dy: 0 },
        1 => PlayerAction::Move { dx: 1, dy: 0 },
        2 => PlayerAction::Move { dx: 0, dy: 1 },
        3 => PlayerAction::Move { dx: 0, dy: 1 },
        4 => PlayerAction::Wait,
        5 => PlayerAction::Bash,
        6 => PlayerAction::Move { dx: 1, dy: 0 },
        _ => PlayerAction::Wait,
    }
}

/// Take the queued native event lines out of the shared sink (called after
/// each turn so nested events appear in the sim log in causal order).
fn drain_event_lines(sink: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    std::mem::take(&mut *sink.lock().unwrap_or_else(|p| p.into_inner()))
}

/// The glyph for a tile id, falling back to `'?'`.
fn tile_glyph(tiles: &TileRegistry, id: &str) -> char {
    match tiles.get(id).visual {
        tessera_core::tiles::TileVisual::Glyph { ch } => ch,
    }
}

/// The demo world's default content-level handlers, re-registered on EVERY sim
/// construction (zone start and save/load alike). Handlers capture *wiring*,
/// never saved state, so a loaded world re-runs this exact registration:
///
/// - a `Move` collision + occupancy cancel (no actor ever enters a wall or
///   another actor's tile);
/// - the reference demo combat (Attack → base TakeDamage → Health.hp);
/// - the native effect runtime (UseAbility/ApplyStatus declarative
///   resolution) when the bridge's content library is present, so the
///   campaign's Shield Bash works in the demo;
/// - the headless event-log observers (`TakeDamage`/`ApplyStatus` lines);
/// - when a script bridge is present, forward the reserved `Death` event to the
///   host so scripts can respond (respawn/policy).
fn install_default_handlers(
    ctx: &mut SimContext,
    bridge: Option<&ScriptBridge>,
    event_lines: Arc<Mutex<Vec<String>>>,
    player_events: Arc<Mutex<Vec<Subevent>>>,
) {
    // Content-level collision + occupancy: cancel any Move whose target is
    // not walkable, or whose target is already occupied by a live actor other
    // than the mover. This is the shipped cancellation handler.
    ctx.register::<Move>(EARLY, |ctx, ev| {
        if !ctx.map.is_walkable(ev.to.x, ev.to.y) {
            return HandlerAction::Cancel;
        }
        // Occupancy: at most one actor per tile. The mover is excluded.
        match ctx.tile_entry(ev.to, ev.actor) {
            TileEntry::Clear => HandlerAction::Continue,
            _ => HandlerAction::Cancel,
        }
    });
    // Reference demo combat: the ordered attack pipeline (legality ->
    // BeforeHit -> hit/block/damage rolls -> Hit/Missed/Blocked ->
    // TakeDamage), and a TakeDamage that always reduces `Health.hp`. This is
    // the native half the Zapper's scripted zap stacks on.
    let combat_tuning = bridge
        .and_then(|b| b.world())
        .and_then(|w| w.tuning_values(tessera_core::combat::TUNING_TABLE))
        .and_then(|values| tessera_core::combat::CombatTuning::from_values(&values).ok())
        .unwrap_or_default();
    let library = bridge.and_then(|b| b.world()).map(|w| w.library().clone());
    install_base_combat(ctx, combat_tuning, library);
    // The headless event-log mapping: deterministic `EVENT TakeDamage` /
    // `EVENT ApplyStatus` lines for the declarative ability path (the
    // `EVENT UseAbility` turn line is logged by the sim on the action turn).
    install_event_logging(ctx, event_lines);
    // The typed capture for the player projection: the same events, recorded
    // with their participants and cells instead of a formatted line, so one
    // action can be rendered as a single sentence without touching the raw
    // stream above.
    install_player_capture(ctx, player_events);
    // Native effect runtime (declarative abilities/statuses): resolvers read
    // the shared content library, so reloads (in-place library swap) change
    // the definitions new applications resolve against without re-registration.
    if let Some(b) = bridge
        && let Some(world) = b.world()
    {
        tessera_core::effects::install_native_effects(ctx, world.library().clone());
    }
    // Progression wiring: install the native experience legality guard, load
    // the pacing table the commit reads, and forward each level crossing to
    // the progression rules script (which owns the grant schedule and writes
    // the counters back through the whitelisted part-write path).
    ctx.progression_tuning = bridge
        .and_then(|b| b.world())
        .and_then(|w| w.tuning_values(tessera_core::progression::TABLE_PROGRESSION))
        .and_then(|values| tessera_core::progression::ProgressionTuning::from_values(&values).ok())
        .unwrap_or_default();
    tessera_core::progression::install_xp_guard(ctx);
    if let Some(b) = bridge {
        let fwd = b.clone();
        ctx.register_observer::<tessera_core::events::LevelUp>(LATE, move |_ctx, ev| {
            let target = entity_to_id(ev.target);
            let armed = fwd.has_event_handler("LevelUp");
            if !armed {
                return;
            }
            let mut host = fwd.host.lock().unwrap_or_else(|p| p.into_inner());
            let params = int_params(&[
                ("target", target as i64),
                ("old_level", ev.old_level),
                ("new_level", ev.new_level),
            ]);
            let res = host.dispatch("LevelUp", target, &params);
            for o in &res.outcomes {
                if let tessera_script::host::HandlerOutcome::Errored { error } = o {
                    eprintln!("progression rules dispatch error: {error}");
                }
            }
            let _ = host.drain_log();
        });
    }
    // Forward the reserved `Death` event (dispatched by the native TakeDamage
    // applicator when hp clamps to zero) to the script host, so scripts can
    // react with respawn/policy (the turn hook contract).
    if let Some(b) = bridge {
        let fwd = b.clone();
        ctx.register_observer::<tessera_core::events::Death>(LATE, move |_ctx, ev| {
            // Defer forwarding: the respawn policy's spawn/despawn mutate the
            // scheduler, and this observer runs *under* the scheduler lock
            // during take_turn. Queue it; the sim drains post-turn.
            fwd.push_death(entity_to_id(ev.target));
        });
    }
}

/// The named `--headless` event-log mapping: LATE observers that queue one
/// deterministic line per dispatched `TakeDamage` / `ApplyStatus` /
/// `RecomputeDerived` event into the shared sink (drained into the sim log at
/// the end of the turn, so the nested events of one `UseAbility` appear in
/// causal order after the turn's own line). `UseAbility` itself is logged by
/// the turn line.
fn install_event_logging(ctx: &mut SimContext, event_lines: Arc<Mutex<Vec<String>>>) {
    let sink = event_lines.clone();
    ctx.register_observer::<tessera_core::events::TakeDamage>(LATE, move |_ctx, ev| {
        sink.lock().unwrap_or_else(|p| p.into_inner()).push(format!(
            "EVENT TakeDamage target={} amount={} dtype={}",
            entity_to_id(ev.target),
            ev.amount,
            ev.dtype
        ));
    });
    let sink = event_lines.clone();
    ctx.register_observer::<tessera_core::events::ApplyStatus>(LATE, move |_ctx, ev| {
        sink.lock().unwrap_or_else(|p| p.into_inner()).push(format!(
            "EVENT ApplyStatus target={} status={}",
            entity_to_id(ev.target),
            ev.status
        ));
    });
    // The telegraphed wind-up lifecycle: one deterministic line per event, so a
    // headless demo's trace shows the start, completion and any interrupt or
    // cancellation in causal order.
    let sink = event_lines.clone();
    ctx.register_observer::<tessera_core::windup::WindupStarted>(LATE, move |_ctx, ev| {
        sink.lock().unwrap_or_else(|p| p.into_inner()).push(format!(
            "EVENT WindupStarted actor={} ability={} target={}",
            entity_to_id(ev.actor),
            ev.ability,
            entity_to_id(ev.target)
        ));
    });
    let sink = event_lines.clone();
    ctx.register_observer::<tessera_core::windup::WindupCompleted>(LATE, move |_ctx, ev| {
        sink.lock().unwrap_or_else(|p| p.into_inner()).push(format!(
            "EVENT WindupCompleted actor={} ability={} target={}",
            entity_to_id(ev.actor),
            ev.ability,
            entity_to_id(ev.target)
        ));
    });
    let sink = event_lines.clone();
    ctx.register_observer::<tessera_core::windup::WindupInterrupted>(LATE, move |_ctx, ev| {
        sink.lock().unwrap_or_else(|p| p.into_inner()).push(format!(
            "EVENT WindupInterrupted actor={} ability={} reason={}",
            entity_to_id(ev.actor),
            ev.ability,
            ev.reason
        ));
    });
    let sink = event_lines.clone();
    ctx.register_observer::<tessera_core::windup::WindupCancelled>(LATE, move |_ctx, ev| {
        sink.lock().unwrap_or_else(|p| p.into_inner()).push(format!(
            "EVENT WindupCancelled actor={} ability={} reason={}",
            entity_to_id(ev.actor),
            ev.ability,
            ev.reason
        ));
    });
    // The attack-pipeline headless mapping: one line per resolution step, so a
    // demo run's log shows the ordered pipeline (hit roll and its chance, the
    // crit flag, a block, a miss) ahead of the damage line.
    let sink = event_lines.clone();
    ctx.register_observer::<tessera_core::events::BeforeHit>(LATE, move |_ctx, ev| {
        sink.lock().unwrap_or_else(|p| p.into_inner()).push(format!(
            "EVENT BeforeHit attacker={} defender={} hit_pct={}",
            entity_to_id(ev.attacker),
            entity_to_id(ev.defender),
            ev.hit_pct
        ));
    });
    let sink = event_lines.clone();
    ctx.register_observer::<tessera_core::events::Hit>(LATE, move |_ctx, ev| {
        sink.lock().unwrap_or_else(|p| p.into_inner()).push(format!(
            "EVENT Hit attacker={} defender={} roll={} hit_pct={} crit={}",
            entity_to_id(ev.attacker),
            entity_to_id(ev.defender),
            ev.roll,
            ev.hit_pct,
            ev.crit
        ));
    });
    let sink = event_lines.clone();
    ctx.register_observer::<tessera_core::events::Missed>(LATE, move |_ctx, ev| {
        sink.lock().unwrap_or_else(|p| p.into_inner()).push(format!(
            "EVENT Missed attacker={} defender={} roll={} hit_pct={}",
            entity_to_id(ev.attacker),
            entity_to_id(ev.defender),
            ev.roll,
            ev.hit_pct
        ));
    });
    let sink = event_lines.clone();
    ctx.register_observer::<tessera_core::events::Blocked>(LATE, move |_ctx, ev| {
        sink.lock().unwrap_or_else(|p| p.into_inner()).push(format!(
            "EVENT Blocked attacker={} defender={} roll={} block_pct={}",
            entity_to_id(ev.attacker),
            entity_to_id(ev.defender),
            ev.roll,
            ev.block_pct
        ));
    });
    // The stats headless demo mapping: one deterministic line per recompute, so
    // the event log shows `RecomputeDerived` after spawn and after each
    // dirtying event (Status_Staggered, part writes, tuning reloads).
    let sink = event_lines.clone();
    ctx.register_observer::<RecomputeDerived>(LATE, move |_ctx, ev| {
        sink.lock().unwrap_or_else(|p| p.into_inner()).push(format!(
            "EVENT RecomputeDerived entity={}",
            entity_to_id(ev.entity)
        ));
    });
}

/// The typed capture behind the player-message projection.
///
/// These LATE observers record what the action dispatched — verdict, damage,
/// status, death, ability use, telegraph phase — with participants and cells at
/// the event's own point. They append to their own sink, so the raw log above
/// is untouched; the turn boundary drains the records and renders one sentence
/// per action.
fn install_player_capture(ctx: &mut SimContext, events: Arc<Mutex<Vec<Subevent>>>) {
    let sink = events.clone();
    ctx.register_observer::<tessera_core::events::Hit>(LATE, move |ctx, ev| {
        sink.lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(Subevent::Hit {
                attacker: ev.attacker,
                defender: ev.defender,
                cells: cells_of(ctx, &[ev.attacker, ev.defender]),
            });
    });
    let sink = events.clone();
    ctx.register_observer::<tessera_core::events::Missed>(LATE, move |ctx, ev| {
        sink.lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(Subevent::Missed {
                attacker: ev.attacker,
                defender: ev.defender,
                cells: cells_of(ctx, &[ev.attacker, ev.defender]),
            });
    });
    let sink = events.clone();
    ctx.register_observer::<tessera_core::events::Blocked>(LATE, move |ctx, ev| {
        sink.lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(Subevent::Blocked {
                attacker: ev.attacker,
                defender: ev.defender,
                cells: cells_of(ctx, &[ev.attacker, ev.defender]),
            });
    });
    let sink = events.clone();
    ctx.register_observer::<tessera_core::events::TakeDamage>(LATE, move |ctx, ev| {
        sink.lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(Subevent::Damage {
                target: ev.target,
                amount: ev.amount,
                dtype: ev.dtype.clone(),
                cells: cells_of(ctx, &[ev.target]),
            });
    });
    let sink = events.clone();
    ctx.register_observer::<tessera_core::events::ApplyStatus>(LATE, move |ctx, ev| {
        sink.lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(Subevent::Status {
                target: ev.target,
                status: ev.status.clone(),
                cells: cells_of(ctx, &[ev.target]),
            });
    });
    let sink = events.clone();
    ctx.register_observer::<tessera_core::events::Death>(LATE, move |ctx, ev| {
        sink.lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(Subevent::Death {
                target: ev.target,
                cells: cells_of(ctx, &[ev.target]),
            });
    });
    let sink = events.clone();
    ctx.register_observer::<tessera_core::events::UseAbility>(LATE, move |ctx, ev| {
        sink.lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(Subevent::Ability {
                user: ev.user,
                ability: ev.ability.clone(),
                target: ev.target,
                cells: cells_of(ctx, &[ev.user, ev.target]),
            });
    });
    let sink = events.clone();
    ctx.register_observer::<tessera_core::windup::WindupStarted>(LATE, move |ctx, ev| {
        sink.lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(Subevent::WindupStarted {
                actor: ev.actor,
                ability: ev.ability.clone(),
                target: ev.target,
                cells: cells_of(ctx, &[ev.actor, ev.target]),
            });
    });
    let sink = events.clone();
    ctx.register_observer::<tessera_core::windup::WindupCompleted>(LATE, move |ctx, ev| {
        sink.lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(Subevent::WindupCompleted {
                actor: ev.actor,
                ability: ev.ability.clone(),
                target: ev.target,
                cells: cells_of(ctx, &[ev.actor, ev.target]),
            });
    });
    let sink = events.clone();
    ctx.register_observer::<tessera_core::windup::WindupInterrupted>(LATE, move |ctx, ev| {
        sink.lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(Subevent::WindupInterrupted {
                actor: ev.actor,
                ability: ev.ability.clone(),
                reason: ev.reason.as_str().to_string(),
                cells: cells_of(ctx, &[ev.actor]),
            });
    });
    let sink = events;
    ctx.register_observer::<tessera_core::windup::WindupCancelled>(LATE, move |ctx, ev| {
        sink.lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(Subevent::WindupCancelled {
                actor: ev.actor,
                ability: ev.ability.clone(),
                reason: ev.reason.as_str().to_string(),
                cells: cells_of(ctx, &[ev.actor]),
            });
    });
}

/// The cells of the given entities that currently carry a live position, in
/// the order passed. A participant with no position contributes nothing (an
/// absent cell is not visible, so the fail-closed direction).
fn cells_of(ctx: &SimContext, entities: &[Entity]) -> Vec<Point> {
    entities
        .iter()
        .filter_map(|entity| ctx.position(*entity))
        .map(|pos| Point::new(pos.x, pos.y))
        .collect()
}

/// The content-backed name resolver the projection reads.
///
/// An entity's display name is the blueprint its live render tile fingerprints
/// to (the same identity rule the dev console uses, so the two never disagree);
/// an ability or status renders the `name` its declaration carries. Nothing here
/// invents a name, and an unresolvable entity stays unnamed so the message
/// falls back to [`crate::player_log::UNNAMED_ACTOR`] rather than an id.
struct SimContentNames<'a> {
    world: Option<&'a World>,
    broker: &'a EntityBroker,
}

impl SimContentNames<'_> {
    fn declared_name(&self, part: &str, id: &str) -> Option<String> {
        let library = self.world?.library();
        let lib = library.read().unwrap_or_else(|p| p.into_inner());
        lib.get(id)?
            .part(part)?
            .get("name")?
            .as_str()
            .map(str::to_string)
    }
}

impl ContentNames for SimContentNames<'_> {
    fn entity(&self, entity: Entity) -> Option<String> {
        let tile = self
            .broker
            .world()
            .get::<&RenderTile>(entity)
            .ok()?
            .tile
            .clone();
        let library = self.world?.library();
        let lib = library.read().unwrap_or_else(|p| p.into_inner());
        for id in lib.ids() {
            if let Some(blueprint) = lib.get(id)
                && blueprint
                    .part("Render")
                    .and_then(|render| render.get("tile"))
                    .and_then(|value| value.as_str())
                    == Some(tile.as_str())
            {
                return Some(id.clone());
            }
        }
        None
    }

    fn ability(&self, id: &str) -> Option<String> {
        self.declared_name("Ability", id)
    }

    fn status(&self, id: &str) -> Option<String> {
        self.declared_name("Status", id)
    }
}

/// The rule name a stat-ful entity's formula owner must register under; the
/// engine looks up `rules/stats.luau` in the loaded library at install time
/// .
pub const RULES_RECOMPUTE_EVENT: &str = "RecomputeDerived";

/// The rule name the ability rules handler registers under.
pub const RULES_ABILITIES_EVENT: &str = "RecomputeAbilities";

/// Register the ability-cache rebuild handling of `RecomputeAbilities`:
///
/// 1. clear the entity's effective cache (absent is detectable; stale is a
///    lie);
/// 2. forward to the registered ability rules handler when one exists — the
///    handler computes the per-rank scaled values from the authored
///    declaration and writes them through the whitelisted `set_part` path,
///    which the host applies (and validates) before this handler continues;
/// 3. sync the cached pool numbers back onto the runtime pools.
///
/// No script is called from any native read or resolution path; only this
/// declared dirtying event forwards.
fn install_recompute_abilities(ctx: &mut SimContext, bridge: Option<&ScriptBridge>) -> HandlerId {
    let fwd = bridge.cloned();
    ctx.register::<RecomputeAbilities>(NORMAL, move |ctx, ev| {
        let entity = ev.entity;
        {
            let mut broker = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
            let _ = broker.remove_part(
                entity,
                &PartTypeId::new(tessera_core::abilities::PART_ABILITY_EFFECTIVE),
            );
        }
        if let Some(b) = &fwd
            && b.has_event_handler(RULES_ABILITIES_EVENT)
        {
            let id = entity_to_id(entity);
            let mut host = b.host.lock().unwrap_or_else(|p| p.into_inner());
            let res = host.dispatch(RULES_ABILITIES_EVENT, id, &int_params(&[]));
            for o in &res.outcomes {
                if let tessera_script::host::HandlerOutcome::Errored { error } = o {
                    // A rejected cache write fails closed: the resolver falls
                    // back to the authored declaration.
                    eprintln!("ability rules dispatch error: {error}");
                }
            }
            let _ = host.drain_log();
        }
        let mut broker = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
        tessera_core::effects::sync_resources_from_effective(&mut broker, entity);
        HandlerAction::Continue
    })
}

/// Register the stats recompute pipeline's native handling of `RecomputeDerived`
/// on `ctx` (called at sim install alongside `install_native_effects`):
///
/// 1. **invalidate first** — the native `invalidate_derived` hook
///    clears the cache so a failed recompute leaves an absent cache, never a
///    stale one ( step 5);
/// 2. **rules forward** — when a scripted `RecomputeDerived` handler (the
///    registered `rules/stats.luau`) exists, forward the event to the host:
///    the script computes the five formula bases from the settled snapshot
///    and writes them via the whitelisted pending `set_part` path, which the
///    host applies before this handler continues;
/// 3. **native finalize** — `finalize_derived` applies live status modifiers
///    , the invariant clamps  and the `Health.hp <= max_hp`
///    clamp ;
/// 4. **cache-only speed sync** — the scheduler's actor row reads speed from
///    the cache (`derived_or_energy_speed`); no read path ever calls Luau.
///
/// Entities without `Attributes` are left untouched (legacy behavior, ).
/// Returns the handler id so a rules reload can unregister and replace it.
fn install_recompute_derived(
    ctx: &mut SimContext,
    bridge: Option<&ScriptBridge>,
    scheduler: Arc<Mutex<Scheduler>>,
) -> HandlerId {
    let fwd = bridge.cloned();
    let sched = scheduler.clone();
    ctx.register::<RecomputeDerived>(NORMAL, move |ctx, ev| {
        let entity = ev.entity;
        // Step 1: clear the cache first. Absent is detectable; stale
        // is a lie.
        tessera_core::effects::invalidate_derived(ctx, entity);

        // Legacy entities (no `Attributes`) recompute nothing: absent cache,
        // `ActorEnergy.speed` fallback — exactly the pre-derivation behavior.
        let statful = {
            let broker = ctx.broker.read().unwrap_or_else(|p| p.into_inner());
            tessera_core::recompute::carries_attributes(&broker, entity)
        };
        if !statful {
            return HandlerAction::Continue;
        }

        // Step 2: rules forward (only when a rules handler is registered; an
        // unarmed engine skips the script call and leaves the cache absent —
        // recompute_live/spawn seams gate stat-ful spawns fail-closed).
        if let Some(b) = &fwd
            && b.has_event_handler(RULES_RECOMPUTE_EVENT)
        {
            let id = entity_to_id(entity);
            let mut host = b.host.lock().unwrap_or_else(|p| p.into_inner());
            let res = host.dispatch(RULES_RECOMPUTE_EVENT, id, &int_params(&[]));
            for o in &res.outcomes {
                if let tessera_script::host::HandlerOutcome::Errored { error } = o {
                    eprintln!("DEBUG RECOMPUTE DISPATCH ERR: {error}");
                }
            }
            // The host's dispatch already applied the script's pending
            // set_part (the cache write). Drain any engine.log lines so they
            // never leak into a later forward's drain out of causal order.
            let _ = host.drain_log();
        }

        // Step 3+4: native finalize and cache-only speed sync. The scheduler
        // may already be locked by the turn loop that is dispatching this
        // recompute (status dirtying runs under `take_turn`); `try_lock`
        // skips the inline sync in that case and the sim's post-turn
        // `sync_derived_speeds` net brings the rows up to date right after
        // the lock is released.
        tessera_core::recompute::finalize_derived(ctx, entity);
        let speed = tessera_core::recompute::derived_or_energy_speed(ctx, entity);
        if let Ok(mut s) = sched.try_lock() {
            s.set_speed(entity, speed);
        }
        HandlerAction::Continue
    })
}

/// Register the reference demo combat: an `Attack` on a Health-carrying
/// defender resolves to `TakeDamage` (base hit, `NORMAL`), and a `TakeDamage`
/// always reduces `Health.hp` by its amount. The base hit is the native half
/// of the Zapper demo's damage; the scripted zap (LATE) stacks on top.
///
/// When a `TakeDamage` clamps `hp` to zero, the native applicator dispatches
/// the reserved [`Death`] event exactly once: the "was_alive" guard means a
/// second hit on an already-dead entity (`hp == 0` at entry) does not re-emit.
fn install_base_combat(
    ctx: &mut SimContext,
    tuning: tessera_core::combat::CombatTuning,
    library: Option<Arc<RwLock<tessera_core::blueprints::BlueprintLibrary>>>,
) {
    use tessera_core::events::{Death, Health, PART_HEALTH};
    // The ordered attack pipeline: `Attack` legality (EARLY) and resolution
    // (NORMAL) — hit, block, damage rolls on the named combat stream. The
    // library lets the resolution read declarative parts (a mark bonus).
    tessera_core::combat::install_combat_with_library(ctx, tuning, library);
    // Healing applicator and the ward absorb step (EARLY, ahead of the HP
    // applicator below).
    tessera_core::healing::install_healing(ctx);
    // TakeDamage applicator: the actual native damage the base hit inflicts.
    ctx.register::<TakeDamage>(NORMAL, |ctx, ev| {
        let mut reduce = false;
        {
            let b = ctx.broker.read().unwrap_or_else(|p| p.into_inner());
            if let Some(h) = b.typed_part::<Health>(ev.target, &PART_HEALTH.into())
                && h.hp > 0
            {
                reduce = true;
            }
        }
        if reduce {
            if let Some(h) = ctx
                .broker
                .write()
                .unwrap_or_else(|p| p.into_inner())
                .typed_part_mut::<Health>(ev.target, &PART_HEALTH.into())
            {
                h.hp = (h.hp - ev.amount).max(0);
            }
            // Emit Death exactly once at hp zero. This is a nested dispatch of
            // a *different* event type, so the bus's re-entrancy control does
            // not reject it; a second reducing hit on an already-dead entity
            // never reaches here (reduce requires hp > 0 at entry).
            let dead = ctx
                .broker
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .typed_part::<Health>(ev.target, &PART_HEALTH.into())
                .map(|h| h.hp == 0)
                .unwrap_or(false);
            if dead {
                let _ = ctx.dispatch(Death { target: ev.target });
            }
        }
        HandlerAction::Continue
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player_log::{ActorRef, MessageKind, PlayerMessage};
    use tessera_core::events::{Health, PART_HEALTH, PART_POSITION, Position};
    use tessera_core::turns::TURN_THRESHOLD;
    use tessera_core::zone::Zone;

    /// The demo room the fixture() runs in: bordered all-floor grid with a pillar
    /// at `x % 8 == 4 && y % 6 == 3`, matching the legacy hardcoded map.
    fn demo_zone(width: usize, height: usize) -> Zone {
        let mut cells = vec!["terrain.floor".to_string(); width * height];
        for y in 0..height {
            for x in 0..width {
                let edge = x == 0 || y == 0 || x == width - 1 || y == height - 1;
                let pillar = x % 8 == 4 && y % 6 == 3;
                if edge || pillar {
                    cells[y * width + x] = "terrain.wall".to_string();
                }
            }
        }
        Zone::from_cells("test", width, height, Point::new(1, 1), cells)
    }

    /// A demo fixture: one positioned, scheduled player in a demo room, with a
    /// spawn-order entity id and a `Position` part.
    fn fixture() -> Sim {
        let mut broker = EntityBroker::new();
        let player = broker.spawn();
        broker
            .insert_part(player, PART_ENERGY, Box::new(ActorEnergy::new(100)))
            .unwrap();
        broker
            .insert_part(player, tessera_core::events::PART_POSITION, {
                use tessera_core::ecs::Part;
                Box::new(Position { x: 1, y: 1 }) as Box<dyn Part>
            })
            .unwrap();
        let mut sim = Sim::new(broker, demo_zone(20, 10), player);
        sim.log.clear(); // the harness doesn't log setup
        sim
    }

    #[test]
    fn ordinary_move_is_handled_and_commits_position() {
        let mut sim = fixture();
        sim.submit_action(PlayerAction::Move { dx: 1, dy: 0 })
            .unwrap();
        assert_eq!(sim.position(), (2, 1), "player moved one cell right");
        let line = &sim.log[0];
        assert!(line.contains("Move") && line.contains("handled"), "{line}");
    }

    #[test]
    fn wall_blocked_move_is_cancelled_no_position_change() {
        let mut sim = fixture();
        // (0,?) is out of bounds to the left -> wall block at EARLY.
        sim.submit_action(PlayerAction::Move { dx: -1, dy: 0 })
            .unwrap();
        assert_eq!(sim.position(), (1, 1), "cancelled move leaves position");
        let line = &sim.log[0];
        assert!(
            line.contains("Move") && line.contains("cancelled"),
            "{line}"
        );
    }

    #[test]
    fn wait_records_a_turn() {
        let mut sim = fixture();
        sim.submit_action(PlayerAction::Wait).unwrap();
        assert_eq!(sim.position(), (1, 1));
        assert!(sim.log[0].contains("Wait"), "{}", sim.log[0]);
    }

    // ---- the dual-stream boundary: raw log vs player channel -----------

    /// Run a short scripted prefix that exercises both a handled move and a
    /// cancelled one, so the raw transcript has more than one line shape.
    fn run_prefix(sim: &mut Sim) {
        for action in [
            PlayerAction::Move { dx: 1, dy: 0 },
            PlayerAction::Move { dx: 1, dy: 0 },
            PlayerAction::Wait,
            PlayerAction::Move { dx: -1, dy: 0 },
        ] {
            sim.submit_action(action).unwrap();
        }
    }

    #[test]
    fn ordinary_turns_stay_out_of_the_player_channel() {
        let mut sim = fixture();
        assert!(sim.player_log().is_empty());
        assert!(sim.player_messages().is_empty());
        run_prefix(&mut sim);
        assert!(!sim.log().is_empty(), "the raw stream still records turns");
        assert!(
            sim.player_messages().is_empty(),
            "moves and waits are raw-log events, never player-channel entries"
        );
    }

    #[test]
    fn appending_player_messages_never_changes_the_raw_stream() {
        // Two identical worlds: one is told what happened, one is not. Every
        // raw line — text, count and order — must stay identical, and the
        // clocks with it (an extra RNG draw or state write would diverge the
        // combat rolls and the scheduler).
        let mut control = fixture();
        let mut projected = fixture();
        let player = projected.player_entity();
        let script = [
            PlayerAction::Move { dx: 1, dy: 0 },
            PlayerAction::Move { dx: 1, dy: 0 },
            PlayerAction::Wait,
            PlayerAction::Move { dx: -1, dy: 0 },
        ];
        for (step, action) in script.into_iter().enumerate() {
            control.submit_action(action).unwrap();
            projected.submit_action(action).unwrap();
            let index = projected.push_player_message(
                PlayerMessage::new(MessageKind::Movement, format!("step {step}"))
                    .with_actor(ActorRef::from_entity(player, "You")),
            );
            assert_eq!(index, step, "append order is deterministic");
        }
        assert_eq!(
            control.log(),
            projected.log(),
            "the raw diagnostics and their order are unchanged by the channel"
        );
        assert_eq!(
            control.player_turns_public(),
            projected.player_turns_public()
        );
        assert_eq!(control.ticks(), projected.ticks());
        assert_eq!(control.position(), projected.position());
        assert_eq!(projected.player_messages().len(), script.len());
        assert!(
            projected.log()[0].starts_with("EVENT Move tick="),
            "the turn line format is unchanged: {}",
            projected.log()[0]
        );
    }

    #[test]
    fn a_recorded_turn_line_is_byte_identical_after_appends() {
        let mut sim = fixture();
        sim.submit_action(PlayerAction::Wait).unwrap();
        let raw_before: Vec<String> = sim.log().to_vec();
        assert_eq!(raw_before.len(), 1);
        assert!(
            raw_before[0].starts_with("EVENT Wait tick="),
            "{}",
            raw_before[0]
        );
        for kind in [MessageKind::Combat, MessageKind::Status] {
            sim.push_player_message(PlayerMessage::new(kind, "already shown"));
        }
        assert_eq!(sim.log(), raw_before, "no raw line was rewritten");
        assert_eq!(sim.player_messages().len(), 2);
        assert!(sim.log()[0].contains("tick="), "{}", sim.log()[0]);
    }

    #[test]
    fn appended_messages_keep_categories_names_and_order() {
        let mut sim = fixture();
        let player = sim.player_entity();
        sim.push_player_message(
            PlayerMessage::new(MessageKind::Combat, "You hit the goblin for 4.")
                .with_actor(ActorRef::from_entity(player, "You"))
                .with_target(ActorRef::unnamed(99)),
        );
        sim.push_player_message(PlayerMessage::new(MessageKind::System, "  "));
        let messages = sim.player_messages();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].kind, MessageKind::Combat);
        assert_eq!(messages[0].actor.as_ref().unwrap().display_name(), "You");
        assert_eq!(
            messages[0].target.as_ref().unwrap().display_name(),
            crate::player_log::UNNAMED_ACTOR,
            "an unknown name renders the fallback, never a bare id"
        );
        assert_eq!(messages[1].kind, MessageKind::System);
        assert!(messages[1].is_text_blank(), "blank text is kept as written");
        assert!(messages[1].actor.is_none());
    }

    #[test]
    fn the_player_channel_is_not_saved() {
        let hooks = roundtrip_hooks();
        let (mut sim, _p, _g) = populated_sim(5);
        sim.submit_action(PlayerAction::Wait).unwrap();
        sim.push_player_message(PlayerMessage::new(MessageKind::Combat, "You are hit."));
        assert_eq!(sim.player_messages().len(), 1);
        let data = sim.save(&hooks).expect("save");
        let loaded = Sim::load(data, demo_zone(20, 10), &hooks, None).expect("load");
        assert!(
            loaded.player_messages().is_empty(),
            "the UI-facing channel is rebuilt from events, never persisted"
        );
        assert!(loaded.player_log().is_empty());
        assert!(
            loaded.log().is_empty(),
            "the raw log also starts empty on load, exactly as before"
        );
    }

    #[test]
    fn headless_run_is_deterministic_and_covers_all_paths() {
        let tiles = TileRegistry::new();
        let run = || {
            let mut sim = fixture();
            let map = sim.run_headless(&tiles, 12);
            (map, sim.log.to_vec())
        };
        let (map_a, log_a) = run();
        let (map_b, log_b) = run();
        assert_eq!(map_a, map_b, "final map identical across runs");
        assert_eq!(log_a, log_b, "event log identical across runs");

        // Full coverage of the demo obligation in one headless run:
        // ordinary handled move, wall cancellation, and Wait.
        assert!(
            log_a
                .iter()
                .any(|l| l.contains("Move") && l.contains("handled")),
            "expected a handled Move, got {log_a:?}"
        );
        assert!(
            log_a
                .iter()
                .any(|l| l.contains("Move") && l.contains("cancelled")),
            "expected a cancelled wall Move, got {log_a:?}"
        );
        assert!(
            log_a.iter().any(|l| l.contains("Wait")),
            "expected a Wait, got {log_a:?}"
        );
    }

    #[test]
    fn log_lines_are_stable_one_event_per_line() {
        let mut sim = fixture();
        for _ in 0..5 {
            sim.submit_action(PlayerAction::Move { dx: 1, dy: 0 })
                .unwrap();
        }
        for line in sim.log {
            assert!(line.starts_with("EVENT "), "unexpected log line: {line}");
        }
    }

    // ---- Caves-of-Qud bump combat ------------------------------------------

    /// A fixture() with a living player (Health 20) and an adjacent live goblin
    /// (Health `goblin_hp`) in the demo room. Only the player is scheduled
    /// (a goblin's independent turns would inject nondeterminism into these
    /// focused tests). Returns the sim, the player, and the goblin entity.
    fn combat_fixture(goblin_hp: i32) -> (Sim, hecs::Entity, hecs::Entity) {
        use tessera_core::ecs::Part;
        let mut broker = EntityBroker::new();
        let player = broker.spawn();
        broker
            .insert_part(player, PART_ENERGY, Box::new(ActorEnergy::new(100)))
            .unwrap();
        broker
            .insert_part(
                player,
                PART_POSITION,
                Box::new(Position { x: 2, y: 2 }) as Box<dyn Part>,
            )
            .unwrap();
        broker
            .insert_part(
                player,
                PART_HEALTH,
                Box::new(Health { hp: 20 }) as Box<dyn Part>,
            )
            .unwrap();
        let goblin = broker.spawn();
        broker
            .insert_part(goblin, PART_ENERGY, Box::new(ActorEnergy::new(100)))
            .unwrap();
        broker
            .insert_part(
                goblin,
                PART_POSITION,
                Box::new(Position { x: 3, y: 2 }) as Box<dyn Part>,
            )
            .unwrap();
        broker
            .insert_part(
                goblin,
                PART_HEALTH,
                Box::new(Health { hp: goblin_hp }) as Box<dyn Part>,
            )
            .unwrap();
        let mut sim = Sim::new(broker, demo_zone(20, 10), player);
        sim.log.clear();
        (sim, player, goblin)
    }

    #[test]
    fn move_onto_health_actor_bumps_and_charges_attack_energy() {
        let (mut sim, _player, _goblin) = combat_fixture(3);
        let report = sim
            .submit_action(PlayerAction::Move { dx: 1, dy: 0 })
            .unwrap();
        // (2,2) -> (3,2) is the goblin's tile: it becomes an Attack, not a move.
        assert_eq!(sim.position(), (2, 2), "a bump must NOT move the mover");
        assert!(
            report.charged,
            "a bump attack charges the normal attack energy"
        );
        assert_eq!(
            report.energy_after, 0,
            "one normal attack costs exactly one threshold from fresh energy"
        );
        assert!(
            sim.log.iter().any(|l| l.contains("EVENT Attack")),
            "expected an Attack log line, got {:?}",
            sim.log
        );
    }

    #[test]
    fn move_onto_non_health_blocking_actor_is_cancelled_free() {
        use tessera_core::ecs::Part;
        let mut broker = EntityBroker::new();
        let player = broker.spawn();
        broker
            .insert_part(player, PART_ENERGY, Box::new(ActorEnergy::new(100)))
            .unwrap();
        broker
            .insert_part(
                player,
                PART_POSITION,
                Box::new(Position { x: 2, y: 2 }) as Box<dyn Part>,
            )
            .unwrap();
        // A blocking actor that carries a Position but no Health (a non-combat
        // obstacle), standing where the player tries to move.
        let blocker = broker.spawn();
        broker
            .insert_part(
                blocker,
                PART_POSITION,
                Box::new(Position { x: 3, y: 2 }) as Box<dyn Part>,
            )
            .unwrap();
        let mut sim = Sim::new(broker, demo_zone(20, 10), player);
        sim.log.clear();

        let report = sim
            .submit_action(PlayerAction::Move { dx: 1, dy: 0 })
            .unwrap();
        assert_eq!(sim.position(), (2, 2), "blocked move leaves position");
        assert!(!report.charged, "a blocked move costs no energy");
        assert_eq!(report.energy_after, TURN_THRESHOLD, "energy untouched");
        let line = &sim.log[0];
        assert!(
            line.contains("Move") && line.contains("cancelled"),
            "{line}"
        );
    }

    #[test]
    fn scripted_step_onto_player_becomes_bump_attack() {
        let (mut sim, player, goblin) = combat_fixture(3);
        // A scripted goblin step aimed at the player's tile (2,2) resolves as
        // an Attack on the player, never an overlapping move.
        let goblin_id = crate::scripting::entity_to_id(goblin);
        let action = sim.pending_to_turn_action(
            goblin,
            &[tessera_script::PendingAction::Step {
                entity: goblin_id,
                x: 2,
                y: 2,
            }],
        );
        assert_eq!(action, Some(TurnAction::Attack(player)));
    }

    // ---- save/load round-trip ------------------------------------------

    /// Hooks covering the whitelist (Position/Health/ActorEnergy/Stats native,
    /// registered unconditionally by `build_save_hooks`) plus a `Charge` script
    /// part, mirroring the shipped demo. `build_save_hooks` only uses the
    /// registry to identify script-part names, so we register just the script
    /// schema.
    fn roundtrip_hooks() -> SaveHooks {
        use std::collections::BTreeMap;
        use tessera_core::ecs::PartRegistry;
        use tessera_core::script_part::{FieldDef, PartValue, ScriptPartType};
        let mut reg = PartRegistry::new();
        let mut schema = BTreeMap::new();
        schema.insert(
            "charges".to_string(),
            FieldDef::int().default(PartValue::Int(1)),
        );
        reg.register_script_part(ScriptPartType::new("Charge", schema))
            .unwrap();
        tessera_core::save::build_save_hooks(&reg).0
    }

    /// A populated boxed world: player + scheduled goblin carrying Health,
    /// Position, ActorEnergy and a `Charge` script part. Returns the sim and its
    /// player/goblin entities (scheduled together, no script bridge — native
    /// deterministic behavior only).
    fn populated_sim(hp: i32) -> (Sim, hecs::Entity, hecs::Entity) {
        use tessera_core::ecs::Part;
        use tessera_core::script_part::ScriptPart;
        let mut broker = EntityBroker::new();
        let player = broker.spawn();
        broker
            .insert_part(player, PART_ENERGY, Box::new(ActorEnergy::new(100)))
            .unwrap();
        broker
            .insert_part(
                player,
                PART_POSITION,
                Box::new(Position { x: 2, y: 2 }) as Box<dyn Part>,
            )
            .unwrap();
        broker
            .insert_part(
                player,
                PART_HEALTH,
                Box::new(Health { hp: 20 }) as Box<dyn Part>,
            )
            .unwrap();
        broker
            .world_mut()
            .insert_one(
                player,
                RenderTile {
                    tile: "creature.player()".into(),
                },
            )
            .unwrap();
        let goblin = broker.spawn();
        broker
            .insert_part(goblin, PART_ENERGY, Box::new(ActorEnergy::new(100)))
            .unwrap();
        broker
            .insert_part(
                goblin,
                PART_POSITION,
                Box::new(Position { x: 3, y: 2 }) as Box<dyn Part>,
            )
            .unwrap();
        broker
            .insert_part(
                goblin,
                PART_HEALTH,
                Box::new(Health { hp }) as Box<dyn Part>,
            )
            .unwrap();
        broker
            .world_mut()
            .insert_one(
                goblin,
                RenderTile {
                    tile: "creature.goblin".into(),
                },
            )
            .unwrap();
        let mut sp = ScriptPart::default();
        sp.insert(
            "charges".into(),
            tessera_core::script_part::PartValue::Int(3),
        );
        broker.insert_part(goblin, "Charge", Box::new(sp)).unwrap();
        let zone = demo_zone(20, 10);
        // Shared broker so the goblin is scheduled alongside the player (enemy).
        let broker = Arc::new(RwLock::new(broker));
        let sim = Sim::from_shared(broker, None, zone, player, Some(goblin));
        (sim, player, goblin)
    }

    #[test]
    fn save_load_round_trip_preserves_state_and_continues_identically() {
        let hooks = roundtrip_hooks();
        let (mut sim, _player, _goblin) = populated_sim(3);

        // Play a deterministic prefix: a couple of player moves (some wall
        // blocked, one handled) and waits.
        for a in [
            PlayerAction::Move { dx: 1, dy: 0 },
            PlayerAction::Move { dx: 1, dy: 0 },
            PlayerAction::Wait,
            PlayerAction::Move { dx: -1, dy: 0 }, // wall-blocked
        ] {
            sim.submit_action(a).unwrap();
        }
        let before = sim.save(&hooks).expect("save");
        let log_len_at_save = sim.log.len();
        let renderables_before = sim.renderables();

        // Build an identical-controls world and run it the same way, from the
        // same fresh state, and confirm the pre-save logs match (so the two
        // worlds are deterministically comparable before we continue).
        let (mut reference, _, _) = populated_sim(3);
        for a in [
            PlayerAction::Move { dx: 1, dy: 0 },
            PlayerAction::Move { dx: 1, dy: 0 },
            PlayerAction::Wait,
            PlayerAction::Move { dx: -1, dy: 0 },
        ] {
            reference.submit_action(a).unwrap();
        }
        assert_eq!(
            reference.log, sim.log,
            "two same-built worlds match pre-save"
        );

        // Load the save into a fresh sim.
        let zone = demo_zone(20, 10);
        let mut loaded = Sim::load(before, zone, &hooks, None).expect("load");
        assert_eq!(loaded.renderables(), renderables_before);

        // State restored: same entity ids in same (deterministic) order.
        let orig_ids: Vec<u64> = sim
            .ctx
            .broker
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .entities()
            .into_iter()
            .map(|e| e.to_bits().get())
            .collect();
        let loaded_ids: Vec<u64> = loaded
            .ctx
            .broker
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .entities()
            .into_iter()
            .map(|e| e.to_bits().get())
            .collect();
        assert_eq!(loaded_ids, orig_ids, "entity ids restored in exact order");
        assert_eq!(
            loaded.position(),
            sim.position(),
            "player position restored"
        );
        assert_eq!(
            loaded.player_turns_public(),
            sim.player_turns_public(),
            "player turn clock restored"
        );

        // Continue both worlds with the same script; the loaded world's fresh
        // log must exactly equal the original's post-save continuation.
        let continue_script = [
            PlayerAction::Move { dx: 0, dy: 1 },
            PlayerAction::Wait,
            PlayerAction::Move { dx: 1, dy: -1 },
            PlayerAction::Wait,
            PlayerAction::Move { dx: 0, dy: 1 },
        ];
        for a in continue_script {
            reference.submit_action(a).unwrap();
            loaded.submit_action(a).unwrap();
        }
        assert_eq!(
            &reference.log[log_len_at_save..],
            loaded.log,
            "loaded world continues with an identical event log"
        );
    }

    #[test]
    fn zone_mismatch_is_rejected() {
        let hooks = roundtrip_hooks();
        let (mut sim, _p, _g) = populated_sim(3);
        for a in [PlayerAction::Wait, PlayerAction::Move { dx: 1, dy: 0 }] {
            sim.submit_action(a).unwrap();
        }
        let data = sim.save(&hooks).expect("save");
        // Wrong zone id: the save belongs to "test" but we load into "other".
        let other = Zone::from_cells("other", 20, 10, Point::new(1, 1), {
            let mut cells = vec!["terrain.floor".to_string(); 20 * 10];
            for y in 0..10 {
                for x in 0..20 {
                    if x == 0 || y == 0 || x == 19 || y == 9 {
                        cells[y * 20 + x] = "terrain.wall".to_string();
                    }
                }
            }
            cells
        });
        match Sim::load(data, other, &hooks, None) {
            Err(SaveError::ZoneMismatch { saved, current }) => {
                assert_eq!(saved, "test");
                assert_eq!(current, "other");
            }
            Ok(_) => panic!("expected ZoneMismatch, but load succeeded"),
            Err(e) => panic!("expected ZoneMismatch, got {e:?}"),
        }
    }

    #[test]
    fn save_fails_closed_on_unknown_part() {
        use tessera_core::ecs::Part;
        let hooks = roundtrip_hooks();
        let mut broker = EntityBroker::new();
        let player = broker.spawn();
        broker
            .insert_part(player, PART_ENERGY, Box::new(ActorEnergy::new(100)))
            .unwrap();
        broker
            .insert_part(
                player,
                PART_POSITION,
                Box::new(Position { x: 1, y: 1 }) as Box<dyn Part>,
            )
            .unwrap();
        // A part outside the whitelist: the snapshot must fail closed.
        broker
            .insert_part(player, "NotWhitelisted", Box::new(1u32))
            .unwrap();
        let sim = Sim::new(broker, demo_zone(20, 10), player);
        match sim.save(&hooks) {
            Err(SaveError::UnserializablePart { name }) => assert_eq!(name, "NotWhitelisted"),
            other => panic!("expected UnserializablePart, got {other:?}"),
        }
    }

    #[test]
    fn rng_state_round_trips_after_save() {
        let hooks = roundtrip_hooks();
        let (mut sim, _p, _g) = populated_sim(5);
        for a in [
            PlayerAction::Wait,
            PlayerAction::Wait,
            PlayerAction::Move { dx: 1, dy: 0 },
        ] {
            sim.submit_action(a).unwrap();
        }
        let before = sim.save(&hooks).expect("save");
        let loaded = Sim::load(before.clone(), demo_zone(20, 10), &hooks, None).expect("load");
        // The ChaCha8 stream state round-trips through the save: post-load draws
        // match the pre-save continuation.
        let mut orig = before.rng.clone();
        let mut rel = loaded.ctx.rng.clone();
        for _ in 0..8 {
            assert_eq!(
                orig.next_u32(),
                rel.next_u32(),
                "RNG stream continues identically"
            );
        }
        // The named per-system streams are part of the snapshot too. The
        // goblin's attacks draw on the "combat" stream, so if the prefix
        // trained one, the load must resume it at the same word position —
        // otherwise a reloaded mid-fight world would replay different rolls
        // even though the parent stream matched.
        let label = tessera_core::combat::COMBAT_STREAM;
        let saved_stream = before
            .streams
            .get(label)
            .unwrap_or_else(|| panic!("the prefix must have drawn on {label:?}"));
        let restored = loaded
            .ctx
            .streams()
            .get(label)
            .unwrap_or_else(|| panic!("the loaded context must carry {label:?}"));
        assert_eq!(
            saved_stream, restored,
            "named stream state survives the save"
        );
        let mut orig_stream = saved_stream.clone();
        let mut rel_stream = restored.clone();
        for _ in 0..8 {
            assert_eq!(
                orig_stream.next_u32(),
                rel_stream.next_u32(),
                "named combat stream continues identically"
            );
        }
    }
}
