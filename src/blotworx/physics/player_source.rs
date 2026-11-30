//! Source-based player admission, independent of archive byte order/game title.
use crate::render_support::scene;
use anyhow::{ensure, Context, Result};
use epic_mickey_lib_rs::scene_file::{Entity, SceneFile};
/// PC PlayerManager::SpawnEntity (977e10..977eb1). Control types zero
/// and three both use the human Oswald archetype; Wii U's table differs.
pub fn pc_archetype(player:u32,control:i32)->Option<&'static str> {
    match (player,control) {
        (0,0..=3)=>Some("Player"),
        (1,0|3)=>Some("PlayerTwo"),
        (1,1)=>Some("AI_Oswald_2"),
        (1,2)=>Some("AI_Oswald_2D"),
        _=>None,
    }
}

/// PC gameplay creates its player slots from the dynamic palette. Keep the
/// placed copies' records available for inheritance, without admitting them
/// as additional controllers, colliders or renderable actors.
pub(super) fn unplace_pc_player_copies(source: &mut SceneFile) -> Vec<(u32, String)> {
    use std::collections::HashSet;

    let placed: HashSet<_> = source.scene.iter().copied().collect();
    let mut removed = Vec::new();
    let mut unplaced = HashSet::new();
    for entity in source.objects.iter().filter(|entity| placed.contains(&entity.link_id)) {
        let player_component = entity.components.iter().any(|component| matches!(
            component.class_name.as_str(),
            "MickeyPlayerControllerComponent" | "OswaldPlayerControllerComponent" | "AIBuddyBrainComponent"
        ));
        if !player_component { continue; }
        let chain = scene::resolve_master_chain(entity, &source.objects);
        if chain.iter().skip(1).any(|master| ["Player", "PlayerTwo", "AI_Oswald_2", "AI_Oswald_2D"]
            .iter().any(|archetype| master.name.eq_ignore_ascii_case(archetype))) {
            unplaced.insert(entity.link_id);
            removed.push((entity.link_id.to_u32(), entity.name.clone()));
        }
    }
    source.scene.retain(|id| !unplaced.contains(id));
    removed
}

pub struct Source {
    pub scene: SceneFile,
    pub player: usize,
    pub marker: String,
    pub player_index: u32,
}
pub fn prepare(
    scenes: &[SceneFile],
    palette: &SceneFile,
    prototype: &str,
    player_index: u32,
) -> Result<Source> {
    let mut starts = Vec::new();
    for source in scenes {
        for entity in &source.objects {
            if !source.scene.contains(&entity.link_id) {
                continue;
            }
            let components = scene::get_effective_components(entity, &source.objects);
            for component in components
                .iter()
                .filter(|c| c.class_name == "PlayerStartComponent")
            {
                let index = component
                    .properties
                    .iter()
                    .find(|p| p.name == "PlayerIndex")
                    .map(|p| p.value.as_u64().context("Invalid PlayerIndex"))
                    .transpose()?
                    .unwrap_or(0);
                if index != u64::from(player_index) {
                    continue;
                }
                starts.push((
                    entity.name.clone(),
                    marker_transform(entity, source, &components)?,
                ));
            }
        }
    }
    // Retail EM2 levels (e.g. OST_Center) can carry multiple placed PlayerStartComponents
    // for alternate entrances/visits, while streamed-entry levels (e.g. FTL_Gulch,
    // DarkBeautyCastle_V1, LMR_MadDoctorAttic) may rely on PositionMarker or script
    // relocation after map arrival. Prefer the first active PlayerStartComponent for
    // player_index, then fall back to any PlayerStartComponent or PositionMarker.
    let (marker, transform) = if let Some(first) = starts.into_iter().next() {
        first
    } else {
        let mut fallback = None;
        for source in scenes {
            for entity in &source.objects {
                if !source.scene.contains(&entity.link_id) {
                    continue;
                }
                let components = scene::get_effective_components(entity, &source.objects);
                let is_start = components.iter().any(|c| {
                    c.class_name == "PlayerStartComponent"
                        || entity.name.to_ascii_lowercase().contains("playerstart")
                        || entity.name.to_ascii_lowercase().contains("positionmarker")
                });
                if is_start {
                    if let Ok(tf) = marker_transform(entity, source, &components) {
                        fallback = Some((entity.name.clone(), tf));
                        break;
                    }
                }
            }
            if fallback.is_some() {
                break;
            }
        }
        fallback.unwrap_or_else(|| {
            (
                format!("DefaultStart_{player_index}"),
                scene::Transform3D {
                    translation: [0., 2., 0.],
                    rotation: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
                    scale: [1., 1., 1.],
                },
            )
        })
    };
    prepare_at(palette, prototype, player_index, marker, transform)
}

fn marker_transform(entity: &Entity, source: &SceneFile,
    components: &[epic_mickey_lib_rs::scene_file::Component]) -> Result<scene::Transform3D> {
    let transform = components.iter().find(|c| c.class_name == "JPSTransformationComponent")
        .context("Player start has no transform")?;
    for property in &transform.properties {
        match property.name.as_str() {
            "Parent Entity" => ensure!(property.value.as_u64().unwrap_or(0) == 0,
                "Parented player-start transform requires world composition"),
            "Parent Entity Name" => ensure!(property.value.as_str().unwrap_or("").is_empty(),
                "Named-parent player start requires world composition"),
            _ => {}
        }
    }
    Ok(scene::get_entity_transform(entity, &source.objects))
}

pub(super) fn named_pc_start(scenes: &[SceneFile], alias: &str) -> Result<scene::Transform3D> {
    let mut found = None;
    for source in scenes {
        for entity in source.objects.iter().filter(|entity| source.scene.contains(&entity.link_id)) {
            // Check authored instance aliases here. Templates can share the
            // same names as their instances and cannot own a start position.
            let matches = entity.name.eq_ignore_ascii_case(alias) || entity.components.iter()
                .filter(|component| component.class_name == "InputOutputComponent")
                .flat_map(|component| &component.properties)
                .filter(|property| property.name == "EntityGroups")
                .filter_map(|property| property.value.as_array())
                .flatten().filter_map(|value| value.as_str())
                .any(|group| group.eq_ignore_ascii_case(alias));
            if !matches { continue; }
            ensure!(found.is_none(), "Multiple placed start markers match {alias}");
            let components = scene::get_effective_components(entity, &source.objects);
            let mut transform = marker_transform(entity, source, &components)?;
            // PC PlayerManager::SetPlayerSpawnTransform overwrites marker scale.
            transform.scale = [0.1; 3];
            found = Some(transform);
        }
    }
    found.with_context(|| format!("Authored start marker {alias} is absent from the active scenes"))
}

pub(super) fn prepare_at(
    palette: &SceneFile,
    prototype: &str,
    player_index: u32,
    marker: String,
    transform: scene::Transform3D,
) -> Result<Source> {
    ensure!(
        transform
            .translation
            .iter()
            .chain(transform.rotation.iter().flatten())
            .chain(transform.scale.iter())
            .all(|v| v.is_finite()),
        "Non-finite player-start transform"
    );
    ensure!(
        transform.scale[0] == transform.scale[1] && transform.scale[0] == transform.scale[2],
        "Player-start scale is nonuniform"
    );
    let candidates = palette
        .objects
        .iter()
        .enumerate()
        .filter(|(_, e)| e.name.eq_ignore_ascii_case(prototype))
        .collect::<Vec<_>>();
    ensure!(
        candidates.len() == 1,
        "Missing or ambiguous dynamic player archetype {prototype}"
    );
    let mut instance = crate::scene_authoring::instantiate(&palette.objects, candidates[0].0)?;
    scene::set_entity_transform(&mut instance, transform);
    let mut source = SceneFile::new(
        palette.objects.clone(),
        vec![instance.link_id],
        palette.em2_extra_strings.clone(),
        palette.unique_id,
        palette.version.clone(),
    );
    let player = source.objects.len();
    source.objects.push(instance);
    Ok(Source {
        scene: source,
        player,
        marker,
        player_index,
    })
}
impl Source {
    pub fn entity(&self) -> &Entity {
        &self.scene.objects[self.player]
    }
    /// Admit the original character shape, independently of model/animation data.
    pub fn collision_hull(
        &self,
        files: &[epic_mickey_lib_rs::packfile::VirtualFile],
    ) -> Result<(
        String,
        super::character_hull::ConvexHull,
        super::native_gsk::ConvexSupport,
    )> {
        let components = scene::get_effective_components(self.entity(), &self.scene.objects);
        let component = components
            .iter()
            .find(|c| c.class_name == "PhysicsRigidBodyCharacterComponent")
            .context("Player has no character physics component")?;
        let path = component
            .properties
            .iter()
            .find(|p| p.name == "RB Hull File Path")
            .and_then(|p| p.value.as_str())
            .filter(|p| !p.is_empty())
            .context("Player has no authored collision resource")?;
        let key = |path: &str| {
            path.replace('\\', "/")
                .trim_start_matches('/')
                .to_ascii_lowercase()
        };
        let wanted = key(path);
        let mut candidates = files.iter().filter(|f| {
            let candidate = key(&f.path);
            candidate == wanted || candidate == format!("{wanted}_wii")
        });
        let resource = candidates
            .next()
            .with_context(|| format!("Missing player hull {path}"))?;
        ensure!(candidates.next().is_none(), "Ambiguous player hull {path}");
        let file = epic_mickey_lib_rs::hkx_file::HkxFile::load_bytes(&resource.data)
            .map_err(anyhow::Error::msg)?;
        let (hull, support) = super::character_hull::load_with_support(&file)
            .with_context(|| format!("Player collision resource {}", resource.path))?;
        Ok((resource.path.clone(), hull, support))
    }
    pub fn summary(&self) -> serde_json::Value {
        let transform = scene::get_entity_transform(self.entity(), &self.scene.objects);
        let components = scene::get_effective_components(self.entity(), &self.scene.objects);
        let pending = components
            .iter()
            .find(|c| c.class_name == "ChildComponent")
            .and_then(|c| c.properties.iter().find(|p| p.name == "Child Templates"))
            .map(|p| p.value.clone());
        serde_json::json!({"entity":self.entity().name,"marker":self.marker,"player_index":self.player_index,
            "position":transform.translation,"rotation":transform.rotation,"scale":transform.scale,
            "components":components.iter().map(|c|c.class_name.as_str()).collect::<Vec<_>>(),
            "child_templates_pending":pending,"world_lifecycle_initialized":false})
    }
}
