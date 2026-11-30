-- Start at YensidsLab.BrushRoom with a fresh diagnostics save.
local function check_brush_pickup()
    local name = 'ysl_yensidslab_brushroom.Ability_AllTheBasics 01'
    local pickup = assert(GetEntity(name))
    wait(1.5)
    TeleportToEntity(GetPlayer(), pickup, false)
    wait(5)
    assert(GetGlobal('YSL_FoundBrush') == 1, 'Authored BrushGrab callback did not run')
    local quest, stage = Quest_GetCriticalPath()
    assert(quest == 'Critical_Yensid' and stage == 'Critical_Yensid_3', 'Brush pickup did not reach the paint tutorial')
    assert(not GetEntity(name), 'Collected brush remained registered')
    Print('BWX_EM2_BRUSH_PICKUP_PASS')
end
FireThread(check_brush_pickup)
