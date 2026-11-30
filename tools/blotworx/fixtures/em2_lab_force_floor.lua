-- Yen Sid's Lab HouseStart, with no movement input. The replay compares Mickey's
-- resting height to the control run to verify the collision change.
Wait(0.35)
local bedroom = "ysl_tutorial_01a_mickeyhouse_artv1.YSL_tutorial_01d_mickeysBedroom_toon 01"
local previous, current = Jigsaw_GetPercentagePainted(bedroom)
assert(previous == 0 and current > 0)
ForceSketched(bedroom, GetPlayer())
Wait(0.1)
local old, new = Jigsaw_GetPercentagePainted(bedroom)
assert(old == current and new == 0)
Print("BWX thinned the authored bedroom floor")
