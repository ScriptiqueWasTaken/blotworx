//! Extensible Multiplayer Game Modes:
//! - `CampaignCoop`: Play EM1 or EM2 normally in co-op (up to 16 players + local split-screen).
//! - `PropHunt`: Static-world Hide & Seek where Props morph into real level props and Hunters search!
//! - `Sandbox`: Garry's Mod-style creative sandbox with 3D-preview Spawn Menu (Q), solid colliding &
//!   breakable props, living Havok-animated physics NPCs, Physgun/Remover/Duplicator/Resizer that
//!   manipulate BOTH spawned objects AND existing level NPCs/props, plus Noclip (V) & Undo (Z)!

use crate::blotworx::physics::{Collision, Player};
use crate::render_support::viewport3d::GpuDrawCommand;
use egui::{Align2, Color32, CornerRadius, FontId, Pos2, Rect, Stroke, Vec2};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use super::custom_characters::{
    render_draws_thumbnail, CharacterAudioCue, CharacterSource, CustomCharacterModelCache,
    CHARACTER_CATEGORIES, GLOBAL_PROP_CATEGORIES,
};

// ═══════════════════════════════════════════════════════════════════════════════
// Extensible Game Mode Registry
// ═══════════════════════════════════════════════════════════════════════════════

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum GameMode {
    #[default]
    CampaignCoop = 0,
    PropHunt = 1,
    Sandbox = 2,
}

impl GameMode {
    pub const ALL: [GameMode; 3] = [
        GameMode::CampaignCoop,
        GameMode::PropHunt,
        GameMode::Sandbox,
    ];

    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::PropHunt,
            2 => Self::Sandbox,
            _ => Self::CampaignCoop,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::CampaignCoop => "Campaign Co-op",
            Self::PropHunt => "Prop Hunt",
            Self::Sandbox => "Sandbox (GMod)",
        }
    }

    pub fn badge(self) -> Option<&'static str> {
        match self {
            Self::CampaignCoop => None,
            Self::PropHunt => Some("NEW"),
            Self::Sandbox => Some("GMOD"),
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::CampaignCoop => "Play through Epic Mickey or Epic Mickey 2 normally with shared progression, quests, bosses, and split-screen or online co-op.",
            Self::PropHunt => "Levels run in a clean static state so nothing breaks! Props morph into real level props and hide while Hunters search with Paint, Thinner & Spin attacks.",
            Self::Sandbox => "GMod-style creative playground! Spawn colliding/breakable level props & living EM1+EM2 NPCs with 3D previews (Q), grab existing level NPCs & props with Physgun (G), Noclip (V) & Undo (Z).",
        }
    }

    pub fn runs_static_world(self, sandbox_static: bool) -> bool {
        match self {
            Self::CampaignCoop => false,
            Self::PropHunt => true,
            Self::Sandbox => sandbox_static,
        }
    }
}

pub const FUTURE_GAME_MODES: &[(&str, &str)] = &[
    (
        "Paint Turf War",
        "Team paint-vs-thinner territory control across Wasteland arenas (coming in a future update).",
    ),
    (
        "Infection Tag",
        "Blotling infection survival mode across static Wasteland levels (coming in a future update).",
    ),
];

// ═══════════════════════════════════════════════════════════════════════════════
// Lobby & Mode Settings (synced Host -> Clients via Packet::LobbyConfig)
// ═══════════════════════════════════════════════════════════════════════════════

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PropHuntConfig {
    pub hide_seconds: u16,
    pub round_seconds: u16,
    pub hunter_count: u8,
    pub taunt_interval_seconds: u16,
    pub allow_prop_rotation_lock: bool,
    pub allow_mid_round_morph: bool,
    pub prop_speed_boost: f32,
    pub wrong_shot_penalty: u8,
    pub max_prop_size_meters: f32,
}

impl Default for PropHuntConfig {
    fn default() -> Self {
        Self {
            hide_seconds: 25,
            round_seconds: 180,
            hunter_count: 1,
            taunt_interval_seconds: 30,
            allow_prop_rotation_lock: true,
            allow_mid_round_morph: true,
            prop_speed_boost: 1.08,
            wrong_shot_penalty: 1,
            max_prop_size_meters: 5.5,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SandboxConfig {
    pub static_world: bool,
    pub infinite_brush: bool,
    pub allow_noclip: bool,
    pub god_mode: bool,
    pub max_spawned_props: u16,
    pub speed_multiplier: f32,
    pub jump_multiplier: f32,
    pub spawn_frozen: bool,
    pub npc_ai_active: bool,
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            static_world: false,
            infinite_brush: true,
            allow_noclip: true,
            god_mode: true,
            max_spawned_props: 150,
            speed_multiplier: 1.0,
            jump_multiplier: 1.0,
            spawn_frozen: false,
            npc_ai_active: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LobbySettings {
    pub game_mode: GameMode,
    pub max_players: u8,
    pub custom_characters_enabled: bool,
    pub player_collision: bool,
    pub friendly_fire: bool,
    pub shared_checkpoints: bool,
    pub proximity_voice: bool,
    pub voice_range: f32,
    pub prop_hunt: PropHuntConfig,
    pub sandbox: SandboxConfig,
}

impl Default for LobbySettings {
    fn default() -> Self {
        Self {
            game_mode: GameMode::CampaignCoop,
            max_players: 16,
            custom_characters_enabled: false,
            player_collision: true,
            friendly_fire: false,
            shared_checkpoints: true,
            proximity_voice: true,
            voice_range: 32.0,
            prop_hunt: PropHuntConfig::default(),
            sandbox: SandboxConfig::default(),
        }
    }
}

impl LobbySettings {
    pub fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        serde_json::from_slice(bytes).ok()
    }
}

// ═══════════════════════════════════════════════════════════════════════════════
// World Prop Extraction (from live EM1 / EM2 level draw lists)
// ═══════════════════════════════════════════════════════════════════════════════

#[derive(Clone)]
pub struct WorldPropTemplate {
    pub prop_id: u32,
    pub name: String,
    pub draws: Vec<GpuDrawCommand>,
    pub half_extents: [f32; 3],
    pub height: f32,
    pub max_dim: f32,
    pub breakable: bool,
    pub explosive: bool,
}

impl WorldPropTemplate {
    /// Build an exact Box3D collision hull matching this prop's real footprint & height!
    pub fn collision_hull(&self) -> super::super::character_hull::ConvexHull {
        let hx = (self.half_extents[0] - 0.04).clamp(0.14, 1.35);
        let hz = (self.half_extents[2] - 0.04).clamp(0.14, 1.35);
        let h = (self.height - 0.04).clamp(0.28, 3.6);
        super::super::character_hull::ConvexHull {
            vertices: vec![
                [-hx, 0.04, -hz],
                [hx, 0.04, -hz],
                [hx, 0.04, hz],
                [-hx, 0.04, hz],
                [-hx, h, -hz],
                [hx, h, -hz],
                [hx, h, hz],
                [-hx, h, hz],
            ],
            radius: 0.04,
        }
    }

    pub fn append_at(
        &self,
        pos: [f32; 3],
        yaw: f32,
        scale: f32,
        thinned: bool,
        out_draws: &mut Vec<GpuDrawCommand>,
    ) {
        let (sy, cy) = yaw.sin_cos();
        let s = scale.clamp(0.15, 5.0);
        let mat = [
            cy * s, 0.0, -sy * s, 0.0,
            0.0, s, 0.0, 0.0,
            sy * s, 0.0, cy * s, 0.0,
            pos[0], pos[1], pos[2], 1.0,
        ];
        for base in &self.draws {
            let mut d = base.clone();
            d.trans_mat = mat;
            if thinned {
                d.color = [0.45, 0.85, 0.45, 0.28];
            }
            out_draws.push(d);
        }
    }
}

fn friendly_prop_name(draw: &GpuDrawCommand, idx: usize) -> (String, bool, bool) {
    let raw = draw
        .material
        .as_ref()
        .and_then(|m| m.textures.first().map(|t| t.path.as_str()))
        .unwrap_or("");
    let norm_raw = raw.replace('\\', "/");
    let stem = norm_raw
        .rsplit('/')
        .next()
        .unwrap_or("")
        .trim_end_matches(".nif_wii")
        .trim_end_matches(".nif")
        .trim_end_matches("_tex")
        .trim_end_matches("_d")
        .trim_end_matches("_D");
    let low = stem.to_ascii_lowercase();
    let explosive = low.contains("tnt") || low.contains("bomb") || low.contains("explos") || low.contains("firework") || low.contains("powder");
    let breakable = explosive
        || low.contains("barrel")
        || low.contains("crate")
        || low.contains("box")
        || low.contains("pot")
        || low.contains("vase")
        || low.contains("urn")
        || low.contains("jar")
        || low.contains("chest")
        || low.contains("keg")
        || low.contains("destruct")
        || low.contains("break");
    let name = if stem.len() >= 3 {
        let clean: String = stem
            .replace('_', " ")
            .chars()
            .take(26)
            .collect();
        clean.trim().to_owned()
    } else {
        format!("Level Prop #{idx}")
    };
    (name, breakable, explosive)
}

fn clean_entity_prop_name(raw: &str) -> (String, bool, bool) {
    let low = raw.to_ascii_lowercase();
    let explosive = low.contains("tnt") || low.contains("bomb") || low.contains("explos") || low.contains("firework") || low.contains("powder");
    let breakable = explosive
        || low.contains("barrel")
        || low.contains("crate")
        || low.contains("box")
        || low.contains("pot")
        || low.contains("vase")
        || low.contains("urn")
        || low.contains("jar")
        || low.contains("chest")
        || low.contains("keg")
        || low.contains("destruct")
        || low.contains("break");
    // Strip ugly level prefixes like "ms_v1_" / "hub_" / numeric suffixes
    let trimmed = raw
        .rsplit(['/', '\\', ':'])
        .next()
        .unwrap_or(raw)
        .replace('_', " ");
    let words: Vec<&str> = trimmed
        .split_whitespace()
        .filter(|w| {
            let wl = w.to_ascii_lowercase();
            !matches!(wl.as_str(), "ms" | "gv" | "dbc" | "tl" | "hub" | "inert" | "prop" | "static" | "01a" | "01b" | "01" | "02" | "03")
        })
        .collect();
    let joined = if words.is_empty() { trimmed } else { words.join(" ") };
    let clean: String = joined.chars().take(28).collect();
    (clean.trim().to_owned(), breakable, explosive)
}

/// Extract FULL multi-submesh level props (lightposts/streetlamps, mailboxes, hydrants, benches,
/// trash cans, barrels, crates, signs, planters, lanterns, carts) directly from real level entities!
pub fn extract_world_props_from_entities(
    handles: &[WorldEntityHandle],
    draws: &[GpuDrawCommand],
) -> Vec<WorldPropTemplate> {
    let mut out = Vec::new();
    let mut seen_sigs: HashSet<(String, u32)> = HashSet::new();

    for wh in handles {
        let low = wh.label.to_ascii_lowercase();
        // Skip characters, invisible triggers, cameras, sky/terrain shells
        if low.contains("trigger")
            || low.contains("camera")
            || low.contains("marker")
            || low.contains("spawner")
            || low.contains("portal")
            || low.contains("sound")
            || low.contains("light_point")
            || low.contains("mickey")
            || low.contains("oswald")
            || low.contains("gremlin")
            || low.contains("npc")
            || low.contains("spatter")
            || low.contains("blotling")
            || low.contains("beetleworx")
            || low.contains("wall")
            || low.contains("floor")
            || low.contains("ground")
            || low.contains("building")
            || low.contains("roof")
            || low.contains("sky")
        {
            continue;
        }
        let mut wmin = [f32::INFINITY; 3];
        let mut wmax = [f32::NEG_INFINITY; 3];
        let mut valid_draws = Vec::new();
        for &di in &wh.draw_indices {
            let Some(d) = draws.get(di) else { continue };
            if d.skybox || d.indices.is_empty() || d.v_data.is_empty() {
                continue;
            }
            let (lo, hi) = crate::render_support::viewport3d::transform_aabb(d.aabb_min, d.aabb_max, &d.trans_mat);
            if !lo[0].is_finite() || !hi[0].is_finite() {
                continue;
            }
            for k in 0..3 {
                wmin[k] = wmin[k].min(lo[k]);
                wmax[k] = wmax[k].max(hi[k]);
            }
            valid_draws.push(d);
        }
        if valid_draws.is_empty() || !wmin[0].is_finite() {
            continue;
        }
        let sx = (wmax[0] - wmin[0]).abs();
        let sy = (wmax[1] - wmin[1]).abs();
        let sz = (wmax[2] - wmin[2]).abs();
        let max_dim = sx.max(sy).max(sz);
        let horiz = sx.max(sz);
        // Allow tall slender props like streetlamps/lightposts up to 5.8m tall (while rejecting giant walls > 3.6m wide)!
        if !(0.22..=5.8).contains(&max_dim) || sy < 0.14 || horiz > 3.6 {
            continue;
        }
        let (name, breakable, explosive) = clean_entity_prop_name(&wh.label);
        if name.len() < 2 {
            continue;
        }
        let sig = (name.to_ascii_lowercase(), (max_dim * 10.0).round() as u32);
        if !seen_sigs.insert(sig) {
            continue;
        }
        let cx = (wmin[0] + wmax[0]) * 0.5;
        let base_y = wmin[1];
        let cz = (wmin[2] + wmax[2]) * 0.5;
        let mut centered_draws = Vec::with_capacity(valid_draws.len());
        for d in valid_draws {
            let m = &d.trans_mat;
            let mut verts = Vec::with_capacity(d.v_data.len());
            let mut lmin = [f32::INFINITY; 3];
            let mut lmax = [f32::NEG_INFINITY; 3];
            for v in d.v_data.chunks_exact(12) {
                let wx = v[0] * m[0] + v[1] * m[4] + v[2] * m[8] + m[12] - cx;
                let wy = v[0] * m[1] + v[1] * m[5] + v[2] * m[9] + m[13] - base_y;
                let wz = v[0] * m[2] + v[1] * m[6] + v[2] * m[10] + m[14] - cz;
                let nx = v[3] * m[0] + v[4] * m[4] + v[5] * m[8];
                let ny = v[3] * m[1] + v[4] * m[5] + v[5] * m[9];
                let nz = v[3] * m[2] + v[4] * m[6] + v[5] * m[10];
                let nlen = (nx * nx + ny * ny + nz * nz).sqrt().max(1e-4);
                lmin[0] = lmin[0].min(wx); lmin[1] = lmin[1].min(wy); lmin[2] = lmin[2].min(wz);
                lmax[0] = lmax[0].max(wx); lmax[1] = lmax[1].max(wy); lmax[2] = lmax[2].max(wz);
                verts.extend_from_slice(&[wx, wy, wz, nx / nlen, ny / nlen, nz / nlen, v[6], v[7], v[8], v[9], v[10], v[11]]);
            }
            let mut cd = d.clone();
            cd.v_data = Arc::new(verts);
            cd.trans_mat = [1.,0.,0.,0., 0.,1.,0.,0., 0.,0.,1.,0., 0.,0.,0.,1.];
            cd.aabb_min = lmin;
            cd.aabb_max = lmax;
            cd.projected_shadow = false;
            cd.force_scene_visible = true;
            centered_draws.push(cd);
        }
        out.push(WorldPropTemplate {
            prop_id: (out.len() + 1) as u32,
            name,
            draws: centered_draws,
            half_extents: [(sx * 0.5).max(0.18), (sy * 0.5).max(0.18), (sz * 0.5).max(0.18)],
            height: sy,
            max_dim,
            breakable,
            explosive,
        });
        if out.len() >= 160 {
            break;
        }
    }
    // Sort iconic street props (lamp/post/mailbox/barrel/crate/bench/hydrant/trash/sign) first!
    let priority = |n: &str| -> u8 {
        let l = n.to_ascii_lowercase();
        if l.contains("lamp") || l.contains("post") || l.contains("mailbox") || l.contains("hydrant")
            || l.contains("barrel") || l.contains("crate") || l.contains("bench") || l.contains("trash")
            || l.contains("can") || l.contains("pot") || l.contains("sign") || l.contains("chair")
            || l.contains("table") || l.contains("cart") || l.contains("lantern") || l.contains("bush")
        {
            0
        } else {
            1
        }
    };
    out.sort_by(|a, b| priority(&a.name).cmp(&priority(&b.name)).then_with(|| a.name.cmp(&b.name)));
    for (i, p) in out.iter_mut().enumerate() {
        p.prop_id = (i + 1) as u32;
    }
    out
}

/// Extract distinct prop-sized meshes (0.25m..5.5m) from a loaded level's draw list,
/// centering X/Z at 0 and grounding bottom Y at 0 so they spawn/morph cleanly anywhere.
pub fn extract_world_props(draws: &[GpuDrawCommand]) -> Vec<WorldPropTemplate> {
    let mut out = Vec::new();
    let mut seen_keys: Vec<(usize, u32)> = Vec::new();

    for (i, d) in draws.iter().enumerate() {
        if d.skybox || d.indices.is_empty() || d.v_data.is_empty() {
            continue;
        }
        let m = &d.trans_mat;
        let mut wmin = [f32::INFINITY; 3];
        let mut wmax = [f32::NEG_INFINITY; 3];
        for corner_bits in 0..8u8 {
            let lx = if corner_bits & 1 != 0 { d.aabb_max[0] } else { d.aabb_min[0] };
            let ly = if corner_bits & 2 != 0 { d.aabb_max[1] } else { d.aabb_min[1] };
            let lz = if corner_bits & 4 != 0 { d.aabb_max[2] } else { d.aabb_min[2] };
            let wx = lx * m[0] + ly * m[4] + lz * m[8] + m[12];
            let wy = lx * m[1] + ly * m[5] + lz * m[9] + m[13];
            let wz = lx * m[2] + ly * m[6] + lz * m[10] + m[14];
            if !wx.is_finite() || !wy.is_finite() || !wz.is_finite() {
                continue;
            }
            wmin[0] = wmin[0].min(wx);
            wmin[1] = wmin[1].min(wy);
            wmin[2] = wmin[2].min(wz);
            wmax[0] = wmax[0].max(wx);
            wmax[1] = wmax[1].max(wy);
            wmax[2] = wmax[2].max(wz);
        }
        if !wmin[0].is_finite() || !wmax[0].is_finite() {
            continue;
        }
        let sx = (wmax[0] - wmin[0]).abs();
        let sy = (wmax[1] - wmin[1]).abs();
        let sz = (wmax[2] - wmin[2]).abs();
        let max_dim = sx.max(sy).max(sz);
        if !(0.25..=3.8).contains(&max_dim) || sy < 0.14 {
            continue;
        }
        let sig = (d.indices.len(), (max_dim * 20.0).round() as u32);
        if seen_keys.contains(&sig) {
            continue;
        }
        seen_keys.push(sig);

        let cx = (wmin[0] + wmax[0]) * 0.5;
        let base_y = wmin[1];
        let cz = (wmin[2] + wmax[2]) * 0.5;
        let mut centered_verts = Vec::with_capacity(d.v_data.len());
        let mut local_min = [f32::INFINITY; 3];
        let mut local_max = [f32::NEG_INFINITY; 3];
        for v in d.v_data.chunks_exact(12) {
            let wx = v[0] * m[0] + v[1] * m[4] + v[2] * m[8] + m[12] - cx;
            let wy = v[0] * m[1] + v[1] * m[5] + v[2] * m[9] + m[13] - base_y;
            let wz = v[0] * m[2] + v[1] * m[6] + v[2] * m[10] + m[14] - cz;
            let nx = v[3] * m[0] + v[4] * m[4] + v[5] * m[8];
            let ny = v[3] * m[1] + v[4] * m[5] + v[5] * m[9];
            let nz = v[3] * m[2] + v[4] * m[6] + v[5] * m[10];
            let nlen = (nx * nx + ny * ny + nz * nz).sqrt().max(1e-4);
            local_min[0] = local_min[0].min(wx);
            local_min[1] = local_min[1].min(wy);
            local_min[2] = local_min[2].min(wz);
            local_max[0] = local_max[0].max(wx);
            local_max[1] = local_max[1].max(wy);
            local_max[2] = local_max[2].max(wz);
            centered_verts.extend_from_slice(&[
                wx, wy, wz,
                nx / nlen, ny / nlen, nz / nlen,
                v[6], v[7],
                v[8], v[9], v[10], v[11],
            ]);
        }
        let mut cloned = d.clone();
        cloned.v_data = Arc::new(centered_verts);
        cloned.trans_mat = [
            1., 0., 0., 0.,
            0., 1., 0., 0.,
            0., 0., 1., 0.,
            0., 0., 0., 1.,
        ];
        cloned.aabb_min = local_min;
        cloned.aabb_max = local_max;
        cloned.projected_shadow = false;
        cloned.force_scene_visible = true;

        let (name, breakable, explosive) = friendly_prop_name(d, i + 1);
        out.push(WorldPropTemplate {
            prop_id: (out.len() + 1) as u32,
            name,
            draws: vec![cloned],
            half_extents: [(sx * 0.5).max(0.18), (sy * 0.5).max(0.18), (sz * 0.5).max(0.18)],
            height: sy,
            max_dim,
            breakable,
            explosive,
        });
        if out.len() >= 72 {
            break;
        }
    }
    out
}

// ═══════════════════════════════════════════════════════════════════════════════
// Prop Hunt Runtime
// ═══════════════════════════════════════════════════════════════════════════════

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PropHuntTeam {
    #[default]
    Prop,
    Hunter,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PropHuntPhase {
    #[default]
    Waiting,
    Hiding,
    Hunting,
    RoundOver,
}

#[derive(Clone, Debug)]
pub struct TauntPing {
    pub pos: [f32; 3],
    pub label: String,
    pub remaining: f32,
}

#[derive(Default)]
pub struct PropHuntRuntime {
    pub phase: PropHuntPhase,
    pub timer: f32,
    pub round_number: u32,
    pub local_team: PropHuntTeam,
    pub p2_team: PropHuntTeam,
    pub local_prop_id: u32,
    pub p2_prop_id: u32,
    pub local_prop_locked: bool,
    pub local_locked_yaw: f32,
    pub p2_prop_locked: bool,
    pub p2_locked_yaw: f32,
    pub local_hp: i32,
    pub p2_hp: i32,
    pub local_alive: bool,
    pub p2_alive: bool,
    pub taunt_cooldown: f32,
    pub auto_taunt_timer: f32,
    pub taunts: Vec<TauntPing>,
    pub scores: BTreeMap<u8, i32>,
    pub winner: Option<PropHuntTeam>,
    pub world_props: Vec<WorldPropTemplate>,
    pub props_level_hash: u32,
    pub applied_hull_prop_id: u32,
    pub banner_notice: Option<(String, f32)>,
}

impl PropHuntRuntime {
    pub fn ensure_world_props_from_entities(
        &mut self,
        level_hash: u32,
        handles: &[WorldEntityHandle],
        draws: &[GpuDrawCommand],
    ) {
        if self.props_level_hash == level_hash && !self.world_props.is_empty() {
            return;
        }
        let mut extracted = extract_world_props_from_entities(handles, draws);
        if extracted.len() < 8 {
            let fallback = extract_world_props(draws);
            for mut f in fallback {
                f.prop_id = (extracted.len() + 1) as u32;
                extracted.push(f);
            }
        }
        self.world_props = extracted;
        self.props_level_hash = level_hash;
        self.applied_hull_prop_id = 0;
        if let Some(first) = self.world_props.first() {
            if self.local_prop_id == 0 || !self.world_props.iter().any(|p| p.prop_id == self.local_prop_id) {
                self.local_prop_id = first.prop_id;
            }
            if self.p2_prop_id == 0 || !self.world_props.iter().any(|p| p.prop_id == self.p2_prop_id) {
                self.p2_prop_id = self.world_props.get(1).unwrap_or(first).prop_id;
            }
        }
    }

    /// True Garry's Mod Prop Hunt aim-to-morph: look at ANY real prop in the level (lightpost,
    /// mailbox, barrel, bench, crate, sign, flowerpot!) and press `E` to morph directly into it!
    pub fn morph_to_aimed_world_prop(
        &mut self,
        eye: [f32; 3],
        forward: [f32; 3],
        handles: &[WorldEntityHandle],
        draws: &[GpuDrawCommand],
        cfg: &PropHuntConfig,
    ) -> bool {
        let mut best: Option<(f32, &WorldEntityHandle)> = None;
        for wh in handles {
            let vx = wh.center[0] - eye[0];
            let vy = wh.center[1] - eye[1];
            let vz = wh.center[2] - eye[2];
            let along = vx * forward[0] + vy * forward[1] + vz * forward[2];
            if along < 0.5 || along > 14.0 {
                continue;
            }
            let px = vx - forward[0] * along;
            let py = vy - forward[1] * along;
            let pz = vz - forward[2] * along;
            let hit_r = wh.radius.clamp(0.45, 2.2);
            if px * px + py * py + pz * pz <= hit_r * hit_r && best.is_none_or(|(d, _)| along < d) {
                best = Some((along, wh));
            }
        }
        let Some((_, target)) = best else {
            return false;
        };
        let one = extract_world_props_from_entities(std::slice::from_ref(target), draws);
        let Some(mut tpl) = one.into_iter().next() else {
            return false;
        };
        if tpl.max_dim > cfg.max_prop_size_meters {
            self.banner_notice = Some((format!("{} is too large to morph into!", tpl.name), 1.6));
            return false;
        }
        // Reuse existing matching prop template or register this aimed prop immediately
        if let Some(existing) = self.world_props.iter().find(|p| p.name.eq_ignore_ascii_case(&tpl.name)) {
            self.local_prop_id = existing.prop_id;
            self.banner_notice = Some((format!("Morphed into: {}", existing.name), 1.8));
        } else {
            let new_id = self.world_props.iter().map(|p| p.prop_id).max().unwrap_or(0) + 1;
            tpl.prop_id = new_id;
            let name = tpl.name.clone();
            self.world_props.push(tpl);
            self.local_prop_id = new_id;
            self.banner_notice = Some((format!("Morphed into: {name}"), 1.8));
        }
        true
    }

    pub fn ensure_world_props(&mut self, level_hash: u32, draws: &[GpuDrawCommand]) {
        if self.props_level_hash == level_hash && !self.world_props.is_empty() {
            return;
        }
        self.world_props = extract_world_props(draws);
        self.props_level_hash = level_hash;
        if let Some(first) = self.world_props.first() {
            if self.local_prop_id == 0 {
                self.local_prop_id = first.prop_id;
            }
            if self.p2_prop_id == 0 {
                self.p2_prop_id = self.world_props.get(1).unwrap_or(first).prop_id;
            }
        }
    }

    pub fn start_round(&mut self, cfg: &PropHuntConfig, split_active: bool) {
        self.round_number = self.round_number.saturating_add(1);
        self.phase = PropHuntPhase::Hiding;
        self.timer = f32::from(cfg.hide_seconds.max(5));
        self.local_hp = 5;
        self.p2_hp = 5;
        self.local_alive = true;
        self.p2_alive = true;
        self.local_prop_locked = false;
        self.p2_prop_locked = false;
        self.winner = None;
        self.auto_taunt_timer = f32::from(cfg.taunt_interval_seconds.max(10));
        self.taunts.clear();

        if split_active {
            if self.round_number % 2 == 1 {
                self.local_team = PropHuntTeam::Hunter;
                self.p2_team = PropHuntTeam::Prop;
            } else {
                self.local_team = PropHuntTeam::Prop;
                self.p2_team = PropHuntTeam::Hunter;
            }
        } else {
            self.local_team = PropHuntTeam::Prop;
            self.p2_team = PropHuntTeam::Hunter;
        }
        self.banner_notice = Some((
            format!("ROUND {} — PROPS HIDE! ({}s)", self.round_number, cfg.hide_seconds),
            3.5,
        ));
    }

    pub fn cycle_local_prop(&mut self, dir: i32, cfg: &PropHuntConfig) {
        let eligible: Vec<u32> = self
            .world_props
            .iter()
            .filter(|p| p.max_dim <= cfg.max_prop_size_meters)
            .map(|p| p.prop_id)
            .collect();
        if eligible.is_empty() {
            return;
        }
        let cur = eligible.iter().position(|&id| id == self.local_prop_id).unwrap_or(0);
        let next = if dir >= 0 {
            (cur + 1) % eligible.len()
        } else {
            (cur + eligible.len() - 1) % eligible.len()
        };
        self.local_prop_id = eligible[next];
        if let Some(p) = self.prop_by_id(self.local_prop_id) {
            self.banner_notice = Some((format!("Morphed into: {}", p.name), 1.8));
        }
    }

    pub fn cycle_p2_prop(&mut self, dir: i32, cfg: &PropHuntConfig) {
        let eligible: Vec<u32> = self
            .world_props
            .iter()
            .filter(|p| p.max_dim <= cfg.max_prop_size_meters)
            .map(|p| p.prop_id)
            .collect();
        if eligible.is_empty() {
            return;
        }
        let cur = eligible.iter().position(|&id| id == self.p2_prop_id).unwrap_or(0);
        let next = if dir >= 0 {
            (cur + 1) % eligible.len()
        } else {
            (cur + eligible.len() - 1) % eligible.len()
        };
        self.p2_prop_id = eligible[next];
    }

    pub fn prop_by_id(&self, prop_id: u32) -> Option<&WorldPropTemplate> {
        self.world_props.iter().find(|p| p.prop_id == prop_id)
    }

    pub fn trigger_taunt(&mut self, pos: [f32; 3], who: &str) -> bool {
        if self.taunt_cooldown > 0.0 {
            return false;
        }
        self.taunt_cooldown = 4.0;
        self.taunts.push(TauntPing {
            pos,
            label: format!("♪ {who} whistled!"),
            remaining: 4.5,
        });
        self.banner_notice = Some(("Taunt Whistle! (+10 bravery)".into(), 1.6));
        true
    }

    pub fn check_hunter_attack(
        &mut self,
        attacker_pos: [f32; 3],
        attack_radius: f32,
        target_pos: Option<[f32; 3]>,
        attacker_is_p1: bool,
        cfg: &PropHuntConfig,
    ) -> bool {
        if self.phase != PropHuntPhase::Hunting {
            return false;
        }
        let hit_target = target_pos.is_some_and(|tp| {
            let dx = tp[0] - attacker_pos[0];
            let dy = tp[1] - attacker_pos[1];
            let dz = tp[2] - attacker_pos[2];
            dx * dx + dy * dy + dz * dz <= attack_radius * attack_radius
        });
        if hit_target {
            if attacker_is_p1 {
                self.p2_hp = (self.p2_hp - 2).max(0);
                if self.p2_hp == 0 {
                    self.p2_alive = false;
                    *self.scores.entry(0).or_insert(0) += 100;
                    self.winner = Some(PropHuntTeam::Hunter);
                    self.phase = PropHuntPhase::RoundOver;
                    self.timer = 6.0;
                    self.banner_notice = Some(("HUNTERS WIN! All Props caught!".into(), 5.0));
                } else {
                    self.banner_notice = Some((format!("HIT A REAL PROP! ({}/5 HP left)", self.p2_hp), 1.8));
                }
            } else {
                self.local_hp = (self.local_hp - 2).max(0);
                if self.local_hp == 0 {
                    self.local_alive = false;
                    *self.scores.entry(1).or_insert(0) += 100;
                    self.winner = Some(PropHuntTeam::Hunter);
                    self.phase = PropHuntPhase::RoundOver;
                    self.timer = 6.0;
                    self.banner_notice = Some(("HUNTERS WIN! All Props caught!".into(), 5.0));
                }
            }
            true
        } else if cfg.wrong_shot_penalty > 0 {
            let pen = i32::from(cfg.wrong_shot_penalty);
            if attacker_is_p1 {
                self.local_hp = (self.local_hp - pen).max(1);
            } else {
                self.p2_hp = (self.p2_hp - pen).max(1);
            }
            false
        } else {
            false
        }
    }

    pub fn tick(&mut self, dt: f32, cfg: &PropHuntConfig, split_active: bool, p1_pos: [f32; 3]) {
        if self.phase == PropHuntPhase::Waiting {
            self.start_round(cfg, split_active);
            return;
        }
        self.taunt_cooldown = (self.taunt_cooldown - dt).max(0.0);
        for t in &mut self.taunts {
            t.remaining -= dt;
        }
        self.taunts.retain(|t| t.remaining > 0.0);
        if let Some((_, rem)) = &mut self.banner_notice {
            *rem -= dt;
            if *rem <= 0.0 {
                self.banner_notice = None;
            }
        }
        self.timer = (self.timer - dt).max(0.0);
        match self.phase {
            PropHuntPhase::Hiding => {
                if self.timer <= 0.0 {
                    self.phase = PropHuntPhase::Hunting;
                    self.timer = f32::from(cfg.round_seconds.max(30));
                    self.banner_notice = Some(("HUNTERS RELEASED — HAPPY HUNTING!".into(), 3.0));
                }
            }
            PropHuntPhase::Hunting => {
                if cfg.taunt_interval_seconds > 0 && self.local_team == PropHuntTeam::Prop && self.local_alive {
                    self.auto_taunt_timer -= dt;
                    if self.auto_taunt_timer <= 0.0 {
                        self.auto_taunt_timer = f32::from(cfg.taunt_interval_seconds);
                        self.taunts.push(TauntPing {
                            pos: p1_pos,
                            label: "♪ Auto-Taunt Whistle!".into(),
                            remaining: 4.0,
                        });
                    }
                }
                if self.timer <= 0.0 {
                    self.phase = PropHuntPhase::RoundOver;
                    self.winner = Some(PropHuntTeam::Prop);
                    self.timer = 6.0;
                    *self.scores.entry(0).or_insert(0) += 100;
                    self.banner_notice = Some(("PROPS WIN! Survived until time ran out!".into(), 5.0));
                }
            }
            PropHuntPhase::RoundOver => {
                if self.timer <= 0.0 {
                    self.start_round(cfg, split_active);
                }
            }
            PropHuntPhase::Waiting => {}
        }
    }

    pub fn is_hunter_blindfolded(&self, is_p1: bool) -> bool {
        if self.phase != PropHuntPhase::Hiding {
            return false;
        }
        let team = if is_p1 { self.local_team } else { self.p2_team };
        team == PropHuntTeam::Hunter
    }

    pub fn draw_hud(&self, ui: &mut egui::Ui, rect: Rect, is_p1: bool) {
        let painter = ui.painter_at(rect);
        let team = if is_p1 { self.local_team } else { self.p2_team };
        let prop_id = if is_p1 { self.local_prop_id } else { self.p2_prop_id };
        let locked = if is_p1 { self.local_prop_locked } else { self.p2_prop_locked };
        let hp = if is_p1 { self.local_hp } else { self.p2_hp };

        if self.is_hunter_blindfolded(is_p1) {
            painter.rect_filled(rect, 0.0, Color32::from_rgba_unmultiplied(8, 10, 18, 244));
            painter.text(
                rect.center() - Vec2::new(0.0, 22.0),
                Align2::CENTER_CENTER,
                "HUNTER BLINDFOLDED",
                FontId::proportional(28.0),
                Color32::from_rgb(255, 190, 90),
            );
            painter.text(
                rect.center() + Vec2::new(0.0, 16.0),
                Align2::CENTER_CENTER,
                format!("Props are hiding... releasing in {:.0}s", self.timer.ceil()),
                FontId::proportional(16.0),
                Color32::from_rgb(215, 225, 240),
            );
        }

        let phase_text = match self.phase {
            PropHuntPhase::Waiting => "WAITING",
            PropHuntPhase::Hiding => "HIDE PHASE",
            PropHuntPhase::Hunting => "HUNT PHASE",
            PropHuntPhase::RoundOver => "ROUND OVER",
        };
        let team_color = match team {
            PropHuntTeam::Prop => Color32::from_rgb(80, 220, 145),
            PropHuntTeam::Hunter => Color32::from_rgb(255, 115, 95),
        };
        let team_label = match team {
            PropHuntTeam::Prop => "PROP",
            PropHuntTeam::Hunter => "HUNTER",
        };
        let mins = (self.timer as u32) / 60;
        let secs = (self.timer as u32) % 60;
        let bar_w = (rect.width() - 32.0).min(460.0);
        let bar = Rect::from_center_size(
            Pos2::new(rect.center().x, rect.top() + 26.0),
            Vec2::new(bar_w, 34.0),
        );
        painter.rect_filled(bar, CornerRadius::same(8), Color32::from_rgba_unmultiplied(12, 16, 26, 215));
        painter.rect_stroke(bar, CornerRadius::same(8), Stroke::new(1.5, team_color), egui::StrokeKind::Inside);
        painter.text(
            Pos2::new(bar.left() + 12.0, bar.center().y),
            Align2::LEFT_CENTER,
            format!("PROP HUNT  |  {team_label}  |  HP {hp}/5"),
            FontId::proportional(13.0),
            team_color,
        );
        painter.text(
            Pos2::new(bar.right() - 12.0, bar.center().y),
            Align2::RIGHT_CENTER,
            format!("{phase_text}  {mins:02}:{secs:02}"),
            FontId::proportional(13.0),
            Color32::WHITE,
        );

        let hint = match team {
            PropHuntTeam::Prop => {
                let pname = self.prop_by_id(prop_id).map(|p| p.name.as_str()).unwrap_or("Prop");
                let lock_str = if locked { "LOCKED" } else { "Free" };
                if is_p1 {
                    format!("Disguise: {pname} ({lock_str})   |   [E]/[ ] Morph   [R] Lock Rotation   [Q] Taunt   [F9] Lobby")
                } else {
                    format!("P2 Disguise: {pname} ({lock_str})   |   [H] Morph   [,] Lock   [.] Taunt")
                }
            }
            PropHuntTeam::Hunter => {
                if is_p1 {
                    "Find hidden Props!   |   [F] Spin / [Q] Paint / [E] Thinner to attack   |   Static World Active".to_owned()
                } else {
                    "P2 Hunter!   |   [O] Spin / [K] Paint / [L] Thinner to catch Props!".to_owned()
                }
            }
        };
        let hint_rect = Rect::from_center_size(
            Pos2::new(rect.center().x, rect.bottom() - 22.0),
            Vec2::new((rect.width() - 28.0).min(640.0), 26.0),
        );
        painter.rect_filled(hint_rect, CornerRadius::same(6), Color32::from_rgba_unmultiplied(10, 14, 22, 195));
        painter.text(hint_rect.center(), Align2::CENTER_CENTER, hint, FontId::proportional(12.0), Color32::from_rgb(225, 232, 245));

        if let Some((msg, _)) = &self.banner_notice {
            let b = Rect::from_center_size(
                Pos2::new(rect.center().x, rect.top() + 70.0),
                Vec2::new((rect.width() - 40.0).min(420.0), 30.0),
            );
            painter.rect_filled(b, CornerRadius::same(6), Color32::from_rgba_unmultiplied(24, 34, 54, 225));
            painter.text(b.center(), Align2::CENTER_CENTER, msg, FontId::proportional(13.5), Color32::from_rgb(255, 226, 120));
        }

        if let Some(t) = self.taunts.last() {
            let tb = Rect::from_center_size(
                Pos2::new(rect.center().x, rect.top() + 104.0),
                Vec2::new(260.0, 24.0),
            );
            painter.rect_filled(tb, CornerRadius::same(6), Color32::from_rgba_unmultiplied(36, 28, 12, 210));
            painter.text(tb.center(), Align2::CENTER_CENTER, &t.label, FontId::proportional(12.0), Color32::from_rgb(255, 215, 110));
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════════════
// Garry's Mod-Style Sandbox Mode (3D Spawnicons, Colliding/Breakable Props,
// Living Havok-Animated Physics NPCs, Existing Level Entity Manipulation)
// ═══════════════════════════════════════════════════════════════════════════════

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SandboxTool {
    #[default]
    Physgun,
    Brush,
    Remover,
    Duplicator,
    Resizer,
    NpcAiToggle,
}

impl SandboxTool {
    pub const ALL: &'static [SandboxTool] = &[
        SandboxTool::Physgun,
        SandboxTool::Brush,
        SandboxTool::Remover,
        SandboxTool::Duplicator,
        SandboxTool::Resizer,
        SandboxTool::NpcAiToggle,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Physgun => "Physgun (Grab/Move/Freeze)",
            Self::Brush => "Paint / Thinner Brush (∞)",
            Self::Remover => "Remover (Delete Prop/NPC)",
            Self::Duplicator => "Duplicator (Clone Prop/NPC)",
            Self::Resizer => "Resizer (LMB + / RMB -)",
            Self::NpcAiToggle => "NPC AI Toggle (Live/Statue)",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Physgun => "Physgun",
            Self::Brush => "Paint/Thinner",
            Self::Remover => "Remover",
            Self::Duplicator => "Duplicator",
            Self::Resizer => "Resizer",
            Self::NpcAiToggle => "NPC AI",
        }
    }

    pub fn key_hint(self) -> &'static str {
        match self {
            Self::Physgun => "1",
            Self::Brush => "2",
            Self::Remover => "3",
            Self::Duplicator => "4",
            Self::Resizer => "5",
            Self::NpcAiToggle => "6",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SandboxObjectKind {
    WorldProp(u32),
    GlobalProp(String),
    Character(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SandboxObject {
    pub id: u32,
    pub owner_id: u8,
    pub label: String,
    pub kind: SandboxObjectKind,
    pub pos: [f32; 3],
    pub yaw: f32,
    pub scale: f32,
    pub frozen: bool,
    #[serde(default)]
    pub vel: [f32; 3],
    #[serde(default)]
    pub grounded: bool,
    #[serde(default = "default_half_extents")]
    pub half_extents: [f32; 3],
    #[serde(default = "default_height")]
    pub height: f32,
    #[serde(default = "default_hp")]
    pub hp: i32,
    #[serde(default)]
    pub breakable: bool,
    #[serde(default)]
    pub explosive: bool,
    #[serde(default)]
    pub thinned: bool,
    #[serde(default = "default_true")]
    pub ai_enabled: bool,
    #[serde(default)]
    pub anim_time: f32,
    #[serde(default)]
    pub anim_speed: f32,
    #[serde(default)]
    pub wander_timer: f32,
    #[serde(default)]
    pub target_yaw: f32,
    #[serde(default)]
    pub idle_timer: f32,
    #[serde(default)]
    pub chatter_timer: f32,
}

fn default_half_extents() -> [f32; 3] {
    [0.42, 0.55, 0.42]
}
fn default_height() -> f32 {
    1.1
}
fn default_hp() -> i32 {
    3
}
fn default_true() -> bool {
    true
}

/// Flying debris chunk spawned when a breakable barrel/crate shatters!
#[derive(Clone)]
pub struct SandboxDebris {
    pub pos: [f32; 3],
    pub vel: [f32; 3],
    pub yaw: f32,
    pub spin: f32,
    pub scale: f32,
    pub remaining: f32,
    pub draw: GpuDrawCommand,
}

/// Non-destructive transform & visibility edits applied to EXISTING level NPCs & props!
#[derive(Clone, Debug, Default)]
pub struct SandboxWorldEdit {
    pub pos_offset: [f32; 3],
    pub yaw_offset: f32,
    pub scale_mul: f32,
    pub removed: bool,
    pub base_center: [f32; 3],
    pub label: String,
}

/// Pickable handle for an existing entity/prop already in the level.
#[derive(Clone, Debug)]
pub struct WorldEntityHandle {
    pub key: usize,
    pub center: [f32; 3],
    pub radius: f32,
    pub label: String,
    pub draw_indices: Vec<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SandboxGrabTarget {
    Spawned(u32),
    WorldEntity(usize),
}

#[derive(Clone, Debug)]
pub enum SandboxUndoEntry {
    Spawned(u32),
    WorldEdit { key: usize, previous: Option<SandboxWorldEdit> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SpawnMenuTab {
    #[default]
    Props,
    Characters,
    Utilities,
}

pub struct SandboxRuntime {
    pub menu_open: bool,
    pub menu_pinned: bool,
    pub active_tab: SpawnMenuTab,
    pub prop_size_filter: u8, // 0=All, 1=Small, 2=Medium, 3=Large, 4=Breakables
    pub char_category_idx: usize,
    pub char_source_filter: u8, // 0=Both, 1=EM1, 2=EM2
    pub search: String,
    pub tool: SandboxTool,
    pub noclip: bool,
    pub spawn_scale: f32,
    pub next_object_id: u32,
    pub objects: Vec<SandboxObject>,
    pub debris: Vec<SandboxDebris>,
    pub world_props: Vec<WorldPropTemplate>,
    pub props_level_hash: u32,
    pub grabbed: Option<SandboxGrabTarget>,
    pub grab_distance: f32,
    pub world_edits: HashMap<usize, SandboxWorldEdit>,
    /// Tracks which existing level entity keys have modified collision bodies so Undo/Clear restores them cleanly.
    pub synced_world_collisions: HashSet<usize>,
    pub undo_stack: Vec<SandboxUndoEntry>,
    pub notice: Option<(String, f32)>,
    /// Optional request set when user right-clicks a character icon -> "Play as This Character".
    pub pending_play_as_character: Option<String>,
    /// Cached 3D rendered spawnicon textures (`prop:<id>` or `char:<id>`).
    pub prop_icons: HashMap<u32, egui::TextureHandle>,
    pub global_prop_icons: HashMap<String, egui::TextureHandle>,
    pub char_icons: HashMap<String, egui::TextureHandle>,
    pub icon_failures: HashSet<String>,
}

impl Default for SandboxRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl SandboxRuntime {
    pub fn new() -> Self {
        Self {
            menu_open: false,
            menu_pinned: false,
            active_tab: SpawnMenuTab::Props,
            prop_size_filter: 0,
            char_category_idx: 0,
            char_source_filter: 0,
            search: String::new(),
            tool: SandboxTool::Physgun,
            noclip: false,
            spawn_scale: 1.0,
            next_object_id: 1,
            objects: Vec::new(),
            debris: Vec::new(),
            world_props: Vec::new(),
            props_level_hash: 0,
            grabbed: None,
            grab_distance: 4.5,
            world_edits: HashMap::new(),
            synced_world_collisions: HashSet::new(),
            undo_stack: Vec::new(),
            notice: None,
            pending_play_as_character: None,
            prop_icons: HashMap::new(),
            global_prop_icons: HashMap::new(),
            char_icons: HashMap::new(),
            icon_failures: HashSet::new(),
        }
    }

    pub fn ensure_world_props_from_entities(
        &mut self,
        level_hash: u32,
        handles: &[WorldEntityHandle],
        draws: &[GpuDrawCommand],
    ) {
        if self.props_level_hash == level_hash && !self.world_props.is_empty() {
            return;
        }
        let mut extracted = extract_world_props_from_entities(handles, draws);
        if extracted.len() < 8 {
            let fallback = extract_world_props(draws);
            for mut f in fallback {
                f.prop_id = (extracted.len() + 1) as u32;
                extracted.push(f);
            }
        }
        self.world_props = extracted;
        self.props_level_hash = level_hash;
        self.prop_icons.clear();
        self.world_edits.clear();
        self.grabbed = None;
        if self.spawn_scale <= 0.05 {
            self.spawn_scale = 1.0;
        }
        if self.next_object_id == 0 {
            self.next_object_id = 1;
        }
        if self.grab_distance < 1.5 {
            self.grab_distance = 4.5;
        }
    }

    pub fn ensure_world_props(&mut self, level_hash: u32, draws: &[GpuDrawCommand]) {
        if self.props_level_hash == level_hash && !self.world_props.is_empty() {
            return;
        }
        self.world_props = extract_world_props(draws);
        self.props_level_hash = level_hash;
        self.prop_icons.clear();
        self.world_edits.clear();
        self.grabbed = None;
        if self.spawn_scale <= 0.05 {
            self.spawn_scale = 1.0;
        }
        if self.next_object_id == 0 {
            self.next_object_id = 1;
        }
        if self.grab_distance < 1.5 {
            self.grab_distance = 4.5;
        }
    }

    pub fn spawn_global_prop(
        &mut self,
        owner_id: u8,
        global_prop_id: String,
        pos: [f32; 3],
        yaw: f32,
        cfg: &SandboxConfig,
        char_cache: &mut CustomCharacterModelCache,
    ) -> Option<u32> {
        if self.objects.len() >= usize::from(cfg.max_spawned_props) {
            self.notice = Some((format!("Prop limit reached ({})", cfg.max_spawned_props), 2.5));
            return None;
        }
        let tpl = char_cache.get_or_load_global_prop(&global_prop_id)?;
        let id = self.next_object_id.max(1);
        self.next_object_id = id + 1;
        let scale = self.spawn_scale.clamp(0.25, 3.5);
        let label = tpl.name.clone();
        self.objects.push(SandboxObject {
            id,
            owner_id,
            label: label.clone(),
            kind: SandboxObjectKind::GlobalProp(global_prop_id),
            pos,
            yaw,
            scale,
            frozen: cfg.spawn_frozen,
            vel: [0.0; 3],
            grounded: false,
            half_extents: tpl.half_extents,
            height: tpl.height,
            hp: if tpl.explosive { 1 } else if tpl.breakable { 2 } else { 5 },
            breakable: tpl.breakable,
            explosive: tpl.explosive,
            thinned: false,
            ai_enabled: false,
            anim_time: 0.0,
            anim_speed: 0.0,
            wander_timer: 0.0,
            target_yaw: yaw,
            idle_timer: 0.0,
            chatter_timer: 0.0,
        });
        self.undo_stack.push(SandboxUndoEntry::Spawned(id));
        let tag = if tpl.explosive { " [EXPLOSIVE]" } else if tpl.breakable { " [BREAKABLE]" } else { "" };
        self.notice = Some((format!("Spawned {label}{tag} (#{id})"), 2.0));
        Some(id)
    }

    pub fn spawn_prop(
        &mut self,
        owner_id: u8,
        prop_id: u32,
        pos: [f32; 3],
        yaw: f32,
        cfg: &SandboxConfig,
    ) -> Option<u32> {
        if self.objects.len() >= usize::from(cfg.max_spawned_props) {
            self.notice = Some((format!("Prop limit reached ({}) — undo or clear props!", cfg.max_spawned_props), 2.5));
            return None;
        }
        let tpl = self.world_props.iter().find(|p| p.prop_id == prop_id);
        let label = tpl.map(|p| p.name.clone()).unwrap_or_else(|| format!("Prop #{prop_id}"));
        let half_extents = tpl.map(|p| p.half_extents).unwrap_or([0.45, 0.45, 0.45]);
        let height = tpl.map(|p| p.height).unwrap_or(0.9);
        let breakable = tpl.is_some_and(|p| p.breakable);
        let explosive = tpl.is_some_and(|p| p.explosive);
        let id = self.next_object_id.max(1);
        self.next_object_id = id + 1;
        let scale = self.spawn_scale.clamp(0.25, 3.5);
        self.objects.push(SandboxObject {
            id,
            owner_id,
            label: label.clone(),
            kind: SandboxObjectKind::WorldProp(prop_id),
            pos,
            yaw,
            scale,
            frozen: cfg.spawn_frozen,
            vel: [0.0; 3],
            grounded: false,
            half_extents,
            height,
            hp: if explosive { 1 } else if breakable { 2 } else { 5 },
            breakable,
            explosive,
            thinned: false,
            ai_enabled: false,
            anim_time: 0.0,
            anim_speed: 0.0,
            wander_timer: 0.0,
            target_yaw: yaw,
            idle_timer: 0.0,
            chatter_timer: 0.0,
        });
        self.undo_stack.push(SandboxUndoEntry::Spawned(id));
        let tag = if explosive { " [EXPLOSIVE]" } else if breakable { " [BREAKABLE]" } else { "" };
        self.notice = Some((format!("Spawned {label}{tag} (#{id})"), 2.0));
        Some(id)
    }

    pub fn spawn_character(
        &mut self,
        owner_id: u8,
        character_id: String,
        display_name: String,
        pos: [f32; 3],
        yaw: f32,
        cfg: &SandboxConfig,
        char_cache: &mut CustomCharacterModelCache,
    ) -> Option<u32> {
        if self.objects.len() >= usize::from(cfg.max_spawned_props) {
            self.notice = Some((format!("Spawn limit reached ({})", cfg.max_spawned_props), 2.5));
            return None;
        }
        char_cache.play_character_cue(&character_id, CharacterAudioCue::Spawn);
        let id = self.next_object_id.max(1);
        self.next_object_id = id + 1;
        let scale = self.spawn_scale.clamp(0.25, 3.5);
        self.objects.push(SandboxObject {
            id,
            owner_id,
            label: display_name.clone(),
            kind: SandboxObjectKind::Character(character_id),
            pos,
            yaw,
            scale,
            frozen: cfg.spawn_frozen,
            vel: [0.0; 3],
            grounded: false,
            half_extents: [0.36, 0.55, 0.36],
            height: 1.1,
            hp: 10,
            breakable: false,
            explosive: false,
            thinned: false,
            ai_enabled: cfg.npc_ai_active,
            anim_time: (id as f32) * 0.73,
            anim_speed: 0.0,
            wander_timer: 1.5 + ((id % 5) as f32) * 0.6,
            target_yaw: yaw,
            idle_timer: 1.2,
            chatter_timer: 4.0 + ((id % 4) as f32) * 2.0,
        });
        self.undo_stack.push(SandboxUndoEntry::Spawned(id));
        self.notice = Some((format!("Spawned NPC {display_name} (#{id})"), 2.0));
        Some(id)
    }

    pub fn undo_last(&mut self) -> bool {
        if let Some(entry) = self.undo_stack.pop() {
            match entry {
                SandboxUndoEntry::Spawned(id) => {
                    if self.grabbed == Some(SandboxGrabTarget::Spawned(id)) {
                        self.grabbed = None;
                    }
                    if let Some(pos) = self.objects.iter().position(|o| o.id == id) {
                        let removed = self.objects.remove(pos);
                        self.notice = Some((format!("Undid {}", removed.label), 1.8));
                        return true;
                    }
                }
                SandboxUndoEntry::WorldEdit { key, previous } => {
                    if self.grabbed == Some(SandboxGrabTarget::WorldEntity(key)) {
                        self.grabbed = None;
                    }
                    match previous {
                        Some(prev) => {
                            self.world_edits.insert(key, prev);
                        }
                        None => {
                            self.world_edits.remove(&key);
                        }
                    }
                    self.notice = Some(("Undid level object edit".into(), 1.8));
                    return true;
                }
            }
        }
        if let Some(removed) = self.objects.pop() {
            if self.grabbed == Some(SandboxGrabTarget::Spawned(removed.id)) {
                self.grabbed = None;
            }
            self.notice = Some((format!("Undid {}", removed.label), 1.8));
            true
        } else {
            false
        }
    }

    pub fn clear_all(&mut self) {
        self.objects.clear();
        self.debris.clear();
        self.world_edits.clear();
        self.undo_stack.clear();
        self.grabbed = None;
        self.notice = Some(("Cleaned up all Sandbox objects & restored level props.".into(), 2.2));
    }

    /// Raycast onto world collision so newly spawned props & NPCs land cleanly where you're aiming!
    pub fn aim_spawn_position(
        collision: &Collision,
        eye: [f32; 3],
        fwd: [f32; 3],
        fallback_pos: [f32; 3],
        max_dist: f32,
    ) -> [f32; 3] {
        let delta = [fwd[0] * max_dist, fwd[1] * max_dist, fwd[2] * max_dist];
        if let Ok(hits) = collision.with_player_queries(|| collision.sphere_hits(eye, delta, 0.14)) {
            if let Some(best) = hits
                .iter()
                .filter(|h| h.fraction.is_finite() && h.fraction >= 0.04)
                .min_by(|a, b| a.fraction.total_cmp(&b.fraction))
            {
                let dist = (best.fraction * max_dist - 0.35).max(1.2);
                let mut pt = [
                    eye[0] + fwd[0] * dist,
                    eye[1] + fwd[1] * dist + 0.15,
                    eye[2] + fwd[2] * dist,
                ];
                // Snap cleanly onto floor below hit point
                if let Ok(fhits) = collision.with_player_queries(|| collision.sphere_hits(pt, [0.0, -3.0, 0.0], 0.12)) {
                    if let Some(fh) = fhits.iter().filter(|h| h.fraction.is_finite() && h.fraction >= 0.0).min_by(|a, b| a.fraction.total_cmp(&b.fraction)) {
                        pt[1] = pt[1] - fh.fraction * 3.0 + 0.05;
                    }
                }
                return pt;
            }
        }
        fallback_pos
    }

    /// Find closest spawned object OR existing level NPC/prop along look ray `(eye, forward)`.
    pub fn pick_target(
        &self,
        eye: [f32; 3],
        forward: [f32; 3],
        max_dist: f32,
        world_handles: &[WorldEntityHandle],
    ) -> Option<(SandboxGrabTarget, f32)> {
        let mut best: Option<(f32, SandboxGrabTarget)> = None;
        for obj in &self.objects {
            let center = [obj.pos[0], obj.pos[1] + obj.height * obj.scale * 0.5, obj.pos[2]];
            let vx = center[0] - eye[0];
            let vy = center[1] - eye[1];
            let vz = center[2] - eye[2];
            let along = vx * forward[0] + vy * forward[1] + vz * forward[2];
            if along < 0.4 || along > max_dist {
                continue;
            }
            let px = vx - forward[0] * along;
            let py = vy - forward[1] * along;
            let pz = vz - forward[2] * along;
            let perp_sq = px * px + py * py + pz * pz;
            let hit_r = (obj.half_extents[0].max(obj.half_extents[2]).max(0.5) * obj.scale * 1.45).clamp(0.55, 2.8);
            if perp_sq <= hit_r * hit_r && best.is_none_or(|(d, _)| along < d) {
                best = Some((along, SandboxGrabTarget::Spawned(obj.id)));
            }
        }
        for wh in world_handles {
            if self.world_edits.get(&wh.key).is_some_and(|e| e.removed) {
                continue;
            }
            let off = self
                .world_edits
                .get(&wh.key)
                .map(|e| e.pos_offset)
                .unwrap_or([0.0; 3]);
            let center = [wh.center[0] + off[0], wh.center[1] + off[1], wh.center[2] + off[2]];
            let vx = center[0] - eye[0];
            let vy = center[1] - eye[1];
            let vz = center[2] - eye[2];
            let along = vx * forward[0] + vy * forward[1] + vz * forward[2];
            if along < 0.4 || along > max_dist {
                continue;
            }
            let px = vx - forward[0] * along;
            let py = vy - forward[1] * along;
            let pz = vz - forward[2] * along;
            let perp_sq = px * px + py * py + pz * pz;
            let hit_r = wh.radius.clamp(0.55, 2.4);
            if perp_sq <= hit_r * hit_r && best.is_none_or(|(d, _)| along < d) {
                best = Some((along, SandboxGrabTarget::WorldEntity(wh.key)));
            }
        }
        best.map(|(dist, target)| (target, dist))
    }

    pub fn pick_object(&self, eye: [f32; 3], forward: [f32; 3], max_dist: f32) -> Option<u32> {
        match self.pick_target(eye, forward, max_dist, &[]) {
            Some((SandboxGrabTarget::Spawned(id), _)) => Some(id),
            _ => None,
        }
    }

    /// Correctly oriented Noclip flight movement (matches actual camera look direction — NOT inverted!).
    /// `fwd` is the unit camera look direction (from eye toward target).
    pub fn step_noclip_from_forward(
        pos: &mut [f32; 3],
        vel: &mut [f32; 3],
        fwd: [f32; 3],
        move_xy: [f32; 2],
        up_down: f32,
        sprint: bool,
        dt: f32,
    ) {
        let flen = (fwd[0] * fwd[0] + fwd[1] * fwd[1] + fwd[2] * fwd[2]).sqrt().max(1e-4);
        let f = [fwd[0] / flen, fwd[1] / flen, fwd[2] / flen];
        // Right = normalize(cross(f, [0, 1, 0])) = normalize([-f.z, 0, f.x])
        let rx = -f[2];
        let rz = f[0];
        let rlen = (rx * rx + rz * rz).sqrt().max(1e-4);
        let right = [rx / rlen, 0.0, rz / rlen];

        let speed = if sprint { 24.0 } else { 11.0 };
        let dx = (f[0] * move_xy[1] + right[0] * move_xy[0]) * speed;
        let dy = (f[1] * move_xy[1] + up_down) * speed;
        let dz = (f[2] * move_xy[1] + right[2] * move_xy[0]) * speed;
        pos[0] += dx * dt;
        pos[1] += dy * dt;
        pos[2] += dz * dt;
        *vel = [dx, dy, dz];
    }

    /// Convenience wrapper using orbit camera `(camera_yaw, camera_pitch)` where camera eye sits at
    /// `target + [cos(yaw)*cos(pitch), sin(pitch), sin(yaw)*cos(pitch)] * dist`, so look forward is
    /// `[-cos(yaw)*cos(pitch), -sin(pitch), -sin(yaw)*cos(pitch)]`.
    pub fn step_noclip(
        pos: &mut [f32; 3],
        vel: &mut [f32; 3],
        camera_yaw: f32,
        camera_pitch: f32,
        move_xy: [f32; 2],
        up_down: f32,
        sprint: bool,
        dt: f32,
    ) {
        let (sy, cy) = camera_yaw.sin_cos();
        let (sp, cp) = camera_pitch.sin_cos();
        let fwd = [-cy * cp, -sp, -sy * cp];
        Self::step_noclip_from_forward(pos, vel, fwd, move_xy, up_down, sprint, dt);
    }

    /// Update grabbed Physgun object (either a spawned prop/NPC OR an existing level NPC/prop!).
    pub fn update_physgun(
        &mut self,
        eye: [f32; 3],
        forward: [f32; 3],
        rotate_delta: f32,
        dist_delta: f32,
        dt: f32,
        world_handles: &[WorldEntityHandle],
    ) {
        self.grab_distance = (self.grab_distance + dist_delta).clamp(1.5, 26.0);
        let target_pt = [
            eye[0] + forward[0] * self.grab_distance,
            (eye[1] + forward[1] * self.grab_distance - 0.35).max(-500.0),
            eye[2] + forward[2] * self.grab_distance,
        ];
        match self.grabbed {
            Some(SandboxGrabTarget::Spawned(id)) => {
                if let Some(obj) = self.objects.iter_mut().find(|o| o.id == id) {
                    let inv_dt = if dt > 1e-4 { 1.0 / dt } else { 30.0 };
                    let old = obj.pos;
                    obj.pos = target_pt;
                    // Track throw velocity so releasing a flung prop gives authentic physics momentum!
                    obj.vel = [
                        ((obj.pos[0] - old[0]) * inv_dt).clamp(-22.0, 22.0),
                        ((obj.pos[1] - old[1]) * inv_dt).clamp(-22.0, 22.0),
                        ((obj.pos[2] - old[2]) * inv_dt).clamp(-22.0, 22.0),
                    ];
                    obj.grounded = false;
                    obj.yaw += rotate_delta;
                } else {
                    self.grabbed = None;
                }
            }
            Some(SandboxGrabTarget::WorldEntity(key)) => {
                if let Some(wh) = world_handles.iter().find(|h| h.key == key) {
                    let edit = self.world_edits.entry(key).or_insert_with(|| SandboxWorldEdit {
                        scale_mul: 1.0,
                        base_center: wh.center,
                        label: wh.label.clone(),
                        ..Default::default()
                    });
                    edit.pos_offset = [
                        target_pt[0] - edit.base_center[0],
                        target_pt[1] - edit.base_center[1],
                        target_pt[2] - edit.base_center[2],
                    ];
                    edit.yaw_offset += rotate_delta;
                } else {
                    self.grabbed = None;
                }
            }
            None => {}
        }
    }

    /// Freeze/unfreeze currently grabbed object (RMB with Physgun, classic GMod!).
    pub fn toggle_freeze_grabbed(&mut self) {
        if let Some(SandboxGrabTarget::Spawned(id)) = self.grabbed {
            if let Some(obj) = self.objects.iter_mut().find(|o| o.id == id) {
                obj.frozen = !obj.frozen;
                obj.vel = [0.0; 3];
                let st = if obj.frozen { "FROZEN" } else { "UNFROZEN" };
                self.notice = Some((format!("{} {st}", obj.label), 1.5));
                if obj.frozen {
                    self.grabbed = None;
                }
            }
        } else if self.grabbed.is_some() {
            self.grabbed = None;
            self.notice = Some(("Level object locked in place!".into(), 1.5));
        }
    }

    /// Apply Remover / Duplicator / Resizer / NPC AI Toggle to either a spawned object OR an existing level entity!
    pub fn apply_tool_on_target(
        &mut self,
        target: SandboxGrabTarget,
        secondary: bool,
        world_handles: &[WorldEntityHandle],
        draws: &[GpuDrawCommand],
        owner_id: u8,
        cfg: &SandboxConfig,
    ) {
        match (self.tool, target) {
            (SandboxTool::Remover, SandboxGrabTarget::Spawned(id)) => {
                if let Some(idx) = self.objects.iter().position(|o| o.id == id) {
                    let lbl = self.objects.remove(idx).label;
                    self.notice = Some((format!("Removed {lbl}"), 1.5));
                }
            }
            (SandboxTool::Remover, SandboxGrabTarget::WorldEntity(key)) => {
                let prev = self.world_edits.get(&key).cloned();
                let wh = world_handles.iter().find(|h| h.key == key);
                let lbl = wh.map(|h| h.label.clone()).unwrap_or_else(|| format!("Level Object #{key}"));
                let base_center = wh.map(|h| h.center).unwrap_or([0.0; 3]);
                let entry = self.world_edits.entry(key).or_insert_with(|| SandboxWorldEdit {
                    scale_mul: 1.0,
                    base_center,
                    label: lbl.clone(),
                    ..Default::default()
                });
                entry.removed = true;
                self.undo_stack.push(SandboxUndoEntry::WorldEdit { key, previous: prev });
                self.notice = Some((format!("Removed level object: {lbl} (Z to Undo)"), 1.8));
            }
            (SandboxTool::Duplicator, SandboxGrabTarget::Spawned(id)) => {
                if let Some(orig) = self.objects.iter().find(|o| o.id == id).cloned() {
                    if self.objects.len() < usize::from(cfg.max_spawned_props) {
                        let mut dup = orig;
                        dup.id = self.next_object_id.max(1);
                        self.next_object_id = dup.id + 1;
                        dup.pos[0] += 1.0;
                        dup.pos[1] += 0.2;
                        dup.vel = [0.0; 3];
                        let lbl = dup.label.clone();
                        let did = dup.id;
                        self.objects.push(dup);
                        self.undo_stack.push(SandboxUndoEntry::Spawned(did));
                        self.notice = Some((format!("Duplicated {lbl} (#{did})"), 1.6));
                    }
                }
            }
            (SandboxTool::Duplicator, SandboxGrabTarget::WorldEntity(key)) => {
                // Clone an existing level prop/NPC into a real spawnable template + object!
                if let Some(wh) = world_handles.iter().find(|h| h.key == key) {
                    let off = self.world_edits.get(&key).map(|e| e.pos_offset).unwrap_or([0.0; 3]);
                    let mut cloned_draws = Vec::new();
                    let cx = wh.center[0] + off[0];
                    let cz = wh.center[2] + off[2];
                    let base_y = (wh.center[1] + off[1] - wh.radius * 0.7).max(-500.0);
                    for &di in &wh.draw_indices {
                        if let Some(d) = draws.get(di) {
                            let m = &d.trans_mat;
                            let mut verts = Vec::with_capacity(d.v_data.len());
                            for v in d.v_data.chunks_exact(12) {
                                let wx = v[0] * m[0] + v[1] * m[4] + v[2] * m[8] + m[12] - cx;
                                let wy = v[0] * m[1] + v[1] * m[5] + v[2] * m[9] + m[13] - base_y;
                                let wz = v[0] * m[2] + v[1] * m[6] + v[2] * m[10] + m[14] - cz;
                                verts.extend_from_slice(&[wx, wy, wz, v[3], v[4], v[5], v[6], v[7], v[8], v[9], v[10], v[11]]);
                            }
                            let mut cd = d.clone();
                            cd.v_data = Arc::new(verts);
                            cd.trans_mat = [1.,0.,0.,0., 0.,1.,0.,0., 0.,0.,1.,0., 0.,0.,0.,1.];
                            cd.projected_shadow = false;
                            cd.force_scene_visible = true;
                            cloned_draws.push(cd);
                        }
                    }
                    if !cloned_draws.is_empty() {
                        let new_pid = self.world_props.iter().map(|p| p.prop_id).max().unwrap_or(0) + 1;
                        let low = wh.label.to_ascii_lowercase();
                        let breakable = low.contains("barrel") || low.contains("crate") || low.contains("box") || low.contains("pot");
                        let r = wh.radius.clamp(0.3, 1.8);
                        self.world_props.push(WorldPropTemplate {
                            prop_id: new_pid,
                            name: wh.label.clone(),
                            draws: cloned_draws,
                            half_extents: [r * 0.65, r * 0.75, r * 0.65],
                            height: r * 1.5,
                            max_dim: r * 1.5,
                            breakable,
                            explosive: low.contains("tnt") || low.contains("bomb"),
                        });
                        let spawn_pos = [cx + 1.1, base_y + 0.2, cz];
                        self.spawn_prop(owner_id, new_pid, spawn_pos, 0.0, cfg);
                    }
                }
            }
            (SandboxTool::Resizer, SandboxGrabTarget::Spawned(id)) => {
                if let Some(obj) = self.objects.iter_mut().find(|o| o.id == id) {
                    let mul = if secondary { 0.8 } else { 1.25 };
                    obj.scale = (obj.scale * mul).clamp(0.25, 4.0);
                    self.notice = Some((format!("{} scale: {:.2}x", obj.label, obj.scale), 1.4));
                }
            }
            (SandboxTool::Resizer, SandboxGrabTarget::WorldEntity(key)) => {
                let prev = self.world_edits.get(&key).cloned();
                let wh = world_handles.iter().find(|h| h.key == key);
                let base_center = wh.map(|h| h.center).unwrap_or([0.0; 3]);
                let lbl = wh.map(|h| h.label.clone()).unwrap_or_else(|| format!("Level Object #{key}"));
                let edit = self.world_edits.entry(key).or_insert_with(|| SandboxWorldEdit {
                    scale_mul: 1.0,
                    base_center,
                    label: lbl.clone(),
                    ..Default::default()
                });
                let mul = if secondary { 0.8 } else { 1.25 };
                edit.scale_mul = (edit.scale_mul * mul).clamp(0.25, 4.0);
                let sc = edit.scale_mul;
                self.undo_stack.push(SandboxUndoEntry::WorldEdit { key, previous: prev });
                self.notice = Some((format!("{lbl} scale: {sc:.2}x"), 1.4));
            }
            (SandboxTool::NpcAiToggle, SandboxGrabTarget::Spawned(id)) => {
                if let Some(obj) = self.objects.iter_mut().find(|o| o.id == id) {
                    obj.ai_enabled = !obj.ai_enabled;
                    let st = if obj.ai_enabled { "ALIVE (Wandering)" } else { "STATUE (Idle)" };
                    self.notice = Some((format!("{} AI: {st}", obj.label), 1.6));
                }
            }
            _ => {}
        }
    }

    /// Apply Spin Attack / impact damage to nearby breakable barrels/crates/pots (and detonate explosives!).
    pub fn apply_attack_at(&mut self, center: [f32; 3], radius: f32, damage: i32) {
        let mut to_shatter: Vec<u32> = Vec::new();
        let mut explosions: Vec<[f32; 3]> = Vec::new();
        let r_sq = radius * radius;

        for obj in &mut self.objects {
            let dx = obj.pos[0] - center[0];
            let dy = (obj.pos[1] + obj.height * obj.scale * 0.5) - center[1];
            let dz = obj.pos[2] - center[2];
            let dist_sq = dx * dx + dy * dy + dz * dz;
            if dist_sq > r_sq {
                continue;
            }
            let dist = dist_sq.sqrt().max(0.2);
            if !obj.frozen {
                // Knock unfrozen props & NPCs away cleanly!
                obj.vel[0] += (dx / dist) * 7.5;
                obj.vel[1] = (obj.vel[1] + 5.0).min(9.0);
                obj.vel[2] += (dz / dist) * 7.5;
                obj.grounded = false;
            }
            if obj.breakable {
                obj.hp -= damage;
                if obj.hp <= 0 {
                    to_shatter.push(obj.id);
                    if obj.explosive {
                        explosions.push(obj.pos);
                    }
                }
            }
        }

        for id in to_shatter {
            self.shatter_object(id);
        }
        // Detonate explosive barrels/TNT -> fling everything within 7m!
        for exp in explosions {
            self.notice = Some(("BOOM! Explosive barrel detonated!".into(), 2.2));
            for obj in &mut self.objects {
                if obj.frozen {
                    continue;
                }
                let dx = obj.pos[0] - exp[0];
                let dy = obj.pos[1] - exp[1] + 0.6;
                let dz = obj.pos[2] - exp[2];
                let d = (dx * dx + dy * dy + dz * dz).sqrt().max(0.4);
                if d < 7.0 {
                    let force = (1.0 - d / 7.0) * 16.0;
                    obj.vel[0] += (dx / d) * force;
                    obj.vel[1] += force * 0.75 + 4.0;
                    obj.vel[2] += (dz / d) * force;
                    obj.grounded = false;
                }
            }
        }
    }

    /// Paint (ink=0) restores thinned props solid; Thinner (ink=1) thins props transparent/pass-through!
    pub fn apply_brush_at(&mut self, eye: [f32; 3], forward: [f32; 3], is_thinner: bool) {
        if let Some((SandboxGrabTarget::Spawned(id), _)) = self.pick_target(eye, forward, 10.0, &[]) {
            if let Some(obj) = self.objects.iter_mut().find(|o| o.id == id) {
                if matches!(obj.kind, SandboxObjectKind::WorldProp(_)) {
                    obj.thinned = is_thinner;
                }
            }
        }
    }

    fn shatter_object(&mut self, id: u32) {
        let Some(pos_idx) = self.objects.iter().position(|o| o.id == id) else {
            return;
        };
        let obj = self.objects.remove(pos_idx);
        if self.grabbed == Some(SandboxGrabTarget::Spawned(id)) {
            self.grabbed = None;
        }
        if let SandboxObjectKind::WorldProp(pid) = obj.kind {
            if let Some(tpl) = self.world_props.iter().find(|p| p.prop_id == pid) {
                if let Some(base_draw) = tpl.draws.first() {
                    for k in 0..6 {
                        let angle = (k as f32) * (std::f32::consts::TAU / 6.0) + obj.yaw;
                        let (sa, ca) = angle.sin_cos();
                        self.debris.push(SandboxDebris {
                            pos: [obj.pos[0] + ca * 0.25, obj.pos[1] + 0.35 + (k % 2) as f32 * 0.25, obj.pos[2] + sa * 0.25],
                            vel: [ca * (3.2 + (k % 3) as f32), 4.5 + (k % 3) as f32 * 1.4, sa * (3.2 + (k % 3) as f32)],
                            yaw: angle,
                            spin: 5.5 + (k as f32) * 1.2,
                            scale: (obj.scale * 0.32).clamp(0.14, 0.55),
                            remaining: 2.2,
                            draw: base_draw.clone(),
                        });
                    }
                }
            }
        }
        self.notice = Some((format!("Smashed {}!", obj.label), 1.6));
    }

    /// Real 30Hz physics + NPC wandering AI + gravity + collision + debris + breakable impact checks!
    pub fn step_physics(
        &mut self,
        collision: &Collision,
        dt: f32,
        char_cache: &mut CustomCharacterModelCache,
    ) {
        let grabbed_spawned = match self.grabbed {
            Some(SandboxGrabTarget::Spawned(id)) => Some(id),
            _ => None,
        };
        let mut to_shatter = Vec::new();
        let mut cues_to_play: Vec<(String, CharacterAudioCue)> = Vec::new();

        // Snapshot prop footprints for prop-on-prop stacking
        let prop_tops: Vec<(u32, [f32; 3], [f32; 3], f32)> = self
            .objects
            .iter()
            .filter(|o| !o.thinned)
            .map(|o| (o.id, o.pos, [o.half_extents[0] * o.scale, o.half_extents[1] * o.scale, o.half_extents[2] * o.scale], o.height * o.scale))
            .collect();

        for obj in &mut self.objects {
            obj.anim_time += dt;
            if Some(obj.id) == grabbed_spawned {
                obj.anim_speed = 0.0;
                continue;
            }

            let is_char = matches!(obj.kind, SandboxObjectKind::Character(_));
            if obj.frozen {
                obj.vel = [0.0; 3];
                obj.anim_speed = 0.0;
                continue;
            }

            // Autonomous living NPC AI (walks, pauses, looks around, avoids walls, talks!)
            if is_char && obj.ai_enabled && obj.grounded {
                if obj.idle_timer > 0.0 {
                    obj.idle_timer -= dt;
                    obj.vel[0] *= 0.82;
                    obj.vel[2] *= 0.82;
                } else {
                    obj.wander_timer -= dt;
                    if obj.wander_timer <= 0.0 {
                        // Deterministic pseudo-random turn & pause so NPCs feel alive
                        let hash = ((obj.id.wrapping_mul(2654435761)) ^ ((obj.anim_time * 17.0) as u32)) as f32;
                        obj.target_yaw += ((hash % 100.0) / 100.0 - 0.5) * 3.4;
                        obj.wander_timer = 2.0 + (hash % 3.5);
                        if (hash as u32) % 3 == 0 {
                            obj.idle_timer = 1.4 + (hash % 2.2);
                        }
                    }
                    let mut dyaw = obj.target_yaw - obj.yaw;
                    while dyaw > std::f32::consts::PI { dyaw -= std::f32::consts::TAU; }
                    while dyaw < -std::f32::consts::PI { dyaw += std::f32::consts::TAU; }
                    obj.yaw += dyaw.clamp(-3.5 * dt, 3.5 * dt);
                    let (sy, cy) = obj.yaw.sin_cos();
                    let walk_speed = 1.85;
                    obj.vel[0] = sy * walk_speed;
                    obj.vel[2] = cy * walk_speed;
                }
                obj.chatter_timer -= dt;
                if obj.chatter_timer <= 0.0 {
                    obj.chatter_timer = 9.0 + ((obj.id % 7) as f32) * 2.5;
                    if let SandboxObjectKind::Character(ref cid) = obj.kind {
                        cues_to_play.push((cid.clone(), CharacterAudioCue::Emote));
                    }
                }
            }

            // Gravity
            obj.vel[1] = (obj.vel[1] - 24.0 * dt).max(-28.0);
            if obj.grounded && !is_char {
                obj.vel[0] *= 0.86;
                obj.vel[2] *= 0.86;
            }

            // Horizontal sweep against world walls
            let r = (obj.half_extents[0].max(obj.half_extents[2]) * obj.scale).clamp(0.24, 0.85);
            let h_mid = (obj.height * obj.scale * 0.45).clamp(0.35, 1.0);
            let dx = obj.vel[0] * dt;
            let dz = obj.vel[2] * dt;
            if dx * dx + dz * dz > 1e-6 {
                let start = [obj.pos[0], obj.pos[1] + h_mid, obj.pos[2]];
                let hit_wall = collision
                    .with_player_queries(|| collision.sphere_hits(start, [dx, 0.0, dz], r))
                    .ok()
                    .and_then(|hits| hits.iter().map(|h| h.fraction).filter(|f| f.is_finite() && *f >= 0.0).min_by(|a, b| a.total_cmp(b)));
                if let Some(hit_frac) = hit_wall {
                    let frac = (hit_frac - 0.05).max(0.0);
                    obj.pos[0] += dx * frac;
                    obj.pos[2] += dz * frac;
                    let impact_speed = (obj.vel[0] * obj.vel[0] + obj.vel[2] * obj.vel[2]).sqrt();
                    if obj.breakable && impact_speed > 9.5 {
                        to_shatter.push(obj.id);
                    }
                    if is_char {
                        // Bounce NPC heading smoothly away from wall
                        obj.target_yaw = obj.yaw + 2.1;
                        obj.vel[0] = 0.0;
                        obj.vel[2] = 0.0;
                    } else {
                        obj.vel[0] *= -0.3;
                        obj.vel[2] *= -0.3;
                    }
                } else {
                    obj.pos[0] += dx;
                    obj.pos[2] += dz;
                }
            }

            // Vertical sweep against world floors + other stacked Sandbox props
            let dy = obj.vel[1] * dt;
            let foot_start = [obj.pos[0], obj.pos[1] + 0.35, obj.pos[2]];
            let down_probe = if dy < 0.0 { dy - 0.42 } else { -0.38 };
            let mut landed_y: Option<f32> = None;

            if obj.vel[1] <= 0.1 {
                if let Ok(hits) = collision.with_player_queries(|| collision.sphere_hits(foot_start, [0.0, down_probe, 0.0], (r * 0.7).clamp(0.15, 0.45))) {
                    if let Some(best) = hits.iter().filter(|h| h.fraction.is_finite() && h.fraction >= 0.0).min_by(|a, b| a.fraction.total_cmp(&b.fraction)) {
                        let floor_y = foot_start[1] + down_probe * best.fraction - (r * 0.7).clamp(0.15, 0.45);
                        if floor_y <= obj.pos[1] + 0.45 {
                            landed_y = Some(floor_y);
                        }
                    }
                }
                // Check stacking on top of other solid Sandbox objects!
                for &(other_id, opos, oext, oh) in &prop_tops {
                    if other_id == obj.id {
                        continue;
                    }
                    if (obj.pos[0] - opos[0]).abs() < oext[0] + r * 0.6
                        && (obj.pos[2] - opos[2]).abs() < oext[2] + r * 0.6
                    {
                        let top_y = opos[1] + oh;
                        if obj.pos[1] >= top_y - 0.25 && obj.pos[1] + dy <= top_y + 0.06 {
                            landed_y = Some(landed_y.map_or(top_y, |cur| cur.max(top_y)));
                        }
                    }
                }
            }

            if let Some(floor_y) = landed_y {
                if obj.breakable && obj.vel[1] < -11.5 {
                    to_shatter.push(obj.id);
                }
                obj.pos[1] = floor_y;
                obj.vel[1] = 0.0;
                obj.grounded = true;
            } else {
                obj.pos[1] += dy;
                obj.grounded = false;
            }

            obj.anim_speed = (obj.vel[0] * obj.vel[0] + obj.vel[2] * obj.vel[2]).sqrt();
        }

        for id in to_shatter {
            self.shatter_object(id);
        }
        for (cid, cue) in cues_to_play {
            char_cache.play_character_cue(&cid, cue);
        }

        // Step flying shattered debris
        for d in &mut self.debris {
            d.remaining -= dt;
            d.vel[1] -= 22.0 * dt;
            d.pos[0] += d.vel[0] * dt;
            d.pos[1] += d.vel[1] * dt;
            d.pos[2] += d.vel[2] * dt;
            d.yaw += d.spin * dt;
        }
        self.debris.retain(|d| d.remaining > 0.0);
    }

    /// Solid Player-vs-Sandbox-Object collision: stand on top of spawned crates/barrels AND collide with sides!
    pub fn resolve_player_vs_objects(&self, player: &mut Player) -> bool {
        let mut pushed = false;
        let player_r = 0.38f32;
        let player_h = 1.05f32;
        for obj in &self.objects {
            if obj.thinned {
                continue;
            }
            if self.grabbed == Some(SandboxGrabTarget::Spawned(obj.id)) {
                continue;
            }
            let hx = (obj.half_extents[0] * obj.scale).max(0.25);
            let hz = (obj.half_extents[2] * obj.scale).max(0.25);
            let top_y = obj.pos[1] + obj.height * obj.scale;
            let bot_y = obj.pos[1];

            let dx = player.position[0] - obj.pos[0];
            let dz = player.position[2] - obj.pos[2];
            let overlap_x = (hx + player_r) - dx.abs();
            let overlap_z = (hz + player_r) - dz.abs();
            if overlap_x <= 0.0 || overlap_z <= 0.0 {
                continue;
            }
            if player.position[1] + player_h < bot_y || player.position[1] > top_y + 0.14 {
                continue;
            }
            // Stand on top of the prop if feet are near its top surface!
            if player.position[1] >= top_y - 0.34 && player.velocity[1] <= 0.5 {
                player.position[1] = top_y;
                if player.velocity[1] < 0.0 {
                    player.velocity[1] = 0.0;
                }
                player.grounded = true;
                pushed = true;
            } else {
                // Push smoothly out of the shallowest horizontal face
                if overlap_x < overlap_z {
                    player.position[0] += if dx >= 0.0 { overlap_x } else { -overlap_x };
                } else {
                    player.position[2] += if dz >= 0.0 { overlap_z } else { -overlap_z };
                }
                pushed = true;
            }
        }
        pushed
    }

    /// Synchronize real level collision bodies for every moved, rotated, removed, or undone level entity!
    /// Calls `apply(key, pos_offset, rotation_xyzw, present_in_world)` for all active edits and restores
    /// identity transform + presence for any entity whose edit was undone or cleared.
    pub fn sync_world_collisions(
        &mut self,
        mut apply: impl FnMut(usize, [f32; 3], [f32; 4], bool),
    ) {
        // Restore any entity whose edit was undone or cleared
        let stale: Vec<usize> = self
            .synced_world_collisions
            .iter()
            .copied()
            .filter(|k| !self.world_edits.contains_key(k))
            .collect();
        for key in stale {
            apply(key, [0.0; 3], [0.0, 0.0, 0.0, 1.0], true);
            self.synced_world_collisions.remove(&key);
        }
        // Push current Physgun/Remover transform & visibility to real collision shapes
        for (&key, edit) in &self.world_edits {
            let half = edit.yaw_offset * 0.5;
            let q = [0.0, half.sin(), 0.0, half.cos()];
            apply(key, edit.pos_offset, q, !edit.removed);
            self.synced_world_collisions.insert(key);
        }
    }

    /// Apply non-destructive Physgun/Remover/Resizer edits to existing level draws!
    pub fn apply_world_edits_to_draws(
        &self,
        world_handles: &[WorldEntityHandle],
        draws: &mut [GpuDrawCommand],
    ) {
        if self.world_edits.is_empty() {
            return;
        }
        for wh in world_handles {
            let Some(edit) = self.world_edits.get(&wh.key) else {
                continue;
            };
            if edit.removed {
                for &di in &wh.draw_indices {
                    if let Some(d) = draws.get_mut(di) {
                        d.indices = Arc::new(Vec::new());
                    }
                }
                continue;
            }
            let (sy, cy) = edit.yaw_offset.sin_cos();
            let sc = edit.scale_mul.clamp(0.25, 4.0);
            let cx = edit.base_center[0];
            let cy_p = edit.base_center[1];
            let cz = edit.base_center[2];
            let tx = cx + edit.pos_offset[0];
            let ty = cy_p + edit.pos_offset[1];
            let tz = cz + edit.pos_offset[2];

            for &di in &wh.draw_indices {
                let Some(d) = draws.get_mut(di) else { continue };
                let m = d.trans_mat;
                // Translate relative to base_center, rotate + scale, then translate to new center
                let rx = m[12] - cx;
                let ry = m[13] - cy_p;
                let rz = m[14] - cz;
                let ntx = (rx * cy + rz * sy) * sc + tx;
                let nty = ry * sc + ty;
                let ntz = (-rx * sy + rz * cy) * sc + tz;

                let mut nm = m;
                for col in 0..3 {
                    let x = m[col * 4];
                    let y = m[col * 4 + 1];
                    let z = m[col * 4 + 2];
                    nm[col * 4] = (x * cy + z * sy) * sc;
                    nm[col * 4 + 1] = y * sc;
                    nm[col * 4 + 2] = (-x * sy + z * cy) * sc;
                }
                nm[12] = ntx;
                nm[13] = nty;
                nm[14] = ntz;
                d.trans_mat = nm;
            }
        }
    }

    /// Append all spawned Sandbox props, living Havok-animated NPCs, and shattered debris!
    pub fn append_draws(
        &self,
        char_cache: &mut CustomCharacterModelCache,
        anim_time: f32,
        out_draws: &mut Vec<GpuDrawCommand>,
    ) {
        for obj in &self.objects {
            match &obj.kind {
                SandboxObjectKind::WorldProp(pid) => {
                    if let Some(prop) = self.world_props.iter().find(|p| p.prop_id == *pid) {
                        prop.append_at(obj.pos, obj.yaw, obj.scale, obj.thinned, out_draws);
                    }
                }
                SandboxObjectKind::GlobalProp(gid) => {
                    if let Some(prop) = char_cache.get_or_load_global_prop(gid) {
                        prop.append_at(obj.pos, obj.yaw, obj.scale, obj.thinned, out_draws);
                    }
                }
                SandboxObjectKind::Character(cid) => {
                    let is_grabbed = self.grabbed == Some(SandboxGrabTarget::Spawned(obj.id));
                    let _ = char_cache.append_character_draws_with_pose(
                        0x1000_0000 | (obj.id as u64),
                        cid,
                        obj.pos,
                        obj.yaw,
                        obj.anim_speed,
                        obj.grounded && !is_grabbed,
                        false,
                        obj.anim_time.max(anim_time * 0.0 + obj.anim_time),
                        obj.scale,
                        None,
                        None,
                        out_draws,
                    );
                }
            }
        }
        for deb in &self.debris {
            let (sy, cy) = deb.yaw.sin_cos();
            let s = deb.scale;
            let mut d = deb.draw.clone();
            d.trans_mat = [
                cy * s, 0.0, -sy * s, 0.0,
                0.0, s, 0.0, 0.0,
                sy * s, 0.0, cy * s, 0.0,
                deb.pos[0], deb.pos[1], deb.pos[2], 1.0,
            ];
            out_draws.push(d);
        }
    }

    pub fn tick_timers(&mut self, dt: f32) {
        if let Some((_, rem)) = &mut self.notice {
            *rem -= dt;
            if *rem <= 0.0 {
                self.notice = None;
            }
        }
    }

    /// Draw the authentic Garry's Mod `Q` Spawn Menu with 3D-rendered visual spawnicon previews
    /// + classic GMod bottom HUD bar & toolgun crosshair!
    #[allow(clippy::too_many_arguments)]
    pub fn draw_ui(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        rect: Rect,
        spawn_pos: [f32; 3],
        spawn_yaw: f32,
        owner_id: u8,
        cfg: &mut SandboxConfig,
        char_cache: &mut CustomCharacterModelCache,
    ) {
        let painter = ui.painter_at(rect);

        // Subtle center Physgun / Toolgun crosshair when menu is closed
        if !self.menu_open {
            let c = rect.center();
            let col = if self.grabbed.is_some() {
                Color32::from_rgb(80, 215, 255)
            } else {
                Color32::from_rgba_unmultiplied(240, 245, 255, 160)
            };
            painter.circle_stroke(c, 5.0, Stroke::new(1.5, col));
            painter.circle_filled(c, 1.5, col);
        }

        // Top-right compact status chip (Tool + Noclip + Object count)
        let noclip_tag = if self.noclip { "  |  NOCLIP ON" } else { "" };
        let grab_tag = match self.grabbed {
            Some(SandboxGrabTarget::Spawned(_)) => "  |  GRABBING PROP (RMB Freeze, R Rot, [/] Dist)",
            Some(SandboxGrabTarget::WorldEntity(_)) => "  |  GRABBING LEVEL OBJECT (RMB Drop, R Rot)",
            None => "",
        };
        let top_bar = Rect::from_center_size(
            Pos2::new(rect.center().x, rect.top() + 24.0),
            Vec2::new((rect.width() - 32.0).min(680.0), 30.0),
        );
        painter.rect_filled(top_bar, CornerRadius::same(7), Color32::from_rgba_unmultiplied(12, 18, 28, 210));
        painter.rect_stroke(top_bar, CornerRadius::same(7), Stroke::new(1.2, Color32::from_rgb(75, 175, 255)), egui::StrokeKind::Inside);
        painter.text(
            top_bar.center(),
            Align2::CENTER_CENTER,
            format!(
                "SANDBOX  |  Tool: {} ({})  |  Objects: {}/{}{noclip_tag}{grab_tag}",
                self.tool.short_label(),
                self.tool.key_hint(),
                self.objects.len(),
                cfg.max_spawned_props,
            ),
            FontId::proportional(12.5),
            Color32::from_rgb(165, 225, 255),
        );

        // Bottom quick-controls bar
        let bot = Rect::from_center_size(
            Pos2::new(rect.center().x, rect.bottom() - 20.0),
            Vec2::new((rect.width() - 28.0).min(720.0), 24.0),
        );
        painter.rect_filled(bot, CornerRadius::same(6), Color32::from_rgba_unmultiplied(10, 14, 22, 190));
        painter.text(
            bot.center(),
            Align2::CENTER_CENTER,
            "Hold [Q] Spawn Menu (Tab Pin)  |  [1-6] Tools  |  [G]/LMB Physgun (Works on Level NPCs/Props!)  |  [V] Noclip  |  [Z] Undo  |  [F] Smash Barrels",
            FontId::proportional(11.5),
            Color32::from_rgb(218, 228, 242),
        );

        if let Some((msg, _)) = &self.notice {
            let b = Rect::from_center_size(
                Pos2::new(rect.center().x, rect.top() + 58.0),
                Vec2::new((rect.width() - 40.0).min(420.0), 26.0),
            );
            painter.rect_filled(b, CornerRadius::same(6), Color32::from_rgba_unmultiplied(18, 36, 56, 225));
            painter.text(b.center(), Align2::CENTER_CENTER, msg, FontId::proportional(12.5), Color32::from_rgb(135, 235, 175));
        }

        if !self.menu_open {
            return;
        }

        // ═══════════════════════════════════════════════════════════════════════
        // Authentic Garry's Mod 3-Pane Spawn Menu with 3D Visual Spawnicon Grid!
        // ═══════════════════════════════════════════════════════════════════════
        let win_w = (rect.width() - 44.0).clamp(620.0, 1080.0);
        let win_h = (rect.height() - 88.0).clamp(420.0, 660.0);
        let mut icon_budget = 3usize; // Rasterize up to 3 new 3D thumbnails per frame for zero stutter

        egui::Window::new("Garry's Mod-Style Spawn Menu")
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .fixed_size(Vec2::new(win_w, win_h))
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .frame(
                egui::Frame::window(&ctx.global_style())
                    .fill(Color32::from_rgba_unmultiplied(19, 23, 32, 242))
                    .stroke(Stroke::new(1.5, Color32::from_rgb(65, 145, 230)))
                    .corner_radius(CornerRadius::same(10)),
            )
            .show(ctx, |ui| {
                // ── Top GMod Tab Bar ──
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("BLOTWORX SANDBOX")
                            .strong()
                            .size(14.0)
                            .color(Color32::from_rgb(115, 200, 255)),
                    );
                    ui.separator();
                    for (tab, lbl) in [
                        (SpawnMenuTab::Props, format!("Props ({} + {} Cross-Game)", self.world_props.len(), char_cache.global_props.len())),
                        (SpawnMenuTab::Characters, format!("Characters & NPCs ({})", char_cache.catalog.len())),
                        (SpawnMenuTab::Utilities, "Utilities & Rules".into()),
                    ] {
                        let sel = self.active_tab == tab;
                        let btn = egui::Button::new(
                            egui::RichText::new(lbl)
                                .strong()
                                .color(if sel { Color32::WHITE } else { Color32::from_rgb(175, 190, 210) }),
                        )
                        .fill(if sel { Color32::from_rgb(38, 104, 185) } else { Color32::from_rgb(28, 34, 46) });
                        if ui.add(btn).clicked() {
                            self.active_tab = tab;
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Close").clicked() {
                            self.menu_open = false;
                            self.menu_pinned = false;
                        }
                        if ui.selectable_label(self.menu_pinned, if self.menu_pinned { "Pinned (Tab)" } else { "Pin (Tab)" }).clicked() {
                            self.menu_pinned = !self.menu_pinned;
                        }
                    });
                });
                ui.separator();

                let body_h = (win_h - 52.0).max(280.0);
                let left_w = 175.0;
                let right_w = 215.0;
                let center_w = (win_w - left_w - right_w - 40.0).max(240.0);

                ui.horizontal_top(|ui| {
                    // ── LEFT SIDEBAR: Search + Category Browser ──
                    ui.allocate_ui_with_layout(
                        Vec2::new(left_w, body_h),
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.search)
                                    .desired_width(left_w - 8.0)
                                    .hint_text("Search spawnicons..."),
                            );
                            ui.add_space(6.0);
                            match self.active_tab {
                                SpawnMenuTab::Props => {
                                    ui.label(egui::RichText::new("Spawnlists (EM1 + EM2)").strong().color(Color32::from_rgb(145, 200, 255)));
                                    ui.add_space(4.0);
                                    for (idx, &lbl) in GLOBAL_PROP_CATEGORIES.iter().enumerate() {
                                        if ui.selectable_label(self.prop_size_filter == idx as u8, lbl).clicked() {
                                            self.prop_size_filter = idx as u8;
                                        }
                                    }
                                    if self.prop_size_filter > 0 {
                                        ui.add_space(6.0);
                                        ui.label(egui::RichText::new("Game Filter").strong().color(Color32::from_rgb(145, 200, 255)));
                                        ui.horizontal(|ui| {
                                            for (sf, lbl) in [(0u8, "Both"), (1u8, "EM1"), (2u8, "EM2")] {
                                                if ui.selectable_label(self.char_source_filter == sf, lbl).clicked() {
                                                    self.char_source_filter = sf;
                                                }
                                            }
                                        });
                                    }
                                }
                                SpawnMenuTab::Characters => {
                                    ui.label(egui::RichText::new("Game Filter").strong().color(Color32::from_rgb(145, 200, 255)));
                                    ui.horizontal(|ui| {
                                        for (sf, lbl) in [(0u8, "Both"), (1u8, "EM1"), (2u8, "EM2")] {
                                            if ui.selectable_label(self.char_source_filter == sf, lbl).clicked() {
                                                self.char_source_filter = sf;
                                            }
                                        }
                                    });
                                    ui.add_space(6.0);
                                    ui.label(egui::RichText::new("Categories").strong().color(Color32::from_rgb(145, 200, 255)));
                                    for (ci, &cat) in CHARACTER_CATEGORIES.iter().enumerate() {
                                        if ui.selectable_label(self.char_category_idx == ci, cat).clicked() {
                                            self.char_category_idx = ci;
                                        }
                                    }
                                    ui.add_space(8.0);
                                    ui.label(
                                        egui::RichText::new("LMB: Spawn living NPC\nRMB: Play as character!")
                                            .small()
                                            .color(Color32::from_rgb(155, 215, 175)),
                                    );
                                }
                                SpawnMenuTab::Utilities => {
                                    ui.label(egui::RichText::new("Server / World").strong().color(Color32::from_rgb(145, 200, 255)));
                                    ui.small("Configure live Sandbox rules, physics, and cleanup.");
                                }
                            }
                        },
                    );

                    ui.separator();

                    // ── CENTER PANE: GMod 3D Visual Spawnicon Grid ──
                    ui.allocate_ui_with_layout(
                        Vec2::new(center_w, body_h),
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| {
                            let filter = self.search.trim().to_ascii_lowercase();
                            match self.active_tab {
                                SpawnMenuTab::Props => {
                                    if self.prop_size_filter == 0 {
                                    let props: Vec<(u32, String, f32, bool, bool)> = self
                                        .world_props
                                        .iter()
                                        .filter(|p| filter.is_empty() || p.name.to_ascii_lowercase().contains(&filter))
                                        .map(|p| (p.prop_id, p.name.clone(), p.max_dim, p.breakable, p.explosive))
                                        .collect();

                                    if props.is_empty() {
                                        ui.label(egui::RichText::new("No matching level props. Try Cross-Game Prop categories on the left!").color(Color32::GRAY));
                                    } else {
                                        let cols = ((center_w / 96.0).floor() as usize).max(2);
                                        egui::ScrollArea::vertical().max_height(body_h - 4.0).show(ui, |ui| {
                                            egui::Grid::new("gmod_prop_icons")
                                                .spacing(Vec2::new(6.0, 6.0))
                                                .show(ui, |ui| {
                                                    for (i, (pid, name, sz, brk, exp)) in props.iter().enumerate() {
                                                        let (tile_rect, resp) = ui.allocate_exact_size(
                                                            Vec2::new(88.0, 102.0),
                                                            egui::Sense::click(),
                                                        );
                                                        let visible = ui.is_rect_visible(tile_rect);
                                                        if visible && !self.prop_icons.contains_key(pid) && icon_budget > 0 {
                                                            if let Some(tpl) = self.world_props.iter().find(|p| p.prop_id == *pid) {
                                                                let img = render_draws_thumbnail(&tpl.draws, 76);
                                                                let tex = ctx.load_texture(
                                                                    format!("sb_prop_icon_{pid}"),
                                                                    img,
                                                                    egui::TextureOptions::LINEAR,
                                                                );
                                                                self.prop_icons.insert(*pid, tex);
                                                                icon_budget -= 1;
                                                            }
                                                        }
                                                        let hovered = resp.hovered();
                                                        let bg = if hovered {
                                                            Color32::from_rgb(44, 68, 102)
                                                        } else {
                                                            Color32::from_rgb(28, 33, 44)
                                                        };
                                                        let border = if hovered {
                                                            Color32::from_rgb(100, 185, 255)
                                                        } else if *exp {
                                                            Color32::from_rgb(230, 90, 70)
                                                        } else if *brk {
                                                            Color32::from_rgb(220, 175, 80)
                                                        } else {
                                                            Color32::from_rgb(56, 66, 84)
                                                        };
                                                        let p = ui.painter();
                                                        p.rect_filled(tile_rect, CornerRadius::same(6), bg);
                                                        p.rect_stroke(tile_rect, CornerRadius::same(6), Stroke::new(1.2, border), egui::StrokeKind::Inside);

                                                        let img_rect = Rect::from_min_size(
                                                            tile_rect.min + Vec2::new(6.0, 5.0),
                                                            Vec2::new(76.0, 74.0),
                                                        );
                                                        if let Some(tex) = self.prop_icons.get(pid) {
                                                            p.image(
                                                                tex.id(),
                                                                img_rect,
                                                                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                                                Color32::WHITE,
                                                            );
                                                        } else {
                                                            p.rect_filled(img_rect, CornerRadius::same(4), Color32::from_rgb(38, 44, 58));
                                                            p.text(img_rect.center(), Align2::CENTER_CENTER, "...", FontId::proportional(13.0), Color32::GRAY);
                                                            if visible { ctx.request_repaint(); }
                                                        }

                                                        if *exp || *brk {
                                                            let badge = if *exp { "TNT" } else { "BRK" };
                                                            let bc = if *exp { Color32::from_rgb(215, 55, 45) } else { Color32::from_rgb(195, 145, 35) };
                                                            let br = Rect::from_min_size(img_rect.min + Vec2::new(2.0, 2.0), Vec2::new(28.0, 13.0));
                                                            p.rect_filled(br, CornerRadius::same(3), bc);
                                                            p.text(br.center(), Align2::CENTER_CENTER, badge, FontId::proportional(9.0), Color32::WHITE);
                                                        }

                                                        let short: String = name.chars().take(13).collect();
                                                        p.text(
                                                            Pos2::new(tile_rect.center().x, tile_rect.bottom() - 10.0),
                                                            Align2::CENTER_CENTER,
                                                            short,
                                                            FontId::proportional(10.5),
                                                            Color32::from_rgb(230, 236, 245),
                                                        );

                                                        if resp.clicked() {
                                                            self.spawn_prop(owner_id, *pid, spawn_pos, spawn_yaw, cfg);
                                                        }
                                                        resp.on_hover_text(format!(
                                                            "{name}\nSize: {sz:.2}m{}",
                                                            if *exp { "\nExplosive — hit to detonate!" } else if *brk { "\nBreakable — smash with Spin [F] or throw!" } else { "\nSolid colliding prop — click to spawn!" }
                                                        ));

                                                        if (i + 1) % cols == 0 {
                                                            ui.end_row();
                                                        }
                                                    }
                                                });
                                        });
                                    }
                                    } else {
                                        // Cross-Game Prop Library (hundreds of EM1 + EM2 props with lazy 3D thumbnails!)
                                        let cat_name = GLOBAL_PROP_CATEGORIES
                                            .get(self.prop_size_filter as usize)
                                            .copied()
                                            .unwrap_or("All Cross-Game Props");
                                        let gprops: Vec<(String, String, CharacterSource, &'static str, bool, bool)> = char_cache
                                            .global_props
                                            .iter()
                                            .filter(|gp| {
                                                let src_ok = match self.char_source_filter {
                                                    1 => gp.source == CharacterSource::EpicMickey,
                                                    2 => gp.source == CharacterSource::PowerOfTwo,
                                                    _ => true,
                                                };
                                                let cat_ok = cat_name == "All Cross-Game Props" || gp.category == cat_name;
                                                let txt_ok = filter.is_empty()
                                                    || gp.display_name.to_ascii_lowercase().contains(&filter)
                                                    || gp.category.to_ascii_lowercase().contains(&filter);
                                                src_ok && cat_ok && txt_ok
                                            })
                                            .map(|gp| (gp.id.clone(), gp.display_name.clone(), gp.source, gp.category, gp.breakable, gp.explosive))
                                            .collect();
                                        if gprops.is_empty() {
                                            ui.label(egui::RichText::new("No cross-game props matched this filter.").color(Color32::GRAY));
                                        } else {
                                            let cols = ((center_w / 96.0).floor() as usize).max(2);
                                            egui::ScrollArea::vertical().max_height(body_h - 4.0).show(ui, |ui| {
                                                egui::Grid::new("gmod_global_prop_icons")
                                                    .spacing(Vec2::new(6.0, 6.0))
                                                    .show(ui, |ui| {
                                                        for (i, (gid, name, src, cat, brk, exp)) in gprops.iter().enumerate() {
                                                            let (tile_rect, resp) = ui.allocate_exact_size(
                                                                Vec2::new(88.0, 102.0),
                                                                egui::Sense::click(),
                                                            );
                                                            let visible = ui.is_rect_visible(tile_rect);
                                                            if visible
                                                                && !self.global_prop_icons.contains_key(gid)
                                                                && !self.icon_failures.contains(gid)
                                                                && icon_budget > 0
                                                            {
                                                                icon_budget -= 1;
                                                                if let Some(loaded) = char_cache.get_or_load_global_prop(gid) {
                                                                    let img = render_draws_thumbnail(&loaded.draws, 76);
                                                                    let tex = ctx.load_texture(
                                                                        format!("sb_gp_icon_{gid}"),
                                                                        img,
                                                                        egui::TextureOptions::LINEAR,
                                                                    );
                                                                    self.global_prop_icons.insert(gid.clone(), tex);
                                                                } else {
                                                                    self.icon_failures.insert(gid.clone());
                                                                }
                                                            }
                                                            let hovered = resp.hovered();
                                                            let bg = if hovered { Color32::from_rgb(44, 68, 102) } else { Color32::from_rgb(28, 33, 44) };
                                                            let border = if hovered {
                                                                Color32::from_rgb(100, 185, 255)
                                                            } else if *exp {
                                                                Color32::from_rgb(230, 90, 70)
                                                            } else if *brk {
                                                                Color32::from_rgb(220, 175, 80)
                                                            } else {
                                                                Color32::from_rgb(56, 66, 84)
                                                            };
                                                            let p = ui.painter();
                                                            p.rect_filled(tile_rect, CornerRadius::same(6), bg);
                                                            p.rect_stroke(tile_rect, CornerRadius::same(6), Stroke::new(1.2, border), egui::StrokeKind::Inside);

                                                            let img_rect = Rect::from_min_size(tile_rect.min + Vec2::new(6.0, 5.0), Vec2::new(76.0, 74.0));
                                                            if let Some(tex) = self.global_prop_icons.get(gid) {
                                                                p.image(tex.id(), img_rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                                                            } else {
                                                                p.rect_filled(img_rect, CornerRadius::same(4), Color32::from_rgb(38, 44, 58));
                                                                p.text(
                                                                    img_rect.center(),
                                                                    Align2::CENTER_CENTER,
                                                                    if self.icon_failures.contains(gid) { "3D" } else { "..." },
                                                                    FontId::proportional(11.0),
                                                                    Color32::GRAY,
                                                                );
                                                                if visible && !self.icon_failures.contains(gid) { ctx.request_repaint(); }
                                                            }

                                                            let bc = match src {
                                                                CharacterSource::EpicMickey => Color32::from_rgb(45, 115, 195),
                                                                CharacterSource::PowerOfTwo => Color32::from_rgb(130, 82, 200),
                                                            };
                                                            let br = Rect::from_min_size(img_rect.min + Vec2::new(2.0, 2.0), Vec2::new(28.0, 13.0));
                                                            p.rect_filled(br, CornerRadius::same(3), bc);
                                                            p.text(br.center(), Align2::CENTER_CENTER, src.short_badge(), FontId::proportional(9.0), Color32::WHITE);

                                                            let short: String = name.chars().take(13).collect();
                                                            p.text(Pos2::new(tile_rect.center().x, tile_rect.bottom() - 10.0), Align2::CENTER_CENTER, short, FontId::proportional(10.5), Color32::from_rgb(230, 236, 245));

                                                            if resp.clicked() {
                                                                self.spawn_global_prop(owner_id, gid.clone(), spawn_pos, spawn_yaw, cfg, char_cache);
                                                            }
                                                            resp.on_hover_text(format!("{name} [{} — {cat}]\nClick to spawn!", src.short_badge()));

                                                            if (i + 1) % cols == 0 {
                                                                ui.end_row();
                                                            }
                                                        }
                                                    });
                                            });
                                        }
                                    }
                                }
                                SpawnMenuTab::Characters => {
                                    let cat_filter = CHARACTER_CATEGORIES.get(self.char_category_idx).copied().unwrap_or("All");
                                    let chars: Vec<(String, String, CharacterSource, &'static str)> = char_cache
                                        .catalog
                                        .iter()
                                        .filter(|c| {
                                            let src_ok = match self.char_source_filter {
                                                1 => c.source == CharacterSource::EpicMickey,
                                                2 => c.source == CharacterSource::PowerOfTwo,
                                                _ => true,
                                            };
                                            let cat_ok = cat_filter == "All" || c.category == cat_filter;
                                            let txt_ok = filter.is_empty()
                                                || c.display_name.to_ascii_lowercase().contains(&filter)
                                                || c.category.to_ascii_lowercase().contains(&filter);
                                            src_ok && cat_ok && txt_ok
                                        })
                                        .map(|c| (c.id.clone(), c.display_name.clone(), c.source, c.category))
                                        .collect();

                                    if chars.is_empty() {
                                        ui.label(egui::RichText::new("No characters matched. Mount EM1 and/or EM2 game files in the Launcher!").color(Color32::GRAY));
                                    } else {
                                        let cols = ((center_w / 96.0).floor() as usize).max(2);
                                        egui::ScrollArea::vertical().max_height(body_h - 4.0).show(ui, |ui| {
                                            egui::Grid::new("gmod_char_icons")
                                                .spacing(Vec2::new(6.0, 6.0))
                                                .show(ui, |ui| {
                                                    for (i, (cid, name, src, cat)) in chars.iter().enumerate() {
                                                        let (tile_rect, resp) = ui.allocate_exact_size(
                                                            Vec2::new(88.0, 102.0),
                                                            egui::Sense::click(),
                                                        );
                                                        let visible = ui.is_rect_visible(tile_rect);
                                                        if visible
                                                            && !self.char_icons.contains_key(cid)
                                                            && !self.icon_failures.contains(cid)
                                                            && icon_budget > 0
                                                        {
                                                            icon_budget -= 1;
                                                            if let Some(loaded) = char_cache.get_or_load(cid) {
                                                                let img = render_draws_thumbnail(&loaded.preview_draws, 76);
                                                                let tex = ctx.load_texture(
                                                                    format!("sb_char_icon_{cid}"),
                                                                    img,
                                                                    egui::TextureOptions::LINEAR,
                                                                );
                                                                self.char_icons.insert(cid.clone(), tex);
                                                            } else {
                                                                self.icon_failures.insert(cid.clone());
                                                            }
                                                        }

                                                        let hovered = resp.hovered();
                                                        let bg = if hovered {
                                                            Color32::from_rgb(44, 68, 102)
                                                        } else {
                                                            Color32::from_rgb(28, 33, 44)
                                                        };
                                                        let border = if hovered {
                                                            Color32::from_rgb(100, 185, 255)
                                                        } else {
                                                            Color32::from_rgb(56, 66, 84)
                                                        };
                                                        let p = ui.painter();
                                                        p.rect_filled(tile_rect, CornerRadius::same(6), bg);
                                                        p.rect_stroke(tile_rect, CornerRadius::same(6), Stroke::new(1.2, border), egui::StrokeKind::Inside);

                                                        let img_rect = Rect::from_min_size(
                                                            tile_rect.min + Vec2::new(6.0, 5.0),
                                                            Vec2::new(76.0, 74.0),
                                                        );
                                                        if let Some(tex) = self.char_icons.get(cid) {
                                                            p.image(
                                                                tex.id(),
                                                                img_rect,
                                                                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                                                Color32::WHITE,
                                                            );
                                                        } else {
                                                            p.rect_filled(img_rect, CornerRadius::same(4), Color32::from_rgb(38, 44, 58));
                                                            p.text(
                                                                img_rect.center(),
                                                                Align2::CENTER_CENTER,
                                                                if self.icon_failures.contains(cid) { "3D" } else { "Loading" },
                                                                FontId::proportional(11.0),
                                                                Color32::GRAY,
                                                            );
                                                            if visible && !self.icon_failures.contains(cid) {
                                                                ctx.request_repaint();
                                                            }
                                                        }

                                                        // EM1 / EM2 corner pill
                                                        let bc = match src {
                                                            CharacterSource::EpicMickey => Color32::from_rgb(45, 115, 195),
                                                            CharacterSource::PowerOfTwo => Color32::from_rgb(130, 82, 200),
                                                        };
                                                        let br = Rect::from_min_size(img_rect.min + Vec2::new(2.0, 2.0), Vec2::new(28.0, 13.0));
                                                        p.rect_filled(br, CornerRadius::same(3), bc);
                                                        p.text(br.center(), Align2::CENTER_CENTER, src.short_badge(), FontId::proportional(9.0), Color32::WHITE);

                                                        let short: String = name.chars().take(13).collect();
                                                        p.text(
                                                            Pos2::new(tile_rect.center().x, tile_rect.bottom() - 10.0),
                                                            Align2::CENTER_CENTER,
                                                            short,
                                                            FontId::proportional(10.5),
                                                            Color32::from_rgb(230, 236, 245),
                                                        );

                                                        if resp.clicked() {
                                                            self.spawn_character(owner_id, cid.clone(), name.clone(), spawn_pos, spawn_yaw, cfg, char_cache);
                                                        }
                                                        if resp.secondary_clicked() {
                                                            self.pending_play_as_character = Some(cid.clone());
                                                            self.notice = Some((format!("Switched player to {name}!"), 2.0));
                                                        }
                                                        resp.on_hover_text(format!(
                                                            "{name} [{} — {cat}]\nLeft-click: Spawn living animated NPC\nRight-click: Play as {name}!",
                                                            src.short_badge()
                                                        ));

                                                        if (i + 1) % cols == 0 {
                                                            ui.end_row();
                                                        }
                                                    }
                                                });
                                        });
                                    }
                                }
                                SpawnMenuTab::Utilities => {
                                    ui.heading("Sandbox Rules & World Cheats");
                                    ui.add_space(6.0);
                                    ui.checkbox(&mut cfg.static_world, "Static World (freeze story scripts, cutscenes & triggers)");
                                    ui.checkbox(&mut cfg.infinite_brush, "Infinite Paint & Thinner Ammo");
                                    ui.checkbox(&mut cfg.allow_noclip, "Allow Noclip Flight (V)");
                                    ui.checkbox(&mut cfg.god_mode, "God Mode (Invincible)");
                                    ui.checkbox(&mut cfg.spawn_frozen, "Spawn New Props/NPCs Frozen");
                                    ui.checkbox(&mut cfg.npc_ai_active, "Spawned NPCs Have Live Wandering AI");
                                    ui.add_space(6.0);
                                    ui.add(egui::Slider::new(&mut cfg.speed_multiplier, 0.5..=3.0).text("Walk Speed Multiplier"));
                                    ui.add(egui::Slider::new(&mut cfg.jump_multiplier, 0.5..=2.5).text("Jump Height Multiplier"));
                                    ui.add_space(10.0);
                                    ui.horizontal(|ui| {
                                        if ui.button("Undo Last (Z)").clicked() {
                                            self.undo_last();
                                        }
                                        if ui.button("Cleanup All Objects & Restore Level").clicked() {
                                            self.clear_all();
                                        }
                                    });
                                }
                            }
                        },
                    );

                    ui.separator();

                    // ── RIGHT PANEL: Classic GMod Tools & Live Controls ──
                    ui.allocate_ui_with_layout(
                        Vec2::new(right_w, body_h),
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| {
                            ui.label(egui::RichText::new("Tools").strong().color(Color32::from_rgb(145, 200, 255)));
                            ui.add_space(4.0);
                            for t in SandboxTool::ALL {
                                let sel = self.tool == *t;
                                let btn = egui::Button::new(
                                    egui::RichText::new(format!("[{}] {}", t.key_hint(), t.short_label()))
                                        .color(if sel { Color32::WHITE } else { Color32::from_rgb(205, 215, 230) }),
                                )
                                .min_size(Vec2::new(right_w - 8.0, 26.0))
                                .fill(if sel { Color32::from_rgb(38, 108, 195) } else { Color32::from_rgb(30, 36, 48) });
                                if ui.add(btn).clicked() {
                                    self.tool = *t;
                                }
                            }
                            ui.add_space(8.0);
                            ui.separator();
                            ui.label(egui::RichText::new("Spawn Options").strong().color(Color32::from_rgb(145, 200, 255)));
                            ui.add(egui::Slider::new(&mut self.spawn_scale, 0.25..=3.0).text("Scale"));
                            ui.checkbox(&mut cfg.spawn_frozen, "Spawn Frozen");
                            ui.checkbox(&mut cfg.npc_ai_active, "Living NPC AI");
                            ui.checkbox(&mut self.noclip, "Noclip Flight (V)");
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                if ui.button("Undo (Z)").clicked() {
                                    self.undo_last();
                                }
                                if ui.button("Clear All").clicked() {
                                    self.clear_all();
                                }
                            });
                            ui.add_space(6.0);
                            ui.small(format!(
                                "Spawned: {} | Level Edits: {}",
                                self.objects.len(),
                                self.world_edits.len()
                            ));
                        },
                    );
                });
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lobby_settings_roundtrip_json() {
        let mut s = LobbySettings::default();
        s.game_mode = GameMode::PropHunt;
        s.custom_characters_enabled = true;
        s.prop_hunt.hide_seconds = 40;
        let bytes = s.encode();
        let decoded = LobbySettings::decode(&bytes).expect("decode lobby settings");
        assert_eq!(s, decoded);
    }

    #[test]
    fn prop_hunt_round_lifecycle_and_hunter_capture() {
        let mut ph = PropHuntRuntime::default();
        let cfg = PropHuntConfig {
            hide_seconds: 10,
            round_seconds: 60,
            ..Default::default()
        };
        ph.start_round(&cfg, true);
        assert_eq!(ph.phase, PropHuntPhase::Hiding);
        assert!(ph.is_hunter_blindfolded(true));
        assert!(!ph.is_hunter_blindfolded(false));
        ph.tick(11.0, &cfg, true, [0.0; 3]);
        assert_eq!(ph.phase, PropHuntPhase::Hunting);
        assert!(!ph.is_hunter_blindfolded(true));
        assert!(ph.check_hunter_attack([0.0; 3], 3.0, Some([1.0, 0.0, 0.0]), true, &cfg));
        assert!(ph.check_hunter_attack([0.0; 3], 3.0, Some([1.0, 0.0, 0.0]), true, &cfg));
        assert!(ph.check_hunter_attack([0.0; 3], 3.0, Some([1.0, 0.0, 0.0]), true, &cfg));
        assert_eq!(ph.phase, PropHuntPhase::RoundOver);
        assert_eq!(ph.winner, Some(PropHuntTeam::Hunter));
    }

    #[test]
    fn noclip_directions_are_never_inverted() {
        // Orbit camera at yaw=0, pitch=0: eye is at (+dist, 0, 0), looking along -X.
        // Forward = (-1, 0, 0). Right = cross((-1,0,0), (0,1,0)) = (0, 0, -1).
        let mut pos = [0.0; 3];
        let mut vel = [0.0; 3];
        // Press W (move_xy = [0, +1]) -> must move along -X!
        SandboxRuntime::step_noclip(&mut pos, &mut vel, 0.0, 0.0, [0.0, 1.0], 0.0, false, 1.0);
        assert!(pos[0] < -5.0 && pos[2].abs() < 1e-3, "W moved wrong: {pos:?}");

        // Press D (move_xy = [+1, 0]) -> must move along right = (0, 0, -1)!
        let mut pos_r = [0.0; 3];
        SandboxRuntime::step_noclip(&mut pos_r, &mut vel, 0.0, 0.0, [1.0, 0.0], 0.0, false, 1.0);
        assert!(pos_r[2] < -5.0 && pos_r[0].abs() < 1e-3, "D moved wrong: {pos_r:?}");

        // Press Space (up_down = +1) -> must move +Y!
        let mut pos_u = [0.0; 3];
        SandboxRuntime::step_noclip(&mut pos_u, &mut vel, 0.0, 0.0, [0.0, 0.0], 1.0, false, 1.0);
        assert!(pos_u[1] > 5.0, "Space moved wrong: {pos_u:?}");
    }

    #[test]
    fn sandbox_spawn_pick_collision_and_undo() {
        let mut sb = SandboxRuntime::new();
        let cfg = SandboxConfig::default();
        let id = sb.spawn_prop(0, 1, [0.0, 0.0, -5.0], 0.0, &cfg).unwrap();
        assert_eq!(sb.pick_object([0.0, 0.5, 0.0], [0.0, 0.0, -1.0], 20.0), Some(id));
        assert!(sb.undo_last());
        assert!(sb.objects.is_empty());
    }
}
