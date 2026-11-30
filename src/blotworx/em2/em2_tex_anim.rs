//! EM2 animated texture transforms (NiTextureTransformController: scrolling clouds, water...)
//! for draws on the game's own shaders. The shaders read TexTransformShader per NTMIndex; the
//! material asset only holds the authored (static) transform, so the animated one is sampled
//! here each simulation tick and looked up per draw.
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use crate::nif_textures::UvTransform;
use crate::render_support::nif::MaterialBindings;

struct AnimatedDraw { model: String, mesh: u32, material: Arc<MaterialBindings>, vertices: Weak<Vec<f32>> }
#[derive(Default)]
pub(super) struct State {
    models: HashMap<String, super::nif_runtime::Instance>,
    draws: Vec<AnimatedDraw>,
    /// (draw identity = vertex-buffer Arc pointer, shader map slot) -> current transform
    table: HashMap<(usize, u32), UvTransform>,
}
static STATE: Mutex<Option<State>> = Mutex::new(None);

pub(super) fn replace(prepared: State) { if let Ok(mut state) = STATE.lock() { *state = Some(prepared); } }
pub(super) fn admit(prepared: State) {
    if let Ok(mut state) = STATE.lock() {
        let state=state.get_or_insert_with(State::default);
        for (key,model) in prepared.models { state.models.entry(key).or_insert(model); }
        state.draws.extend(prepared.draws);
    }
}

impl State {
    /// A model's material controllers, from its node hierarchy (once per model).
    pub(super) fn register_model(&mut self, key: &str, graph: &super::scene_bounds::Hierarchy) {
        let Ok(Some(instance)) = super::nif_runtime::Instance::load(graph) else { return };
        self.models.insert(key.to_owned(), instance);
    }

    /// Keep bindings for meshes with texture animation.
    pub(super) fn register_draw(&mut self, model: &str, mesh: u32, draw: &crate::render_support::viewport3d::GpuDrawCommand) {
        let Some(material) = draw.material.clone() else { return };
        if self.models.get(model).is_some_and(|m| m.animates_textures_of(mesh)) {
            self.draws.push(AnimatedDraw { model: model.to_owned(), mesh, material, vertices: Arc::downgrade(&draw.v_data) });
        }
    }
    pub(super) fn count(&self) -> usize { self.draws.len() }
}

/// Sample every animated model at `time` (seconds of model time) and refresh the lookup table.
pub(super) fn advance(time: f32) {
    let Ok(mut s) = STATE.lock() else { return };
    let Some(s) = s.as_mut() else { return };
    let before=s.draws.len();
    s.draws.retain(|draw|draw.vertices.strong_count()!=0);
    if s.draws.len()!=before {
        let live:std::collections::HashSet<_>=s.draws.iter().map(|draw|draw.model.as_str()).collect();
        s.models.retain(|key,_|live.contains(key.as_str()));
    }
    if s.draws.is_empty() { s.table.clear(); return; }
    for instance in s.models.values_mut() { let _ = instance.sample_material_controllers(time); }
    let mut table = HashMap::new();
    for d in &s.draws {
        let Some(instance) = s.models.get(&d.model) else { continue };
        for ((shader_map, slot), transform) in instance.animated_texture_transforms(d.mesh, &d.material) {
            if shader_map { table.insert((d.vertices.as_ptr() as usize, slot), transform); }
        }
    }
    s.table = table;
}

/// The current animated transform for a draw's shader map `slot`, if it has one.
pub(super) fn lookup(draw: &crate::render_support::viewport3d::GpuDrawCommand, slot: u32) -> Option<UvTransform> {
    if let Some(transform) = draw.shader_uv_transforms.as_ref().and_then(|transforms| transforms.get(&slot)) {
        return Some(*transform);
    }
    let s = STATE.lock().ok()?;
    s.as_ref()?.table.get(&(Arc::as_ptr(&draw.v_data) as usize, slot)).copied()
}

