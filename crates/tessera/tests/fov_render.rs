//! Draw-path visibility: the renderer and the headless frame consumer take the
//! player's tile view from the same native set, so what the window draws and
//! what a headless run prints cannot disagree.
//!
//! Every case drives the real sim over a doorway fixture — two rooms split by a
//! wall column with a single door, plus a pillar in the far room:
//!
//! ```text
//! ######################
//! #........#....#......#
//! #........#....#......#
//! #........#...........#
//! #....................#   <- the doorway row
//! #........#...........#
//! #........#....#......#
//! ######################
//! ```
//!
//! The assertions are on emitted cells: which cells reach the renderer, which
//! entity lands on one, that the order is row-major and stable, and that the
//! text the headless path prints matches the cells cell for cell.
//!
//! Run with output to see the recorded traces:
//! `cargo test -p tessera --test fov_render -- --nocapture`

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use hecs::Entity;
use tessera::scripting::ScriptBridge;
use tessera::sim::{PlayerAction, Sim};
use tessera_core::ecs::{EntityBroker, Part};
use tessera_core::events::{PART_POSITION, Point, Position};
use tessera_core::tiles::TileRegistry;
use tessera_core::vfs::{DirVfs, Vfs};
use tessera_core::world::{RenderTile, World};
use tessera_core::zone::Zone;
use tessera_render::Cell;
use tessera_render::atlas::Atlas;

const DATA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/base");
const WIDTH: usize = 22;
const HEIGHT: usize = 8;
/// The wall column that splits the fixture into two rooms.
const WALL_X: i32 = 10;
/// The one open row of the wall column.
const DOOR_Y: i32 = 4;

struct Harness {
    sim: Sim,
    /// Keeps the blueprint world alive for the bridge the sim holds.
    _world: Arc<World>,
    tiles: TileRegistry,
    atlas: Atlas,
}

/// Build the world exactly as the binary does: register engine parts, load the
/// shipped scripts, sync schemas, then load the blueprints.
fn build_world(vfs: &DirVfs, bridge: &ScriptBridge) -> World {
    let mut world = World::new();
    world
        .register_component::<RenderTile>("Render")
        .expect("register Render");
    world
        .register_part::<Position>(PART_POSITION)
        .expect("register Position");
    world
        .register_part::<tessera_core::turns::ActorEnergy>(tessera_core::turns::PART_ENERGY)
        .expect("register ActorEnergy");
    world
        .register_part::<tessera_core::events::Health>(tessera_core::events::PART_HEALTH)
        .expect("register Health");
    for path in vfs.list("scripts").expect("list scripts") {
        if path.ends_with(".luau") {
            let src = vfs.read_to_string(&path).expect("read script");
            bridge.load(&path, &path, &src).expect("load script");
        }
    }
    bridge.sync_schemas(&mut world).expect("sync schemas");
    world.load(vfs).expect("load blueprints");
    world
}

/// The fixture rows: a player room, a wall column at `WALL_X` with one door on
/// `DOOR_Y`, a guard room, and one pillar in each room.
fn fixture_zone() -> Zone {
    let rows = [
        "######################",
        "#........#....#......#",
        "#....#...#....#......#",
        "#........#...........#",
        "#....................#",
        "#........#...........#",
        "#........#....#......#",
        "######################",
    ];
    let mut cells = Vec::with_capacity(WIDTH * HEIGHT);
    for row in rows {
        assert_eq!(row.len(), WIDTH, "every fixture row is the same width");
        for ch in row.chars() {
            cells.push(match ch {
                '#' => "terrain.wall".to_string(),
                _ => "terrain.floor".to_string(),
            });
        }
    }
    Zone::from_cells("fov_fixture", WIDTH, HEIGHT, Point::new(4, DOOR_Y), cells)
}

fn spawn_actor(world: &World, broker: &mut EntityBroker, bp: &str, x: i32, y: i32) -> Entity {
    let e = world.spawn_blueprint(bp, broker).expect("spawn blueprint");
    broker
        .insert_part(
            e,
            PART_POSITION,
            Box::new(Position { x, y }) as Box<dyn Part>,
        )
        .unwrap();
    e
}

/// The shipped pack on the fixture: the player on the door row in the left
/// room, the goblin behind the wall column in the right room.
fn harness() -> Harness {
    let vfs = DirVfs::new(PathBuf::from(DATA));
    let broker: Arc<RwLock<EntityBroker>> = Arc::new(RwLock::new(EntityBroker::new()));
    let bridge = ScriptBridge::new(broker.clone());
    let world = Arc::new(build_world(&vfs, &bridge));
    bridge.set_world(world.clone());

    let (player, goblin) = {
        let mut b = broker.write().unwrap();
        let player = spawn_actor(&world, &mut b, "Player", 4, DOOR_Y);
        let goblin = spawn_actor(&world, &mut b, "Goblin", 13, 5);
        (player, goblin)
    };
    let world_state = {
        let mut b = broker.write().unwrap();
        b.spawn()
    };
    bridge.set_world_state_entity(world_state);

    let sim = Sim::from_shared(
        broker.clone(),
        Some(bridge),
        fixture_zone(),
        player,
        Some(goblin),
    );
    let tiles = TileRegistry::load(&vfs).expect("load tiles");
    let mut chars = tiles.glyph_chars();
    chars.push('?');
    chars.extend(tessera::ui::ui_chars());
    let atlas = Atlas::build(&chars);
    Harness {
        sim,
        _world: world,
        tiles,
        atlas,
    }
}

impl Harness {
    fn drawn(&self) -> Vec<Cell> {
        self.sim.drawn_cells(&self.tiles, &self.atlas)
    }

    fn visible(&self) -> Vec<Point> {
        let mut v: Vec<Point> = self
            .sim
            .visible_cells(self.sim.player_entity())
            .expect("the player has a position")
            .into_iter()
            .collect();
        v.sort_by_key(|p| (p.y, p.x));
        v
    }

    /// The drawn glyph at `(x, y)`, or `None` when nothing is emitted there.
    fn glyph_at(&self, cells: &[Cell], x: i32, y: i32) -> Option<char> {
        cells
            .iter()
            .find(|c| c.x == x as u32 && c.y == y as u32)
            .map(|c| self.atlas.char_of(c.glyph).expect("a known glyph"))
    }

    /// The headless text map as rows of chars.
    fn headless_rows(&self) -> Vec<Vec<char>> {
        self.sim
            .text_map_visible(&self.tiles)
            .lines()
            .map(|l| {
                let mut row: Vec<char> = l.chars().collect();
                row.resize(WIDTH, ' ');
                row
            })
            .collect()
    }
}

#[test]
fn an_unseen_wall_cell_is_never_drawn() {
    let h = harness();
    let cells = h.drawn();
    let visible = h.visible();

    // The map is partly out of sight, so far fewer cells are emitted than the
    // map has.
    assert!(
        cells.len() <= WIDTH * HEIGHT,
        "the view cannot emit more cells than the map has"
    );
    assert_eq!(cells.len(), visible.len(), "one cell per visible tile");
    assert!(
        cells.len() < WIDTH * HEIGHT,
        "a partly unseen map must not emit every cell (emitted {})",
        cells.len()
    );

    // A cell one column past the wall on the row above the door is inside the
    // sight radius (squared distance 53 against a radius of 8) yet the wall
    // column stands between it and the player: not visible, not drawn.
    let hidden = Point::new(11, 6);
    assert!(
        !visible.contains(&hidden),
        "the cell behind the wall column is out of sight"
    );
    assert_eq!(h.glyph_at(&cells, hidden.x, hidden.y), None);

    // The wall face itself is lit — the scan stops beyond an opaque cell, it
    // does not shadow the cell the viewer is looking at.
    let wall_face = Point::new(WALL_X, DOOR_Y - 1);
    assert!(visible.contains(&wall_face), "the wall face is lit");
    assert!(h.glyph_at(&cells, wall_face.x, wall_face.y).is_some());
}

#[test]
fn the_doorway_reveals_its_own_row_and_nothing_else() {
    let h = harness();
    let visible = h.visible();

    // Through the door, on the door row, the guard room is lit as far as the
    // sight radius reaches.
    for x in WALL_X..=WALL_X + 2 {
        assert!(
            visible.contains(&Point::new(x, DOOR_Y)),
            "the doorway row admits light at x={x}"
        );
    }
    // A row further off the door, the wall column is opaque again and nothing
    // past it on that side of the door is lit.
    for y in [DOOR_Y - 2, DOOR_Y + 2] {
        for x in WALL_X + 1..=WALL_X + 3 {
            assert!(
                !visible.contains(&Point::new(x, y)),
                "off the doorway row, ({x},{y}) stays behind the wall"
            );
        }
    }
}

#[test]
fn a_pillar_casts_a_corner_shadow() {
    let h = harness();
    let visible = h.visible();
    let cells = h.drawn();

    // The near pillar sits at (5, 2) and its face is lit; the cell diagonally
    // behind its corner is shadowed while the cell beside it stays lit: the
    // characteristic corner wedge.
    let pillar = Point::new(5, 2);
    assert!(visible.contains(&pillar), "the pillar face is lit");
    let behind_the_corner = Point::new(6, 0);
    assert!(
        !visible.contains(&behind_the_corner),
        "the pillar's corner shadows the cell diagonally behind it"
    );
    assert_eq!(
        h.glyph_at(&cells, behind_the_corner.x, behind_the_corner.y),
        None
    );
    let beside_the_corner = Point::new(6, 1);
    assert!(
        visible.contains(&beside_the_corner),
        "the cell beside the corner stays lit"
    );
}

#[test]
fn an_entity_on_an_unseen_cell_is_not_drawn() {
    let mut h = harness();
    let goblin = h
        .sim
        .renderables()
        .last()
        .expect("a goblin is drawn")
        .clone();
    assert_eq!((goblin.x, goblin.y), (13, 5));
    let cells = h.drawn();
    assert_eq!(
        h.glyph_at(&cells, goblin.x, goblin.y),
        None,
        "the goblin behind the wall column is not drawn"
    );

    // Reposition the player through the door onto the guard-room side: the
    // goblin's cell becomes visible and the goblin is drawn there.
    h.sim
        .set_entity_position(h.sim.player_entity(), WALL_X + 1, DOOR_Y)
        .expect("the door row is walkable");
    let visible = h.visible();
    assert!(visible.contains(&Point::new(goblin.x, goblin.y)));
    let cells = h.drawn();
    assert_eq!(
        h.glyph_at(&cells, goblin.x, goblin.y),
        Some('g'),
        "the same entity is drawn once its cell is in view"
    );
}

#[test]
fn the_draw_order_is_row_major_and_repeatable() {
    let h = harness();
    let cells = h.drawn();
    let keys: Vec<(u32, u32)> = cells.iter().map(|c| (c.y, c.x)).collect();
    let mut sorted = keys.clone();
    sorted.sort_unstable();
    assert_eq!(keys, sorted, "cells are emitted in row-major order");

    let again = h.drawn();
    assert_eq!(
        cells_key(&cells),
        cells_key(&again),
        "an unchanged view composes the same cells"
    );
}

/// A comparable projection of a cell list (the GPU cell type is a packed
/// instance, not an `Eq` value type).
type CellKey = (u32, u32, u32, [u32; 4], [u32; 4]);

fn cells_key(cells: &[Cell]) -> Vec<CellKey> {
    cells
        .iter()
        .map(|c| {
            (
                c.x,
                c.y,
                c.glyph,
                c.fg.map(f32::to_bits),
                c.bg.map(f32::to_bits),
            )
        })
        .collect()
}

#[test]
fn the_rendered_cells_and_the_headless_text_agree() {
    let mut h = harness();
    // Player view, and then two moved views, so the comparison covers a
    // reposition as well as the start state.
    for step in 0..3 {
        let cells = h.drawn();
        let rows = h.headless_rows();
        for y in 0..HEIGHT as u32 {
            for x in 0..WIDTH as u32 {
                let drawn = h.glyph_at(&cells, x as i32, y as i32);
                let printed = rows[y as usize][x as usize];
                match drawn {
                    Some(ch) => assert_eq!(
                        ch, printed,
                        "step {step}: the frame and the text map differ at ({x},{y})"
                    ),
                    None => assert_eq!(
                        printed, ' ',
                        "step {step}: a cell with no drawn cell must print blank at ({x},{y})"
                    ),
                }
            }
        }
        h.sim
            .submit_action(PlayerAction::Move { dx: 1, dy: 0 })
            .expect("walk right along the door row");
    }
}

#[test]
fn a_step_into_view_adds_exactly_the_newly_lit_cells() {
    let mut h = harness();
    let before: Vec<Point> = h.visible();
    h.sim
        .submit_action(PlayerAction::Move { dx: 1, dy: 0 })
        .expect("walk right along the door row");
    let after = h.visible();
    assert_ne!(before, after, "moving changes the view");
    let dropped: Vec<(i32, i32)> = before
        .iter()
        .filter(|p| !after.contains(p))
        .map(|p| (p.x, p.y))
        .collect();
    // The only cells that go dark are the two the pillar now shadows from the
    // new vantage point: a step changes which side of a corner is lit.
    assert_eq!(
        dropped,
        vec![(5, 0), (5, 1)],
        "the step's shadow shift is exactly the pillar's new wedge"
    );
    assert!(
        after.len() > before.len(),
        "stepping toward the door reveals more than it hides"
    );
    // The frame keeps agreeing with the text map after the step.
    let cells = h.drawn();
    let rows = h.headless_rows();
    for cell in &cells {
        assert_eq!(
            h.atlas.char_of(cell.glyph),
            rows[cell.y as usize].get(cell.x as usize).copied(),
            "post-step parity at ({},{})",
            cell.x,
            cell.y
        );
    }
}
