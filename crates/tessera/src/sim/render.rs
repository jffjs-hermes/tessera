use std::collections::BTreeSet;

use hecs::Entity;
use tessera_core::ecs::EntityBroker;
use tessera_core::events::{PART_POSITION, Point, Position};
use tessera_core::tiles::{Rgb, Tile, TileRegistry, TileVisual};
use tessera_core::world::RenderTile;
use tessera_core::zone::Zone;
use tessera_render::Cell;
use tessera_render::atlas::Atlas;

use super::{RenderTarget, Sim};

impl Sim {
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

/// The glyph for a tile id, falling back to `'?'`.
pub(super) fn tile_glyph(tiles: &TileRegistry, id: &str) -> char {
    match tiles.get(id).visual {
        tessera_core::tiles::TileVisual::Glyph { ch } => ch,
    }
}
