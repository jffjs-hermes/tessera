use mlua::{Lua, Table, Value};

use crate::error::ScriptError;
use crate::host::{SharedHandles, lua_err, mlua_lua_err, point_to_lua};

pub(super) fn register(lua: &Lua, t: &Table, shared: &SharedHandles) -> Result<(), ScriptError> {
    // ---- world-slice nav / world API (reads over the shared reader; actions as
    // pending turn actions or spawn_at applied through the writer) ----

    let world_read = shared.world_read.clone();
    t.set(
        "map_size",
        lua.create_function(move |lua2, ()| {
            let (w, h) = world_read.map_size();
            let tbl = lua2
                .create_table()
                .map_err(|e: mlua::Error| mlua::Error::RuntimeError(e.to_string()))?;
            tbl.set("width", w).map_err(mlua_lua_err)?;
            tbl.set("height", h).map_err(mlua_lua_err)?;
            Ok(tbl)
        })?,
    )?;

    let world_read = shared.world_read.clone();
    t.set(
        "is_walkable",
        lua.create_function(move |_, (x, y): (i64, i64)| {
            Ok(world_read.is_walkable(x as i32, y as i32))
        })?,
    )?;

    let world_read = shared.world_read.clone();
    t.set(
        "is_occupied",
        lua.create_function(move |_, (x, y): (i64, i64)| {
            Ok(world_read.is_occupied(x as i32, y as i32))
        })?,
    )?;

    let world_read = shared.world_read.clone();
    t.set(
        "position",
        lua.create_function(move |lua2, entity: i64| {
            point_to_lua(lua2, world_read.position(entity as u64))
        })?,
    )?;

    let world_read = shared.world_read.clone();
    t.set(
        "player",
        lua.create_function(move |_, ()| Ok(world_read.player().map(|e| e as i64)))?,
    )?;

    let world_read = shared.world_read.clone();
    t.set(
        "is_alive",
        lua.create_function(move |_, entity: i64| Ok(world_read.is_alive(entity as u64)))?,
    )?;

    // `engine.cell_tag(x, y, tag)`: the authored per-cell tag query (the
    // Charge chokepoint veto / Hold the Door read). Bounds-safe: an
    // out-of-bounds or unknown tag reads false.
    let world_read = shared.world_read.clone();
    t.set(
        "cell_tag",
        lua.create_function(move |_, (x, y, tag): (i64, i64, String)| {
            Ok(world_read.cell_tag(x as i32, y as i32, &tag))
        })?,
    )?;

    let world_read = shared.world_read.clone();
    t.set(
        "distance",
        lua.create_function(move |_, (a, b): (i64, i64)| {
            Ok(world_read.distance(a as u64, b as u64).map(|d| d as i64))
        })?,
    )?;

    let world_read = shared.world_read.clone();
    t.set(
        "path",
        lua.create_function(move |lua2, (from, to): (i64, i64)| {
            let Some(path) = world_read.path(from as u64, to as u64) else {
                return Ok(Value::Nil);
            };
            let tbl = lua2
                .create_table()
                .map_err(|e: mlua::Error| mlua::Error::RuntimeError(e.to_string()))?;
            for (idx, (x, y)) in path.iter().enumerate() {
                let pt = lua2
                    .create_table()
                    .map_err(|e: mlua::Error| mlua::Error::RuntimeError(e.to_string()))?;
                pt.set("x", *x)
                    .map_err(|e: mlua::Error| mlua::Error::RuntimeError(e.to_string()))?;
                pt.set("y", *y)
                    .map_err(|e: mlua::Error| mlua::Error::RuntimeError(e.to_string()))?;
                tbl.set(idx + 1, pt).map_err(mlua_lua_err)?;
            }
            Ok(Value::Table(tbl))
        })?,
    )?;

    let world_read = shared.world_read.clone();
    t.set(
        "nearest_walkable",
        lua.create_function(move |lua2, (x, y): (i64, i64)| {
            point_to_lua(lua2, world_read.nearest_walkable(x as i32, y as i32))
        })?,
    )?;

    let world_read = shared.world_read.clone();
    let rng = shared.rng.clone();
    t.set(
        "random_walkable_tile",
        lua.create_function(move |lua2, ()| {
            let mut g = rng.lock().map_err(|_| lua_err("rng lock"))?;
            let mut stream = g.fork("random_walkable_tile");
            point_to_lua(lua2, world_read.random_walkable_tile(&mut stream))
        })?,
    )?;

    let world_read = shared.world_read.clone();
    t.set(
        "player_turns",
        lua.create_function(move |_, ()| Ok(world_read.player_turns()))?,
    )?;

    let world_read = shared.world_read.clone();
    t.set(
        "zone_start",
        lua.create_function(move |lua2, ()| point_to_lua(lua2, world_read.zone_start()))?,
    )?;

    let world_read = shared.world_read.clone();
    t.set(
        "world_state",
        lua.create_function(move |_, ()| Ok(world_read.world_state().map(|e| e as i64)))?,
    )?;
    Ok(())
}
