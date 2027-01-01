use mlua::{Lua, Table, Value};
use tessera_core::kinds::TuningValue;

use crate::error::ScriptError;
use crate::host::SharedHandles;

pub(super) fn register(lua: &Lua, t: &Table, shared: &SharedHandles) -> Result<(), ScriptError> {
    // `engine.ability_ready(entity, ability)`: the native resource-invariant
    // read (charge available, no live cooldown). The policy gate only —
    // native still enforces the spend on resolution.
    let world_read = shared.world_read.clone();
    t.set(
        "ability_ready",
        lua.create_function(move |_, (entity, ability): (i64, String)| {
            Ok(world_read.ability_ready(entity as u64, &ability))
        })?,
    )?;

    // item -> read-only summary of one `Item_*` blueprint. `nil` for an
    // unknown id, so a policy script can test an id before using it
    // (fail-closed nil-read, never a fabricated zero row).
    let world_read = shared.world_read.clone();
    t.set(
        "item",
        lua.create_function(move |lua2, id: String| {
            let value: Value = match world_read.item_info(&id) {
                None => Value::Nil,
                Some(info) => {
                    let tbl = lua2.create_table()?;
                    tbl.set("id", id.clone())?;
                    tbl.set("name", info.name)?;
                    tbl.set("slot", info.slot)?;
                    tbl.set("weight", info.weight)?;
                    tbl.set("tier", info.tier)?;
                    tbl.set("price", info.price)?;
                    tbl.set("ac", info.ac)?;
                    tbl.set("block", info.block)?;
                    tbl.set("hands", info.hands)?;
                    tbl.set("cost", info.cost)?;
                    tbl.set("lo", info.lo)?;
                    tbl.set("hi", info.hi)?;
                    tbl.set("accuracy_bonus", info.accuracy_bonus)?;
                    let resist = lua2.create_table()?;
                    for (k, v) in &info.resist {
                        resist.set(k.as_str(), *v)?;
                    }
                    tbl.set("resist", resist)?;
                    let threshold = lua2.create_table()?;
                    for (k, v) in &info.threshold {
                        threshold.set(k.as_str(), *v)?;
                    }
                    tbl.set("threshold", threshold)?;
                    Value::Table(tbl)
                }
            };
            Ok(value)
        })?,
    )?;

    // ability -> read-only projection of one ability blueprint: the
    // authored declaration and its per-rank scaling steps. `nil` for an
    // unknown id (fail-closed nil-read). The ability rules handler reads
    // this once per recompute and never re-parses content itself.
    let world_read = shared.world_read.clone();
    t.set(
        "ability",
        lua.create_function(move |lua2, id: String| {
            let value: Value = match world_read.ability_declaration(&id) {
                None => Value::Nil,
                Some(decl) => {
                    let tbl = lua2.create_table()?;
                    tbl.set("id", id.clone())?;
                    tbl.set("max", decl.max)?;
                    tbl.set("recharge", decl.recharge)?;
                    tbl.set("cooldown", decl.cooldown)?;
                    tbl.set("lo", decl.lo)?;
                    tbl.set("hi", decl.hi)?;
                    tbl.set("mult", decl.mult)?;
                    tbl.set("acc_bonus", decl.acc_bonus)?;
                    tbl.set("has_damage", decl.has_damage)?;
                    let per_rank = lua2.create_table()?;
                    for (k, v) in &decl.per_rank {
                        per_rank.set(k.as_str(), *v)?;
                    }
                    tbl.set("per_rank", per_rank)?;
                    // Rank-threshold steps: a one-time delta set applied
                    // once the granting skill reaches `rank`. Flattened as
                    // `{ rank = 4, charges = 1 }` per entry.
                    let thresholds = lua2.create_table()?;
                    for (i, threshold) in decl.thresholds.iter().enumerate() {
                        let entry = lua2.create_table()?;
                        entry.set("rank", threshold.rank)?;
                        for (k, v) in &threshold.deltas {
                            entry.set(k.as_str(), *v)?;
                        }
                        thresholds.set(i + 1, entry)?;
                    }
                    tbl.set("thresholds", thresholds)?;
                    let grants = lua2.create_table()?;
                    for (i, (skill, rank)) in decl.grants.iter().enumerate() {
                        let entry = lua2.create_table()?;
                        entry.set("skill", skill.as_str())?;
                        entry.set("rank", *rank)?;
                        grants.set(i + 1, entry)?;
                    }
                    tbl.set("grants", grants)?;
                    Value::Table(tbl)
                }
            };
            Ok(value)
        })?,
    )?;

    // tuning -> read-only view of one typed tuning table. Returns a Lua
    // proxy table; a missing table or missing key raises a script error
    // (fail-closed, matching how the rest of the API treats absent
    // keys). The proxy is deliberately empty: values live in a hidden
    // source table captured by the metatable, so `__index` reads through
    // to it (raising on unknown keys) and `__newindex` raises for every
    // write — scripts can read tuning but never mutate it.
    let world_read = shared.world_read.clone();
    t.set(
        "tuning",
        lua.create_function(move |lua2, table: String| {
            let values = world_read.tuning_table(&table).ok_or_else(|| {
                mlua::Error::RuntimeError(format!("unknown tuning table '{table}'"))
            })?;
            let src = lua2.create_table()?;
            for (k, v) in values {
                let lv = match v {
                    TuningValue::Int(n) => Value::Integer(n),
                    TuningValue::Percent(p) => {
                        let pct = lua2.create_table()?;
                        pct.set("pct", p.pct)?;
                        Value::Table(pct)
                    }
                    TuningValue::IntList(items) => {
                        let list = lua2.create_table()?;
                        for (i, n) in items.iter().enumerate() {
                            list.set(i + 1, *n)?;
                        }
                        Value::Table(list)
                    }
                };
                src.set(k, lv)?;
            }
            let proxy = lua2.create_table()?;
            let meta = lua2.create_table()?;
            let err_table = table.clone();
            let src_meta = src.clone();
            meta.set(
                "__index",
                lua2.create_function(move |_lua3, (proxy, k): (Table, String)| {
                    let _ = proxy;
                    match src_meta.get::<Value>(k.as_str()) {
                        Ok(v) if v != Value::Nil => Ok(v),
                        _ => Err(mlua::Error::RuntimeError(format!(
                            "unknown tuning key '{k}' in tuning table '{err_table}'"
                        ))),
                    }
                })?,
            )?;
            let err_table = table.clone();
            meta.set(
                "__newindex",
                lua2.create_function(move |_, (_t, k, _v): (Table, String, Value)| {
                    Err::<(), _>(mlua::Error::RuntimeError(format!(
                        "tuning table '{err_table}.{k}' is read-only \
                             (apply overrides natively)"
                    )))
                })?,
            )?;
            proxy.set_metatable(Some(meta))?;
            Ok(proxy)
        })?,
    )?;
    Ok(())
}
