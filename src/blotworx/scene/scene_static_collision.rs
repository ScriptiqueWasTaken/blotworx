//! Source static-body publication into the shared Box3D query backend.
//! Version-specific file decoding stays outside the simulation implementation.
use crate::render_support::scene;
use anyhow::{ensure, Context, Result};
use epic_mickey_lib_rs::{packfile::VirtualFile, scene_file::SceneFile};
use std::{collections::{BTreeMap,HashMap,HashSet}, sync::Arc};

pub struct Loaded {
    pub collision: super::physics::Collision,
    pub report: serde_json::Value,
    /// Retain source identities/metadata for contact and script integration.
    owners: BTreeMap<usize,Owner>,
    next_owner: usize,
    /// Decoded dynamic sources retained for lifecycle/solver admission. These
    /// are not published as fixed query obstacles or stepped prematurely.
    pub dynamic_sources: Vec<Owner>,
    spin_geometry: Option<super::physics::Collision>,
    spin_sources: Vec<((usize, u32), [f32; 3])>,
    spin_center_height: f32,
    pub hidden_static_sources: Vec<Owner>,
    jigsaws: Vec<JigsawOwner>,
    pub(super) jigsaw_paint: Vec<JigsawPaint>,
    retired_owners:HashSet<usize>,
}
pub(super) struct JigsawPaint {
    pub source: (usize, u32),
    pub previous: f32,
    pub pieces: super::jigsaw_state::PaintState,
    model: Arc<JigsawModel>,
    exposed: HashSet<u32>,
    allow_nonoverlapping: bool,
}

struct JigsawModel {
    pieces: Vec<super::jigsaw::Piece>,
    adjacency: Vec<u16>,
    meshes: HashMap<u32, (usize, bool)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum JigsawDraw {
    Painted,
    Sketched,
    Hidden,
}

impl JigsawPaint {
    fn visibility(model: &JigsawModel, painted: impl IntoIterator<Item = bool>) -> Result<HashSet<u32>> {
        let mut exposed = HashSet::new();
        let mut topology = super::jigsaw_topology::Topology::new(model.pieces.len());
        for (piece, _) in painted.into_iter().enumerate().filter(|(_, painted)| !painted) {
            topology.set_thinned(&model.pieces, &model.adjacency, piece, true, |mesh, visible| {
                if visible { exposed.insert(mesh); } else { exposed.remove(&mesh); }
            })?;
        }
        Ok(exposed)
    }

    pub(super) fn draw(&self, mesh: u32) -> Option<JigsawDraw> {
        let &(piece, secondary) = self.model.meshes.get(&mesh)?;
        if secondary && !self.exposed.contains(&mesh) {
            Some(JigsawDraw::Hidden)
        } else if self.pieces.painted[piece] {
            Some(JigsawDraw::Painted)
        } else {
            Some(JigsawDraw::Sketched)
        }
    }

    pub(super) fn replace_pieces(&mut self, changed: &[usize], painted: bool) -> Result<()> {
        let mut pieces = self.pieces.painted.clone();
        for &piece in changed { pieces[piece] = painted; }
        let visible = Self::visibility(&self.model, pieces.iter().copied())?;
        self.previous = self.pieces.percentage();
        self.pieces.painted = pieces;
        self.exposed = visible;
        Ok(())
    }
}
struct JigsawOwner {
    scene: usize,
    entity_link: u32,
    entity: String,
    binding: super::jigsaw_collision::Binding,
}
pub struct Owner {
    /// Value-stage snapshot only; activation must still run the full lifecycle.
    pub prepared_motion: Option<super::havok_2012_motion::Motion>,
    pub system: Option<Arc<super::physics_system::Imported>>,
    pub scene: usize,
    pub entity_link: u32,
    pub start_hidden: bool,
    pub entity: String,
    pub resource: Arc<Vec<super::havok_2012_geometry::Body>>,
    pub body: usize,
    pub entity_transform: [f32; 16],
    pub bounds_center: [f32; 3],
}
impl Loaded {
    pub(super) fn spin_center(&self, mut position: [f32; 3]) -> [f32; 3] {
        position[1] += self.spin_center_height;
        position
    }

    pub(super) fn spin_has_line_of_sight(&self, center: [f32; 3], target: [f32; 3], source: (usize, u32)) -> bool {
        let delta: [f32; 3] = std::array::from_fn(|index| target[index] - center[index]);
        let distance = delta.iter().map(|value| value * value).sum::<f32>().sqrt();
        if distance <= 0.0001 { return true; }
        self.collision.with_player_queries(|| self.collision.ray_hit(center, delta.map(|axis| axis / distance), distance))
            .is_none_or(|hit| self.owners.get(&hit.owner).is_some_and(|body| (body.scene, body.entity_link) == source)
                || hit.distance >= distance - 0.01)
    }

    /// Until dynamic bodies join the solver, query the original HKX shapes in
    /// a separate world. These hit targets must not become immovable obstacles.
    pub(super) fn deferred_spin_targets(&mut self, center: [f32; 3], radius: f32,
        mut available: impl FnMut((usize, u32)) -> bool,
    ) -> Result<Vec<((usize, u32), [f32; 3])>> {
        let mut seen = HashSet::new();
        let mut targets = Vec::new();
        if let Some(geometry) = &self.spin_geometry {
            for hit in geometry.overlap_sphere(center, radius)? {
                let (source, target) = self.spin_sources[hit.owner];
                if available(source) && seen.insert(source) {
                    targets.push((source, target));
                }
            }
        }
        for hit in self.collision.overlap_sphere(center, radius)? {
            if let Some(body) = self.owners.get(&hit.owner) {
                let source = (body.scene, body.entity_link);
                if available(source) && seen.insert(source) {
                    targets.push((source, body.bounds_center));
                }
            }
        }
        Ok(targets)
    }

    fn install_spin_geometry(&mut self, first: usize, sources: &HashSet<(usize, u32)>) -> Result<()> {
        for owner in self.dynamic_sources[first..].iter()
            .filter(|owner| sources.contains(&(owner.scene, owner.entity_link)))
        {
            if self.spin_geometry.is_none() {
                self.spin_geometry = Some(super::physics::Collision::new(Vec::new())?);
            }
            let geometry = self.spin_geometry.as_mut().unwrap();
            let body = &owner.resource[owner.body];
            let matrix = super::havok_2012_geometry::compose(&owner.entity_transform, &body.transform);
            let index = self.spin_sources.len();
            let mut minimum = [f32::INFINITY; 3];
            let mut maximum = [f32::NEG_INFINITY; 3];
            for part in &body.parts {
                let vertices = part.vertices.iter()
                    .map(|&point| super::havok_2012_geometry::point(&matrix, point))
                    .collect::<Vec<_>>();
                for point in &vertices {
                    for axis in 0..3 {
                        minimum[axis] = minimum[axis].min(point[axis]);
                        maximum[axis] = maximum[axis].max(point[axis]);
                    }
                }
                if part.convex {
                    geometry.add_static_convex(&vertices, part.radius, index)?;
                } else {
                    let triangles = part.indices.chunks_exact(3).map(|triangle| super::physics::Triangle {
                        p: std::array::from_fn(|i| vertices[triangle[i] as usize]),
                    }).collect::<Vec<_>>();
                    geometry.add_static_triangles(&triangles, part.radius, index)?;
                }
            }
            // Pivots can sit inside a support surface. The intact Hat dome's
            // pivot is below the table top even though its hull extends above it.
            let center = std::array::from_fn(|axis| (minimum[axis] + maximum[axis]) * 0.5);
            self.spin_sources.push(((owner.scene, owner.entity_link), center));
        }
        Ok(())
    }

    pub(super) fn support_scene(&self, position:[f32;3]) -> Option<usize> {
        let hit=self.collision.ray_hit([position[0],position[1]+0.75,position[2]],[0.,-1.,0.],1.5)?;
        self.owners.get(&hit.owner).map(|body| body.scene).or_else(||
            self.jigsaws.iter().find(|owner| owner.binding.owners.contains(&Some(hit.owner))).map(|owner| owner.scene))
    }
    /// Add a scene at the existing collision boundary. Retained bodies and
    /// character contacts keep their IDs across a streamed installation.
    pub(super) fn append_scenes(
        &mut self, scenes: &[SceneFile], files: &[VirtualFile], scene_base: usize, player: [f32;3],
    ) -> Result<Vec<JigsawPaint>> {
        let boundary = self.next_owner;
        let chunk = match load_chunk(&mut self.collision, scenes, files, scene_base, player, &mut self.next_owner) {
            Ok(chunk) => chunk,
            Err(error) => {
                for owner in boundary..self.next_owner { self.collision.retire_owner(owner)?; }
                return Err(error);
            }
        };
        let first_dynamic = self.dynamic_sources.len();
        self.owners.extend(chunk.owners);
        self.dynamic_sources.extend(chunk.dynamic_sources);
        self.install_spin_geometry(first_dynamic, &chunk.spin_targets)?;
        self.hidden_static_sources.extend(chunk.hidden_static_sources);
        self.jigsaws.extend(chunk.jigsaws);
        if self.report.get("streamed_chunks").is_none() { self.report["streamed_chunks"] = serde_json::json!([]); }
        self.report["streamed_chunks"].as_array_mut().unwrap().push(chunk.report);
        Ok(chunk.jigsaw_paint)
    }

    /// Move, rotate, hide, or restore all Havok collision bodies belonging to an EM2 `(scene, entity)`.
    /// Returns `true` if at least one real collision owner was found and updated.
    pub fn set_source_transform(
        &mut self,
        scene: usize,
        entity: u32,
        pos_offset: [f32; 3],
        rotation: [f32; 4],
        present: bool,
    ) -> bool {
        let mut updated = false;
        for (&owner_id, owner) in &self.owners {
            if owner.scene != scene
                || owner.entity_link != entity
                || self.retired_owners.contains(&owner_id)
            {
                continue;
            }
            if self.collision.set_owner_in_world(owner_id, present).is_ok() {
                updated = true;
            }
            if present && self.collision.set_owner_transform(owner_id, pos_offset, rotation).is_ok() {
                updated = true;
            }
        }
        for jigsaw in &self.jigsaws {
            if jigsaw.scene != scene || jigsaw.entity_link != entity {
                continue;
            }
            for &owner_id in jigsaw.binding.owners.iter().flatten() {
                if !self.retired_owners.contains(&owner_id) {
                    if self.collision.set_owner_in_world(owner_id, present).is_ok() {
                        updated = true;
                    }
                    if present && self.collision.set_owner_transform(owner_id, pos_offset, rotation).is_ok() {
                        updated = true;
                    }
                }
            }
        }
        updated
    }

    /// Body-owner keys belong to this collision world, not the scene registry.
    /// Resolve every body of a source before releasing its stable shape IDs.
    pub fn retire_source(&mut self,scene:usize,entity:u32)->Result<usize> {
        if let Some(geometry) = &mut self.spin_geometry {
            for (index, &(source, _)) in self.spin_sources.iter().enumerate() {
                if source == (scene, entity) { geometry.retire_owner(index)?; }
            }
        }
        let mut count=0;
        for (index,owner) in self.owners.iter_mut() {
            if owner.scene!=scene||owner.entity_link!=entity||self.retired_owners.contains(index){continue;}
            self.collision.retire_owner(*index)?;
            self.retired_owners.insert(*index);
            owner.resource=Arc::new(Vec::new());owner.system=None;
            count+=1;
        }
        for jigsaw in &self.jigsaws {
            if jigsaw.scene != scene || jigsaw.entity_link != entity { continue; }
            for &owner in jigsaw.binding.owners.iter().flatten() {
                if !self.retired_owners.contains(&owner) {
                    self.collision.retire_owner(owner)?;
                    self.retired_owners.insert(owner);
                    count += 1;
                }
            }
        }
        self.report["retired_static_bodies"]=serde_json::json!(self.retired_owners.len());
        Ok(count)
    }

    /// Preserve the body and its filters between authored Add/Remove calls.
    /// Entity retirement remains a separate, irreversible operation.
    pub(super) fn set_source_in_world(&mut self, scene: usize, entity: u32, present: bool) -> Result<usize> {
        let mut changed = 0;
        if let Some(geometry) = &mut self.spin_geometry {
            for (index, &(source, _)) in self.spin_sources.iter().enumerate() {
                if source == (scene, entity) && geometry.owner_shapes(index).next().is_some() {
                    geometry.set_owner_in_world(index, present)?;
                    changed += 1;
                }
            }
        }
        for (&index, owner) in &self.owners {
            if (owner.scene, owner.entity_link) == (scene, entity) && !self.retired_owners.contains(&index) {
                self.collision.set_owner_in_world(index, present)?;
                changed += 1;
            }
        }
        for jigsaw in &self.jigsaws {
            if (jigsaw.scene, jigsaw.entity_link) != (scene, entity) { continue; }
            for &owner in jigsaw.binding.owners.iter().flatten() {
                if !self.retired_owners.contains(&owner) {
                    self.collision.set_owner_in_world(owner, present)?;
                    changed += 1;
                }
            }
        }
        Ok(changed)
    }

    pub(super) fn translate_source(&mut self, scene: usize, entity: u32, delta: [f32; 3]) -> Result<()> {
        let regular=self.owners.iter().filter_map(|(&index,owner)| ((owner.scene,owner.entity_link)==(scene,entity)).then_some(index));
        let pieces=self.jigsaws.iter().filter(|owner|(owner.scene,owner.entity_link)==(scene,entity))
            .flat_map(|owner|owner.binding.owners.iter().flatten().copied());
        for owner in regular.chain(pieces).filter(|owner|!self.retired_owners.contains(owner)) {
            self.collision.set_owner_transform(owner,delta,[0.,0.,0.,1.])?;
        }
        Ok(())
    }

    pub(super) fn brush_jigsaw_piece(&self, owner: usize) -> Option<((usize, u32), usize)> {
        self.jigsaws.iter().find_map(|jigsaw| {
            let piece = jigsaw.binding.owners.iter().position(|&candidate| candidate == Some(owner))?;
            Some(((jigsaw.scene, jigsaw.entity_link), piece))
        })
    }

    pub(super) fn paint_jigsaw(&mut self, source: &JigsawPaint, painted: bool, player: [f32; 3], struck: Option<usize>) -> Result<Vec<usize>> {
        let jigsaw = self.jigsaws.iter().find(|jigsaw| (jigsaw.scene, jigsaw.entity_link) == source.source)
            .context("Jigsaw paint source has no collision binding")?;
        let binding = &jigsaw.binding;
        ensure!(binding.owners.len() == source.pieces.painted.len(), "Jigsaw paint state and collision pieces differ");
        let overlaps = if painted { binding.overlapping_thinned_pieces(&source.pieces, &self.collision, player)? }
            else { HashSet::new() };
        if struck.is_none() && !source.allow_nonoverlapping && !overlaps.is_empty() {
            return Ok(Vec::new());
        }
        let changed: Vec<_> = source.pieces.painted.iter().enumerate().filter_map(|(piece, &old)|
            (struck.is_none_or(|hit| hit == piece) && old != painted && !overlaps.contains(&piece)).then_some(piece)).collect();
        for &piece in &changed {
            binding.set_painted(piece, painted, &mut self.collision)?;
            if let Some(owner) = binding.owners[piece] {
                let filter = source.pieces.filter(piece, 5).context("Jigsaw collision filter is missing")?;
                let filter = (filter & !0x8000) | ((painted as u32) << 15);
                for shape in self.collision.owner_shapes(owner).collect::<Vec<_>>() {
                    self.collision.set_simulation_filter(shape, filter)?;
                }
            }
        }
        Ok(changed)
    }
    /// Source geometry overlay: triangle edges and convex support points.
    /// Radii are retained by physics, not approximated by a preview triangle fan.
    pub fn debug_lines(&self) -> Vec<crate::render_support::viewport3d::GpuLineSegment> {
        use crate::render_support::viewport3d::GpuLineSegment;
        let mut lines = Vec::new();
        let mut edges = std::collections::HashSet::new();
        for (index,owner) in self.owners.iter() {
            if self.retired_owners.contains(index){continue;}
            let body = &owner.resource[owner.body];
            for part in &body.parts {
                let vertices = part
                    .vertices
                    .iter()
                    .map(|&p| {
                        super::havok_2012_geometry::point(
                            &owner.entity_transform,
                            super::havok_2012_geometry::point(&body.transform, p),
                        )
                    })
                    .collect::<Vec<_>>();
                if part.convex {
                    for vertex in vertices {
                        for axis in 0..3 {
                            let mut start = vertex;
                            let mut end = vertex;
                            start[axis] -= 0.02;
                            end[axis] += 0.02;
                            lines.push(GpuLineSegment {
                                start,
                                end,
                                color: [1., 0.65, 0.1, 0.8],
                            });
                        }
                    }
                } else {
                    for ids in part.indices.chunks_exact(3) {
                        for (a, b) in [(0, 1), (1, 2), (2, 0)] {
                            let start = vertices[ids[a] as usize];
                            let end = vertices[ids[b] as usize];
                            let first = start.map(f32::to_bits);
                            let second = end.map(f32::to_bits);
                            let key = if first <= second {
                                (first, second)
                            } else {
                                (second, first)
                            };
                            if first != second && edges.insert(key) {
                                lines.push(GpuLineSegment {
                                    start,
                                    end,
                                    color: [0.15, 0.9, 0.35, 0.65],
                                });
                            }
                        }
                    }
                }
            }
        }
        lines
    }
}
fn key(path: &str) -> String {
    path.replace('\\', "/")
        .trim_start_matches('/')
        .to_ascii_lowercase()
}
pub fn load(
    scenes: &[SceneFile],
    files: &[VirtualFile],
    hull: &super::character_hull::ConvexHull,
    spawn: [f32; 3],
) -> Result<Loaded> {
    let mut collision = super::physics::Collision::new(Vec::new())?;
    collision.set_player_hull(hull)?;
    let bottom = hull.vertices.iter().map(|point| point[1]).fold(f32::INFINITY, f32::min);
    let top = hull.vertices.iter().map(|point| point[1]).fold(f32::NEG_INFINITY, f32::max);
    let mut next_owner = 0;
    let chunk = load_chunk(&mut collision, scenes, files, 0, spawn, &mut next_owner)?;
    let mut loaded = Loaded {
        collision, report:chunk.report, owners:chunk.owners, next_owner,
        dynamic_sources:chunk.dynamic_sources, hidden_static_sources:chunk.hidden_static_sources,
        jigsaws:chunk.jigsaws, jigsaw_paint:chunk.jigsaw_paint, retired_owners:HashSet::new(),
        spin_geometry:None, spin_sources:Vec::new(), spin_center_height:(top-bottom)*0.5,
    };
    loaded.install_spin_geometry(0, &chunk.spin_targets)?;
    Ok(loaded)
}
struct Chunk {
    report: serde_json::Value,
    owners: BTreeMap<usize,Owner>,
    dynamic_sources: Vec<Owner>,
    spin_targets: HashSet<(usize, u32)>,
    hidden_static_sources: Vec<Owner>,
    jigsaws: Vec<JigsawOwner>,
    jigsaw_paint: Vec<JigsawPaint>,
}
fn load_chunk(
    collision: &mut super::physics::Collision,
    scenes: &[SceneFile],
    files: &[VirtualFile],
    scene_base: usize,
    spawn: [f32;3],
    next_owner: &mut usize,
) -> Result<Chunk> {
    let catalog = files
        .iter()
        .map(|file| (key(&file.path), file))
        .collect::<HashMap<_, _>>();
    let mut cache =
        HashMap::<String, Result<Arc<super::havok_2012_geometry::Resource>, String>>::new();
    let mut owners = BTreeMap::new();
    let mut dynamic_sources = Vec::new();
    let mut spin_targets = HashSet::new();
    let mut hidden_static_sources = Vec::new();
    let mut dynamic_report = Vec::new();
    let mut errors = Vec::new();
    let mut deferred_dynamic = Vec::new();
    let mut triangles = 0usize;
    let mut convex_parts = 0usize;
    let mut scaled_entities = Vec::new();
    let mut jigsaw_sources = Vec::new();
    for (index, source) in scenes.iter().enumerate() {
        let scene_index = scene_base + index;
        for entity in &source.objects {
            if !source.scene.contains(&entity.link_id) {
                continue;
            }
            let components = scene::get_effective_components(entity, &source.objects);
            let startup =
                super::em2_entity_startup::State::decode(entity.unknown, entity.unknown_em2);
            if let Some(component) = components.iter().find(|c| c.class_name == "PhysicsJigsawComponent") {
                jigsaw_sources.push((scene_index, entity, component.clone(), startup.start_hidden));
            }
            let dynamic = components
                .iter()
                .any(|c| c.class_name == "PhysicsRigidBodyDynamicComponent");
            if dynamic {
                deferred_dynamic.push(entity.name.clone());
                if super::scene_event_runtime::spin_target_eligible(&components) {
                    spin_targets.insert((scene_index, entity.link_id.to_u32()));
                }
            }
            let Some(component) = components.iter().find(|c| {
                c.class_name == "PhysicsRigidBodyStaticComponent"
                    || c.class_name == "PhysicsRigidBodyDynamicComponent"
            }) else {
                continue;
            };
            let path = component
                .properties
                .iter()
                .find(|p| p.name == "RB Hull File Path")
                .and_then(|p| p.value.as_str())
                .unwrap_or("");
            if path.is_empty() {
                continue;
            }
            let resource_key = key(path);
            let loaded = cache.entry(resource_key.clone()).or_insert_with(|| {
                (|| -> Result<_> {
                    let file = catalog
                        .get(&resource_key)
                        .with_context(|| format!("Missing collision resource {path}"))?;
                    let file = epic_mickey_lib_rs::hkx_file::HkxFile::load_bytes(&file.data)
                        .map_err(anyhow::Error::msg)?;
                    Ok(Arc::new(super::havok_2012_geometry::load_selected(&file)?))
                })()
                .map_err(|e| format!("{e:#}"))
            });
            let selected = match loaded {
                Ok(resource) => resource.clone(),
                Err(error) => {
                    errors.push(
                        serde_json::json!({"entity":entity.name,"resource":path,"error":error}),
                    );
                    continue;
                }
            };
            let resource = selected.bodies.clone();
            let matrix = scene::runtime_matrix(entity, &source.objects);
            if dynamic {
                let settings = super::havok_2012_body_properties::Settings::read(component);
                let mut live_mass = settings.as_ref().map(|s| s.mass).unwrap_or(0.);
                for (body_index, body) in resource.iter().enumerate() {
                    let motion = &body.motion;
                    let prepared =
                        settings
                            .as_ref()
                            .map_err(|e| format!("{e:#}"))
                            .and_then(|settings| {
                                settings
                                    .prepare(motion, &mut live_mass)
                                    .map_err(|e| format!("{e:#}"))
                            });
                    dynamic_report.push(serde_json::json!({
                        "entity":entity.name,"resource":path,"body":body.name,
                        "motion_type":motion.motion_type,
                        "inverse_inertia_mass":motion.inverse_inertia_mass,
                        "damping":[motion.linear_damping,motion.angular_damping],
                        "gravity_factor":motion.gravity_factor,
                        "velocity_limit_codes":motion.velocity_limit_codes,
                        "velocity_limits":motion.velocity_limits,
                        "prepared_values":prepared.as_ref().ok().map(|m|serde_json::json!({"inverse_inertia_mass":m.inverse_inertia_mass,
                            "motion_type":m.motion_type,"damping":[m.linear_damping,m.angular_damping],
                            "gravity_factor":m.gravity_factor,"velocity_limits":m.velocity_limits})),
                        "preparation_error":prepared.as_ref().err(),
                        "live_component_mass":live_mass,"full_constructor_executed":false,
                        "solver_admitted":false
                        ,"start_hidden":startup.start_hidden
                    }));
                    dynamic_sources.push(Owner {
                        prepared_motion: prepared.ok(),
                        system: selected.system.clone(),
                        scene: scene_index,
                        entity_link: entity.link_id.to_u32(),
                        start_hidden: startup.start_hidden,
                        entity: entity.name.clone(),
                        resource: resource.clone(),
                        body: body_index,
                        entity_transform: matrix,
                        bounds_center: [matrix[12], matrix[13], matrix[14]],
                    });
                }
                continue;
            }
            if startup.start_hidden {
                for body in 0..resource.len() {
                    hidden_static_sources.push(Owner {
                        prepared_motion: None,
                        system: selected.system.clone(),
                        scene: scene_index,
                        entity_link: entity.link_id.to_u32(),
                        start_hidden: true,
                        entity: entity.name.clone(),
                        resource: resource.clone(),
                        body,
                        entity_transform: matrix,
                        bounds_center: [matrix[12], matrix[13], matrix[14]],
                    });
                }
                continue;
            }
            let scales: [f32; 3] = std::array::from_fn(|axis| {
                (0..3)
                    .map(|r| matrix[axis * 4 + r].powi(2))
                    .sum::<f32>()
                    .sqrt()
            });
            if scales.iter().any(|s| (*s - 1.).abs() > 1e-5) {
                scaled_entities.push(serde_json::json!({"entity":entity.name,"scale":scales}));
            }
            for (body_index, body) in resource.iter().enumerate() {
                // EM2 Studio playtests: a moving (non-fixed) body under a static component (the
                // Mean Street fire station bell, for one) is left out instead of failing the whole
                // level's collision. BLOTWORX_STRICT_EM2=1 keeps the original rejection.
                if body.motion_type != 5 && std::env::var_os("BLOTWORX_STRICT_EM2").is_none() {
                    continue;
                }
                let result = (|| -> Result<()> {
                    ensure!(body.motion_type==5,"Static component references non-fixed body {}; runtime override requires verification",body.motion_type);
                    let owner = *next_owner;
                    *next_owner += 1;
                    // Validate every part before publishing any of this body's shapes.
                    let parts = body
                        .parts
                        .iter()
                        .map(|part| {
                            let vertices = part
                                .vertices
                                .iter()
                                .map(|&p| {
                                    super::havok_2012_geometry::point(
                                        &matrix,
                                        super::havok_2012_geometry::point(&body.transform, p),
                                    )
                                })
                                .collect::<Vec<_>>();
                            ensure!(
                                vertices.iter().flatten().all(|v| v.is_finite()),
                                "Nonfinite placed collision"
                            );
                            Ok((vertices, part))
                        })
                        .collect::<Result<Vec<_>>>()?;
                    let mut minimum = [f32::INFINITY; 3];
                    let mut maximum = [f32::NEG_INFINITY; 3];
                    for (vertices, part) in parts {
                        for p in &vertices {
                            for axis in 0..3 {
                                minimum[axis] = minimum[axis].min(p[axis]);
                                maximum[axis] = maximum[axis].max(p[axis]);
                            }
                        }
                        if part.convex {
                            collision.add_static_convex(&vertices, part.radius, owner)?;
                            convex_parts += 1;
                        } else {
                            let source_triangles = part
                                .indices
                                .chunks_exact(3)
                                .map(|ids| super::physics::Triangle {
                                    p: [
                                        vertices[ids[0] as usize],
                                        vertices[ids[1] as usize],
                                        vertices[ids[2] as usize],
                                    ],
                                })
                                .collect::<Vec<_>>();
                            collision.add_static_triangles(
                                &source_triangles,
                                part.radius,
                                owner,
                            )?;
                            triangles += source_triangles.len();
                        }
                    }
                    let bounds_center = if minimum[0].is_finite() {
                        std::array::from_fn(|axis| (minimum[axis] + maximum[axis]) * 0.5)
                    } else {
                        [matrix[12], matrix[13], matrix[14]]
                    };
                    // Every flattened shape still belongs to this source rigid
                    // body. Preserve its filter for body-level query consumers;
                    // per-child routing remains separate from this body word.
                    let shapes=collision.owner_shapes(owner).collect::<Vec<_>>();
                    for shape in shapes {collision.set_simulation_filter(shape,body.filter)?;}
                    owners.insert(owner, Owner {
                        prepared_motion: None,
                        system: selected.system.clone(),
                        scene: scene_index,
                        entity_link: entity.link_id.to_u32(),
                        start_hidden: false,
                        entity: entity.name.clone(),
                        resource: resource.clone(),
                        body: body_index,
                        entity_transform: matrix,
                        bounds_center,
                    });
                    Ok(())
                })();
                if let Err(error) = result {
                    // A failed native admission may have published preceding parts.
                    // Refuse the world rather than silently retaining a partial body.
                    return Err(error).with_context(|| {
                        format!("Static body {} in {path} ({})", body.offset, entity.name)
                    });
                }
            }
        }
    }
    let mut jigsaws = Vec::new();
    let mut jigsaw_paint = Vec::new();
    let mut jigsaw_report = Vec::new();
    let mut geometry_cache = HashMap::new();
    for (scene_index, entity, component, hidden) in jigsaw_sources {
        let objects = &scenes[scene_index-scene_base].objects;
        let path = super::assets::render_model_path(&scene::get_effective_components(entity, objects))?
            .with_context(|| format!("Jigsaw {} has no scene graph model", entity.name))?;
        let asset_key = key(&path);
        let result = geometry_cache.entry(asset_key.clone()).or_insert_with(|| {
            catalog.get(&asset_key).with_context(|| format!("Missing jigsaw model {path}"))
                .and_then(|file| super::jigsaw::load(&file.data)).map(|assets| assets.into_iter().map(|asset| {
                    let mut meshes = HashMap::new();
                    for (piece_index, piece) in asset.pieces.iter().enumerate() {
                        for &mesh in &piece.mesh_links { meshes.entry(mesh).or_insert((piece_index, false)); }
                        for &mesh in &piece.secondary_mesh_links { meshes.entry(mesh).or_insert((piece_index, true)); }
                    }
                    let model = Arc::new(JigsawModel { pieces: asset.pieces.clone(), adjacency: asset.adjacency.clone(), meshes });
                    (asset, model)
                }).collect::<Vec<_>>()).map_err(|error| format!("{error:#}"))
        });
        let assets = match result {
            Ok(assets) => assets,
            Err(error) => {
                errors.push(serde_json::json!({"entity": entity.name, "resource": path, "error": error}));
                continue;
            }
        };
        let matrix = scene::runtime_matrix(entity, objects);
        let ledge_grabbable = component.properties.iter().find(|p| p.name == "CanLedgeGrab")
            .and_then(|p| p.value.as_bool()).unwrap_or(true);
        let allow_nonoverlapping = super::jigsaw_overlap::load_key_scope(&component)?;
        for (asset, model) in assets {
            if !asset.collision_root_identity {
                errors.push(serde_json::json!({"entity": entity.name, "resource": path, "error": "Jigsaw collision must be bound at its scene graph root"}));
                continue;
            }
            let state = super::jigsaw_state::PaintState::load(&component, asset.pieces.len())
                .with_context(|| format!("Initial paint state for {}", entity.name))?;
            let start = collision.triangle_count();
            let binding = super::jigsaw_collision::Binding::install(asset, &state, &matrix, collision, |_| {
                let owner = *next_owner;
                *next_owner += 1;
                owner
            }).with_context(|| format!("Bind jigsaw collision for {}", entity.name))?;
            for (piece, owner) in binding.owners.iter().enumerate().filter_map(|(i, owner)| owner.map(|owner| (i, owner))) {
                let filter = state.filter(piece, 5).context("Invalid jigsaw piece collision state")?;
                for shape in collision.owner_shapes(owner).collect::<Vec<_>>() {
                    collision.set_simulation_filter(shape, filter)?;
                }
                collision.set_owner_ledge_grabbable(owner, ledge_grabbable);
                if hidden { collision.set_owner_in_world(owner, false)?; }
            }
            let appended = collision.triangle_count() - start;
            triangles += appended;
            convex_parts += asset.collision.convex.len();
            jigsaw_report.push(serde_json::json!({"entity": entity.name, "resource": path, "node": asset.node,
                "pieces": state.painted.len(), "painted": state.painted.iter().filter(|&&v| v).count(),
                "collision_pieces": binding.owners.iter().flatten().count(), "triangles": appended,
                "convex_parts": asset.collision.convex.len(), "start_hidden": hidden}));
            jigsaws.push(JigsawOwner {scene: scene_index, entity_link: entity.link_id.to_u32(), entity: entity.name.clone(), binding});
            jigsaw_paint.push(JigsawPaint {
                source: (scene_index, entity.link_id.to_u32()),
                // PC 0xaa0279/0xaa02fe initialize the previous percentage to zero.
                previous: 0.,
                model: model.clone(),
                exposed: JigsawPaint::visibility(model, state.painted.iter().copied())?,
                pieces: state,
                allow_nonoverlapping,
            });
        }
    }
    let ground = collision.ray_hit([spawn[0], spawn[1] + 1., spawn[2]], [0., -1., 0.], 20.);
    let ground = ground.map(|hit| {
        let body = owners.get(&hit.owner);
        let jigsaw = jigsaws.iter().find(|source| source.binding.owners.contains(&Some(hit.owner)));
        serde_json::json!({"position": hit.position, "normal": hit.normal, "distance": hit.distance,
            "entity": body.map(|owner| owner.entity.as_str()).or_else(|| jigsaw.map(|owner| owner.entity.as_str())),
            "body": body.map(|owner| owner.resource[owner.body].offset), "jigsaw": jigsaw.is_some()})
    });
    let report = serde_json::json!({"backend":"shared Box3D","source_bodies":owners.len(),"triangles":triangles,"convex_parts":convex_parts,
        "decoded_resources":cache.values().filter(|v|v.is_ok()).count(),"resource_errors":errors,"deferred_dynamic_entities":deferred_dynamic,
        "dynamic_bodies":dynamic_report,"jigsaws":jigsaw_report,
        "hidden_static_bodies":hidden_static_sources.len(),
        "selected_systems":cache.iter().filter_map(|(path,result)|result.as_ref().ok().map(|resource|
            serde_json::json!({"resource":path,"system_count":resource.system_count,"selected":resource.system.as_ref().map(|s|s.offset),
                "body_slots":resource.system.as_ref().map(|s|&s.system.bodies),
                "constraints":resource.system.as_ref().map(|s|&s.system.constraints),
                "actions":resource.system.as_ref().map(|s|&s.system.actions),
                "phantoms":resource.system.as_ref().map(|s|&s.system.phantoms),
                "active":resource.system.as_ref().map(|s|s.system.active)}))).collect::<Vec<_>>(),
        "scaled_entities":scaled_entities,"player_hull_admitted":true,"spawn_ground_query":ground,
        "player_movement_active":false,"solver_body_properties_applied":false,"placement_parity_verified":false});
    Ok(Chunk { report, owners, dynamic_sources, spin_targets, hidden_static_sources, jigsaws, jigsaw_paint })
}
