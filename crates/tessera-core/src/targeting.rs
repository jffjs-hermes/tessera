//! Native target legality: the query primitives that decide *which* cells and
//! entities an ability may legally point at, and in which order.
//!
//! # Division of labour
//!
//! Legality is native: bounds, walkability, occupancy (through the same
//! `tile_entry` classification movement uses), reach and the deterministic
//! order all live here. *Selection* — which ability to use and what to aim at
//! — is script policy; a script asks this module for the legal set and may
//! never invent targets the legal set does not contain.
//!
//! # Ordering
//!
//! Determinism rule: cells sort row-major (`y` ascending, then `x` ascending),
//! and entities inside one cell sort by entity id ascending. The combat
//! stream's draw order follows that order, so a replay with the same seed and
//! the same inputs resolves the same targets in the same sequence.
//!
//! # Modes
//!
//! - `user` — the actor itself;
//! - `adjacent` — any live entity at Chebyshev distance 1;
//! - `line { range }` — the Chebyshev-straight ray from the actor's cell toward
//!   the aim cell, at most `range` cells, stopping at the first non-walkable
//!   cell (which is never traversed) or the first occupied cell (which is
//!   traversed, its live entities are targets, and then the ray stops);
//! - `area { radius }` — every live cell-entity within Chebyshev `radius` of
//!   the aim cell (the actor's own cell when no aim is given). Walls do not
//!   block an area: every live entity in the footprint is a target.
//!
//! Every mode fails closed: an out-of-bounds aim, a zero range/radius or a
//! missing aim for a ray is an error, never an empty-but-successful query.

use hecs::Entity;
use serde::Deserialize;
use thiserror::Error;

use crate::ecs::PartTypeId;
use crate::events::{Health, PART_HEALTH, PART_POSITION, Point, Position, SimContext};
use crate::kinds::{AbilityTarget, MAX_TARGET_REACH};

/// Blueprint part naming an entity's side. Two entities carrying the same
/// `Team.id` are allies; anything else (a different id, or a missing part on
/// either side) is an enemy for legality purposes. Base content authors no
/// teams yet — the part is the minimal native relation source that later
/// content and the scenario layer can stamp.
pub const PART_TEAM: &str = "Team";

/// `parts.Team` payload: the side an actor belongs to.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Team {
    pub id: String,
}

/// `parts.TargetPolicy`: an ability's authored relation choice. When the part
/// is absent the native default applies unchanged (the hostile policy above:
/// allies and enemies, never the actor), so existing content keeps its
/// behavior; an ability that declares the part gates every mode through it.
pub const PART_TARGET_POLICY: &str = "TargetPolicy";

/// The three authored relation choices. The vocabulary is closed and
/// lowercase: an unknown name is a load error, never a silent fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RelationKind {
    /// The actor alone (a self-buff or self-heal). Spelled `self` in content;
    /// renamed because the variant name is a Rust keyword.
    #[serde(rename = "self")]
    Actor,
    /// The actor and its allies, never enemies.
    Friendly,
    /// Allies and enemies, never the actor unless `self_ok` says so.
    Hostile,
}

impl RelationKind {
    pub fn name(self) -> &'static str {
        match self {
            RelationKind::Actor => "self",
            RelationKind::Friendly => "friendly",
            RelationKind::Hostile => "hostile",
        }
    }

    /// Whether the relation naturally includes the actor.
    fn includes_self(self) -> bool {
        match self {
            RelationKind::Actor | RelationKind::Friendly => true,
            RelationKind::Hostile => false,
        }
    }
}

/// `parts.TargetPolicy = { relation = "self" }`: the authored relation policy
/// of one ability's use, applied to every targeting mode (the actor for
/// `user`, the enumerated set for `adjacent`/`line`/`area`).
///
/// `self_ok` is an optional override: when absent the relation's own default
/// decides (self/friendly accept the actor, hostile refuses it), so the common
/// declarations stay one field long.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetPolicy {
    pub relation: RelationKind,
    #[serde(default)]
    pub self_ok: Option<bool>,
}

impl TargetPolicy {
    /// The relation set this policy admits.
    pub fn relation_policy(self) -> RelationPolicy {
        let self_target = self.self_ok.unwrap_or(self.relation.includes_self());
        match self.relation {
            RelationKind::Actor => RelationPolicy {
                self_target,
                allies: false,
                enemies: false,
            },
            RelationKind::Friendly => RelationPolicy {
                self_target,
                allies: true,
                enemies: false,
            },
            RelationKind::Hostile => RelationPolicy {
                self_target,
                allies: true,
                enemies: true,
            },
        }
    }

    /// The policy of an ability that declares none: the unchanged default.
    pub fn default_policy() -> RelationPolicy {
        RelationPolicy::default()
    }
}

/// Why a target query could not be answered. Every variant is fail-closed:
/// the caller cancels the use, nothing is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum TargetError {
    #[error("aim cell ({x},{y}) is outside the zone")]
    OutOfBounds { x: i32, y: i32 },
    #[error("targeting mode declares a zero {kind}")]
    ZeroReach { kind: &'static str },
    #[error("targeting mode declares a reach above the {MAX_TARGET_REACH} cap")]
    ReachTooLarge { kind: &'static str },
    #[error("a line target needs an aim cell")]
    MissingAim,
}

/// How `other` stands relative to `actor`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TargetRelation {
    /// The actor itself.
    SelfActor,
    /// Same [`Team`] id as the actor.
    Ally,
    /// Different team, or no team on either side.
    Enemy,
}

/// Which relations a use accepts. Scripts own this policy choice; native owns
/// applying it to the enumerated candidates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RelationPolicy {
    pub self_target: bool,
    pub allies: bool,
    pub enemies: bool,
}

impl Default for RelationPolicy {
    /// Hostile targeting: every relation but the actor itself.
    fn default() -> Self {
        Self {
            self_target: false,
            allies: true,
            enemies: true,
        }
    }
}

impl RelationPolicy {
    /// A friendly policy: the actor plus its allies, never enemies.
    pub const FRIENDLY: Self = Self {
        self_target: true,
        allies: true,
        enemies: false,
    };

    /// A hostile policy: allies and enemies, never the actor.
    pub const HOSTILE: Self = Self {
        self_target: false,
        allies: true,
        enemies: true,
    };

    /// The actor only (self-buffs).
    pub const SELF_ONLY: Self = Self {
        self_target: true,
        allies: false,
        enemies: false,
    };

    /// Whether `relation` is inside this policy.
    pub fn allows(self, relation: TargetRelation) -> bool {
        match relation {
            TargetRelation::SelfActor => self.self_target,
            TargetRelation::Ally => self.allies,
            TargetRelation::Enemy => self.enemies,
        }
    }
}

/// One aim cell resolved end to end: the native legal entity set (each with the
/// cell it stands on), the cells the mode's query walks, and the actor's own
/// cell. Built by [`SimContext::target_preview`]; the UI draws it and nothing
/// else.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TargetPreview {
    /// The actor's cell, when it has a `Position`.
    pub origin: Option<Point>,
    /// The cells the mode's query returns, in the query's own order.
    pub cells: Vec<Point>,
    /// The legal target entities and their cells, in the mode's deterministic
    /// targeting order.
    pub legal: Vec<(Entity, Point)>,
}

impl TargetPreview {
    /// The legal entities alone, in targeting order.
    pub fn targets(&self) -> impl Iterator<Item = Entity> + '_ {
        self.legal.iter().map(|(e, _)| *e)
    }

    /// The cell a legal entity stands on, if it is in the set.
    pub fn cell_of(&self, entity: Entity) -> Option<Point> {
        self.legal
            .iter()
            .find(|(e, _)| *e == entity)
            .map(|(_, p)| *p)
    }
}

/// One live entity standing on a cell: the unit every mode enumerates.
#[derive(Clone, Copy, Debug)]
struct Occupant {
    entity: Entity,
    pos: Point,
}

impl SimContext {
    /// Whether the zone cell `point` carries the authored tag `tag`.
    /// Bounds-safe: out of bounds is always `false`.
    pub fn cell_tag(&self, point: Point, tag: &str) -> bool {
        self.map.cell_tag(point, tag)
    }

    /// The authored tags on `point`, sorted (`BTreeSet` iteration order).
    /// Out of bounds is an empty list.
    pub fn cell_tags(&self, point: Point) -> Vec<&String> {
        self.map.cell_tags(point)
    }

    /// Whether `point` is vetoed by any of `block_tags` (Charge's chokepoint
    /// veto reads this: a use from a cell carrying a blocking tag is illegal).
    /// Bounds-safe: out of bounds is vetoed.
    pub fn cell_blocked_by(&self, point: Point, block_tags: &[&str]) -> bool {
        if !self.map.in_bounds(point.x, point.y) {
            return true;
        }
        block_tags.iter().any(|t| self.map.cell_tag(point, t))
    }

    /// `other`'s relation to `actor`, from the authored [`Team`] part.
    pub fn relation_to(&self, actor: Entity, other: Entity) -> TargetRelation {
        if actor == other {
            return TargetRelation::SelfActor;
        }
        let b = self.broker.read().unwrap_or_else(|p| p.into_inner());
        let team = |e: Entity| {
            b.typed_part::<Team>(e, &PartTypeId::new(PART_TEAM))
                .map(|t| t.id.clone())
        };
        match (team(actor), team(other)) {
            (Some(a), Some(o)) if a == o => TargetRelation::Ally,
            _ => TargetRelation::Enemy,
        }
    }

    /// The legal target set of `target` for `actor`, in deterministic
    /// targeting order. `at` is the aim cell (required by `line`, optional for
    /// `area`, ignored by `user`/`adjacent`).
    pub fn legal_targets(
        &self,
        actor: Entity,
        target: AbilityTarget,
        at: Option<Point>,
    ) -> Result<Vec<Entity>, TargetError> {
        self.legal_targets_filtered(actor, target, at, RelationPolicy::default())
    }

    /// [`Self::legal_targets`] under an explicit relation policy.
    pub fn legal_targets_filtered(
        &self,
        actor: Entity,
        target: AbilityTarget,
        at: Option<Point>,
        policy: RelationPolicy,
    ) -> Result<Vec<Entity>, TargetError> {
        match target {
            AbilityTarget::User => Ok(vec![actor]),
            AbilityTarget::Adjacent => Ok(self.enumerate_adjacent(actor, policy)),
            AbilityTarget::Line { range } => {
                let cells = self.line_cells(actor, at, range)?;
                Ok(self.enumerate_cells(actor, &cells, policy))
            }
            AbilityTarget::Area { radius } => {
                let center = self.aim_or_self(actor, at)?;
                let cells = self.area_cells(center, radius)?;
                Ok(self.enumerate_cells(actor, &cells, policy))
            }
        }
    }

    /// The cells a `line { range }` ray traverses, in ray order, stopping at
    /// the first wall (not traversed) or occupied cell (traversed, then stop).
    pub fn line_cells(
        &self,
        actor: Entity,
        at: Option<Point>,
        range: u32,
    ) -> Result<Vec<Point>, TargetError> {
        let at = at.ok_or(TargetError::MissingAim)?;
        self.check_reach(range, "range")?;
        let Some(from) = self.position(actor) else {
            return Ok(Vec::new());
        };
        let dx = (at.x - from.x).signum();
        let dy = (at.y - from.y).signum();
        if dx == 0 && dy == 0 {
            return Ok(Vec::new());
        }
        let mut cells = Vec::new();
        let mut cur = Point::new(from.x, from.y);
        for _ in 0..range {
            let next = Point::new(cur.x + dx, cur.y + dy);
            if !self.map.is_walkable(next.x, next.y) {
                break;
            }
            cells.push(next);
            if self.cell_occupied(next, None) {
                break;
            }
            cur = next;
        }
        Ok(cells)
    }

    /// Every cell within Chebyshev `radius` of `center`, row-major
    /// (`y` ascending, then `x` ascending). Cells outside the zone are skipped
    /// (clipped footprint), never fabricated.
    pub fn area_cells(&self, center: Point, radius: u32) -> Result<Vec<Point>, TargetError> {
        self.check_reach(radius, "radius")?;
        if !self.map.in_bounds(center.x, center.y) {
            return Err(TargetError::OutOfBounds {
                x: center.x,
                y: center.y,
            });
        }
        let r = radius as i32;
        let mut cells = Vec::new();
        for y in (center.y - r)..=(center.y + r) {
            for x in (center.x - r)..=(center.x + r) {
                if self.map.in_bounds(x, y) {
                    cells.push(Point::new(x, y));
                }
            }
        }
        Ok(cells)
    }

    /// One aim cell resolved end to end: the native legal entity set, the cells
    /// the mode's query walks (a ray for `line`, the footprint for `area`, the
    /// occupants' own cells for the entity-select modes) and the actor's cell.
    ///
    /// A query that fails closed (an out-of-bounds aim, a ray with no aim)
    /// contributes an empty set, never a fabricated cell: the caller refuses the
    /// use and draws nothing. This is a read: it dispatches nothing and writes
    /// no part.
    pub fn target_preview(
        &self,
        actor: Entity,
        mode: AbilityTarget,
        at: Option<Point>,
    ) -> TargetPreview {
        let origin = self.position(actor).map(|p| Point::new(p.x, p.y));
        let legal = self
            .legal_targets(actor, mode, at)
            .map(|entities| self.with_cells(&entities))
            .unwrap_or_default();
        let cells = match mode {
            AbilityTarget::User => origin.into_iter().collect(),
            AbilityTarget::Adjacent => legal.iter().map(|(_, p)| *p).collect(),
            AbilityTarget::Line { range } => self.line_cells(actor, at, range).unwrap_or_default(),
            AbilityTarget::Area { radius } => self
                .aim_or_self(actor, at)
                .ok()
                .map(|center| self.area_cells(center, radius).unwrap_or_default())
                .unwrap_or_default(),
        };
        TargetPreview {
            origin,
            cells,
            legal,
        }
    }

    /// Pair each entity with the cell it stands on, keeping the supplied order
    /// and dropping an entity without a `Position`.
    fn with_cells(&self, entities: &[Entity]) -> Vec<(Entity, Point)> {
        let b = self.broker.read().unwrap_or_else(|p| p.into_inner());
        entities
            .iter()
            .filter_map(|e| {
                b.typed_part::<Position>(*e, &PartTypeId::new(PART_POSITION))
                    .map(|p| (*e, Point::new(p.x, p.y)))
            })
            .collect()
    }

    fn check_reach(&self, reach: u32, kind: &'static str) -> Result<(), TargetError> {
        if reach == 0 {
            return Err(TargetError::ZeroReach { kind });
        }
        if reach > MAX_TARGET_REACH {
            return Err(TargetError::ReachTooLarge { kind });
        }
        Ok(())
    }

    fn aim_or_self(&self, actor: Entity, at: Option<Point>) -> Result<Point, TargetError> {
        match at {
            Some(p) => {
                if !self.map.in_bounds(p.x, p.y) {
                    return Err(TargetError::OutOfBounds { x: p.x, y: p.y });
                }
                Ok(p)
            }
            None => {
                let p = self
                    .position(actor)
                    .ok_or(TargetError::OutOfBounds { x: 0, y: 0 })?;
                Ok(Point::new(p.x, p.y))
            }
        }
    }

    /// Every live positioned entity, sorted by `(y, x, entity id)`.
    fn occupants(&self) -> Vec<Occupant> {
        let b = self.broker.read().unwrap_or_else(|p| p.into_inner());
        let mut out: Vec<Occupant> = b
            .entities_with_part(PART_POSITION)
            .into_iter()
            .filter(|e| is_live(&b, *e))
            .filter_map(|entity| {
                b.typed_part::<Position>(entity, &PartTypeId::new(PART_POSITION))
                    .map(|p| Occupant {
                        entity,
                        pos: Point::new(p.x, p.y),
                    })
            })
            .collect();
        out.sort_by_key(|o| (o.pos.y, o.pos.x, o.entity));
        out
    }

    fn cell_occupied(&self, cell: Point, ignore: Option<Entity>) -> bool {
        let b = self.broker.read().unwrap_or_else(|p| p.into_inner());
        b.entities_with_part(PART_POSITION).into_iter().any(|e| {
            Some(e) != ignore
                && b.typed_part::<Position>(e, &PartTypeId::new(PART_POSITION))
                    .map(|p| p.x == cell.x && p.y == cell.y)
                    .unwrap_or(false)
        })
    }

    fn enumerate_adjacent(&self, actor: Entity, policy: RelationPolicy) -> Vec<Entity> {
        let Some(from) = self.position(actor) else {
            return Vec::new();
        };
        self.occupants()
            .into_iter()
            .filter(|o| (o.pos.x - from.x).abs() <= 1 && (o.pos.y - from.y).abs() <= 1)
            .filter(|o| o.entity != actor)
            .filter(|o| policy.allows(self.relation_to(actor, o.entity)))
            .map(|o| o.entity)
            .collect()
    }

    /// Enumerate `occupants` on `cells`, in the order the cells appear (which
    /// the mode builders emit row-major / ray order) and entity-id order inside
    /// one cell. `cells` is the traversal order, so a ray keeps its own
    /// ordering. When `active_only`, only cells that actually carry an entity
    /// are kept; the caller has already truncated the ray.
    fn enumerate_cells(
        &self,
        actor: Entity,
        cells: &[Point],
        policy: RelationPolicy,
    ) -> Vec<Entity> {
        let occupants = self.occupants();
        let mut out = Vec::new();
        for cell in cells {
            for o in occupants.iter().filter(|o| o.pos == *cell) {
                if o.entity == actor && !policy.self_target {
                    continue;
                }
                if policy.allows(self.relation_to(actor, o.entity)) {
                    out.push(o.entity);
                }
            }
        }
        out
    }
}

fn is_live(b: &crate::ecs::EntityBroker, entity: Entity) -> bool {
    b.typed_part::<Health>(entity, &PartTypeId::new(PART_HEALTH))
        .map(|h| h.hp > 0)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ecs::{EntityBroker, Part};
    use crate::events::SimContext;
    use crate::kinds::AbilityTarget;
    use crate::rng::SimRng;
    use crate::zone::Zone;

    /// 7x5 open room with wall column x = 6 and a one-cell door at (5, 2).
    fn zone() -> Zone {
        let mut cells = vec!["terrain.floor".to_string(); 7 * 5];
        for y in 0..5 {
            cells[y * 7 + 6] = "terrain.wall".to_string();
        }
        Zone::from_cells("test", 7, 5, Point::new(1, 1), cells)
    }

    fn spawn(broker: &mut EntityBroker, x: i32, y: i32, hp: i32) -> Entity {
        let e = broker.spawn();
        broker
            .insert_part(
                e,
                PART_POSITION,
                Box::new(Position { x, y }) as Box<dyn Part>,
            )
            .unwrap();
        broker
            .insert_part(e, PART_HEALTH, Box::new(Health { hp }) as Box<dyn Part>)
            .unwrap();
        e
    }

    fn spawn_team(broker: &mut EntityBroker, x: i32, y: i32, team: &str) -> Entity {
        let e = spawn(broker, x, y, 10);
        broker
            .insert_part(
                e,
                PART_TEAM,
                Box::new(Team {
                    id: team.to_string(),
                }) as Box<dyn Part>,
            )
            .unwrap();
        e
    }

    fn ctx_with(broker: EntityBroker) -> SimContext {
        SimContext::new(broker, zone(), SimRng::from_seed(7))
    }

    #[test]
    fn adjacent_is_chebyshev_one_and_excludes_the_actor() {
        let mut b = EntityBroker::new();
        let actor = spawn(&mut b, 3, 2, 10);
        let orth = spawn(&mut b, 4, 2, 10);
        let diag = spawn(&mut b, 4, 3, 10);
        let far = spawn(&mut b, 5, 2, 10);
        let ctx = ctx_with(b);
        let got = ctx
            .legal_targets(actor, AbilityTarget::Adjacent, None)
            .unwrap();
        assert_eq!(got.len(), 2);
        assert!(got.contains(&orth) && got.contains(&diag) && !got.contains(&far));
        assert!(!got.contains(&actor));
    }

    #[test]
    fn adjacent_skips_dead_entities() {
        let mut b = EntityBroker::new();
        let actor = spawn(&mut b, 3, 2, 10);
        spawn(&mut b, 4, 2, 0);
        let ctx = ctx_with(b);
        assert!(
            ctx.legal_targets(actor, AbilityTarget::Adjacent, None)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn line_stops_at_the_first_blocker_and_orders_by_id_within_a_cell() {
        let mut b = EntityBroker::new();
        let actor = spawn(&mut b, 1, 2, 10);
        let near = spawn(&mut b, 2, 3, 10);
        let first = spawn(&mut b, 3, 2, 10);
        let second = spawn(&mut b, 3, 2, 10);
        let beyond = spawn(&mut b, 4, 2, 10);
        let ctx = ctx_with(b);
        let got = ctx
            .legal_targets(
                actor,
                AbilityTarget::Line { range: 7 },
                Some(Point::new(6, 2)),
            )
            .unwrap();
        // The ray reaches (2,2) empty and (3,2) occupied: both entities on
        // that cell are targets (id order), and the ray stops there.
        assert_eq!(got, vec![first.min(second), first.max(second)]);
        assert!(!got.contains(&beyond) && !got.contains(&near));
    }

    #[test]
    fn line_stops_before_a_wall_cell() {
        let mut b = EntityBroker::new();
        let actor = spawn(&mut b, 1, 2, 10);
        let walled = spawn(&mut b, 6, 2, 10); // on the wall column
        let ctx = ctx_with(b);
        let got = ctx
            .legal_targets(
                actor,
                AbilityTarget::Line { range: 9 },
                Some(Point::new(6, 2)),
            )
            .unwrap();
        assert!(got.is_empty(), "wall cells are never traversed");
        assert!(!got.contains(&walled));
    }

    #[test]
    fn line_reach_beyond_the_ray_is_legal_and_short_rays_truncate() {
        let mut b = EntityBroker::new();
        let actor = spawn(&mut b, 1, 2, 10);
        let t2 = spawn(&mut b, 3, 2, 10);
        let ctx = ctx_with(b);
        let short = ctx
            .legal_targets(
                actor,
                AbilityTarget::Line { range: 1 },
                Some(Point::new(3, 2)),
            )
            .unwrap();
        assert!(short.is_empty(), "range 1 stops before the target cell");
        let long = ctx
            .legal_targets(
                actor,
                AbilityTarget::Line { range: 40 },
                Some(Point::new(3, 2)),
            )
            .unwrap();
        assert_eq!(long, vec![t2]);
    }

    #[test]
    fn line_diagonal_ray_is_chebyshev_straight() {
        let mut b = EntityBroker::new();
        let actor = spawn(&mut b, 1, 1, 10);
        let d1 = spawn(&mut b, 3, 3, 10);
        let d2 = spawn(&mut b, 4, 3, 10); // off the diagonal
        let ctx = ctx_with(b);
        let got = ctx
            .legal_targets(
                actor,
                AbilityTarget::Line { range: 5 },
                Some(Point::new(5, 5)),
            )
            .unwrap();
        assert_eq!(
            ctx.line_cells(actor, Some(Point::new(5, 5)), 5).unwrap(),
            vec![Point::new(2, 2), Point::new(3, 3)],
            "the diagonal ray runs (2,2) then (3,3) and stops on the occupant"
        );
        assert_eq!(got, vec![d1]);
        assert!(!got.contains(&d2));
    }

    #[test]
    fn area_footprint_is_row_major_and_clipped_to_the_zone() {
        let mut b = EntityBroker::new();
        let actor = spawn(&mut b, 0, 0, 10);
        let a = spawn(&mut b, 1, 0, 10);
        let bb = spawn(&mut b, 0, 1, 10);
        let c = spawn(&mut b, 1, 1, 10);
        let out = spawn(&mut b, 2, 2, 10);
        let ctx = ctx_with(b);
        let got = ctx
            .legal_targets(
                actor,
                AbilityTarget::Area { radius: 1 },
                Some(Point::new(0, 0)),
            )
            .unwrap();
        // Row-major: (0,0) is the actor and is excluded by the default policy.
        assert_eq!(got, vec![a, bb, c]);
        assert!(!got.contains(&out));
    }

    #[test]
    fn area_defaults_to_the_actor_cell() {
        let mut b = EntityBroker::new();
        let actor = spawn(&mut b, 3, 2, 10);
        let near = spawn(&mut b, 4, 2, 10);
        let ctx = ctx_with(b);
        let got = ctx
            .legal_targets(actor, AbilityTarget::Area { radius: 1 }, None)
            .unwrap();
        assert_eq!(got, vec![near]);
    }

    #[test]
    fn area_self_targeting_needs_the_self_policy() {
        let mut b = EntityBroker::new();
        let actor = spawn(&mut b, 3, 2, 10);
        let ctx = ctx_with(b);
        let all = ctx
            .legal_targets_filtered(
                actor,
                AbilityTarget::Area { radius: 1 },
                None,
                RelationPolicy::FRIENDLY,
            )
            .unwrap();
        assert_eq!(all, vec![actor]);
    }

    #[test]
    fn out_of_bounds_and_zero_reach_fail_closed() {
        let mut b = EntityBroker::new();
        let actor = spawn(&mut b, 3, 2, 10);
        let ctx = ctx_with(b);
        assert_eq!(
            ctx.legal_targets(
                actor,
                AbilityTarget::Area { radius: 1 },
                Some(Point::new(99, 0))
            ),
            Err(TargetError::OutOfBounds { x: 99, y: 0 })
        );
        assert_eq!(
            ctx.legal_targets(actor, AbilityTarget::Area { radius: 0 }, None),
            Err(TargetError::ZeroReach { kind: "radius" })
        );
        assert_eq!(
            ctx.legal_targets(
                actor,
                AbilityTarget::Line { range: 0 },
                Some(Point::new(4, 2))
            ),
            Err(TargetError::ZeroReach { kind: "range" })
        );
        assert_eq!(
            ctx.legal_targets(actor, AbilityTarget::Line { range: 3 }, None),
            Err(TargetError::MissingAim)
        );
        assert_eq!(
            ctx.legal_targets(
                actor,
                AbilityTarget::Line {
                    range: MAX_TARGET_REACH + 1
                },
                Some(Point::new(4, 2))
            ),
            Err(TargetError::ReachTooLarge { kind: "range" })
        );
    }

    #[test]
    fn self_ally_and_enemy_legality_follow_the_relation_policy() {
        let mut b = EntityBroker::new();
        let actor = spawn_team(&mut b, 3, 2, "knight");
        let ally = spawn_team(&mut b, 4, 2, "knight");
        let enemy = spawn_team(&mut b, 2, 2, "raider");
        let free = spawn(&mut b, 3, 1, 10); // no team: treated as hostile
        let ctx = ctx_with(b);

        assert_eq!(ctx.relation_to(actor, actor), TargetRelation::SelfActor);
        assert_eq!(ctx.relation_to(actor, ally), TargetRelation::Ally);
        assert_eq!(ctx.relation_to(actor, enemy), TargetRelation::Enemy);
        assert_eq!(ctx.relation_to(actor, free), TargetRelation::Enemy);

        let mut friendly = ctx
            .legal_targets_filtered(
                actor,
                AbilityTarget::Adjacent,
                None,
                RelationPolicy::FRIENDLY,
            )
            .unwrap();
        friendly.sort();
        let mut want = vec![ally];
        want.sort();
        assert_eq!(friendly, want, "friendly policy keeps the ally only");

        let mut hostile = ctx
            .legal_targets_filtered(
                actor,
                AbilityTarget::Adjacent,
                None,
                RelationPolicy::HOSTILE,
            )
            .unwrap();
        hostile.sort();
        let mut want = vec![ally, enemy, free];
        want.sort();
        assert_eq!(
            hostile, want,
            "hostile policy keeps every non-self relation"
        );

        let self_only = ctx
            .legal_targets_filtered(
                actor,
                AbilityTarget::Adjacent,
                None,
                RelationPolicy::SELF_ONLY,
            )
            .unwrap();
        assert!(self_only.is_empty(), "adjacent never contains the actor");

        assert_eq!(
            ctx.legal_targets_filtered(actor, AbilityTarget::User, None, RelationPolicy::SELF_ONLY)
                .unwrap(),
            vec![actor]
        );
    }

    #[test]
    fn occupied_cell_rejects_a_move_and_truncates_a_ray() {
        let mut b = EntityBroker::new();
        let actor = spawn(&mut b, 1, 2, 10);
        let body = spawn(&mut b, 2, 2, 10);
        let beyond = spawn(&mut b, 3, 2, 10);
        let ctx = ctx_with(b);
        assert!(ctx.cell_occupied(Point::new(2, 2), None));
        let ray = ctx.line_cells(actor, Some(Point::new(5, 2)), 5).unwrap();
        assert_eq!(ray, vec![Point::new(2, 2)]);
        let targets = ctx
            .legal_targets(
                actor,
                AbilityTarget::Line { range: 5 },
                Some(Point::new(5, 2)),
            )
            .unwrap();
        assert_eq!(targets, vec![body]);
        assert!(!targets.contains(&beyond));
    }

    #[test]
    fn cell_tags_and_the_chokepoint_veto_are_bounds_safe() {
        use std::collections::{BTreeMap, BTreeSet};
        let mut tags: BTreeMap<Point, BTreeSet<String>> = BTreeMap::new();
        let door = Point::new(5, 2);
        tags.insert(
            door,
            ["chokepoint".to_string(), "door".to_string()]
                .into_iter()
                .collect(),
        );
        let mut b = EntityBroker::new();
        let actor = spawn(&mut b, 5, 2, 10);
        let zone = zone().with_cell_tags(tags);
        let ctx = SimContext::new(b, zone, SimRng::from_seed(7));

        assert!(ctx.cell_tag(door, "chokepoint"));
        assert!(ctx.cell_tag(door, "door"));
        assert!(!ctx.cell_tag(door, "shrine"));
        assert_eq!(
            ctx.cell_tags(door)
                .iter()
                .map(|t| t.as_str())
                .collect::<Vec<_>>(),
            vec!["chokepoint", "door"]
        );
        assert!(ctx.cell_tags(Point::new(0, 0)).is_empty());
        assert!(!ctx.cell_tag(Point::new(-1, 0), "chokepoint"));
        assert!(!ctx.cell_tag(Point::new(99, 99), "chokepoint"));

        // Charge's veto: a use from a cell carrying a blocking tag is illegal.
        assert!(ctx.cell_blocked_by(door, &["chokepoint"]));
        assert!(!ctx.cell_blocked_by(Point::new(1, 2), &["chokepoint"]));
        assert!(ctx.cell_blocked_by(Point::new(-1, -1), &["chokepoint"]));
        let _ = actor;
    }

    #[test]
    fn relation_rejects_unknown_team_payloads() {
        assert!(toml::from_str::<Team>("id = \"knight\"").is_ok());
        assert!(toml::from_str::<Team>("id = \"knight\", side = 2").is_err());
    }

    #[test]
    fn a_line_preview_reports_the_ray_and_its_legal_targets() {
        let mut b = EntityBroker::new();
        let actor = spawn(&mut b, 1, 2, 10);
        let body = spawn(&mut b, 3, 2, 10);
        let ctx = ctx_with(b);
        let preview = ctx.target_preview(
            actor,
            AbilityTarget::Line { range: 4 },
            Some(Point::new(5, 2)),
        );
        // The ray walks east until the occupied cell (which it includes), then
        // stops: wall at x = 6 is never traversed.
        assert_eq!(preview.cells, vec![Point::new(2, 2), Point::new(3, 2),]);
        assert_eq!(preview.legal, vec![(body, Point::new(3, 2))]);
        assert_eq!(preview.origin, Some(Point::new(1, 2)));
    }

    #[test]
    fn an_area_preview_covers_the_aim_footprint_even_across_walls() {
        let mut b = EntityBroker::new();
        let actor = spawn(&mut b, 1, 2, 10);
        let beside = spawn(&mut b, 4, 2, 10);
        let ctx = ctx_with(b);
        let preview = ctx.target_preview(
            actor,
            AbilityTarget::Area { radius: 1 },
            Some(Point::new(4, 2)),
        );
        assert_eq!(
            preview.cells,
            vec![
                Point::new(3, 1),
                Point::new(4, 1),
                Point::new(5, 1),
                Point::new(3, 2),
                Point::new(4, 2),
                Point::new(5, 2),
                Point::new(3, 3),
                Point::new(4, 3),
                Point::new(5, 3),
            ]
        );
        assert_eq!(preview.legal, vec![(beside, Point::new(4, 2))]);
    }

    #[test]
    fn a_preview_that_fails_closed_is_empty_not_fabricated() {
        let mut b = EntityBroker::new();
        let actor = spawn(&mut b, 1, 2, 10);
        spawn(&mut b, 2, 2, 10);
        let ctx = ctx_with(b);
        // A ray needs an aim cell, and an out-of-bounds area aim is an error:
        // both contribute nothing to draw and nothing to target.
        let no_aim = ctx.target_preview(actor, AbilityTarget::Line { range: 3 }, None);
        assert!(no_aim.cells.is_empty() && no_aim.legal.is_empty());
        let outside = ctx.target_preview(
            actor,
            AbilityTarget::Area { radius: 1 },
            Some(Point::new(99, 99)),
        );
        assert!(outside.cells.is_empty() && outside.legal.is_empty());
        // The entity-select modes name the occupied cells instead of a ray.
        let adjacent = ctx.target_preview(actor, AbilityTarget::Adjacent, None);
        assert_eq!(adjacent.cells, vec![Point::new(2, 2)]);
        assert_eq!(adjacent.legal.len(), 1);
        let user = ctx.target_preview(actor, AbilityTarget::User, None);
        assert_eq!(user.cells, vec![Point::new(1, 2)]);
        assert_eq!(user.targets().collect::<Vec<_>>(), vec![actor]);
        assert_eq!(user.cell_of(actor), Some(Point::new(1, 2)));
    }
}
