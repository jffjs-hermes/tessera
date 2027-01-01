use hecs::Entity;
use tessera_core::ecs::{EntityBroker, PartTypeId};
use tessera_core::events::{Health, PART_HEALTH, RecomputeAbilities};
use tessera_core::world::World;

use super::Sim;
use super::handlers::drain_event_lines;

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

#[allow(dead_code)]
impl Sim {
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
                        .unwrap_or_else(|| id.to_string());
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
