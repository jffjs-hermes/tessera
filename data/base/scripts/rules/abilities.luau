-- tessera-api: 1
-- rules/abilities.luau — the per-rank effective ability cache.
--
-- Registered once by the engine beside rules/stats.luau. At every declared
-- dirtying point (spawn/grant, a scripted Skills write, a content reload) the
-- engine clears the entity's `AbilityEffective` cache and dispatches
-- `RecomputeAbilities`. This handler computes each granted ability's
-- effective numbers from the authored declaration plus its per-rank steps:
--
--   delta   = per_rank[key] * (current rank - granting rank)
--   charges = max + delta("charges")                 (charge-pool abilities)
--   recharge= recharge + recharge * delta("recharge_pct") // 100
--   cooldown= cooldown + cooldown * delta("recharge_pct") // 100
--   damage  = lo/hi + delta("damage")
--   mult    = mult + delta("mult")
--   acc     = acc_bonus + delta("acc_bonus")
--   ward    = delta("ward")
--
-- Integer-only: the only division is Luau floor division `//`. The handler
-- writes the cache through the whitelisted `set_part` path; the native
-- resolver reads it afterwards and never calls back into a script. Abilities
-- with no `parts.Scaling` are left without a cache entry, so the native
-- path uses the authored declaration unchanged.
engine.on("RecomputeAbilities", engine.NORMAL, function(ev)
  local id = ev.target
  local owned = engine.get_part(id, "Abilities")
  if owned == nil or owned.list == nil then return end
  local ranks = engine.get_part(id, "Skills") or {}
  local pools = engine.get_part(id, "AbilityResources") or {}

  local out = {}
  for _, ability in ipairs(owned.list) do
    local decl = engine.ability(ability)
    if decl ~= nil and next(decl.per_rank) ~= nil then
      -- The granting rank is stamped on the runtime pool at grant time.
      local granted = pools[ability .. ".granted_rank"] or 1
      local current = granted
      for _, g in ipairs(decl.grants) do
        local r = ranks[g.skill] or 0
        if r >= g.rank and r > current then current = r end
      end
      local steps = current - granted
      if steps < 0 then steps = 0 end

      local function delta(key)
        return (decl.per_rank[key] or 0) * steps
      end

      local max = decl.max
      local recharge = decl.recharge
      local cooldown = decl.cooldown
      if max > 0 then
        max = max + delta("charges")
        if max < 0 then max = 0 end
        recharge = recharge + (recharge * delta("recharge_pct")) // 100
        if recharge < 0 then recharge = 0 end
      else
        cooldown = cooldown + (cooldown * delta("recharge_pct")) // 100
        if cooldown < 0 then cooldown = 0 end
      end

      local lo = decl.lo
      local hi = decl.hi
      if decl.has_damage then
        lo = lo + delta("damage")
        hi = hi + delta("damage")
      end
      local mult = decl.mult + delta("mult")
      if mult == 0 then mult = 100 end

      out[ability .. ".max"] = max
      out[ability .. ".recharge"] = recharge
      out[ability .. ".cooldown"] = cooldown
      out[ability .. ".lo"] = lo
      out[ability .. ".hi"] = hi
      out[ability .. ".mult"] = mult
      out[ability .. ".acc_bonus"] = decl.acc_bonus + delta("acc_bonus")
      out[ability .. ".ward"] = delta("ward")
    end
  end

  if next(out) ~= nil then
    engine.set_part(id, "AbilityEffective", out)
  end
end)
