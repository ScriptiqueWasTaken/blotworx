//! Cross-game Custom Character catalog, Havok skeleton/animation skinning,
//! retail-proportioned scale normalization, character-owned `.bnk` audio playback,
//! and 3D isometric thumbnail rendering for EM1 (Wii) & EM2 (PC).

use crate::pack_io;
use crate::render_support::nif::{build_cached_scene, decode_image_bytes};
use crate::render_support::viewport3d::GpuDrawCommand;
use epic_mickey_lib_rs::hkx_file::{HkxBone, HkxFile, HkxSkeleton};
use epic_mickey_lib_rs::nif_file::{NiObject, NifFile};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use super::super::animation_resources::Clip as HavokClip;
use super::super::audio_bank_framing::{Bank as FramedBank, Format as BankFormat};
use super::super::audio_codec::{Decoder as AudioDecoder, Source as AudioSource};
use super::super::audio_output::Output as AudioOutput;
use super::super::audio_playback::Clip as AudioClip;
use super::super::audio_signal::Signal as AudioSignal;
use super::super::skin::{self, Skin};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CharacterSource {
    EpicMickey,
    PowerOfTwo,
}

impl CharacterSource {
    pub fn short_badge(self) -> &'static str {
        match self {
            Self::EpicMickey => "EM1",
            Self::PowerOfTwo => "EM2",
        }
    }

    pub fn tag(self) -> &'static str {
        self.short_badge()
    }

    pub fn prefix(self) -> &'static str {
        match self {
            Self::EpicMickey => "em1",
            Self::PowerOfTwo => "em2",
        }
    }
}

#[derive(Clone, Debug)]
pub struct CustomCharacterEntry {
    /// Stable cross-game ID, e.g. `em1:characters/gremlingus/gremlingus.nif_wii`
    pub id: String,
    pub display_name: String,
    pub category: &'static str,
    pub source: CharacterSource,
    pub pak_path: PathBuf,
    pub nif_path: String,
    /// Normalized family key (e.g. `"gremlin"`, `"oswald"`, `"mickey"`, `"pete"`) for rig/anim/audio matching.
    pub family: String,
}

#[derive(Clone, Debug)]
pub struct CrossGamePropEntry {
    pub id: String,
    pub display_name: String,
    pub category: &'static str,
    pub source: CharacterSource,
    pub pak_path: PathBuf,
    pub nif_path: String,
    pub breakable: bool,
    pub explosive: bool,
}

pub const GLOBAL_PROP_CATEGORIES: &[&str] = &[
    "Current Level Props",
    "All Cross-Game Props",
    "Barrels & Breakables",
    "Street & Town",
    "Furniture & Indoors",
    "Statues & Signs",
    "Pirate, Spooky & Sci-Fi",
    "Nature & Trees",
    "Gadgets & Pickups",
];

fn classify_global_prop(low: &str, stem_low: &str) -> Option<&'static str> {
    if low.starts_with("characters/")
        || low.contains("_tex.")
        || low.contains("/textures/")
        || low.contains("/effects/")
        || low.contains("/igcs/")
        || low.contains("/_test/")
        || low.contains("shadow")
        || low.contains("silhouette")
        || low.contains("collision")
        || low.contains("_col")
        || low.contains("proxy")
        || low.contains("trigger")
        || low.contains("skybox")
        || low.contains("skydome")
        || low.contains("terrain")
        || low.contains("ground")
        || low.contains("floor")
        || low.contains("ceiling")
        || low.contains("building")
        || low.contains("facade")
        || low.contains("roof")
        || low.contains("wall_")
        || low.contains("_wall")
        || low.contains("bridge")
        || low.contains("tunnel")
        || low.contains("track")
        || low.contains("island")
        || low.contains("mountain")
        || low.contains("cliff")
        || low.contains("water")
        || low.contains("thinnersea")
        || low.contains("lod")
        || low.contains("portal")
        || low.contains("camera")
    {
        return None;
    }
    if !(low.ends_with(".nif_wii") || low.ends_with(".nif")) {
        return None;
    }

    if ["barrel", "crate", "box", "keg", "tnt", "bomb", "firework", "powder", "pot", "vase", "urn", "jar", "chest", "destruct", "break"]
        .iter()
        .any(|k| stem_low.contains(k))
    {
        return Some("Barrels & Breakables");
    }
    if ["lamp", "lightpost", "streetlamp", "lantern", "mailbox", "hydrant", "bench", "trash", "garbage", "bin", "cart", "wagon", "fountain", "pole", "fence", "gate", "clock", "bell", "umbrella"]
        .iter()
        .any(|k| stem_low.contains(k))
    {
        return Some("Street & Town");
    }
    if ["chair", "table", "desk", "bed", "stool", "couch", "sofa", "shelf", "bookshelf", "book", "piano", "organ", "cabinet", "dresser", "chandelier", "candle", "couch", "rug", "mirror", "easel", "portrait", "frame", "potion", "bottle", "cup", "mug", "throne"]
        .iter()
        .any(|k| stem_low.contains(k))
    {
        return Some("Furniture & Indoors");
    }
    if ["statue", "bust", "sign", "poster", "billboard", "banner", "flag", "trophy", "ticket", "pin", "projector", "reel", "phone", "radio", "television", "tv_", "watch", "anvil", "toy", "bowling", "plush", "balloon"]
        .iter()
        .any(|k| stem_low.contains(k))
    {
        return Some("Statues & Signs");
    }
    if ["cannon", "anchor", "shipwheel", "helm", "treasure", "skull", "tombstone", "grave", "coffin", "gargoyle", "cauldron", "rocket", "gear", "cog", "console", "computer", "radar", "robot", "laser", "battery", "switch", "lever", "valve", "pipe", "boat", "canoe"]
        .iter()
        .any(|k| stem_low.contains(k))
    {
        return Some("Pirate, Spooky & Sci-Fi");
    }
    if ["tree", "palm", "bush", "shrub", "hedge", "flower", "planter", "plant", "mushroom", "cactus", "rock", "boulder", "log", "stump", "grass", "lily"]
        .iter()
        .any(|k| stem_low.contains(k))
    {
        return Some("Nature & Trees");
    }
    if low.starts_with("gameobjects/pickups/")
        || low.starts_with("gameobjects/weapons/")
        || low.starts_with("props_global/")
    {
        return Some("Gadgets & Pickups");
    }
    None
}

/// Curated per-character-family animation bonus grounded directly in EM1 & EM2 retail clip names.
/// Strictly rejects `_trans_` / `_tran_` / `walkstart` / `walkend` transition stubs so loops are clean!
fn curated_clip_bonus(family: &str, slot: AnimSlot, stem_low: &str) -> i32 {
    if stem_low.contains("_trans_")
        || stem_low.contains("_tran_")
        || stem_low.contains("walkstart")
        || stem_low.contains("walkend")
        || stem_low.contains("runstart")
        || stem_low.contains("runend")
        || stem_low.contains("_beginning")
        || stem_low.contains("_end")
        || stem_low.contains("_start")
    {
        return -80;
    }
    match (family, slot) {
        ("oswald", AnimSlot::Idle) if stem_low.contains("idle_standard") || stem_low.contains("idle_pos") || stem_low.contains("idle_neu") => 70,
        ("oswald", AnimSlot::Walk) if stem_low.contains("mov_walk") || stem_low.contains("walk_loop") => 70,
        ("oswald", AnimSlot::Run) if stem_low.contains("mov_run") || stem_low.contains("run_loop") => 70,
        ("oswald", AnimSlot::Spin) if stem_low.contains("attack_spin") => 90,
        ("oswald", AnimSlot::Jump) if stem_low.contains("jump") || stem_low.contains("heli") => 70,

        ("ortensia", AnimSlot::Idle) if stem_low == "ortensia_idle_pos_standard" || stem_low.contains("idle_pos_standard") => 90,
        ("ortensia", AnimSlot::Walk) if stem_low.contains("mov_pos_walkloop") || stem_low.contains("walkloop") => 90,

        ("gremlin", AnimSlot::Idle) if stem_low.contains("idle_neg_standard_ped") || stem_low.contains("gesture_idle_neu") || stem_low.contains("idle_standard") => 80,
        ("gremlin", AnimSlot::Walk) if stem_low.contains("mov_walk") || stem_low.contains("fly_loop") || stem_low.contains("fly_fwd") => 75,

        ("pete", AnimSlot::Idle) if stem_low.contains("idle_pos_standard") || stem_low.contains("idle_neg_standard") => 85,
        ("pete", AnimSlot::Walk) if stem_low.contains("mov_walk") => 85,
        ("pete", AnimSlot::Run) if stem_low.contains("mov_run") => 85,

        ("donald", AnimSlot::Idle) if stem_low.contains("idle_standard") || stem_low.contains("idle_angry") || stem_low.contains("idle_neg") => 75,
        ("donald", AnimSlot::Walk) if stem_low.contains("mov_walk") => 80,

        ("goofy", AnimSlot::Idle) if stem_low.contains("idle_pos_standard") || stem_low.contains("idle_neg_standard") => 85,
        ("goofy", AnimSlot::Walk) if stem_low.contains("mov_walk") => 80,

        ("daisy", AnimSlot::Idle) if stem_low.contains("idle_standard") => 85,
        ("daisy", AnimSlot::Walk) if stem_low.contains("mov_walk") => 85,

        ("horace", AnimSlot::Idle) if stem_low.contains("idle_standard") || stem_low.contains("gesture_idle_neu") => 85,
        ("horace", AnimSlot::Walk) if stem_low.contains("mov_walk") => 80,

        ("maddoctor", AnimSlot::Idle) if stem_low.contains("idle_standard") => 85,
        ("maddoctor", AnimSlot::Walk) if stem_low.contains("mov_walk") => 85,
        ("maddoctor", AnimSlot::Run) if stem_low.contains("mov_run") => 85,

        ("spatter", AnimSlot::Idle) if stem_low.contains("idle_look") || stem_low.contains("idle_standard") => 80,
        ("spatter", AnimSlot::Spin) if stem_low == "spatter_attack_headbutt" || stem_low.contains("attack_headbutt") => 80,

        (_, AnimSlot::Idle) if stem_low.contains("idle_pos_standard") || stem_low.contains("idle_standard") || stem_low.contains("gesture_idle_neu") => 55,
        (_, AnimSlot::Walk) if stem_low.contains("mov_walk") || stem_low.contains("walkloop") => 55,
        (_, AnimSlot::Run) if stem_low.contains("mov_run") || stem_low.contains("runloop") => 55,
        (_, AnimSlot::Spin) if stem_low.contains("attack_spin") => 60,
        _ => 0,
    }
}

pub const CHARACTER_CATEGORIES: &[&str] = &[
    "All",
    "Mickey",
    "Oswald",
    "Gremlins",
    "Friends",
    "Villains",
    "Wastelanders",
    "Enemies",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CharacterAudioCue {
    Spawn,
    Jump,
    Spin,
    Emote,
    Step,
}

#[derive(Clone, Debug)]
struct PakMemberRef {
    pak_path: PathBuf,
    member_path: String,
    score: i32,
}

#[derive(Clone, Debug, Default)]
struct FamilyAssets {
    rigs: Vec<PakMemberRef>,
    idle: Vec<PakMemberRef>,
    walk: Vec<PakMemberRef>,
    run: Vec<PakMemberRef>,
    jump: Vec<PakMemberRef>,
    spin: Vec<PakMemberRef>,
    emote: Vec<PakMemberRef>,
    /// Any fallback non-tpose clips so the character never T-poses even if filenames are unusual.
    fallback_clips: Vec<PakMemberRef>,
    /// Loose `.bnk` sound bank files belonging to this character family.
    audio_banks: Vec<PathBuf>,
}

fn family_for_folder(folder_low: &str, stem_low: &str) -> String {
    let f = folder_low.trim();
    if f.starts_with("gremlin") || stem_low.starts_with("gremlin") {
        return "gremlin".into();
    }
    if f.starts_with("mickey") || stem_low.starts_with("mickey") {
        return "mickey".into();
    }
    if f.starts_with("oswald") || stem_low.starts_with("oswald") {
        return "oswald".into();
    }
    if f.starts_with("pete") || stem_low.starts_with("pete") || f.contains("smallpete") {
        return "pete".into();
    }
    if f.contains("donald") || stem_low.contains("donald") {
        return "donald".into();
    }
    if f.contains("goofy") || stem_low.contains("goofy") {
        return "goofy".into();
    }
    if f.contains("daisy") || stem_low.contains("daisy") {
        return "daisy".into();
    }
    if f.contains("ortensia") || stem_low.contains("ortensia") {
        return "ortensia".into();
    }
    if f.contains("horace") || stem_low.contains("horace") {
        return "horace".into();
    }
    if f.contains("clarabelle") || stem_low.contains("clarabelle") {
        return "clarabelle".into();
    }
    if f.contains("maddoc") || stem_low.contains("maddoc") {
        return "maddoctor".into();
    }
    if f.contains("hook") || stem_low.contains("hook") {
        return "hook".into();
    }
    if f.contains("spatter") || stem_low.contains("spatter") {
        return "spatter".into();
    }
    if f.contains("beetleworx") || stem_low.contains("beetleworx") {
        return "beetleworx".into();
    }
    if f.contains("blotworx") || stem_low.contains("blotworx") {
        return "blotworx".into();
    }
    if f.contains("sweeper") || stem_low.contains("sweeper") {
        return "sweeper".into();
    }
    if f.contains("slobber") || stem_low.contains("slobber") {
        return "slobber".into();
    }
    if f.contains("bunny") || stem_low.contains("bunny") {
        return "bunny".into();
    }
    if f.contains("pirate") || stem_low.contains("pirate") {
        return "pirate".into();
    }
    f.to_owned()
}

/// Retail world height targets (in Epic Mickey meters, where Mickey ≈ 1.05m).
pub fn retail_target_height(category: &str, family: &str, stem_low: &str) -> f32 {
    if family == "gremlin" || stem_low.contains("gremlin") {
        return 0.78;
    }
    if family == "bunny" || stem_low.contains("bunny") {
        return 0.65;
    }
    if family == "mickey" || family == "oswald" || family == "ortensia" {
        return 1.05;
    }
    if family == "donald" || family == "daisy" || family == "spatter" {
        return 0.96;
    }
    if family == "pete"
        || family == "hook"
        || family == "maddoctor"
        || family == "blotworx"
        || family == "beetleworx"
        || family == "slobber"
        || stem_low.contains("basher")
        || stem_low.contains("tanker")
    {
        return 1.38;
    }
    match category {
        "Gremlins" => 0.78,
        "Mickey" | "Oswald" => 1.05,
        "Enemies" => 1.15,
        "Villains" => 1.35,
        _ => 1.18,
    }
}

/// Returns true if a pak member path points to a sensible playable full-body character NIF
/// (excludes textures, shadow volumes, props, detached boss limbs/tentacles, and physics proxies).
pub fn is_playable_character_nif(path: &str) -> bool {
    let norm = path.replace('\\', "/");
    let low = norm.to_ascii_lowercase();
    if !low.starts_with("characters/") {
        return false;
    }
    if !(low.ends_with(".nif_wii") || low.ends_with(".nif")) {
        return false;
    }
    if low.contains("_tex.") || low.contains("/textures/") || low.contains("/effects/") {
        return false;
    }
    // Real full-body character NIFs live at 3 segments: `characters/<folder>/<model>.nif[_wii]`
    let parts: Vec<&str> = low.split('/').collect();
    if parts.len() != 3 {
        return false;
    }
    let folder = parts[1];
    let file = parts[2];
    let stem = file
        .trim_end_matches(".nif_wii")
        .trim_end_matches(".nif");

    const REJECT_FOLDERS: &[&str] = &[
        "clockworkboss",
        "mechboss",
        "newrideboss",
        "dragonboss",
        "chernabog",
        "shadowblot",
        "blot_tentacle",
        "blottentacle",
        "tentacle",
        "arm",
        "hookbarrel",
        "hooksail",
        "talkingphone",
        "talkingradio",
        "robotarm",
        "oswaldminimal",
        "oswaldremotearm",
        "puddle",
        "fx",
        "props",
    ];
    if REJECT_FOLDERS.iter().any(|r| folder.contains(r)) {
        return false;
    }

    const REJECT_STEMS: &[&str] = &[
        "minimal",
        "puddlephysics",
        "shadow",
        "silhouette",
        "collision",
        "_col",
        "tentacle",
        "leftarm",
        "rightarm",
        "arm_01",
        "cannon",
        "barrel",
        "sail",
        "remote",
        "brush",
        "weapon",
        "projectile",
        "pool",
        "ring",
        "fx_",
        "vfx_",
        "dummy",
        "test",
        "box",
        "sphere",
        "plane",
        "chair",
        "cart_",
        "_boat",
        "_ship",
        "train_",
        "cage",
        "door",
        "head_only",
        "hand_",
    ];
    if REJECT_STEMS.iter().any(|r| stem.contains(r)) {
        return false;
    }
    true
}

fn classify_character(folder_low: &str, stem_low: &str) -> &'static str {
    if folder_low.contains("mickey") || stem_low.contains("mickey") {
        "Mickey"
    } else if folder_low.contains("oswald") || stem_low.contains("oswald") {
        "Oswald"
    } else if folder_low.contains("gremlin") || stem_low.contains("gremlin") {
        "Gremlins"
    } else if [
        "ortensia", "donald", "goofy", "daisy", "clarabelle", "horace", "henrietta",
        "pluto", "minnie", "yensid", "yen_sid", "ian", "moody", "beluga", "smee",
        "rigger", "starkey", "paulie", "laralee", "metairie", "gilda", "abraham", "lincoln",
    ]
    .iter()
    .any(|k| folder_low.contains(k) || stem_low.contains(k))
    {
        "Friends"
    } else if [
        "pete", "maddoc", "mad_doc", "hook", "prescott", "phantom", "blot", "animatronichook",
    ]
    .iter()
    .any(|k| folder_low.contains(k) || stem_low.contains(k))
    {
        "Villains"
    } else if [
        "spatter", "spladoosh", "sweeper", "slobber", "seer", "spinner", "hopper",
        "beetleworx", "blotworx", "crawler", "basher", "tanker", "melee", "ranged",
        "pirate", "ghost", "animatronic", "mech", "drone", "kamikaze",
    ]
    .iter()
    .any(|k| folder_low.contains(k) || stem_low.contains(k))
    {
        "Enemies"
    } else {
        "Wastelanders"
    }
}

pub fn format_character_name(stem: &str) -> String {
    let cleaned = stem
        .replace('_', " ")
        .replace('-', " ");
    let mut words: Vec<String> = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = cleaned.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if c.is_whitespace() {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            continue;
        }
        let prev = if i > 0 { Some(chars[i - 1]) } else { None };
        let next = chars.get(i + 1).copied();
        let split_before = if let Some(p) = prev {
            (p.is_ascii_lowercase() && c.is_ascii_uppercase())
                || (p.is_ascii_alphabetic() && c.is_ascii_digit())
                || (p.is_ascii_digit() && c.is_ascii_alphabetic())
                || (p.is_ascii_uppercase()
                    && c.is_ascii_uppercase()
                    && next.is_some_and(|n| n.is_ascii_lowercase()))
        } else {
            false
        };
        if split_before && !cur.is_empty() {
            words.push(std::mem::take(&mut cur));
        }
        cur.push(c);
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    let formatted: Vec<String> = words
        .into_iter()
        .map(|w| {
            let mut ch = w.chars();
            match ch.next() {
                Some(first) => {
                    let mut s = first.to_uppercase().to_string();
                    s.push_str(&ch.as_str().to_ascii_lowercase());
                    s
                }
                None => String::new(),
            }
        })
        .collect();
    formatted.join(" ")
}

fn pak_priority(pak_name: &str) -> u8 {
    let low = pak_name.to_ascii_lowercase();
    if low.contains("costume") {
        0
    } else if low.contains("_dynamic") || low.contains("global") {
        1
    } else if low.contains("shared") {
        2
    } else {
        3
    }
}

fn consider_ref(slot: &mut Vec<PakMemberRef>, cand: PakMemberRef) {
    if let Some(existing) = slot
        .iter_mut()
        .find(|x| x.member_path.eq_ignore_ascii_case(&cand.member_path))
    {
        if cand.score > existing.score {
            *existing = cand;
        }
        return;
    }
    slot.push(cand);
    slot.sort_by(|a, b| b.score.cmp(&a.score));
    if slot.len() > 8 {
        slot.truncate(8);
    }
}

fn collect_bnk_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_bnk_files(&p, out);
        } else if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("bnk")) {
            out.push(p);
        }
    }
}

/// Scan the `packfiles/*.pak` headers (and `Audio/**/*.bnk`) of any mounted EM1 and/or EM2 roots
/// and return:
/// 1. Deduplicated, sorted catalog of all playable cross-game characters
/// 2. Per-family Havok rigs, curated locomotion clips, and character `.bnk` audio banks
/// 3. Deduplicated, categorized catalog of hundreds of standalone cross-game Sandbox props!
fn scan_owned_characters_with_assets(
    em1_root: Option<&Path>,
    em2_root: Option<&Path>,
) -> (
    Vec<CustomCharacterEntry>,
    HashMap<(CharacterSource, String), FamilyAssets>,
    Vec<CrossGamePropEntry>,
) {
    let mut by_key: BTreeMap<(CharacterSource, String), (u8, CustomCharacterEntry)> = BTreeMap::new();
    let mut family_assets: HashMap<(CharacterSource, String), FamilyAssets> = HashMap::new();
    let mut props_by_key: BTreeMap<(CharacterSource, String), (u8, CrossGamePropEntry)> = BTreeMap::new();

    for (source, root_opt) in [
        (CharacterSource::EpicMickey, em1_root),
        (CharacterSource::PowerOfTwo, em2_root),
    ] {
        let Some(root) = root_opt else { continue };

        // 1. Index loose Audio/*.bnk files for character-owned voices & SFX
        let mut all_bnks = Vec::new();
        for sub in ["Audio", "audio"] {
            let adir = root.join(sub);
            if adir.is_dir() {
                collect_bnk_files(&adir, &mut all_bnks);
                break;
            }
        }

        // 2. Scan packfile headers for character NIFs, Havok rigs, and animation clips
        let pak_dir = root.join("packfiles");
        let Ok(entries) = std::fs::read_dir(&pak_dir) else { continue };
        let mut paks: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("pak")))
            .collect();
        paks.sort();
        for pak_path in paks {
            let pak_name = pak_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            let prio = pak_priority(pak_name);
            let Ok(members) = pack_io::index(&pak_path) else {
                continue;
            };
            for m in members {
                let norm = m.path.replace('\\', "/");
                let low = norm.to_ascii_lowercase();
                if !low.starts_with("characters/") {
                    // Index standalone cross-game Sandbox props from BOTH EM1 & EM2 packfiles!
                    if (low.ends_with(".nif_wii") || low.ends_with(".nif")) && !low.contains("_tex.") {
                        let file_part = norm.rsplit('/').next().unwrap_or("");
                        let stem = file_part
                            .trim_end_matches(".nif_wii")
                            .trim_end_matches(".NIF_WII")
                            .trim_end_matches(".nif")
                            .trim_end_matches(".NIF");
                        let stem_low = stem.to_ascii_lowercase();
                        if let Some(cat) = classify_global_prop(&low, &stem_low) {
                            let pkey = (source, stem_low.clone());
                            if props_by_key.get(&pkey).is_none_or(|(ep, _)| prio < *ep) {
                                let display_name = format_character_name(stem);
                                if display_name.len() >= 3 {
                                    let explosive = stem_low.contains("tnt") || stem_low.contains("bomb") || stem_low.contains("firework") || stem_low.contains("powder");
                                    let breakable = explosive
                                        || stem_low.contains("barrel")
                                        || stem_low.contains("crate")
                                        || stem_low.contains("box")
                                        || stem_low.contains("pot")
                                        || stem_low.contains("vase")
                                        || stem_low.contains("urn")
                                        || stem_low.contains("jar")
                                        || stem_low.contains("chest")
                                        || stem_low.contains("keg");
                                    props_by_key.insert(
                                        pkey,
                                        (
                                            prio,
                                            CrossGamePropEntry {
                                                id: format!("gprop:{}:{}", source.prefix(), low),
                                                display_name,
                                                category: cat,
                                                source,
                                                pak_path: pak_path.clone(),
                                                nif_path: norm,
                                                breakable,
                                                explosive,
                                            },
                                        ),
                                    );
                                }
                            }
                        }
                    }
                    continue;
                }
                let parts: Vec<&str> = low.split('/').collect();
                let folder_low = parts.get(1).copied().unwrap_or_default();
                let file_low = parts.last().copied().unwrap_or_default();

                // Index Havok rigs & animations under `characters/<folder>/...`
                if low.ends_with(".hkx_wii") || low.ends_with(".hkx") {
                    let stem_low = file_low
                        .trim_end_matches(".hkx_wii")
                        .trim_end_matches(".hkx");
                    let fam = family_for_folder(folder_low, stem_low);
                    let entry_ref = family_assets.entry((source, fam.clone())).or_default();

                    if low.contains("_rig_skin")
                        || low.contains("_rig.")
                        || (low.contains("/characters/") && low.contains("rig"))
                    {
                        let mut score = 50 - i32::from(prio) * 5;
                        if low.contains("_rig_skin") {
                            score += 40;
                        }
                        if low.contains("minimal") || low.contains("lod") {
                            score -= 35;
                        }
                        consider_ref(
                            &mut entry_ref.rigs,
                            PakMemberRef {
                                pak_path: pak_path.clone(),
                                member_path: norm.clone(),
                                score,
                            },
                        );
                    } else if !low.contains("behavior")
                        && !low.contains("project")
                        && !low.contains("_rig")
                        && !low.contains("/characters/")
                        && !stem_low.contains("tpose")
                        && !stem_low.contains("t_pose")
                    {
                        let base_score = 40 - i32::from(prio) * 3;
                        let is_bad = stem_low.contains("death")
                            || stem_low.contains("die")
                            || stem_low.contains("jail")
                            || stem_low.contains("cage")
                            || stem_low.contains("sleep")
                            || stem_low.contains("knockdown")
                            || stem_low.contains("cinematic")
                            || stem_low.contains("igc")
                            || stem_low.contains("sit")
                            || stem_low.contains("ledge")
                            || stem_low.contains("hang")
                            || stem_low.contains("stun")
                            || stem_low.contains("drown");
                        let penalty = if is_bad { -40 } else { 0 };

                        consider_ref(
                            &mut entry_ref.fallback_clips,
                            PakMemberRef {
                                pak_path: pak_path.clone(),
                                member_path: norm.clone(),
                                score: base_score + penalty
                                    + if stem_low.contains("idle") { 25 } else { 0 }
                                    + if stem_low.contains("loop") || stem_low.contains("stand") { 12 } else { 0 },
                            },
                        );

                        let is_move_or_combat = stem_low.contains("walk")
                            || stem_low.contains("run")
                            || stem_low.contains("jump")
                            || stem_low.contains("spin")
                            || stem_low.contains("attack")
                            || stem_low.contains("hit");
                        if (stem_low.contains("idle") || stem_low.contains("stand") || stem_low.contains("hover") || stem_low.contains("breathe"))
                            && !is_move_or_combat
                        {
                            let mut s = base_score + penalty + curated_clip_bonus(&fam, AnimSlot::Idle, stem_low);
                            if stem_low.contains("stand") || stem_low.contains("standard") || stem_low.contains("neutral") || stem_low.contains("01") {
                                s += 28;
                            }
                            if stem_low.contains("loop") {
                                s += 18;
                            }
                            if stem_low.contains("emote") || stem_low.contains("talk") || stem_low.contains("alt") {
                                s -= 10;
                            }
                            consider_ref(
                                &mut entry_ref.idle,
                                PakMemberRef {
                                    pak_path: pak_path.clone(),
                                    member_path: norm.clone(),
                                    score: s,
                                },
                            );
                        }
                        if stem_low.contains("walk") || stem_low.contains("loco") || stem_low.contains("move") || stem_low.contains("trot") || stem_low.contains("patrol") || stem_low.contains("fly") {
                            let mut s = base_score + penalty + curated_clip_bonus(&fam, AnimSlot::Walk, stem_low);
                            if stem_low.contains("walk") {
                                s += 30;
                            }
                            if stem_low.contains("loop") || stem_low.contains("fwd") || stem_low.contains("forward") {
                                s += 18;
                            }
                            if stem_low.contains("run") || stem_low.contains("back") || stem_low.contains("strafe") {
                                s -= 10;
                            }
                            consider_ref(
                                &mut entry_ref.walk,
                                PakMemberRef {
                                    pak_path: pak_path.clone(),
                                    member_path: norm.clone(),
                                    score: s,
                                },
                            );
                        }
                        if stem_low.contains("run") || stem_low.contains("sprint") || stem_low.contains("dash") || stem_low.contains("jog") || stem_low.contains("charge") {
                            let mut s = base_score + penalty + curated_clip_bonus(&fam, AnimSlot::Run, stem_low);
                            if stem_low.contains("run") {
                                s += 30;
                            }
                            if stem_low.contains("loop") || stem_low.contains("fwd") || stem_low.contains("forward") {
                                s += 18;
                            }
                            if stem_low.contains("stop") || stem_low.contains("start") || stem_low.contains("skid") {
                                s -= 15;
                            }
                            consider_ref(
                                &mut entry_ref.run,
                                PakMemberRef {
                                    pak_path: pak_path.clone(),
                                    member_path: norm.clone(),
                                    score: s,
                                },
                            );
                        }
                        if stem_low.contains("jump") || stem_low.contains("air") || stem_low.contains("hop") || stem_low.contains("fall") || stem_low.contains("leap") || stem_low.contains("fly") {
                            let mut s = base_score + penalty + curated_clip_bonus(&fam, AnimSlot::Jump, stem_low);
                            if stem_low.contains("jump") {
                                s += 30;
                            }
                            if stem_low.contains("loop") || stem_low.contains("air") || stem_low.contains("apex") {
                                s += 18;
                            }
                            if stem_low.contains("land") {
                                s -= 15;
                            }
                            consider_ref(
                                &mut entry_ref.jump,
                                PakMemberRef {
                                    pak_path: pak_path.clone(),
                                    member_path: norm.clone(),
                                    score: s,
                                },
                            );
                        }
                        if stem_low.contains("spin") || stem_low.contains("attack") || stem_low.contains("swipe") || stem_low.contains("twirl") || stem_low.contains("melee") {
                            let mut s = base_score + penalty + curated_clip_bonus(&fam, AnimSlot::Spin, stem_low);
                            if stem_low.contains("spin") {
                                s += 35;
                            }
                            consider_ref(
                                &mut entry_ref.spin,
                                PakMemberRef {
                                    pak_path: pak_path.clone(),
                                    member_path: norm.clone(),
                                    score: s,
                                },
                            );
                        }
                        if stem_low.contains("emote") || stem_low.contains("talk") || stem_low.contains("cheer") || stem_low.contains("wave") || stem_low.contains("react") {
                            let mut s = base_score + penalty;
                            if stem_low.contains("pos") || stem_low.contains("cheer") || stem_low.contains("wave") {
                                s += 20;
                            }
                            consider_ref(
                                &mut entry_ref.emote,
                                PakMemberRef {
                                    pak_path: pak_path.clone(),
                                    member_path: norm.clone(),
                                    score: s,
                                },
                            );
                        }
                    }
                    continue;
                }

                if !is_playable_character_nif(&norm) {
                    continue;
                }
                let key = (source, low.clone());
                if by_key.get(&key).is_some_and(|(existing_prio, _)| *existing_prio <= prio) {
                    continue;
                }
                let raw_parts: Vec<&str> = norm.split('/').collect();
                let file = raw_parts.get(2).copied().unwrap_or_default();
                let stem = file
                    .trim_end_matches(".nif_wii")
                    .trim_end_matches(".NIF_WII")
                    .trim_end_matches(".nif")
                    .trim_end_matches(".NIF");
                let stem_low = stem.to_ascii_lowercase();
                let display_name = format_character_name(stem);
                let category = classify_character(folder_low, &stem_low);
                let family = family_for_folder(folder_low, &stem_low);
                let id = format!("{}:{}", source.prefix(), low);
                by_key.insert(
                    key,
                    (
                        prio,
                        CustomCharacterEntry {
                            id,
                            display_name,
                            category,
                            source,
                            pak_path: pak_path.clone(),
                            nif_path: norm,
                            family,
                        },
                    ),
                );
            }
        }

        // 3. Match loose `.bnk` sound banks to character families
        for bnk in &all_bnks {
            let bnk_stem = bnk
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            if bnk_stem.is_empty() {
                continue;
            }
            for ((src, fam), assets) in family_assets.iter_mut() {
                if *src != source || fam.len() < 3 {
                    continue;
                }
                if bnk_stem.contains(fam.as_str()) {
                    if !assets.audio_banks.contains(bnk) && assets.audio_banks.len() < 4 {
                        assets.audio_banks.push(bnk.clone());
                    }
                }
            }
            // Also create a family_assets entry if the character had no HKX but DOES have a .bnk
            let bnk_fam = family_for_folder(&bnk_stem, &bnk_stem);
            if bnk_fam.len() >= 3 {
                let fa = family_assets.entry((source, bnk_fam)).or_default();
                if !fa.audio_banks.contains(bnk) && fa.audio_banks.len() < 4 {
                    fa.audio_banks.push(bnk.clone());
                }
            }
        }
    }

    let mut result: Vec<CustomCharacterEntry> = by_key.into_values().map(|(_, e)| e).collect();
    result.sort_by(|a, b| {
        let cat_idx = |c: &str| {
            CHARACTER_CATEGORIES
                .iter()
                .position(|&x| x == c)
                .unwrap_or(99)
        };
        cat_idx(a.category)
            .cmp(&cat_idx(b.category))
            .then_with(|| a.display_name.cmp(&b.display_name))
            .then_with(|| a.source.cmp(&b.source))
    });
    let mut global_props: Vec<CrossGamePropEntry> = props_by_key.into_values().map(|(_, e)| e).collect();
    global_props.sort_by(|a, b| {
        a.category
            .cmp(b.category)
            .then_with(|| a.display_name.cmp(&b.display_name))
            .then_with(|| a.source.cmp(&b.source))
    });
    (result, family_assets, global_props)
}

pub fn scan_owned_characters(
    em1_root: Option<&Path>,
    em2_root: Option<&Path>,
) -> Vec<CustomCharacterEntry> {
    scan_owned_characters_with_assets(em1_root, em2_root).0
}

struct SkinnedBinding {
    draw_idx: usize,
    skin: Arc<Skin>,
    template: Arc<Vec<f32>>,
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    sources: Arc<Vec<u32>>,
    mesh_to_model: [[f32; 4]; 4],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AnimSlot {
    Idle,
    Walk,
    Run,
    Jump,
    Spin,
}

#[derive(Clone)]
struct ActorAnimTracker {
    character_id: String,
    slot: AnimSlot,
    slot_time: f32,
    last_anim_time: f32,
    blend_t: f32,
    prev_bones: Option<Vec<HkxBone>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum CanonicalBone {
    Root,
    Pelvis,
    Spine1,
    Spine2,
    Spine3,
    Neck,
    Head,
    ClavicleL,
    UpperArmL,
    ForearmL,
    HandL,
    ClavicleR,
    UpperArmR,
    ForearmR,
    HandR,
    ThighL,
    ShinL,
    FootL,
    ThighR,
    ShinR,
    FootR,
}

fn classify_bone_role(name: &str) -> Option<CanonicalBone> {
    let l = name.to_ascii_lowercase();
    if l.contains("finger") || l.contains("thumb") || l.contains("eye") || l.contains("brow") || l.contains("mouth") || l.contains("jaw") || l.contains("ear") || l.contains("coat") || l.contains("skirt") || l.contains("ribbon") || l.contains("tail") {
        return None;
    }
    let is_left = l.contains("left") || l.starts_with("l_") || l.ends_with("_l");
    let is_right = l.contains("right") || l.starts_with("r_") || l.ends_with("_r");

    if l == "root" || l == "characterroot" || l == "motionroot" {
        return Some(CanonicalBone::Root);
    }
    if l.contains("pelvis") || l == "hips" || l == "cog" {
        return Some(CanonicalBone::Pelvis);
    }
    if l.contains("spine3") || l.contains("spine03") || l.contains("chest") || l.contains("upperchest") {
        return Some(CanonicalBone::Spine3);
    }
    if l.contains("spine2") || l.contains("spine02") {
        return Some(CanonicalBone::Spine2);
    }
    if l.contains("spine") {
        return Some(CanonicalBone::Spine1);
    }
    if l.contains("neck") {
        return Some(CanonicalBone::Neck);
    }
    if l.contains("head") {
        return Some(CanonicalBone::Head);
    }
    if is_left {
        if l.contains("clav") || l.contains("collar") { return Some(CanonicalBone::ClavicleL); }
        if l.contains("forearm") || l.contains("elbow") || l.contains("lowerarm") { return Some(CanonicalBone::ForearmL); }
        if l.contains("hand") || l.contains("wrist") { return Some(CanonicalBone::HandL); }
        if l.contains("shoulder") || l.contains("upperarm") || l.contains("arm") { return Some(CanonicalBone::UpperArmL); }
        if l.contains("thigh") || l.contains("upperleg") || l.contains("hip") { return Some(CanonicalBone::ThighL); }
        if l.contains("shin") || l.contains("knee") || l.contains("lowerleg") || l.contains("calf") { return Some(CanonicalBone::ShinL); }
        if l.contains("ankle") || l.contains("foot") { return Some(CanonicalBone::FootL); }
    }
    if is_right {
        if l.contains("clav") || l.contains("collar") { return Some(CanonicalBone::ClavicleR); }
        if l.contains("forearm") || l.contains("elbow") || l.contains("lowerarm") { return Some(CanonicalBone::ForearmR); }
        if l.contains("hand") || l.contains("wrist") { return Some(CanonicalBone::HandR); }
        if l.contains("shoulder") || l.contains("upperarm") || l.contains("arm") { return Some(CanonicalBone::UpperArmR); }
        if l.contains("thigh") || l.contains("upperleg") || l.contains("hip") { return Some(CanonicalBone::ThighR); }
        if l.contains("shin") || l.contains("knee") || l.contains("lowerleg") || l.contains("calf") { return Some(CanonicalBone::ShinR); }
        if l.contains("ankle") || l.contains("foot") { return Some(CanonicalBone::FootR); }
    }
    None
}

fn quat_mul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

fn quat_conj(q: [f32; 4]) -> [f32; 4] {
    [-q[0], -q[1], -q[2], q[3]]
}

fn quat_norm(q: [f32; 4]) -> [f32; 4] {
    let len = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if len > 1e-5 {
        [q[0] / len, q[1] / len, q[2] / len, q[3] / len]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}

/// Retarget Mickey's live Havok animation pose onto ANY target character's skeleton by applying
/// per-bone local delta rotations (`target_ref * inv(mickey_ref) * mickey_live`) across matching
/// canonical biped roles while preserving the target character's OWN bone lengths & proportions!
fn retarget_mickey_pose(
    target_ref: &[HkxBone],
    mickey_ref: &[HkxBone],
    mickey_live: &[HkxBone],
) -> Vec<HkxBone> {
    if mickey_ref.len() != mickey_live.len() {
        return target_ref.to_vec();
    }
    let mut mickey_by_role: HashMap<CanonicalBone, usize> = HashMap::new();
    for (idx, b) in mickey_ref.iter().enumerate() {
        if let Some(role) = classify_bone_role(&b.name) {
            mickey_by_role.entry(role).or_insert(idx);
        }
    }
    let mut out = target_ref.to_vec();
    for (t_idx, tb) in out.iter_mut().enumerate() {
        let Some(role) = classify_bone_role(&tb.name) else {
            continue;
        };
        let Some(&m_idx) = mickey_by_role.get(&role) else {
            continue;
        };
        let m_ref_q = quat_norm(mickey_ref[m_idx].local_rotation);
        let m_live_q = quat_norm(mickey_live[m_idx].local_rotation);
        let q_delta = quat_mul(quat_conj(m_ref_q), m_live_q);
        tb.local_rotation = quat_norm(quat_mul(quat_norm(target_ref[t_idx].local_rotation), q_delta));
        // Transfer subtle vertical pelvis bounce proportionally without stretching bone lengths
        if role == CanonicalBone::Pelvis {
            let dy = (mickey_live[m_idx].local_translation[1] - mickey_ref[m_idx].local_translation[1]).clamp(-0.25, 0.25);
            tb.local_translation[1] = target_ref[t_idx].local_translation[1] + dy * 0.75;
        }
    }
    out
}

fn find_right_hand_bone(skeleton: &HkxSkeleton) -> Option<usize> {
    let mut best: Option<(i32, usize)> = None;
    for (idx, b) in skeleton.bones.iter().enumerate() {
        let low = b.name.to_ascii_lowercase();
        let score = if low.contains("paintbrush") || low.contains("brush") {
            100
        } else if (low.contains("hand") || low.contains("wrist"))
            && (low.contains("_r") || low.contains("r_") || low.contains("right") || low.ends_with('r'))
            && !low.contains("finger")
            && !low.contains("thumb")
        {
            85
        } else if (low.contains("weapon") || low.contains("prop") || low.contains("attach"))
            && (low.contains("_r") || low.contains("right"))
        {
            75
        } else if low.contains("hand") && !low.contains("_l") && !low.contains("left") && !low.contains("finger") {
            50
        } else {
            continue;
        };
        if best.is_none_or(|(s, _)| score > s) {
            best = Some((score, idx));
        }
    }
    best.map(|(_, idx)| idx)
}

fn blend_bones(a: &[HkxBone], b: &[HkxBone], t: f32) -> Vec<HkxBone> {
    if a.len() != b.len() {
        return b.to_vec();
    }
    let w = t.clamp(0.0, 1.0);
    let inv = 1.0 - w;
    a.iter()
        .zip(b.iter())
        .map(|(ba, bb)| {
            let mut out = bb.clone();
            for k in 0..3 {
                out.local_translation[k] = ba.local_translation[k] * inv + bb.local_translation[k] * w;
                out.local_scale[k] = ba.local_scale[k] * inv + bb.local_scale[k] * w;
            }
            let qa = ba.local_rotation;
            let mut qb = bb.local_rotation;
            let dot = qa[0] * qb[0] + qa[1] * qb[1] + qa[2] * qb[2] + qa[3] * qb[3];
            if dot < 0.0 {
                qb = [-qb[0], -qb[1], -qb[2], -qb[3]];
            }
            let mut q = [
                qa[0] * inv + qb[0] * w,
                qa[1] * inv + qb[1] * w,
                qa[2] * inv + qb[2] * w,
                qa[3] * inv + qb[3] * w,
            ];
            let len = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
            if len > 1e-5 {
                for c in &mut q {
                    *c /= len;
                }
            } else {
                q = [0.0, 0.0, 0.0, 1.0];
            }
            out.local_rotation = q;
            out
        })
        .collect()
}

struct LoadedHavokRig {
    skeleton: HkxSkeleton,
    right_hand_bone: Option<usize>,
    idle: Option<HavokClip>,
    walk: Option<HavokClip>,
    run: Option<HavokClip>,
    jump: Option<HavokClip>,
    spin: Option<HavokClip>,
    emote: Option<HavokClip>,
    /// Natural locomotion cycle speeds (m/s) derived from retail height & clip duration
    /// so footsteps line up accurately with actual ground velocity.
    natural_walk_speed: f32,
    natural_run_speed: f32,
    bindings: Vec<SkinnedBinding>,
}

impl LoadedHavokRig {
    fn choose_slot(prev_slot: Option<AnimSlot>, speed: f32, grounded: bool, spinning: bool) -> AnimSlot {
        if spinning {
            AnimSlot::Spin
        } else if !grounded {
            AnimSlot::Jump
        } else {
            // Hysteresis prevents flickering between Idle/Walk/Run right at threshold boundaries
            let run_thresh = if prev_slot == Some(AnimSlot::Run) { 3.1 } else { 3.7 };
            let walk_thresh = if matches!(prev_slot, Some(AnimSlot::Walk | AnimSlot::Run)) {
                0.16
            } else {
                0.28
            };
            if speed > run_thresh {
                AnimSlot::Run
            } else if speed > walk_thresh {
                AnimSlot::Walk
            } else {
                AnimSlot::Idle
            }
        }
    }

    fn clip_for_slot(&self, slot: AnimSlot) -> Option<&HavokClip> {
        match slot {
            AnimSlot::Spin => self
                .spin
                .as_ref()
                .or(self.emote.as_ref())
                .or(self.run.as_ref())
                .or(self.walk.as_ref())
                .or(self.idle.as_ref()),
            AnimSlot::Jump => self
                .jump
                .as_ref()
                .or(self.run.as_ref())
                .or(self.walk.as_ref())
                .or(self.idle.as_ref()),
            AnimSlot::Run => self
                .run
                .as_ref()
                .or(self.walk.as_ref())
                .or(self.idle.as_ref()),
            AnimSlot::Walk => self
                .walk
                .as_ref()
                .or(self.run.as_ref())
                .or(self.idle.as_ref()),
            AnimSlot::Idle => self
                .idle
                .as_ref()
                .or(self.emote.as_ref())
                .or(self.walk.as_ref())
                .or(self.run.as_ref())
                .or(self.jump.as_ref())
                .or(self.spin.as_ref()),
        }
    }

    fn has_native_clip_for_slot(&self, slot: AnimSlot) -> bool {
        match slot {
            AnimSlot::Idle => self.idle.is_some(),
            AnimSlot::Walk => self.walk.is_some(),
            AnimSlot::Run => self.run.is_some() || self.walk.is_some(),
            AnimSlot::Jump => self.jump.is_some(),
            AnimSlot::Spin => self.spin.is_some(),
        }
    }

    /// Deform all skinned submeshes and return `Some((right_hand_model_matrix_opt, used_native_or_retargeted, slot_elapsed))`.
    #[allow(clippy::too_many_arguments)]
    fn deform_draws_ext(
        &self,
        character_id: &str,
        speed: f32,
        grounded: bool,
        spinning: bool,
        anim_time: f32,
        live_player_pose: Option<&[HkxBone]>,
        mickey_ref_bones: Option<&[HkxBone]>,
        tracker: Option<&mut ActorAnimTracker>,
        draws: &mut [GpuDrawCommand],
    ) -> Option<(Option<[f32; 16]>, bool, f32)> {
        if self.bindings.is_empty() {
            return None;
        }
        let prev_slot = tracker.as_ref().map(|t| t.slot);
        let slot = Self::choose_slot(prev_slot, speed, grounded, spinning);
        // 1. Exact Mickey skeleton match (e.g. EM1 Mickey costumes): drive 100% natively from Mickey's live Havok graph!
        let (bones, used_full_rig, slot_elapsed) = if let Some(live) = live_player_pose {
            if live.len() == self.skeleton.bones.len() {
                (live.to_vec(), true, anim_time)
            } else {
                self.sample_own_or_retargeted_bones(
                    character_id,
                    slot,
                    speed,
                    anim_time,
                    Some(live),
                    mickey_ref_bones,
                    tracker,
                )
            }
        } else {
            self.sample_own_or_retargeted_bones(character_id, slot, speed, anim_time, None, None, tracker)
        };

        let model_pose = skin::model_pose(&bones, &[]).ok()?;
        let hand_mat = self
            .right_hand_bone
            .and_then(|bi| model_pose.get(bi).copied());
        let mut any_ok = false;
        for b in &self.bindings {
            let Ok(palette) = skin::palette_from_model_pose(&b.skin, &model_pose) else {
                continue;
            };
            let Ok((verts, min, max)) = skin::render_skinned_pose(
                &b.skin,
                &palette,
                &b.template,
                &b.positions,
                &b.normals,
                &b.sources,
                b.mesh_to_model,
            ) else {
                continue;
            };
            if let Some(d) = draws.get_mut(b.draw_idx) {
                d.v_data = Arc::new(verts);
                d.aabb_min = min;
                d.aabb_max = max;
                any_ok = true;
            }
        }
        any_ok.then_some((hand_mat, used_full_rig, slot_elapsed))
    }

    #[allow(clippy::too_many_arguments)]
    fn sample_own_or_retargeted_bones(
        &self,
        character_id: &str,
        slot: AnimSlot,
        speed: f32,
        anim_time: f32,
        mickey_live: Option<&[HkxBone]>,
        mickey_ref: Option<&[HkxBone]>,
        tracker: Option<&mut ActorAnimTracker>,
    ) -> (Vec<HkxBone>, bool, f32) {
        // Scale walk/run cycle playback speed proportionally to actual horizontal speed
        // relative to this character's natural stride speed (derived from height & clip duration),
        // so footsteps match movement velocity instead of ice-skating or running in place!
        let rate = match slot {
            AnimSlot::Walk => (speed / self.natural_walk_speed.max(0.8)).clamp(0.35, 2.65),
            AnimSlot::Run => {
                // If this character falls back to a walk clip while running, speed it up proportionally!
                let nat = if self.run.is_some() {
                    self.natural_run_speed
                } else {
                    self.natural_walk_speed
                };
                (speed / nat.max(1.0)).clamp(0.55, 2.85)
            }
            _ => 1.0,
        };
        let has_native = self.has_native_clip_for_slot(slot);
        let can_retarget = mickey_live.is_some() && mickey_ref.is_some();

        let sample_at = |s: AnimSlot, t_in: f32| -> Vec<HkxBone> {
            // Priority 1: Character's OWN authentic retail clip for this action!
            if self.has_native_clip_for_slot(s) {
                if let Some(clip) = self.clip_for_slot(s) {
                    let dur = clip.info.duration.max(0.05);
                    let t = match s {
                        AnimSlot::Jump | AnimSlot::Spin => t_in.min(dur - 0.001).max(0.0),
                        _ => t_in.rem_euclid(dur),
                    };
                    if let Ok(b) = clip.sample_bones(&self.skeleton, t) {
                        return b;
                    }
                }
            }
            // Priority 2: Retarget Mickey's REAL LIVE Havok pose onto this character's skeleton!
            if let (Some(ml), Some(mr)) = (mickey_live, mickey_ref) {
                return retarget_mickey_pose(&self.skeleton.bones, mr, ml);
            }
            // Priority 3: Fallback clip (e.g. for spawned NPCs without a live Mickey pose)
            if let Some(clip) = self.clip_for_slot(s) {
                let dur = clip.info.duration.max(0.05);
                let t = t_in.rem_euclid(dur);
                if let Ok(b) = clip.sample_bones(&self.skeleton, t) {
                    return b;
                }
            }
            self.skeleton.bones.clone()
        };

        let animated_well = has_native || can_retarget;
        if let Some(tr) = tracker {
            let dt = (anim_time - tr.last_anim_time).clamp(0.0, 0.1);
            tr.last_anim_time = anim_time;
            if tr.character_id != character_id {
                tr.character_id = character_id.to_owned();
                tr.slot = slot;
                tr.slot_time = 0.0;
                tr.blend_t = 1.0;
                tr.prev_bones = None;
            } else if tr.slot != slot {
                let prev = sample_at(tr.slot, tr.slot_time);
                tr.prev_bones = Some(prev);
                tr.slot = slot;
                tr.slot_time = 0.0;
                tr.blend_t = 0.0;
            } else {
                tr.slot_time += dt * rate;
                tr.blend_t = (tr.blend_t + dt / 0.14).min(1.0);
            }
            let cur = sample_at(slot, tr.slot_time);
            let final_bones = if tr.blend_t < 0.99 {
                if let Some(prev) = tr.prev_bones.as_deref() {
                    blend_bones(prev, &cur, tr.blend_t)
                } else {
                    cur
                }
            } else {
                cur
            };
            (final_bones, animated_well, tr.slot_time)
        } else {
            (sample_at(slot, anim_time * rate), animated_well, anim_time)
        }
    }

    fn deform_draws(&self, speed: f32, grounded: bool, spinning: bool, anim_time: f32, draws: &mut [GpuDrawCommand]) -> bool {
        self.deform_draws_ext("", speed, grounded, spinning, anim_time, None, None, None, draws)
            .is_some()
    }
}

pub struct LoadedCharacterMesh {
    pub draws: Vec<GpuDrawCommand>,
    pub ground_offset_y: f32,
    pub scale: f32,
    pub z_up_fix: bool,
    pub has_havok_anims: bool,
    havok: Option<LoadedHavokRig>,
    pub audio_banks: Vec<PathBuf>,
    pub source: CharacterSource,
    /// Pre-deformed idle pose draws used for crisp non-T-posing 3D thumbnails.
    pub preview_draws: Vec<GpuDrawCommand>,
}

#[derive(Clone)]
struct DecodedCharacterSound {
    samples: Arc<[i16]>,
    rate: u32,
}

#[derive(Default)]
struct CharacterAudioState {
    /// Background-loaded PCM clips per character family key.
    clips: HashMap<String, Vec<DecodedCharacterSound>>,
    loading: std::collections::HashSet<String>,
}

/// On-demand cached loader, Havok animator, audio player, and thumbnail renderer
/// for cross-game Custom Characters in both EM1 and EM2.
pub struct CustomCharacterModelCache {
    pub catalog: Vec<CustomCharacterEntry>,
    pub global_props: Vec<CrossGamePropEntry>,
    pub scanned_em1: Option<PathBuf>,
    pub scanned_em2: Option<PathBuf>,
    family_assets: HashMap<(CharacterSource, String), FamilyAssets>,
    loaded: HashMap<String, Option<Arc<LoadedCharacterMesh>>>,
    loaded_global_props: HashMap<String, Option<Arc<super::game_modes::WorldPropTemplate>>>,
    audio_state: Arc<Mutex<CharacterAudioState>>,
    audio_output: AudioOutput,
    last_cue_at: HashMap<String, Instant>,
    cue_counter: usize,
    anim_trackers: HashMap<u64, ActorAnimTracker>,
}

impl Default for CustomCharacterModelCache {
    fn default() -> Self {
        Self {
            catalog: Vec::new(),
            global_props: Vec::new(),
            scanned_em1: None,
            scanned_em2: None,
            family_assets: HashMap::new(),
            loaded: HashMap::new(),
            loaded_global_props: HashMap::new(),
            audio_state: Arc::new(Mutex::new(CharacterAudioState::default())),
            audio_output: AudioOutput::default(),
            last_cue_at: HashMap::new(),
            cue_counter: 0,
            anim_trackers: HashMap::new(),
        }
    }
}

impl CustomCharacterModelCache {
    pub fn ensure_catalog(&mut self, em1_root: Option<&Path>, em2_root: Option<&Path>) {
        let e1 = em1_root.map(Path::to_path_buf);
        let e2 = em2_root.map(Path::to_path_buf);
        if self.scanned_em1 == e1 && self.scanned_em2 == e2 && !self.catalog.is_empty() {
            return;
        }
        self.scanned_em1 = e1;
        self.scanned_em2 = e2;
        let (catalog, assets, global_props) = scan_owned_characters_with_assets(em1_root, em2_root);
        self.catalog = catalog;
        self.family_assets = assets;
        self.global_props = global_props;
    }

    pub fn get_or_load_global_prop(
        &mut self,
        prop_id: &str,
    ) -> Option<Arc<super::game_modes::WorldPropTemplate>> {
        let key = prop_id.to_ascii_lowercase();
        if let Some(cached) = self.loaded_global_props.get(&key) {
            return cached.clone();
        }
        let entry = self
            .global_props
            .iter()
            .find(|p| p.id.eq_ignore_ascii_case(&key))
            .cloned()?;
        let loaded = load_global_prop_from_pak(&entry).ok().map(Arc::new);
        self.loaded_global_props.insert(key, loaded.clone());
        loaded
    }

    pub fn display_name_for<'a>(&'a self, character_id: &'a str) -> &'a str {
        if character_id.is_empty() {
            return "Mickey (Default)";
        }
        self.catalog
            .iter()
            .find(|c| c.id.eq_ignore_ascii_case(character_id))
            .map(|c| c.display_name.as_str())
            .unwrap_or(character_id)
    }

    pub fn get_or_load(&mut self, character_id: &str) -> Option<Arc<LoadedCharacterMesh>> {
        if character_id.is_empty() {
            return None;
        }
        let key = character_id.to_ascii_lowercase();
        if let Some(cached) = self.loaded.get(&key) {
            return cached.clone();
        }
        let entry = self
            .catalog
            .iter()
            .find(|c| c.id.eq_ignore_ascii_case(&key))
            .cloned()?;
        let fam_assets = self
            .family_assets
            .get(&(entry.source, entry.family.clone()))
            .cloned()
            .unwrap_or_default();
        let loaded = load_character_from_pak(&entry, &fam_assets).ok().map(Arc::new);
        if let Some(ref mesh) = loaded {
            self.kickoff_audio_load(&entry.family, mesh.source, &mesh.audio_banks);
        }
        self.loaded.insert(key, loaded.clone());
        loaded
    }

    /// Background-decode up to 6 short PCM vocal/SFX clips from a character's own `.bnk` file(s).
    fn kickoff_audio_load(&self, family: &str, source: CharacterSource, banks: &[PathBuf]) {
        if banks.is_empty() {
            return;
        }
        let key = format!("{}:{}", source.prefix(), family);
        {
            let Ok(mut st) = self.audio_state.lock() else { return };
            if st.loading.contains(&key) || st.clips.contains_key(&key) {
                return;
            }
            st.loading.insert(key.clone());
        }
        let banks_owned = banks.to_vec();
        let state = self.audio_state.clone();
        let format = match source {
            CharacterSource::EpicMickey => BankFormat::Wii46,
            CharacterSource::PowerOfTwo => BankFormat::Pc72,
        };
        let _ = std::thread::Builder::new()
            .name(format!("char-audio-{family}"))
            .spawn(move || {
                let mut decoded = Vec::new();
                'banks: for bnk_path in banks_owned {
                    let Ok(bytes) = std::fs::read(&bnk_path) else {
                        continue;
                    };
                    let Ok(bank) = FramedBank::parse(&bytes, format) else {
                        continue;
                    };
                    // Pick up to 6 short embedded sounds (skip long music tracks > 400KB)
                    let mut subsong_idx = 0u32;
                    for media in &bank.media {
                        subsong_idx += 1;
                        if media.bytes.is_empty() || media.bytes.len() > 380_000 {
                            continue;
                        }
                        let src = AudioSource {
                            bank: bnk_path.clone(),
                            subsong: subsong_idx,
                            media_id: media.id,
                        };
                        let Ok(mut dec) = AudioDecoder::open(&src) else {
                            continue;
                        };
                        // Skip tracks longer than 3.5 seconds so cues stay snappy
                        if dec.info.rate == 0 || dec.info.frames > u64::from(dec.info.rate) * 4 {
                            continue;
                        }
                        let mut pcm = Vec::new();
                        while let Ok(Some(chunk)) = dec.read_chunk() {
                            if dec.info.channels >= 2 {
                                for pair in chunk.chunks_exact(dec.info.channels as usize) {
                                    pcm.push(pair[0]);
                                }
                            } else {
                                pcm.extend_from_slice(&chunk);
                            }
                            if pcm.len() > (dec.info.rate as usize) * 4 {
                                break;
                            }
                        }
                        if pcm.len() >= 512 {
                            decoded.push(DecodedCharacterSound {
                                samples: Arc::from(pcm),
                                rate: dec.info.rate,
                            });
                        }
                        if decoded.len() >= 6 {
                            break 'banks;
                        }
                    }
                }
                if let Ok(mut st) = state.lock() {
                    st.loading.remove(&key);
                    st.clips.insert(key, decoded);
                }
            });
    }

    /// Play an authentic sound from this character's own `.bnk` audio bank (if mounted & decoded).
    pub fn play_character_cue(&mut self, character_id: &str, cue: CharacterAudioCue) {
        if character_id.is_empty() {
            return;
        }
        let Some(entry) = self
            .catalog
            .iter()
            .find(|c| c.id.eq_ignore_ascii_case(character_id))
            .cloned()
        else {
            return;
        };
        let key = format!("{}:{}", entry.source.prefix(), entry.family);
        let min_gap = match cue {
            CharacterAudioCue::Step => 0.34,
            CharacterAudioCue::Jump => 0.45,
            CharacterAudioCue::Spin => 0.55,
            CharacterAudioCue::Emote => 0.85,
            CharacterAudioCue::Spawn => 0.35,
        };
        let now = Instant::now();
        if self
            .last_cue_at
            .get(&key)
            .is_some_and(|t| now.duration_since(*t).as_secs_f32() < min_gap)
        {
            return;
        }
        // Make sure the bank is queued for decode
        if let Some(fa) = self.family_assets.get(&(entry.source, entry.family.clone())) {
            let banks = fa.audio_banks.clone();
            self.kickoff_audio_load(&entry.family, entry.source, &banks);
        }
        let chosen = {
            let Ok(st) = self.audio_state.lock() else { return };
            let Some(list) = st.clips.get(&key) else { return };
            if list.is_empty() {
                return;
            }
            let idx = (self.cue_counter + match cue {
                CharacterAudioCue::Spawn => 0,
                CharacterAudioCue::Jump => 1,
                CharacterAudioCue::Spin => 2,
                CharacterAudioCue::Emote => 3,
                CharacterAudioCue::Step => 4,
            }) % list.len();
            list[idx].clone()
        };
        self.cue_counter = self.cue_counter.wrapping_add(1);
        self.last_cue_at.insert(key, now);

        let gain_db = match cue {
            CharacterAudioCue::Step => -10.0,
            _ => -4.0,
        };
        let clip = AudioClip {
            samples: chosen.samples,
            rate: chosen.rate,
            sound: self.cue_counter as u32,
            gain_db,
            channel_gains: [1.0, 1.0, 0.0, 0.0],
            maximum_instances: 0,
            lineage: Arc::from([]),
            pitch_ratio: 1.0,
            low_pass: 0.0,
            pitch_cents: 0.0,
            random_ranges: Arc::from([]),
            pitch_controls: Arc::from([]),
            spatial: None,
            admission: None,
            layout: None,
            signal: AudioSignal::Pcm,
            source_passes: 0,
        };
        let _ = self.audio_output.start(&clip);
    }

    /// Append a custom character's 3D meshes at `(pos, yaw)` with real Havok skeletal animations,
    /// smooth SLERP cross-fading between locomotion states, live Mickey-rig pass-through when compatible,
    /// and returns `Some(right_hand_world_matrix_opt)` so the Magic Brush attaches directly to the
    /// character's OWN hand (never floating in midair!).
    #[allow(clippy::too_many_arguments)]
    pub fn append_character_draws_with_pose(
        &mut self,
        actor_key: u64,
        character_id: &str,
        pos: [f32; 3],
        yaw: f32,
        speed: f32,
        grounded: bool,
        spinning: bool,
        anim_time: f32,
        scale_mul: f32,
        live_player_pose: Option<&[HkxBone]>,
        mickey_ref_bones: Option<&[HkxBone]>,
        out_draws: &mut Vec<GpuDrawCommand>,
    ) -> Option<Option<[f32; 16]>> {
        let model = self.get_or_load(character_id)?;

        let mut draws = model.draws.clone();
        let tracker = self.anim_trackers.entry(actor_key).or_insert_with(|| ActorAnimTracker {
            character_id: character_id.to_owned(),
            slot: AnimSlot::Idle,
            slot_time: 0.0,
            last_anim_time: anim_time,
            blend_t: 1.0,
            prev_bones: None,
        });

        let (skinned_ok, has_dedicated_loco, hand_model_mat, slot_elapsed) = match model.havok.as_ref() {
            Some(h) => {
                if let Some((hand_m, animated_well, sl_t)) = h.deform_draws_ext(
                    character_id,
                    speed,
                    grounded,
                    spinning,
                    anim_time,
                    live_player_pose,
                    mickey_ref_bones,
                    Some(tracker),
                    &mut draws,
                ) {
                    (true, animated_well, hand_m, sl_t)
                } else {
                    (false, false, None, 0.0)
                }
            }
            None => (false, false, None, 0.0),
        };

        // Add subtle stride bob/lean ONLY if a character has no dedicated locomotion clip;
        // NEVER spin in place continuously — only perform a single clean 360° whirl during an actual Spin Attack!
        let (stride_bob, lean, stretch_y) = if skinned_ok && has_dedicated_loco {
            (0.0, 0.0, 1.0)
        } else {
            let phase = anim_time * (5.5 + speed * 1.4);
            let bob = if grounded && speed > 0.25 {
                phase.sin().abs() * (0.04 + (speed * 0.012).min(0.07))
            } else {
                0.0
            };
            let ln = if grounded && speed > 0.3 {
                (speed * 0.028).min(0.14)
            } else if !grounded {
                -0.06
            } else {
                0.0
            };
            (bob, ln, if !grounded { 1.04 } else { 1.0 })
        };

        let spin_angle = if spinning && !(skinned_ok && has_dedicated_loco) {
            ((slot_elapsed / 0.38).clamp(0.0, 1.0)) * std::f32::consts::TAU
        } else {
            0.0
        };
        let final_yaw = yaw + spin_angle;
        let sx = model.scale * scale_mul;
        let sy = sx * stretch_y;
        let sz = sx;
        let (syaw, cyaw) = final_yaw.sin_cos();
        let (sp, cp) = lean.sin_cos();
        let ty = pos[1] + model.ground_offset_y * sy + stride_bob;

        let world_mat = [
            cyaw * sx,
            0.0,
            -syaw * sx,
            0.0,
            syaw * sp * sy,
            cp * sy,
            cyaw * sp * sy,
            0.0,
            syaw * cp * sz,
            -sp * sz,
            cyaw * cp * sz,
            0.0,
            pos[0],
            ty,
            pos[2],
            1.0,
        ];

        let mat = if model.z_up_fix && !skinned_ok {
            let rot_x = [
                1.0, 0.0, 0.0, 0.0,
                0.0, 0.0, -1.0, 0.0,
                0.0, 1.0, 0.0, 0.0,
                0.0, 0.0, 0.0, 1.0,
            ];
            mat4_mul(&world_mat, &rot_x)
        } else {
            world_mat
        };

        for mut d in draws {
            d.trans_mat = mat;
            out_draws.push(d);
        }
        let hand_world = hand_model_mat.map(|hm| mat4_mul(&mat, &hm));
        Some(hand_world)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn append_character_draws(
        &mut self,
        character_id: &str,
        pos: [f32; 3],
        yaw: f32,
        speed: f32,
        grounded: bool,
        spinning: bool,
        anim_time: f32,
        scale_mul: f32,
        out_draws: &mut Vec<GpuDrawCommand>,
    ) -> bool {
        self.append_character_draws_with_pose(
            0xFFFF_0000,
            character_id,
            pos,
            yaw,
            speed,
            grounded,
            spinning,
            anim_time,
            scale_mul,
            None,
            None,
            out_draws,
        )
        .is_some()
    }
}

fn load_global_prop_from_pak(
    entry: &CrossGamePropEntry,
) -> anyhow::Result<super::game_modes::WorldPropTemplate> {
    let members = pack_io::index(&entry.pak_path)?;
    let mut file = std::fs::File::open(&entry.pak_path)?;
    let target_low = entry.nif_path.replace('\\', "/").to_ascii_lowercase();
    let nif_member = members
        .iter()
        .find(|m| m.path.replace('\\', "/").eq_ignore_ascii_case(&target_low))
        .ok_or_else(|| anyhow::anyhow!("Prop NIF {} not found", entry.nif_path))?;
    let nif_bytes = nif_member.read_from(&mut file)?;
    let nif = NifFile::load_bytes(&nif_bytes).map_err(anyhow::Error::msg)?;
    let scene = build_cached_scene(&nif);
    if scene.submeshes.is_empty() {
        anyhow::bail!("Prop NIF {} has no submeshes", entry.nif_path);
    }

    let mut tex_by_path: HashMap<String, usize> = HashMap::new();
    let mut tex_by_stem: HashMap<String, usize> = HashMap::new();
    for (idx, m) in members.iter().enumerate() {
        let low = m.path.replace('\\', "/").to_ascii_lowercase();
        if low.contains("tex") || low.ends_with(".dds") || low.ends_with(".tga") || low.ends_with(".png") {
            let stem = low
                .rsplit('/')
                .next()
                .unwrap_or(&low)
                .trim_end_matches(".nif_wii")
                .trim_end_matches(".nif")
                .trim_end_matches(".dds")
                .trim_end_matches(".tga")
                .trim_end_matches(".png")
                .trim_end_matches("_tex")
                .to_owned();
            tex_by_path.insert(low, idx);
            tex_by_stem.entry(stem).or_insert(idx);
        }
    }

    let mut decoded_cache: HashMap<usize, Option<(Arc<Vec<u8>>, u32, u32)>> = HashMap::new();
    let mut raw_draws = Vec::new();
    let mut bmin = [f32::INFINITY; 3];
    let mut bmax = [f32::NEG_INFINITY; 3];

    for sub in scene.submeshes {
        if sub.indices.is_empty() || sub.v_data.is_empty() {
            continue;
        }
        let mut smin = [f32::INFINITY; 3];
        let mut smax = [f32::NEG_INFINITY; 3];
        for v in sub.v_data.chunks_exact(12) {
            if v[0].is_finite() && v[1].is_finite() && v[2].is_finite() {
                for k in 0..3 {
                    smin[k] = smin[k].min(v[k]);
                    smax[k] = smax[k].max(v[k]);
                }
            }
        }
        if !smin[0].is_finite() {
            continue;
        }
        for k in 0..3 {
            bmin[k] = bmin[k].min(smin[k]);
            bmax[k] = bmax[k].max(smax[k]);
        }
        let tex_hint = sub
            .texture_name
            .as_deref()
            .or_else(|| sub.material.textures.first().map(|t| t.path.as_str()));
        let tex_bytes = tex_hint.and_then(|hint| {
            let clean = hint.replace('\\', "/").trim_start_matches('/').to_ascii_lowercase();
            let stem = clean
                .rsplit('/')
                .next()
                .unwrap_or(&clean)
                .trim_end_matches(".nif_wii")
                .trim_end_matches(".nif")
                .trim_end_matches(".dds")
                .trim_end_matches(".tga")
                .trim_end_matches(".png")
                .trim_end_matches("_tex");
            let member_idx = tex_by_path
                .get(&clean)
                .or_else(|| tex_by_path.get(&format!("{clean}_wii")))
                .or_else(|| tex_by_stem.get(stem))
                .copied()?;
            let entry_ref = decoded_cache.entry(member_idx).or_insert_with(|| {
                let raw = members[member_idx].read_from(&mut file).ok()?;
                let (rgba, w, h) = decode_image_bytes(&raw)?;
                Some((Arc::new(rgba), w, h))
            });
            entry_ref.clone()
        });
        raw_draws.push((sub.v_data, sub.indices, tex_bytes));
    }

    if raw_draws.is_empty() || !bmin[0].is_finite() {
        anyhow::bail!("Prop NIF {} had no valid geometry", entry.nif_path);
    }

    let raw_sx = (bmax[0] - bmin[0]).abs().max(0.05);
    let raw_sy = (bmax[1] - bmin[1]).abs().max(0.05);
    let raw_sz = (bmax[2] - bmin[2]).abs().max(0.05);
    let raw_max = raw_sx.max(raw_sy).max(raw_sz);
    // Normalize centimeter/oversized standalone NIFs cleanly to playable prop meters (0.4m..3.6m)
    let unit_scale = if raw_max > 6.0 {
        (2.0 / raw_max).clamp(0.005, 1.0)
    } else if raw_max < 0.25 {
        (0.75 / raw_max).min(6.0)
    } else {
        1.0
    };
    let cx = (bmin[0] + bmax[0]) * 0.5;
    let base_y = bmin[1];
    let cz = (bmin[2] + bmax[2]) * 0.5;

    let mut draws = Vec::with_capacity(raw_draws.len());
    for (vd, indices, tex_bytes) in raw_draws {
        let mut centered = Vec::with_capacity(vd.len());
        let mut lmin = [f32::INFINITY; 3];
        let mut lmax = [f32::NEG_INFINITY; 3];
        for v in vd.chunks_exact(12) {
            let x = (v[0] - cx) * unit_scale;
            let y = (v[1] - base_y) * unit_scale;
            let z = (v[2] - cz) * unit_scale;
            lmin[0] = lmin[0].min(x); lmin[1] = lmin[1].min(y); lmin[2] = lmin[2].min(z);
            lmax[0] = lmax[0].max(x); lmax[1] = lmax[1].max(y); lmax[2] = lmax[2].max(z);
            centered.extend_from_slice(&[x, y, z, v[3], v[4], v[5], v[6], v[7], v[8], v[9], v[10], v[11]]);
        }
        draws.push(GpuDrawCommand {
            shader_time: None,
            source_attributes: None,
            projected_shadow: false,
            skybox: false,
            force_scene_visible: true,
            extra_uvs: None,
            projection_bound: None,
            material_registers: None,
            shader_uv_transforms: None,
            material_indirect: None,
            material_images: Arc::new(Vec::new()),
            baked: false,
            baked_error: None,
            preview: None,
            uv_transform: None,
            material: None,
            sampler: crate::render_support::viewport3d::TextureSampler::default(),
            v_data: Arc::new(centered),
            indices,
            trans_mat: [1.,0.,0.,0., 0.,1.,0.,0., 0.,0.,1.,0., 0.,0.,0.,1.],
            color: [1.0, 1.0, 1.0, 1.0],
            tex_bytes,
            aabb_min: lmin,
            aabb_max: lmax,
            light_group: Arc::from(""),
        });
    }

    let sx = raw_sx * unit_scale;
    let sy = raw_sy * unit_scale;
    let sz = raw_sz * unit_scale;
    Ok(super::game_modes::WorldPropTemplate {
        prop_id: 0,
        name: entry.display_name.clone(),
        draws,
        half_extents: [(sx * 0.5).max(0.18), (sy * 0.5).max(0.18), (sz * 0.5).max(0.18)],
        height: sy,
        max_dim: sx.max(sy).max(sz),
        breakable: entry.breakable,
        explosive: entry.explosive,
    })
}

fn mat4_mul(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
    let mut out = [0.0f32; 16];
    for col in 0..4 {
        for row in 0..4 {
            out[col * 4 + row] = (0..4)
                .map(|k| a[k * 4 + row] * b[col * 4 + k])
                .sum();
        }
    }
    out
}

fn read_member_from_pak(r: &PakMemberRef) -> Option<Vec<u8>> {
    let members = pack_io::index(&r.pak_path).ok()?;
    let mut file = std::fs::File::open(&r.pak_path).ok()?;
    let target = r.member_path.replace('\\', "/").to_ascii_lowercase();
    let m = members
        .iter()
        .find(|m| m.path.replace('\\', "/").eq_ignore_ascii_case(&target))?;
    m.read_from(&mut file).ok()
}

fn load_first_working_clip(candidates: &[PakMemberRef], bone_count: usize) -> Option<HavokClip> {
    for r in candidates {
        let Some(bytes) = read_member_from_pak(r) else {
            continue;
        };
        if let Ok(clip) = HavokClip::load(&bytes, bone_count)
            .or_else(|_| HavokClip::load_split(&bytes, bone_count))
        {
            if clip.info.duration > 0.06 {
                return Some(clip);
            }
        }
    }
    None
}

fn robust_bounds_y(draws: &[GpuDrawCommand]) -> (f32, f32, f32, f32) {
    let mut ys = Vec::new();
    let mut zs = Vec::new();
    for d in draws {
        for v in d.v_data.chunks_exact(12) {
            if v[0].is_finite() && v[1].is_finite() && v[2].is_finite() {
                // Skip exact origin placeholder vertices that collapse AABBs
                if v[0].abs() < 1e-5 && v[1].abs() < 1e-5 && v[2].abs() < 1e-5 {
                    continue;
                }
                ys.push(v[1]);
                zs.push(v[2]);
            }
        }
    }
    if ys.len() < 6 {
        return (0.0, 1.0, 0.0, 1.0);
    }
    ys.sort_by(|a, b| a.total_cmp(b));
    zs.sort_by(|a, b| a.total_cmp(b));
    let n = ys.len();
    let lo_i = (n / 100).min(n - 1);
    let hi_i = (n - 1).saturating_sub(n / 100);
    (ys[lo_i], ys[hi_i], zs[lo_i], zs[hi_i])
}

fn load_character_from_pak(
    entry: &CustomCharacterEntry,
    fam_assets: &FamilyAssets,
) -> anyhow::Result<LoadedCharacterMesh> {
    let members = pack_io::index(&entry.pak_path)?;
    let mut file = std::fs::File::open(&entry.pak_path)?;
    let target_low = entry.nif_path.replace('\\', "/").to_ascii_lowercase();
    let nif_member = members
        .iter()
        .find(|m| m.path.replace('\\', "/").eq_ignore_ascii_case(&target_low))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "Character NIF {} not found in {:?}",
                entry.nif_path,
                entry.pak_path
            )
        })?;
    let nif_bytes = nif_member.read_from(&mut file)?;
    let nif = NifFile::load_bytes(&nif_bytes).map_err(anyhow::Error::msg)?;
    let scene = build_cached_scene(&nif);
    if scene.submeshes.is_empty() {
        anyhow::bail!("Character NIF {} has no drawable meshes", entry.nif_path);
    }

    // Index all texture members in the same pak for fast O(1) stem lookup
    let mut tex_by_path: HashMap<String, usize> = HashMap::new();
    let mut tex_by_stem: HashMap<String, usize> = HashMap::new();
    for (idx, m) in members.iter().enumerate() {
        let low = m.path.replace('\\', "/").to_ascii_lowercase();
        if low.contains("tex") || low.ends_with(".dds") || low.ends_with(".tga") || low.ends_with(".png") {
            let stem = low
                .rsplit('/')
                .next()
                .unwrap_or(&low)
                .trim_end_matches(".nif_wii")
                .trim_end_matches(".nif")
                .trim_end_matches(".dds")
                .trim_end_matches(".tga")
                .trim_end_matches(".png")
                .trim_end_matches("_tex")
                .to_owned();
            tex_by_path.insert(low, idx);
            tex_by_stem.entry(stem).or_insert(idx);
        }
    }

    // Try reading cooked NIF skins so we can bind to this character's own Havok rig!
    let nif_skins: Vec<Arc<Skin>> = skin::read_nif(&nif_bytes)
        .unwrap_or_default()
        .into_iter()
        .map(Arc::new)
        .collect();

    let mut decoded_cache: HashMap<usize, Option<(Arc<Vec<u8>>, u32, u32)>> = HashMap::new();
    let mut draws = Vec::with_capacity(scene.submeshes.len());
    let mut bindings: Vec<SkinnedBinding> = Vec::new();

    for sub in scene.submeshes {
        if sub.indices.is_empty() || sub.v_data.is_empty() {
            continue;
        }
        let mut aabb_min = [f32::INFINITY; 3];
        let mut aabb_max = [f32::NEG_INFINITY; 3];
        for v in sub.v_data.chunks_exact(12) {
            for k in 0..3 {
                aabb_min[k] = aabb_min[k].min(v[k]);
                aabb_max[k] = aabb_max[k].max(v[k]);
            }
        }
        if !aabb_min[1].is_finite() || !aabb_max[1].is_finite() {
            continue;
        }

        let tex_hint = sub
            .texture_name
            .as_deref()
            .or_else(|| sub.material.textures.first().map(|t| t.path.as_str()));
        let tex_bytes = tex_hint.and_then(|hint| {
            let clean = hint.replace('\\', "/").trim_start_matches('/').to_ascii_lowercase();
            let stem = clean
                .rsplit('/')
                .next()
                .unwrap_or(&clean)
                .trim_end_matches(".nif_wii")
                .trim_end_matches(".nif")
                .trim_end_matches(".dds")
                .trim_end_matches(".tga")
                .trim_end_matches(".png")
                .trim_end_matches("_tex");
            let member_idx = tex_by_path
                .get(&clean)
                .or_else(|| tex_by_path.get(&format!("{clean}_wii")))
                .or_else(|| tex_by_stem.get(stem))
                .copied()?;
            let entry_ref = decoded_cache.entry(member_idx).or_insert_with(|| {
                let raw = members[member_idx].read_from(&mut file).ok()?;
                let (rgba, w, h) = decode_image_bytes(&raw)?;
                Some((Arc::new(rgba), w, h))
            });
            entry_ref.clone()
        });

        let draw_idx = draws.len();
        if let Some(sk) = nif_skins.iter().find(|s| s.block == sub.mesh_index && s.has_weights != 0) {
            if let Some(NiObject::NiMesh(raw_mesh)) = nif.blocks.get(sub.mesh_index) {
                if let Ok(decoded) = crate::wii_mesh::extract(&nif, raw_mesh) {
                    if sub.source_indices.as_ref() == Some(&decoded.source_indices) {
                        if let Some(normals) = decoded.mesh.normals {
                            bindings.push(SkinnedBinding {
                                draw_idx,
                                skin: sk.clone(),
                                template: sub.v_data.clone(),
                                positions: decoded.mesh.positions,
                                normals,
                                sources: Arc::new(decoded.source_indices),
                                mesh_to_model: sub.mesh_to_model,
                            });
                        }
                    }
                }
            }
        }

        draws.push(GpuDrawCommand {
            shader_time: None,
            source_attributes: None,
            projected_shadow: false,
            skybox: false,
            force_scene_visible: true,
            extra_uvs: None,
            projection_bound: None,
            material_registers: None,
            shader_uv_transforms: None,
            material_indirect: None,
            material_images: Arc::new(Vec::new()),
            baked: false,
            baked_error: None,
            preview: None,
            uv_transform: None,
            material: None,
            sampler: crate::render_support::viewport3d::TextureSampler::default(),
            v_data: sub.v_data,
            indices: sub.indices,
            trans_mat: [
                1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.,
            ],
            color: [1.0, 1.0, 1.0, 1.0],
            tex_bytes,
            aabb_min,
            aabb_max,
            light_group: Arc::from(""),
        });
    }

    if draws.is_empty() {
        anyhow::bail!("Character NIF {} produced zero valid draws", entry.nif_path);
    }

    // Load character's own Havok rig & locomotion animation clips (trying ranked candidates until one decodes!)
    let mut havok: Option<LoadedHavokRig> = None;
    let mut has_havok_anims = false;
    if !bindings.is_empty() {
        for rig_ref in &fam_assets.rigs {
            let Some(rig_bytes) = read_member_from_pak(rig_ref) else {
                continue;
            };
            let Ok(hkx) = HkxFile::load_bytes(&rig_bytes) else {
                continue;
            };
            let Some(skeleton) = hkx.parse_skeleton() else {
                continue;
            };
            let nb = skeleton.bones.len();
            let idle = load_first_working_clip(&fam_assets.idle, nb)
                .or_else(|| load_first_working_clip(&fam_assets.fallback_clips, nb));
            let walk = load_first_working_clip(&fam_assets.walk, nb);
            let run = load_first_working_clip(&fam_assets.run, nb);
            let jump = load_first_working_clip(&fam_assets.jump, nb);
            let spin = load_first_working_clip(&fam_assets.spin, nb);
            let emote = load_first_working_clip(&fam_assets.emote, nb);
            has_havok_anims = idle.is_some()
                || walk.is_some()
                || run.is_some()
                || jump.is_some()
                || spin.is_some()
                || emote.is_some();
            let right_hand_bone = find_right_hand_bone(&skeleton);
            let stem_low_h = entry
                .nif_path
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            let char_h = retail_target_height(entry.category, &entry.family, &stem_low_h);
            // Typical cartoon biped stride length ≈ 1.45 * height per full 2-step walk cycle,
            // and ≈ 2.45 * height per full 2-step run cycle. Dividing by clip duration yields
            // the natural speed (m/s) that lines footsteps up cleanly with actual player speed!
            let walk_dur = walk.as_ref().map_or(0.85, |c| c.info.duration.clamp(0.35, 2.2));
            let run_dur = run.as_ref().map_or(0.55, |c| c.info.duration.clamp(0.25, 1.6));
            let natural_walk_speed = ((char_h * 1.45) / walk_dur).clamp(1.25, 3.6);
            let natural_run_speed = ((char_h * 2.45) / run_dur).clamp(3.2, 6.8);
            havok = Some(LoadedHavokRig {
                skeleton,
                right_hand_bone,
                idle,
                walk,
                run,
                jump,
                spin,
                emote,
                natural_walk_speed,
                natural_run_speed,
                bindings,
            });
            break;
        }
    }

    // Evaluate real idle pose once to measure exact retail height, grounding, and generate non-T-posing preview draws!
    let mut preview_draws = draws.clone();
    let posed = havok
        .as_ref()
        .is_some_and(|h| h.deform_draws(0.0, true, false, 0.25, &mut preview_draws));

    let (min_y, max_y, min_z, max_z) = robust_bounds_y(&preview_draws);
    let y_span = (max_y - min_y).max(0.05);
    let z_span = (max_z - min_z).max(0.05);

    // Detect unskinned Z-up meshes so they stand upright instead of faceplanting
    let z_up_fix = !posed && z_span > y_span * 1.65 && y_span < z_span * 0.65;
    let measured_height = if z_up_fix { z_span } else { y_span };
    let measured_min_y = if z_up_fix { min_z } else { min_y };

    let stem_low = entry
        .nif_path
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let target_h = retail_target_height(entry.category, &entry.family, &stem_low);
    // Keep exact 1:1 retail scale if the skinned pose is already within natural retail range;
    // otherwise normalize cleanly to `target_h` so NO character is ever 10x oversized or tiny!
    let scale = if posed && measured_height >= target_h * 0.72 && measured_height <= target_h * 1.25 {
        1.0
    } else {
        (target_h / measured_height).clamp(0.004, 10.0)
    };
    let ground_offset_y = if measured_min_y.is_finite() {
        -measured_min_y
    } else {
        0.0
    };

    Ok(LoadedCharacterMesh {
        draws,
        ground_offset_y,
        scale,
        z_up_fix,
        has_havok_anims,
        havok,
        audio_banks: fam_assets.audio_banks.clone(),
        source: entry.source,
        preview_draws,
    })
}

/// Fast software-rasterized 3D isometric thumbnail renderer for GMod-style Spawnicons!
/// Works for BOTH level props (`WorldPropTemplate`) and cross-game characters (`preview_draws`).
pub fn render_draws_thumbnail(draws: &[GpuDrawCommand], size: usize) -> egui::ColorImage {
    let w = size.max(32);
    let h = size.max(32);
    let mut pixels = vec![0u8; w * h * 4];
    let mut zbuf = vec![f32::INFINITY; w * h];

    // Soft Garry's Mod spawnicon radial/vertical slate gradient background
    for y in 0..h {
        let t = y as f32 / (h - 1).max(1) as f32;
        let base_r = (50.0 - t * 22.0) as u8;
        let base_g = (58.0 - t * 24.0) as u8;
        let base_b = (74.0 - t * 26.0) as u8;
        for x in 0..w {
            let idx = (y * w + x) * 4;
            pixels[idx] = base_r;
            pixels[idx + 1] = base_g;
            pixels[idx + 2] = base_b;
            pixels[idx + 3] = 255;
        }
    }

    // Compute combined AABB across all draws
    let mut bmin = [f32::INFINITY; 3];
    let mut bmax = [f32::NEG_INFINITY; 3];
    for d in draws {
        for v in d.v_data.chunks_exact(12) {
            if v[0].is_finite() && v[1].is_finite() && v[2].is_finite() {
                for k in 0..3 {
                    bmin[k] = bmin[k].min(v[k]);
                    bmax[k] = bmax[k].max(v[k]);
                }
            }
        }
    }
    if !bmin[0].is_finite() || !bmax[0].is_finite() {
        return egui::ColorImage::from_rgba_unmultiplied([w, h], &pixels);
    }

    let center = [
        (bmin[0] + bmax[0]) * 0.5,
        (bmin[1] + bmax[1]) * 0.5,
        (bmin[2] + bmax[2]) * 0.5,
    ];
    let extent = [
        (bmax[0] - bmin[0]).max(0.01),
        (bmax[1] - bmin[1]).max(0.01),
        (bmax[2] - bmin[2]).max(0.01),
    ];
    let radius = (extent[0] * extent[0] + extent[1] * extent[1] + extent[2] * extent[2])
        .sqrt()
        .max(0.05)
        * 0.5;

    // Front 3/4 isometric studio view (yaw = 0.52 rad, pitch = 0.24 rad)
    let yaw = 0.52f32;
    let pitch = 0.24f32;
    let (sy, cy) = yaw.sin_cos();
    let (sp, cp) = pitch.sin_cos();
    // Camera basis: right, up, forward (pointing from object toward camera)
    let right = [cy, 0.0, -sy];
    let up = [-sy * sp, cp, -cy * sp];
    let fwd = [sy * cp, sp, cy * cp];
    let inv_scale = 0.84 / radius;
    let half_w = w as f32 * 0.5;
    let half_h = h as f32 * 0.5;

    let project = |p: [f32; 3]| -> [f32; 3] {
        let rx = p[0] - center[0];
        let ry = p[1] - center[1];
        let rz = p[2] - center[2];
        let vx = (rx * right[0] + ry * right[1] + rz * right[2]) * inv_scale;
        let vy = (rx * up[0] + ry * up[1] + rz * up[2]) * inv_scale;
        let vz = (rx * fwd[0] + ry * fwd[1] + rz * fwd[2]) * inv_scale;
        // Mild perspective foreshortening for crisp 3D depth
        let persp = 1.0 / (2.6 - vz * 0.55).max(0.6);
        let sx = half_w + vx * persp * (w as f32 * 1.15);
        let sy_px = half_h - vy * persp * (h as f32 * 1.15);
        [sx, sy_px, 2.6 - vz]
    };

    // Studio key light from front-top-left
    let light_dir = [0.42f32, 0.72, 0.55];
    let mut tri_budget = 6_000usize;

    for d in draws {
        if tri_budget == 0 {
            break;
        }
        let vcount = d.v_data.len() / 12;
        if vcount == 0 || d.indices.len() < 3 {
            continue;
        }
        let tri_total = d.indices.len() / 3;
        let step = ((tri_total + tri_budget - 1) / tri_budget.max(1)).max(1);
        let tex = d.tex_bytes.as_ref();
        let tint = d.color;

        for t_idx in (0..tri_total).step_by(step) {
            if tri_budget == 0 {
                break;
            }
            tri_budget -= 1;
            let i0 = d.indices[t_idx * 3] as usize;
            let i1 = d.indices[t_idx * 3 + 1] as usize;
            let i2 = d.indices[t_idx * 3 + 2] as usize;
            if i0 >= vcount || i1 >= vcount || i2 >= vcount {
                continue;
            }
            let v0 = &d.v_data[i0 * 12..i0 * 12 + 12];
            let v1 = &d.v_data[i1 * 12..i1 * 12 + 12];
            let v2 = &d.v_data[i2 * 12..i2 * 12 + 12];

            let p0 = project([v0[0], v0[1], v0[2]]);
            let p1 = project([v1[0], v1[1], v1[2]]);
            let p2 = project([v2[0], v2[1], v2[2]]);

            let area = (p1[0] - p0[0]) * (p2[1] - p0[1]) - (p2[0] - p0[0]) * (p1[1] - p0[1]);
            if area.abs() < 0.05 {
                continue;
            }
            let inv_area = 1.0 / area;

            let min_x = p0[0].min(p1[0]).min(p2[0]).floor().max(0.0) as usize;
            let max_x = p0[0].max(p1[0]).max(p2[0]).ceil().min((w - 1) as f32) as usize;
            let min_y = p0[1].min(p1[1]).min(p2[1]).floor().max(0.0) as usize;
            let max_y = p0[1].max(p1[1]).max(p2[1]).ceil().min((h - 1) as f32) as usize;
            if min_x > max_x || min_y > max_y {
                continue;
            }

            // Soft 3-point studio shading from averaged triangle normal
            let nx = (v0[3] + v1[3] + v2[3]) / 3.0;
            let ny = (v0[4] + v1[4] + v2[4]) / 3.0;
            let nz = (v0[5] + v1[5] + v2[5]) / 3.0;
            let nlen = (nx * nx + ny * ny + nz * nz).sqrt().max(1e-4);
            let ndl = ((nx * light_dir[0] + ny * light_dir[1] + nz * light_dir[2]) / nlen).clamp(-1.0, 1.0);
            let shade = (0.48 + 0.55 * (ndl * 0.5 + 0.5)).clamp(0.32, 1.15);

            for py in min_y..=max_y {
                let fy = py as f32 + 0.5;
                for px in min_x..=max_x {
                    let fx = px as f32 + 0.5;
                    let w0 = ((p1[0] - fx) * (p2[1] - fy) - (p2[0] - fx) * (p1[1] - fy)) * inv_area;
                    let w1 = ((p2[0] - fx) * (p0[1] - fy) - (p0[0] - fx) * (p2[1] - fy)) * inv_area;
                    let w2 = 1.0 - w0 - w1;
                    if w0 < -1e-4 || w1 < -1e-4 || w2 < -1e-4 {
                        continue;
                    }
                    let z = w0 * p0[2] + w1 * p1[2] + w2 * p2[2];
                    let cell = py * w + px;
                    if z >= zbuf[cell] {
                        continue;
                    }

                    let (mut r, mut g, mut b, mut a) = (
                        (w0 * v0[8] + w1 * v1[8] + w2 * v2[8]).clamp(0.0, 1.0) * tint[0],
                        (w0 * v0[9] + w1 * v1[9] + w2 * v2[9]).clamp(0.0, 1.0) * tint[1],
                        (w0 * v0[10] + w1 * v1[10] + w2 * v2[10]).clamp(0.0, 1.0) * tint[2],
                        tint[3],
                    );

                    if let Some((rgba, tw, th)) = tex {
                        let tw = *tw as usize;
                        let th = *th as usize;
                        if tw > 0 && th > 0 && rgba.len() >= tw * th * 4 {
                            let u = (w0 * v0[6] + w1 * v1[6] + w2 * v2[6]).rem_euclid(1.0);
                            let v = (w0 * v0[7] + w1 * v1[7] + w2 * v2[7]).rem_euclid(1.0);
                            let tx = ((u * (tw - 1) as f32).round() as usize).min(tw - 1);
                            let ty = ((v * (th - 1) as f32).round() as usize).min(th - 1);
                            let tidx = (ty * tw + tx) * 4;
                            let ta = rgba[tidx + 3] as f32 / 255.0;
                            if ta < 0.25 {
                                continue;
                            }
                            r *= rgba[tidx] as f32 / 255.0;
                            g *= rgba[tidx + 1] as f32 / 255.0;
                            b *= rgba[tidx + 2] as f32 / 255.0;
                            a *= ta;
                        }
                    }

                    if a < 0.1 {
                        continue;
                    }
                    zbuf[cell] = z;
                    let oidx = cell * 4;
                    pixels[oidx] = ((r * shade).clamp(0.0, 1.0) * 255.0) as u8;
                    pixels[oidx + 1] = ((g * shade).clamp(0.0, 1.0) * 255.0) as u8;
                    pixels[oidx + 2] = ((b * shade).clamp(0.0, 1.0) * 255.0) as u8;
                    pixels[oidx + 3] = 255;
                }
            }
        }
    }

    egui::ColorImage::from_rgba_unmultiplied([w, h], &pixels)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_playable_characters_and_rejects_boss_parts_and_textures() {
        assert!(is_playable_character_nif("Characters/Gremlin/gremlinVariant1.nif_wii"));
        assert!(is_playable_character_nif("characters/ortensia/ortensia.nif"));
        assert!(is_playable_character_nif("characters/mickeysteamboatwillie/mickeySteamboatWillie.nif"));
        assert!(!is_playable_character_nif("Characters/Gremlin/textures/gremlin_variant01_d_tex.nif_wii"));
        assert!(!is_playable_character_nif("Characters/clockWorkBoss/clockworkBossLeftArm.nif_wii"));
        assert!(!is_playable_character_nif("characters/mechboss/FTL_MechBossCannonBase_01a_inert.nif"));
        assert!(!is_playable_character_nif("characters/sweeper/sweeper_PuddlePhysics.nif"));
        assert!(!is_playable_character_nif("characters/oswaldminimal/oswaldMinimal.nif"));
    }

    #[test]
    fn formats_camel_case_character_names_cleanly() {
        assert_eq!(format_character_name("gremlinVariant2"), "Gremlin Variant 2");
        assert_eq!(format_character_name("mickeySteamboatWillie"), "Mickey Steamboat Willie");
        assert_eq!(format_character_name("horaceHorsecollar"), "Horace Horsecollar");
    }

    #[test]
    fn retail_target_heights_keep_characters_proportionate() {
        assert!(retail_target_height("Gremlins", "gremlin", "gremlingus") < 0.9);
        assert!((retail_target_height("Mickey", "mickey", "mickey") - 1.05).abs() < 0.05);
        assert!(retail_target_height("Villains", "pete", "smallpete") > 1.2);
    }
}
