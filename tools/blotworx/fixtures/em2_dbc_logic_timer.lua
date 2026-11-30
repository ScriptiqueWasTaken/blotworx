-- Boot DarkBeautyCastle_V1.Stream_1 with the PC gameplay controller active.
Wait(0.2)
local timer = GetEntity("Timer_AmbientEarthquake")
assert(IsValidHandle(timer))
assert(not IsValidHandle("BWX_missing_timer"))

local disabled = GetPropertyBool(timer, "TimerDisabled")
local randomized = GetPropertyBool(timer, "UseRandomInterval")
local interval = GetPropertyFloat(timer, "TimerInterval")
TimerDisable(timer)
SetPropertyBool(timer, "UseRandomInterval", false)
TimerSetInterval(timer, 1.25)
assert(GetPropertyFloat(timer, "TimerInterval") == 1.25)
TimerReset(timer)
assert(TimerIntervalLeft(timer) == 1.25)
Wait(0.2)
assert(TimerIntervalLeft(timer) == 1.25)

TimerEnable(timer)
Wait(0.2)
local remaining = TimerIntervalLeft(timer)
assert(remaining > 0.9 and remaining < 1.25)

TimerSetInterval(timer, interval)
SetPropertyBool(timer, "UseRandomInterval", randomized)
TimerReset(timer)
if disabled then TimerDisable(timer) end
print("BWX DBC authored timer reset, freeze and resume verified")
