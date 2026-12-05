//! Particle controllers serialized directly into a scene, rather than spawned
//! through FXComponent. Shares the authored particle decoder with named FX.
use super::{assets::World, brush_particles::Hose, resource_store::Store};
use anyhow::{Context, Result};
use std::collections::BTreeMap;

fn is_player_drip(components: &[epic_mickey_lib_rs::scene_file::Component]) -> bool {
    components.iter().filter(|c| c.class_name == "InputOutputComponent")
        .flat_map(|c| &c.properties).any(|p| p.name == "EntityGroups"
            && p.value.as_array().is_some_and(|groups| groups.iter().any(|g|
                g.as_str().is_some_and(|name| name.eq_ignore_ascii_case("MK_drippy_effects")))))
}

pub(super) fn player_drip(components: &[epic_mickey_lib_rs::scene_file::Component]) -> bool {
    is_player_drip(components)
}

pub struct Instance {
    pub particles: Hose,
    pub enabled: bool,
}

/// PC scene integration, backed by the same authored NIF emitter as EM1.
/// Keep one decoded template per model and a separate clock per placement.
pub(super) struct PcEmitters {
    shaders: super::d3d9_shader::Catalog,
    materials: super::d3d9_draw::Materials,
    warnings: BTreeMap<String, Vec<String>>,
    live: BTreeMap<usize, Instance>,
    errors: BTreeMap<usize, String>,
    requested: BTreeMap<usize, bool>,
    /// Attachment overrides (the brush hose aimed at its target while firing).
    aims: BTreeMap<usize, [f32; 16]>,
}
impl PcEmitters {
    pub(super) fn set_aim(&mut self, owner: usize, aim: Option<[f32; 16]>) {
        match aim { Some(m) => { self.aims.insert(owner, m); } None => { self.aims.remove(&owner); } }
    }
    pub(super) fn new(shaders: super::d3d9_shader::Catalog) -> Self {
        Self { shaders, materials: BTreeMap::new(), warnings: BTreeMap::new(),
            live: BTreeMap::new(), errors: BTreeMap::new(), requested: BTreeMap::new(), aims: BTreeMap::new() }
    }

    pub(super) fn drain_materials(&mut self) -> super::d3d9_draw::Materials {
        std::mem::take(&mut self.materials)
    }

    pub(super) fn admit(&mut self, base: usize, entities: &[super::assets::RuntimeEntity],
        files: &[epic_mickey_lib_rs::packfile::VirtualFile],
    ) {
        let path_key = |path: &str| path.replace('\\', "/").to_ascii_lowercase();
        let files_by_path = files.iter().map(|file| (path_key(&file.path), file)).collect::<std::collections::HashMap<_, _>>();
        let mut templates = BTreeMap::new();
        let mut resources = None;
        for (index, entity) in entities.iter().enumerate() {
            let Some(controller) = entity.components.iter().find(|c| c.class_name == "ParticleSystemControllerComponent") else { continue; };
            let Some(path) = &entity.model_asset else { continue; };
            let path = path_key(path);
            let owner = base + index;
            let template = templates.entry(path.clone()).or_insert_with(|| -> Result<Option<Hose>> {
                let model = files_by_path.get(&path).context("Scene emitter model is absent")?;
                let Some(particles) = Hose::load_pc_scene_emitter(&model.data)? else { return Ok(None); };
                let mut warnings = particles.warnings().to_vec();
                if resources.is_none() { resources = Some(super::d3d9_material::Catalog::new(files)?); }
                for bindings in particles.native_material_bindings() {
                    let shader = bindings.shader.as_deref().context("Particle has no PC shader")?;
                    let prepared = super::em2::prepare_native_material(&mut self.shaders,
                        resources.as_mut().unwrap(), shader, bindings);
                    if let Err(error) = &prepared { warnings.push(error.clone()); }
                    self.materials.insert(std::sync::Arc::as_ptr(bindings) as usize,
                        (std::sync::Arc::downgrade(bindings), prepared));
                }
                if !warnings.is_empty() { self.warnings.insert(path.clone(), warnings); }
                Ok(Some(particles))
            });
            let particles = match template {
                Ok(Some(template)) => template.instantiate().and_then(|mut particles| {
                    apply_scene_colors(&entity.components, &mut particles)?;
                    Ok((particles, starts_enabled(controller)?))
                }),
                Ok(None) => continue,
                Err(error) => Err(anyhow::anyhow!("{path}: {error:#}")),
            };
            match particles {
                Ok((particles, enabled)) => {
                    let enabled = self.requested.remove(&owner).unwrap_or(enabled);
                    self.live.insert(owner, Instance { particles, enabled });
                }
                Err(error) => { self.errors.insert(owner, format!("{}: {error:#}", entity.name)); }
            }
        }
    }
    pub(super) fn set_color(&mut self, owner: usize, constant: bool, slot: i32, color: [f32; 4]) -> Result<()> {
        if let Some(instance) = self.live.get_mut(&owner) {
            if constant { instance.particles.set_subgraph_constant(None, slot, color)?; }
            else { instance.particles.set_subgraph_regular(None, slot, color)?; }
        }
        Ok(())
    }

    pub(super) fn set_enabled(&mut self, owner: usize, enabled: bool) {
        if let Some(instance) = self.live.get_mut(&owner) { instance.enabled = enabled; }
        else { self.requested.insert(owner, enabled); }
    }
    pub(super) fn retire(&mut self, owner: usize) {
        self.live.remove(&owner);
        self.errors.remove(&owner);
        self.requested.remove(&owner);
    }
    pub(super) fn advance(&mut self, delta: f32, entities: &[super::assets::RuntimeEntity], hidden: &std::collections::HashSet<usize>) {
        self.live.retain(|&owner, instance| {
            let attachment = self.aims.get(&owner).copied().unwrap_or(entities[owner].transform);
            let result = instance.particles.advance_attached(delta,
                instance.enabled && !hidden.contains(&owner), attachment);
            if let Err(error) = result {
                self.errors.insert(owner, format!("{}: {error:#}", entities[owner].name));
                return false;
            }
            true
        });
    }
    pub(super) fn append(&self, view: &[f32; 16], hidden: &std::collections::HashSet<usize>,
        draws: &mut Vec<crate::render_support::viewport3d::GpuDrawCommand>,
    ) -> Result<()> {
        let right = [view[0], view[4], view[8]];
        let up = [view[1], view[5], view[9]];
        for (&owner, instance) in &self.live {
            if !hidden.contains(&owner) { instance.particles.append(right, up, draws)?; }
        }
        Ok(())
    }
    pub(super) fn summary(&self) -> serde_json::Value {
        serde_json::json!({"placed_emitters":self.live.len(),"enabled_emitters":self.live.values().filter(|v|v.enabled).count(),
            "particles":self.live.values().map(|v|v.particles.particle_count()).sum::<usize>(),"errors":self.errors,"asset_warnings":self.warnings})
    }
}

fn apply_scene_colors(components: &[epic_mickey_lib_rs::scene_file::Component], particles: &mut Hose) -> Result<()> {
    let Some(effects) = components.iter().find(|c| c.class_name == "R3MTEffectsComponent") else { return Ok(()); };
    for slot in 0..4 {
        let key = format!("R3MTConstantColor_{slot}");
        if effects.properties.iter().any(|p| p.name == format!("{key}_Enable") && p.value.as_bool() == Some(true)) {
            let value = &effects.properties.iter().find(|p| p.name == key).context("Enabled particle color has no value")?.value;
            let mut color = [0.; 4];
            for (index, channel) in ["r", "g", "b", "a"].iter().enumerate() {
                color[index] = value.get(*channel).and_then(|v| v.as_f64()).context("Invalid particle component color")? as f32;
            }
            particles.set_subgraph_constant(None, slot, color)?;
        }
    }
    Ok(())
}

fn starts_enabled(component: &epic_mickey_lib_rs::scene_file::Component) -> Result<bool> {
    component.properties.iter().find(|property| property.name == "StartEmittersEnabled")
        .map(|property| property.value.as_bool().context("Invalid StartEmittersEnabled value"))
        .transpose().map(|value| value.unwrap_or(true))
}
pub struct DripRibbon {
    pub ribbon: super::brush_particles::Ribbon,
    pub enabled: bool,
    restart: [f32; 2],
    remaining: f32,
}
pub struct Runtime {
    pub drips: BTreeMap<usize, DripRibbon>,
    drip_models: BTreeMap<String, super::brush_particles::Ribbon>,
    resources: Store,
    prototypes: BTreeMap<String, Result<Option<Hose>, String>>,
    pub live: BTreeMap<usize, Instance>,
    seen: usize,
    pub errors: BTreeMap<usize, String>,
    empty: std::collections::BTreeSet<usize>,
    pub ribbon_only: std::collections::BTreeSet<usize>,
    ribbon_models: std::collections::BTreeSet<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires original EM1 files in BLOTWORX_TEST_DATA"]
    fn original_scene_steam_emits_and_script_stop_preserves_visibility() -> Result<()> {
        let root = std::env::var_os("BLOTWORX_TEST_DATA").context("Set BLOTWORX_TEST_DATA")?;
        let mut world = super::super::assets::load(
            std::path::Path::new(&root),
            "Levels/GV_ZoneA_Start.level",
            &egui::Context::default(),
        )?;
        anyhow::ensure!(!world.scripts.errors.iter().any(|error|error.contains("StopEmitters") || error.contains("StartEmitters")),
            "Authored startup emitter command failed: {:?}",world.scripts.errors);
        let startup_jet=world.scripts.resolve_name("gv_zonea_airlock.steam+marker_rotatable 01.SteamJet_Blast")
            .context("Original startup steam jet absent")?;
        anyhow::ensure!(world.level_streams.emitter_requests.get(&startup_jet)==Some(&false),
            "OnSpawned did not stop its original steam jet during initialization");
        world.admit_scene_particles();
        let jets = world
            .entities
            .iter()
            .enumerate()
            .filter(|(_, e)| e.name.contains(".SteamJet_Blast"))
            .map(|(i, _)| i)
            .collect::<Vec<_>>();
        assert!(!jets.is_empty());
        for entity in jets {
            anyhow::ensure!(
                world.scene_particles.live.contains_key(&entity),
                "Steam jet failed: {:?}",
                world.scene_particles.errors.get(&entity)
            );
        }
        let name = "gremlinvillage_zonea.Common_Steam_01 02";
        let entity = world
            .entities
            .iter()
            .position(|e| e.name == name)
            .context("Original steam absent")?;
        anyhow::ensure!(
            world.scene_particles.live.contains_key(&entity),
            "Steam did not load: {:?}",
            world.scene_particles.errors
        );
        world.run_callback_fixture(&format!("StartEmitters(GetEntity('{name}'))"))?;
        for _ in 0..60 {
            world.advance_scene_particles(super::super::STEP)?;
        }
        anyhow::ensure!(
            world.scene_particles.live[&entity]
                .particles
                .particle_count()
                > 0,
            "Original steam produced no particles"
        );
        let hidden = world.hidden_entities.contains(&entity);
        world.run_callback_fixture(&format!("StopEmitters(GetEntity('{name}'))"))?;
        assert!(!world.scene_particles.live[&entity].enabled);
        assert_eq!(
            world.hidden_entities.contains(&entity),
            hidden,
            "Stopping emission must not hide existing particles"
        );
        for _ in 0..300 {
            world.advance_scene_particles(super::super::STEP)?;
        }
        assert_eq!(
            world.scene_particles.live[&entity]
                .particles
                .particle_count(),
            0
        );
        world.run_callback_fixture(&format!("StartEmitters(GetEntity('{name}'))"))?;
        for _ in 0..60 {
            world.advance_scene_particles(super::super::STEP)?;
        }
        assert!(
            world.scene_particles.live[&entity]
                .particles
                .particle_count()
                > 0
        );
        println!("{}", world.scene_particles.summary());
        Ok(())
    }
}
impl Runtime {
    pub(super) fn admit_packs(&mut self,packs:&[String])->Result<()> {
        if self.resources.admit_packs(packs)?>0 {self.prototypes.retain(|_,prototype|prototype.is_ok());}
        Ok(())
    }
    pub fn new(root: &std::path::Path, packs: &[String]) -> Result<Self> {
        Ok(Self {
            drips: BTreeMap::new(),
            drip_models: BTreeMap::new(),
            resources: Store::new(root, packs)?,
            prototypes: BTreeMap::new(),
            live: BTreeMap::new(),
            seen: 0,
            errors: BTreeMap::new(),
            empty: Default::default(),
            ribbon_only: Default::default(),
            ribbon_models: Default::default(),
        })
    }
    pub fn set_enabled(&mut self, entity: usize, enabled: bool) -> Result<bool> {
        if let Some(error) = self.errors.get(&entity) {
            anyhow::bail!("Scene emitter: {error}");
        }
        if let Some(instance) = self.drips.get_mut(&entity) {
            instance.enabled = enabled;
            return Ok(true);
        }
        if let Some(instance) = self.live.get_mut(&entity) {
            instance.enabled = enabled;
            return Ok(true);
        }
        Ok(self.empty.contains(&entity))
    }
    pub fn summary(&self) -> serde_json::Value {
        serde_json::json!({"instances":self.live.iter().map(|(entity,v)|serde_json::json!({"entity":entity,"enabled":v.enabled,"particles":v.particles.particle_count(),"constant_colors":v.particles.color_summary()})).collect::<Vec<_>>(),
            "drips":self.drips.iter().map(|(entity,v)|serde_json::json!({"entity":entity,"enabled":v.enabled,"particles":v.ribbon.particle_count(),"render":v.ribbon.render_probe()})).collect::<Vec<_>>(),
            "errors":self.errors,"ribbon_only_entities":self.ribbon_only,"unique_models":self.prototypes.len(),"resources":self.resources.summary(),
            "native_particle_parity_validated":false})
    }
}
impl World {
    pub(super) fn admit_scene_particles(&mut self) {
        let runtime = &mut self.scene_particles;
        for (entity, source) in self.entities.iter().enumerate().skip(runtime.seen) {
            if self.named_fx.live.contains_key(&entity) {
                continue;
            }
            let controller = source
                .components
                .iter()
                .find(|c| c.class_name == "ParticleSystemControllerComponent");
            // Animated NIFs and collectible pickups (hearts, pins, E-tickets,
            // concept art, film reels) can own embedded NiPSParticleSystem glow
            // effects without a separate ParticleSystemControllerComponent.
            if controller.is_none()
                && !source.components.iter().any(|c| {
                    matches!(
                        c.class_name.as_str(),
                        "AnimationComponentGB" | "PlayerPickupComponent"
                    )
                })
            {
                continue;
            }
            let result = (|| -> Result<Option<Instance>> {
                let Some(model) = source.model_asset.as_ref() else {
                    return Ok(None);
                };
                if !runtime.prototypes.contains_key(model) {
                    let mut ribbon_only = false;
                    let loaded = (|| -> Result<Option<Hose>> {
                        let file = runtime.resources.read(model)?;
                        let nif = epic_mickey_lib_rs::nif_file::NifFile::load_bytes(&file.data)
                            .map_err(anyhow::Error::msg)?;
                        let has_hose = nif.block_types.iter().any(|kind| {
                            kind.contains("ParticleSystem") && kind != "RibbonParticleSystem"
                        });
                        ribbon_only = nif
                            .block_types
                            .iter()
                            .any(|kind| kind == "RibbonParticleSystem");
                        if !has_hose {
                            if ribbon_only && is_player_drip(&source.components) {
                                let dependencies = runtime.resources.particle_files(&file.data)?;
                                runtime.drip_models.insert(model.clone(), super::brush_particles::Ribbon::load_drip(&file.data, &dependencies)?);
                            }
                            return Ok(None);
                        }
                        let dependencies = runtime.resources.particle_files(&file.data)?;
                        Ok(Some(Hose::load_attached_scene_emitter(
                            &file.data,
                            &dependencies,
                        )?))
                    })()
                    .map_err(|e| format!("{e:#}"));
                    if ribbon_only {
                        runtime.ribbon_models.insert(model.clone());
                    }
                    runtime.prototypes.insert(model.clone(), loaded);
                }
                let prototype = runtime.prototypes[model]
                    .as_ref()
                    .map_err(|e| anyhow::anyhow!("{e}"))?;
                let Some(prototype) = prototype else {
                    if let Some(ribbon) = runtime.drip_models.get(model) {
                        let enabled = self.level_streams.emitter_requests.get(&entity).copied().unwrap_or(true);
                        let interval = |name: &str| controller.and_then(|c| c.properties.iter().find(|p|p.name==name))
                            .and_then(|p|p.value.as_f64()).unwrap_or(0.) as f32;
                        let restart = [interval("RestartTimeMin"), interval("RestartTimeMax")];
                        let remaining = restart[0] + (restart[1] - restart[0]) * self.game_random.draw() as f32 / 32767.;
                        runtime.drips.insert(entity, DripRibbon { ribbon: ribbon.clone(), enabled, restart, remaining });
                    }
                    return Ok(None);
                };
                let enabled = controller.map(starts_enabled).transpose()?.unwrap_or(true);
                let mut particles = prototype.instantiate()?;
                // Scene component registers override the NIF's defaults. In particular,
                // Mickey's nozzle supplies transparent constant color 1.
                apply_scene_colors(&source.components, &mut particles)?;
                let enabled = self.level_streams.emitter_requests.get(&entity).copied()
                    .unwrap_or(enabled || is_player_drip(&source.components));
                Ok(Some(Instance { particles, enabled }))
            })();
            match result {
                Ok(Some(instance)) => {
                    runtime.ribbon_only.remove(&entity);
                    runtime.live.insert(entity, instance);
                }
                Ok(None) => {
                    runtime.empty.insert(entity);
                    if self.entities[entity]
                        .model_asset
                        .as_ref()
                        .is_some_and(|model| runtime.ribbon_models.contains(model))
                    {
                        runtime.ribbon_only.insert(entity);
                    }
                }
                Err(error) => {
                    let message = format!("{}: {error:#}", source.name);
                    self.report
                        .diagnostics
                        .push(format!("Scene particle playback: {message}"));
                    runtime.errors.insert(entity, message);
                }
            }
        }
        runtime.seen = self.entities.len();
    }
    pub(super) fn advance_scene_particles(&mut self, dt: f32) -> Result<()> {
        self.admit_scene_particles();
        let active = self
            .scene_particles
            .live
            .keys()
            .copied()
            .filter(|&entity| self.entity_scene_active(entity))
            .collect::<std::collections::BTreeSet<_>>();
        for (&entity, instance) in &mut self.scene_particles.live {
            if self.removed_entities.contains(&entity) || !active.contains(&entity) {
                continue;
            }
            let animated = self.actor_playback.as_ref()
                .filter(|playback| playback.entity == entity)
                .map(|playback| (&playback.pose, &playback.world))
                .or_else(|| self.actors.get(&entity)
                    .and_then(|actor| actor.pose.as_ref().map(|pose| (pose, &actor.world))));
            if let Some((_, world)) = animated {
                instance.particles.publish_model_transforms(world)
                    .with_context(|| format!("Particle pose {}", self.entities[entity].name))?;
            }
            let samples = animated.map(|(pose, _)| &pose.emissions);
            instance
                .particles
                .advance_animated_attached(
                    dt,
                    instance.enabled && !self.hidden_entities.contains(&entity),
                    self.entities[entity].transform,
                    samples,
                )
                .with_context(|| format!("Scene particles {}", self.entities[entity].name))?;
        }
        let active_drips = self.scene_particles.drips.keys().copied()
            .filter(|&entity| self.entity_scene_active(entity)).collect::<std::collections::BTreeSet<_>>();
        for (&entity, drip) in &mut self.scene_particles.drips {
            if self.removed_entities.contains(&entity) || !active_drips.contains(&entity) { continue; }
            if let Some(animation) = self.model_animation.get(&entity) {
                drip.ribbon.update_emitter_pose(&animation.world)?;
            }
            if drip.enabled && !self.hidden_entities.contains(&entity) && drip.restart[1] > 0. {
                drip.remaining -= dt;
                if drip.remaining <= 0. {
                    drip.ribbon.restart();
                    drip.remaining = drip.restart[0] + (drip.restart[1] - drip.restart[0]) * self.game_random.draw() as f32 / 32767.;
                }
            }
            drip.ribbon.advance(dt, drip.enabled && !self.hidden_entities.contains(&entity), self.entities[entity].transform)
                .with_context(|| format!("Drip ribbon {}", self.entities[entity].name))?;
        }
        self.scene_particles.drips.retain(|entity, _| !self.removed_entities.contains(entity));
        self.scene_particles
            .live
            .retain(|entity, _| !self.removed_entities.contains(entity));
        Ok(())
    }
}
