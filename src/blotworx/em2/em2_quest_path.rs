//! PC QuestManager critical-path leaves (b56cd0/b56d40, b57820/b57930) plus
//! retail Quest_CheckStatus, Quest_SetStatus, UseQuestItems, ActivateGremlinHint,
//! and SetMapMarkerVisible runtime state.
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Default, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct State {
    pub selection: Option<[String; 2]>,
    pub statuses: BTreeMap<(String, String), i32>,
    pub visible_markers: BTreeMap<String, bool>,
    pub gremlin_hints: BTreeSet<String>,
}

impl State {
    pub fn call(&mut self, lua: &mlua::Lua, name: &str, args: mlua::MultiValue) -> mlua::Result<mlua::MultiValue> {
        use mlua::{FromLua, Value};
        let str_clean = |v: Value| -> mlua::Result<String> {
            Ok(lua
                .coerce_string(v)?
                .and_then(|s| s.to_str().ok().map(|s| s.split('\0').next().unwrap_or("").to_owned()))
                .unwrap_or_default())
        };
        match name {
            "Quest_SetCriticalPath" => {
                // Native pops from the top: final argument is stage, preceding is quest.
                let mut args = args.into_vec();
                let stage = String::from_lua(args.pop().unwrap_or(Value::Nil), lua)?;
                let quest = String::from_lua(args.pop().unwrap_or(Value::Nil), lua)?;
                self.selection = Some([
                    quest.split('\0').next().unwrap_or_default().into(),
                    stage.split('\0').next().unwrap_or_default().into(),
                ]);
                Ok(mlua::MultiValue::new())
            }
            "Quest_GetCriticalPath" => {
                let values = self.selection.as_ref().ok_or_else(|| {
                    mlua::Error::external("PC quest critical-path constructor/save restoration is not implemented")
                })?;
                Ok(mlua::MultiValue::from_vec(vec![
                    Value::String(lua.create_string(&values[0])?),
                    Value::String(lua.create_string(&values[1])?),
                ]))
            }
            "Quest_SetStatus" => {
                // PC Quest_SetStatus(quest, stage, status)
                let quest = str_clean(args.front().cloned().unwrap_or(Value::Nil))?;
                let stage = str_clean(args.get(1).cloned().unwrap_or(Value::Nil))?;
                let status = args
                    .get(2)
                    .cloned()
                    .and_then(|v| lua.coerce_integer(v).ok().flatten())
                    .unwrap_or(1) as i32;
                if !quest.is_empty() {
                    self.statuses.insert((quest, stage), status);
                }
                Ok(mlua::MultiValue::new())
            }
            "Quest_CheckStatus" => {
                // PC Quest_CheckStatus(quest, stage, expected_status) -> bool
                let quest = str_clean(args.front().cloned().unwrap_or(Value::Nil))?;
                let stage = str_clean(args.get(1).cloned().unwrap_or(Value::Nil))?;
                let expected = args
                    .get(2)
                    .cloned()
                    .and_then(|v| lua.coerce_integer(v).ok().flatten())
                    .unwrap_or(0) as i32;
                let current = self.statuses.get(&(quest, stage)).copied().unwrap_or(0);
                Ok(mlua::MultiValue::from_vec(vec![Value::Boolean(current == expected)]))
            }
            "SetMapMarkerVisible" => {
                let marker = str_clean(args.front().cloned().unwrap_or(Value::Nil))?;
                let visible = args
                    .get(1)
                    .cloned()
                    .map(|v| super::em2_hud::pc_boolean(lua, v))
                    .transpose()?
                    .unwrap_or(true);
                if !marker.is_empty() {
                    self.visible_markers.insert(marker, visible);
                }
                Ok(mlua::MultiValue::new())
            }
            "ActivateGremlinHint" => {
                let hint = str_clean(args.front().cloned().unwrap_or(Value::Nil))?;
                if !hint.is_empty() {
                    self.gremlin_hints.insert(hint);
                }
                Ok(mlua::MultiValue::new())
            }
            _ => Ok(mlua::MultiValue::new()),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use mlua::FromLua;
    #[test]
    fn setter_uses_last_two_arguments_and_getter_preserves_case_and_order() -> mlua::Result<()> {
        let lua=mlua::Lua::new();
        let mut state=State::default();
        assert!(state.call(&lua,"Quest_GetCriticalPath",mlua::MultiValue::new()).is_err());
        for (quest,stage) in [("Critical_Yensid","Critical_Yensid_6"),("", "Unregistered"),("CaseSensitive", "Stage\0ignored")] {
            let args=mlua::MultiValue::from_vec(vec![mlua::Value::Integer(99),mlua::Value::String(lua.create_string(quest)?),mlua::Value::String(lua.create_string(stage)?)]);
            assert!(state.call(&lua,"Quest_SetCriticalPath",args)?.is_empty());
            let result=state.call(&lua,"Quest_GetCriticalPath",mlua::MultiValue::new())?;
            assert_eq!(result.len(),2);
            assert_eq!(String::from_lua(result[0].clone(),&lua)?,quest);
            assert_eq!(String::from_lua(result[1].clone(),&lua)?,stage.split('\0').next().unwrap());
        }
        Ok(())
    }
}
