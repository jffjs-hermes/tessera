-- tessera-api: 1
-- rules/stats.luau — the five S1 derived stats (s1-stats §4.2), verbatim
-- from Specs/Combat Formulas.md and calibrated against BOTH prototypes
-- (Specs/prototype_formula_sim.py and Specs/prototype_class_sim.py: the
-- shared hp_formula, K["acc_per_agi"]=2, clamp(100+2*(A-10),50,140), and the
-- post-status max(sp,20) floor).
--
-- Integer-only: the ONLY division operator is Luau floor division `//`
-- (floor also for negatives), exactly as the formula doc specifies. No
-- floats anywhere.
--
-- Registered once per engine as the RecomputeDerived handler (the engine
-- looks up the well-known script path rules/stats.luau at sim install; the
-- first pack providing it wins, M5 semantics). The handler is called after
-- every declared dirtying event; it computes the five FORMULA BASES from the
-- settled snapshot (Attributes/Level/Bonuses + Tuning_Combat) and writes
-- them via engine.set_part — the native recompute seam then applies live
-- status modifiers, the invariant clamps and the Health.hp clamp before
-- control returns to the scheduler (§4.5, §5.2). The script never touches
-- Health and never reads the cache. Tuning is read per invocation (the
-- table is built when blueprints load, after this script's top level), so a
-- tuning reload flows into the next recompute without re-registration.

-- Attribute modifier, floor for negatives (the formula doc's shared
-- convention; consumed by damage resolution in S2, defined here verbatim).
local function mod(x)
  return (x - 10) // 2
end

engine.on("RecomputeDerived", engine.NORMAL, function(ev)
  local T = engine.tuning("Tuning_Combat")

  local function max_hp(toughness, level)
    return T.hp_base + T.hp_per_toughness * toughness
         + (level - 1) * (T.hp_level_base + toughness // T.hp_toughness_divisor)
  end

  local function accuracy(level, agility, bonuses)
    return T.level_bonus * level
         + T.acc_per_agility * (agility - 10)
         + (bonuses.accuracy or 0)
  end

  local function dodge(level, agility, bonuses)
    return T.level_bonus * level
         + T.acc_per_agility * (agility - 10)
         + (bonuses.dodge or 0)
  end

  local function ac(bonuses)
    return bonuses.ac or 0
  end

  local function defense(dodge_v, ac_v)
    return dodge_v + math.min(ac_v * T.ac_factor, T.ac_cap)
  end

  local function speed_base(agility)
    local raw = 100 + T.speed_slope * (agility - 10)
    if raw < T.speed_min then return T.speed_min end
    if raw > T.speed_max then return T.speed_max end
    return raw
  end

  -- Gear terms (items and equipment): every contribution is read from the
  -- equipped item blueprints through engine.item; nothing is written into
  -- `Bonuses`, so an equipped item is never double-counted. `worn` is the
  -- armor load (armor slots + off-hand, the design's Items and Gear rule);
  -- the overload penalty is applied to the speed base before modifiers.
  local ARMOR_SLOTS = { "head", "body", "arms", "legs" }

  local function gear_totals(equipment, might)
    local totals = { ac = 0, accuracy = 0, worn = 0, over = 0, block = 0, resist = {} }
    if equipment == nil then return totals end
    local function add(id)
      if id == nil or id == "" then return end
      local item = engine.item(id)
      if item == nil then return end
      totals.ac = totals.ac + (item.ac or 0)
      totals.accuracy = totals.accuracy + (item.accuracy_bonus or 0)
      totals.worn = totals.worn + (item.weight or 0)
      totals.block = totals.block + (item.block or 0)
      local profile = item.resist or {}
      for t, v in pairs(profile) do
        totals.resist[t] = (totals.resist[t] or 0) + v
      end
    end
    for _, slot in ipairs(ARMOR_SLOTS) do
      add(equipment[slot])
    end
    add(equipment.off_hand)
    totals.over = math.max(0, totals.worn - T.armor_threshold_per_might * might)
    return totals
  end

  local function speed_with_load(base, gear, mult)
    local penalty = T.armor_speed_per_weight * gear.over
    if penalty <= 0 then return base end
    penalty = penalty * mult // 100
    if penalty <= 0 then return base end
    return base * (100 - penalty) // 100
  end

  local attrs = engine.get_part(ev.target, "Attributes")
  if attrs == nil then
    -- A legacy entity without Attributes recomputes nothing; the native
    -- seam keeps the absent cache (detectable) and legacy energy speed.
    return
  end

  -- Healing power: the Will factor as an integer percent,
  -- `100 + heal_will_pct * (Will - 10)`. Heal formulas scale by this
  -- percent (floor division); the native finalize step floors it at zero.
  local healing = 100 + T.heal_will_pct * (attrs.will - 10)
  if healing < 0 then healing = 0 end
  local level = engine.get_part(ev.target, "Level")
  local bonuses = engine.get_part(ev.target, "Bonuses") or {}
  local skills = engine.get_part(ev.target, "Skills") or {}

  -- Skill passives. Swordsmanship (Blade rank I) adds +3 accuracy; the damage
  -- half of the passive stays on the authored Bonuses flat, which is the only
  -- damage slot the native attack chain reads. Shield Training's block slot is
  -- calibrated to +0 on the reference build, so no term is added here.
  local skill_accuracy = 0
  if (skills.Skill_Blade or 0) >= 1 then skill_accuracy = 3 end

  local lvl = level.level
  local agi = attrs.agility
  local tou = attrs.toughness
  -- Bulwark passives. Armor Training (I) scales the armor-load penalty to 80%,
  -- Heavy Plating (II) to 60% and adds +1 AC, Juggernaut (V) removes it. The
  -- rank multipliers are the design table's integer forms.
  local bulwark = skills.Skill_Bulwark or 0
  local armor_mult = 100
  if bulwark >= 5 then
    armor_mult = 0
  elseif bulwark >= 2 then
    armor_mult = 60
  elseif bulwark >= 1 then
    armor_mult = 80
  end
  local armor_ac = 0
  if bulwark >= 2 then armor_ac = 1 end
  local gear = gear_totals(engine.get_part(ev.target, "Equipment"), attrs.might)
  local d = dodge(lvl, agi, bonuses)
  local ac_v = ac(bonuses) + gear.ac + armor_ac

  engine.set_part(ev.target, "Derived", {
    max_hp = max_hp(tou, lvl),
    accuracy = accuracy(lvl, agi, bonuses) + gear.accuracy + skill_accuracy,
    dodge = d,
    ac = ac_v,
    defense = defense(d, ac_v),
    speed = speed_with_load(speed_base(agi), gear, armor_mult),
    healing = healing,
  })

  -- The combat cache: block chance plus per-type resistance and threshold.
  -- Written in the same handler as `Derived` so one recompute fills both
  -- caches. The values are the INNATE sources (the authored Bonuses part):
  -- equipment contributions are the gear layer's terms and are added there,
  -- never written back into Bonuses, so nothing is counted twice.
  --
  -- Block: the equipped shield's block base plus +1 per Might above 10 (the
  -- design table's `15 + (Might - 10)`); a negative total floors at 0.
  local block = (bonuses.block or 0) + gear.block + (attrs.might - 10)
  -- Hold the Door (Bulwark IV): +10 block while standing on a `chokepoint`
  -- cell (the native cell-tag query; the value is the design placeholder).
  if bulwark >= 4 then
    local pos = engine.position(ev.target)
    if pos ~= nil and engine.cell_tag(pos.x, pos.y, "chokepoint") then
      block = block + 10
    end
  end
  if block < 0 then block = 0 end

  local combat = { block = block }
  local res = bonuses.resist or {}
  local thr = bonuses.threshold or {}
  -- Damage Threshold (Bulwark III): +2 flat reduction per physical type.
  -- Tempered Steel (Bulwark IV): +25 fire/cold/lightning resistance when any
  -- armor is worn (the explicit source the material-resist rule requires).
  local ELEMENTAL = { fire = true, cold = true, lightning = true }
  local tempered = bulwark >= 4 and gear.worn > 0
  -- Iterated in the native vocabulary's declaration order so the written
  -- field set is deterministic. Armor-sourced resistance is the material
  -- profile of the equipped pieces; the physical total is clamped to the
  -- armor cap, and every value to the shared resistance range.
  local PHYSICAL = { slash = true, pierce = true, blunt = true }
  local TYPES = { "slash", "pierce", "blunt", "fire", "cold",
                  "lightning", "poison", "holy", "shadow" }
  for _, t in ipairs(TYPES) do
    local r = (res[t] or 0) + (gear.resist[t] or 0)
    if tempered and ELEMENTAL[t] then r = r + 25 end
    if r ~= 0 then
      if PHYSICAL[t] and r > T.armor_resist_cap then r = T.armor_resist_cap end
      if r < T.res_floor then r = T.res_floor end
      if r > T.res_ceiling then r = T.res_ceiling end
      combat["resist_" .. t] = r
    end
    local v = thr[t]
    if bulwark >= 3 and PHYSICAL[t] then
      v = (v or 0) + 2
    end
    if v ~= nil and v ~= 0 then combat["threshold_" .. t] = v end
  end

  engine.set_part(ev.target, "Combat", combat)
end)
