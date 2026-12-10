-- tessera-api: 1
-- rules/progression.luau — the level-up grant schedule.
--
-- The native experience commit raises the level and fires one LevelUp per
-- crossing. This handler owns the grant amounts: it reads the
-- Tuning_Progression pacing table and the character's live Attributes, then
-- writes the updated Progression counters back through the whitelisted
-- set_part path (the native side validates every field is a non-negative
-- integer, so a broken script cannot corrupt the part).
--
-- Integer-only: the study accumulator is fixed-point tenths and the only
-- division is the accumulator drain below. Nothing here rolls a die.
engine.on("LevelUp", engine.LATE, function(ev)
  local T = engine.tuning("Tuning_Progression")
  local prog = engine.get_part(ev.target, "Progression")
  local attrs = engine.get_part(ev.target, "Attributes")
  if prog == nil or attrs == nil then return end

  local level = ev.new_level
  local gained = T.points_per_level_early
  if level >= T.late_level_start then gained = T.points_per_level_late end

  local skill_points = (prog.skill_points or 0) + gained
  local attr_points = (prog.attr_points or 0) + T.attr_points_per_level
  if T.attr_bonus_every > 0 and level % T.attr_bonus_every == 0 then
    attr_points = attr_points + 1
  end

  local study = prog.study_tenths or 0
  local intellect = attrs.intellect or 0
  if intellect > T.study_stat_floor then
    study = study + (intellect - T.study_stat_floor) * T.study_tenths_per_point
  end
  while study >= 10 do
    skill_points = skill_points + 1
    study = study - 10
  end

  engine.set_part(ev.target, "Progression", {
    xp = prog.xp or 0,
    skill_points = skill_points,
    attr_points = attr_points,
    study_tenths = study,
  })
end)
