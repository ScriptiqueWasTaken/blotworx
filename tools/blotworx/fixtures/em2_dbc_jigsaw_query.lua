-- DarkBeautyCastle_V1.Stream_1. Read the actual rugs loaded by the shared collision parser.
Wait(0.2)
local function check(owner, expected)
    local previous, current = Jigsaw_GetPercentagePainted(owner)
    assert(previous == 0)
    assert(math.abs(current - expected) < 0.0000001)
end

check("dbc_hallway_01a_art.DBC_courtyard_01a_hallwayRug_toon_02a 01", 8 / 11)
check("dbc_hallway_01a_art.DBC_courtyard_01a_hallwayRug_toon_01a 02", 13 / 17)
check("dbc_intersection_01a_art.DBC_courtyard_01a_hallwayRug_toon_05a 02", 3 / 5)
check("BWX_missing_jigsaw", 0)
check(GetPlayer(), 0)
Print("BWX verified native jigsaw query order and three live castle rugs")
