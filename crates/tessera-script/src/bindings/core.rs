use mlua::{Function, Lua, MultiValue, Table};

use crate::error::ScriptError;
use crate::host::{SharedHandles, lua_err, rng_call};
use crate::value;

pub(super) fn register(
    lua: &Lua,
    t: &Table,
    shared: &SharedHandles,
    script: &str,
    blueprint: &str,
) -> Result<(), ScriptError> {
    let api_version_val = crate::TESSERA_API_VERSION as i64;
    t.set(
        "api_version",
        lua.create_function(move |_, ()| Ok(api_version_val))?,
    )?;

    let blueprint = blueprint.to_string();
    t.set(
        "blueprint_name",
        lua.create_function(move |_, ()| Ok(blueprint.clone()))?,
    )?;

    // define_part -> core PartRegistry (schema integration).
    let registry = shared.registry.clone();
    let reg_script = script.to_string();
    t.set(
        "define_part",
        lua.create_function(move |lua2, (name, schema): (String, Table)| {
            let ty = value::schema_table_to_type(lua2, &name, &schema)
                .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
            let mut reg = registry.lock().map_err(|_| lua_err("registry lock"))?;
            reg.register_script_part(ty)
                .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
            let _ = &reg_script;
            Ok(())
        })?,
    )?;

    // on -> queue a registration for the host to apply after top level.
    let on_slot = shared.on_slot.clone();
    let on_script = script.to_string();
    t.set(
        "on",
        lua.create_function(
            move |_lua2, (event, priority, func): (String, i8, Function)| {
                on_slot.register(&on_script, &event, priority, func);
                Ok(())
            },
        )?,
    )?;

    // log -> tracing::info! under "script" target, and captured into the
    // deterministic log sink (drained by callers after a
    // dispatch so `engine.log` evidence appears in the sim event log).
    let sink = shared.log_sink.clone();
    t.set(
        "log",
        lua.create_function(move |_, msg: String| {
            tracing::info!(target: "script", "{msg}");
            sink.lock().expect("log sink lock").push(msg);
            Ok(())
        })?,
    )?;

    // rng(label) -> forked deterministic stream returning ints.
    let rng = shared.rng.clone();
    t.set(
        "rng",
        lua.create_function(move |lua2, label: String| {
            let mut g = rng.lock().map_err(|_| lua_err("rng lock"))?;
            let mut stream = g.fork(&label);
            let f = lua2.create_function_mut(move |_lua3, args: MultiValue| {
                rng_call(&mut stream, args).map_err(|e| mlua::Error::RuntimeError(e.to_string()))
            })?;
            Ok(f)
        })?,
    )?;
    Ok(())
}
