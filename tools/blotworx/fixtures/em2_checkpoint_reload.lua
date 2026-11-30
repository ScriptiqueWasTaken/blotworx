-- Run with --run-script in YensidsLab.HouseStart and advance past the intro.
-- The temporary mutations apply to the live runtime, after the shipped save.
local stock_setup = Tut_LevelSetup
local stock_reload = OnCheckpointLoaded

function OnCheckpointLoaded(callback, mickeyMarker, oswaldMarker)
    assert(callback == "YSL_CheckpointReload", "wrong reload callback")
    assert(mickeyMarker == "V1ReloadTrigLoc" and oswaldMarker == mickeyMarker, "wrong reload markers")
    assert(GetGlobal("YSL_SetupLevel") == 1, "reloaded world lost its setup guard")
    assert(GetGlobal("YSL_FoundBrush") == 0, "post-checkpoint global leaked through reload")
    assert(HasCollectible("Film_Intro"), "reloaded world lost the opening collectible")
    assert(GetMusicEvent() == "Play_mx_Yensid_Tutorial", "saved music replay event was not restored")
    stock_reload(callback, mickeyMarker, oswaldMarker)
    SetGlobal("YSL_SetupLevel", 2)
end

function Tut_LevelSetup(target)
    local fresh = GetGlobal("YSL_SetupLevel") == 0
    stock_setup(target)
    if not fresh then return end
    wait(0.50)
    SetGlobal("YSL_FoundBrush", 1)
    SetCurrencyMax("ETicket", 123)
    SetMusicEvent("")
    LoadCheckpoint(GetPlayer())
end
