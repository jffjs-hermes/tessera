-- tessera-api: 1
-- Raider AI: chase the player, dirty-trick when adjacent, no corpse policy.
--
-- The real AI path (the ActorTurnStart turn hook) with a creature-local brain
-- part, so the demo goblin's respawn response never applies to a batch run.
-- Detection is sight AND range: the native line-of-sight scan must see the foe
-- (no wall or corner between them) and the foe must be inside `detect`, the
-- brain's range. The walk is the engine's grid path, so the single-file queue
-- through a choke point is emergent from occupancy rather than scripted.
--
-- Two policy rules ride on top of phase 1:
--   - Dirty Trick: adjacent, the player is not already blinded, a 60% gate
--     passes and the cooldown is ready -> blind instead of attacking.
--   - Challenge: a live mark names its challenger in `<status id>.value`; the
--     raider prefers that foe over the player when it is otherwise reachable.

engine.define_part("RaiderBrain", {
  fields = {
    detect = { kind = "int", default = 40, min = 1, max = 100 },
  },
})

local ADJACENT2 = 2 -- 8-neighbourhood: squared distance of one step

local function blinded(entity)
  local statuses = engine.get_part(entity, "StatusEffects")
  return statuses ~= nil and (statuses.Status_Blinded or 0) > 0
end

engine.on("ActorTurnStart", engine.NORMAL, function(ev)
  local me = ev.actor
  local brain = engine.get_part(me, "RaiderBrain")
  if not brain then return true end
  if not engine.is_alive(me) then return true end

  -- Challenge preference: the mark's payload is the challenger's id.
  local foe = nil
  local statuses = engine.get_part(me, "StatusEffects")
  if statuses ~= nil then
    local challenger = statuses["Status_Challenged.value"]
    if challenger ~= nil and challenger ~= 0 and engine.is_alive(challenger) then
      foe = challenger
    end
  end
  if foe == nil then
    foe = engine.player()
  end
  if not foe or not engine.is_alive(foe) then return true end

  local detect = brain.detect or 10
  local d2 = engine.distance(me, foe)
  -- Occlusion cancels the chase: straight-line proximity through a wall is not
  -- a sighting. `Sight.radius` (blueprint data) bounds the scan.
  if d2 == nil or d2 > detect * detect or not engine.can_see(me, foe) then
    -- Out of sight (never seen, or the line went dark): take a seeded step so
    -- the raider can work around the terrain that broke the sight line instead
    -- of standing still for the rest of the fight.
    engine.wander(me)
    return true
  end

  if d2 <= ADJACENT2 then
    -- The design's 60% use gate, drawn from the raider's own named stream.
    if not blinded(foe) and engine.ability_ready(me, "Ability_DirtyTrick") then
      if engine.rng("raider_dirty_trick")(100) <= 60 then
        engine.use_ability(me, "Ability_DirtyTrick", foe)
        return true
      end
    end
    engine.attack(me, foe)
    return true
  end
  local path = engine.path(me, foe)
  if path and path[1] then
    engine.step(me, path[1].x, path[1].y)
  end
  return true
end)

-- No corpse policy in phase 1 (no loot either): a dead raider leaves the map
-- so its tile frees up for the rest of the queue.
engine.on("Death", engine.NORMAL, function(ev)
  if engine.get_part(ev.target, "RaiderBrain") then
    engine.despawn(ev.target)
  end
  return true
end)
