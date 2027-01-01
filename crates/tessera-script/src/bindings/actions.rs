use mlua::Lua;
use mlua::Table;

use crate::error::ScriptError;
use crate::host::{PendingAction, SharedHandles};

pub(super) fn register(lua: &Lua, t: &Table, shared: &SharedHandles) -> Result<(), ScriptError> {
    // Actions queue a pending turn action / spawn-at; the sim resolves
    // Step/Attack/Wander in its own turn loop (they are turn actions, not
    // part writes) and the host applies SpawnAt through the writer.
    let slot = shared.slot.clone();
    t.set(
        "step",
        lua.create_function(move |_, (entity, x, y): (i64, i64, i64)| {
            slot.pending_mut().push(PendingAction::Step {
                entity: entity as u64,
                x: x as i32,
                y: y as i32,
            });
            Ok(())
        })?,
    )?;

    let slot = shared.slot.clone();
    t.set(
        "attack",
        lua.create_function(move |_, (attacker, defender): (i64, i64)| {
            slot.pending_mut().push(PendingAction::Attack {
                attacker: attacker as u64,
                defender: defender as u64,
            });
            Ok(())
        })?,
    )?;

    let slot = shared.slot.clone();
    t.set(
        "use_ability",
        lua.create_function(move |_, (entity, ability, target): (i64, String, i64)| {
            slot.pending_mut().push(PendingAction::Ability {
                entity: entity as u64,
                ability: ability.clone(),
                target: target as u64,
            });
            Ok(())
        })?,
    )?;

    let slot = shared.slot.clone();
    t.set(
        "wander",
        lua.create_function(move |_, entity: i64| {
            slot.pending_mut().push(PendingAction::Wander {
                entity: entity as u64,
            });
            Ok(())
        })?,
    )?;
    Ok(())
}
