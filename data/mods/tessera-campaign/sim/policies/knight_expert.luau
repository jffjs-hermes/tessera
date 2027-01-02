-- tessera-api: 1
-- The reference (expert) player policy: hold the line, use the Knight kit.
--
-- Transcribed from the class prototype's knight_act: with no adjacent enemy,
-- charge the nearest foe when it is within the charge range and the charge is
-- ready (never from a `chokepoint` cell), otherwise wait -- the Knight never
-- advances on its own; only the raiders approach. With an adjacent enemy:
-- Stand Fast below 60% HP, Raise Shield with two or more adjacent, Shield Bash
-- the lowest-HP adjacent, Point Thrust, then the ordinary attack.
-- Charge legality probe: a straight 8-direction ray up to 7 cells ending
-- adjacent to the target, with every intermediate cell walkable and empty.
-- The policy only queues Charge when this holds, so a blocked or off-axis ray
-- never turns into a refused action loop.
local function charge_clear(me, e)
  local a = engine.position(me)
  local b = engine.position(e)
  if a == nil or b == nil then return false end
  local dx = b.x - a.x
  local dy = b.y - a.y
  local cheb = math.max(math.abs(dx), math.abs(dy))
  if cheb <= 0 or cheb > 7 then return false end
  if not (dx == 0 or dy == 0 or math.abs(dx) == math.abs(dy)) then return false end
  local sx = (dx > 0 and 1) or (dx < 0 and -1) or 0
  local sy = (dy > 0 and 1) or (dy < 0 and -1) or 0
  local x = a.x + sx
  local y = a.y + sy
  while x ~= b.x or y ~= b.y do
    if not engine.is_walkable(x, y) or engine.is_occupied(x, y) then
      return false
    end
    x = x + sx
    y = y + sy
  end
  return true
end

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
    if nearest ~= nil and nearest_d <= 49 and engine.ability_ready(me, "Ability_Charge")
      and charge_clear(me, nearest)
    then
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
