-- tessera-api: 1
-- The reference (expert) player policy: hold the line, use the Knight kit.
--
-- Transcribed from the class prototype's knight_act: with no adjacent enemy,
-- charge the nearest foe when it is within the charge range and the charge is
-- ready (never from a `chokepoint` cell), otherwise wait -- the Knight never
-- advances on its own; only the raiders approach. With an adjacent enemy:
-- Stand Fast below 60% HP, Raise Shield with two or more adjacent, Shield Bash
-- the lowest-HP adjacent, Point Thrust, then the ordinary attack.
engine.on("ActorTurnStart", engine.NORMAL, function(ev)
  local me = ev.actor
  if me ~= engine.player() then return true end
  if not engine.is_alive(me) then return true end

  -- Lowest-HP adjacent live enemy; ties resolve by entity id (the candidate
  -- scan is id-ordered and the comparison is strict).
  local best = nil
  local best_hp = nil
  local adjacent = 0
  local nearest = nil
  local nearest_d = nil
  for _, e in ipairs(engine.entities()) do
    if e ~= me then
      local d2 = engine.distance(me, e)
      local hp = engine.hp(e)
      if d2 ~= nil and hp ~= nil and hp > 0 and engine.is_alive(e) then
        if d2 <= 2 then
          adjacent = adjacent + 1
          if best == nil or hp < best_hp then
            best = e
            best_hp = hp
          end
        end
        if nearest == nil or d2 < nearest_d then
          nearest = e
          nearest_d = d2
        end
      end
    end
  end

  if best == nil then
    -- No adjacent foe: charge a nearby target when possible, then wait.
    if nearest ~= nil and nearest_d <= 49 and engine.ability_ready(me, "Ability_Charge") then
      local pos = engine.position(me)
      if pos ~= nil and not engine.cell_tag(pos.x, pos.y, "chokepoint") then
        engine.use_ability(me, "Ability_Charge", nearest)
      end
    end
    return true
  end

  local health = engine.get_part(me, "Health")
  local derived = engine.get_part(me, "Derived")
  local hp = health and health.hp or 0
  local max_hp = derived and derived.max_hp or 1
  if hp * 100 < max_hp * 60 and engine.ability_ready(me, "Ability_StandFast") then
    engine.use_ability(me, "Ability_StandFast", me)
    return true
  end

  if adjacent >= 2 and engine.ability_ready(me, "Ability_RaiseShield") then
    engine.use_ability(me, "Ability_RaiseShield", me)
    return true
  end

  if engine.ability_ready(me, "Ability_ShieldBash") then
    engine.use_ability(me, "Ability_ShieldBash", best)
    return true
  end

  if engine.ability_ready(me, "Ability_PointThrust") then
    engine.use_ability(me, "Ability_PointThrust", best)
    return true
  end

  engine.attack(me, best)
  return true
end)
