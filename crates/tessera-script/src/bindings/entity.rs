use std::collections::BTreeMap;
use std::sync::atomic::Ordering;

use mlua::{Lua, Table, Value};
use tessera_core::script_part::PartValue;

use crate::error::ScriptError;
use crate::host::{PendingAction, SharedHandles};
use crate::value;

pub(super) fn register(lua: &Lua, t: &Table, shared: &SharedHandles) -> Result<(), ScriptError> {
    // get_part reads the dispatch snapshot (read-only).
    let slot = shared.slot.clone();
    t.set(
        "get_part",
        lua.create_function(move |lua2, (entity, name): (i64, String)| {
            let snapshot = slot.snapshot();
            let value: Value = match snapshot.get(&(entity as u64)).and_then(|p| p.get(&name)) {
                Some(fields) => {
                    let table = value::field_table_to_lua(lua2, fields)
                        .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
                    Value::Table(table)
                }
                None => Value::Nil,
            };
            Ok(value)
        })?,
    )?;

    let slot = shared.slot.clone();
    t.set(
        "try_entity",
        lua.create_function(move |_lua2, entity: i64| {
            Ok(slot.snapshot().contains_key(&(entity as u64)))
        })?,
    )?;

    // entities -> every entity id in the dispatch snapshot, ascending.
    // The snapshot is BTreeMap-keyed, so the list order is deterministic;
    // a policy can therefore scan candidates without a hash-order hazard.
    let slot = shared.slot.clone();
    t.set(
        "entities",
        lua.create_function(move |lua2, ()| {
            let tbl = lua2.create_table()?;
            for (idx, id) in slot.snapshot().keys().enumerate() {
                tbl.set(idx + 1, *id as i64)
                    .map_err(|e: mlua::Error| mlua::Error::RuntimeError(e.to_string()))?;
            }
            Ok(tbl)
        })?,
    )?;

    // hp -> the entity's live Health.hp from the snapshot, or nil when it
    // carries no Health part (a non-creature entity).
    let slot = shared.slot.clone();
    t.set(
        "hp",
        lua.create_function(move |_, entity: i64| {
            let hp = slot
                .snapshot()
                .get(&(entity as u64))
                .and_then(|parts| parts.get("Health"))
                .and_then(|fields| fields.get("hp"))
                .and_then(|v| match v {
                    PartValue::Int(n) => Some(*n),
                    _ => None,
                });
            Ok(hp)
        })?,
    )?;

    // pos -> read-only Position accessor from the snapshot ({x, y} or nil).
    let slot = shared.slot.clone();
    t.set(
        "pos",
        lua.create_function(move |lua2, entity: i64| {
            let value: Value = match slot
                .snapshot()
                .get(&(entity as u64))
                .and_then(|parts| parts.get("Position"))
            {
                Some(fields) => {
                    let x = match fields.get("x") {
                        Some(PartValue::Int(v)) => *v,
                        _ => 0,
                    };
                    let y = match fields.get("y") {
                        Some(PartValue::Int(v)) => *v,
                        _ => 0,
                    };
                    let tbl = lua2
                        .create_table()
                        .map_err(|e: mlua::Error| mlua::Error::RuntimeError(e.to_string()))?;
                    tbl.set("x", x)
                        .map_err(|e: mlua::Error| mlua::Error::RuntimeError(e.to_string()))?;
                    tbl.set("y", y)
                        .map_err(|e: mlua::Error| mlua::Error::RuntimeError(e.to_string()))?;
                    Value::Table(tbl)
                }
                None => Value::Nil,
            };
            Ok(value)
        })?,
    )?;

    // set_part -> pending action (applied after handler returns).
    let slot = shared.slot.clone();
    t.set(
        "set_part",
        lua.create_function(move |lua2, (entity, name, tbl): (i64, String, Table)| {
            let mut fields = BTreeMap::new();
            for pair in tbl.pairs::<String, Value>() {
                let (k, v) = pair?;
                let pv = value::lua_to_part_value(&v)
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
                fields.insert(k, pv);
            }
            let _ = lua2;
            slot.pending_mut().push(PendingAction::SetPart {
                entity: entity as u64,
                name,
                fields,
            });
            Ok(())
        })?,
    )?;

    // spawn/despawn -> pending actions with a deterministic host-side id.
    let slot = shared.slot.clone();
    let next_id = shared.next_entity.clone();
    t.set(
        "spawn",
        lua.create_function(move |_lua2, blueprint: String| {
            let id = next_id.fetch_add(1, Ordering::Relaxed);
            slot.pending_mut().push(PendingAction::Spawn {
                id,
                blueprint: blueprint.clone(),
            });
            Ok(id as i64)
        })?,
    )?;
    let slot = shared.slot.clone();
    t.set(
        "despawn",
        lua.create_function(move |_lua2, entity: i64| {
            slot.pending_mut().push(PendingAction::Despawn {
                entity: entity as u64,
            });
            Ok(())
        })?,
    )?;

    let slot = shared.slot.clone();
    let next_id = shared.next_entity.clone();
    t.set(
        "spawn_at",
        lua.create_function(
            move |_lua2, (blueprint, x, y): (String, Option<i64>, Option<i64>)| {
                let id = next_id.fetch_add(1, Ordering::Relaxed);
                slot.pending_mut().push(PendingAction::SpawnAt {
                    id,
                    blueprint: blueprint.clone(),
                    x: x.map(|v| v as i32),
                    y: y.map(|v| v as i32),
                });
                Ok(id as i64)
            },
        )?,
    )?;
    Ok(())
}
