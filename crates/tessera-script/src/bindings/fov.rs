use mlua::{Lua, Table, Value};

use crate::error::ScriptError;
use crate::host::{SharedHandles, mlua_lua_err};

pub(super) fn register(lua: &Lua, t: &Table, shared: &SharedHandles) -> Result<(), ScriptError> {
    let world_read = shared.world_read.clone();
    t.set(
        "sight_radius",
        lua.create_function(move |_, entity: i64| {
            Ok(world_read.sight_radius(entity as u64) as i64)
        })?,
    )?;

    // `engine.visible(from, x, y)`: the native line-of-sight query, one
    // call per decision. Detection policy reads this instead of rolling
    // its own geometry; the scan never crosses back into a script.
    let world_read = shared.world_read.clone();
    t.set(
        "visible",
        lua.create_function(move |_, (from, x, y): (i64, i64, i64)| {
            Ok(world_read.visible(from as u64, x as i32, y as i32))
        })?,
    )?;

    // `engine.can_see(from, target)`: the per-target form — the target's
    // cell is resolved natively, so a policy needs no coordinate plumbing.
    // An absent/despawned entity answers `false` (fail-closed).
    let world_read = shared.world_read.clone();
    t.set(
        "can_see",
        lua.create_function(move |_, (from, target): (i64, i64)| {
            Ok(world_read.can_see(from as u64, target as u64))
        })?,
    )?;

    // `engine.visible_cells(from)`: the whole derived visible set as an
    // array of `{x, y}` rows, already in the native sorted order. Scripts
    // never loop the map for this — one call returns the bounded set.
    let world_read = shared.world_read.clone();
    t.set(
        "visible_cells",
        lua.create_function(move |lua2, from: i64| {
            let Some(cells) = world_read.visible_cells(from as u64) else {
                return Ok(Value::Nil);
            };
            let tbl = lua2
                .create_table()
                .map_err(|e: mlua::Error| mlua::Error::RuntimeError(e.to_string()))?;
            for (idx, (x, y)) in cells.iter().enumerate() {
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
    Ok(())
}
