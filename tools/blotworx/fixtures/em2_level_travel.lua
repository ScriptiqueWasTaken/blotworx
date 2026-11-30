-- Run with --run-script and start at YensidsLab.MapRoom.
-- Exercise the shipped LoadLevel helper and verify progress before destination startup IO.
local level = LevelManager_GetCurrentState()
if level == "yensidslab.maproom" then
    SetGlobal("YSL_SetupLevel", 2)
    GiveCollectibleNoPopup("Film_Intro")
    Quest_SetCriticalPath("Critical_Yensid", "Critical_Yensid_1")
    UnlockAbility(GetPlayer(), "Use")
    LoadLevel(GetPlayer(), "DarkBeautyCastle_V1.Stream_1")
elseif level == "darkbeautycastle_v1.stream_1" then
    assert(GetGlobal("YSL_SetupLevel") == 2, "Lab progress changed during level load")
    assert(HasCollectible("Film_Intro"), "Opening film ownership did not survive level load")
    local quest, stage = Quest_GetCriticalPath()
    assert(quest == "Critical_Yensid" and stage == "Critical_Yensid_1", "Quest progress did not survive level load")
    print("BWX cross-level progress verified")
end
