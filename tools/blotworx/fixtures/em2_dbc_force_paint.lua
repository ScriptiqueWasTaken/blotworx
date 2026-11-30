-- Verify that the live PC force calls publish their work at the simulation boundary.
Wait(0.2)
local rug = "dbc_intersection_01a_art.DBC_courtyard_01a_hallwayRug_toon_05a 02"
local hall = "dbc_hallway_01a_art.DBC_courtyard_01a_hallwayRug_toon_01a 02"
local function check(target, expectedPrevious, expectedCurrent)
    local previous, current = Jigsaw_GetPercentagePainted(target)
    assert(math.abs(previous - expectedPrevious) < 0.0000001)
    assert(math.abs(current - expectedCurrent) < 0.0000001)
end

check(rug, 0, 3 / 5)
ForcePainted(rug, GetPlayer())
Wait(0.1)
check(rug, 3 / 5, 1)
ForceSketched(rug)
Wait(0.1)
check(rug, 1, 0)
ForceSketched(rug)
ForceSketched("BWX_missing_paint_target")
Wait(0.1)
check(rug, 1, 0)
ForceSketched(hall)
Wait(0.1)
check(hall, 13 / 17, 0)
Print("BWX verified all-piece force paint and thinner, previous snapshots and idempotence")
