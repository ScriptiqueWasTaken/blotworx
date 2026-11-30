//! PC ForceSpawn (Steam 0x9b3280). The authored template is immutable. Each
//! spawn gets its own entity identity and is published through the scene world.
use anyhow::{Context, Result, ensure};
use epic_mickey_lib_rs::scene_file::{Component, Entity, ID, SceneFile, SceneFileVersion};
use epic_mickey_lib_rs::packfile::VirtualFile;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

type ScopedId = (usize, u32);

pub(super) struct Prototypes(HashMap<ScopedId, Entity>);
impl Prototypes {
    pub(super) fn decode(scenes: &[SceneFile], references: Vec<HashSet<u32>>) -> Result<Self> {
        let mut prototypes = HashMap::new();
        let referenced = references.into_iter().flatten().collect::<HashSet<_>>();
        if referenced.is_empty() { return Ok(Self(prototypes)); }
        for (index, scene) in scenes.iter().enumerate() {
            let layers = super::actor_io::component_index(&scene.objects);
            for source in scene.objects.iter().filter(|entity| referenced.contains(&entity.link_id.to_u32())) {
                let mut clone = source.clone();
                clone.components = crate::render_support::scene::get_effective_components(source, &scene.objects);
                super::actor_io::inherit_connections(&mut clone.components, &layers)?;
                prototypes.insert((index, source.link_id.to_u32()), clone);
            }
        }
        Ok(Self(prototypes))
    }
    pub(super) fn get(&self, scene: usize, id: u32) -> Option<&Entity> {
        self.0.get(&(scene, id)).or_else(|| {
            let mut matches = self.0.iter().filter(|((_, key), _)| *key == id);
            let (_, entity) = matches.next()?;
            if matches.next().is_none() { Some(entity) } else { None }
        })
    }
    pub(super) fn append(&mut self, source: Self, base: usize) {
        self.0.extend(source.0.into_iter().map(|((scene, id), entity)| ((base + scene, id), entity)));
    }
    pub(super) fn retire(&mut self, scenes: &HashSet<usize>) {
        self.0.retain(|(scene, _), _| !scenes.contains(scene));
    }
}

pub(super) struct Pending {
    pub scene: usize,
    pub name: String,
    pub spawner: usize,
    pub owner: usize,
    pub definition: Entity,
    pub snap_to_ground: bool,
}
impl Pending {
    pub(super) fn scene_file(&self) -> SceneFile {
        SceneFile::new(vec![self.definition.clone()], vec![self.definition.link_id], Vec::new(), ID::new(0), SceneFileVersion::Version2)
    }
}

pub(super) struct State {
    pub prototypes: Prototypes,
    pub next_identity: u32,
    pub pending: std::collections::VecDeque<Pending>,
    pub published: u64,
    pub failed: u64,
    pub last_failure: Option<String>,
    pub population: HashMap<usize, Vec<(usize, usize)>>,
}
impl State {
    pub(super) fn new(prototypes: Prototypes) -> Self {
        Self { prototypes, next_identity: 0x40000000, pending: Default::default(), published: 0,
            failed: 0, last_failure: None, population: HashMap::new() }
    }
}

pub(super) fn clone_object(source: &Entity, identity: &mut u32) -> Result<Entity> {
    ensure!(!source.components.iter().any(|component| component.class_name == "JPSPrefabComponent"),
        "Spawned compound prefab {} requires remapping its members", source.name);
    let mut cloned = source.clone();
    let mut allocate = || -> Result<ID> {
        *identity = identity.checked_add(1).context("Spawn GUIDs exhausted")?;
        Ok(ID::new(u128::from(*identity)))
    };
    let source_id = source.link_id.to_u32();
    let new_id = allocate()?;
    cloned.name = format!("{}_{}", source.name, new_id.to_u32());
    cloned.link_id = new_id;
    cloned.master_link_id = ID::new(0);
    for component in &mut cloned.components {
        component.master_link_id = ID::new(0);
        component.link_id = allocate()?;
        for field in &mut component.properties {
            if field.class_name == "Entity Pointer" || field.name == "TargetGUID" {
                let remap = |value: &mut serde_json::Value| {
                    if value.as_u64() == Some(u64::from(source_id)) { *value = new_id.to_u32().into(); }
                };
                if let Some(values) = field.value.as_array_mut() {
                    values.iter_mut().for_each(remap);
                } else {
                    remap(&mut field.value);
                }
            }
        }
    }
    Ok(cloned)
}

pub(super) fn place(definition: &mut Entity, position: [f32; 3], rotation: [f32; 9]) {
    use crate::render_support::scene::{get_entity_transform, set_entity_transform};
    let mut pose = get_entity_transform(definition, std::slice::from_ref(definition));
    pose.translation = position;
    pose.rotation = std::array::from_fn(|row| std::array::from_fn(|col| rotation[row * 3 + col]));
    set_entity_transform(definition, pose);
}

pub(super) fn offset(component: &Component) -> Result<[f32; 3]> {
    let Some(field) = component.properties.iter().find(|property| property.name == "Spawn Offset") else {
        return Ok([0.; 3]);
    };
    let scalar = |axis: &str| -> Result<f32> {
        let value = field.value[axis].as_f64().context("Invalid authored spawn offset")? as f32;
        ensure!(value.is_finite(), "Nonfinite spawn offset");
        Ok(value)
    };
    Ok([scalar("x")?, scalar("y")?, scalar("z")?])
}

/// Read just the mounted asset dependency set of the new branch. Do not keep a
/// second copy of every inflated scene pack alive for factories.
pub(super) fn load_resources(scene: &SceneFile, store: &mut super::resource_store::Store) -> Result<Vec<VirtualFile>> {
    let key = |path: &str| path.replace('\\', "/").to_ascii_lowercase();
    let mut requested = BTreeSet::new();
    let mut projects = BTreeSet::new();
    let mut particle_models = HashSet::new();
    for entity in &scene.objects {
        let particle = entity.components.iter().any(|component| component.class_name == "ParticleSystemControllerComponent");
        for component in &entity.components {
            for field in &component.properties {
                if !field.asset && !matches!(field.name.as_str(), "NIF File Path" | "KFM File Path" | "KFMFilePath" | "NIFFilePath" | "Behavior File Path" | "RB Hull File Path" | "Lua File Path" | "Sequences") {
                    continue;
                }
                let values = field.value.as_array().map(Vec::as_slice).unwrap_or_else(|| std::slice::from_ref(&field.value));
                for value in values.iter().filter_map(serde_json::Value::as_str) {
                    let path = key(value.split('\0').next().unwrap_or_default());
                    let Some((_, ext)) = path.rsplit_once('.') else { continue; };
                    if !matches!(ext, "nif" | "nif_wii" | "kfm" | "kf" | "hkx" | "lua" | "bsq") { continue; }
                    if field.name == "Behavior File Path" { projects.insert(value.to_owned()); }
                    if particle && matches!(ext, "nif" | "nif_wii") { particle_models.insert(path.clone()); }
                    requested.insert(path);
                }
            }
        }
    }
    let mut files = BTreeMap::new();
    for project in projects {
        for file in store.behavior_assets(&project)? { files.entry(key(&file.path)).or_insert(file); }
    }
    for path in requested {
        if files.contains_key(&path) { continue; }
        let resource = store.read(&path).with_context(|| format!("Spawn asset {path}"))?;
        if path.ends_with(".kfm") {
            let manager = epic_mickey_lib_rs::kfm_file::KfmFile::load_bytes(&resource.data).map_err(anyhow::Error::msg)?;
            for sequence in manager.sequences {
                let path = super::nif_sequence::kf_asset_path(&resource.path, &sequence.filename)?;
                let path = key(&path);
                if files.contains_key(&path) { continue; }
                let animation = store.read(&path).or_else(|error| {
                    if let Some(stem) = path.strip_suffix(".kf_pcr") { store.read(&format!("{stem}.kf")) }
                    else { Err(error) }
                })?;
                files.insert(key(&animation.path), animation);
            }
        }
        if path.ends_with(".nif") || path.ends_with(".nif_wii") {
            for texture in store.model_textures(&resource.data)? { files.entry(key(&texture.path)).or_insert(texture); }
            if particle_models.contains(&path) {
                // The renderer can still admit a model with an unsupported
                // emitter material. Its scene-emitter loader records the error.
                if let Ok(dependencies) = store.particle_files(&resource.data) {
                    for asset in dependencies { files.entry(key(&asset.path)).or_insert(asset); }
                }
            }
        }
        files.insert(key(&resource.path), resource);
    }
    Ok(files.into_values().collect())
}
