use super::{lock, pc_event, Stage, Value};
use crate::blotworx::{map_info::PauseMap, resource_store::Store};
use anyhow::{Context, Result};
use ruffle_render::bitmap::{Bitmap, BitmapFormat, PixelRegion};
use std::{collections::BTreeMap, path::Path};

#[derive(Default)]
pub(in crate::blotworx) struct State {
    pub map: PauseMap,
    open: bool,
    zoomed: bool,
    revision: u64,
}

impl State {
    pub fn call(&mut self, name: &str, args: &[Value]) -> Option<Value> {
        // PC PauseMenuMapState fdbd00/fdbd20 and fdc700.
        match (name, args) {
            ("SetPauseMenuSubState", [Value::String(page)]) => {
                self.open = page == "Map";
                self.zoomed = false;
                self.revision = self.revision.wrapping_add(1);
                Some(Value::Undefined)
            }
            ("GetMapExists", []) => Some((!self.map.inside_2d).into()),
            ("GetMapCanZoom", []) => Some(self.map.sub.is_some().into()),
            ("SetMapZoomed", [Value::Bool(zoomed)]) => {
                self.zoomed = *zoomed && self.map.sub.is_some();
                Some(self.zoomed.into())
            }
            _ => None,
        }
    }

    fn selection(&self) -> Option<(u64, Option<&str>)> {
        (self.open && !self.map.inside_2d).then(|| {
            let art = if self.zoomed { &self.map.sub } else { &self.map.full };
            (self.revision, art.as_deref())
        })
    }
}

#[derive(Default)]
pub(super) struct Art {
    published: Option<(u64, Option<String>)>,
    failed: Option<(u64, Option<String>)>,
    textures: BTreeMap<Option<String>, Vec<u8>>,
    sources: [Option<String>; 2],
}

impl Art {
    pub fn sync(&mut self, stage: &Stage, root: &Path) -> Result<()> {
        let (selection, from) = {
            let observed = stage.host.0.lock().unwrap();
            let Some((revision, art)) = observed.pc_map.selection() else { return Ok(()) };
            let sources = [&observed.pc_map.map.full, &observed.pc_map.map.sub];
            ((revision, art.map(str::to_owned)), sources.map(Clone::clone))
        };
        if self.sources != from {
            self.textures.retain(|path, _| path.is_none() || from.iter().any(|source| source == path));
            self.sources = from;
        }
        if self.published.as_ref() == Some(&selection) || self.failed.as_ref() == Some(&selection) {
            return Ok(());
        }

        // Map.gfx's DefineExternalImage2 for MapTexture is character 25
        // at 512×512. Update the child movie's bitmap in its authored slot.
        const CHARACTER: u16 = 25;
        const SIZE: u32 = 512;
        let rgba = match self.textures.entry(selection.1.clone()) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let rgba = match entry.key().as_deref() {
                    Some(path) => match Store::new(root, &[]).and_then(|mut store| super::extras_images::read_texture(&mut store, path, SIZE)) {
                        Ok(rgba) => rgba,
                        Err(error) => {
                            self.failed = Some(selection);
                            return Err(error).with_context(|| format!("Load the active pause map {path}"));
                        }
                    },
                    None => vec![0; (SIZE * SIZE * 4) as usize],
                };
                entry.insert(rgba)
            }
        };
        let mut player = lock(&stage.handle)?;
        let bitmap = Bitmap::new(SIZE, SIZE, BitmapFormat::Rgba, rgba.as_slice());
        let updated = player.update_child_bitmap("Map.gfx", CHARACTER, bitmap, PixelRegion::for_whole_size(SIZE, SIZE))
            .map_err(|error| anyhow::anyhow!("Update MapTexture: {error}"))?;
        if updated && pc_event(&mut player, "SetMapMarkers", Value::List(Vec::new())) {
            self.published = Some(selection);
        }
        Ok(())
    }
}
