-- Replay the normal TV interaction with --run-script and capture after the cutscene.
local stream_zone = YSL_StreamZone
local event = "Play_sfx_YSL_brushroom_rumble"

local function verify_bank_admission()
    for attempt = 1, 40 do
        wait(0.15)
        if AudioPostEventOn(GetPlayer(), event) > 0 then return end
    end
    error("Brush Room bank was never available after the authored state change")
end

function YSL_StreamZone(target, zone)
    if zone == "maproom" then
        assert(AudioPostEventOn(GetPlayer(), event) == 0, "Brush Room event was mounted in HouseStart")
    end
    stream_zone(target, zone)
    if zone == "maproom" then FireThread(verify_bank_admission) end
end
