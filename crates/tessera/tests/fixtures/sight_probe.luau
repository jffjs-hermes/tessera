-- tessera-api: 1
-- Headless probe: report the player's derived visible set once per player turn.
--
-- A test harness loads this beside the shipped policy scripts so a headless
-- reader (the native `Sim::visible_cells` set a renderer consumes) and the
-- script-facing read (`engine.visible_cells`, served through the host world
-- view) can be compared for the same map, position and radius.

engine.on("ActorTurnStart", engine.NORMAL, function(ev)
  if ev.actor ~= engine.player() then return true end
  local cells = engine.visible_cells(ev.actor)
  if not cells then
    engine.log("sight-probe none")
    return true
  end
  local rows = {}
  for i = 1, #cells do
    rows[i] = ("%d:%d"):format(cells[i].x, cells[i].y)
  end
  engine.log(("sight-probe %d %s"):format(#cells, table.concat(rows, " ")))
  return true
end)
