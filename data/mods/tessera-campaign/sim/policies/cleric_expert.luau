-- tessera-api: 1
-- The reference (expert) Cleric policy: hold the line, heal, ward, smite.
--
-- The prototype's cleric bot, exercised across the whole combat kit:
--   1. Below ~60% HP, heal: Mend while it has a charge, Renewal (the
--      regeneration window) while Mend is recharging.
--   2. Approach prep: Renewal and Consecrated Weapon go up as the pack closes
--      (their windows outlast the approach), and Warding Light is timed to
--      land when the raiders are near, so the absorb pool is live on arrival
--      instead of expiring while the pack is still crossing the room.
--   3. In melee: Blinding Flash the lowest-HP adjacent foe when the burst is
--      ready, then Smite the lowest-HP foe inside the smite line's reach; ties
--      resolve by entity id because the candidate scan is id-ordered and the
--      comparison is strict.
--   4. Otherwise attack an adjacent foe, and with nothing adjacent, wait or
--      close to engagement: the Cleric steps toward the nearest foe.
--
-- Blessing is deliberately never cast: the measured balance bands are the
-- ability set without it.
-- The smite line is a straight ray: only a foe sharing the row or the column
-- with a clear, empty path between can be struck. Aiming off-line would be a
-- refused cast, so the policy checks the ray before spending the cast.
local function line_clear(me, e)
  local a = engine.position(me)
  local b = engine.position(e)
  if a == nil or b == nil then return false end
  local dx = 0
  local dy = 0
  if a.x == b.x then
    dy = (b.y > a.y) and 1 or -1
  elseif a.y == b.y then
    dx = (b.x > a.x) and 1 or -1
  else
    return false
  end
  local x = a.x + dx
  local y = a.y + dy
  while x ~= b.x or y ~= b.y do
    if not engine.is_walkable(x, y) or engine.is_occupied(x, y) then
      return false
    end
    x = x + dx
    y = y + dy
  end
  return true
end

local function free(x, y)
  return engine.is_walkable(x, y) and not engine.is_occupied(x, y)
end

-- One greedy step toward the foe: the longer axis first, then the shorter. The
-- Cleric closes to engagement instead of waiting, which is the cleric bot's
-- behavior (a support caster that has to reach its smite range).
local function step_toward(me, e)
  local a = engine.position(me)
  local b = engine.position(e)
  if a == nil or b == nil then return false end
  local dx = 0
  local dy = 0
  if b.x > a.x then
    dx = 1
  elseif b.x < a.x then
    dx = -1
  end
  if b.y > a.y then
    dy = 1
  elseif b.y < a.y then
    dy = -1
  end
  local options = {}
  if math.abs(b.x - a.x) >= math.abs(b.y - a.y) then
    options = { { dx, 0 }, { 0, dy } }
  else
    options = { { 0, dy }, { dx, 0 } }
  end
  for _, cell in ipairs(options) do
    local nx = a.x + cell[1]
    local ny = a.y + cell[2]
    if (cell[1] ~= 0 or cell[2] ~= 0) and free(nx, ny) then
      engine.step(me, nx, ny)
      return true
    end
  end
  return false
end

engine.on("ActorTurnStart", engine.NORMAL, function(ev)
  local me = ev.actor
  if me ~= engine.player() then return true end
  if not engine.is_alive(me) then return true end

  -- Candidate scan: adjacent count, lowest-HP adjacent foe, lowest-HP foe
  -- within the smite line's reach (5 cells -> 25 squared), nearest foe.
  local best = nil
  local best_hp = nil
  local adjacent = 0
  local in_range = nil
  local in_range_hp = nil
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
        if d2 <= 25 and (in_range == nil or hp < in_range_hp) and line_clear(me, e) then
          in_range = e
          in_range_hp = hp
        end
        if nearest == nil or d2 < nearest_d then
          nearest = e
          nearest_d = d2
        end
      end
    end
  end

  local health = engine.get_part(me, "Health")
  local derived = engine.get_part(me, "Derived")
  local statuses = engine.get_part(me, "StatusEffects")
  local hp = health and health.hp or 0
  local max_hp = derived and derived.max_hp or 1
  local ward = statuses and statuses["Status_Warded.value"] or 0

  -- 1. Heal below ~60%: the mend charge first, the regeneration window second.
  if hp * 100 < max_hp * 60 then
    if engine.ability_ready(me, "Ability_Mend") then
      engine.use_ability(me, "Ability_Mend", me)
      return true
    end
    if engine.ability_ready(me, "Ability_Renewal") then
      engine.use_ability(me, "Ability_Renewal", me)
      return true
    end
  end

  -- 2. Approach prep, timed so each window is live when the pack arrives.
  -- Renewal opens first (longest window), Consecrated Weapon next, and the
  -- ward is cast last at six cells (800 GT) so it cannot expire in transit.
  if nearest_d ~= nil and nearest_d <= 64 and engine.ability_ready(me, "Ability_Renewal") then
    engine.use_ability(me, "Ability_Renewal", me)
    return true
  end
  if nearest_d ~= nil and nearest_d <= 49
    and engine.ability_ready(me, "Ability_ConsecratedWeapon")
  then
    engine.use_ability(me, "Ability_ConsecratedWeapon", me)
    return true
  end
  if adjacent == 0 and nearest_d ~= nil and nearest_d <= 36 and ward == 0
    and engine.ability_ready(me, "Ability_WardingLight")
  then
    engine.use_ability(me, "Ability_WardingLight", me)
    return true
  end

  -- 3. Blinding Flash the clustered adjacent pack when the burst is ready.
  if adjacent >= 1 and best ~= nil and engine.ability_ready(me, "Ability_BlindingFlash") then
    engine.use_ability(me, "Ability_BlindingFlash", best)
    return true
  end

  -- 4. Smite the lowest-HP foe in range.
  if in_range ~= nil and engine.ability_ready(me, "Ability_Smite") then
    engine.use_ability(me, "Ability_Smite", in_range)
    return true
  end

  -- 5. Adjacent: the mace blow.
  if best ~= nil then
    engine.attack(me, best)
    return true
  end

  -- 6. Nothing adjacent and nothing to smite: close to engagement.
  if nearest ~= nil and nearest_d ~= nil and nearest_d > 2 then
    step_toward(me, nearest)
  end
  return true
end)
