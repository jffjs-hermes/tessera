//! Registration of the versioned engine.* Lua API table, grouped by domain.

mod actions;
mod content;
mod core;
mod entity;
mod fov;
mod world;

use mlua::{Lua, Table};

use crate::error::ScriptError;
use crate::host::SharedHandles;

pub(crate) fn build_engine(
    lua: &Lua,
    shared: SharedHandles,
    script: &str,
    blueprint: &str,
) -> Result<Table, ScriptError> {
    let t = lua.create_table()?;
    core::register(lua, &t, &shared, script, blueprint)?;
    entity::register(lua, &t, &shared)?;
    world::register(lua, &t, &shared)?;
    fov::register(lua, &t, &shared)?;
    content::register(lua, &t, &shared)?;
    actions::register(lua, &t, &shared)?;
    t.raw_set("EARLY", -64)?;
    t.raw_set("NORMAL", 0)?;
    t.raw_set("LATE", 64)?;
    Ok(t)
}
