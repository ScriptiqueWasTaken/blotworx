//! Scene Gamebryo actors and authored camera views share one playback owner.
//! IGC admission and camera-controller blends are separate owners.
use anyhow::{ensure,Context,Result};
use std::collections::{BTreeMap,HashSet};
use epic_mickey_lib_rs::{nif_file::{NifFile,NiTransform,Matrix3,Vector3},packfile::VirtualFile};
use super::{actor_runtime::Actor,nif_sequence::{ActorBindings,SequenceResources},scene_bounds::Hierarchy};

struct DrawBinding {draw:usize,mesh:u32,inverse:[f32;16],model_bind:[[f32;4];4],sources:Option<Vec<u32>>,vertices:std::sync::Arc<Vec<f32>>,indices:std::sync::Arc<Vec<u32>>,path:Option<Vec<u32>>}
struct Definition {
    graph: Hierarchy,
    resources: SequenceResources,
    bindings: ActorBindings,
    node: Option<u32>,
    model_path: String,
}
impl Definition {
    fn load(nif_path: &str, kfm_path: &str, files: &[VirtualFile]) -> Result<Self> {
        let model = files.iter().find(|file| file.path.replace('\\', "/").eq_ignore_ascii_case(nif_path))
            .with_context(|| format!("Missing Gamebryo model {nif_path}"))?;
        let nif = NifFile::load_bytes(&model.data).map_err(anyhow::Error::msg)?;
        let graph = Hierarchy::load_with_source(&nif, &model.data)?;
        ensure!(graph.cameras.len() <= 1, "Gamebryo model contains multiple camera views");
        let node = graph.cameras.keys().next().copied();
        ensure!(node.is_some() || !nif.block_types.iter().any(|name| name.contains("SkinningMeshModifier")),
            "Gamebryo model skin palette publication is not connected");
        let root = graph.roots.iter().flatten().copied().next().context("Gamebryo model has no root")?;
        let resources = SequenceResources::load_from_assets(kfm_path, files)?;
        let bindings = ActorBindings::prepare(&resources, &nif, &graph, root)?;
        ensure!(node.is_none() || bindings.other_evaluators.is_empty(), "Unsupported camera evaluators: {:?}", bindings.other_evaluators);
        Ok(Self { graph, resources, bindings, node, model_path: nif_path.into() })
    }
}

struct Camera {
    name: String,
    definition: std::sync::Arc<Definition>,
    actor: Actor,
    parent: NiTransform,
    time: f32,
    draws: Vec<DrawBinding>,
    pose_dirty: bool,
    last_entity_transform: Option<[f32; 16]>,
}
impl Camera {
    fn load(entity: &super::assets::RuntimeEntity, component: &epic_mickey_lib_rs::scene_file::Component,
        definition: std::sync::Arc<Definition>,
    ) -> Result<Self> {
        let Definition { resources, bindings, node, .. } = &*definition;
        let scale=entity.authored_scale;
        ensure!(scale.is_finite()&&scale>0.,"Invalid camera entity scale");
        let parent=NiTransform {rotation:Matrix3{rows:std::array::from_fn(|r|std::array::from_fn(|c|entity.transform[c*4+r]/scale))},
            translation:Vector3{x:entity.transform[12],y:entity.transform[13],z:entity.transform[14]},scale};
        let boolean=|name:&str,default:bool|->Result<bool>{component.properties.iter().find(|p|p.name==name).map(|p|p.value.as_bool().context("Invalid camera clock property")).transpose().map(|v|v.unwrap_or(default))};
        let mut actor=Actor::new(boolean("Use Delta Time",true)?,boolean("Start Using Global Time",false)?);
        // Camera startup remains on its existing explicit selection path.
        // Model actors publish their authored default pose before a named request.
        if node.is_none() {
            let initial=component.properties.iter().find(|p|p.name=="Active Sequence ID").map(|p|p.value.as_u64().context("Invalid initial Gamebryo sequence")).transpose()?.unwrap_or(0);
            let initial=u32::try_from(initial)?;actor.retain_target(initial);
            if resources.get(initial).is_some(){actor.pose=Some(bindings.sample(initial,0.)?);}
            if boolean("Start Active",false)? {actor.request(initial,resources,bindings)?;actor.update(resources,bindings,0.,0.)?;}
        }
        Ok(Self { name: entity.name.clone(), definition, actor, parent, time: 0., draws: Vec::new(), pose_dirty: true, last_entity_transform: None })
    }
    fn frame(&self)->Result<super::nif_camera::Frame> {
        let empty=BTreeMap::new();let poses=self.actor.pose.as_ref().map(|p|&p.transforms).unwrap_or(&empty);
        let world=self.definition.graph.base_world_transforms_with_poses(Some(&self.parent),poses)?;
        let node=self.definition.node.context("Selected Gamebryo model has no camera view")?;
        let camera=&self.definition.graph.cameras[&node];
        Ok(super::nif_camera::Frame::from_transform(&world[&node],camera.frustum,camera.orthographic!=0))
    }
}
#[derive(Default)]
pub(super) struct State {
    cameras:BTreeMap<usize,Camera>,errors:Vec<serde_json::Value>,deferred:Vec<String>,selected:Option<usize>,
    frame:Option<super::nif_camera::Frame>,requests:u64,
    release:Option<Release>,
}
#[derive(serde::Serialize)]
struct Release {
    source:super::nif_camera::Frame,
    clock:super::camera_transition::Clock,
}
impl State {
    pub(super) fn append(&mut self, other:State, owner_base:usize, draw_base:usize) {
        self.append_resolved(other, |owner| owner + owner_base, draw_base);
    }
    pub(super) fn append_resolved(&mut self, other:State, mut entity_owner: impl FnMut(usize) -> usize, draw_base:usize) {
        for (owner,mut actor) in other.cameras {
            for binding in &mut actor.draws { binding.draw+=draw_base; }
            self.cameras.insert(entity_owner(owner),actor);
        }
        self.deferred.extend(other.deferred);
        self.errors.extend(other.errors);
    }
    pub fn load(entities:&[super::assets::RuntimeEntity],files:&[VirtualFile],targets:impl Iterator<Item=String>)->Self {
        let mut state = Self::default();
        let mut requested: HashSet<_> = targets.filter(|name| !name.is_empty()).collect();
        let mut definitions = BTreeMap::new();
        for (owner, entity) in entities.iter().enumerate() {
            let explicit = requested.remove(&entity.name);
            let Some(component) = entity.components.iter().find(|c| c.class_name == "AnimationComponentGB") else {
                if explicit {
                    state.errors.push(serde_json::json!({"entity":entity.name,"error":"Camera has no Gamebryo animation component"}));
                }
                continue;
            };
            let path = |compact: &str, spaced: &str| {
                component.properties.iter().find(|property| property.name == compact || property.name == spaced)
                    .and_then(|property| property.value.as_str()).filter(|path| !path.is_empty())
                    .map(|path| path.replace('\\', "/").to_ascii_lowercase())
            };
            let Some((nif, kfm)) = path("NIFFilePath", "NIF File Path").zip(path("KFMFilePath", "KFM File Path")) else {
                if explicit {
                    state.errors.push(serde_json::json!({"entity":entity.name,"error":"Camera has no NIF/KFM declaration"}));
                }
                continue;
            };
            let source = definitions.entry((nif.clone(), kfm.clone())).or_insert_with(|| {
                Definition::load(&nif, &kfm, files).map(std::sync::Arc::new).map_err(|error| format!("{error:#}"))
            });
            let result = source.as_ref().map_err(|error| anyhow::anyhow!("{error}"))
                .and_then(|definition| Camera::load(entity, component, definition.clone()));
            match result {
                Ok(camera) => { state.cameras.insert(owner, camera); }
                Err(error) => state.errors.push(serde_json::json!({"entity":entity.name,"error":format!("{error:#}")})),
            }
        }
        state.deferred.extend(requested);
        state.deferred.sort_unstable();
        state
    }
    pub fn contains(&self,owner:usize)->bool {self.cameras.get(&owner).is_some_and(|actor|actor.definition.node.is_some())}
    pub fn bind_draw(&mut self,owner:usize,path:&str,draw:usize,mesh:&crate::render_support::scene::CachedNifMesh)->Result<()> {
        let Some(actor)=self.cameras.get_mut(&owner)else{return Ok(())};
        if !actor.definition.model_path.eq_ignore_ascii_case(&path.replace('\\',"/")){return Ok(());}
        ensure!(actor.definition.graph.nodes.contains_key(&(mesh.mesh_index as u32)),"Gamebryo draw has no source node");
        actor.draws.push(DrawBinding {draw,mesh:mesh.mesh_index as u32,inverse:super::nif_runtime::inverse(mesh.mesh_to_model)?,model_bind:mesh.mesh_to_model,sources:mesh.source_indices.clone(),vertices:mesh.v_data.clone(),indices:mesh.indices.clone(),path:mesh.hierarchy_path.clone()});Ok(())
    }
    pub fn apply_models(&mut self,entities:&[super::assets::RuntimeEntity],draws:&mut [crate::render_support::viewport3d::GpuDrawCommand])->Result<()> {
        for (&owner,actor) in &mut self.cameras {
            if actor.draws.is_empty(){continue;}
            let Some(pose)=&actor.actor.pose else{continue;};
            let entity=entities.get(owner).context("Gamebryo render owner is absent")?;
            if !actor.pose_dirty && actor.last_entity_transform == Some(entity.transform) { continue; }
            actor.last_entity_transform = Some(entity.transform);
            actor.pose_dirty = false;
            let scale=entity.authored_scale;ensure!(scale.is_finite()&&scale>0.,"Invalid Gamebryo owner scale");
            let parent=NiTransform {rotation:Matrix3 {rows:std::array::from_fn(|r|std::array::from_fn(|c|entity.transform[c*4+r]/scale))},translation:Vector3 {x:entity.transform[12],y:entity.transform[13],z:entity.transform[14]},scale};
            let world=actor.definition.graph.base_world_transforms_with_poses(Some(&parent),&pose.transforms)?;
            for binding in &actor.draws {
                let draw=draws.get_mut(binding.draw).context("Gamebryo render draw is absent")?;
                let matrix=super::nif_runtime::matrix(world.get(&binding.mesh).context("Animated mesh frame absent")?);
                draw.trans_mat=super::skin::matrix_product(&matrix,&binding.inverse);
                ensure!(pose.visibility.is_empty()||binding.path.is_some(),"Gamebryo visibility draw has no source ancestry");
                let hidden=pose.visibility.iter().any(|(node,value)|*value<0.5&&binding.path.as_ref().is_some_and(|path|path.contains(node)));
                draw.indices=if hidden{std::sync::Arc::new(Vec::new())}else{binding.indices.clone()};
                let morphs=pose.morphs.iter().filter(|((mesh,_),_)|*mesh==binding.mesh).collect::<Vec<_>>();
                if !morphs.is_empty(){
                    let sources=binding.sources.as_ref().context("Gamebryo morph lacks source indices")?;
                    let matched=morphs.into_iter().filter(|(_, (start,positions))|sources.iter().all(|&index|index>=*start&&(index-*start)<positions.len()as u32)).collect::<Vec<_>>();
                    ensure!(matched.len()==1,"Gamebryo morph region is absent or ambiguous");let (_, (start,positions))=matched[0];
                    let (vertices,lo,hi)=super::nif_sequence::render_positions(&binding.vertices,sources,*start,positions,binding.model_bind)?;
                    draw.v_data=std::sync::Arc::new(vertices);draw.aabb_min=lo;draw.aabb_max=hi;
                }
                let mut textures = BTreeMap::new();
                if let Some(material) = &draw.material {
                    for (&(_,_,slot,operation),&sample) in pose.texture_channels
                        .range((binding.mesh,true,0,0)..=(binding.mesh,true,u32::MAX,4)) {
                        let Some(Ok(original)) = material.texture_transforms.get(&(true,slot)) else { continue };
                        let transform = textures.entry(slot).or_insert_with(|| original.unwrap_or(
                            crate::nif_textures::UvTransform {method:2, center:[0.5;2], ..Default::default()}));
                        super::nif_properties::DirectTextureTransform::apply(operation,sample,transform);
                    }
                }
                draw.shader_uv_transforms = (!textures.is_empty()).then(||std::sync::Arc::new(textures));
                for (&(mesh,slot),&color) in &pose.colors {if mesh==binding.mesh {
                    let registers=draw.material_registers.get_or_insert([[-1.;4];7]);
                    ensure!(slot<registers.len(),"Gamebryo material color slot absent");registers[slot]=super::nif_properties::packed_color(color)?;
                }}
            }
        }Ok(())
    }
    pub fn prepared(&self,owner:usize)->bool {self.cameras.contains_key(&owner)}
    pub fn request(&mut self,owner:usize,name:&str)->Result<()> {
        let camera=self.cameras.get_mut(&owner).context("Gamebryo actor has no prepared source animation owner")?;
        let id=camera.definition.resources.find_name(name);
        ensure!(camera.definition.resources.get(id).is_some(),"Unknown camera sequence {name}");
        camera.actor.request(id,&camera.definition.resources,&camera.definition.bindings)?;
        camera.actor.update(&camera.definition.resources,&camera.definition.bindings,camera.time,0.)?;
        camera.pose_dirty = true;
        self.requests=self.requests.wrapping_add(1);
        if self.selected==Some(owner){self.frame=Some(camera.frame()?);}
        Ok(())
    }
    pub(super) fn reset(&mut self, owner: usize) {
        if let Some(camera) = self.cameras.get_mut(&owner) {
            camera.actor.reset();
            camera.time = 0.;
            camera.pose_dirty = true;
        }
    }
    pub fn select_immediate(&mut self,owner:usize)->Result<()> {
        let frame=self.cameras.get(&owner).context("NIF camera is not prepared")?.frame()?;
        self.release=None;self.selected=Some(owner);self.frame=Some(frame);Ok(())
    }
    pub(super) fn grab_marker(&mut self, frame: super::nif_camera::Frame, control: Option<super::nif_camera::Frame>,
        mode: u32, duration: f32,
    ) -> Result<()> {
        let outgoing = self.frame.or(control);
        self.release = if duration > 0. && matches!(mode, 1 | 3) {
            outgoing.map(|source| -> Result<_> {
                let ease = if mode == 3 { 0.2 } else { 0. };
                Ok(Release { source, clock: super::camera_transition::Clock::new(duration, ease, ease)? })
            }).transpose()?
        } else { None };
        self.selected = None;
        self.frame = Some(frame);
        Ok(())
    }
    pub(super) fn publish_marker(&mut self, frame: super::nif_camera::Frame) { self.frame = Some(frame); }
    pub fn release(&mut self) {
        self.selected = None;
        self.frame = None;
        self.release = None;
    }
    pub fn release_igc(&mut self, duration:f32, transition:u32)->Result<()> {
        let Some(source) = self.frame else { return Ok(()) };
        // PC af27eb -> af5de0 -> f1b1a0. A zero duration selects mode
        // zero; mode three passes 121ba5c (0.2) to both ease parameters.
        if duration == 0. || transition == 0 {
            self.release();
        } else {
            ensure!(duration > 0. && matches!(transition, 1 | 3),
                "Unsupported IGC camera release mode {transition} and duration {duration}");
            let ease = if transition == 3 { 0.2 } else { 0. };
            let clock = super::camera_transition::Clock::new(duration, ease, ease)?;
            self.release();
            self.release = Some(Release { source, clock });
        }
        Ok(())
    }
    pub(super) fn release_control_point(&mut self, source: Option<super::nif_camera::Frame>, duration: f32) -> Result<()> {
        if self.selected.is_some() { return Ok(()); }
        if let Some(source) = source {
            self.release = if duration > 0. {
                let clock = super::camera_transition::Clock::new(duration, 0., 0.)?;
                Some(Release { source, clock })
            } else { None };
        }
        Ok(())
    }
    pub fn advance_release(&mut self, delta:f32)->Result<()> {
        if let Some(release) = &mut self.release {
            release.clock.advance(delta)?;
            if release.clock.complete() { self.release = None; }
        }
        Ok(())
    }
    pub fn advance(&mut self,delta:f32)->Result<()> {
        ensure!(delta.is_finite()&&delta>=0.,"Invalid Gamebryo camera delta");
        for (&owner,camera) in &mut self.cameras {
            if camera.actor.active_id().is_some() {
                camera.time += delta;
                camera.actor.update(&camera.definition.resources, &camera.definition.bindings, camera.time, delta)?;
                camera.pose_dirty = true;
            }
            if self.selected==Some(owner){self.frame=Some(camera.frame()?);}
        }
        Ok(())
    }
    pub fn retire(&mut self,owner:usize) {self.cameras.remove(&owner);if self.selected==Some(owner){self.selected=None;self.frame=None;}}
    pub fn presentation_frame(&self, control:Option<super::nif_camera::Frame>,
        follow:impl FnOnce()->Result<super::nif_camera::Frame>)->Result<Option<super::nif_camera::Frame>> {
        let Some(release) = &self.release else { return Ok(self.frame.or(control)) };
        let destination = match self.frame.or(control) { Some(frame) => frame, None => follow()? };
        release.source.blend_pc_presentation(destination, release.clock.weight).map(Some)
    }
    pub fn summary(&self)->serde_json::Value {
        serde_json::json!({"cameras":self.cameras.iter().filter(|(_,c)|c.definition.node.is_some()).map(|(owner,c)|serde_json::json!({"owner":owner,"entity":c.name,"active_sequence":c.actor.active_id(),"time":c.time,"sequences":c.definition.resources.sequences().map(|(id,s)|serde_json::json!({"id":id,"name":s.name,"duration":s.duration})).collect::<Vec<_>>()})).collect::<Vec<_>>(),
            "model_actors":self.cameras.iter().filter(|(_,c)|c.definition.node.is_none()).map(|(owner,c)|serde_json::json!({"owner":owner,"entity":c.name,"active_sequence":c.actor.active_id(),"time":c.time,"draws":c.draws.len(),"pose_transforms":c.actor.pose.as_ref().map_or(0,|p|p.transforms.len()),"texture_channels":c.actor.pose.as_ref().map(|p|p.texture_channels.iter().collect::<Vec<_>>()),"unsupported_evaluators":c.definition.bindings.other_evaluators})).collect::<Vec<_>>(),
            "selected":self.selected,"frame":self.frame,"release":self.release,"errors":self.errors,"deferred_entity_bindings":self.deferred,"requests":self.requests,
            "scope":"Shared Gamebryo poses and raw camera presentation, including timed IGC release. Full native camera-controller admission and lens/viewport policy remain pending"})
    }
}
