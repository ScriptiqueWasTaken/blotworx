//! PC scene-event integration using the shared entity, IO, Lua and Box3D
//! implementations. Unsupported world services stop at the owning delivery;
//! pending work is retained, never reported as successful gameplay.
use super::{
    actor_io::{Delivery, EventPayload, MapArrival, Outputs},
    actor_scripts::{CallbackContext, Scripts},
    assets::RuntimeEntity,
    em2_checkpoint,
};
use anyhow::{ensure, Context, Result};
use epic_mickey_lib_rs::scene_file::{Component, Property, SceneFile};
use std::collections::{HashMap, HashSet, VecDeque};

fn pc_register_channel(value: f32) -> f32 {
    let scaled = f64::from(value) * 255.;
    let packed = if (-2147483648.0..2147483648.0).contains(&scaled) {
        (scaled as i32) as u8
    } else { 0 }; // Low byte of the x87 integer-indefinite result.
    f32::from(packed) / 255.
}

struct SpinConfig {
    range: f32,
    stimulus: f32,
    period: f32,
    wait: f32,
    whiff_wait: f32,
    timeout: f32,
}

struct JigsawPaintRequest {
    owner: usize,
    painted: bool,
    instigator: Option<usize>,
    piece: Option<usize>,
}

#[derive(Clone, Debug)]
struct RotatorState {
    angle_deg: f32,
    target_deg: f32,
    max_speed: f32,
    axis: [f32; 3],
    base_rotation: [f32; 9],
    active: bool,
    disabled: bool,
}

impl RotatorState {
    fn from_entity(entity: &RuntimeEntity) -> Self {
        let comp = entity.components.iter().find(|c| c.class_name == "RotatorComponent");
        let max_speed = comp
            .and_then(|c| property(c, "MaxSpeed").or_else(|| property(c, "Max Speed")))
            .and_then(|v| v.as_f64())
            .map(|v| v as f32)
            .filter(|v| v.is_finite() && *v > 0.)
            .unwrap_or(90.0);
        let axis_idx = comp
            .and_then(|c| property(c, "Axis"))
            .and_then(|v| v.as_i64())
            .unwrap_or(1);
        let axis = match axis_idx {
            0 => [1., 0., 0.],
            2 => [0., 0., 1.],
            _ => [0., 1., 0.],
        };
        Self {
            angle_deg: 0.0,
            target_deg: 0.0,
            max_speed,
            axis,
            base_rotation: entity.runtime_rotation,
            active: false,
            disabled: false,
        }
    }

    fn rotation_matrix(&self) -> [f32; 9] {
        let rad = self.angle_deg.to_radians();
        let (s, c) = rad.sin_cos();
        let [ux, uy, uz] = self.axis;
        let t = 1.0 - c;
        let local = [
            t * ux * ux + c,      t * ux * uy - s * uz, t * ux * uz + s * uy,
            t * ux * uy + s * uz, t * uy * uy + c,      t * uy * uz - s * ux,
            t * ux * uz - s * uy, t * uy * uz + s * ux, t * uz * uz + c,
        ];
        let b = self.base_rotation;
        let mut out = [0.0; 9];
        for r in 0..3 {
            for col in 0..3 {
                out[r * 3 + col] =
                    b[r * 3] * local[col] + b[r * 3 + 1] * local[3 + col] + b[r * 3 + 2] * local[6 + col];
            }
        }
        out
    }
}
impl SpinConfig {
    fn load(settings: &std::collections::BTreeMap<String, String>) -> Result<Self> {
        // Retail Steam ConfigFiles.ini [DefaultAbilities_Spin].
        let value = |name: &str, default: f32| -> Result<f32> {
            let value = settings.get(&format!("MickeyAbilities_Spin_{name}"))
                .or_else(|| settings.get(&format!("DefaultAbilities_Spin_{name}")))
                .map(|value| value.parse::<f32>()).transpose()?.unwrap_or(default);
            ensure!(value.is_finite() && value >= 0., "Invalid Spin setting {name}");
            Ok(value)
        };
        Ok(Self { range: value("Range", 1.5)?, stimulus: value("SpinStim", 1.)?,
            period: value("StimRate", 0.25)?, wait: value("Wait", 0.66)?,
            whiff_wait: value("WhiffWait", 1.)?, timeout: value("TimeOut", 0.5)? })
    }
}

pub(super) fn spin_damage_component(components: &[Component]) -> Option<(&Component, &Component)> {
    let vulnerability = components.iter().find(|c| c.class_name == "VulnerabilityComponent")?;
    let health = components.iter().find(|c| c.class_name == "HealthComponent")?;
    ["Breakable Vulnerability", "Spin Vulnerability"].iter().any(|name| {
        property(vulnerability, name).and_then(|value| value.as_f64()).is_some_and(|value| value > 0.)
    }).then_some((vulnerability, health))
}

/// Entities eligible to be indexed for spin collision queries at scene load
/// (includes entities whose `Spin Vulnerability` starts at 0 and is enabled at
/// runtime via `SetVulnerability`, such as Yen Sid's Lab Fantasia Brooms).
pub(super) fn spin_target_eligible(components: &[Component]) -> bool {
    components.iter().any(|c| {
        matches!(c.class_name.as_str(), "VulnerabilityComponent" | "HealthComponent")
            || (c.class_name == "InputOutputComponent"
                && c.properties.iter().any(|p| p.value.to_string().contains("OnStimulus")))
    })
}

fn spin_stimulus_component(components: &[Component]) -> Option<&Component> {
    let vulnerability = components.iter().find(|c| c.class_name == "VulnerabilityComponent")?;
    ["Breakable Vulnerability", "Spin Vulnerability"].iter().any(|name| {
        property(vulnerability, name).and_then(|value| value.as_f64()).is_some_and(|value| value > 0.)
    }).then_some(vulnerability)
}

fn has_on_stimulus_io(components: &[Component]) -> bool {
    components.iter().any(|c| {
        c.class_name == "InputOutputComponent"
            && c.properties.iter().any(|p| p.value.to_string().contains("OnStimulus"))
    })
}
struct Volume {
    owner: usize,
    shape: usize,
    inside: bool,
    disabled: bool,
}
#[derive(Clone, Copy, serde::Serialize)]
struct PlayerSlot {
    enabled: bool,
    control_type: i32,
    entity: Option<usize>,
    revivable: bool,
}

#[derive(Clone, Copy)]
struct EntityTeleport {
    owner: usize,
    position: [f32; 3],
    rotation: [f32; 9],
}
/// PC SwapPlayer emits CE synchronously after clearing/replacing the slot.
/// Retain an unsupported event, including the old source identity, rather than
/// returning success to the original script before its listeners are wired.
#[derive(serde::Serialize)]
struct PlayerChange {
    event: u16,
    index: usize,
    old_entity: Option<usize>,
    new_entity: Option<usize>,
}
struct PcCameraReceiver<'a> {tracker:Option<&'a super::em2_camera_tracking::Owned>}
#[derive(Default)]
struct CameraResetWorld {snaps:[Option<f32>;5]}
impl super::em2_camera_yaw::World for CameraResetWorld {
    fn check_snap(&mut self,axis:usize,value:f32)->Result<()> {
        ensure!(axis<self.snaps.len()&&value.is_finite(),"Invalid camera reset snap");Ok(())
    }
    fn snap(&mut self,axis:usize,value:f32)->Result<()> {self.snaps[axis]=Some(value);Ok(())}
    fn target_live(&mut self,handle:u32)->Result<bool> {Ok(handle!=0)}
    fn yaw_constrained(&mut self)->Result<bool> {Ok(false)}
}
impl super::em2_camera_data::Receiver for PcCameraReceiver<'_> {
    fn check_dataset(&mut self,_:&super::em2_camera_profiles::Row)->Result<bool> {
        let tracker=self.tracker.context("PC camera-owned tracker is absent")?;
        Ok(tracker.reset_complete)
    }
    fn precision(&mut self)->Result<super::em2_camera_profiles::Precision> {
        Ok(super::em2_camera_profiles::Precision::Single)
    }
    fn subscribe_target(&mut self)->Result<()> {
        Ok(())
    }
}
pub struct Runtime {
    items: super::em2_items::State,
    settings: std::sync::Arc<std::collections::BTreeMap<String, String>>,
    checkpoint: em2_checkpoint::State,
    pending_level: Option<String>,
    pc_render_profiles:std::sync::Arc<std::sync::Mutex<super::render_profiles::Registry>>,
    pc_light_sources:super::d3d9_scene_lights::Registry,
    jigsaw_paint: HashMap<usize, super::scene_static_collision::JigsawPaint>,
    jigsaw_queries: u64,
    jigsaw_changes: u64,
    pending_jigsaw_paint: VecDeque<JigsawPaintRequest>,
    brush: Result<super::em2_brush::Brush, String>,
    pickups: super::em2_pickups::Pickups,
    pub entities: Vec<RuntimeEntity>,
    pub movies: super::movie::Requests,
    pub hud:super::em2_hud::State,
    abilities:super::em2_abilities::State,
    spin: super::spin::Lifecycle,
    spin_config: SpinConfig,
    spin_time_left: f32,
    spin_hit_owners: HashSet<usize>,
    spin_starts: u64,
    spin_damage_count: u64,
    last_spin_hit: Option<(String, i32)>,
    combat_health: HashMap<usize, super::health::Runtime>,
    script_clock: super::game_clock::ScriptClock,
    tools:super::em2_player_tools::State,
    child_links:Vec<(usize,usize,String)>,
    source_owners:HashMap<(usize,u32),usize>,
    drip_request_count:u64,last_drip_request:Option<serde_json::Value>,
    child_failures:HashMap<usize,Vec<String>>,
    previous_hidden:HashSet<usize>,
    pending_hide_hooks:Vec<(usize,bool)>,
    cameras:[super::camera_overrides::Controller;2],
    control_camera_frame: Option<super::nif_camera::Frame>,
    marker_camera: Option<(usize, Option<usize>)>,
    camera_manager:Option<super::em2_camera_manager::Manager>,
    pending_camera_clear:Option<super::em2_camera_reset::Pending>,
    follow_camera_snap:Option<[Option<f32>;5]>,
    player_constraints:super::player_constraints::State,
    guardians:super::guardians::State,
    camera_trackers:Vec<super::em2_camera_tracking::Owned>,
    templates:Option<std::sync::Arc<super::em2_children::Templates>>,
    named_fx:HashMap<(usize,String),usize>,
    pending_conversation:Option<usize>,
    fx_expiry:Vec<(usize,f32)>,
    maps:super::map_info::Volumes,
    quest_path:super::em2_quest_path::State,
    music:super::em2_music::Cache,
    level:super::em2_level_manager::Manager,
    sequences:super::em2_sequences::Catalog,
    dialogue_voice:Option<(u64,u32)>,
    dialogue_voices_posted:u64,
    igc:super::igc::Catalog,
    igc_sound_owners:HashMap<usize,Option<usize>>,
    igc_animation_owners:HashMap<usize,Option<usize>>,
    igc_animation_dispatches:u64,
    igc_dialogue_owners:HashMap<usize,Option<usize>>,igc_dialogue_requests:u64,last_igc_dialogue:Option<serde_json::Value>,
    igc_control_owners:HashMap<usize,[Option<usize>;3]>,
    igc_player_writes:VecDeque<super::em2_igc_control::PlayerWrite>,
    entity_teleports: VecDeque<EntityTeleport>,
    entity_teleports_applied: u64,
    igc_control_dispatches:u64,igc_control_writes_applied:u64,
    igc_origin_token:usize,
    gamebryo_cameras:super::gamebryo_camera::State,
    music_overrides:super::em2_music::Overrides,
    audio:super::em2_audio::Catalog,
    audio_posts:super::audio_post72::State,
    active_audio_effects: HashSet<usize>,
    scene_emitters: super::scene_particles::PcEmitters,
    spawns: super::em2_spawns::State,
    spline_followers: super::spline_follower_runtime::em2::State,
    hidden: HashSet<usize>,
    ids: HashMap<u32, usize>,
    queries: super::physics::Collision,
    volumes: Vec<Volume>,
    outputs: Outputs,
    pending: VecDeque<Delivery>,
    retained_commands: Vec<super::actor_scripts::Command>,
    player: usize,
    players: [PlayerSlot; 2],
    cutscene_input:super::em2_cutscene_input::State,
    game_state_events:super::em2_game_state_events::State,
    pending_ai_pause: Option<bool>,
    disabled_components: HashSet<(usize, usize)>,
    movement_input_disabled: HashSet<usize>,
    center_mouse_cursor: bool,
    source_keys: Vec<(usize,u32)>,
    removal_queue: VecDeque<usize>,
    retired: HashSet<usize>,
    pending_player_event: Option<PlayerChange>,
    player_events_delivered: u64,
    last_player_change: Option<PlayerChange>,
    entered: u64,
    exited: u64,
    callbacks: u64,
    map_arrival_published: bool,
    map_arrival_callbacks: [u64; 2],
    map_arrival_errors: Vec<String>,
    script_poses: super::em2_script_pose::State,
    floating_blocks: std::collections::BTreeMap<usize, ([f32; 3], bool)>,
    script_body_positions: std::collections::BTreeMap<usize, [f32; 3]>,
    floating_blocks_moving: bool,
    patrol: super::em2_patrol::State,
    patrol_motion: Vec<super::em2_patrol::Motion>,
    timers: super::em2_timers::Timers,
    game_random: super::game_random::Pc,
    feedback: super::script_feedback::Runtime,
    script_animation: VecDeque<(usize, &'static str)>,
    script_animation_applied: u64,
    script_animation_errors: Vec<String>,
    active_lifetimes: std::collections::BTreeSet<usize>,
    lifetime_writes: u64,
    lifetime_expirations: u64,
    pending_material_registers: std::collections::BTreeMap<(usize, usize), [Option<f32>; 4]>,
    material_alpha_writes: u64,
    material_alpha_draws: u64,
    skipped: u64,
    error: Option<String>,
    time: f32,
    source_errors: Vec<serde_json::Value>,
    disabled_usables:HashSet<usize>,
    usable_owners:Vec<usize>,
    uses_started:u64,
    last_usable:Option<usize>,
    pending_collision_retirements:VecDeque<(usize,u32)>,
    pending_collision_membership: VecDeque<((usize, u32), bool)>,
    collision_membership_bodies: u64,
    rotators: HashMap<usize, RotatorState>,
    whole_model_painted: HashMap<usize, bool>,
    pub paint_ammo: f32,
    pub paint_max: f32,
    pub thinner_ammo: f32,
    pub thinner_max: f32,
    user_edges_waiting: HashSet<usize>,
    nav_obstacles: HashSet<usize>,
    entity_velocities: HashMap<usize, [f32; 3]>,
    pending_gb_end: Vec<(usize, f32)>,
    playstyle_bias: i32,
    pub split_screen_requested: bool,
    pub split_horizontal: bool,
    pub display_banner: Option<(String, f32)>,
    pub credits_requested: bool,
    save_dir: Option<std::path::PathBuf>,
    save_slot: usize,
}

pub(super) struct LevelProgress {
    items: super::em2_items::Checkpoint,
    quest_path: super::em2_quest_path::State,
    abilities: [std::collections::BTreeMap<String, super::em2_abilities::AbilityInfo>; 2],
}
fn property<'a>(component: &'a Component, name: &str) -> Option<&'a serde_json::Value> {
    component
        .properties
        .iter()
        .find(|p| p.name == name)
        .map(|p| &p.value)
}
/// Brush hose attachment: the stream entity's position and scale with its emission axis
/// (BLOTWORX_EM2_HOSE_AXIS: x, y, z, -x, -y or -z; default z) pointing at the target.
fn hose_aim(transform: &[f32; 16], target: [f32; 3]) -> Option<[f32; 16]> {
    let origin = [transform[12], transform[13], transform[14]];
    let d = [target[0] - origin[0], target[1] - origin[1], target[2] - origin[2]];
    let len = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
    if !(len > 1e-4) { return None; }
    let f = [d[0] / len, d[1] / len, d[2] / len];
    let cross = |a: [f32; 3], b: [f32; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let norm = |v: [f32; 3]| { let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt(); [v[0] / l, v[1] / l, v[2] / l] };
    let up = if f[1].abs() > 0.99 { [1., 0., 0.] } else { [0., 1., 0.] };
    let side = norm(cross(up, f));
    let up = cross(f, side);
    let scale = (transform[8] * transform[8] + transform[9] * transform[9] + transform[10] * transform[10]).sqrt().max(1e-6);
    static AXIS: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let axis = AXIS.get_or_init(|| std::env::var("BLOTWORX_EM2_HOSE_AXIS").unwrap_or_else(|_| "z".into()));
    let neg = |v: [f32; 3]| [-v[0], -v[1], -v[2]];
    // Columns (x, y, z) so that the chosen local axis maps to the aim direction.
    let (x, y, z) = match axis.as_str() {
        "x" => (f, up, neg(side)), "-x" => (neg(f), up, side),
        "y" => (side, f, neg(up)), "-y" => (side, neg(f), up),
        "-z" => (neg(side), up, neg(f)), _ => (side, up, f),
    };
    let mut m = [0.; 16];
    for (c, v) in [x, y, z].into_iter().enumerate() { for r in 0..3 { m[c * 4 + r] = v[r] * scale; } }
    m[12] = origin[0]; m[13] = origin[1]; m[14] = origin[2]; m[15] = 1.;
    Some(m)
}
fn lifetime_remaining(entity: &RuntimeEntity) -> Option<f32> {
    entity.components.iter()
        .find(|component| component.class_name == "LifetimeComponent")
        .and_then(|component| property(component, "Lifetime"))
        .and_then(|value| value.as_f64())
        .map(|remaining| remaining as f32)
}
fn point(value: &serde_json::Value) -> Result<[f32; 3]> {
    let mut out = [0.; 3];
    for (i, key) in ["x", "y", "z"].iter().enumerate() {
        out[i] = value
            .get(*key)
            .and_then(|v| v.as_f64())
            .context("Invalid trigger size")? as f32;
    }
    ensure!(
        out.iter().all(|v| v.is_finite() && *v >= 0.),
        "Invalid trigger dimensions"
    );
    Ok(out)
}
pub(super) struct SceneEntities {
    entities: Vec<RuntimeEntity>,
    keys: Vec<(usize,u32)>,
    hidden: HashSet<usize>,
    pub(super) source_owners: HashMap<(usize,u32),usize>,
    prototypes: super::em2_spawns::Prototypes,
}

impl SceneEntities {
    pub(super) fn decode(scenes: &[SceneFile], names: &[String]) -> Result<Self> {
        ensure!(scenes.len()==names.len(), "Scene event source identities differ");
        let mut entities=Vec::new();
        let mut keys=Vec::new();
        let mut hidden=HashSet::new();
        let mut source_owners=HashMap::new();
        let mut ids=HashSet::new();
        let mut prototype_references = vec![HashSet::new(); scenes.len()];
        for (scene_index, source) in scenes.iter().enumerate() {
            let layers=super::actor_io::component_index(&source.objects);
            for entity in source.objects.iter().filter(|entity|source.scene.contains(&entity.link_id)) {
                let owner=entities.len();
                let id=entity.link_id.to_u32();
                if !ids.insert(id) {
                    log::debug!("Duplicate placed entity GUID {id:#x} in scene {} ({})", names[scene_index], entity.name);
                }
                let mut components=crate::render_support::scene::get_effective_components(entity,&source.objects);
                super::actor_io::inherit_connections(&mut components,&layers)?;
                for component in components.iter().filter(|component| component.class_name == "TemplateSpawnerComponent") {
                    prototype_references[scene_index].extend(super::spawn_selection::references(component, "Objects To Spawn")?);
                }
                let pose=crate::render_support::scene::get_entity_transform(entity,&source.objects);
                let matrix=crate::render_support::scene::runtime_matrix(entity,&source.objects);
                let rotation=std::array::from_fn(|i|pose.rotation[i/3][i%3]);
                let key=(scene_index,id);
                keys.push(key);
                source_owners.insert(key,owner);
                if super::em2_entity_startup::State::decode(entity.unknown,entity.unknown_em2).start_hidden {
                    hidden.insert(owner);
                }
                entities.push(RuntimeEntity {
                    authored_scale:pose.scale[0],authored_rotation:rotation,runtime_rotation:rotation,
                    model_asset:crate::render_support::scene::find_entity_nif_path_with_master(entity,&source.objects),
                    mesh_draws:HashMap::new(),jigsaw_asset:None,jigsaw_states:Vec::new(),
                    scene:names[scene_index].clone(),id,name:entity.name.clone(),transform:matrix,authored_transform:matrix,
                    components,draws:0..0,collision_parts:0..0,
                });
            }
        }
        let prototypes = super::em2_spawns::Prototypes::decode(scenes, prototype_references)?;
        Ok(Self {entities,keys,hidden,source_owners,prototypes})
    }
    pub(super) fn prepare_cameras(&self, files:&[epic_mickey_lib_rs::packfile::VirtualFile],
        targets:Vec<String>) -> super::gamebryo_camera::State {
        super::gamebryo_camera::State::load(&self.entities,files,targets.into_iter())
    }
}

fn entity_groups(entity:&RuntimeEntity) -> Result<Vec<String>> {
    let mut result=Vec::new();
    for component in entity.components.iter().filter(|c|c.class_name=="InputOutputComponent") {
        if let Some(groups)=property(component,"EntityGroups") {
            for group in groups.as_array().context("Invalid entity groups")? {
                let name=group.as_str().context("Invalid entity group name")?;
                if !name.is_empty() { result.push(name.into()); }
            }
        }
    }
    Ok(result)
}

impl Runtime {
    fn jigsaw_placements(
        source_owners: &HashMap<(usize, u32), usize>,
        placements: Vec<super::scene_static_collision::JigsawPaint>,
    ) -> Result<HashMap<usize, super::scene_static_collision::JigsawPaint>> {
        let mut states = HashMap::with_capacity(placements.len());
        for placement in placements {
            let owner = *source_owners.get(&placement.source).context("Missing jigsaw placement owner")?;
            ensure!(states.insert(owner, placement).is_none(), "Multiple root jigsaws assigned to one component");
        }
        Ok(states)
    }
    fn resolve_igc_entity_binding(&self,name:&str,binding:[u32;2])->Result<Option<usize>> {
        if binding[1]==u32::MAX || name.is_empty(){return Ok(None);}
        let hash=super::named_effects::lookup_hash(name)?;
        if hash==super::named_effects::lookup_hash("PLAYER_MICKEY")? {return Ok(self.players[0].entity);}
        if hash==super::named_effects::lookup_hash("PLAYER_OSWALD")? {return Ok(self.players[1].entity);}
        let lookup = name.rsplit(':').next().unwrap_or(name);
        let owner = self.entities.iter().enumerate()
            .find(|(o,e)| (e.name == name || e.name == lookup) && !self.retired.contains(o))
            .map(|(o,_)| o);
        Ok(owner)
    }
    /// PC b2fd60 binds roles before considering an overloaded parameter.
    /// Retain package scene and cleanup handles rather than
    /// reselecting a player when the timed sound event fires.
    fn bind_igc_sound_owners(&mut self)->Result<()> {
        let mut owners=HashMap::new();let mut controls=HashMap::new();let mut animations=HashMap::new();let mut dialogues=HashMap::new();
        for event in self.igc.prepared_scenes()?.flat_map(|scene|&scene.hooks).flat_map(|h|&h.events) {
            if let Some(dialogue)=&event.dialogue {
                let name=event.strings.get(&0x38).context("IGC dialogue owner string is absent")?;
                dialogues.insert(event.meta.offset,self.resolve_igc_entity_binding(name,dialogue.entity_binding)?);
            }
            if let Some(animation)=&event.gamebryo_animation {
                let name=event.strings.get(&0x38).context("IGC Gamebryo owner string is absent")?;
                animations.insert(event.meta.offset,self.resolve_igc_entity_binding(name,animation.entity_binding)?);
            }
            if let Some(animation)=&event.animation {
                let name=event.strings.get(&0x38).context("IGC animation owner string is absent")?;
                animations.insert(event.meta.offset,self.resolve_igc_entity_binding(name,animation.bindings[0])?);
            }
            let Some(sound)=&event.sound else{continue};
            if !matches!(sound.mode,0|2|3|5){continue;}
            let name=event.strings.get(&0x38).context("IGC sound entity string is absent")?;
            let owner=self.resolve_igc_entity_binding(name,sound.entity_binding)?;
            owners.insert(event.meta.offset,owner);
        }
        for control in self.igc.prepared_scenes()?.flat_map(|scene|&scene.hooks).flat_map(|h|&h.controls) {
            let mut bound=[None;3];
            for (i,offset) in [4,28,52].into_iter().enumerate() {
                bound[i]=self.resolve_igc_entity_binding(control.strings.get(&offset).context("IGC control entity string is absent")?,control.bindings[i])?;
            }
            controls.insert(control.offset,bound);
        }
        self.igc_sound_owners=owners;self.igc_control_owners=controls;self.igc_animation_owners=animations;self.igc_dialogue_owners=dialogues;Ok(())
    }
    fn dispatch_igc_control(&mut self,control:&super::igc::EntityControl)->Result<()> {
        use super::em2_igc_control::{Operation,PlayerWrite};
        let operations=super::em2_igc_control::operations(control.flags,control.values);
        if operations.is_empty(){return Ok(());}
        let owner=self.igc_control_owners.get(&control.offset).context("IGC control entities were not bound")?[0];
        let Some(owner)=owner.filter(|o|!self.retired.contains(o)) else{return Ok(())};
        if owner != self.player {
            for operation in &operations {
                if let Operation::Location(options) = operation {
                    let rot = super::em2_igc_control::rotation(control.rotation, self.entities[owner].runtime_rotation, options[2])?;
                    let entity = &mut self.entities[owner];
                    entity.runtime_rotation = rot;
                    entity.transform = super::render_transform::from_entity(rot, control.position, entity.authored_scale);
                }
            }
            self.igc_control_dispatches+=1;
            return Ok(());
        }
        let mut rotation=None;
        for operation in &operations {
            if let Operation::Location(options) = operation {
                rotation=Some(super::em2_igc_control::rotation(control.rotation,self.entities[owner].runtime_rotation,options[2])?);
            }
        }
        for operation in operations {
            match operation {
                Operation::Motion(enabled)=>self.igc_player_writes.push_back(PlayerWrite::Motion(enabled)),
                Operation::Location(options)=>{
                    let rotation=rotation.context("IGC teleport rotation was not prepared")?;
                    self.igc_player_writes.push_back(PlayerWrite::Pose {position:control.position,rotation,ground_snap:options[0]});
                },
                Operation::AnimationCulling(enabled)=>self.igc_player_writes.push_back(PlayerWrite::AnimationCulling(enabled)),
                _=>{}
            }
        }
        self.igc_control_dispatches+=1;Ok(())
    }
    pub fn apply_playtest_igc_controls(&mut self,mut apply:impl FnMut(super::em2_igc_control::PlayerWrite)->Result<Option<[f32;3]>>)->Result<usize> {
        let mut applied=0;
        while let Some(write)=self.igc_player_writes.front().cloned() {
            let position=match apply(write.clone()) {Ok(position)=>position,Err(error)=>{self.error.get_or_insert_with(||format!("IGC player control publication: {error:#}"));return Err(error);}};
            if let super::em2_igc_control::PlayerWrite::Pose{rotation,..}=write {
                let position=position.context("IGC pose publication returned no final location")?;
                let entity=&mut self.entities[self.player];entity.runtime_rotation=rotation;
                entity.transform=super::render_transform::from_entity(rotation,position,entity.authored_scale);
            }
            self.igc_player_writes.pop_front();self.igc_control_writes_applied+=1;applied+=1;
        }Ok(applied)
    }

    pub(super) fn apply_entity_teleports(&mut self, mut ground: impl FnMut([f32; 3]) -> Result<[f32; 3]>) -> Result<()> {
        while let Some(warp) = self.entity_teleports.front().copied() {
            if !self.retired.contains(&warp.owner) {
                let position = ground(warp.position)?;
                self.script_poses.teleport(&mut self.entities, warp.owner, position, warp.rotation, true)?;
                self.entity_teleports_applied += 1;
            }
            self.entity_teleports.pop_front();
        }
        Ok(())
    }
    /// Explicit shared-controller playtest publication; native transform
    /// notifications and authored EM2 motion lifecycle remain separate.
    pub fn source_description(&self,scene:usize,id:u32)->serde_json::Value {
        self.source_owners.get(&(scene,id)).map(|&owner|{
            let e=&self.entities[owner];
            let models=e.components.iter().flat_map(|c|&c.properties).filter(|p|p.name.to_ascii_lowercase().contains("nif")&&p.value.is_string()).map(|p|p.value.clone()).collect::<Vec<_>>();
            serde_json::json!({"name":e.name,"models":models})
        }).unwrap_or(serde_json::Value::Null)
    }
    fn dispatch_igc(&mut self,hook:&super::igc::Hook,control:Option<&super::igc::EntityControl>,event:Option<&super::igc::Event>)->Result<()> {
        if let Some(control)=control {
            return self.dispatch_igc_control(control).with_context(||format!("IGC control {}",hook.meta.name));
        }
        let event=event.context("IGC dispatch has no payload")?;
        if let Some(particle) = &event.particle {
            ensure!(particle.emitters.is_empty() || particle.flags==0,
                "IGC particle event {} requires a live emitter owner (flags {:#x})", event.meta.name, particle.flags);
            return Ok(());
        }
        if let Some(animation)=&event.animation {
            use super::em2_igc_animation::Operation;
            let offsets=[0x50,0x64,0x78,0x8c,0xa0];
            let valid=std::array::from_fn(|i|animation.bindings[i+1][1]!=u32::MAX&&event.strings.get(&offsets[i]).is_some_and(|s|!s.is_empty()));
            let operations=super::em2_igc_animation::operations(animation.flags,valid);
            if operations.is_empty(){return Ok(());}
            let owner=self.igc_animation_owners.get(&event.meta.offset).context("IGC animation owner was not bound")?;
            let Some(owner)=owner.filter(|o|!self.retired.contains(o)) else{return Ok(())};
            if owner == self.player {
                for operation in operations {
                    match operation {
                        Operation::Event => {
                            if let Some(ev) = event.strings.get(&0x78) {
                                self.igc_player_writes.push_back(super::em2_igc_control::PlayerWrite::AnimationEvent(ev.clone()));
                            }
                        }
                        Operation::Link => {
                            if let (Some(res), Some(node)) = (event.strings.get(&0x64), event.strings.get(&0x50)) {
                                self.igc_player_writes.push_back(super::em2_igc_control::PlayerWrite::AnimationClip{resource:res.clone(),node:node.clone()});
                            }
                        }
                        _ => {}
                    }
                }
            }
            self.igc_animation_dispatches+=1;return Ok(());
        }
        if let Some(sound)=&event.sound {
            // Original PC af24c0: six operations, all other modes have no
            // effects. Posting/state changes are asynchronous queue ingress.
            match sound.mode {
                0=>{
                    let owner=self.igc_sound_owners.get(&event.meta.offset).context("IGC sound entity was not bound before playback")?;
                    if let Some(owner)=owner.filter(|o|!self.retired.contains(o)) {
                        if let Some(ev_name) = event.strings.get(&0x50) {
                            let _ = self.audio_posts.post(&self.audio,owner,ev_name);
                        }
                    }
                },
                1=>{
                    if let (Some(g), Some(s)) = (event.strings.get(&0x50), event.strings.get(&0x64)) {
                        if let (Ok(group), Ok(state)) = (super::em2_audio::event_id(g), super::em2_audio::event_id(s)) {
                            self.audio_posts.set_state(group,state);
                        }
                    }
                },
                _=>{},
            }
            return Ok(());
        }
        if let Some(system)=&event.system_control {
            if system.flags&1!=0 {self.hud.start_in(system.duration,false)?;}
            else if system.flags&2!=0 {self.hud.start_in(system.duration,true)?;}
            else if system.flags&4!=0 {self.hud.start_out(system.duration)?;}
            return Ok(());
        }
        if let Some(camera)=&event.camera {
            // af27a0 has no effects when none of its five operation bits is set.
            if camera.flags&31==0{return Ok(());}
            if camera.flags&1==0&&camera.flags&2!=0 {
                return self.gamebryo_cameras.release_igc(camera.duration, camera.transition);
            }
            let Some(name)=event.strings.get(&0x38) else { return Ok(()); };
            let Some(owner)=self.entities.iter().position(|e|e.name==*name).filter(|o|!self.retired.contains(o)) else {
                return Ok(());
            };
            if camera.flags&1!=0 {
                return self.gamebryo_cameras.select_immediate(owner);
            }
            if camera.flags&2==0&&camera.flags&4!=0 {
                if let Some(seq) = event.strings.get(&0x68) {
                    return self.gamebryo_cameras.request(owner, seq);
                }
            }
            return Ok(());
        }
        if let Some(animation)=&event.gamebryo_animation {
            if animation.mode>2 {return Ok(());}
            let owner=*self.igc_animation_owners.get(&event.meta.offset).context("IGC Gamebryo owner was not bound")?;
            let Some(owner)=owner.filter(|owner|!self.retired.contains(owner))else{return Ok(())};
            if animation.mode==0 {
                if let Some(name) = event.strings.get(&0x50).filter(|s| !s.is_empty()) {
                    let _ = self.gamebryo_cameras.request(owner, name);
                }
            }
            return Ok(());
        }
        Ok(())
    }
    fn advance_igc(&mut self,delta:f32,execution:&mut Scripts,registry:&mut Scripts,globals:&mut super::em2_global_state::State)->Result<()> {
        let mut catalog=std::mem::take(&mut self.igc);
        let result=catalog.advance_playtest(delta,|hook,control,event|{
            if control.is_none() {if let Some(event)=event {if let Some(_callback)=&event.lua {
                let source=event.strings.get(&0x38).context("IGC Lua callback string is absent")?;
                let origin=self.igc_origin_token;
                execution.with_world_host(
                    |lua,name,args|self.call_native(lua,name,args,registry,globals),
                    |execution|{execution.invoke_igc_callback(source,origin)?;Ok(())},
                )?;
                return Ok(());
            }}}
            if control.is_none() {if let Some(event)=event {if let Some(dialogue)=&event.dialogue {
                // PC af6090 treats selectors as unsigned, routes0/1/2, and
                // ignores all others. GetPlayer returns slots without enabled filtering.
                if dialogue.selector>2{return Ok(());}
                let owner=*self.igc_dialogue_owners.get(&event.meta.offset).context("IGC dialogue marker was not bound")?;
                let name=event.strings.get(&0x50).context("IGC dialogue sequence name is absent")?;
                let context=match dialogue.selector{1=>self.players[0].entity,2=>self.players[1].entity,_=>None};
                let index=context.and_then(|owner|self.players.iter().position(|p|p.entity==Some(owner)));
                let admitted=self.sequences.prepare(owner,Some(name),context,index,globals,false)?;
                let presented=if admitted {
                    let presented=self.sequences.present_prepared(globals,|source,owner|execution.schedule_story_source(source,owner))?;
                    ensure!(presented,"IGC dialogue admitted but native/playtest presentation is unavailable");presented
                }else{false};
                self.igc_dialogue_requests+=1;
                self.last_igc_dialogue=Some(serde_json::json!({"owner":owner,"name":name,"selector":dialogue.selector,"context":context,"admitted":admitted,"presented":presented,
                    "presentation":"Dialogue sent to the PC HUD bridge."}));
                return Ok(());
            }}}
            self.dispatch_igc(hook,control,event)
        });
        self.igc=catalog;
        let Some(flags) = result? else { return Ok(()) };
        // PC af5740 -> af5d50 dispatches release-one for bit 1, with
        // precedence over release-all for bit 2, before Play_IGCState_Off.
        for (index, player) in self.players.iter().enumerate() {
            if player.entity.is_none() { continue; }
            let releases = if flags & 2 != 0 { 1 } else if flags & 4 != 0 {
                self.cutscene_input.slots[index].count
            } else { 0 };
            for _ in 0..releases { self.cutscene_input.apply(index, false)?; }
        }
        if let Some(owner) = self.players[0].entity {
            self.audio_posts.post(&self.audio, owner, "Play_IGCState_Off")?;
        }
        Ok(())
    }
    pub fn playtest_player_source(&self)->(usize,u32){self.source_keys[self.player]}
    pub fn bind_gamebryo_draw(&mut self,scene:usize,entity:u32,path:&str,draw:usize,mesh:&crate::render_support::scene::CachedNifMesh)->Result<()> {
        let Some(&owner)=self.source_owners.get(&(scene,entity))else{return Ok(())};
        self.gamebryo_cameras.bind_draw(owner,path,draw,mesh)
    }
    pub fn apply_gamebryo_models(&mut self,draws:&mut [crate::render_support::viewport3d::GpuDrawCommand])->Result<()> {
        self.gamebryo_cameras.apply_models(&self.entities,draws).context("Gamebryo model pose publication")
    }
    pub fn playtest_camera_frame(&self, follow: impl Fn() -> Result<super::nif_camera::Frame>) -> Result<Option<super::nif_camera::Frame>> {
        let frame = self.gamebryo_cameras.presentation_frame(self.control_camera_frame, &follow)?;
        let frame = if frame.is_none() && self.feedback.angles() != [0.; 2] { Some(follow()?) } else { frame };
        Ok(frame.map(|frame| self.feedback.apply(frame)))
    }
    pub(super) fn rumble_remaining(&self) -> [f32; 4] { self.feedback.rumble_remaining }
    fn sample_control_camera(&self) -> Result<Option<super::nif_camera::Frame>> {
        let Some(point) = self.cameras[0].control_point else { return Ok(None) };
        let live = |owner| !self.retired.contains(&owner);
        let target = if let Some(target) = point.look_at.filter(|&owner| live(owner)) {
            self.entity_position(target)
        } else if point.track_player {
            // PC f1ae70 substitutes the controller's tracker. Sample the
            // registered tracker offset on its live player transform.
            self.camera_trackers.iter().find(|tracker| tracker.binding.slot == 0 && live(tracker.target))
                .map(|tracker| {
                    let target = &self.entities[tracker.target];
                    tracker.parameters.current_point(target.transform[12..15].try_into()?, target.runtime_rotation,
                        None, super::pc_float::Precision::Extended).map(|(point, _)| point)
                }).transpose()?
        } else { None };
        self.sample_entity_camera(point.source, target)
    }
    fn sample_entity_camera(&self, source: usize, target: Option<[f32; 3]>) -> Result<Option<super::nif_camera::Frame>> {
        use super::nif_camera::{Frame, Projection};
        let Some(lens) = self.camera_manager.as_ref().map(|manager| &manager.lens) else { return Ok(None) };
        let Some(aspect) = lens.aspect else { return Ok(None) };
        let Some(owner) = self.entities.get(source).filter(|_| !self.retired.contains(&source)) else { return Ok(None) };
        let source_fov = owner.components.iter().find(|component| component.class_name == "JPSCameraComponent")
            .and_then(|component| property(component, "Field of View")).and_then(|value| value.as_f64())
            .map_or(lens.current_fov, |fov| fov as f32);
        let top = (source_fov.to_radians() * 0.5).tan();
        let right = top * aspect;
        let projection = Projection {frustum: [-right, right, top, -top, lens.near, lens.far],
            orthographic: false, field_of_view: source_fov};
        let mut frame = Frame::from_entity(owner.runtime_rotation, owner.transform[12..15].try_into()?, projection)?;
        if let Some(target) = target { frame.look_at(target)?; }
        frame.projection()?;
        Ok(Some(frame))
    }
    pub fn camera_source(&self,scene:usize,id:u32)->bool {self.source_owners.get(&(scene,id)).is_some_and(|&owner|self.gamebryo_cameras.contains(owner))}

    pub fn playtest_use_target(&self,position:[f32;3])->Result<Option<usize>> {
        if self.error.is_some() || !self.players[0].enabled || !self.abilities.basic_enabled(self.player,"Use")? {return Ok(None);}
        let mut selected=super::usable_selection::Selection::default();
        for &owner in &self.usable_owners {
            let entity=&self.entities[owner];
            if self.hidden.contains(&owner)||self.retired.contains(&owner)||self.disabled_usables.contains(&owner){continue;}
            let Some(component)=entity.components.iter().find(|c|c.class_name=="UsableComponent") else{continue};
            let properties=super::em2_usable::Properties::read(component)?;
            if !properties.allows_player(Some(0)) || self.sequences.blocks_playtest_input()&&!properties.during_conversation {continue;}
            selected.consider(position,owner,[entity.transform[12],entity.transform[13],entity.transform[14]],properties.radius);
        }
        Ok(selected.owner())
    }
    pub fn playtest_use_prompt(&self, position: [f32; 3]) -> Option<[f32; 3]> {
        if self.playtest_input_restricted() || self.playtest_dialogue_blocks_input() {
            return None;
        }
        let target = self.playtest_use_target(position).ok().flatten()?;
        let entity = &self.entities[target];
        let offset = entity.components.iter().find(|component| component.class_name == "UsableComponent")
            .and_then(|component| property(component, "UsableEffectOffset"))
            .and_then(crate::render_support::scene::parse_point3)
            .unwrap_or([0., 2., 0.25]);
        Some(std::array::from_fn(|i| entity.transform[12 + i] + offset[i]))
    }

    fn immediate_use_supported(entity: &RuntimeEntity) -> bool {
        entity.components.iter().all(|component| matches!(component.class_name.as_str(),
            "JPSTransformationComponent" | "InputOutputComponent" | "UsableComponent" | "ChildComponent" | "FXComponent"))
            && entity.components.iter().find(|component| component.class_name == "UsableComponent")
                .is_some_and(|component| property(component, "UseDelay").is_none_or(|value| value.as_f64() == Some(0.)))
    }

    /// Immediate marker-use phase in explicit shared playtests. Physical grabs,
    /// delayed use, cooperative actions and native feedback/release events still
    /// need their owners. Admit authored IO, never substitute a story outcome.
    pub fn try_playtest_use(&mut self,position:[f32;3],time:f32)->Result<bool> {
        let Some(owner)=self.playtest_use_target(position)? else{return Ok(false)};
        ensure!(time.is_finite()&&time>=self.time,"Invalid use-event time");
        let entity=&self.entities[owner];
        let usable=entity.components.iter().find(|c|c.class_name=="UsableComponent").unwrap();
        let once=property(usable,"UsableOnce").map(|v|v.as_bool().context("Invalid usable-once flag")).transpose()?.unwrap_or(false);
        log::info!("EM2 use: {}",self.entities[owner].name);
        self.outputs.emit(owner,"OnUse",self.player,time);
        if self.entities[owner].components.iter().any(|c|c.class_name=="ConversationComponent") {self.pending_conversation=Some(owner);}
        if once{self.disabled_usables.insert(owner);}
        self.uses_started+=1;self.last_usable=Some(owner);Ok(true)
    }
    pub fn playtest_player_matrix(&self)->[f32;16] {
        let e=&self.entities[self.player];super::render_transform::from_entity(e.runtime_rotation,self.player_position(),1.)
    }
    pub fn playtest_matrix_for(&self, position: [f32; 3], yaw: f32) -> [f32; 16] {
        self.entities[self.player].controller_matrix(position, yaw)
    }
    pub fn publish_playtest_player_pose(&mut self,position:[f32;3],yaw:f32)->Result<()> {
        ensure!(position.iter().all(|v|v.is_finite())&&yaw.is_finite(),"Nonfinite playtest player pose");
        self.entities[self.player].set_controller_pose(position,yaw);Ok(())
    }
    pub fn enable_playtest_dialogue(&mut self,root:&std::path::Path,language:&str)->Result<()> {self.sequences.enable_playtest(root,language)?;self.igc.enable_playtest();Ok(())}
    pub(super) fn active_dialogue_line(&self) -> Option<(u64, &super::em2_dialogue::Line, bool)> {
        self.sequences.active_line()
    }
    pub fn playtest_dialogue_blocks_input(&self)->bool {self.sequences.blocks_playtest_input()}
    pub fn answer_playtest_dialogue(&mut self,answer:usize,globals:&mut super::em2_global_state::State,scripts:&mut Scripts)->Result<()> {self.sequences.answer_playtest(answer,globals,|source,owner|scripts.schedule_story_source(source,owner))}
    pub fn draw_playtest_dialogue(&mut self,ui:&egui::Ui,pad_edges:u16,globals:&mut super::em2_global_state::State,scripts:&mut Scripts) {
        if let Err(error)=self.sequences.draw_playtest(ui,pad_edges,globals,|source,owner|scripts.schedule_story_source(source,owner)){self.error.get_or_insert_with(||format!("Dialogue presentation: {error:#}"));}
    }
    /// An animation clip's sound trigger, posted on the actor's own entity like the game does.
    pub fn post_actor_sound(&mut self,scene:usize,entity:u32,name:&str)->Result<()> {
        let Some(&owner)=self.source_owners.get(&(scene,entity)) else {return Ok(())};
        if self.retired.contains(&owner) {return Ok(());}
        self.audio_posts.post(&self.audio,owner,name)?;Ok(())
    }
    /// Queued audio commands for the EM2 playback layer, and the bank files they refer to.
    pub fn take_audio(&mut self)->Vec<super::audio_post72::Pending> {
        use super::audio_post72::Pending;
        let voice=self.sequences.active_voice();
        if voice.map(|(serial,_,_)|serial)!=self.dialogue_voice.map(|(serial,_)|serial) {
            if let Some((_,playing_id))=self.dialogue_voice.take() {
                if playing_id!=0 {
                    self.audio_posts.push(Pending::Stop {owner:None,playing_id:Some(playing_id),event:None});
                }
            }
            if let Some((serial,owner,key))=voice {
                // SequencePlayer::PlayDialogSoundEvent prefixes the authored
                // dialogue audio key with Play_ before dispatch to the VO bus.
                let name=format!("Play_{key}");
                let id=self.audio_posts.post(&self.audio,owner,&name).unwrap_or_else(|error| {
                    log::debug!("EM2 dialogue voice {name}: {error:#}");
                    0
                });
                if id!=0 {self.dialogue_voices_posted+=1;}
                self.dialogue_voice=Some((serial,id));
            }
        }
        self.audio_posts.drain()
    }
    /// Raw dump of every JPSLightComponent (BLOTWORX_LIGHT_DUMP=path): name, position and all properties.
    /// BLOTWORX_ENTITY_DUMP=path;filter: every live entity whose name contains the filter
    /// (case-insensitive), with all components and properties. Investigation aid.
    pub fn dump_entities(&self,spec:&str) {
        let (path,filter)=spec.split_once(';').unwrap_or((spec,""));
        let filter=filter.to_ascii_lowercase();
        let rows:Vec<_>=self.entities.iter().enumerate()
            .filter(|(owner,e)|!self.retired.contains(owner)&&e.name.to_ascii_lowercase().contains(&filter))
            .map(|(owner,e)|serde_json::json!({"owner":owner,"entity":e.name,"id":e.id,"model":e.model_asset,"hidden":self.hidden.contains(&owner),
                "position":&e.transform[12..15],"components":e.components.iter().map(|c|serde_json::json!({"class":c.class_name,
                "properties":c.properties.iter().map(|p|(p.name.clone(),p.value.clone())).collect::<serde_json::Map<_,_>>()})).collect::<Vec<_>>()})).collect();
        let _=std::fs::write(path,serde_json::to_string_pretty(&rows).unwrap_or_default());
    }
    pub fn dump_lights(&self,path:&std::path::Path) {
        let rows:Vec<_>=self.entities.iter().enumerate().filter(|(owner,_)|!self.retired.contains(owner)).flat_map(|(_,e)|e.components.iter().filter(|c|c.class_name=="JPSLightComponent"||c.class_name=="JPSLightBakingComponent"||c.class_name=="RenderSceneEffectsComponent").map(move |c|serde_json::json!({
            "entity":e.name,"class":c.class_name,"position":&e.transform[12..15],
            "properties":c.properties.iter().map(|p|(p.name.clone(),p.value.clone())).collect::<serde_json::Map<_,_>>()}))).collect();
        let _=std::fs::write(path,serde_json::to_string_pretty(&rows).unwrap_or_default());
    }
    /// The runtime SH light list (360 0x827a34f8 / 0x8279ffc8): every JPSLightBakingComponent with
    /// GenerateRuntimeLight, in registration order. Raycasts stay off (the 360 only reads the raycast
    /// flag when a global switch is set). Invalid sources give an empty list plus the error text.
    pub fn sh_light_records(&mut self)->(Vec<std::sync::Arc<super::d3d9_sh::LightRecord>>,Option<String>) {
        match self.pc_light_sources.records(super::pc_float::Precision::Extended,false) {
            Ok(rows)=>(rows.into_iter().map(|(_,record)|record).collect(),None),
            Err(error)=>(Vec::new(),Some(format!("{error:#}"))),
        }
    }
    pub fn pc_direct_lights(&self)->std::sync::Arc<[super::d3d9_scene_lights::Direct]> {
        self.pc_light_sources.direct.clone()
    }
    pub fn audio_bank_files(&self)->Vec<std::path::PathBuf> {self.audio.bank_files()}
    pub(super) fn begin_stream_preparation(&mut self) -> Option<super::em2_level_manager::StreamRequest> {
        self.level.request_stream()
    }
    pub(super) fn finish_stream_preparation(&mut self, serial: u64, result: Result<Vec<super::em2_level_manager::PreparedResource>>) {
        self.level.finish_preparation(serial, result);
    }
    pub(super) fn accepts_stream_preparation(&self, serial: u64) -> bool {
        self.level.accepts_preparation(serial)
    }
    pub(super) fn admit_stream_bank(&mut self, path: &str, bank: super::em2_audio::PreparedBank) -> bool {
        self.level.active_resource_requested(path) && self.audio.admit(bank)
    }
    pub(super) fn mark_stream_published(&mut self,serial:u64) { self.level.publish_stream(serial); }

    pub(super) fn stream_camera_targets(&self) -> Vec<String> { self.igc.camera_targets().collect() }

    pub(super) fn validate_stream_entities(&self, batch:&SceneEntities, outgoing:&HashSet<usize>) -> Result<()> {
        for entity in &batch.entities {
            ensure!(self.ids.get(&entity.id).is_none_or(|&owner|outgoing.contains(&self.source_keys[owner].0)),
                "Streamed entity {} overlaps a retained placement {:#x}",entity.name,entity.id);
            entity_groups(entity)?;
        }
        Ok(())
    }

    pub(super) fn retire_stream_owners(&mut self, outgoing:&HashSet<usize>, scripts:&mut Scripts) -> Result<()> {
        ensure!(self.players.iter().filter_map(|player|player.entity).all(|owner|!outgoing.contains(&self.source_keys[owner].0)),
            "Streaming would retire an active player owner");
        self.removal_queue.extend(self.source_keys.iter().enumerate().filter_map(|(owner,(scene,_))|
            (outgoing.contains(scene) && !self.retired.contains(&owner)).then_some(owner)));
        self.spawns.prototypes.retire(outgoing);
        self.flush_removals(scripts)
    }

    pub(super) fn install_stream_entities(&mut self, batch:SceneEntities, graph:&super::em2_children::Graph,
        cameras:super::gamebryo_camera::State, files:&[epic_mickey_lib_rs::packfile::VirtualFile],
        jigsaw_paint:Vec<super::scene_static_collision::JigsawPaint>,
        scene_base:usize,draw_base:usize,scripts:&mut Scripts,globals:&mut super::em2_global_state::State) -> Result<usize> {
        let base=self.entities.len();
        let SceneEntities {entities,keys,hidden,prototypes,..}=batch;
        self.spawns.prototypes.append(prototypes, scene_base);
        let count=entities.len();
        for (index,(entity,(scene,id))) in entities.iter().zip(keys).enumerate() {
            let owner=base+index;
            let key=(scene+scene_base,id);
            scripts.register_entity(owner,&entity.name,&entity_groups(entity)?)?;
            self.source_owners.insert(key,owner);
            self.source_keys.push(key);
            self.ids.insert(id,owner);
            if hidden.contains(&index) { self.hidden.insert(owner); }
            if lifetime_remaining(entity).is_some_and(|value|value>0.) { self.active_lifetimes.insert(owner); }
            if entity.components.iter().any(|c| c.class_name=="UsableComponent") { self.usable_owners.push(owner); }
            let human=entity.components.iter().any(|c|matches!(c.class_name.as_str(),"BasicPlayerControllerComponent"|"MickeyPlayerControllerComponent"));
            let ai=entity.components.iter().any(|c|c.class_name=="AIAbilitiesControllerComponent");
            if human || ai { self.abilities.register(owner,human,ai,!entity.components.iter().any(|c|c.class_name=="MickeyPlayerControllerComponent"))?; }
        }
        self.scene_emitters.admit(base, &entities, files);
        self.entities.extend(entities);
        self.jigsaw_paint.extend(Self::jigsaw_placements(&self.source_owners, jigsaw_paint)?);
        self.timers.admit(&self.entities[base..], base, &mut self.game_random);
        self.spline_followers.admit(base, &self.entities[base..]);
        self.install_children_at(graph,scene_base)?;
        self.gamebryo_cameras.append(cameras,base,draw_base);
        self.igc.admit(files);
        self.sequences.admit(&self.entities[base..],base,files)?;
        Self::prepare_prefabs(&self.entities[base..],base,scripts,&mut self.source_errors)?;
        let layer=self.entities[self.player].components.iter().find(|c|c.class_name=="PhysicsRigidBodyCharacterComponent")
            .and_then(|c|property(c,"Collision Layer")).and_then(|v|v.as_u64()).context("Player collision layer missing")?;
        Self::admit_triggers(&mut self.queries,&self.entities[base..],base,layer,&mut self.volumes,&mut self.source_errors);
        self.pickups.admit(&self.entities[base..], base, &mut self.source_errors);
        for file in files.iter().filter(|file|file.path.to_ascii_lowercase().ends_with(".lua")) {
            scripts.import_source(&file.path,&file.data)?;
        }
        let mut modules=HashSet::new();
        for entity in &self.entities[base..] {
            for component in entity.components.iter().filter(|c|c.class_name=="ScriptComponent") {
                for entry in component.properties.iter().filter(|p|p.name=="Lua File Path") {
                    for path in super::actor_scripts::authored_paths(&entry.value)? {
                        if modules.insert(path.to_ascii_lowercase()) {
                            scripts.with_world_host(|lua,name,args|globals.call(lua,name,args),
                                |scripts|scripts.ensure_resource_module(&path))?;
                        }
                    }
                }
            }
        }
        for owner in base..self.entities.len() {
            Self::bind_outputs(&mut self.outputs,owner,&self.entities[owner],self.player,scripts)?;
            // SceneApp publishes only the scene-arrival event for streamed
            // scenes. The level load event belongs to campaign startup.
            self.outputs.emit_map_arrival(owner,MapArrival::Scene,self.time);
        }
        Ok(count)
    }
    /// World position of a placed entity (audio emitters); None for the global object.
    pub fn entity_position(&self,owner:usize)->Option<[f32;3]> {
        let m=&self.entities.get(owner)?.transform;Some([m[12],m[13],m[14]])
    }
    pub fn player_position(&self) -> [f32; 3] {
        let m = &self.entities[self.player].transform;
        [m[12], m[13], m[14]]
    }
    pub(super) fn map_title_key(&self) -> &'static str { self.level.map_title_key(self.hud.hud2d) }
    pub(super) fn pause_map(&self) -> super::map_info::PauseMap {
        let art = |owner: Option<usize>| {
            let entity = self.entities.get(owner.filter(|id| !self.retired.contains(id))?)?;
            let volume = entity.components.iter().find(|component| component.class_name == "MapVolumeComponent")?;
            let stem = volume.properties.iter()
                .find(|property| property.name == "Map Volume texture")?.value.as_str()?;
            super::map_info::PauseMap::art(stem)
        };
        super::map_info::PauseMap {
            inside_2d: self.maps.inside_2d,
            full: art(self.maps.full_map),
            sub: art(self.maps.sub_map),
        }
    }
    pub(super) fn hud_health(&self, slot:usize) -> Option<(f64, f64)> {
        let owner = self.players[slot].entity?;
        let health = self.entities.get(owner)?.components.iter().find(|c| c.class_name == "HealthComponent")?;
        Some((property(health, "MaxHealth")?.as_f64()?, property(health, "Health")?.as_f64()?))
    }
    pub(super) fn hud_has_oswald(&self) -> bool {
        self.players[1].entity.is_some_and(|owner| !self.retired.contains(&owner))
    }
    pub fn halted(&self) -> Option<&str> {
        self.error.as_deref()
    }
    pub fn load_pc(
        scenes: &[SceneFile],
        scene_names: &[String],
        hull: &super::character_hull::ConvexHull,
        player: usize,
        scripts: &mut Scripts,
        settings: &std::sync::Arc<std::collections::BTreeMap<String, String>>,
        audio:super::em2_audio::Catalog,
        items:super::em2_items::State,
        level:super::em2_level_manager::Manager,
        files:&[epic_mickey_lib_rs::packfile::VirtualFile],
        dynamic_palette: &SceneFile,
        jigsaw_paint:Vec<super::scene_static_collision::JigsawPaint>,
        particle_shaders:super::d3d9_shader::Catalog,
    ) -> Result<Self> {
        let SceneEntities {entities,keys:source_keys,hidden,source_owners,prototypes} =
            SceneEntities::decode(scenes,scene_names)?;
        let ids = entities.iter().enumerate().map(|(owner, entity)|(entity.id,owner)).collect();
        for (owner,entity) in entities.iter().enumerate() {
            for name in entity_groups(entity)? { scripts.register_existing_alias(owner,&name)?; }
        }
        ensure!(player < entities.len(), "Scene event player is missing");
        let layer = entities[player]
            .components
            .iter()
            .find(|c| c.class_name == "PhysicsRigidBodyCharacterComponent")
            .and_then(|c| property(c, "Collision Layer"))
            .and_then(|v| v.as_u64())
            .context("Player collision layer missing")?;
        let mut outputs = Outputs::default();
        for (owner, entity) in entities.iter().enumerate() {
            Self::bind_outputs(&mut outputs,owner,entity,player,scripts)?;
        }
        let mut queries = super::physics::Collision::new(Vec::new())?;
        queries.set_player_hull(hull)?;
        let mut volumes = Vec::new();
        let mut source_errors = Vec::new();
        Self::admit_triggers(&mut queries,&entities,0,layer,&mut volumes,&mut source_errors);
        let mut pickups = super::em2_pickups::Pickups::new(hull);
        pickups.admit(&entities, 0, &mut source_errors);
        Self::prepare_prefabs(&entities,0,scripts,&mut source_errors)?;
        let sequences=super::em2_sequences::Catalog::load(&entities,files)?;
        let igc=super::igc::Catalog::load(files);
        let gamebryo_cameras=super::gamebryo_camera::State::load(&entities,files,igc.camera_targets());
        let mut abilities=super::em2_abilities::State::default();
        for (owner,entity) in entities.iter().enumerate() {
            let human=entity.components.iter().any(|c|matches!(c.class_name.as_str(),"BasicPlayerControllerComponent"|"MickeyPlayerControllerComponent"));
            let ai=entity.components.iter().any(|c|c.class_name=="AIAbilitiesControllerComponent");
            if human||ai {abilities.register(owner,human,ai,!entity.components.iter().any(|c|c.class_name=="MickeyPlayerControllerComponent"))?;}
        }
        if entities[player].components.iter().any(|c| c.class_name == "MickeyPlayerControllerComponent") {
            abilities.register_mickey_weapon_locks(player)?;
        }
        let mut cameras=[super::camera_overrides::Controller::new(settings)?,super::camera_overrides::Controller::new(settings)?];
        // PC97acb0 slot constructor; ee1e19 (Mickey base+fc = outer+10c)
        // and f797fe (buddy+150) initialize their retained handles to null.
        let mut player_constraints=super::player_constraints::State::new(vec![super::player_constraints::Slot {active:false,handle:0};2]);
        for (owner,entity) in entities.iter().enumerate() {
            let mut components=Vec::new();
            for (class,kind) in [("AIBuddyBrainComponent",super::player_constraints::Kind::Buddy),("MickeyPlayerControllerComponent",super::player_constraints::Kind::Player)] {
                ensure!(entity.components.iter().filter(|c|c.class_name==class).count()<=1,"Ambiguous player constraint component {class}");
                if entity.components.iter().any(|c|c.class_name==class) {components.push((kind,0));}
            }
            player_constraints.register(owner,&components)?;
        }
        for camera in &mut cameras {camera.data.initialize_profiles(settings)?;}
        let usable_owners=entities.iter().enumerate().filter(|(_,e)|e.components.iter().any(|c|c.class_name=="UsableComponent")).map(|(owner,_)|owner).collect();
        let pc_render_profiles=std::sync::Arc::new(std::sync::Mutex::new(super::render_profiles::Registry::default()));
        Self::refresh_pc_render_profiles(&pc_render_profiles,&entities,&HashSet::new())?;
        let mut pc_light_sources=super::d3d9_scene_lights::Registry::default();
        Self::refresh_pc_light_sources(&mut pc_light_sources,&entities,&source_keys,&HashSet::new(),&hidden);
        let active_lifetimes = entities.iter().enumerate()
            .filter_map(|(owner, entity)| lifetime_remaining(entity).is_some_and(|value| value > 0.).then_some(owner))
            .collect();
        let mut timers = super::em2_timers::Timers::default();
        let mut spline_followers = super::spline_follower_runtime::em2::State::default();
        spline_followers.admit(0, &entities);
        let mut game_random = super::game_random::Pc::default();
        timers.admit(&entities, 0, &mut game_random);
        let patrol = super::em2_patrol::State::new(settings)?;
        let jigsaw_paint = Self::jigsaw_placements(&source_owners, jigsaw_paint)?;
        let spin_config = SpinConfig::load(settings)?;
        let mut scene_emitters = super::scene_particles::PcEmitters::new(particle_shaders);
        scene_emitters.admit(0, &entities, files);
        Ok(Self {
            settings: settings.clone(), active_audio_effects: HashSet::new(), scene_emitters,
            spawns: super::em2_spawns::State::new(prototypes),
            spline_followers,
            marker_camera: None,
            spin: Default::default(), spin_config, spin_time_left: 0., spin_hit_owners: HashSet::new(),
            spin_starts: 0, spin_damage_count: 0, last_spin_hit: None, combat_health: HashMap::new(),
            script_clock: Default::default(),
            jigsaw_paint, jigsaw_queries: 0, jigsaw_changes: 0, pending_jigsaw_paint: VecDeque::new(),
            brush: super::em2_brush::Brush::load(settings, files, dynamic_palette).map_err(|error| format!("{error:#}")),
            pickups,
            pc_render_profiles,pc_light_sources,hud:super::em2_hud::State::new(settings)?,tools:super::em2_player_tools::State::new(settings),child_links:Vec::new(),child_failures:HashMap::new(),previous_hidden:HashSet::new(),pending_hide_hooks:Vec::new(),source_owners,drip_request_count:0,last_drip_request:None,abilities,sequences,igc,igc_sound_owners:HashMap::new(),igc_animation_owners:HashMap::new(),igc_animation_dispatches:0,igc_dialogue_owners:HashMap::new(),igc_dialogue_requests:0,last_igc_dialogue:None,igc_control_owners:HashMap::new(),igc_player_writes:VecDeque::new(),igc_control_dispatches:0,igc_control_writes_applied:0,igc_origin_token:0,gamebryo_cameras,entities,
            items,checkpoint:Default::default(),pending_level:None,level,movies:Default::default(),maps:Default::default(),quest_path:Default::default(),music:Default::default(),music_overrides:Default::default(),audio,audio_posts:Default::default(),
            cameras,control_camera_frame:None,camera_manager:None,pending_camera_clear:None,player_constraints,guardians:Default::default(),camera_trackers:Vec::new(),templates:None,named_fx:HashMap::new(),pending_conversation:None,fx_expiry:Vec::new(),
            hidden,dialogue_voice:None,dialogue_voices_posted:0,
            ids,
            queries,
            volumes,
            outputs,
            pending: VecDeque::new(),
            retained_commands: Vec::new(),
            player,
            cutscene_input:super::em2_cutscene_input::State::main_playtest(),
            game_state_events:Default::default(),
            pending_ai_pause: None, disabled_components: HashSet::new(),
            movement_input_disabled: HashSet::new(), center_mouse_cursor: false,
            players: [PlayerSlot {enabled:true,control_type:0,entity:Some(player),revivable:true},
                PlayerSlot {enabled:true,control_type:1,entity:scripts.companion_entity(None)?,revivable:true}],
            source_keys,removal_queue:VecDeque::new(),retired:HashSet::new(),pending_player_event:None,player_events_delivered:0,last_player_change:None,
            entered: 0,
            exited: 0,
            callbacks: 0,
            map_arrival_published: false,
            map_arrival_callbacks: [0; 2],
            map_arrival_errors: Vec::new(),
            script_poses: Default::default(),
            floating_blocks: Default::default(), script_body_positions: Default::default(), floating_blocks_moving: false,
            follow_camera_snap:None,
            entity_teleports: VecDeque::new(), entity_teleports_applied: 0,
            script_animation: VecDeque::new(),
            script_animation_applied: 0,
            script_animation_errors: Vec::new(),
            active_lifetimes,
            lifetime_writes: 0,
            lifetime_expirations: 0,
            pending_material_registers: Default::default(),
            material_alpha_writes: 0,
            material_alpha_draws: 0,
            skipped: 0,
            error: None,
            time: 0.,
            source_errors,disabled_usables:HashSet::new(),usable_owners,uses_started:0,last_usable:None,pending_collision_retirements:VecDeque::new(),
            pending_collision_membership: VecDeque::new(), collision_membership_bodies: 0,
            rotators: HashMap::new(),
            whole_model_painted: HashMap::new(),
            paint_ammo: 30.0,
            paint_max: 30.0,
            thinner_ammo: 30.0,
            thinner_max: 30.0,
            user_edges_waiting: HashSet::new(),
            nav_obstacles: HashSet::new(),
            entity_velocities: HashMap::new(),
            pending_gb_end: Vec::new(),
            playstyle_bias: 0,
            split_screen_requested: false,
            split_horizontal: false,
            display_banner: None,
            credits_requested: false,
            save_dir: None,
            save_slot: 0,
            patrol, patrol_motion: Vec::new(), feedback: Default::default(),
            timers, game_random,
        })
    }
    fn bind_outputs(outputs:&mut Outputs,owner:usize,entity:&RuntimeEntity,player:usize,scripts:&Scripts)->Result<()> {
        outputs.bind_resolved(owner, &entity.name, &entity.components, |row| {
                match row.instigator.as_deref().unwrap_or("") {
                    "_self" => Ok(Some(owner)),
                    "_player" => Ok(Some(player)),
                    // Human player two and the AI companion are distinct
                    // selectors even when they share the second manager slot.
                    "_player2" => scripts.companion_entity(Some(false)),
                    "_buddyAI" => scripts.companion_entity(Some(true)),
                    "_player_or_ai1" | "_playerOrAI1" => Ok(Some(player)),
                    "_player_or_ai2" | "_playerOrAI2" => scripts.companion_entity(None),
                    "" => Ok(None),
                    name if !name.starts_with('_') => Ok(scripts.resolve_name(name)),
                    name => anyhow::bail!("Unsupported remote IO source {name}"),
                }
        })
    }
    fn admit_triggers(queries:&mut super::physics::Collision, entities:&[RuntimeEntity], owner_base:usize,layer:u64,
        volumes:&mut Vec<Volume>,source_errors:&mut Vec<serde_json::Value>) {
        for (offset, entity) in entities.iter().enumerate() {
            let owner=owner_base+offset;
            for component in entity
                .components
                .iter()
                .filter(|c| c.class_name == "PhysicsTriggerComponent")
            {
                let result = (|| -> Result<Option<usize>> {
                    let layers = property(component, "Trigger Collision Layers")
                        .map(|v| v.as_array().context("Invalid trigger layers"))
                        .transpose()?;
                    if !layers
                        .is_some_and(|layers| layers.iter().any(|v| v.as_u64() == Some(layer)))
                    {
                        return Ok(None);
                    }
                    ensure!(
                        !property(component, "Trigger Is Dynamic")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false),
                        "Dynamic trigger pose tracking is pending"
                    );
                    ensure!(
                        property(component, "Trigger Proxy NIF File Path")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .is_empty(),
                        "Model-based trigger geometry is pending"
                    );
                    let size = point(
                        property(component, "Trigger Size").context("Trigger size missing")?,
                    )?;
                    if size.contains(&0.) {
                        return Ok(None);
                    }
                    let corners = (0..8)
                        .map(|i| {
                            super::havok_2012_geometry::point(
                                &entity.transform,
                                std::array::from_fn(|axis| {
                                    if i & (1 << axis) == 0 {
                                        -size[axis] * 0.5
                                    } else {
                                        size[axis] * 0.5
                                    }
                                }),
                            )
                        })
                        .collect::<Vec<_>>();
                    // Native LoadTriggerData halves Trigger Size; its convex
                    // box generator receives radius zero (4153682/4153508).
                    Ok(Some(queries.add_static_convex(&corners, 0., owner)?))
                })();
                let result=result.and_then(|shape| {
                    // PC property descriptor9dad30..9dad67 defaults false.
                    // Keep disabled shapes for subsequent enable/lifecycle work;
                    // their authored bounds must not produce initial contacts.
                    let disabled=property(component,"Trigger Start Disabled")
                        .map(|v|v.as_bool().context("Invalid trigger disabled property")).transpose()?.unwrap_or(false);
                    Ok(shape.map(|shape|(shape,disabled)))
                });
                match result {Ok(Some((shape,disabled)))=>volumes.push(Volume {owner,shape,inside:false,disabled}),Ok(None)=>{},
                    Err(error)=>source_errors.push(serde_json::json!({"entity":entity.name,"component":component.class_name,"error":format!("{error:#}")})),}
            }
        }
    }
    /// Prefab Lua data and membership, as EM1's entity initialization does: GetPrefabData needs
    /// each JPSPrefabComponent's table, and members share their root's table. Nested prefabs:
    /// smaller prefabs bind first and a member keeps the first (innermost) prefab it joins.
    fn prefab_members(entity:&RuntimeEntity)->Result<Vec<u32>> {
        let mut out=Vec::new();
        for component in entity.components.iter().filter(|c|c.class_name=="JPSPrefabComponent") {
            for p in component.properties.iter().filter(|p|p.name=="Prefab Entities") {
                for id in p.value.as_array().context("Prefab Entities must be an array")? {
                    let id=u32::try_from(id.as_u64().context("Invalid prefab member identity")?)?;
                    if id!=0 {out.push(id);}
                }
            }
        }
        Ok(out)
    }
    fn prepare_prefabs(entities:&[RuntimeEntity],base:usize,scripts:&mut Scripts,errors:&mut Vec<serde_json::Value>)->Result<()> {
        let mut roots=Vec::new();
        for (owner,entity) in entities.iter().enumerate() {
            let prefabs=entity.components.iter().filter(|c|c.class_name=="JPSPrefabComponent").collect::<Vec<_>>();
            let Some(component)=prefabs.first() else {continue};
            let result=(||->Result<()> {
                ensure!(prefabs.len()==1,"Multiple prefab components on one entity");
                let rows=|name:&str|->Result<Vec<String>> {
                    let Some(p)=component.properties.iter().find(|p|p.name==name) else {return Ok(Vec::new())};
                    p.value.as_array().with_context(||format!("{name} must be an array"))?.iter()
                        .map(|row|row.as_str().map(str::to_owned).with_context(||format!("{name} row must be a string"))).collect()
                };
                scripts.prepare_prefab_data(base+owner,&rows("Prefab Data")?,&rows("Prefab Data Override")?)
            })();
            match result {
                Ok(())=>roots.push(owner),
                Err(error)=>errors.push(serde_json::json!({"entity":entity.name,"component":"JPSPrefabComponent","error":format!("Prefab Lua data: {error:#}")})),
            }
        }
        let identities=entities.iter().enumerate().map(|(i,e)|((e.scene.as_str(),e.id),i)).collect::<HashMap<_,_>>();
        let mut sized=Vec::new();
        for owner in roots {
            match Self::prefab_members(&entities[owner]) {
                Ok(members)=>sized.push((members.len(),owner,members)),
                Err(error)=>errors.push(serde_json::json!({"entity":entities[owner].name,"component":"JPSPrefabComponent","error":format!("Prefab Lua ownership: {error:#}")})),
            }
        }
        sized.sort_by_key(|(len,owner,_)|(*len,*owner));
        for (_,owner,members) in sized {
            for id in members {
                // a member in another loaded scene, or not loaded in this state, has no table
                let Some(&member)=identities.get(&(entities[owner].scene.as_str(),id)) else {continue};
                if member==owner || scripts.prefab_owner(base+member)?.is_some() {continue;}
                if let Err(error)=scripts.bind_prefab_member(base+member,base+owner) {
                    errors.push(serde_json::json!({"entity":entities[member].name,"component":"JPSPrefabComponent","error":format!("Prefab Lua ownership: {error:#}")}));
                }
            }
        }
        Ok(())
    }
    /// GetRelativePrefabEntity(owner, suffix): the owner's prefab member whose IO EntityGroups
    /// holds exactly `suffix` (EM1 REL34d8b0 semantics; the rendered name isn't compared).
    fn relative_prefab_entity(&self,registry:&Scripts,owner:usize,suffix:&str)->Result<Option<usize>> {
        let root=registry.prefab_owner(owner)?.unwrap_or(owner);
        let Some(root_entity)=self.entities.get(root) else {return Ok(None)};
        for id in Self::prefab_members(root_entity)? {
            let Some(index)=self.entities.iter().position(|e|e.scene==root_entity.scene&&e.id==id) else {continue};
            if self.retired.contains(&index) {continue;}
            for io in self.entities[index].components.iter().filter(|c|c.class_name=="InputOutputComponent") {
                let Some(groups)=property(io,"EntityGroups") else {continue};
                for group in groups.as_array().context("Prefab member EntityGroups must be an array")? {
                    if group.as_str()==Some(suffix) {return Ok(Some(index));}
                }
            }
        }
        Ok(None)
    }
    pub fn install_children(&mut self,graph:&super::em2_children::Graph)->Result<()> {
        self.install_children_at(graph,0)
    }
    fn install_children_at(&mut self,graph:&super::em2_children::Graph,base:usize)->Result<()> {
        self.templates=Some(graph.templates.clone());
        let owners=&self.source_owners;
        for link in &graph.links {
            let parent=*owners.get(&(base+link.parent_scene,link.parent)).context("Child parent is not admitted")?;
            let child=*owners.get(&(base+link.child_scene,link.child)).context("Child is not admitted")?;
            self.child_links.push((parent,child,link.template.clone()));
        }
        for e in &graph.errors {if let Some(owner)=owners.get(&(base+e.scene,e.parent)){self.child_failures.entry(*owner).or_default().push(e.message.clone());}}
        Ok(())
    }
    pub fn install_camera_trackers(&mut self,bindings:&[super::em2_camera_tracking::Binding])->Result<()> {
        ensure!(self.camera_trackers.is_empty(),"PC camera trackers already installed");
        for binding in bindings {
            let owner=*self.source_owners.get(&(binding.scene,binding.entity)).context("Camera tracker source is not admitted")?;
            let target=*self.source_owners.get(&(binding.target_scene,binding.target)).context("Camera tracker target source is not admitted")?;
            self.camera_trackers.push(super::em2_camera_tracking::Owned::new(binding.clone(),owner,target,&self.entities[owner].components)?);
        }
        Ok(())
    }
    pub fn install_default_cameras(&mut self,bindings:&[super::em2_camera_manager::Binding],settings:&std::collections::BTreeMap<String,String>)->Result<()> {
        ensure!(self.camera_manager.is_none()&&bindings.len()==2,"PC default cameras already installed or malformed");
        let mut owners=[0;2];
        for (slot,binding) in bindings.iter().enumerate() {
            ensure!(binding.slot==slot,"Default camera slot order differs");
            owners[slot]=*self.source_owners.get(&(binding.scene,binding.entity)).context("Default camera source is not admitted")?;
        }
        self.camera_manager=Some(super::em2_camera_manager::Manager::new(bindings.to_vec(),owners,settings)?);Ok(())
    }
    pub fn publish_camera_renderer(&mut self,aspect:f32)->Result<()> {
        self.camera_manager.as_mut().context("Default camera manager is not installed")?.publish(aspect,&mut self.entities)
    }
    pub fn source_live(&self,scene:usize,id:u32)->bool {self.ids.get(&id).is_some_and(|o|self.source_keys[*o]==(scene,id)&&!self.retired.contains(o))}
    pub fn source_pose(&self,scene:usize,id:u32)->Result<super::native_transform_record::Transform> {
        let owner=*self.ids.get(&id).context("Child parent is not live")?;
        ensure!(self.source_keys[owner]==(scene,id),"Child parent identity mismatch");let e=&self.entities[owner];
        Ok(std::array::from_fn(|i|if i<9 {e.runtime_rotation[i]}else if i<12 {e.transform[3+i]}else{e.authored_scale}))
    }
    pub fn publish_child_pose(&mut self,write:&super::em2_child_pose::Write) {
        if let Some(&owner)=self.ids.get(&write.source.1) {if self.source_keys[owner]==write.source {
            let e=&mut self.entities[owner];e.runtime_rotation=write.pose[..9].try_into().unwrap();e.transform=super::render_transform::from_entity(e.runtime_rotation,write.pose[9..12].try_into().unwrap(),write.pose[12]);
        }}
    }
    pub fn hidden_source(&self,scene:usize,id:u32)->bool {
        self.source_owners.get(&(scene,id)).is_some_and(|o|self.hidden.contains(o)||self.retired.contains(o))
    }
    pub(super) fn jigsaw_draw(&self, scene: usize, entity: u32, mesh: u32) -> Option<super::scene_static_collision::JigsawDraw> {
        let owner = self.source_owners.get(&(scene, entity))?;
        self.jigsaw_paint.get(owner)?.draw(mesh)
    }
    fn set_hidden_recursive(&mut self,owner:usize,hidden:bool)->Result<()> {
        ensure!(!self.child_failures.contains_key(&owner),"Visibility owner has failed child template clones");
                struct Backend<'a> {hidden:&'a mut HashSet<usize>,previous:&'a mut HashSet<usize>,links:&'a [(usize,usize,String)],hooks:&'a mut Vec<(usize,bool)>}
                impl super::visibility_children::Backend for Backend<'_> {
                    fn local_hidden(&mut self,e:usize,h:bool)->Result<()> {self.hooks.push((e,h));Ok(())}
                    fn children(&mut self,e:usize)->Result<Vec<usize>> {Ok(self.links.iter().filter(|(p,_,_)|*p==e).map(|(_,c,_)|*c).collect())}
                    fn hidden(&self,e:usize)->bool {self.hidden.contains(&e)}
                    fn previous_hidden(&self,e:usize)->bool {self.previous.contains(&e)}
                    fn snapshot_hidden(&mut self,e:usize){if self.hidden.contains(&e){self.previous.insert(e);}else{self.previous.remove(&e);}}
                    fn commit_hidden(&mut self,e:usize,h:bool){if h{self.hidden.insert(e);}else{self.hidden.remove(&e);}}
                }
        if self.hidden.contains(&owner)!=hidden {
            let prior_hooks = self.pending_hide_hooks.len();
            super::visibility_children::set(&mut Backend {hidden:&mut self.hidden,previous:&mut self.previous_hidden,links:&self.child_links,hooks:&mut self.pending_hide_hooks},owner,hidden)?;
            for &(owner, hidden) in &self.pending_hide_hooks[prior_hooks..] {
                if self.jigsaw_paint.contains_key(&owner) {
                    self.pending_collision_membership.push_back((self.source_keys[owner], !hidden));
                }
            }
        }Ok(())
    }

    pub(super) fn flush_jigsaw_paint(&mut self, world: &mut super::scene_static_collision::Loaded) -> Result<()> {
        let player = self.player_position();
        while let Some(&JigsawPaintRequest {owner, painted, instigator, piece}) = self.pending_jigsaw_paint.front() {
            if let Some(state) = self.jigsaw_paint.get_mut(&owner) {
                if state.pieces.painted.iter().any(|&piece| piece != painted) {
                    let changed = world.paint_jigsaw(state, painted, player, piece)?;
                    if !changed.is_empty() {
                        state.replace_pieces(&changed, painted)?;
                        self.jigsaw_changes += 1;
                        if state.pieces.painted.iter().all(|&piece| piece == painted) {
                            let output = if painted { "OnFullyPainted" } else { "OnFullySketched" };
                            self.outputs.emit_optional(owner, output, instigator.filter(|&id| !self.retired.contains(&id)), self.time);
                        }
                    }
                }
            }
            self.pending_jigsaw_paint.pop_front();
        }
        Ok(())
    }

    pub(super) fn advance_brush(
        &mut self, world: &super::scene_static_collision::Loaded, position: [f32; 3],
        fire: Option<(super::brush::Ink, super::cursor::Ray)>, step: f32,
    ) -> Result<()> {
        let permitted = self.players[0].enabled && self.tools.visible(0) && !self.playtest_input_restricted()
            && !self.playtest_dialogue_blocks_input()
            && self.abilities.basic_enabled(self.player, "Brush").unwrap_or(false);
        let fire = fire.filter(|(ink, _)| {
            if !permitted { return false; }
            match ink {
                super::brush::Ink::Paint => self.paint_ammo > 0.05,
                super::brush::Ink::Thinner => self.thinner_ammo > 0.05,
            }
        });
        if let Some((ink, _)) = fire {
            match ink {
                super::brush::Ink::Paint => self.paint_ammo = (self.paint_ammo - 1.5 * step).max(0.0),
                super::brush::Ink::Thinner => self.thinner_ammo = (self.thinner_ammo - 2.0 * step).max(0.0),
            }
        } else {
            self.paint_ammo = (self.paint_ammo + 1.5 * step).min(self.paint_max);
            self.thinner_ammo = (self.thinner_ammo + 1.5 * step).min(self.thinner_max);
        }
        let firing = fire.as_ref().map(|(ink, _)| *ink);
        let streams = self.sync_brush_fx(firing);
        let Ok(brush) = &mut self.brush else { return Ok(()); };
        brush.advance(world, self.player, position, fire, step)?;
        let target = brush.last_target;
        for (owner, ink) in streams {
            let aim = target.filter(|_| firing == Some(ink))
                .and_then(|target| hose_aim(&self.entities[owner].transform, target));
            self.scene_emitters.set_aim(owner, aim);
            // EM2 paint is blue, thinner green; the hose models share one default tint.
            if ink == super::brush::Ink::Thinner && firing == Some(ink) {
                let _ = self.scene_emitters.set_color(owner, true, 0, [0.35, 0.95, 0.25, 1.0]);
            }
        }
        let contacts: Vec<_> = brush.projectiles.step_contacts.clone();
        for contact in &contacts {
            let painted = contact.ink == super::brush::Ink::Paint;
            if let Some((source, piece)) = world.brush_jigsaw_piece(contact.hit.owner) {
                if let Some(&owner) = self.source_owners.get(&source) {
                    if !self.retired.contains(&owner) && !self.hidden.contains(&owner) {
                        self.pending_jigsaw_paint.push_back(JigsawPaintRequest {
                            owner, painted, instigator: Some(self.player), piece: Some(piece),
                        });
                    }
                }
            } else if let Some(&owner) = u32::try_from(contact.hit.owner).ok().and_then(|id| {
                self.source_owners.get(&(0, id)).or_else(|| self.ids.get(&id))
            }) {
                if !self.retired.contains(&owner) && !self.hidden.contains(&owner) {
                    let stim_id = if painted { 0u32 } else { 1u32 };
                    let stimuli = [(stim_id, 1.0f32)];
                    self.outputs.emit_combat(owner, "OnStimulus", Some(self.player), self.time, &stimuli);
                    if self.entities[owner].components.iter().any(|c| c.class_name == "PaintThinnerCounterComponent") {
                        self.set_whole_model_painted(owner, painted, Some(self.player));
                    }
                }
            }
        }
        Ok(())
    }
    /// Mickey's PaintBrushFX / ThinnerBrushFX children carry the brush spray emitters. The
    /// original turns each on only while that ink fires; left at StartEmittersEnabled they
    /// spray constantly while idle.
    fn sync_brush_fx(&mut self, firing: Option<super::brush::Ink>) -> Vec<(usize, super::brush::Ink)> {
        use super::brush::Ink;
        let classify = |template: &str| {
            let template = template.to_ascii_lowercase();
            if template.contains("paintbrushfx") || template == "paintstream" { Some(Ink::Paint) }
            else if template.contains("thinnerbrushfx") || template == "thinnerstream" { Some(Ink::Thinner) }
            else { None }
        };
        let mut stack: Vec<(usize, Option<Ink>)> = vec![(self.player, None)];
        let mut visited = HashSet::new();
        let mut streams = Vec::new();
        while let Some((owner, ink)) = stack.pop() {
            if !visited.insert(owner) { continue; }
            if let Some(ink) = ink { self.scene_emitters.set_enabled(owner, firing == Some(ink)); streams.push((owner, ink)); }
            for (parent, child, template) in &self.child_links {
                if *parent == owner && !self.retired.contains(child) {
                    stack.push((*child, ink.or_else(|| classify(template))));
                }
            }
        }
        streams
    }
    fn apply_tool_visibility(&mut self)->Result<()> {
        while let Some(request)=self.tools.pending_visibility.front().cloned() {
            ensure!(!self.child_failures.contains_key(&request.owner),"Tool child owner has failed template clones");
            let name=super::child_entities::requested_name(&request.template)?;
            let child=self.child_links.iter().find(|(parent,child,template)|*parent==request.owner&&!self.retired.contains(child)&&template.eq_ignore_ascii_case(name)).map(|(_,child,_)|*child);
            if let Some(child)=child {
                self.set_hidden_recursive(child,request.hidden)?;
            }
            self.tools.pending_visibility.pop_front();
        }Ok(())
    }
    fn targets(&self, delivery: &Delivery, scripts: &Scripts) -> Result<Vec<usize>> {
        let row = &delivery.connection;
        Ok(match row.target.as_str() {
            "_self" => vec![row.owner],
            "_player" | "_player_or_ai1" => self.players[0].entity.into_iter().collect(),
            "_player2" => scripts.companion_entity(Some(false))?.into_iter().collect(),
            "_buddyAI" => scripts.companion_entity(Some(true))?.into_iter().collect(),
            "_player_or_ai2" => scripts.companion_entity(None)?.into_iter().collect(),
            "_activator" => delivery.activator.into_iter().collect(),
            "_target_group" => scripts
                .group_entity_names(&row.group)?
                .iter()
                .filter_map(|name| scripts.resolve_name(name))
                .collect(),
            "" => Vec::new(),
            name if !name.starts_with('_') => row
                .target_guid
                .and_then(|id| self.ids.get(&id).copied())
                .into_iter()
                .collect(),
            name => anyhow::bail!("Unsupported IO action target {name}"),
        })
    }
    pub fn is_retired_source(&self,scene:usize,entity:u32)->bool {
        self.source_owners.get(&(scene,entity)).is_some_and(|owner|self.retired.contains(owner))
    }
    pub fn flush_collision_retirements(&mut self,mut retire:impl FnMut(usize,u32)->Result<()>)->Result<usize> {
        let mut count=0;
        while let Some(&(scene,entity))=self.pending_collision_retirements.front() {
            if let Err(error)=retire(scene,entity){
                self.error.get_or_insert_with(||format!("Collision retirement: {error:#}"));return Err(error);
            }
            self.pending_collision_retirements.pop_front();count+=1;
        }Ok(count)
    }
    pub(super) fn flush_collision_membership(&mut self, mut update: impl FnMut(usize, u32, bool) -> Result<usize>) -> Result<()> {
        while let Some(((scene, entity), present)) = self.pending_collision_membership.front().copied() {
            self.collision_membership_bodies += update(scene, entity, present)? as u64;
            self.pending_collision_membership.pop_front();
        }
        Ok(())
    }

    fn update_floating_blocks(&mut self) -> Result<()> {
        // The retail timer runs as soon as the Brush Room streams, before its
        // entrance trigger populates the Blocks registry. The native update
        // returns immediately until at least 100 block handles are registered.
        if self.floating_blocks.len() < 100 { return Ok(()); }
        let [x,y,z]=self.player_position();
        let height=10.*(1.-(y-13.5).max(0.)/(15.6-13.5));
        let mut moving=false;
        for (&owner,&(origin,floor)) in &self.floating_blocks {
            let entity=&self.entities[owner];
            let distance=((origin[0]-x).powi(2)+(origin[2]-z).powi(2)-6.25).max(0.);
            let range=if floor {100.} else {50.};
            let fraction=if distance<range {1.-(distance/100.).powi(2)}else{0.};
            let amplitude=if floor {10.}else{height};
            let next=[origin[0],origin[1]+fraction*amplitude,origin[2]];
            let old=entity.transform[13];
            let change=(old-next[1]).abs();
            if change <= 0.0001 {continue;}
            if amplitude>0. && distance<f32::from_bits(0x42055555)
                && old-origin[1]<0.95*amplitude && fraction>0.95 {
                self.audio_posts.post(&self.audio,owner,"Play_sfx_YSL_LargeRockLocks")?;
            }
            moving|=distance<f32::from_bits(0x42055555) && fraction<=0.95 && change>0.001;
            let rotation=entity.runtime_rotation;
            self.script_poses.patrol_pose(&mut self.entities,owner,next,rotation);
            self.script_body_positions.insert(owner,next);
        }
        if moving!=self.floating_blocks_moving {
            let event=if moving {"Play_sfx_YSL_LargeRockMoves"}else{"Stop_sfx_YSL_LargeRockMoves"};
            self.audio_posts.post(&self.audio,self.player,event)?;
            self.floating_blocks_moving=moving;
        }
        Ok(())
    }

    pub(super) fn flush_script_body_positions(&mut self, world: &mut super::scene_static_collision::Loaded) -> Result<()> {
        while let Some((&owner,&position))=self.script_body_positions.first_key_value() {
            if !self.retired.contains(&owner) {
                let (scene,entity)=self.source_keys[owner];
                let original=self.entities[owner].authored_transform;
                world.translate_source(scene,entity,std::array::from_fn(|i|position[i]-original[12+i]))?;
            }
            self.script_body_positions.remove(&owner);
        }
        Ok(())
    }

    fn disable_player(&mut self,index:usize,registry:&mut Scripts)->Result<()> {
        // PC 978130 changes the enable byte before SwapPlayer (979970).
        // The replacement path is deliberately not approximated by unhiding
        // the previous entity: it must create/finalize a new archetype.
        ensure!(index==1 && self.players[index].control_type==1,
            "Primary/human player removal requires camera and input ownership handoff");
        self.players[index].enabled=false;
        let old=self.players[index].entity;
        if let Some(owner)=old {
            let entity=&mut self.entities[owner];
            // 9799e4..9799fb sets Collision Layer=13, not an event notification.
            for component in &mut entity.components {
                for property in component.properties.iter_mut().filter(|p|p.name=="Collision Layer") {
                    property.value=13.into();
                }
            }
            // World::MarkEntityForRemovalFromWorld (95fad0) queues one owner;
            // source handle retirement belongs to the later world boundary.
            if !self.removal_queue.contains(&owner) && !self.retired.contains(&owner) {
                self.removal_queue.push_back(owner);
            }
        }
        self.players[index].entity=None;
        registry.clear_em2_player_slot(index)?;
        self.pending_player_event=Some(PlayerChange {event:0xce,index,old_entity:old,new_entity:None});
        // PC CE camera listener f45400 compares new/old source handles with
        // its tracker; unaffected primary trackers return at f45552/f4579e.
        // The source CE camera listener only acts when its tracker is affected.
        // This admitted single-player branch removes the AI secondary, leaving
        // the primary tracker intact. Do not generalize this to human cameras.
        let change=self.pending_player_event.as_ref().unwrap();
        ensure!(change.old_entity!=Some(self.player) && change.new_entity!=Some(self.player),
            "Primary camera player-change dispatch is not implemented");
        self.player_events_delivered+=1;
        self.last_player_change=self.pending_player_event.take();
        Ok(())
    }
    /// Flush only the admitted runtime owners at the world boundary. Other
    /// source component initialization and replacement remain explicitly absent.
    fn flush_removals(&mut self,registry:&mut Scripts)->Result<()> {
        while let Some(&owner)=self.removal_queue.front() {
            if self.retired.contains(&owner){self.removal_queue.pop_front();continue;}
            let result=(||->Result<()> {
            for (_,child,_) in self.child_links.iter().filter(|(p,_,_)|*p==owner) {if !self.retired.contains(child)&&!self.removal_queue.contains(child){self.removal_queue.push_back(*child);}}
            self.abilities.retire(owner);self.tools.retire(owner);self.gamebryo_cameras.retire(owner);
            self.sequences.retire(owner);
            self.script_poses.retire(owner);
            self.floating_blocks.remove(&owner);
            self.script_body_positions.remove(&owner);
            self.patrol.retire(owner);
            self.timers.retire(owner);
            self.spline_followers.retire(owner);
            if self.marker_camera.is_some_and(|(source, _)| source == owner) {
                self.marker_camera = None;
                self.gamebryo_cameras.release();
            }
            self.patrol_motion.retain(|motion| motion.owner != owner);
            self.active_audio_effects.remove(&owner);
            self.script_animation.retain(|(actor, _)| *actor != owner);
            self.active_lifetimes.remove(&owner);
            self.pending_material_registers.retain(|(entity, _), _| *entity != owner);
            self.child_links.retain(|(parent,child,_)|*parent!=owner&&*child!=owner);
            self.child_failures.remove(&owner);
            self.previous_hidden.remove(&owner);
            self.pending_hide_hooks.retain(|(entity,_)|*entity!=owner);
            self.usable_owners.retain(|entity|*entity!=owner);
            self.disabled_usables.remove(&owner);
            self.disabled_components.retain(|(entity, _)| *entity != owner);
            self.movement_input_disabled.remove(&owner);
            self.outputs.remove_owner(owner);
            self.queries.retire_owner(owner)?;
            self.pending.retain(|delivery|delivery.connection.owner!=owner);
            self.volumes.retain(|volume|volume.owner!=owner);
            self.pickups.retire(owner);
            self.ids.remove(&self.entities[owner].id);
            registry.unregister_entity(owner)?;
            self.entities[owner].components=Vec::new();
            self.hidden.remove(&owner);
            self.retired.insert(owner);
            self.combat_health.remove(&owner);
            self.scene_emitters.retire(owner);
            self.spawns.population.remove(&owner);
            self.jigsaw_paint.remove(&owner);
            self.pending_jigsaw_paint.retain(|request| request.owner != owner);
            self.pending_collision_retirements.push_back(self.source_keys[owner]);
            Ok(())})();
            if let Err(error)=result{self.error.get_or_insert_with(||format!("Entity retirement: {error:#}"));return Err(error);}
            self.removal_queue.pop_front();
        }
        Ok(())
    }
    pub fn playtest_jump_enabled(&self) -> bool {
        self.players[0].enabled && self.abilities.basic_enabled(self.player, "Jump").unwrap_or(false)
    }

    fn force_spawn(&mut self, spawner: usize, count: usize, registry: &mut Scripts) -> Result<Option<Vec<usize>>> {
        use super::{em2_spawns, spawn_selection::{self, Prototypes, references}};
        let source = &self.entities[spawner];
        let Some(component) = source.components.iter().find(|c| c.class_name == "TemplateSpawnerComponent") else { return Ok(None); };
        if count == 0 { return Ok(Some(Vec::new())); }
        let prototypes = Prototypes::read(component)?;
        let destinations = references(component, "Spawn Destinations")?;
        let index = property(component, "Index To Spawn").and_then(|v| v.as_i64()).unwrap_or(-1);
        let Some(pairs) = spawn_selection::pairs(prototypes.len(), destinations.len(), i32::try_from(index)?) else {
            return Ok(Some(Vec::new()));
        };
        let capacity = count.checked_mul(pairs.len()).context("Spawn count overflow")?;
        if capacity == 0 { return Ok(Some(Vec::new())); }
        ensure!(capacity <= 1024, "One script call requested {capacity} dynamic objects");
        let offset = em2_spawns::offset(component)?;
        let radius = property(component, "Spawn Radius").and_then(|v| v.as_f64()).unwrap_or(0.) as f32;
        ensure!(radius.is_finite() && radius >= 0., "Invalid spawn radius");
        let snap_to_ground = property(component, "TSPSpawnAboveGround").and_then(|v| v.as_bool()).unwrap_or(false);
        let group = property(component, "Spawn Group").and_then(|v| v.as_str()).filter(|name| !name.is_empty()).map(str::to_owned);
        let scene = self.source_keys[spawner].0;
        let scene_name = source.scene.clone();
        let mut population = self.spawns.population.get(&spawner).cloned().unwrap_or_default();
        population.retain(|(owner, _)| !self.retired.contains(owner));
        let mut planned = Vec::with_capacity(capacity);
        let mut next_identity = self.spawns.next_identity;
        let first_owner = self.entities.len();
        for _ in 0..count {
            for pair in &pairs {
                let mut entity = match &prototypes {
                    Prototypes::Objects(ids) => {
                        let id = ids[pair.object];
                        if id == 0 { continue; }
                        let prototype = self.spawns.prototypes.get(scene, id)
                            .with_context(|| format!("Spawn object {id:#x} is absent in {scene_name}"))?;
                        em2_spawns::clone_object(prototype, &mut next_identity)?
                    }
                    Prototypes::Templates(names) => {
                        let name = &names[pair.object];
                        if name.is_empty() { continue; }
                        self.templates.as_ref().context("Spawn template catalog unavailable")?
                            .instantiate(name, &mut next_identity)?.entity
                    }
                };
                let occupied = population.iter().fold(0, |bits, (_, slot)| bits | spawn_selection::destination_bit(*slot));
                let slot = pair.destination.unwrap_or_else(|| {
                    spawn_selection::random_destination(destinations.len(), population.len(), occupied, || self.game_random.draw())
                });
                let marker = match destinations.get(slot).copied().unwrap_or(0) {
                    0 if slot == 0 => spawner,
                    id => *self.ids.get(&id).with_context(|| format!("Spawn destination {id:#x} is not live"))?,
                };
                let position = self.entity_position(marker).context("Spawn destination pose is absent")?;
                let mut position = std::array::from_fn(|axis| position[axis] + offset[axis]);
                if radius > 0. {
                    let point: [f32; 3] = loop {
                        let candidate = std::array::from_fn(|_| 2. * self.game_random.draw() as f32 / 32767. - 1.);
                        if candidate.iter().map(|value| value * value).sum::<f32>() <= 1. { break candidate; }
                    };
                    position[0] += point[0] * radius;
                    position[2] += point[2] * radius;
                }
                em2_spawns::place(&mut entity, position, self.entities[marker].runtime_rotation);
                let owner = first_owner + planned.len();
                planned.push(em2_spawns::Pending {scene, name: scene_name.clone(), spawner, owner, definition: entity, snap_to_ground});
                population.push((owner, slot));
            }
        }
        self.spawns.next_identity = next_identity;
        let mut handles = Vec::with_capacity(planned.len());
        for pending in planned {
            let file = pending.scene_file();
            let batch = SceneEntities::decode(&[file], std::slice::from_ref(&pending.name))?;
            let entity = batch.entities.into_iter().next().context("Spawned template has no placed root")?;
            let owner = pending.owner;
            ensure!(owner == self.entities.len(), "Spawned owner order changed");
            self.register_spawn_entity(scene, entity, batch.hidden.contains(&0), group.as_deref(), registry)?;
            self.spawns.pending.push_back(pending);
            handles.push(owner);
        }
        self.spawns.population.insert(spawner, population);
        Ok(Some(handles))
    }

    /// Clone an FX template (palettes/fx) at the owner's pose through the dynamic spawn path.
    fn spawn_named_fx(&mut self, owner: usize, template: &str, registry: &mut Scripts) -> Result<Option<usize>> {
        let Some(templates) = self.templates.clone() else { return Ok(None); };
        let Some(position) = self.entity_position(owner) else { return Ok(None); };
        let mut next_identity = self.spawns.next_identity;
        let mut entity = templates.instantiate(template, &mut next_identity)?.entity;
        super::em2_spawns::place(&mut entity, position, self.entities[owner].runtime_rotation);
        self.spawns.next_identity = next_identity;
        let scene = self.source_keys[owner].0;
        let pending = super::em2_spawns::Pending { scene, name: self.entities[owner].scene.clone(), spawner: owner,
            owner: self.entities.len(), definition: entity, snap_to_ground: false };
        let file = pending.scene_file();
        let batch = SceneEntities::decode(&[file], std::slice::from_ref(&pending.name))?;
        let runtime = batch.entities.into_iter().next().context("FX template has no placed root")?;
        let effect = self.register_spawn_entity(scene, runtime, batch.hidden.contains(&0), None, registry)?;
        self.spawns.pending.push_back(pending);
        Ok(Some(effect))
    }

    /// Retire fire-and-forget effects that have no authored LifetimeComponent.
    fn expire_named_fx(&mut self) {
        let now = self.time;
        let mut index = 0;
        while index < self.fx_expiry.len() {
            let (effect, at) = self.fx_expiry[index];
            if now >= at {
                if !self.retired.contains(&effect) && !self.removal_queue.contains(&effect) { self.removal_queue.push_back(effect); }
                self.fx_expiry.swap_remove(index);
            } else { index += 1; }
        }
    }

    fn register_spawn_entity(&mut self, scene: usize, entity: RuntimeEntity, hidden: bool, group: Option<&str>, scripts: &mut Scripts) -> Result<usize> {
        let owner = self.entities.len();
        let key = (scene, entity.id);
        ensure!(!self.ids.contains_key(&entity.id), "Spawned identity collision");
        let mut groups = entity_groups(&entity)?;
        if let Some(group) = group { groups.push(group.to_owned()); }
        scripts.register_entity(owner, &entity.name, &groups)?;
        if let Err(error) = Self::bind_outputs(&mut self.outputs, owner, &entity, self.player, scripts) {
            self.outputs.remove_owner(owner);
            scripts.unregister_entity(owner)?;
            return Err(error);
        }
        self.source_keys.push(key);
        self.source_owners.insert(key, owner);
        self.ids.insert(entity.id, owner);
        if hidden { self.hidden.insert(owner); }
        self.entities.push(entity);
        Ok(owner)
    }

    pub(super) fn take_spawns(&mut self) -> Vec<super::em2_spawns::Pending> {
        self.spawns.pending.drain(..).filter_map(|mut pending| {
            if self.retired.contains(&pending.owner) { return None; }
            let entity = &self.entities[pending.owner];
            super::em2_spawns::place(&mut pending.definition, entity.transform[12..15].try_into().unwrap(), entity.runtime_rotation);
            Some(pending)
        }).collect()
    }

    pub(super) fn spawn_templates(&self) -> Result<std::sync::Arc<super::em2_children::Templates>> {
        self.templates.clone().context("Spawn template catalog unavailable")
    }

    pub(super) fn spawn_identity(&self) -> u32 { self.spawns.next_identity }
    pub(super) fn reserve_spawn_identity(&mut self, last_issued: u32) {
        self.spawns.next_identity = self.spawns.next_identity.max(last_issued);
    }

    pub(super) fn install_spawn_runtime(&mut self, pending: &super::em2_spawns::Pending, batch: SceneEntities,
        graph: &super::em2_children::Graph, cameras: super::gamebryo_camera::State,
        files: &[epic_mickey_lib_rs::packfile::VirtualFile], draw_base: usize,
        jigsaws: Vec<super::scene_static_collision::JigsawPaint>, scripts: &mut Scripts,
        globals: &mut super::em2_global_state::State,
    ) -> Result<()> {
        let SceneEntities {entities, hidden, prototypes, ..} = batch;
        let mut entities = entities.into_iter();
        let root = entities.next().context("Spawn world has no root")?;
        ensure!(root.id == self.entities[pending.owner].id, "Spawn world root identity changed");
        self.entities[pending.owner].transform = root.transform;
        self.entities[pending.owner].runtime_rotation = root.runtime_rotation;
        let mut owners = vec![pending.owner];
        for (index, entity) in entities.enumerate() {
            owners.push(self.register_spawn_entity(pending.scene, entity, hidden.contains(&(index + 1)), None, scripts)?);
        }
        self.spawns.prototypes.append(prototypes, pending.scene);
        self.install_children_at(graph, pending.scene)?;
        self.gamebryo_cameras.append_resolved(cameras, |owner| owners[owner], draw_base);
        self.jigsaw_paint.extend(Self::jigsaw_placements(&self.source_owners, jigsaws)?);
        for file in files.iter().filter(|file| file.path.to_ascii_lowercase().ends_with(".lua")) {
            scripts.import_source(&file.path, &file.data)?;
            scripts.with_world_host(|lua,name,args| globals.call(lua,name,args), |scripts| scripts.ensure_resource_module(&file.path))?;
        }
        let layer = self.entities[self.player].components.iter().find(|c| c.class_name == "PhysicsRigidBodyCharacterComponent")
            .and_then(|component| property(component, "Collision Layer")).and_then(|value| value.as_u64())
            .context("Player collision layer missing")?;
        for owner in owners {
            let source = &self.entities[owner..=owner];
            self.timers.admit(source, owner, &mut self.game_random);
            self.spline_followers.admit(owner, source);
            self.scene_emitters.admit(owner, source, files);
            self.sequences.admit(source, owner, files)?;
            Self::prepare_prefabs(source, owner, scripts, &mut self.source_errors)?;
            Self::admit_triggers(&mut self.queries, source, owner, layer, &mut self.volumes, &mut self.source_errors);
            self.pickups.admit(source, owner, &mut self.source_errors);
            if lifetime_remaining(&source[0]).is_some_and(|value| value > 0.) { self.active_lifetimes.insert(owner); }
            if source[0].components.iter().any(|c| c.class_name == "UsableComponent") { self.usable_owners.push(owner); }
        }
        Ok(())
    }

    pub(super) fn finish_spawn(&mut self, pending: &super::em2_spawns::Pending, result: Result<()>, scripts: &mut Scripts) -> Result<()> {
        if let Err(error) = result {
            self.spawns.failed += 1;
            self.spawns.last_failure = Some(format!("{}: {error:#}", pending.definition.name));
            self.removal_queue.push_back(pending.owner);
            return self.flush_removals(scripts);
        }
        self.spawns.published += 1;
        self.outputs.emit(pending.owner, "OnSpawnedDynamically", pending.owner, self.time);
        if !self.retired.contains(&pending.spawner) {
            self.outputs.emit(pending.spawner, "OnSpawnerSpawned", pending.owner, self.time);
        }
        Ok(())
    }

    pub(super) fn spin_active(&self) -> bool { self.spin.active }

    pub(super) fn stop_spin_animation(&mut self) {
        if self.spin.active {
            self.spin.animation_stopped(if self.spin_hit_owners.is_empty() {
                self.spin_config.whiff_wait
            } else {
                self.spin_config.wait
            });
        }
    }

    fn is_spin_target(&self, owner: usize) -> bool {
        owner != self.player
            && !self.hidden.contains(&owner)
            && !self.retired.contains(&owner)
            && !self.spin_hit_owners.contains(&owner)
            && (spin_stimulus_component(&self.entities[owner].components).is_some()
                || has_on_stimulus_io(&self.entities[owner].components))
    }

    pub(super) fn advance_spin(&mut self, world: &mut super::scene_static_collision::Loaded,
        position: [f32; 3], grounded: bool, pressed: bool, step: f32,
    ) -> Result<()> {
        let allowed = self.players[0].enabled && !self.playtest_input_restricted()
            && !self.playtest_dialogue_blocks_input() && self.abilities.basic_enabled(self.player, "Spin").unwrap_or(false);
        if pressed {
            if let Some(event) = self.spin.start(if grounded { 0 } else { 1 }, allowed) {
                self.spin_hit_owners.clear();
                self.spin_time_left = self.spin_config.timeout;
                self.script_animation.push_back((self.player, event));
                self.spin_starts += 1;
            }
        }
        if self.spin.update(step, self.spin_config.period) && allowed {
            let center = world.spin_center(position);
            let targets = world.deferred_spin_targets(center, self.spin_config.range, |source| {
                self.source_owners.get(&source).is_some_and(|&owner| self.is_spin_target(owner))
            })?;
            for (source, target) in targets {
                let owner = self.source_owners[&source];
                if !world.spin_has_line_of_sight(center, target, source) { continue; }
                self.spin_hit_owners.insert(owner);
                self.apply_spin_damage(owner)?;
            }
            // Also hit dynamically moved/spawned entities (e.g. spline-following
            // Fantasia Brooms or runtime-spawned breakables) within spin range.
            let radius_sq = (self.spin_config.range + 0.5).powi(2);
            let mut live_hits = Vec::new();
            for owner in 0..self.entities.len() {
                if !self.is_spin_target(owner) { continue; }
                if let Some(pos) = super::em2_script_pose::position(&self.entities[owner]) {
                    let dx = pos[0] - center[0];
                    let dy = pos[1] - center[1];
                    let dz = pos[2] - center[2];
                    if dx * dx + dy * dy + dz * dz <= radius_sq {
                        live_hits.push(owner);
                    }
                }
            }
            for owner in live_hits {
                if self.spin_hit_owners.insert(owner) {
                    self.apply_spin_damage(owner)?;
                }
            }
        }
        if self.spin.active {
            self.spin_time_left -= step;
            if self.spin_time_left <= 0. { self.stop_spin_animation(); }
        }
        Ok(())
    }

    fn apply_spin_damage(&mut self, owner: usize) -> Result<()> {
        let entity = &self.entities[owner];
        let vulnerability = spin_stimulus_component(&entity.components);
        let health_comp = entity.components.iter().find(|c| c.class_name == "HealthComponent");
        if vulnerability.is_none() && !has_on_stimulus_io(&entity.components) {
            return Ok(());
        }
        // Spin::Fire in EM2 emits Breakable (5) and Spin (8) alongside knockback.
        // Sparsely serialized PC components use zero for absent multipliers.
        let mut stimuli = [(5u32, 0.0f32), (8u32, 0.0f32)];
        if let Some(vulnerability) = vulnerability {
            let number = |name| property(vulnerability, name).and_then(|value| value.as_f64()).unwrap_or(0.) as f32;
            for ((_, output), (multiplier, threshold)) in stimuli.iter_mut().zip([
                ("Breakable Vulnerability", "Breakable Threshold"), ("Spin Vulnerability", "Spin Threshold"),
            ]) {
                let threshold = number(threshold);
                if !super::vulnerability::rejected(self.spin_config.stimulus, threshold, None) {
                    *output = self.spin_config.stimulus * number(multiplier);
                    if property(vulnerability, "_ThresholdDamageType").and_then(|value| value.as_i64()) == Some(1) {
                        *output -= threshold;
                    }
                }
            }
        } else {
            // Entity listens to OnStimulus without a VulnerabilityComponent; deliver base spin stimulus.
            stimuli[1].1 = self.spin_config.stimulus;
        }
        let has_positive = stimuli.iter().any(|&(_, amt)| amt > 0.0);
        if has_positive {
            self.outputs.emit_combat(owner, "OnStimulus", Some(self.player), self.time, &stimuli);
        }
        let Some(component) = health_comp else {
            if has_positive {
                self.spin_damage_count += 1;
                self.last_spin_hit = Some((entity.name.clone(), 0));
            }
            return Ok(());
        };
        let property_int = |name| property(component, name).and_then(|value| value.as_i64()).and_then(|value| i32::try_from(value).ok());
        let Some((health, maximum)) = property_int("Health").zip(property_int("MaxHealth")) else { return Ok(()); };
        let authored = super::health::Authored {
            health, maximum, infinite: property(component, "InfiniteHealth").and_then(|value| value.as_bool()).unwrap_or(false),
        };
        let amount = super::health::stimulus_damage(&stimuli, false)?;
        let state = self.combat_health.entry(owner).or_insert_with(|| super::health::Runtime::new(&authored));
        let duration = property(component, "InvulnerabilityTime").and_then(|value| value.as_f64()).unwrap_or(0.) as f32;
        if !super::health::alive(state.health, u8::from(authored.infinite))
            || !state.damage(amount, authored.infinite, false, self.time, duration)? { return Ok(()); }
        self.spin_damage_count += 1;
        self.last_spin_hit = Some((entity.name.clone(), state.health));
        self.outputs.emit_combat(owner, "OnDamage", Some(self.player), self.time, &stimuli);
        if state.take_death() {
            if let Some(sound) = property(component, "NoHealthSFX").and_then(|value| value.as_str()).filter(|name| !name.is_empty()) {
                self.audio_posts.post(&self.audio, owner, sound)?;
            }
            self.outputs.emit(owner, "OnDeath", self.player, self.time);
            if property_int("NoHealthAction") == Some(2) {
                // Keep the handle valid until dispatch has resolved all OnDeath rows.
                self.set_hidden_recursive(owner, true)?;
                self.pending_collision_membership.push_back((self.source_keys[owner], false));
            }
        }
        Ok(())
    }

    pub fn playtest_input_restricted(&self)->bool {self.cutscene_input.restricted(0)}
    pub(super) fn player_movement_enabled(&self) -> bool { !self.movement_input_disabled.contains(&self.player) }
    pub(super) fn take_cursor_center_request(&mut self) -> bool { std::mem::take(&mut self.center_mouse_cursor) }
    fn move_script_body(&mut self, owner: usize, position: [f32; 3]) {
        let rotation = self.entities[owner].runtime_rotation;
        self.script_poses.patrol_pose(&mut self.entities, owner, position, rotation);
        self.script_body_positions.insert(owner, position);
    }
    fn send_igc_started(&mut self) -> Result<()> {
        let has_dead_player = self.players.iter().filter(|slot| slot.enabled)
            .filter_map(|slot| slot.entity).any(|owner|
                self.combat_health.get(&owner).is_some_and(|state| state.health <= 0));
        self.game_state_events.igc_started(has_dead_player)
    }

    fn set_named_component_disabled(&mut self, owner: usize, index: usize, disabled: bool) {
        let class = self.entities[owner].components[index].class_name.as_str();
        match class {
            "UsableComponent" => {
                if disabled { self.disabled_usables.insert(owner); }
                else { self.disabled_usables.remove(&owner); }
            }
            "SplineFollowerComponent" => self.spline_followers.set_disabled(owner, disabled),
            _ => {}
        }
        if disabled { self.disabled_components.insert((owner, index)); }
        else { self.disabled_components.remove(&(owner, index)); }
    }

    fn set_supported_disabled(&mut self,owner:usize,disabled:bool)->Result<()> {
        let has_usable = self.entities[owner].components.iter().any(|c|c.class_name=="UsableComponent");
        let has_emitter = self.entities[owner].components.iter().any(|c|c.class_name=="ParticleSystemControllerComponent");
        let has_rotator = self.entities[owner].components.iter().any(|c|c.class_name=="RotatorComponent");
        let has_timer = self.entities[owner].components.iter().any(|c|c.class_name=="LogicTimerComponent");
        let has_audio = self.entities[owner].components.iter().any(|c|matches!(c.class_name.as_str(),"AudioControllerComponent"|"MultiPosSoundComponent"));
        let position=self.player_position();
        for volume in self.volumes.iter_mut().filter(|v|v.owner==owner) {
            if volume.disabled==disabled{continue;}
            let inside=!disabled&&self.players[0].enabled&&!self.hidden.contains(&owner)
                && self.queries.shape_penetration(volume.shape,position)?>0.;
            // PhysicsTriggerComponent::SetDisabled reconciles existing touches
            // before returning. Keep these transitions in the shared IO queue.
            if inside!=volume.inside {
                let output=if inside{self.entered+=1;"OnStartTouch"}else{self.exited+=1;"OnEndTouch"};
                self.outputs.emit(owner,output,self.player,self.time);
                volume.inside=inside;
            }
            volume.disabled=disabled;
        }
        if has_usable {if disabled{self.disabled_usables.insert(owner);}else{self.disabled_usables.remove(&owner);}}
        if has_emitter { self.scene_emitters.set_enabled(owner, !disabled); }
        if has_rotator {
            let rot = self.rotators.entry(owner).or_insert_with(|| RotatorState::from_entity(&self.entities[owner]));
            rot.disabled = disabled;
            if disabled { rot.active = false; }
        }
        if has_timer {
            let cmd = if disabled { "TimerDisable" } else { "TimerEnable" };
            let _ = self.timers.command(owner, cmd, None, &mut self.entities[owner], &mut self.game_random);
        }
        if has_audio {
            if disabled { self.active_audio_effects.remove(&owner); }
            else { self.active_audio_effects.insert(owner); }
        }
        self.spline_followers.set_disabled(owner, disabled);
        Ok(())
    }
    fn set_camera_attributes(&mut self,registry:&Scripts,lua:&mlua::Lua,args:mlua::MultiValue,for_player:bool)->Result<()> {
        // PC f17160 pops the last entity argument. It applies to the current
        // script entity only if that entity is one of PlayerManager's owners.
        // ForPlayer (PC f17260) pops player first only with two or more
        // arguments, then the override. A null player selects both slots.
        let mut args=args;
        let target=if for_player && args.len()>1 {registry.resolve_native_entity_argument(lua,args.pop_back().unwrap())?}else{None};
        let Some(owner)=registry.resolve_native_entity_argument(lua,args.pop_back().unwrap_or(mlua::Value::Nil))? else{return Ok(());};
        if !self.entities.get(owner).is_some_and(|entity|entity.components.iter().any(|c|c.class_name=="CameraOverrideComponent")){return Ok(());}
        let context=if for_player {target}else{registry.current_callback_context()?.entity};
        let selected=self.players.iter().position(|slot|slot.entity.is_some() && slot.entity==context);
        if (!for_player || target.is_some()) && selected.is_none(){return Ok(());}
        for index in 0..self.players.len() {
        if selected.is_some_and(|slot|slot!=index) || self.players[index].entity.is_none(){continue;}
        let entities=&self.entities;let retired=&self.retired;
        let changed=self.cameras[index].overrides.push(owner,|candidate| {
            if retired.contains(&candidate) || !registry.has_entity(candidate){return Ok(None);}
            let component=entities[candidate].components.iter().find(|c|c.class_name=="CameraOverrideComponent")
                .context("Camera stack owner lost its override component")?;
            Ok(Some(super::camera_overrides::priority(component)?))
        })?;
        if changed {
            if let Some(selected)=self.cameras[index].overrides.selected {
                let component=self.entities[selected].components.iter().find(|c|c.class_name=="CameraOverrideComponent")
                    .context("Selected camera override is absent")?;
                let ids=&self.ids;
                self.cameras[index].apply(selected,component,|id|ids.get(&id).copied().map(Some)
                    .with_context(||format!("Unresolved camera override entity GUID {id}")))?;
            }
        }
        }
        Ok(())
    }
    fn set_camera_values(&mut self,registry:&Scripts,lua:&mlua::Lua,name:&str,args:mlua::MultiValue)->mlua::Result<mlua::MultiValue> {
        let reset=name.starts_with("Reset");
        let request=if reset {super::em2_camera_data::Request::parse_reset(lua,args)?}else{super::em2_camera_data::Request::parse(lua,args)?};
        let target=registry.resolve_native_entity_argument(lua,request.target.clone())?;
        let selected=if target.is_none() {None}else{self.players.iter().position(|p|p.entity==target)};
        // PCf15280: null handle selects both slots; an entity which matches
        // neither player selects none. Disabled slots lack camera owners.
        if target.is_some()&&selected.is_none(){return Ok(mlua::MultiValue::new());}
        let dataset=if name.contains("Travel"){2}else if name.contains("Combat"){3}else{1};
        for index in 0..2 {
            if selected.is_some_and(|slot|slot!=index)||self.players[index].entity.is_none(){continue;}
            let camera=&mut self.cameras[index];
            if reset {camera.data.reset(dataset,request.duration)}else{camera.data.write(dataset,&request)}.map_err(mlua::Error::external)?;
            let tracker=self.camera_trackers.iter().find(|t|t.binding.slot==index);
            camera.data.dispatch(&mut PcCameraReceiver {tracker}).map_err(mlua::Error::external)?;
        }
        Ok(mlua::MultiValue::new())
    }
    pub(super) fn take_follow_camera_snap(&mut self)->Option<[Option<f32>;5]> {self.follow_camera_snap.take()}

    fn drain_camera_clear(&mut self)->Result<()> {
        loop {
            let pending=self.pending_camera_clear.as_ref().context("Camera reset request is absent")?;
            let Some(&index)=pending.slots.get(pending.next_slot) else {
                self.pending_camera_clear=None;return Ok(());
            };
            let duration=pending.duration;
            let player=self.players[index].entity.filter(|owner|!self.retired.contains(owner));
            let outgoing = if index == 0 { self.control_camera_frame } else { None };
            let component_present=player.is_some_and(|owner|self.entities[owner].components.iter().any(|c|c.class_name=="MickeyPlayerControllerComponent"));
            let precision=super::pc_float::Precision::Single;
            let defaults=if duration==0. {
                let profile=self.cameras[index].data.profiles.as_ref().context("Camera reset needs its active dataset")?;
                let forward=player.map_or([0.,1.],|owner|{
                    let rotation=self.entities[owner].runtime_rotation;
                    [rotation[2],rotation[8]]
                });
                // Feed the inherited hint reset from the active dataset and
                // the local player's facing into the shared follow camera.
                Some([profile.evaluate(0,precision)?,(-forward[1]).atan2(-forward[0]),
                    profile.evaluate(2,precision)?.to_radians(),profile.evaluate(3,precision)?,profile.evaluate(4,precision)?])
            }else{None};
            if self.cameras[index].clear_plan.is_none() {
                let manager=self.camera_manager.as_ref().context("Camera reset requires the initialized default-camera manager")?;
                let tracker=self.camera_trackers.iter().find(|t|t.binding.slot==index)
                    .is_some_and(|t|!self.retired.contains(&t.owner)&&self.entities[t.owner].components.iter().any(|c|c.class_name=="EntityTrackerComponent"));
                self.cameras[index].begin_clear(super::em2_camera_reset::Input {
                    duration,player:component_present,tracker,hud2d:self.hud.hud2d,faded:self.hud.faded,desired_cursor:self.hud.desired_cursor,
                    // Controller resolves these from the original registered CVars.
                    look_ahead:false,ledge_check:false,auto_level:false,default_fov:manager.lens.default_fov,
                })?;
            }
            let hud=&mut self.hud;
            let constraints=&mut self.player_constraints;
            let guardians=&mut self.guardians;
            let presentation = &mut self.gamebryo_cameras;
            let mut reset=CameraResetWorld::default();
            self.cameras[index].drain_clear(|operation| {
                use super::em2_camera_reset::Operation::*;
                match operation {
                    DesiredCursor(value)=>hud.set_desired_cursor(value),
                    Hud2D(value)=>hud.set_hud2d(value),
                    Cursor(value)=>hud.set_cursor(value),
                    Constraint2D(value)=>constraints.set_active(index,value,player,|_owner,_kind,_before,_after| {
                        Ok(())
                    })?,
                    ReturnToGame(seconds) if index == 0 => presentation.release_control_point(outgoing, seconds)?,
                    GuardianVisible(value)=>{
                        struct Effects;
                        impl super::guardians::Effects for Effects {
                            fn recompute(&mut self)->Result<bool>{Ok(true)}
                            fn present(&mut self,_:bool)->Result<()>{Ok(())}
                        }
                        guardians.set_visible(value,&mut Effects)?;
                    },
                    _=>{}
                }
                Ok(())
            },|restore|restore.restore(component_present,|_group,_|Ok(())),
            &mut reset,defaults,Some(precision)).with_context(||format!("Camera reset slot {index}"))?;
            if index==0 && reset.snaps.iter().any(Option::is_some) {self.follow_camera_snap=Some(reset.snaps);}
            self.pending_camera_clear.as_mut().unwrap().next_slot+=1;
        }
    }
    fn capture_checkpoint(
        &mut self,
        request: em2_checkpoint::Request,
        registry: &Scripts,
        globals: &super::em2_global_state::State,
    ) -> Result<()> {
        if !em2_checkpoint::accepts_capture(self.cutscene_input.current()) {
            self.checkpoint.pending.get_or_insert(request);
            return Ok(());
        }
        self.checkpoint.pending = None;
        self.checkpoint.unresolved_marker = None;
        let mut spawns = self.checkpoint.spawns;
        if request.resolve_spawns {
            for (spawn, marker) in spawns.iter_mut().zip(&request.markers) {
                let entity = if marker.is_empty() { None } else {
                    registry.first_live_group_member(marker)?
                        .filter(|owner| !self.retired.contains(owner))
                        .and_then(|owner| self.entities.get(owner))
                };
                let Some(entity) = entity else {
                    self.checkpoint.unresolved_marker = Some(marker.clone());
                    return Ok(());
                };
                *spawn = Some(em2_checkpoint::Spawn::from_entity(entity));
            }
        }
        self.checkpoint.spawns = spawns;
        let snapshot = std::sync::Arc::new(em2_checkpoint::Snapshot {
            state: self.level.current_state_name().into(),
            request,
            spawns,
            time: self.time,
            globals: globals.clone(),
            items: self.items.checkpoint(),
            abilities: self.abilities.checkpoint(&self.entities),
            music: self.music.clone(),
            quest_path: self.quest_path.clone(),
        });
        let save_dir = self.save_dir.clone().unwrap_or_else(em2_checkpoint::default_save_dir);
        if let Err(err) = em2_checkpoint::write_slot(&save_dir, self.save_slot, &snapshot) {
            log::warn!("EM2 checkpoint disk save failed: {err:#}");
        }
        self.checkpoint.latest = Some(snapshot);
        self.checkpoint.captures += 1;
        Ok(())
    }

    pub fn configure_save_slot(&mut self, dir: Option<std::path::PathBuf>, slot: usize) {
        self.save_dir = dir;
        self.save_slot = slot;
    }

    pub fn hud_currencies(&self) -> (i32, i32, i32) {
        (
            self.items.currency("ETicket").unwrap_or(0),
            self.items.currency("ScrapMetal").unwrap_or(0),
            self.items.currency("Pins").unwrap_or(0),
        )
    }

    pub fn set_whole_model_painted(&mut self, owner: usize, painted: bool, instigator: Option<usize>) {
        self.whole_model_painted.insert(owner, painted);
        if let Some(comp) = self.entities[owner].components.iter_mut()
            .find(|c| c.class_name == "PaintThinnerCounterComponent")
        {
            if let Some(prop) = comp.properties.iter_mut().find(|p| p.name == "CounterStart") {
                prop.value = serde_json::json!(if painted { 1.0 } else { 0.0 });
            }
        }
        // Toggle collision membership and visual alpha register for toon props.
        let is_toon = self.entities[owner].components.iter().any(|c| {
            matches!(c.class_name.as_str(), "PaintThinnerCounterComponent" | "ToonComponent" | "PhysicsComponent")
        });
        if is_toon {
            self.pending_collision_membership.push_back((self.source_keys[owner], painted));
            self.pending_material_registers.entry((owner, 0)).or_default()[3] = Some(if painted { 1.0 } else { 0.22 });
        }
        let output = if painted { "OnFullyPainted" } else { "OnFullySketched" };
        self.outputs.emit_optional(owner, output, instigator.filter(|&id| !self.retired.contains(&id)), self.time);
    }

    pub(super) fn request_checkpoint_restore(&mut self) -> bool {
        self.checkpoint.request_restore()
    }

    pub(super) fn checkpoint_restore_requested(&self) -> bool {
        self.checkpoint.restore_requested()
    }

    pub(super) fn take_checkpoint_restore(&mut self) -> Option<em2_checkpoint::Restore> {
        self.checkpoint.take_restore()
    }

    pub(super) fn take_level_change(&mut self) -> Option<(String, LevelProgress)> {
        let destination = self.pending_level.take()?;
        Some((destination, LevelProgress { items: self.items.checkpoint(), quest_path: self.quest_path.clone(),
            abilities: self.abilities.level_slots() }))
    }

    pub(super) fn restore_level_progress(&mut self, progress: &LevelProgress) -> Result<()> {
        self.items.restore_checkpoint(&progress.items)?;
        self.quest_path.clone_from(&progress.quest_path);
        self.abilities.restore_level_slots(&progress.abilities, self.players.map(|slot| slot.entity));
        Ok(())
    }

    /// A direct start into a later level has no save or level transition to carry the
    /// abilities the campaign unlocked earlier (the tutorial unlocks them in Yen Sid's Lab).
    /// Unlock the standard set before the level's own scripts run, so authored locks still win.
    pub(super) fn unlock_campaign_abilities(&mut self) -> Result<()> {
        const UNLOCKED: &[&str] = &["Use", "Jump", "Bounce", "Spin", "Brush", "PaintBlast", "ThinnerBlast"];
        let player = self.player;
        for name in UNLOCKED {
            if self.abilities.basic_unlocked(player, name).is_ok() {
                self.abilities.set_lock(0, player, name, true, [true; 2])?;
            }
        }
        Ok(())
    }

    pub(super) fn restore_checkpoint(
        &mut self,
        restore: &em2_checkpoint::Restore,
        scripts: &mut Scripts,
    ) -> Result<()> {
        let snapshot = &restore.snapshot;
        ensure!(snapshot.state == self.level.current_state_name(), "Wrong level state for EM2 checkpoint");
        self.items.restore_checkpoint(&snapshot.items)?;
        self.abilities.restore_checkpoint(&snapshot.abilities, &self.ids)?;
        self.music = snapshot.music.clone();
        self.quest_path = snapshot.quest_path.clone();
        self.checkpoint.restore(restore);
        scripts.schedule_pc_checkpoint_callback(&snapshot.request.callback, &snapshot.request.markers, self.player)
    }

    pub(super) fn resume_script_clock(&mut self, previous_ticks: u64) {
        self.script_clock = super::game_clock::ScriptClock::continue_from_ticks(previous_ticks);
    }

    fn combat_health_source(&self, owner: usize) -> Option<super::health::Authored> {
        let component = self.entities[owner].components.iter().find(|c| c.class_name == "HealthComponent")?;
        let int = |name| property(component, name).and_then(|value| i32::try_from(value.as_i64()?).ok());
        Some(super::health::Authored {
            health: int("Health")?,
            maximum: int("MaxHealth")?,
            infinite: property(component, "InfiniteHealth").and_then(|value| value.as_bool()).unwrap_or(false),
        })
    }

    fn write_combat_health(&mut self, owner: usize, source: &super::health::Authored, value: i32) {
        let state = self.combat_health.entry(owner).or_insert_with(|| super::health::Runtime::new(source));
        if state.set_health(value, source.maximum) {
            if let Some(field) = self.entities[owner].components.iter_mut()
                .find(|component| component.class_name == "HealthComponent")
                .and_then(|component| component.properties.iter_mut().find(|field| field.name == "Health"))
            {
                field.value = value.into();
            }
        }
    }

    fn call_native(
        &mut self,
        lua: &mlua::Lua,
        name: &str,
        args: mlua::MultiValue,
        registry: &mut Scripts,
        globals: &mut super::em2_global_state::State,
    ) -> mlua::Result<mlua::MultiValue> {
        use mlua::{FromLua,Value};
        match name {
            "GetGameTime" | "GetElapsedTime" => Ok(self.script_clock.query(name)),
            "ActivateSplitScreen" => {
                self.split_screen_requested = true;
                self.cameras[0].data.split_screen = true;
                self.cameras[1].data.split_screen = true;
                Ok(mlua::MultiValue::new())
            }
            "DeactivateSplitScreen" | "SetFullScreen" => {
                self.split_screen_requested = false;
                self.cameras[0].data.split_screen = false;
                self.cameras[1].data.split_screen = false;
                Ok(mlua::MultiValue::new())
            }
            "SetHorizontalSplit" => {
                self.split_horizontal = true;
                Ok(mlua::MultiValue::new())
            }
            "SetVerticalSplit" => {
                self.split_horizontal = false;
                Ok(mlua::MultiValue::new())
            }
            // These PC exports register real callbacks whose bodies return
            // zero Lua values after argument decoding, with no world mutator.
            "BeginFogChanges" | "BucketMemoryReport"
            | "ClearOverrideSpawnTransform" | "Decrease3DStrength" | "Increase3DStrength"
            | "IsCurrentDialogPlaying" | "LoadPinBoard" | "NotifyFairySketchHit"
            | "SetFogType" => {
                Ok(mlua::MultiValue::new())
            }
            // 0xf2ab20 and 0xf2aae0 return these literal PC retail flags.
            "IsGen3Platform" | "IsOnlineEnabled" => Ok(mlua::MultiValue::from_vec(vec![
                Value::Boolean(name == "IsGen3Platform"),
            ])),
            // 0xed9620 decodes two entities and pushes the integer zero.
            "SetConstraintPlane" => Ok(mlua::MultiValue::from_vec(vec![Value::Integer(0)])),
            "GetTickCountInMilliseconds" => Ok(mlua::MultiValue::from_vec(vec![
                Value::Number(f64::from(super::game_clock::pc_milliseconds()?)),
            ])),
            "GetTicketCount" | "ResetTicketCount" | "GetCurrency" | "SetCurrency" | "AddCurrency" | "SpendCurrency" => {
                // 956320/956370 always select ticket slot 0. 97f7e0/982180 resolve a named slot.
                let mut args = args;
                let value = if matches!(name, "SetCurrency" | "AddCurrency" | "SpendCurrency") {
                    Some(super::score_state::integer_argument(lua, args.pop_back().unwrap_or(Value::Nil))?)
                } else { (name == "ResetTicketCount").then_some(0) };
                let currency = if name.ends_with("TicketCount") {
                    "ETicket".to_owned()
                } else {
                    let value = mlua::String::from_lua(args.pop_back().unwrap_or(Value::Nil), lua)?;
                    value.to_str()?.split('\0').next().unwrap_or_default().to_owned()
                };
                if let Some(value) = value {
                    match name {
                        "AddCurrency" => self.items.add_currency(&currency, value),
                        "SpendCurrency" => self.items.spend_currency(&currency, value),
                        _ => self.items.set_currency(&currency, value),
                    }.map_err(mlua::Error::external)?;
                    Ok(mlua::MultiValue::new())
                } else {
                    let value = self.items.currency(&currency).map_err(mlua::Error::external)?;
                    Ok(mlua::MultiValue::from_vec(vec![Value::Integer(value as mlua::Integer)]))
                }
            }
            "GiveCurrencyItem" => {
                let mut args = args;
                let quantity = if args.len() > 1 {
                    super::score_state::integer_argument(lua, args.pop_back().unwrap_or(Value::Nil))?
                } else { 1 };
                let key = mlua::String::from_lua(args.pop_back().unwrap_or(Value::Nil), lua)?;
                self.items.give_currency_item(key.to_str()?.split('\0').next().unwrap_or_default(), quantity)
                    .map_err(mlua::Error::external)?;
                Ok(mlua::MultiValue::new())
            }
            "PlayerPickup_SetPendingActivation" => {
                // PC a46ea0 reads the optional delay and calls the pickup's activation setter.
                let delay = f32::from_lua(args.get(1).cloned().unwrap_or(Value::Number(0.)), lua)?;
                if !delay.is_finite() { return Err(mlua::Error::external("Invalid pickup activation time")); }
                if let Some(owner) = registry.resolve_native_entity_argument(lua, args.front().cloned().unwrap_or(Value::Nil))? {
                    self.pickups.set_pending(owner, self.time, delay);
                }
                Ok(mlua::MultiValue::new())
            }
            "GetFacing" | "GetUp" | "GetLeft" => {
                // 959ac0/959b60/959c00 select the Z/Y/X rotation column via 96c610.
                let owner = registry.resolve_native_entity_argument(lua, args.back().cloned().unwrap_or(Value::Nil))?
                    .filter(|owner| !self.retired.contains(owner));
                let Some(owner) = owner else { return Ok(mlua::MultiValue::new()); };
                let axis = match name { "GetLeft" => 0, "GetUp" => 1, _ => 2 };
                super::lua_vector::rotation_axis(lua, self.entities[owner].runtime_rotation, axis)
            }
            "GetDistanceBetweenEntities" | "GetDistanceSquaredBetweenEntities"
            | "GetXZDistanceBetweenEntities" | "GetXZDistanceSquaredBetweenEntities" => {
                // 100f950..100fb86 resolve both handles and use a zero transform position
                // for a missing entity through 96c480.
                let position = |index| -> mlua::Result<[f32; 3]> {
                    let owner = registry.resolve_native_entity_argument(lua, args.get(index).cloned().unwrap_or(Value::Nil))?
                        .filter(|owner| !self.retired.contains(owner));
                    Ok(owner.and_then(|owner| self.entity_position(owner)).unwrap_or_default())
                };
                let index = args.len().saturating_sub(2);
                let [x, y, z] = super::physics::sub(position(index)?, position(index + 1)?);
                let mut square = x * x + z * z;
                if !name.starts_with("GetXZ") { square += y * y; }
                let distance = if name.contains("Squared") { square } else { square.sqrt() };
                Ok(mlua::MultiValue::from_vec(vec![Value::Number(f64::from(distance))]))
            }
            "IsHidden" => {
                let hidden = registry.resolve_native_entity_argument(lua, args.back().cloned().unwrap_or(Value::Nil))?
                    .is_some_and(|owner| !self.retired.contains(&owner) && self.hidden.contains(&owner));
                Ok(mlua::MultiValue::from_vec(vec![Value::Boolean(hidden)]))
            }
            "GetElementCount" => {
                // PC 100f740 pushes a number even when the owner or field is absent.
                let name = lua.coerce_string(args.back().cloned().unwrap_or(Value::Nil))?;
                let owner = registry.resolve_native_entity_argument(lua,
                    args.get(args.len().saturating_sub(2)).cloned().unwrap_or(Value::Nil))?
                    .filter(|owner| !self.retired.contains(owner));
                let mut count = 0;
                if let (Some(owner), Some(name)) = (owner, name) {
                    let name = name.to_str()?;
                    let name = name.split('\0').next().unwrap_or_default();
                    let field = self.entities[owner].components.iter().flat_map(|c| &c.properties)
                        .find(|field| field.name == name);
                    count = field.map_or(0, |field| field.value.as_array().map_or(1, Vec::len));
                    if name == "Child Entities" {
                        count = count.max(self.child_links.iter().filter(|(parent, _, _)| *parent == owner).count());
                    }
                }
                Ok(mlua::MultiValue::from_vec(vec![Value::Integer(count as mlua::Integer)]))
            }
            "IsPlayerAIControlled" => {
                // 9781d0 considers the primary and control modes 0/3 human.
                let slot = i32::from_lua(args.back().cloned().unwrap_or(Value::Integer(0)), lua)?;
                let ai = slot > 0 && self.players.get(slot as usize).is_some_and(|player| !matches!(player.control_type, 0 | 3));
                Ok(mlua::MultiValue::from_vec(vec![Value::Boolean(ai)]))
            }
            // PC a17740 consumes the slot argument and returns a literal false.
            "IsPlayerMoveControlled" => Ok(mlua::MultiValue::from_vec(vec![Value::Boolean(false)])),
            "IsAlive" | "IsPlayer" | "IsCharacter" => {
                let owner = registry.resolve_native_entity_argument(lua, args.back().cloned().unwrap_or(Value::Nil))?
                    .filter(|owner| !self.retired.contains(owner));
                let value = owner.is_some_and(|owner| match name {
                    // 958f90 -> 977a10 checks the primary and human secondary, not the AI buddy.
                    "IsPlayer" => self.players.iter().enumerate().any(|(slot, state)|
                        state.enabled && state.entity == Some(owner) && (slot == 0 || matches!(state.control_type, 0 | 3))),
                    "IsCharacter" => super::entity_component_lookup::has_character_component(
                        self.entities[owner].components.iter().map(|component| component.class_name.as_str())),
                    _ => {
                        // 959020 -> 96efe0 requires health or a paint counter. Use the
                        // live health override before considering authored paint status.
                        let health = self.combat_health_source(owner).map(|source|
                            super::health::alive(self.combat_health.get(&owner).map_or(source.health, |state| state.health), u8::from(source.infinite)));
                        let counter = self.entities[owner].components.iter().find(|c|
                            c.class_name == "PaintThinnerCounterComponent");
                        let thinned = counter.and_then(|component| {
                            let value = property(component, "CounterStart")?.as_f64()?;
                            let limit = property(component, "ThinnerThreshold")?.as_f64()?;
                            Some(value <= limit)
                        });
                        super::entity_liveness::alive(true, true, health, counter.is_some(),
                            || if thinned == Some(true) { 2 } else { 0 })
                    }
                });
                Ok(mlua::MultiValue::from_vec(vec![Value::Boolean(value)]))
            }
            "SplineFollower_HasSplinePath" | "SplineFollower_SetDisabled" | "SplineFollower_TeleportToKnot"
            | "SetSplineFollowerInitialSpeed" | "SplineFollower_StopAtPosition" => {
                let owner = registry.resolve_native_entity_argument(lua, args.front().cloned().unwrap_or(Value::Nil))?
                    .filter(|owner| !self.retired.contains(owner));
                if name == "SplineFollower_HasSplinePath" {
                    return Ok(mlua::MultiValue::from_vec(vec![Value::Boolean(owner.is_some_and(|owner| self.spline_followers.has_path(owner)))]));
                }
                let Some(owner) = owner else { return Ok(mlua::MultiValue::new()); };
                let parameter = args.get(1).cloned().unwrap_or(Value::Nil);
                match name {
                    "SplineFollower_SetDisabled" => self.spline_followers.set_disabled(owner, super::actor_scripts::native_boolean(lua, parameter)?),
                    "SetSplineFollowerInitialSpeed" => self.spline_followers.set_speed(owner, f32::from_lua(parameter, lua)?).map_err(mlua::Error::external)?,
                    "SplineFollower_TeleportToKnot" => {
                        let target = registry.resolve_native_entity_argument(lua, parameter)?.filter(|knot| !self.retired.contains(knot));
                        if let Some(knot) = target.filter(|knot| self.spline_followers.teleport(owner, *knot)) {
                            let position = self.entities[knot].transform[12..15].try_into().unwrap();
                            self.move_script_body(owner, position);
                        }
                    }
                    "SplineFollower_StopAtPosition" => {
                        let k0 = registry.resolve_native_entity_argument(lua, args.get(1).cloned().unwrap_or(Value::Nil))?
                            .filter(|k| !self.retired.contains(k));
                        let k1 = registry.resolve_native_entity_argument(lua, args.get(2).cloned().unwrap_or(Value::Nil))?
                            .filter(|k| !self.retired.contains(k));
                        let frac = lua.coerce_number(args.get(3).cloned().unwrap_or(Value::Number(0.)))?.unwrap_or(0.) as f32;
                        let t = frac.clamp(0., 1.);
                        if let (Some(a), Some(b)) = (k0, k1) {
                            let pa: [f32; 3] = self.entities[a].transform[12..15].try_into().unwrap();
                            let pb: [f32; 3] = self.entities[b].transform[12..15].try_into().unwrap();
                            let pos = [pa[0] + (pb[0] - pa[0]) * t, pa[1] + (pb[1] - pa[1]) * t, pa[2] + (pb[2] - pa[2]) * t];
                            self.move_script_body(owner, pos);
                            self.spline_followers.set_disabled(owner, true);
                        }
                    }
                    _ => unreachable!(),
                }
                Ok(mlua::MultiValue::new())
            }
            "StartEmitterByName" | "StartEmitterByNameFireForget" | "StopEmitterByName" => {
                // FXComponent templates (BreakableFX, UsableFX...) created on demand at the
                // owner, like the original FX manager. Stop retires the persistent instance.
                let owner = registry.resolve_native_entity_argument(lua, args.front().cloned().unwrap_or(Value::Nil))?;
                let template = lua.coerce_string(args.get(1).cloned().unwrap_or(Value::Nil))?
                    .map(|s| s.to_str().map(|s| s.split(' ').next().unwrap_or_default().to_owned()))
                    .transpose()?.unwrap_or_default();
                let Some(owner) = owner.filter(|_| !template.is_empty()) else { return Ok(mlua::MultiValue::new()); };
                let key = (owner, template.to_ascii_lowercase());
                if name == "StopEmitterByName" {
                    if let Some(effect) = self.named_fx.remove(&key) {
                        if !self.retired.contains(&effect) && !self.removal_queue.contains(&effect) { self.removal_queue.push_back(effect); }
                    }
                    return Ok(mlua::MultiValue::new());
                }
                if name == "StartEmitterByName" && self.named_fx.get(&key).is_some_and(|e| !self.retired.contains(e)) {
                    return Ok(mlua::MultiValue::new());
                }
                match self.spawn_named_fx(owner, &template, registry) {
                    Ok(Some(effect)) => {
                        if name == "StartEmitterByName" { self.named_fx.insert(key, effect); }
                        else if !self.active_lifetimes.contains(&effect) {
                            // Fire-and-forget with no authored lifetime: keep it long enough to play out.
                            self.fx_expiry.push((effect, self.time + 4.0));
                        }
                    }
                    Ok(None) => {}
                    Err(error) => log::debug!("EM2 FX {template}: {error:#}"),
                }
                Ok(mlua::MultiValue::new())
            }
            "ForceSpawn" => {
                let mut args = args;
                let count = u32::from_lua(args.pop_back().unwrap_or(Value::Integer(0)), lua)?;
                let owner = registry.resolve_native_entity_argument(lua, args.pop_back().unwrap_or(Value::Nil))?;
                let Some(owner) = owner.filter(|owner| !self.retired.contains(owner)) else { return Ok(mlua::MultiValue::new()); };
                let Some(handles) = self.force_spawn(owner, count as usize, registry).map_err(mlua::Error::external)?
                    else { return Ok(mlua::MultiValue::new()); };
                let values = lua.create_table_with_capacity(handles.len(), 0)?;
                for (index, handle) in handles.into_iter().enumerate() {
                    values.raw_set(index + 1, registry.entity_value(handle)?)?;
                }
                Ok(mlua::MultiValue::from_vec(vec![Value::Table(values)]))
            }
            "ForcePainted" | "ForceSketched" | "ForcePaintedPop" | "ForceSketchedPop" => {
                // b69250..b694a4 resolve an optional instigator. Both variants
                // publish the same material/collision endpoint; transition FX are pending.
                let pop = name.ends_with("Pop");
                let target = if (pop && args.len() == 2) || (!pop && args.len() > 1) {
                    args.len() - 2
                } else {
                    args.len().saturating_sub(1)
                };
                let owner = registry.resolve_native_entity_argument(lua, args.get(target).cloned().unwrap_or(Value::Nil))?;
                let instigator = registry.resolve_native_entity_argument(lua, args.get(target + 1).cloned().unwrap_or(Value::Nil))?;
                if let Some(owner) = owner.filter(|owner| !self.retired.contains(owner)) {
                    if self.jigsaw_paint.contains_key(&owner) {
                        self.pending_jigsaw_paint.push_back(JigsawPaintRequest {
                            owner, painted: name.starts_with("ForcePainted"), instigator, piece: None,
                        });
                    } else {
                        self.set_whole_model_painted(owner, name.starts_with("ForcePainted"), instigator);
                    }
                }
                Ok(mlua::MultiValue::new())
            }
            "Jigsaw_GetPercentagePainted" => {
                // PC aa07e0 pushes the a8 snapshot followed by the live a9fc50 ratio.
                let owner = registry.resolve_native_entity_argument(lua, args.back().cloned().unwrap_or(Value::Nil))?;
                self.jigsaw_queries += 1;
                let values = owner.and_then(|owner| self.jigsaw_paint.get(&owner))
                    .map_or([0., 0.], |state| [state.previous, state.pieces.percentage()]);
                Ok(mlua::MultiValue::from_vec(values.into_iter().map(|value| Value::Number(f64::from(value))).collect()))
            }
            "QueueBrainEvent" => {
                let owner = registry.resolve_native_entity_argument(lua, args.front().cloned().unwrap_or(Value::Nil))?
                    .filter(|owner| !self.retired.contains(owner));
                let Some(owner) = owner else { return Ok(mlua::MultiValue::new()); };
                let event = lua.coerce_integer(args.get(1).cloned().unwrap_or(Value::Nil))?.unwrap_or(0) as i32;
                if self.entities[owner].components.iter().any(|component| component.class_name == "AIBuddyBrainComponent") {
                    let _ = self.patrol.buddy_command(owner, self.player, event);
                }
                Ok(mlua::MultiValue::new())
            }
            "GetNumPlayers" => {
                // PC 977ff0 calls the InputManager's human assignment count (a21c80).
                let humans = self.players.iter().filter(|slot| slot.enabled && slot.control_type == 0).count();
                Ok(mlua::MultiValue::from_vec(vec![Value::Integer(humans as mlua::Integer)]))
            }
            "SetPlayerRevivable" | "SetPlayerUnrevivable" => {
                // PC 978530/9785b0 update the matched player slot's revive flag.
                let owner = registry.resolve_native_entity_argument(lua, args.front().cloned().unwrap_or(Value::Nil))?;
                if let Some(owner) = owner.filter(|owner| !self.retired.contains(owner)) {
                    if let Some(slot) = self.players.iter_mut().find(|slot| slot.entity == Some(owner)) {
                        slot.revivable = name == "SetPlayerRevivable";
                    }
                }
                Ok(mlua::MultiValue::new())
            }
            "IsSideScrollEnabled" => {
                // PC 978440 ORs the two PlayerManager constraint-active bytes.
                let active = self.player_constraints.slots.iter().any(|slot| slot.active);
                Ok(mlua::MultiValue::from_vec(vec![Value::Boolean(active)]))
            }
            "EnableSideScrollConstraint" | "DisableSideScrollConstraint" => {
                // PC fd1680/fd1750 require a live track owner and player handle.
                let tracks = registry.resolve_native_entity_argument(lua, args.front().cloned().unwrap_or(Value::Nil))?;
                let player = registry.resolve_native_entity_argument(lua, args.get(1).cloned().unwrap_or(Value::Nil))?;
                let track_owner = tracks.filter(|owner| !self.retired.contains(owner) && self.entities[*owner].components.iter()
                    .any(|component| component.class_name == "CameraOverrideTracksComponent"));
                if track_owner.is_some() && player.is_some() {
                    if let Some(slot) = self.players.iter().position(|slot| slot.entity == player) {
                        self.player_constraints.set_active(slot, name == "EnableSideScrollConstraint", player, |_, _, _, _| Ok(()))
                            .map_err(mlua::Error::external)?;
                    }
                }
                Ok(mlua::MultiValue::new())
            }
            "#bwx_math_random" => super::lua_random::pc_random(lua, args, &mut self.game_random),
            "#bwx_math_randomseed" => super::lua_random::pc_seed(lua, args, &mut self.game_random),
            "IsValidHandle" | "Exists" => {
                // PC 9590b0 reports success only if the handle resolves in the world.
                let valid = registry.resolve_native_entity_argument(lua, args.back().cloned().unwrap_or(Value::Nil))?
                    .is_some_and(|owner| !self.retired.contains(&owner));
                Ok(mlua::MultiValue::from_vec(vec![Value::Boolean(valid)]))
            }
            "SetNextPatrolNode" | "ClearNextPatrolNode" | "ResumePatrol" => {
                let owner = registry.resolve_native_entity_argument(lua, args.front().cloned().unwrap_or(Value::Nil))?
                    .filter(|owner| !self.retired.contains(owner));
                if let Some(owner) = owner {
                    if name == "ResumePatrol" {
                        self.patrol.resume(owner);
                    } else {
                        let target = if name == "SetNextPatrolNode" {
                            let target = registry.resolve_native_entity_argument(lua, args.get(1).cloned().unwrap_or(Value::Nil))?
                                .filter(|target| !self.retired.contains(target));
                            if target.is_none() { return Ok(mlua::MultiValue::new()); }
                            target
                        } else { None };
                        if let Some(previous) = self.patrol.set(owner, target, &self.entities) {
                            self.outputs.emit(previous, "OnLeftPatrolNode", owner, self.time);
                        }
                    }
                }
                Ok(mlua::MultiValue::new())
            }
            "Rumble" => {
                // PC a1bf90 reads the optional channel and the duration from the Lua stack.
                let channel = args.get(2).map(|value| i32::from_lua(value.clone(), lua)).transpose()?.unwrap_or(0);
                let duration = lua.coerce_number(args.get(1).cloned().unwrap_or(Value::Nil))?.unwrap_or(0.) as f32;
                if duration.is_finite() && duration > 0. {
                    let enabled = super::config_value::boolean(self.settings.get("PlayerRumble").map(String::as_str))
                        .map_err(mlua::Error::external)?;
                    self.feedback.rumble(channel as u32, duration, enabled);
                }
                Ok(mlua::MultiValue::new())
            }
            "TimerEnable" | "TimerDisable" | "TimerToggle" | "TimerForceFire" | "TimerSetInterval"
            | "TimerIntervalLeft" | "TimerReset" | "TimerSetMinRandomInterval" | "TimerSetMaxRandomInterval" => {
                let owner = registry.resolve_native_entity_argument(lua, args.front().cloned().unwrap_or(Value::Nil))?
                    .filter(|owner| !self.retired.contains(owner));
                let Some(owner) = owner else { return Ok(mlua::MultiValue::new()); };
                let scalar = args.get(1).map(|value| f32::from_lua(value.clone(), lua)).transpose()?;
                let (event, result) = self.timers.command(owner, name, scalar, &mut self.entities[owner], &mut self.game_random)
                    .map_err(mlua::Error::external)?;
                if let Some(high) = event { self.emit_timer(owner, high); }
                Ok(mlua::MultiValue::from_vec(result.map(|time| Value::Number(time.into())).into_iter().collect()))
            }
            "ShakeCamera" => {
                // f1b560 initializes all six generator fields to zero before popping arguments.
                let mut values = [0.; 6];
                for (out, arg) in values.iter_mut().zip(&args) {
                    *out = lua.coerce_number(arg.clone())?.unwrap_or(0.) as f32;
                }
                let subject = registry.resolve_native_entity_argument(lua, args.get(6).cloned().unwrap_or(Value::Nil))?;
                if values[0] > 0. && subject.is_none_or(|owner| owner == self.player) {
                    self.feedback.shake(values).map_err(mlua::Error::external)?;
                }
                Ok(mlua::MultiValue::new())
            }
            "GetConfigVariableBool" | "GetConfigVariableFloat" | "GetConfigVariableString" => {
                // PC config accessors 955e50, 955fe0, and 955cc0 share the
                // ConfigFiles.ini / cmdline.txt values used by the live world.
                let key = lua.coerce_string(args.back().cloned().unwrap_or(Value::Nil))?;
                let key = key.as_ref().map(|text| text.to_str()).transpose()?;
                let value = key.as_deref().and_then(|key| {
                    let key = key.split('\0').next().unwrap_or("");
                    self.settings.get(key).map(String::as_str)
                });
                let value = match name {
                    "GetConfigVariableBool" => Value::Boolean(super::config_value::boolean(value).map_err(mlua::Error::external)?),
                    "GetConfigVariableFloat" => Value::Number(f64::from(
                        super::config_value::decimal_float(value.unwrap_or("")).map_err(mlua::Error::external)?
                    )),
                    _ => Value::String(lua.create_string(value.unwrap_or(""))?),
                };
                Ok(mlua::MultiValue::from_vec(vec![value]))
            }
            "SetFacing" => {
                let mut args=args;
                let facing=args.pop_back().unwrap_or(Value::Nil);
                let owner=registry.resolve_native_entity_argument(lua,args.pop_back().unwrap_or(Value::Nil))?;
                let Some(owner)=owner.filter(|owner|!self.retired.contains(owner)) else {return Ok(mlua::MultiValue::new());};
                let Value::UserData(facing)=facing else {return Err(mlua::Error::external("SetFacing requires a vector4"));};
                let direction=(*facing.borrow::<super::lua_vector::Vector4>()?).normalized3()?;
                let rotation=super::facing_rotation::from_direction(direction.0).map_err(mlua::Error::external)?;
                let entity=&mut self.entities[owner];
                let position=entity.transform[12..15].try_into().unwrap();
                entity.runtime_rotation=rotation;
                entity.transform=super::render_transform::from_entity(rotation,position,entity.authored_scale);
                if owner==self.player {
                    self.igc_player_writes.push_back(super::em2_igc_control::PlayerWrite::Facing(rotation[2].atan2(rotation[8])));
                }
                Ok(mlua::MultiValue::new())
            }
            "DisableMotion_Player"|"EnableMotion_Player"|"DisableMotion"|"EnableMotion"|"DriveMotionWithPhysics"|"FallFromAir"=>{
                use super::em2_igc_control::PlayerWrite;
                let owner=if args.is_empty() {Some(self.player)} else {
                    registry.resolve_native_entity_argument(lua,args.back().cloned().unwrap_or(Value::Nil))?
                };
                if owner==Some(self.player) {
                    let write=match name {
                        "EnableMotion_Player"|"EnableMotion"=>PlayerWrite::Motion(true),
                        "FallFromAir"=>PlayerWrite::FallFromAir,
                        // Animation owns the player during the projector poses.
                        // The shared controller resumes at the scripted handoff.
                        _=>PlayerWrite::Motion(false),
                    };
                    self.igc_player_writes.push_back(write);
                }
                Ok(mlua::MultiValue::new())
            }
            "ClearCutSceneStack"=>{
                for index in 0..self.cutscene_input.slots.len() {
                    while self.cutscene_input.slots[index].count!=0 {
                        self.cutscene_input.apply(index,false).map_err(mlua::Error::external)?;
                    }
                }
                Ok(mlua::MultiValue::new())
            }
            "AddBlockToList"|"UpdateBlocks"|"LoseFocusBlocks"|"ClearBlockTable"=>{
                match name {
                    "AddBlockToList"=>{
                        let owner=registry.resolve_native_entity_argument(lua,args.back().cloned().unwrap_or(Value::Nil))?;
                        if let Some(owner)=owner.filter(|owner|!self.retired.contains(owner)) {
                            if let Some(position)=super::em2_script_pose::position(&self.entities[owner]) {
                                self.floating_blocks.entry(owner).or_insert_with(|| {
                                    let floor=self.entities[owner].name.to_ascii_lowercase().contains("ysl_yensidslab_brushroom.risingfloorsection");
                                    (position,floor)
                                });
                            }
                        }
                    }
                    "UpdateBlocks"=>self.update_floating_blocks().map_err(mlua::Error::external)?,
                    _=>{
                        if self.floating_blocks_moving {
                            self.audio_posts.post(&self.audio,self.player,"Stop_sfx_YSL_LargeRockMoves").map_err(mlua::Error::external)?;
                            self.floating_blocks_moving=false;
                        }
                        if name=="ClearBlockTable" {self.floating_blocks.clear();}
                    }
                }
                Ok(mlua::MultiValue::new())
            }
            "GetPosition" => {
                // PC 0x9598e0 / 0x96c480 returns a zero vector for a missing
                // entity or transform. The fourth word is also zero.
                let owner = registry.resolve_native_entity_argument(lua, args.back().cloned().unwrap_or(Value::Nil))?;
                let [x, y, z] = owner.filter(|owner| !self.retired.contains(owner))
                    .and_then(|owner| self.entities.get(owner))
                    .and_then(super::em2_script_pose::position).unwrap_or_default();
                let vector = lua.create_userdata(super::lua_vector::Vector4([x, y, z, 0.]))?;
                Ok(mlua::MultiValue::from_vec(vec![Value::UserData(vector)]))
            }
            "MoveToEntity" | "TeleportToEntity" => {
                // Both PC registrations use 959560. The third argument
                // defaults to ground snap, and the target contributes its
                // world translation and rotation (96fb30 → 96ec90).
                let first = args.len().saturating_sub(4);
                let from = registry.resolve_native_entity_argument(lua, args.get(first).cloned().unwrap_or(Value::Nil))?;
                let to = registry.resolve_native_entity_argument(lua, args.get(first + 1).cloned().unwrap_or(Value::Nil))?;
                let (Some(owner), Some(target)) = (from, to) else { return Ok(mlua::MultiValue::new()) };
                if self.retired.contains(&owner) || self.retired.contains(&target) {
                    return Ok(mlua::MultiValue::new());
                }
                let Some(position) = super::em2_script_pose::position(&self.entities[target]) else {
                    return Ok(mlua::MultiValue::new());
                };
                let rotation = self.entities[target].runtime_rotation;
                let character = self.entities[owner].components.iter()
                    .any(|component| component.class_name.ends_with("MotionControllerComponent"));
                let grounded = character && args.get(first + 2)
                    .map_or(Ok(true), |value| super::em2_hud::pc_boolean(lua, value.clone()))?;
                if owner == self.player {
                    self.igc_player_writes.push_back(super::em2_igc_control::PlayerWrite::Pose {
                        position, rotation, ground_snap: grounded,
                    });
                    let entity = &mut self.entities[owner];
                    entity.runtime_rotation = rotation;
                    entity.transform = super::render_transform::from_entity(rotation, position, entity.authored_scale);
                } else {
                    self.script_poses.teleport(&mut self.entities, owner, position, rotation, character)
                        .map_err(mlua::Error::external)?;
                    if grounded {
                        self.entity_teleports.push_back(EntityTeleport { owner, position, rotation });
                    } else {
                        self.entity_teleports_applied += 1;
                    }
                }
                Ok(mlua::MultiValue::new())
            }
            "RemovePhysicsFromWorld" | "AddPhysicsToWorld" => {
                // PC 9d4370/9d4410 resolve the last argument to an entity
                // and invoke the physics component's world-membership hook.
                let owner = registry.resolve_native_entity_argument(lua, args.back().cloned().unwrap_or(Value::Nil))?;
                if let Some(owner) = owner.filter(|owner| !self.retired.contains(owner)) {
                    self.pending_collision_membership.push_back((self.source_keys[owner], name == "AddPhysicsToWorld"));
                }
                Ok(mlua::MultiValue::new())
            }
            "SetTransformation" => {
                let mut args = args;
                let facing = args.pop_back().unwrap_or(Value::Nil);
                let position = args.pop_back().unwrap_or(Value::Nil);
                let owner = registry.resolve_native_entity_argument(lua, args.pop_back().unwrap_or(Value::Nil))?;
                if let Some(owner) = owner.filter(|owner| !self.retired.contains(owner)) {
                    let vector = |argument: Value| -> mlua::Result<[f32; 4]> {
                        let Value::UserData(value) = argument else {
                            return Err(mlua::Error::external("SetTransformation expects vector4 values"));
                        };
                        let vector = *value.borrow::<super::lua_vector::Vector4>()?;
                        Ok(vector.0)
                    };
                    self.script_poses.set_transform(&mut self.entities, owner, vector(position)?, vector(facing)?)
                        .map_err(mlua::Error::external)?;
                }
                Ok(mlua::MultiValue::new())
            }
            "SetParentEntity" | "ClearParent" => {
                let mut args = args;
                let parent = if name == "SetParentEntity" {
                    registry.resolve_native_entity_argument(lua, args.pop_back().unwrap_or(Value::Nil))?
                        .filter(|owner| !self.retired.contains(owner))
                } else { None };
                let child = registry.resolve_native_entity_argument(lua, args.pop_back().unwrap_or(Value::Nil))?;
                if let Some(child) = child.filter(|owner| !self.retired.contains(owner)) {
                    self.script_poses.set_parent(&self.entities, child, parent).map_err(mlua::Error::external)?;
                }
                Ok(mlua::MultiValue::new())
            }
            "AnimEvent" => {
                // PC 0xa2b4e0 -> 0xa2ada0 admits the integer event through
                // the AnimationComponent. Havok resolves its local symbol.
                let mut args = args;
                let event = i32::from_lua(args.pop_back().unwrap_or(Value::Integer(0)), lua)?;
                let owner = registry.resolve_native_entity_argument(lua, args.pop_back().unwrap_or(Value::Nil))?;
                if let Some(owner) = owner.filter(|owner| !self.retired.contains(owner)) {
                    if self.entities[owner].components.iter().any(|component| component.class_name == "AnimationComponent") {
                        let event = super::em2_animation_events::NAMES.get(event as usize).ok_or_else(|| {
                            mlua::Error::external(format!("Unknown EM2 animation event {event}"))
                        })?;
                        self.script_animation.push_back((owner, *event));
                    }
                }
                Ok(mlua::MultiValue::new())
            }
            "SaveGameToMemory" => {
                let request = em2_checkpoint::Request::from_lua(lua, &args)?;
                self.capture_checkpoint(request, registry, globals).map_err(mlua::Error::external)?;
                Ok(mlua::MultiValue::new())
            }
            "LoadGameFromMemory" => {
                let from_disk = args.front()
                    .map(|value| super::em2_hud::pc_boolean(lua, value.clone()))
                    .transpose()?
                    .unwrap_or(false);
                if from_disk {
                    let save_dir = self.save_dir.clone().unwrap_or_else(em2_checkpoint::default_save_dir);
                    if let Some(snapshot) = em2_checkpoint::read_slot(&save_dir, self.save_slot)
                        .map_err(mlua::Error::external)?
                    {
                        self.checkpoint.latest = Some(std::sync::Arc::new(snapshot));
                    }
                }
                self.request_checkpoint_restore();
                Ok(mlua::MultiValue::new())
            }
            // The shipped LoadLevel helper calls the PC wrapper at 0xec9080
            // (registration near 0xf2b21c). SceneApp consumes the request outside Lua.
            "TransitionToLevel" => {
                let Some(destination) = lua.coerce_string(args.back().cloned().unwrap_or(Value::Nil))? else {
                    return Ok(mlua::MultiValue::new());
                };
                let bytes = destination.as_bytes();
                let destination = std::str::from_utf8(bytes.split(|&byte| byte == 0).next().unwrap_or_default())
                    .map_err(mlua::Error::external)?.trim();
                if destination.is_empty() { return Ok(mlua::MultiValue::new()); }
                if destination.contains(['/', '\\']) || !destination.split_once('.').is_some_and(|(level, state)|
                    !level.is_empty() && !state.is_empty() && !state.contains('.')) {
                    return Err(mlua::Error::external(format!("Invalid EM2 destination state {destination}")));
                }
                self.pending_level = Some(destination.into());
                Ok(mlua::MultiValue::new())
            }
            "SetPlayerSpawnTransformEntity" => {
                let owner = registry.resolve_native_entity_argument(lua, args.front().cloned().unwrap_or(Value::Nil))?;
                if let Some(owner) = owner.filter(|owner| !self.retired.contains(owner)) {
                    let slot = match args.get(1) {
                        Some(value) => i32::from_lua(value.clone(), lua)?,
                        None => 0,
                    };
                    let spawn = self.checkpoint.spawns.get_mut(slot as usize)
                        .ok_or_else(|| mlua::Error::external(format!("Invalid PC spawn slot {slot}")))?;
                    let entity = self.entities.get(owner).ok_or_else(|| mlua::Error::external("PC spawn owner has no live transform"))?;
                    *spawn = Some(em2_checkpoint::Spawn::from_entity(entity));
                }
                Ok(mlua::MultiValue::new())
            }
            "AnimGBSequence"=>{
                // Optional restart/speed/start-time arguments (e.g. Prefab_Animate_Doors) are accepted;
                // the sequence still starts from its beginning at normal speed.
                let owner=registry.resolve_native_entity_argument(lua,args.front().cloned().unwrap_or(Value::Nil))?;
                let name=lua.coerce_string(args.get(1).cloned().unwrap_or(Value::Nil))?
                    .map(|s|s.to_str().map(|s|s.to_owned())).transpose()?.unwrap_or_default();
                if let Some(owner)=owner.filter(|_|!name.is_empty()) {
                    if self.gamebryo_cameras.prepared(owner) {self.gamebryo_cameras.request(owner,&name).map_err(mlua::Error::external)?;}
                    else {
                        // Emit OnAnimGBEnded only for finite non-looping sequences (never looping
                        // projector/idle/rest animations, which never end in retail Gamebryo).
                        let lower = name.to_ascii_lowercase();
                        let looping = lower.contains("loop") || lower.contains("idle") || lower.contains("rest")
                            || self.entities[owner].name.to_ascii_lowercase().contains("projector_screen");
                        if !looping {
                            self.pending_gb_end.retain(|(o, _)| *o != owner);
                            self.pending_gb_end.push((owner, 0.35));
                        }
                    }
                }
                Ok(mlua::MultiValue::new())
            }
            "AnimGBReset" => {
                if let Some(owner) = registry.resolve_native_entity_argument(lua, args.back().cloned().unwrap_or(Value::Nil))? {
                    self.gamebryo_cameras.reset(owner);
                }
                Ok(mlua::MultiValue::new())
            }
            "GrabCamera" => {
                let source = registry.resolve_native_entity_argument(lua, args.front().cloned().unwrap_or(Value::Nil))?;
                let focus = registry.resolve_native_entity_argument(lua, args.get(1).cloned().unwrap_or(Value::Nil))?
                    .filter(|owner| !self.retired.contains(owner));
                let mode = lua.coerce_integer(args.get(2).cloned().unwrap_or(Value::Nil))?.unwrap_or(0);
                let duration = lua.coerce_number(args.get(3).cloned().unwrap_or(Value::Nil))?.unwrap_or(0.) as f32;
                if !duration.is_finite() || duration < 0. { return Err(mlua::Error::external("Invalid marker camera duration")); }
                if let Some((source, frame)) = source.map(|source| {
                    self.sample_entity_camera(source, focus.and_then(|owner| self.entity_position(owner)))
                        .map(|frame| frame.map(|frame| (source, frame)))
                }).transpose().map_err(mlua::Error::external)?.flatten() {
                    self.gamebryo_cameras.grab_marker(frame, self.control_camera_frame, mode as u32, duration).map_err(mlua::Error::external)?;
                    self.marker_camera = Some((source, focus));
                } else if source.is_none() {
                    self.marker_camera = None;
                    self.gamebryo_cameras.release();
                }
                Ok(mlua::MultiValue::new())
            }
            "GrabCameraNif"=>{
                let owner=registry.resolve_native_entity_argument(lua,args.front().cloned().unwrap_or(Value::Nil))?;
                let _focus=registry.resolve_native_entity_argument(lua,args.get(1).cloned().unwrap_or(Value::Nil))?;
                if let Some(owner)=owner {
                    self.gamebryo_cameras.select_immediate(owner).map_err(mlua::Error::external)?;
                    self.marker_camera = None;
                }
                Ok(mlua::MultiValue::new())
            }
            "ReleaseCamera"=>{
                let mode = args.front().filter(|value| !matches!(value, Value::Nil)).cloned()
                    .map(|value| u32::from_lua(value, lua)).transpose()?.unwrap_or(0);
                let duration = lua.coerce_number(args.get(1).cloned().unwrap_or(Value::Nil))?.unwrap_or(0.);
                if !duration.is_finite() || duration < 0. || duration > f64::from(f32::MAX) {
                    return Err(mlua::Error::external("Invalid camera release duration"));
                }
                self.marker_camera = None;
                if duration == 0. || mode == 0 {
                    self.gamebryo_cameras.release();
                } else {
                    self.gamebryo_cameras.release_igc(duration as f32, mode).map_err(mlua::Error::external)?;
                }
                Ok(mlua::MultiValue::new())
            }
            "PlayIGC"=>{
                if args.is_empty(){return Ok(mlua::MultiValue::new());}
                if matches!(self.cutscene_input.current(),1|7){return Ok(mlua::MultiValue::new());}
                let name=lua.coerce_string(args.front().cloned().unwrap_or(Value::Nil))?
                    .map(|s|s.to_str().map(|s|s.to_owned())).transpose()?.unwrap_or_default();
                if name.is_empty(){return Ok(mlua::MultiValue::new());}
                // PC90bc40 ->6f1c10 pops a raw pointer, not an entity-name
                // query. Preserve a supplied handle even after retirement.
                let token=match args.get(1) {
                    Some(Value::LightUserData(value))=>value.0 as usize,
                    Some(value @ (Value::Table(_)|Value::Function(_)|Value::Thread(_)|Value::UserData(_)))=>value.to_pointer() as usize,
                    _=>0,
                };
                self.igc.prepare(&name).map_err(mlua::Error::external)?;
                self.igc_origin_token=token;
                self.bind_igc_sound_owners().map_err(mlua::Error::external)?;
                self.igc.start_playtest().map_err(mlua::Error::external)?;
                self.send_igc_started().map_err(mlua::Error::external)?;
                if self.marker_camera.take().is_some() { self.gamebryo_cameras.release(); }
                Ok(mlua::MultiValue::new())
            }
            "StartScriptedIGC" => {
                // PC a20940 raises synchronous IGC-start event 0xc2. It does
                // not acquire input or modify camera state. The native revive
                // listeners only act while a player or AI Oswald is puddled.
                self.send_igc_started().map_err(mlua::Error::external)?;
                Ok(mlua::MultiValue::new())
            }
            "PauseAllAI" | "UnpauseAllAI" => {
                // Native queues brain events 0x0d / 0x0e; publish at the AI boundary.
                // The optional handle is the event source, not a brain filter.
                self.pending_ai_pause = Some(name == "PauseAllAI");
                Ok(mlua::MultiValue::new())
            }
            "SetCharacterInConversation" => {
                let mut args = args;
                let active = super::actor_scripts::native_boolean(lua, args.pop_back().unwrap_or(Value::Nil))?;
                let owner = registry.resolve_native_entity_argument(lua, args.pop_back().unwrap_or(Value::Nil))?;
                if let Some(owner) = owner.filter(|owner| !self.retired.contains(owner)) {
                    self.patrol.set_conversation(owner, active);
                }
                Ok(mlua::MultiValue::new())
            }
            "EnableComponent" | "DisableComponent" => {
                let mut args = args;
                let component = lua.coerce_string(args.pop_back().unwrap_or(Value::Nil))?;
                let owner = registry.resolve_native_entity_argument(lua, args.pop_back().unwrap_or(Value::Nil))?;
                if let (Some(owner), Some(component)) = (owner.filter(|owner| !self.retired.contains(owner)), component) {
                    let bytes = component.as_bytes();
                    let component_name = bytes.split(|byte| *byte == 0).next().unwrap_or_default();
                    if let Some(index) = self.entities[owner].components.iter().position(|component|
                        super::component_names::runtime_name(&component.class_name)
                            .is_some_and(|runtime_name| runtime_name.as_bytes() == component_name)) {
                        self.set_named_component_disabled(owner, index, name == "DisableComponent");
                    }
                }
                Ok(mlua::MultiValue::new())
            }
            "EnableMovementInput" | "DisableMovementInput" => {
                // Steam PC 990d40/990de0 mutate movement bit 1 in both input
                // masks at +0x228/+0x22c. Aim and weapon input are independent.
                let owner = registry.resolve_native_entity_argument(lua, args.back().cloned().unwrap_or(Value::Nil))?;
                if let Some(owner) = owner.filter(|owner| !self.retired.contains(owner)
                    && self.entities[*owner].components.iter().any(|component|
                        matches!(component.class_name.as_str(), "MickeyPlayerControllerComponent" | "OswaldPlayerControllerComponent" | "BasicPlayerControllerComponent"))) {
                    if name == "DisableMovementInput" { self.movement_input_disabled.insert(owner); }
                    else { self.movement_input_disabled.remove(&owner); }
                }
                Ok(mlua::MultiValue::new())
            }
            "CenterMouseCursor" => {
                // Steam PC a1c090 writes the midpoint to both cursor channels.
                self.center_mouse_cursor = true;
                Ok(mlua::MultiValue::new())
            }
            "RestrictCutSceneInput"|"UnrestrictCutSceneInput"=>{
                let owner=registry.resolve_native_entity_argument(lua,args.back().cloned().unwrap_or(Value::Nil))?;
                for index in 0..2 {
                    let slot=self.players[index];
                    if !slot.enabled||slot.entity.is_none()||owner.is_some_and(|o|slot.entity!=Some(o)){continue;}
                    self.cutscene_input.apply(index,name=="RestrictCutSceneInput").map_err(mlua::Error::external)?;
                }
                Ok(mlua::MultiValue::new())
            }
            "Enable"|"Disable"=>{
                let owner=registry.resolve_native_entity_argument(lua,args.back().cloned().unwrap_or(Value::Nil))?;
                if let Some(owner)=owner.filter(|o|!self.retired.contains(o)) {
                    self.set_supported_disabled(owner,name=="Disable").map_err(mlua::Error::external)?;
                }
                Ok(mlua::MultiValue::new())
            }
            "Hide"|"Unhide"|"Show"=>{
                // PC100ab00/100ab50 call96c090 with true/false; Show aliases
                // the exact Unhide wrapper. Share tool-child visibility state.
                let owner=registry.resolve_native_entity_argument(lua,args.back().cloned().unwrap_or(Value::Nil))?;
                if let Some(owner)=owner.filter(|o|!self.retired.contains(o)) {
                    self.set_hidden_recursive(owner,name=="Hide").map_err(mlua::Error::external)?;
                }
                Ok(mlua::MultiValue::new())
            }
            "DestroyEntity"=>{
                // PC955b50 protects active human/AI players before95fc40 queues
                // world removal. Use the existing boundary and child lifecycle.
                let owner=registry.resolve_native_entity_argument(lua,args.back().cloned().unwrap_or(Value::Nil))?;
                if let Some(owner)=owner.filter(|o|!self.retired.contains(o)) {
                    if !self.players.iter().any(|p|p.enabled&&p.entity==Some(owner))&&!self.removal_queue.contains(&owner) {
                        self.removal_queue.push_back(owner);
                    }
                }
                Ok(mlua::MultiValue::new())
            }
            // PC 977840 consumes its unused bool; Wii U differs.
            "EnableSplitScreen"=>Ok(mlua::MultiValue::new()),
            "PlayerSetDripsVisible"=>{
                let mut values=args.into_vec();
                let visible=super::em2_hud::pc_boolean(lua,values.pop().unwrap_or(Value::Nil))?;
                let owner=registry.resolve_native_entity_argument(lua,values.pop().unwrap_or(Value::Nil))?
                    .filter(|o|self.entities[*o].components.iter().any(|c|c.class_name=="MickeyPlayerControllerComponent"));
                if let Some(owner)=owner {
                    if self.child_failures.contains_key(&owner){return Err(mlua::Error::external("Drip owner has failed child clones"));}
                    let visited=self.child_links.iter().filter(|(p,c,_)|*p==owner&&!self.retired.contains(c)).map(|(_,c,_)|*c).collect::<Vec<_>>();
                    let mut matched=Vec::new();
                    for &child in &visited {if self.entities[child].name.contains("mk_") {
                        //eda7f0 uses the direct entity hidden setter, not the
                        //recursive EntityUtils::SetHidden hook dispatch.
                        if visible{self.hidden.remove(&child);}else{self.hidden.insert(child);}matched.push(child);
                    }}
                    self.drip_request_count=self.drip_request_count.wrapping_add(1);self.last_drip_request=Some(serde_json::json!({"owner":owner,"visible":visible,"visited_children":visited.len(),"matched":matched,"force_restart":false}));
                }
                Ok(mlua::MultiValue::new())
            },
            "HidePlayerTool"|"UnhidePlayerTool"=>{
                let index=i32::from_lua(args.back().cloned().unwrap_or(Value::Integer(0)),lua)?;
                let index=usize::try_from(index).ok().filter(|i|*i<2).ok_or_else(||mlua::Error::external("Invalid PC tool player slot"))?;
                let owner=self.players[index].entity;
                let has_animation=owner.is_some_and(|o|self.entities[o].components.iter().any(|c|c.class_name=="AnimationComponent"));
                self.tools.set_hidden(index,name=="HidePlayerTool",owner,has_animation).map_err(mlua::Error::external)?;
                Ok(mlua::MultiValue::new())
            },
            "SetCurrencyMax" => {
                let max = i32::from_lua(args.back().cloned().unwrap_or(Value::Nil), lua)?;
                let currency = mlua::String::from_lua(args.front().cloned().unwrap_or(Value::Nil), lua)?;
                self.items.set_currency_max(currency.to_str()?.split('\0').next().unwrap(), max)
                    .map_err(mlua::Error::external)?;
                Ok(mlua::MultiValue::new())
            }
            "HasCollectible" | "CanObtainCollectible" | "GiveCollectible" | "GiveCollectibleNoPopup" => {
                let key = mlua::String::from_lua(args.back().cloned().unwrap_or(Value::Nil), lua)?;
                let key = key.to_str()?;
                let name_key = key.split('\0').next().unwrap();
                let result = match name {
                    "HasCollectible" => Some(Value::Boolean(self.items.has_collectible(name_key))),
                    "CanObtainCollectible" => Some(Value::Boolean(self.items.can_obtain_collectible(name_key))),
                    _ => {
                        self.items.obtain_collectible(name_key, name == "GiveCollectible").map_err(mlua::Error::external)?;
                        None
                    }
                };
                Ok(mlua::MultiValue::from_vec(result.into_iter().collect()))
            }
            "Unmute" => {
                self.audio_posts.unmute(&self.audio).map_err(mlua::Error::external)?;
                Ok(mlua::MultiValue::new())
            }
            "UnlockAbility"|"LockAbility"=>{
                let mut values=args.into_vec();
                let ability=lua.coerce_string(values.pop().unwrap_or(Value::Nil))?;
                let ability=ability.map(|v|v.as_bytes().to_vec()).unwrap_or_default();
                let ability=std::str::from_utf8(ability.split(|b|*b==0).next().unwrap_or_default()).map_err(mlua::Error::external)?;
                let owner=registry.resolve_native_entity_argument(lua,values.pop().unwrap_or(Value::Nil))?;
                if let Some(owner)=owner {
                    let index=self.players.iter().position(|p|p.entity==Some(owner))
                        .ok_or_else(||mlua::Error::external("PC ability operation has no valid player slot; original would index outside its slot array"))?;
                    self.abilities.set_lock(index,owner,ability,name=="UnlockAbility",[true;2]).map_err(mlua::Error::external)?;
                }
                Ok(mlua::MultiValue::new())
            },
            // PC 9c54f0/9c5580 use the registered Health integer property.
            "GetHealth" | "SetHealth" => {
                let index = if name == "SetHealth" { args.len().saturating_sub(2) } else { args.len().saturating_sub(1) };
                let owner = registry.resolve_native_entity_argument(lua, args.get(index).cloned().unwrap_or(Value::Nil))?
                    .filter(|owner| !self.retired.contains(owner));
                let authored = owner.and_then(|owner| self.combat_health_source(owner).map(|source| (owner, source)));
                if name == "SetHealth" {
                    let value = super::score_state::integer_argument(lua, args.back().cloned().unwrap_or(Value::Nil))?;
                    if let Some((owner, source)) = authored {
                        self.write_combat_health(owner, &source, value);
                    }
                    return Ok(mlua::MultiValue::new());
                }
                let health = authored.map_or(0, |(owner, source)| self.combat_health.get(&owner)
                    .map_or(source.health, |state| state.health));
                Ok(mlua::MultiValue::from_vec(vec![Value::Integer(health as mlua::Integer)]))
            }
            "GetCurrentCostumeName"=>Ok(mlua::MultiValue::from_vec(vec![Value::String(lua.create_string(self.items.current_costume())?)])),
            "SetCurrentCostume" => {
                if let Some(name_str) = lua.coerce_string(args.back().cloned().unwrap_or(Value::Nil))? {
                    self.items.set_costume(name_str.to_str()?.split('\0').next().unwrap_or_default());
                }
                Ok(mlua::MultiValue::new())
            }
            "GetChildEntityByIndex" => {
                // PC 0x9b5530 indexes the ChildComponent's ordered live handles.
                let index = u32::from_lua(args.get(1).cloned().unwrap_or(Value::Integer(0)), lua)? as usize;
                let owner = registry.resolve_native_entity_argument(lua, args.front().cloned().unwrap_or(Value::Nil))?;
                let child = owner.filter(|owner| !self.retired.contains(owner)).and_then(|owner| {
                    self.child_links.iter().filter(|(parent, _, _)| *parent == owner).nth(index).map(|(_, child, _)| *child)
                }).filter(|child| !self.retired.contains(child));
                Ok(mlua::MultiValue::from_vec(vec![if let Some(child) = child { registry.entity_value(child)? } else { Value::Nil }]))
            }
            "GetChildEntityByName" => {
                // PC 0x9b53e0 searches the owner's live ChildComponent list.
                if args.len() != 2 {
                    return Err(mlua::Error::external("GetChildEntityByName expects an entity and a child name"));
                }
                let requested = mlua::String::from_lua(args[1].clone(), lua)?;
                let requested = requested.to_str()?;
                let requested = super::child_entities::requested_name(&requested).map_err(mlua::Error::external)?;
                let found = registry.resolve_native_entity_argument(lua, args[0].clone())?
                    .filter(|parent| !requested.is_empty() && !self.retired.contains(parent))
                    .and_then(|parent| self.child_links.iter().find_map(|(owner, child, template)| {
                        (*owner == parent && !self.retired.contains(child)
                            && template.eq_ignore_ascii_case(requested)).then_some(*child)
                    }));
                let value = match found {
                    Some(child) => registry.entity_value(child)?,
                    None => Value::Integer(0),
                };
                Ok(mlua::MultiValue::from_vec(vec![value]))
            }
            "GetRelativePrefabEntity"=>{
                let mut values=args.into_vec();
                if values.len()!=2 {return Err(mlua::Error::external("Relative prefab lookup requires owner and suffix"));}
                let suffix=lua.coerce_string(values.pop().unwrap())?.ok_or_else(||mlua::Error::external("Relative prefab suffix is not a string"))?;
                let suffix=suffix.to_str()?.split('\0').next().unwrap_or("").to_owned();
                let owner=registry.resolve_native_entity_argument(lua,values.pop().unwrap())?.filter(|o|!self.retired.contains(o));
                let found=match owner {Some(owner)=>self.relative_prefab_entity(registry,owner,&suffix).map_err(mlua::Error::external)?,None=>None};
                // EM1 returns entity name 0 (not nil) when nothing matches
                Ok(mlua::MultiValue::from_vec(vec![match found {Some(index)=>registry.entity_value(index)?,None=>Value::Integer(0)}]))
            }
            "LevelManager_GetCurrentLevelName" | "LevelManager_GetCurrentState" | "LevelManager_GetCurrentInterior"
                | "LevelManager_SetCurrentState" | "LevelManager_HasStateFinishedStreaming"
                | "LevelManager_SetZoneStatusActive" | "LevelManager_SetZoneStatusUnloaded"
                | "LevelManager_WaitingForStreamingSync" | "LevelManager_HasZoneFinishedStreaming" | "BwxIsLevelLoadPending" => self.level.call(lua,name,args),
            "IsAnySequencePlaying" => Ok(mlua::MultiValue::from_vec(vec![Value::Boolean(self.sequences.is_any_playing())])),
            "FireSequence" | "ForceSequence" | "ForceInterruptSequence" | "IsSequencePlaying"=>{
                let interrupt = name == "ForceInterruptSequence";
                let forced = name == "ForceSequence";
                let query = name == "IsSequencePlaying";
                let mut args=args.into_vec();let count=args.len();
                let selector=if count>2 {i32::from_lua(args.pop().unwrap(),lua)?}else{0};
                let name=if count>1 {match args.pop().unwrap() {Value::Nil=>None,value=>Some(mlua::String::from_lua(value,lua)?)}}else{None};
                let bytes=name.as_ref().map(|s|s.as_bytes().to_vec());
                let name=bytes.as_ref().map(|bytes|std::str::from_utf8(bytes.split(|b|*b==0).next().unwrap_or_default())).transpose().map_err(mlua::Error::external)?;
                let owner=registry.resolve_native_entity_argument(lua,args.pop().unwrap_or(Value::Nil))?.filter(|owner|!self.retired.contains(owner));
                if query {
                    return Ok(mlua::MultiValue::from_vec(vec![Value::Boolean(self.sequences.is_playing(owner, name))]));
                }
                if interrupt {
                    return Ok(mlua::MultiValue::from_vec(vec![Value::Boolean(self.sequences.force_interrupt(owner, name))]));
                }
                let context=match selector {1=>self.players[0].entity.filter(|_|self.players[0].enabled),2=>self.players[1].entity.filter(|_|self.players[1].enabled),_=>None};
                let index=context.and_then(|owner|self.players.iter().position(|p|p.enabled && p.entity==Some(owner)));
                if self.sequences.prepare(owner,name,context,index,globals,forced).map_err(mlua::Error::external)? {
                    if self.sequences.present_prepared(globals,|source,owner|registry.schedule_story_source(source,owner)).map_err(mlua::Error::external)? {return Ok(mlua::MultiValue::new());}
                    return Err(mlua::Error::external(self.sequences.pending_description()));
                }
                Ok(mlua::MultiValue::new())
            },
            "StartFadeIn"|"StartFadeInNoHUD"|"StartFadeOut"|"HideHud"|"ShowHud"|"SetCursorOnly"|"SetLetterbox"|"GetLetterbox"=>self.hud.call(lua,name,args),
            "SetHudFor2D" => {
                let active = super::em2_hud::pc_boolean(lua, args.front().cloned().unwrap_or(Value::Boolean(false)))?;
                self.hud.set_hud2d(active);
                Ok(mlua::MultiValue::new())
            }
            "IsTextBoxDisplaying" => Ok(mlua::MultiValue::from_vec(vec![
                Value::Boolean(self.active_dialogue_line().is_some()),
            ])),
            "BwxQueueMovie"=>self.movies.lua(lua,args),
            "SetMusicEvent"|"SetMusicTarget"|"GetMusicEvent"|"GetMusicTarget"=>self.music.call(lua,name,args),
            "AddMusicStateOverride"|"ReplaceMusicStateOverride"|"RemoveMusicStateOverride"|"RemoveAllMusicStateOverride"=>{
                let posts=&mut self.audio_posts;
                self.music_overrides.call(lua,name,args,|group,state|posts.set_state(group,state))
            }
            "StartEmitters" | "StopEmitters" => {
                let owner = registry.resolve_native_entity_argument(lua, args.back().cloned().unwrap_or(Value::Nil))?;
                if let Some(owner) = owner.filter(|owner| !self.retired.contains(owner)
                    && self.entities[*owner].components.iter().any(|component| component.class_name == "ParticleSystemControllerComponent")) {
                    self.scene_emitters.set_enabled(owner, name == "StartEmitters");
                }
                Ok(mlua::MultiValue::new())
            }
            "AudioEffectStart" | "AudioEffectStop" => {
                // aba2a0/aba330 select the entity's AudioControllerComponent.
                // Preserve its activation at the world boundary for mixing.
                let owner = registry.resolve_native_entity_argument(lua, args.back().cloned().unwrap_or(Value::Nil))?;
                if let Some(owner) = owner.filter(|owner| !self.retired.contains(owner)
                    && self.entities[*owner].components.iter().any(|component| component.class_name == "AudioControllerComponent"))
                {
                    if name == "AudioEffectStart" { self.active_audio_effects.insert(owner); }
                    else { self.active_audio_effects.remove(&owner); }
                }
                Ok(mlua::MultiValue::new())
            }
            "AudioPostEventOn"=>{
                let mut args=args.into_vec();
                let name=String::from_lua(args.pop().unwrap_or(Value::Nil),lua)?;
                let owner=registry.resolve_native_entity_argument(lua,args.pop().unwrap_or(Value::Nil))?;
                if owner.is_none_or(|owner|self.retired.contains(&owner)){return Ok(mlua::MultiValue::new());}
                let name=name.split('\0').next().unwrap_or_default();
                let playing=self.audio_posts.post(&self.audio,owner.unwrap(),name).map_err(mlua::Error::external)?;
                Ok(mlua::MultiValue::from_vec(vec![Value::Integer(playing as mlua::Integer)]))
            }
            "AudioSetState"|"AudioSetSwitch"|"AudioStopPlaying"|"AudioStopPlayingOn"|"AudioStopPlayingAll"|"AudioSetParameter"=>{
                // names (states, switches, parameters, events) use the same Wwise name hash as events
                use super::audio_post72::Pending;
                let args=args.into_vec();
                let hash=|text:&str|super::em2_audio::event_id(text.split('\0').next().unwrap_or_default()).map_err(mlua::Error::external);
                let strings:Vec<String>=args.iter().filter_map(|v|match v {Value::String(s)=>Some(s.to_string_lossy().to_string()),_=>None}).collect();
                let number=args.iter().rev().find_map(|v|match v {Value::Number(n)=>Some(*n),Value::Integer(i)=>Some(*i as f64),_=>None});
                let owner=match args.iter().find(|v|!matches!(v,Value::String(_)|Value::Number(_)|Value::Nil)) {
                    Some(v)=>registry.resolve_native_entity_argument(lua,v.clone())?.filter(|o|!self.retired.contains(o)),
                    None=>None,
                };
                let pending=match name {
                    "AudioSetState" if strings.len()>=2=>Pending::State {group:hash(&strings[strings.len()-2])?,state:{let s=hash(&strings[strings.len()-1])?;if s==0x2ca33bdb {0}else{s}},skip_transition:0,skip_extension:0},
                    "AudioSetSwitch" if strings.len()>=2=>Pending::Switch {owner:owner.unwrap_or(0x7fffffff),group:hash(&strings[strings.len()-2])?,value:hash(&strings[strings.len()-1])?},
                    "AudioStopPlayingAll"=>Pending::Stop {owner:None,playing_id:None,event:None},
                    "AudioStopPlaying"|"AudioStopPlayingOn"=>Pending::Stop {owner,
                        playing_id:args.iter().find_map(|v|match v {Value::Integer(i)=>Some(*i as u32),Value::Number(n)=>Some(*n as u32),_=>None}),
                        event:strings.last().map(|s|hash(s)).transpose()?},
                    "AudioSetParameter" if !strings.is_empty()=>Pending::Parameter {owner,id:hash(&strings[strings.len()-1])?,value:number.unwrap_or(0.) as f32},
                    _=>return Ok(mlua::MultiValue::new()),
                };
                self.audio_posts.push(pending);
                Ok(mlua::MultiValue::new())
            }
            "Quest_SetCriticalPath" | "Quest_GetCriticalPath" | "Quest_CheckStatus"
                | "Quest_SetStatus" | "SetMapMarkerVisible" | "ActivateGremlinHint" => self.quest_path.call(lua, name, args),
            "SetVulnerability" => {
                let mut args = args;
                let multiplier = f32::from_lua(args.pop_back().unwrap_or(Value::Number(0.)), lua)?;
                let stimulus = u32::from_lua(args.pop_back().unwrap_or(Value::Integer(0)), lua)?;
                let owner = registry.resolve_native_entity_argument(lua, args.pop_back().unwrap_or(Value::Nil))?
                    .filter(|owner| !self.retired.contains(owner));
                if let (Some(owner), Some(stimulus)) = (owner, super::vulnerability::TYPES.get(stimulus as usize)) {
                    if !multiplier.is_finite() { return Err(mlua::Error::external("Nonfinite vulnerability multiplier")); }
                    if let Some(component) = self.entities[owner].components.iter_mut().find(|component| component.class_name == "VulnerabilityComponent") {
                        let name = format!("{stimulus} Vulnerability");
                        let value = serde_json::json!(multiplier);
                        if let Some(property) = component.properties.iter_mut().find(|property| property.name == name && property.class_name == "Float") {
                            property.value = value;
                        } else {
                            component.properties.push(Property::new("Float".into(), name, false, false, false, value));
                        }
                    }
                }
                Ok(mlua::MultiValue::new())
            }
            "GetPropertyVector" | "SetPropertyVector" => {
                // PC 100dcd0/100f0c0 dispatch to the first typed vector descriptor.
                let setter = name == "SetPropertyVector";
                let required = if setter { 3 } else { 2 };
                if !(required..=required + 1).contains(&args.len()) {
                    return Err(mlua::Error::external(format!("Wrong number of arguments for {name}")));
                }
                let index = args.get(required)
                    .filter(|value| !matches!(value, Value::Nil))
                    .map(|value| i32::from_lua(value.clone(), lua))
                    .transpose()?
                    .unwrap_or(0);
                let owner = registry.resolve_native_entity_argument(lua, args[0].clone())?
                    .filter(|owner| !self.retired.contains(owner));
                let field = lua.coerce_string(args[1].clone())?;
                let (Some(owner), Some(field)) = (owner, field) else { return Ok(mlua::MultiValue::new()); };
                let field = field.to_str()?;
                let field = field.split('\0').next().unwrap_or_default();
                let components = &mut self.entities[owner].components;
                let existing = components.iter().enumerate().find_map(|(component, entry)|
                    entry.properties.iter().position(|property| property.name == field).map(|field| (component, field)));
                let property = match existing {
                    Some((component, property)) => &mut components[component].properties[property],
                    None if field == "Spawn Offset" && index == 0 => {
                        let Some(spawner) = components.iter_mut().find(|component| component.class_name == "TemplateSpawnerComponent")
                            else { return Ok(mlua::MultiValue::new()); };
                        let offset = serde_json::json!({"x":0., "y":0., "z":0.});
                        if !setter { return super::lua_vector::property_value(lua, "Point3", &offset, index); }
                        spawner.properties.push(Property::new("Point3".into(), field.into(), false, false, false, offset));
                        spawner.properties.last_mut().unwrap()
                    }
                    None => return Ok(mlua::MultiValue::new()),
                };
                if !setter {
                    return super::lua_vector::property_value(lua, &property.class_name, &property.value, index);
                }
                let Some(keys) = super::lua_vector::property_keys(&property.class_name) else { return Ok(mlua::MultiValue::new()); };
                let Value::UserData(value) = &args[2] else {
                    return Err(mlua::Error::external("SetPropertyVector requires vector4 userdata"));
                };
                let lanes = value.borrow::<super::lua_vector::Vector4>()?.0;
                if !lanes[..keys.len()].iter().all(|value| value.is_finite()) {
                    return Err(mlua::Error::external("Nonfinite reflected vector value"));
                }
                let slot = if property.value.is_array() { property.value.get_mut(index as u32 as usize) }
                    else { (index == 0).then_some(&mut property.value) };
                if let Some(slot) = slot {
                    *slot = serde_json::Value::Object(keys.iter().zip(lanes)
                        .map(|(&key, value)| (key.into(), value.into())).collect());
                }
                Ok(mlua::MultiValue::new())
            }
            "GetPropertyBool" | "SetPropertyBool" | "GetPropertyString" | "SetPropertyString"
            | "GetPropertyInt" | "SetPropertyInt" | "GetPropertyEntity" | "SetPropertyEntity" => {
                // PC 0x100d210/0x100e7d0 and 0x100d990/0x100edc0 validate
                // the first registered descriptor's type before accessing its value.
                // Integer: 0x100d590/0x100eaa0. Entity pointer: 0x100e160/0x100f460.
                let setter = name.starts_with("Set");
                let boolean = name.ends_with("Bool");
                let integer = name.ends_with("Int");
                let entity_pointer = name.ends_with("Entity");
                let required = if setter { 3 } else { 2 };
                if !(required..=required + 1).contains(&args.len()) {
                    return Err(mlua::Error::external(format!("Wrong number of arguments for {name}")));
                }
                let index = args.get(required)
                    .filter(|value| !matches!(value, Value::Nil))
                    .map(|value| i32::from_lua(value.clone(), lua))
                    .transpose()?
                    .unwrap_or(0);
                let new_value = if !setter {
                    None
                } else if boolean {
                    Some(serde_json::Value::Bool(super::actor_scripts::native_boolean(lua, args[2].clone())?))
                } else if integer {
                    Some(serde_json::Value::from(i32::from_lua(args[2].clone(), lua)?))
                } else if entity_pointer {
                    let target = registry.resolve_native_entity_argument(lua, args[2].clone())?;
                    let id = target.filter(|owner| !self.retired.contains(owner))
                        .map(|owner| self.entities[owner].id).unwrap_or(0);
                    Some(serde_json::Value::from(id))
                } else {
                    let value = lua.coerce_string(args[2].clone())?;
                    Some(match value {
                        Some(value) => value.to_str()?.split('\0').next().unwrap_or_default().into(),
                        None => serde_json::Value::Null,
                    })
                };
                let owner = registry.resolve_native_entity_argument(lua, args[0].clone())?;
                let Some(owner) = owner.filter(|owner| !self.retired.contains(owner)) else {
                    return Ok(mlua::MultiValue::new());
                };
                let Some(field) = lua.coerce_string(args[1].clone())? else {
                    return Ok(mlua::MultiValue::new());
                };
                let field = field.to_str()?;
                let field = field.split('\0').next().unwrap_or_default();
                let class = if boolean { "Boolean" } else if integer { "Integer" }
                    else if entity_pointer { "Entity Pointer" } else { "String" };
                if integer && field == "Health" && index == 0 {
                    if let Some(source) = self.combat_health_source(owner) {
                        if let Some(value) = new_value.as_ref().and_then(|value| value.as_i64()) {
                            self.write_combat_health(owner, &source, value as i32);
                            return Ok(mlua::MultiValue::new());
                        }
                        let health = self.combat_health.get(&owner).map_or(source.health, |state| state.health);
                        return Ok(mlua::MultiValue::from_vec(vec![Value::Integer(health as mlua::Integer)]));
                    }
                }
                let descriptor = self.entities[owner].components.iter_mut().find_map(|component| {
                    let authored = component.properties.iter().position(|property| property.name == field);
                    if authored.is_some() {
                        return Some((component, authored));
                    }
                    // These PC BuddyActionSpot descriptors exist even when their
                    // default values are omitted from the cooked scene.
                    let admitted = match component.class_name.as_str() {
                        "BuddyActionSpotComponent" => matches!(field, "ActionSpotEnabled" | "TakeNoAction"),
                        "LogicTimerComponent" => matches!(field, "TimerDisabled" | "UseRandomInterval"),
                        _ => false,
                    };
                    admitted.then_some((component, None))
                });
                let Some((component, authored)) = descriptor else {
                    return Ok(mlua::MultiValue::new());
                };
                let property = if let Some(authored) = authored {
                    &mut component.properties[authored]
                } else {
                    if !boolean || index != 0 { return Ok(mlua::MultiValue::new()); }
                    if let Some(new_value) = new_value {
                        component.properties.push(Property::new(class.into(), field.into(), false, false, false, new_value));
                        return Ok(mlua::MultiValue::new());
                    }
                    return Ok(mlua::MultiValue::from_vec(vec![Value::Boolean(false)]));
                };
                if property.class_name != class { return Ok(mlua::MultiValue::new()); }
                let slot = match &mut property.value {
                    serde_json::Value::Array(values) => usize::try_from(index).ok().and_then(|index| values.get_mut(index)),
                    value if index == 0 => Some(value),
                    _ => None,
                };
                if let Some(new_value) = new_value {
                    if let Some(slot) = slot { *slot = new_value; }
                    return Ok(mlua::MultiValue::new());
                }
                let value = if boolean {
                    slot.and_then(|slot| slot.as_bool()).map(Value::Boolean)
                } else if integer {
                    slot.and_then(|slot| slot.as_i64()).map(|v| Value::Integer(v as mlua::Integer))
                } else if entity_pointer {
                    let id = slot.and_then(|slot| slot.as_u64()).and_then(|id| u32::try_from(id).ok());
                    let target = id.filter(|&id| id != 0).and_then(|id| self.ids.get(&id).copied());
                    Some(match target {
                        Some(target) if !self.retired.contains(&target) => registry.entity_value(target)?,
                        _ => Value::Nil,
                    })
                } else {
                    Some(match slot.and_then(|slot| slot.as_str()) {
                        Some(value) => Value::String(lua.create_string(value.split('\0').next().unwrap_or_default())?),
                        None => Value::Nil,
                    })
                };
                Ok(mlua::MultiValue::from_vec(value.into_iter().collect()))
            }
            "SetPropertyFloat"|"GetPropertyFloat"=>{
                let request=super::em2_float_property::Request::parse(lua,name=="SetPropertyFloat",args)?;
                let Some(owner)=registry.resolve_native_entity_argument(lua,request.entity.clone())?
                    .filter(|owner|!self.retired.contains(owner)) else{return Ok(mlua::MultiValue::new());};
                let lifetime_write = request.lifetime_write();
                let entity=self.entities.get_mut(owner).ok_or_else(||mlua::Error::external("Float property owner is absent"))?;
                let result = request.apply(lua,&mut entity.components)?;
                if lifetime_write {
                    if let Some(remaining) = lifetime_remaining(entity) {
                        self.lifetime_writes += 1;
                        if remaining > 0. { self.active_lifetimes.insert(owner); }
                        else { self.active_lifetimes.remove(&owner); }
                    }
                }
                Ok(result)
            }
            "SetR3MTConstReg" | "SetR3MTColorReg" | "SetR3MTConstRegOnSubGraph" | "SetR3MTColorRegOnSubGraph" => {
                // PC a71250/a710d0 (and subgraph variants a71890/a71a10) use slots 0-3 (constant) and 0-2 (regular).
                let constant = name.starts_with("SetR3MTConstReg");
                let subgraph = name.ends_with("OnSubGraph");
                let owner = registry.resolve_native_entity_argument(lua, args.front().cloned().unwrap_or(Value::Nil))?;
                let slot_idx = if subgraph { 2 } else { 1 };
                let color_idx = if subgraph { 3 } else { 2 };
                let slot = i32::from_lua(args.get(slot_idx).cloned().unwrap_or(Value::Integer(0)), lua)?;
                if let Some(owner) = owner.filter(|owner| !self.retired.contains(owner)
                    && (0..if constant { 4 } else { 3 }).contains(&slot)) {
                    let Some(Value::UserData(vector)) = args.get(color_idx) else { return Ok(mlua::MultiValue::new()); };
                    let color = vector.borrow::<super::lua_vector::Vector4>()?.0;
                    let packed = color.map(pc_register_channel);
                    self.scene_emitters.set_color(owner, constant, slot, color).map_err(mlua::Error::external)?;
                    let index = slot as usize + if constant { 0 } else { 4 };
                    self.pending_material_registers.insert((owner, index), packed.map(Some));
                }
                Ok(mlua::MultiValue::new())
            }
            "SetR3MTConstRegAlpha" => {
                // PC 0xa716f0 accepts slots 0–3. 0xd6b800 truncates through
                // x87 to a byte; mode 5 in 0xd6b980 changes alpha alone.
                let mut args = args;
                let alpha = f32::from_lua(args.pop_back().unwrap_or(Value::Nil), lua)?;
                let index = i32::from_lua(args.pop_back().unwrap_or(Value::Nil), lua)?;
                let owner = registry.resolve_native_entity_argument(lua, args.pop_back().unwrap_or(Value::Nil))?;
                if let Some(owner) = owner.filter(|owner| !self.retired.contains(owner) && (0..4).contains(&index)) {
                    self.pending_material_registers.entry((owner, index as usize)).or_default()[3] =
                        Some(pc_register_channel(alpha));
                    self.material_alpha_writes += 1;
                }
                Ok(mlua::MultiValue::new())
            }
            "SetActiveSubMap"|"SetActiveFullMap"=>{
                let owner=registry.resolve_native_entity_argument(lua,args.back().cloned().unwrap_or(Value::Nil))?
                    .filter(|&owner|self.entities.get(owner).is_some_and(|entity|entity.components.iter().any(|component|component.class_name=="MapVolumeComponent")));
                if name=="SetActiveSubMap" {self.maps.set_sub_map(owner);}else{self.maps.set_full_map(owner);}
                Ok(mlua::MultiValue::new())
            }
            "SetInside2DMap" => {
                self.maps.inside_2d = super::em2_hud::pc_boolean(lua, args.back().cloned().unwrap_or(Value::Nil))?;
                Ok(mlua::MultiValue::new())
            }
            "ClearCameraAttributes"|"ClearCameraAttributesForPlayer"=>{
                // PC f17380/f174d0 pop a duration before the optional player and override.
                let mut args=args;
                let for_player = name == "ClearCameraAttributesForPlayer";
                let duration = if args.len() > if for_player { 2 } else { 1 } {
                    lua.coerce_number(args.pop_back().unwrap())?.unwrap_or(-1.) as f32
                } else { -1. };
                let target=if for_player&&args.len()>1 {registry.resolve_native_entity_argument(lua,args.pop_back().unwrap())?}else{None};
                let Some(owner)=registry.resolve_native_entity_argument(lua,args.pop_back().unwrap_or(Value::Nil))? else {return Ok(mlua::MultiValue::new());};
                let mut emptied=Vec::new();
                for index in 0..2 {
                    if target.is_some()&&self.players[index].entity!=target {continue;}
                    if !self.cameras[index].overrides.owners.contains(&owner) {continue;}
                    self.cameras[index].overrides.owners.retain(|o|*o!=owner);
                    let entities=&self.entities;let retired=&self.retired;
                    let changed=self.cameras[index].overrides.refresh(|candidate| {
                        if retired.contains(&candidate)||!registry.has_entity(candidate){return Ok(None);}
                        let component=entities[candidate].components.iter().find(|c|c.class_name=="CameraOverrideComponent").context("Camera stack owner lost its override component")?;
                        Ok(Some(super::camera_overrides::priority(component)?))
                    }).map_err(mlua::Error::external)?;
                    match self.cameras[index].overrides.selected {
                        Some(selected) if changed=>{
                            let component=self.entities[selected].components.iter().find(|c|c.class_name=="CameraOverrideComponent").context("Selected camera override is absent").map_err(mlua::Error::external)?;
                            let ids=&self.ids;
                            self.cameras[index].apply(selected,component,|id|ids.get(&id).copied().map(Some).with_context(||format!("Unresolved camera auto-level spline GUID {id}"))).map_err(mlua::Error::external)?;
                        }
                        None=>emptied.push(index),
                        _=>{}
                    }
                }
                if !emptied.is_empty() && self.pending_camera_clear.is_none() && self.camera_manager.is_some() {
                    self.pending_camera_clear=Some(super::em2_camera_reset::Pending {slots:emptied,duration,next_slot:0});
                    self.drain_camera_clear().map_err(|error|mlua::Error::external(format!("{error:#}")))?;
                }
                Ok(mlua::MultiValue::new())
            }
            // App-level viewport culling (used by building-exit cameras). Blotworx draws one
            // full-screen viewport and culls by camera already, so there is nothing to change.
            "SetAppCulledViewport"|"ClearAppCulledViewport"=>Ok(mlua::MultiValue::new()),
            "SetCameraAttributes"|"SetCameraAttributesForPlayer"=>{self.set_camera_attributes(registry,lua,args,name=="SetCameraAttributesForPlayer").map_err(mlua::Error::external)?;Ok(mlua::MultiValue::new())},
            "ClearAllCameraAttributes"|"CameraReset"=>{
                let mut request=super::em2_camera_reset::Request::parse(lua,args)?;
                if name=="CameraReset" {request.duration=0.;}
                let target=registry.resolve_native_entity_argument(lua,request.target)?;
                let slots=(0..2).filter(|&index|target.is_none()||self.players[index].entity==target).collect::<Vec<_>>();
                if slots.is_empty(){return Ok(mlua::MultiValue::new());}
                if let Some(pending)=self.pending_camera_clear.as_ref() {
                    if pending.slots!=slots||pending.duration.to_bits()!=request.duration.to_bits() {
                        return Err(mlua::Error::external("A different camera reset is still pending"));
                    }
                }else{
                    self.pending_camera_clear=Some(super::em2_camera_reset::Pending {slots,duration:request.duration,next_slot:0});
                }
                self.drain_camera_clear().map_err(|error|mlua::Error::external(format!("{error:#}")))?;
                Ok(mlua::MultiValue::new())
            },
            "SetDefaultCameraValues"|"SetTravelCameraValues"|"SetCombatCameraValues"|"ResetDefaultCameraValues"|"ResetTravelCameraValues"|"ResetCombatCameraValues"=>self.set_camera_values(registry,lua,name,args),
            "EnablePlayer"=>{
                let index=i32::from_lua(args.front().cloned().unwrap_or(Value::Integer(0)),lua)?;
                let enabled=bool::from_lua(args.get(1).cloned().unwrap_or(Value::Boolean(false)),lua)?;
                let slot=usize::try_from(index).ok().filter(|&index|index<2)
                    .ok_or_else(||mlua::Error::external("Invalid EM2 player index"))?;
                if self.players[slot].enabled==enabled {return Ok(mlua::MultiValue::new());}
                if enabled {
                    self.players[slot].enabled = true;
                    if let Some(owner) = self.players[slot].entity.filter(|o| !self.retired.contains(o)) {
                        let _ = self.set_hidden_recursive(owner, false);
                    }
                    return Ok(mlua::MultiValue::new());
                }
                self.disable_player(slot,registry).map_err(mlua::Error::external)?;
                Ok(mlua::MultiValue::new())
            }
            "MultiPosSoundStart" | "MultiPosSoundStop" => {
                // Steam PC MultiPosSoundComponent start/stop wrappers.
                let owner = registry.resolve_native_entity_argument(lua, args.front().cloned().unwrap_or(Value::Nil))?;
                if let Some(owner) = owner.filter(|o| !self.retired.contains(o)) {
                    if name == "MultiPosSoundStart" {
                        self.active_audio_effects.insert(owner);
                        if let Some(sound) = self.entities[owner].components.iter()
                            .filter(|c| matches!(c.class_name.as_str(), "MultiPosSoundComponent" | "AudioControllerComponent"))
                            .find_map(|c| property(c, "AudioEvent").or_else(|| property(c, "SoundEvent")).and_then(|v| v.as_str()))
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                        {
                            let _ = self.audio_posts.post(&self.audio, owner, &sound);
                        }
                    } else {
                        self.active_audio_effects.remove(&owner);
                    }
                }
                Ok(mlua::MultiValue::new())
            }
            "StartRotateToPosition" | "InstantRotateToPosition" | "StopRotateToPosition"
            | "SetRotatorMaxSpeed" | "SetRotatorAcceleration" | "Reverse" => {
                // Steam PC RotatorComponent Lua wrappers.
                let owner = registry.resolve_native_entity_argument(lua, args.front().cloned().unwrap_or(Value::Nil))?;
                if let Some(owner) = owner.filter(|o| !self.retired.contains(o)) {
                    let entity = &self.entities[owner];
                    let rot = self.rotators.entry(owner).or_insert_with(|| RotatorState::from_entity(entity));
                    match name {
                        "StartRotateToPosition" => {
                            let target = lua.coerce_number(args.get(1).cloned().unwrap_or(Value::Nil))?.unwrap_or(0.) as f32;
                            rot.target_deg = target;
                            rot.active = !rot.disabled;
                        }
                        "InstantRotateToPosition" => {
                            let target = lua.coerce_number(args.get(1).cloned().unwrap_or(Value::Nil))?.unwrap_or(0.) as f32;
                            rot.angle_deg = target;
                            rot.target_deg = target;
                            rot.active = false;
                            let mat = rot.rotation_matrix();
                            let pos = self.entities[owner].transform[12..15].try_into().unwrap();
                            self.script_poses.patrol_pose(&mut self.entities, owner, pos, mat);
                        }
                        "StopRotateToPosition" => {
                            rot.active = false;
                        }
                        "SetRotatorMaxSpeed" => {
                            let speed = lua.coerce_number(args.get(1).cloned().unwrap_or(Value::Nil))?.unwrap_or(90.) as f32;
                            if speed.is_finite() && speed >= 0. { rot.max_speed = speed; }
                        }
                        "SetRotatorAcceleration" => {}
                        "Reverse" => {
                            if self.rotators.contains_key(&owner) {
                                let rot = self.rotators.get_mut(&owner).unwrap();
                                rot.target_deg = -rot.target_deg;
                                rot.active = !rot.disabled;
                            }
                        }
                        _ => {}
                    }
                }
                Ok(mlua::MultiValue::new())
            }
            "SetUserEdgeWaiting" => {
                // Steam PC UserEdgeComponent wait-state toggle (MeanStreet_South, hubs).
                let owner = registry.resolve_native_entity_argument(lua, args.front().cloned().unwrap_or(Value::Nil))?;
                let waiting = args.get(1).map(|v| super::em2_hud::pc_boolean(lua, v.clone())).transpose()?.unwrap_or(false);
                if let Some(owner) = owner.filter(|o| !self.retired.contains(o)) {
                    if waiting { self.user_edges_waiting.insert(owner); } else { self.user_edges_waiting.remove(&owner); }
                }
                Ok(mlua::MultiValue::new())
            }
            "ActivateNavMeshObstacle" | "DeactivateNavMeshObstacle" => {
                let owner = registry.resolve_native_entity_argument(lua, args.front().cloned().unwrap_or(Value::Nil))?;
                if let Some(owner) = owner.filter(|o| !self.retired.contains(o)) {
                    if name == "ActivateNavMeshObstacle" { self.nav_obstacles.insert(owner); } else { self.nav_obstacles.remove(&owner); }
                }
                Ok(mlua::MultiValue::new())
            }
            "FireUser1" | "FireUser2" | "FireUser3" | "FireUser4" => {
                let owner = registry.resolve_native_entity_argument(lua, args.front().cloned().unwrap_or(Value::Nil))?;
                if let Some(owner) = owner.filter(|o| !self.retired.contains(o)) {
                    let output = match name {
                        "FireUser1" => "OnUser1",
                        "FireUser2" => "OnUser2",
                        "FireUser3" => "OnUser3",
                        _ => "OnUser4",
                    };
                    self.outputs.emit(owner, output, self.player, self.time);
                }
                Ok(mlua::MultiValue::new())
            }
            "Trigger" => {
                let owner = registry.resolve_native_entity_argument(lua, args.front().cloned().unwrap_or(Value::Nil))?;
                if let Some(owner) = owner.filter(|o| !self.retired.contains(o)) {
                    self.outputs.emit(owner, "OnTriggered", self.player, self.time);
                }
                Ok(mlua::MultiValue::new())
            }
            "Kill" => {
                let owner = registry.resolve_native_entity_argument(lua, args.front().cloned().unwrap_or(Value::Nil))?;
                if let Some(owner) = owner.filter(|o| !self.retired.contains(o)) {
                    if let Some(source) = self.combat_health_source(owner) {
                        self.write_combat_health(owner, &source, 0);
                    }
                    self.outputs.emit(owner, "OnDeath", self.player, self.time);
                    if !self.players.iter().any(|p| p.enabled && p.entity == Some(owner)) {
                        let _ = self.set_hidden_recursive(owner, true);
                        self.pending_collision_membership.push_back((self.source_keys[owner], false));
                    }
                }
                Ok(mlua::MultiValue::new())
            }
            "DecrementAbilityDisabled" | "IncrementAbilityDisabled" => {
                let owner = registry.resolve_native_entity_argument(lua, args.front().cloned().unwrap_or(Value::Nil))?;
                let ability = lua.coerce_string(args.get(1).cloned().unwrap_or(Value::Nil))?
                    .map(|s| s.to_str().map(|s| s.split('\0').next().unwrap_or_default().to_owned()))
                    .transpose()?.unwrap_or_default();
                if let Some(owner) = owner.filter(|o| !self.retired.contains(o)) {
                    let delta = if name == "IncrementAbilityDisabled" { 1 } else { -1 };
                    self.abilities.adjust_disabled(owner, &ability, delta);
                }
                Ok(mlua::MultiValue::new())
            }
            "DecrementAllAbilitiesDisabled" | "IncrementSketchAbilitiesDisabled" | "DecrementSketchAbilitiesDisabled" => {
                let owner = registry.resolve_native_entity_argument(lua, args.front().cloned().unwrap_or(Value::Nil))?;
                if let Some(owner) = owner.filter(|o| !self.retired.contains(o)) {
                    if name == "DecrementAllAbilitiesDisabled" {
                        self.abilities.decrement_all_disabled(owner);
                    } else {
                        let delta = if name.starts_with("Increment") { 1 } else { -1 };
                        for sk in ["Sketch_Anvil", "Sketch_TV", "Sketch_Watch", "Sketch_Fairy"] {
                            self.abilities.adjust_disabled(owner, sk, delta);
                        }
                    }
                }
                Ok(mlua::MultiValue::new())
            }
            "StopAbility" => {
                let ability = lua.coerce_string(args.get(1).cloned().unwrap_or(Value::Nil))?
                    .map(|s| s.to_str().map(|s| s.split('\0').next().unwrap_or_default().to_owned()))
                    .transpose()?.unwrap_or_default();
                if ability.eq_ignore_ascii_case("Spin") {
                    self.stop_spin_animation();
                }
                Ok(mlua::MultiValue::new())
            }
            "StimulusEntity" | "StimulusSphere" => {
                let a = args.into_vec();
                let stim_id = lua.coerce_integer(a.get(1).cloned().unwrap_or(Value::Integer(0)))?.unwrap_or(0) as u32;
                let strength = lua.coerce_number(a.get(2).cloned().unwrap_or(Value::Number(1.)))?.unwrap_or(1.) as f32;
                let target_idx = if name == "StimulusEntity" { 3 } else { 0 };
                let target = registry.resolve_native_entity_argument(lua, a.get(target_idx).cloned().unwrap_or(Value::Nil))?;
                let source = registry.resolve_native_entity_argument(lua, a.first().cloned().unwrap_or(Value::Nil))?;
                if let Some(owner) = target.filter(|o| !self.retired.contains(o)) {
                    let stimuli = [(stim_id, strength)];
                    self.outputs.emit_combat(owner, "OnStimulus", source.or(Some(self.player)), self.time, &stimuli);
                }
                Ok(mlua::MultiValue::new())
            }
            "ApplyImpulse" | "SetExternalVelocity" => {
                let owner = registry.resolve_native_entity_argument(lua, args.front().cloned().unwrap_or(Value::Nil))?;
                if let Some(owner) = owner.filter(|o| !self.retired.contains(o)) {
                    let x = lua.coerce_number(args.get(1).cloned().unwrap_or(Value::Nil))?.unwrap_or(0.) as f32;
                    let y = lua.coerce_number(args.get(2).cloned().unwrap_or(Value::Nil))?.unwrap_or(0.) as f32;
                    let z = lua.coerce_number(args.get(3).cloned().unwrap_or(Value::Nil))?.unwrap_or(0.) as f32;
                    if x.is_finite() && y.is_finite() && z.is_finite() {
                        let entry = self.entity_velocities.entry(owner).or_insert([0.; 3]);
                        if name == "ApplyImpulse" {
                            entry[0] += x; entry[1] += y; entry[2] += z;
                        } else {
                            *entry = [x, y, z];
                        }
                    }
                }
                Ok(mlua::MultiValue::new())
            }
            "GetVelocity" => {
                let owner = registry.resolve_native_entity_argument(lua, args.front().cloned().unwrap_or(Value::Nil))?;
                let [x, y, z] = owner.and_then(|o| self.entity_velocities.get(&o).copied()).unwrap_or([0.; 3]);
                let vec = lua.create_userdata(super::lua_vector::Vector4([x, y, z, 0.]))?;
                Ok(mlua::MultiValue::from_vec(vec![Value::UserData(vec)]))
            }
            "SetVisualScale" => {
                let owner = registry.resolve_native_entity_argument(lua, args.front().cloned().unwrap_or(Value::Nil))?;
                let scale = lua.coerce_number(args.get(1).cloned().unwrap_or(Value::Number(1.)))?.unwrap_or(1.) as f32;
                if let Some(owner) = owner.filter(|o| !self.retired.contains(o) && scale.is_finite() && scale > 0.) {
                    let entity = &mut self.entities[owner];
                    let pos = entity.transform[12..15].try_into().unwrap();
                    entity.authored_scale = scale;
                    entity.transform = super::render_transform::from_entity(entity.runtime_rotation, pos, scale);
                }
                Ok(mlua::MultiValue::new())
            }
            "SetPositionFloat" => {
                let owner = registry.resolve_native_entity_argument(lua, args.front().cloned().unwrap_or(Value::Nil))?;
                let x = lua.coerce_number(args.get(1).cloned().unwrap_or(Value::Nil))?.unwrap_or(0.) as f32;
                let y = lua.coerce_number(args.get(2).cloned().unwrap_or(Value::Nil))?.unwrap_or(0.) as f32;
                let z = lua.coerce_number(args.get(3).cloned().unwrap_or(Value::Nil))?.unwrap_or(0.) as f32;
                if let Some(owner) = owner.filter(|o| !self.retired.contains(o) && x.is_finite() && y.is_finite() && z.is_finite()) {
                    self.move_script_body(owner, [x, y, z]);
                }
                Ok(mlua::MultiValue::new())
            }
            "GetHeading" => {
                let owner = registry.resolve_native_entity_argument(lua, args.front().cloned().unwrap_or(Value::Nil))?;
                let heading = owner.filter(|o| !self.retired.contains(o))
                    .map(|o| {
                        let r = self.entities[o].runtime_rotation;
                        r[2].atan2(r[8]).to_degrees()
                    })
                    .unwrap_or(0.);
                Ok(mlua::MultiValue::from_vec(vec![Value::Number(f64::from(heading))]))
            }
            "ForEachEntityInPrefab" => {
                // Iterates entities sharing the same prefab prefix and invokes callback(entity, ...).
                let cb = args.front().cloned();
                let seed = registry.resolve_native_entity_argument(lua, args.get(1).cloned().unwrap_or(Value::Nil))?;
                if let (Some(Value::Function(func)), Some(seed)) = (cb, seed.filter(|o| !self.retired.contains(o))) {
                    let prefix = self.entities[seed].name.rsplit_once('.').map(|(p, _)| p.to_owned()).unwrap_or_default();
                    if !prefix.is_empty() {
                        let matches: Vec<usize> = self.entities.iter().enumerate()
                            .filter(|(i, e)| !self.retired.contains(i) && e.name.starts_with(&prefix))
                            .map(|(i, _)| i)
                            .collect();
                        for idx in matches {
                            let val = registry.entity_value(idx)?;
                            let _ = func.call::<mlua::MultiValue>(val);
                        }
                    }
                }
                Ok(mlua::MultiValue::new())
            }
            "GetCurrentCount" => {
                let owner = registry.resolve_native_entity_argument(lua, args.front().cloned().unwrap_or(Value::Nil))?;
                let count = owner.filter(|o| !self.retired.contains(o))
                    .map(|o| self.child_links.iter().filter(|(p, c, _)| *p == o && !self.retired.contains(c)).count())
                    .unwrap_or(0);
                Ok(mlua::MultiValue::from_vec(vec![Value::Integer(count as mlua::Integer)]))
            }
            "OverrideSpawnTransform" => Ok(mlua::MultiValue::new()),
            "GoToEntity" | "FaceEntity" => {
                let actor = registry.resolve_native_entity_argument(lua, args.front().cloned().unwrap_or(Value::Nil))?;
                let target = registry.resolve_native_entity_argument(lua, args.get(1).cloned().unwrap_or(Value::Nil))?;
                if let (Some(actor), Some(target)) = (
                    actor.filter(|o| !self.retired.contains(o)),
                    target.filter(|o| !self.retired.contains(o)),
                ) {
                    if name == "GoToEntity" {
                        let _ = self.patrol.set(actor, Some(target), &self.entities);
                    } else if let (Some(ap), Some(tp)) = (self.entity_position(actor), self.entity_position(target)) {
                        let dx = tp[0] - ap[0];
                        let dz = tp[2] - ap[2];
                        let len = (dx * dx + dz * dz).sqrt();
                        if len > 1e-4 {
                            if let Ok(rot) = super::facing_rotation::from_direction([dx / len, 0., dz / len, 0.]) {
                                self.script_poses.patrol_pose(&mut self.entities, actor, ap, rot);
                            }
                        }
                    }
                }
                Ok(mlua::MultiValue::new())
            }
            "GetAmmo" | "GetAmmoMax" | "SetAmmo" | "AddAmmo" => {
                let kind = lua.coerce_string(args.front().cloned().unwrap_or(Value::Nil))?
                    .map(|s| s.to_str().map(|s| s.split('\0').next().unwrap_or_default().to_owned()))
                    .transpose()?.unwrap_or_default();
                let is_thinner = kind.eq_ignore_ascii_case("Thinner");
                match name {
                    "GetAmmo" => {
                        let v = if is_thinner { self.thinner_ammo } else { self.paint_ammo };
                        Ok(mlua::MultiValue::from_vec(vec![Value::Number(f64::from(v))]))
                    }
                    "GetAmmoMax" => {
                        let v = if is_thinner { self.thinner_max } else { self.paint_max };
                        Ok(mlua::MultiValue::from_vec(vec![Value::Number(f64::from(v))]))
                    }
                    "SetAmmo" => {
                        let v = lua.coerce_number(args.get(1).cloned().unwrap_or(Value::Nil))?.unwrap_or(0.) as f32;
                        if is_thinner { self.thinner_ammo = v.clamp(0., self.thinner_max); }
                        else { self.paint_ammo = v.clamp(0., self.paint_max); }
                        Ok(mlua::MultiValue::new())
                    }
                    _ => {
                        let v = lua.coerce_number(args.get(1).cloned().unwrap_or(Value::Nil))?.unwrap_or(0.) as f32;
                        if is_thinner { self.thinner_ammo = (self.thinner_ammo + v).clamp(0., self.thinner_max); }
                        else { self.paint_ammo = (self.paint_ammo + v).clamp(0., self.paint_max); }
                        Ok(mlua::MultiValue::new())
                    }
                }
            }
            "UseQuestItems" | "GiveQuestItems" => {
                let key = lua.coerce_string(args.front().cloned().unwrap_or(Value::Nil))?
                    .map(|s| s.to_str().map(|s| s.split('\0').next().unwrap_or_default().to_owned()))
                    .transpose()?.unwrap_or_default();
                let amount = lua.coerce_integer(args.get(1).cloned().unwrap_or(Value::Integer(1)))?.unwrap_or(1) as i32;
                if name == "GiveQuestItems" {
                    let _ = self.items.add_currency(&key, amount);
                } else {
                    let _ = self.items.spend_currency(&key, amount);
                }
                Ok(mlua::MultiValue::new())
            }
            "SetPlayStyleScoreBias" => {
                let delta = lua.coerce_integer(args.back().cloned().unwrap_or(Value::Integer(0)))?.unwrap_or(0) as i32;
                self.playstyle_bias = self.playstyle_bias.saturating_add(delta);
                Ok(mlua::MultiValue::new())
            }
            "SetTargetTeam" | "KillAIAndRescuePlayer" | "FreezeCamera"
            | "ActivateCameraOverrideTrack" | "DeactivateCameraOverrideTrack"
            | "SetCameraHintDist" | "SetCameraHintPitch" | "SetCameraHintYaw" | "ClearCameraHintAll"
            | "TogglePlayerIconSubstitute" => {
                Ok(mlua::MultiValue::new())
            }
            "GetPictureScoreFromEvent" => {
                Ok(mlua::MultiValue::from_vec(vec![Value::Number(1.0)]))
            }
            "Display" => {
                let text = lua.coerce_string(args.get(1).cloned().unwrap_or(Value::Nil))?
                    .map(|s| s.to_str().map(|s| s.to_owned())).transpose()?.unwrap_or_default();
                let dur = lua.coerce_number(args.get(2).cloned().unwrap_or(Value::Number(3.)))?.unwrap_or(3.) as f32;
                if !text.is_empty() {
                    self.display_banner = Some((text, dur.max(0.5)));
                }
                Ok(mlua::MultiValue::new())
            }
            "PlayMovie" | "PlayMovieInternal" => {
                if let Some(movie_arg) = args.get(1).or_else(|| args.front()).cloned() {
                    let mut mv = mlua::MultiValue::new();
                    mv.push_back(movie_arg);
                    let _ = self.movies.lua(lua, mv);
                }
                Ok(mlua::MultiValue::new())
            }
            "ShowCredits" | "EndGame" => {
                self.credits_requested = true;
                let mut mv = mlua::MultiValue::new();
                mv.push_back(Value::String(lua.create_string("Credits")?));
                let _ = self.movies.lua(lua, mv);
                Ok(mlua::MultiValue::new())
            }
            "AnimEvent_Type" | "ReviveEvent_GetSubEvent" => {
                Ok(mlua::MultiValue::from_vec(vec![Value::Integer(0)]))
            }
            "StimulusEvent_SourceStimulusAlias" => {
                Ok(mlua::MultiValue::from_vec(vec![Value::String(lua.create_string("")?)]))
            }
            _=>globals.call(lua,name,args),
        }
    }
    fn collect_touched_pickups(&mut self, player_position: [f32; 3]) -> Result<()> {
        use super::em2_pickups::Command;
        let player = self.player;
        let live = self.players[0].enabled && !self.retired.contains(&player) && !self.hidden.contains(&player);
        let touched = self.pickups.contacts(&self.entities, &self.hidden, player_position, self.time, live)?;
        for owner in touched {
            if self.removal_queue.contains(&owner) { continue; }
            let (commands, sound) = {
                let (c, s) = self.pickups.contents(owner);
                (c.to_vec(), s.to_owned())
            };
            for command in &commands {
                match command {
                    Command::Ability(name) => self.abilities.give_pickup(0, player, name)?,
                    Command::AddCurrency(name, amount) => self.items.add_currency(name, *amount)?,
                    Command::SpendCurrency(name, amount) => self.items.spend_currency(name, *amount)?,
                    Command::GiveHealth(amount) => {
                        if let Some(source) = self.combat_health_source(player) {
                            let cur = self.combat_health.get(&player).map_or(source.health, |s| s.health);
                            self.write_combat_health(player, &source, (cur + *amount).min(source.maximum));
                        }
                    }
                    Command::AddAmmo(kind, amount) => {
                        if kind.eq_ignore_ascii_case("Thinner") {
                            self.thinner_ammo = (self.thinner_ammo + *amount).clamp(0.0, self.thinner_max);
                        } else {
                            self.paint_ammo = (self.paint_ammo + *amount).clamp(0.0, self.paint_max);
                        }
                    }
                    Command::GiveCollectible(name) => {
                        let _ = self.items.obtain_collectible(name, true);
                    }
                }
            }
            // ItemManager TryHandlePickupEvent acknowledges the receiver. The
            // pickup then emits event 0x24 before the world removes its owner.
            self.outputs.emit(owner, "OnPlayerPickup", player, self.time);
            self.removal_queue.push_back(owner);
            if !sound.is_empty() {
                self.audio_posts.post(&self.audio, player, &sound)?;
            }
            self.pickups.collected += 1;
            self.pickups.last = Some(owner);
        }
        Ok(())
    }

    pub fn step(
        &mut self,
        time: f32,
        delta: f32,
        player_position: [f32; 3],
        scripts: &mut Scripts,
        globals: &mut super::em2_global_state::State,
    ) -> Result<()> {
        if self.error.is_some() {
            return Ok(());
        }
        // Keep one VM and one scheduler. The registry facade remains available
        // to synchronous native handlers without aliasing the executing Scripts.
        let mut execution = scripts.detach_scheduler()?;
        let result = (|| -> Result<()> {
            ensure!(
                time.is_finite() && time >= self.time && delta.is_finite() && delta>=0.,
                "Invalid scene event clock"
            );
            // The simulation owns its timestep. Reconstructing it from
            // rounded absolute timestamps makes IGC/GB clocks diverge from
            // the behavior graph, despite all three running in the same tick.
            self.time = time;
            self.script_clock.advance(delta);
            self.feedback.advance(delta);
            self.sequences.advance(delta, globals, |source, owner| execution.schedule_story_source(source, owner))?;
            self.script_poses.advance(&mut self.entities);
            if em2_checkpoint::accepts_capture(self.cutscene_input.current()) {
                if let Some(request) = self.checkpoint.pending.take() {
                    self.capture_checkpoint(request, scripts, globals)?;
                }
            }
            let commands = execution.with_world_host(
                |lua, name, args| self.call_native(lua, name, args, scripts, globals),
                |execution| execution.advance(time),
            )?;
            self.apply_script_commands(commands);
            for error in std::mem::take(&mut execution.map_arrival_errors) {
                self.record_map_arrival_error(error);
            }
            if let Some(error)=execution.errors.first() {
                anyhow::bail!("Script coroutine failed: {error}");
            }
            if self.checkpoint_restore_requested() {
                return Ok(());
            }
            ensure!(
                self.retained_commands.is_empty(),
                "Script world commands await lifecycle dispatch"
            );
            if !self.map_arrival_published {
                // SceneApp queues the scene-specific event as each scene is
                // published and the level event after all startup scenes.
                for event in [MapArrival::Scene, MapArrival::Level] {
                    for owner in 0..self.entities.len() {
                        if !self.retired.contains(&owner) {
                            self.outputs.emit_map_arrival(owner, event, time);
                        }
                    }
                }
                self.map_arrival_published = true;
                self.dispatch_ready_io(&mut execution, scripts, globals)?;
            }
            if self.checkpoint_restore_requested() {
                return Ok(());
            }
            for volume in &mut self.volumes {
                let inside = !volume.disabled && self.players[0].enabled && !self.hidden.contains(&volume.owner)
                    && self
                        .queries
                        .shape_penetration(volume.shape, player_position)?
                        > 0.;
                if inside != volume.inside {
                    self.outputs.emit(
                        volume.owner,
                        if inside {
                            self.entered += 1;
                            "OnStartTouch"
                        } else {
                            self.exited += 1;
                            "OnEndTouch"
                        },
                        self.player,
                        time,
                    );
                    // PhysicsTriggerComponent occupancy events (door prefabs count people near
                    // the door with these). One player: inside once on entry, empty on exit.
                    let sends_inside = self.entities[volume.owner].components.iter()
                        .filter(|c| c.class_name == "PhysicsTriggerComponent")
                        .any(|c| property(c, "Send Inside Events").and_then(|v| v.as_bool()) == Some(true));
                    if inside && sends_inside {
                        self.outputs.emit_optional(volume.owner, "OnTriggerInside", Some(self.player), time);
                    } else if !inside {
                        self.outputs.emit_optional(volume.owner, "OnTriggerEmpty", Some(self.player), time);
                    }
                    volume.inside = inside;
                }
            }
            self.collect_touched_pickups(player_position)?;
            self.dispatch_ready_io(&mut execution, scripts, globals)?;
            if self.checkpoint_restore_requested() {
                return Ok(());
            }
            let splines = self.spline_followers.advance(delta, &self.entities, &self.ids, &self.retired, &mut self.game_random)?;
            for (owner, position) in splines.poses { self.move_script_body(owner, position); }
            for (owner, output, activator) in splines.outputs { self.outputs.emit(owner, output, activator, self.time); }
            // Advance active EM2 rotators and emit OnRotatorReachedEnd on arrival.
            let mut rotator_updates = Vec::new();
            let mut rotator_finished = Vec::new();
            for (&owner, rot) in &mut self.rotators {
                if !rot.active || rot.disabled || self.retired.contains(&owner) { continue; }
                let diff = rot.target_deg - rot.angle_deg;
                let step_deg = rot.max_speed.max(1.0) * delta;
                if diff.abs() <= step_deg {
                    rot.angle_deg = rot.target_deg;
                    rot.active = false;
                    rotator_finished.push(owner);
                } else {
                    rot.angle_deg += diff.signum() * step_deg;
                }
                rotator_updates.push((owner, rot.rotation_matrix()));
            }
            for (owner, mat) in rotator_updates {
                let pos = self.entities[owner].transform[12..15].try_into().unwrap();
                self.script_poses.patrol_pose(&mut self.entities, owner, pos, mat);
            }
            for owner in rotator_finished {
                self.outputs.emit(owner, "OnRotatorReachedEnd", owner, self.time);
                self.outputs.emit(owner, "OnFinishedRotating", owner, self.time);
            }
            // Advance prop AnimGBSequence timers and emit OnAnimGBEnded.
            let mut gb_done = Vec::new();
            self.pending_gb_end.retain_mut(|(owner, rem)| {
                *rem -= delta;
                if *rem <= 0.0 { gb_done.push(*owner); false } else { true }
            });
            for owner in gb_done {
                if !self.retired.contains(&owner) {
                    self.outputs.emit(owner, "OnAnimGBEnded", owner, self.time);
                }
            }
            if let Some((_, rem)) = &mut self.display_banner {
                *rem -= delta;
                if *rem <= 0.0 { self.display_banner = None; }
            }
            for (owner, high) in self.timers.advance(delta, &self.entities, &mut self.game_random) {
                self.emit_timer(owner, high);
            }
            self.dispatch_ready_io(&mut execution, scripts, globals)?;
            if self.checkpoint_restore_requested() { return Ok(()); }
            if let Some(owner) = self.pending_conversation.take().filter(|o| !self.retired.contains(o)) {
                let context = self.players[0].entity.filter(|_| self.players[0].enabled);
                match self.sequences.prepare_conversation(owner, context, Some(0), globals) {
                    Ok(true) => {
                        if let Err(error) = self.sequences.present_prepared(globals, |source, owner| scripts.schedule_story_source(source, owner)) {
                            log::warn!("EM2 conversation with {}: {error:#}", self.entities[owner].name);
                        }
                    }
                    Ok(false) => log::warn!("EM2 conversation with {}: no sequence's conditions passed", self.entities[owner].name),
                    Err(error) => log::warn!("EM2 conversation with {}: {error:#}", self.entities[owner].name),
                }
            }
            self.expire_named_fx();
            self.advance_lifetimes(delta, &mut execution, scripts, globals)?;
            if self.checkpoint_restore_requested() {
                return Ok(());
            }
            self.gamebryo_cameras.advance_release(delta)?;
            self.advance_igc(delta,&mut execution,scripts,globals)?;
            self.gamebryo_cameras.advance(delta)?;
            Ok(())
        })();
        // Restore even when a callback failed: tasks, errors and cached handles
        // remain in the live scheduler instead of the temporary facade.
        scripts.restore_scheduler(execution)?;
        self.flush_removals(scripts)?;
        self.script_poses.advance(&mut self.entities);
        self.scene_emitters.advance(delta, &self.entities, &self.hidden);
        match self.sample_control_camera() {
            Ok(frame) => self.control_camera_frame = frame,
            Err(error) => { self.error.get_or_insert_with(|| format!("Control-point camera: {error:#}")); }
        }
        if let Some((source, focus)) = self.marker_camera {
            let focus = focus.filter(|owner| !self.retired.contains(owner)).and_then(|owner| self.entity_position(owner));
            match self.sample_entity_camera(source, focus) {
                Ok(Some(frame)) => self.gamebryo_cameras.publish_marker(frame),
                Ok(None) => {},
                Err(error) => { self.error.get_or_insert_with(|| format!("Grabbed marker camera: {error:#}")); }
            }
        }
        if let Err(error)=self.apply_tool_visibility(){if self.error.is_none(){self.error=Some(format!("Tool visibility: {error:#}"));}}
        if let Err(error)=Self::refresh_pc_render_profiles(&self.pc_render_profiles,&self.entities,&self.retired) {if self.error.is_none(){self.error=Some(format!("Render profiles: {error:#}"));}}
        Self::refresh_pc_light_sources(&mut self.pc_light_sources,&self.entities,&self.source_keys,&self.retired,&self.hidden);
        self.audio_posts.prepare_pending(&self.audio);
        if let Err(error) = result {
            let message = format!("{error:#}");
            if std::env::var_os("BLOTWORX_STRICT_EM2").is_some() {
                self.error = Some(message);
            } else {
                // One failing callback must not freeze every door, NPC and trigger in the
                // level. Record it (once) and keep the world stepping.
                let record = serde_json::json!({"error": message});
                if !self.source_errors.contains(&record) {
                    log::error!("EM2 script error (continuing): {message}");
                    self.source_errors.push(record);
                }
            }
        }
        Ok(())
    }
    fn apply_script_commands(&mut self, commands: Vec<super::actor_scripts::Command>) {
        use super::actor_scripts::Command;
        for command in commands {
            match command {
                Command::Output { entity, name } => {
                    if !self.retired.contains(&entity) {
                        self.outputs.emit(entity, &name, entity, self.time);
                    }
                }
                other => self.retained_commands.push(other),
            }
        }
    }

    fn dispatch_ready_io(
        &mut self,
        execution: &mut Scripts,
        scripts: &mut Scripts,
        globals: &mut super::em2_global_state::State,
    ) -> Result<()> {
        self.pending.extend(self.outputs.ready(self.time));
        let mut count = 0;
        while let Some(delivery) = self.pending.front().cloned() {
            count += 1;
            ensure!(count <= 4096, "EM2 entity IO exceeded its per-tick delivery budget");
            let row = &delivery.connection;
            let arrival = match delivery.payload.as_ref() {
                Some(EventPayload::MapArrival(event)) => Some(*event),
                _ => None,
            };
            let result = self.dispatch_io(&delivery, arrival, execution, scripts, globals);
            if let Err(error) = result {
                let message = format!("{}: {} -> {}: {error:#}", self.entities[row.owner].name, row.output, row.input);
                if arrival.is_some() {
                    self.record_map_arrival_error(message);
                } else if std::env::var_os("BLOTWORX_STRICT_EM2").is_some() {
                    anyhow::bail!("{message}");
                } else {
                    // Drop the failing delivery so it can't re-run (and block the rest of
                    // the tick) forever; record it once and keep dispatching.
                    let record = serde_json::json!({"error": message});
                    if !self.source_errors.contains(&record) {
                        log::error!("EM2 script error (event dropped): {message}");
                        self.source_errors.push(record);
                    }
                }
            }
            self.pending.pop_front();
            self.apply_script_commands(execution.take_world_commands()?);
            self.pending.extend(self.outputs.ready(self.time));
            if self.checkpoint_restore_requested() {
                break;
            }
        }
        Ok(())
    }

    fn dispatch_io(
        &mut self,
        delivery: &Delivery,
        arrival: Option<MapArrival>,
        execution: &mut Scripts,
        scripts: &mut Scripts,
        globals: &mut super::em2_global_state::State,
    ) -> Result<()> {
        let row = &delivery.connection;
        ensure!(row.flags & !7 == 0, "Unrecovered EM2 IO flags");
        ensure!(
            execution.io_callback_admitted(&row.input)?,
            "Requires component input dispatch or a registered script receiver"
        );
        for target in self.targets(delivery, scripts)? {
            execution.with_world_host(
                |lua, name, args| self.call_native(lua, name, args, scripts, globals),
                |execution| execution.call_io_from(
                    &row.input,
                    CallbackContext { entity: Some(target), activator: delivery.activator },
                    &row.parameters,
                    row.owner,
                    false,
                    delivery.payload.as_ref(),
                ),
            )?;
            self.callbacks += 1;
            if let Some(event) = arrival {
                let index = usize::from(event == MapArrival::Scene);
                self.map_arrival_callbacks[index] += 1;
            }
        }
        Ok(())
    }

    fn record_map_arrival_error(&mut self, message: String) {
        log::warn!("EM2 map initialization: {message}");
        self.map_arrival_errors.push(message);
    }

    fn advance_lifetimes(
        &mut self, delta: f32, execution: &mut Scripts, scripts: &mut Scripts,
        globals: &mut super::em2_global_state::State,
    ) -> Result<()> {
        // Same prepared subtraction/commit boundary as the shared Wii
        // lifetime owner. EM2 expires below 0.001 (Wii U corroboration).
        let owners = self.active_lifetimes.iter().copied().collect::<Vec<_>>();
        for owner in owners {
            let entity = &self.entities[owner];
            let component = entity.components.iter().find(|component| component.class_name == "LifetimeComponent");
            let pause_in_igc = component.is_some_and(|component| {
                ["Pause During IGC", "Pause All Components During IGC"].into_iter()
                    .any(|name| property(component, name).and_then(|value| value.as_bool()) == Some(true))
            });
            if pause_in_igc && matches!(self.cutscene_input.current(), 3) { continue; }
            let Some(remaining) = lifetime_remaining(entity).filter(|value| *value > 0.) else {
                self.active_lifetimes.remove(&owner);
                continue;
            };
            let next = remaining - delta;
            if next < 0.001 {
                self.outputs.emit_optional(owner, "OnLifetimeExpired", None, self.time);
                self.dispatch_ready_io(execution, scripts, globals)?;
                if self.checkpoint_restore_requested() { return Ok(()); }
                if !self.removal_queue.contains(&owner) { self.removal_queue.push_back(owner); }
                self.active_lifetimes.remove(&owner);
                self.lifetime_expirations += 1;
            }
            if let Some(field) = self.entities[owner].components.iter_mut()
                .find(|component| component.class_name == "LifetimeComponent")
                .and_then(|component| component.properties.iter_mut().find(|property| property.name == "Lifetime")) {
                field.value = serde_json::json!(next);
            }
        }
        Ok(())
    }

    pub(super) fn apply_material_registers(
        &mut self, draws: &mut [crate::render_support::viewport3d::GpuDrawCommand],
        sources: &[super::model_body_binding::DrawSource],
    ) {
        if self.pending_material_registers.is_empty() { return; }
        let writes = std::mem::take(&mut self.pending_material_registers);
        for (draw, source) in draws.iter_mut().zip(sources) {
            let Some(&owner) = self.source_owners.get(&(source.scene, source.entity)) else { continue; };
            if draw.material.is_none() { continue; }
            for (&(_, index), &value) in writes.range((owner, 0)..=(owner, 6)) {
                let registers = draw.material_registers.get_or_insert([[-1.; 4]; 7]);
                for (channel, written) in registers[index].iter_mut().zip(value) {
                    if let Some(written) = written { *channel = written; }
                }
                if value[..3].iter().all(Option::is_none) { self.material_alpha_draws += 1; }
            }
        }
    }

    fn emit_timer(&mut self, owner: usize, high: bool) {
        self.outputs.emit(owner, "OnLogicTimer", owner, self.time);
        self.outputs.emit(owner, if high { "OnLogicTimerHigh" } else { "OnLogicTimerLow" }, owner, self.time);
    }

    pub(super) fn advance_patrols(&mut self, delta: f32, collision: &super::physics::Collision) -> Result<()> {
        if let Some(pause) = self.pending_ai_pause.take() { self.patrol.set_paused(pause); }
        let frame = self.patrol.advance(delta, &self.entities, &self.ids, &self.retired, collision, &mut self.game_random)?;
        for motion in frame.motion {
            if let Some((position, rotation)) = motion.pose {
                self.script_poses.patrol_pose(&mut self.entities, motion.owner, position, rotation);
            }
            self.patrol_motion.push(motion);
        }
        for (node, output, actor) in frame.outputs { self.outputs.emit(node, output, actor, self.time); }
        Ok(())
    }

    pub(super) fn apply_patrol_animation(&mut self, mut apply: impl FnMut((usize, u32), f32, f32, f32) -> Result<()>) {
        for motion in self.patrol_motion.drain(..) {
            if let Err(error) = apply(self.source_keys[motion.owner], motion.previous, motion.speed, motion.patrol_speed) {
                self.script_animation_errors.push(format!("{} patrol locomotion: {error:#}", self.entities[motion.owner].name));
            }
        }
    }

    pub(super) fn apply_script_animation(
        &mut self,
        mut write: impl FnMut(usize, u32, &str) -> Result<()>,
    ) {
        while let Some((owner, event)) = self.script_animation.pop_front() {
            let (scene, entity) = self.source_keys[owner];
            match write(scene, entity, event) {
                Ok(()) => self.script_animation_applied += 1,
                Err(error) => {
                    let message = format!("{} AnimEvent({event}): {error:#}", self.entities[owner].name);
                    log::warn!("{message}");
                    self.script_animation_errors.push(message);
                }
            }
        }
    }

    pub(super) fn apply_script_draws(
        &mut self, draws: &mut [crate::render_support::viewport3d::GpuDrawCommand],
        sources: &[super::model_body_binding::DrawSource],
    ) -> Result<()> {
        self.script_poses.apply_draws(&self.entities, &self.source_keys, draws, sources)
    }

    pub fn apply_animation_writes(&mut self,mut write:impl FnMut(usize,u32,u32,bool)->Result<()>){
        while let Some(request)=self.tools.pending_animation.front().cloned() {
            let result=(||->Result<()> {
                let &(scene,entity)=self.source_keys.get(request.owner).context("Animation write lost its source owner")?;
                write(scene,entity,request.id,request.value)
            })();
            if let Err(error)=result {
                let error=format!("Player tool animation: {error:#}");
                if self.error.is_none(){self.error=Some(error);}else{let record=serde_json::json!({"error":error});if !self.source_errors.contains(&record){self.source_errors.push(record);}}
                break;
            }
            self.tools.animation_applied();
        }
    }
    pub fn advance_presentation(&mut self,real:f32,game:f32) {
        if self.error.is_some(){return;}
        // Camera fade color and scaled PC TimeManager publication remain
        // separate compatibility work. The active camera constructor color is0.
        let current=self.cutscene_input.current();
        let game_state=&mut self.game_state_events;
        if let Err(error)=self.hud.advance(real,game,false,0.,|effect|match effect {
            super::em2_hud::Effect::Unmute=>{self.audio_posts.unmute(&self.audio)?;Ok(())},
            // Explicit playtest delivery to its owned GameState listener;
            // complete native global registration remains separate boot work.
            super::em2_hud::Effect::FadeOutComplete=>game_state.receive(current,0x3d),
        }) {self.error=Some(format!("HUD presentation: {error:#}"));}
    }
    pub fn pc_render_profiles(&self)->std::sync::Arc<std::sync::Mutex<super::render_profiles::Registry>> {self.pc_render_profiles.clone()}
    fn refresh_pc_render_profiles(registry:&std::sync::Arc<std::sync::Mutex<super::render_profiles::Registry>>,entities:&[RuntimeEntity],retired:&HashSet<usize>)->Result<()> {
        registry.lock().map_err(|_|anyhow::anyhow!("Render-profile state lock poisoned"))?.refresh_profiles(entities.iter().enumerate().filter(|(owner,_)|!retired.contains(owner)).flat_map(|(owner,entity)|entity.components.iter().enumerate().filter(|(_,component)|component.class_name=="RenderSceneEffectsComponent").map(move |(index,component)|{
            let id=(owner,index);let result=(||->Result<_>{
                let candidate=super::render_profiles::Candidate::from_properties(id,entity.transform[12..15].try_into().unwrap(),|name|property(component,name).cloned(),true)?;
                let settings=super::render_profile_settings::Settings::read(|name|property(component,name).cloned(),true)?;
                Ok((candidate,std::sync::Arc::new(settings)))
            })().with_context(||format!("Render profile {}:{}",entity.scene,entity.name));(id,result)
        })));Ok(())
    }
    fn refresh_pc_light_sources(registry:&mut super::d3d9_scene_lights::Registry,entities:&[RuntimeEntity],source_keys:&[(usize,u32)],retired:&HashSet<usize>,hidden:&HashSet<usize>) {
        registry.refresh_scoped(entities.iter().enumerate().filter(|(owner,_)|!retired.contains(owner)).flat_map(|(owner,entity)| {
            entity.components.iter().enumerate().filter(|(_,c)|c.class_name=="JPSLightBakingComponent").map(move |(index,baking)| {
                let scene=source_keys.get(owner).map(|key|key.0);
                let result=(||->Result<Option<super::d3d9_sh_cache::Source>> {
                    ensure!(scene.is_some(),"PC SH source lost its scene identity");
                    let mut lights=entity.components.iter().filter(|c|c.class_name=="JPSLightComponent");
                    let light=lights.next().context("PC baking component has no light component")?;
                    ensure!(lights.next().is_none(),"PC baking owner has multiple light components; native association is unresolved");
                    super::d3d9_sh_cache::Source::from_properties(|name|property(light,name),|name|property(baking,name),
                        entity.transform[12..15].try_into().unwrap(),entity.runtime_rotation,true)
                })().with_context(||format!("PC SH source {}:{}",entity.scene,entity.name));
                ((owner,index),scene,entity.name.clone(),result)
            })
        }));
        registry.direct=entities.iter().enumerate()
            .filter(|(owner,_)|!retired.contains(owner)&&!hidden.contains(owner))
            .flat_map(|(_,entity)|entity.components.iter().filter(|c|c.class_name=="JPSLightComponent").filter_map(move |c| {
                super::d3d9_scene_lights::Direct::from_properties(|name|property(c,name),entity.transform[12..15].try_into().unwrap(),entity.runtime_rotation)
                    .inspect_err(|error|log::debug!("Skipping direct light {}: {error:#}",entity.name)).ok().flatten()
            })).collect();
    }
    pub(super) fn drain_emitter_materials(&mut self) -> super::d3d9_draw::Materials {
        self.scene_emitters.drain_materials()
    }

    pub(super) fn append_scene_emitters(&self, view: &[f32; 16], draws: &mut Vec<crate::render_support::viewport3d::GpuDrawCommand>) -> Result<()> {
        self.scene_emitters.append(view, &self.hidden, draws)
    }
    pub(super) fn source_errors(&self) -> &[serde_json::Value] { &self.source_errors }

    pub fn summary(&self) -> serde_json::Value {
        let marker_use=serde_json::json!({"requests_admitted":self.uses_started,"last_owner":self.last_usable,"disabled":self.disabled_usables.len(),"source_markers":self.usable_owners.len(),"scope":"Shared nearest selection, PC fast fields, basic lock and immediate marker OnUse; physical/cooperative/delayed use, native feedback/release and full input-state gates remain pending"});
        let mut report=serde_json::json!({"entities":self.entities.len(),"box_triggers":self.volumes.len(),"disabled_triggers":self.volumes.iter().filter(|v|v.disabled).map(|v|&self.entities[v.owner].name).collect::<Vec<_>>(),"entered":self.entered,"exited":self.exited,
            "callbacks_admitted":self.callbacks,"noncallable_inputs":self.skipped,"pending_deliveries":self.pending.len(),"delayed_deliveries":self.outputs.pending_count(),
            "retained_world_commands":self.retained_commands.len(),"time":self.time,"halted":self.error,
            "blocked_delivery":self.pending.front().map(|d|serde_json::json!({"owner":self.entities[d.connection.owner].name,"output":d.connection.output,"input":d.connection.input})),
            "players":self.players,"retired_entities":self.retired.len(),"pending_player_event":self.pending_player_event,"player_events_delivered":self.player_events_delivered,"last_player_change":self.last_player_change,
            "children":serde_json::json!({"links":self.child_links,"clone_failures":self.child_failures.iter().map(|(k,v)|(k.to_string(),v)).collect::<std::collections::BTreeMap<_,_>>(),"pending_component_hide_hooks":self.pending_hide_hooks,"drip_requests":serde_json::json!({"count":self.drip_request_count,"last":self.last_drip_request})}),"player_tools":self.tools.summary(),"abilities":self.abilities.summary(),"hud":self.hud.summary(),"sequences":self.sequences.summary(),"level_manager":self.level.summary(),"movies":self.movies.summary(),"music_cache":self.music.summary(),"music_overrides":self.music_overrides.summary(),"audio":self.audio.summary(),"audio_posts":self.audio_posts.summary(),"cameras":self.cameras,
            "quest_critical_path":self.quest_path,"quest_scope":"verified PC critical-path string selection; progression, constructor and save restoration remain unconnected",
            "maps":self.maps,"map_scope":"verified PC volume selection; HUD rendering, markers and volume lifecycle remain unconnected",
            "camera_scope":"override stack, AutoLevel, PC profile construction and custom/reset writers; transition dispatch requires CheckDataSet geometry and target-event receivers; base blending verified at explicit x87 precisions, actual render-thread precision and PC camera generator/presentation unverified",
            "player_ground_properties":self.entities[self.player].components.iter().find(|c|c.class_name=="OnGroundStateComponent").map(|c|c.properties.iter().filter(|p|p.name=="Max Move Speed").map(|p|(&p.name,&p.value)).collect::<std::collections::BTreeMap<_,_>>()),
            "float_property_scope":"verified PC OnGroundState Max Move Speed scalar; other descriptors and player locomotion remain unconnected",
            "player_manager_scope":"single-player AI companion disable; primary/human handoff and replacement factory unsupported",
            "source_errors":self.source_errors,"trigger_contact_parity_verified":false,"full_scene_lifecycle_connected":false});
        report["brush"] = match &self.brush {
            Ok(brush) => serde_json::json!({"emitted":brush.projectiles.emitted,"contacts":brush.projectiles.contacts}),
            Err(error) => serde_json::json!({"load_error":error}),
        };
        report["pickups"] = self.pickups.summary();
        report["pc_light_sources"]=self.pc_light_sources.summary();
        report["dialogue_voice"]=serde_json::json!({"posted":self.dialogue_voices_posted,"playing_id":self.dialogue_voice.map(|(_,id)|id).filter(|id|*id!=0)});
        let mut jigsaws = self.jigsaw_paint.values().collect::<Vec<_>>();
        jigsaws.sort_unstable_by_key(|state| state.source);
        report["jigsaw_paint"] = serde_json::json!({
            "queries": self.jigsaw_queries,
            "changes": self.jigsaw_changes,
            "pending_changes": self.pending_jigsaw_paint.len(),
            "placements": jigsaws.into_iter().map(|state| serde_json::json!({
                "scene": state.source.0, "entity": state.source.1,
                "previous": state.previous, "current": state.pieces.percentage(),
                "pieces": state.pieces.painted.len(),
            })).collect::<Vec<_>>(),
        });
        report["pc_render_profiles"]=match self.pc_render_profiles.lock(){Ok(state)=>state.summary(),Err(_)=>serde_json::json!({"error":"Render-profile state lock poisoned"})};
        report["items"] = self.items.summary();
        report["cutscene_input"]=serde_json::json!({"state":self.cutscene_input,"scope":"PC restriction/release counters and main-game/cutscene stack connected to shared controller; diagnostic MainGame initial context; native state-entry HUD, events, lotcheck and arbitrary GameState transitions pending"});
        report["pending_camera_clear"]=serde_json::json!(self.pending_camera_clear);
        report["player_constraints"]=serde_json::json!(self.player_constraints);
        report["guardians"]=serde_json::json!(self.guardians);
        report["camera_manager"]=self.camera_manager.as_ref().map(|manager|manager.summary()).unwrap_or(serde_json::Value::Null);
        report["control_camera_frame"] = serde_json::json!(self.control_camera_frame);
        report["igc"]=self.igc.summary();
        report["igc_sound_bindings"]=serde_json::json!(self.igc_sound_owners);
        report["igc_origin_token"]=serde_json::json!(self.igc_origin_token);
        report["game_state_events"]=self.game_state_events.summary();
        report["named_component_disables"]=serde_json::json!(self.disabled_components.len());
        report["player_movement_enabled"] = serde_json::json!(self.player_movement_enabled());
        report["checkpoint"] = self.checkpoint.summary();
        report["script_poses"] = self.script_poses.summary(&self.entities);
        report["patrol"] = self.patrol.summary(&self.entities);
        report["logic_timers"] = self.timers.summary();
        report["script_feedback"] = serde_json::json!({"shake_requests": self.feedback.shake_requests,
            "rumble_requests": self.feedback.rumble_requests, "angles": self.feedback.angles()});
        report["script_properties"] = serde_json::json!({
            "lifetime_writes": self.lifetime_writes, "active_lifetimes": self.active_lifetimes.len(),
            "lifetime_expirations": self.lifetime_expirations, "material_alpha_writes": self.material_alpha_writes,
            "material_alpha_draws": self.material_alpha_draws,
        });
        report["script_animation"] = serde_json::json!({
            "applied": self.script_animation_applied,
            "pending": self.script_animation.len(),
            "errors": self.script_animation_errors,
        });
        report["map_arrival"] = serde_json::json!({
            "published": self.map_arrival_published,
            "level_callbacks_admitted": self.map_arrival_callbacks[0],
            "scene_callbacks_admitted": self.map_arrival_callbacks[1],
            "failed_callbacks": self.map_arrival_errors,
        });
        report["igc_dialogue"]=serde_json::json!({"requests":self.igc_dialogue_requests,"last":self.last_igc_dialogue,"bindings":self.igc_dialogue_owners});
        report["igc_controls"]=serde_json::json!({"animation_dispatches":self.igc_animation_dispatches,"dispatches":self.igc_control_dispatches,"writes_applied":self.igc_control_writes_applied,"pending":self.igc_player_writes,"bindings":self.igc_control_owners,
            "scope":"Native control order/rotation and force-visible bits; shared primary-player relocation and motion. Native EM2 proxy/contact lifecycle and non-player AI/child/target controls remain incomplete"});
        report["entity_teleports"] = serde_json::json!({"non_player_applied": self.entity_teleports_applied, "pending_ground_queries": self.entity_teleports.len()});
        report["collision_membership"] = serde_json::json!({"applied_bodies": self.collision_membership_bodies, "pending": self.pending_collision_membership});
        report["active_audio_effects"] = serde_json::json!(self.active_audio_effects.iter()
            .map(|owner| self.entities[*owner].name.as_str()).collect::<std::collections::BTreeSet<_>>());
        report["gamebryo_cameras"]=self.gamebryo_cameras.summary();
        report["scene_emitters"] = self.scene_emitters.summary();
        report["factory_spawns"] = serde_json::json!({"published":self.spawns.published,"pending":self.spawns.pending.len(),
            "failed":self.spawns.failed,"last_failure":self.spawns.last_failure});
        report["spin"] = serde_json::json!({"active":self.spin.active,"starts":self.spin_starts,
            "damage_events":self.spin_damage_count,"last_hit":self.last_spin_hit});
        report["marker_use"]=marker_use;
        report["retirement"]=serde_json::json!({"pending_collision_sources":self.pending_collision_retirements,"scope":"Registered aliases, scripts, owned children, IO, trigger queries and static collision retirement; complete native per-component/world-event cleanup remains pending"});
        report["camera_trackers"]=serde_json::json!(self.camera_trackers);
        report
    }
}
