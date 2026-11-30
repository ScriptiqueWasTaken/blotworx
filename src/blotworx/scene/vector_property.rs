//! Native SetPropertyVector callback REL266d18..267048.
//! Typed reflected storage; transform setters still require their live hooks.
use super::*;
impl World {
    /// REL 265e54 reads the first matching descriptor and pushes one vector4.
    pub(super) fn get_vector_property_lua(&self, lua: &mlua::Lua, args: mlua::MultiValue) -> mlua::Result<mlua::MultiValue> {
        if !(2..=3).contains(&args.len()) {
            return Err(mlua::Error::external("GetPropertyVector requires entity, property and optional index"));
        }
        let Some(owner) = self.scripts.resolve_native_entity_argument(lua, args[0].clone())?
            .filter(|owner| !self.removed_entities.contains(owner)) else { return Ok(mlua::MultiValue::new()); };
        let Some(name) = lua.coerce_string(args[1].clone())? else { return Ok(mlua::MultiValue::new()); };
        let name = name.to_str()?;
        let name = name.split('\0').next().unwrap_or_default();
        let index = args.get(2).map(|v| super::super::score_state::integer_argument(lua, v.clone())).transpose()?.unwrap_or(0);
        let field = self.entities[owner].components.iter().flat_map(|c| &c.properties).find(|field| field.name == name);
        match field {
            Some(field) => super::super::lua_vector::property_value(lua, &field.class_name, &field.value, index),
            None => Ok(mlua::MultiValue::new()),
        }
    }

    pub(super) fn set_vector_property_lua(&mut self,lua:&mlua::Lua,mut args:mlua::MultiValue)->mlua::Result<mlua::MultiValue> {
        use mlua::Value;
        if args.len()!=3 && args.len()!=4 {
            return Err(mlua::Error::external("SetPropertyVector requires entity, property, vector and optional index"));
        }
        let index=if args.len()==4 {<i32 as mlua::FromLua>::from_lua(args.pop_back().unwrap(),lua)?} else {0};
        let Value::UserData(value)=args.pop_back().unwrap() else {return Err(mlua::Error::external("SetPropertyVector requires vector4 userdata"))};
        let lanes=value.borrow::<super::super::lua_vector::Vector4>()?.0;
        let property=lua.coerce_string(args.pop_back().unwrap())?.ok_or_else(||mlua::Error::external("Vector property name must be a string"))?;
        let name=property.to_str()?.split('\0').next().unwrap_or("").to_owned();
        let Some(owner)=self.scripts.resolve_native_entity_argument(lua,args.pop_back().unwrap())?.filter(|i|!self.removed_entities.contains(i)) else {return Ok(mlua::MultiValue::new())};
        let mut found=self.entities[owner].components.iter().enumerate().find_map(|(c,component)|component.properties.iter().position(|p|p.name==name).map(|p|(c,p)));
        // The native class descriptor exists even when its value is omitted
        // from a cooked instance. A setter does not require a serialized default.
        if found.is_none() {
            let class=match name.as_str(){"UsableEffectOffset"=>Some("UsableComponent"),"Spawn Offset"=>Some("TemplateSpawnerComponent"),_=>None};
            if let Some(c)=class.and_then(|class|self.entities[owner].components.iter().position(|c|c.class_name==class)) {
                if index!=0 {return Ok(mlua::MultiValue::new())}
                if !lanes[..3].iter().all(|v|v.is_finite()) {
                    return Err(mlua::Error::external("Nonfinite reflected vector storage is not supported"));
                }
                self.entities[owner].components[c].properties.push(epic_mickey_lib_rs::scene_file::Property::new("Point3".into(),name.clone(),false,false,false,serde_json::json!({"x":0.,"y":0.,"z":0.})));
                found=Some((c,self.entities[owner].components[c].properties.len()-1));
            }
        }
        let Some((c,p))=found else {return Ok(mlua::MultiValue::new())};
        let component=&self.entities[owner].components[c];
        if component.class_name=="JPSTransformationComponent" {
            if !lanes[..3].iter().all(|v|v.is_finite()) {
                return Err(mlua::Error::external("Nonfinite reflected vector storage is not supported"));
            }
            if matches!(name.as_str(), "Position" | "Translation" | "World Position") {
                let pos = [lanes[0], lanes[1], lanes[2]];
                let rot = self.entities[owner].runtime_rotation;
                if self.relocate_entity(owner, pos, rot).is_err() {
                    let ent = &mut self.entities[owner];
                    ent.transform[12] = pos[0];
                    ent.transform[13] = pos[1];
                    ent.transform[14] = pos[2];
                    for d in ent.draws.clone() {
                        if let Some(draw) = self.draws.get_mut(d) {
                            draw.trans_mat = ent.transform;
                        }
                    }
                }
            }
            let next = serde_json::json!({"x": lanes[0], "y": lanes[1], "z": lanes[2]});
            let property = &mut self.entities[owner].components[c].properties[p];
            if index == 0 {
                property.value = next;
            }
            return Ok(mlua::MultiValue::new());
        }
        let property=&component.properties[p];
        let Some(keys) = super::super::lua_vector::property_keys(&property.class_name) else { return Ok(mlua::MultiValue::new()); };
        if !lanes[..keys.len()].iter().all(|v|v.is_finite()) {return Err(mlua::Error::external("Nonfinite reflected vector storage is not supported"))}
        let next=serde_json::Value::Object(keys.iter().zip(lanes).map(|(&k,v)|(k.into(),serde_json::json!(v))).collect());
        let property=&mut self.entities[owner].components[c].properties[p];
        if let Some(array)=property.value.as_array_mut() {
            if let Some(slot)=array.get_mut(index as u32 as usize) {*slot=next;}
        } else if index==0 {property.value=next;}
        Ok(mlua::MultiValue::new())
    }
}
