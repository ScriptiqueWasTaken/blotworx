//! Blotworx Online Multiplayer (up to 16 players):
//! - Authoritative UDP host/client session (up to 16 players)
//! - Unique per-player Mickey pants color matched to each player's overhead username & chat name
//! - In-game text chat overlay (`T` to type, `Enter` to send, `Esc` to close)
//! - Real-time 3D spatialized proximity voice chat (`V` Push-to-Talk or Open Mic)
//! - Native Discord Rich Presence IPC & Discord Invite system (`blotworx://join/<addr>` + IPC)

pub mod custom_characters;
pub mod discord;
pub mod game_modes;
pub mod lobby;
pub mod net;
pub mod pants;
pub mod protocol;
pub mod relay;
pub mod split_screen;
pub mod voice;

use crate::render_support::viewport3d::GpuDrawCommand;
use discord::{
    encode_join_secret, format_discord_invite, parse_join_target, register_uri_protocol,
    DiscordBridge, DiscordEvent, DiscordPresence, JoinRequest, DEFAULT_DISCORD_APP_ID,
};
use net::{
    detect_lan_ip, spawn_public_ip_lookup, ClientEvent, HostServer, LobbyBrowser, NetClient,
    PublicLobbyMeta, RemoteMap, RemotePlayer,
};
use pants::{append_remote_player_draws, PantsTextureCache};
use protocol::{
    level_hash, pants_color, preferred_color_slot, sanitize_username, NetPlayerState,
    ACTION_LEVEL_READY, ACTION_PAINT_PIECE, DEFAULT_PORT, FLAG_GROUNDED, FLAG_JUMPING,
    FLAG_SPEAKING, FLAG_SPINNING, FLAG_SPRAY_PAINT, FLAG_SPRAY_THINNER, MAX_PLAYERS, PANTS_PALETTE,
};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::mpsc,
    time::{Duration, Instant},
};
use voice::{ListenerPose, VoiceEngine, VoiceSettings};

#[derive(Clone, Debug)]
struct ChatEntry {
    sender: String,
    text: String,
    color_slot: u8,
    is_system: bool,
    received_at: Instant,
}

#[derive(Clone, Debug)]
struct ChatBubble {
    text: String,
    color_slot: u8,
    created_at: Instant,
}

const CHAT_BUBBLE_SECS: f32 = 7.5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectionState {
    Offline,
    Connecting(String),
    HostingRoom { room_code: String, broker: String },
    HostingLan { port: u16 },
    Connected { addr: String },
}

pub enum P1SwapOutcome {
    None,
    DisguisedProp,
    CustomCharacter { range: std::ops::Range<usize> },
}

pub struct Multiplayer {
    pub panel_open: bool,
    pub username: String,
    pub room_code_input: String,
    pub host_port: String,
    pub public_addr_override: String,
    pub join_input: String,
    pub discord_app_id_input: String,
    pub game: lobby::LobbyGame,
    pub local_character: lobby::LobbyCharacter,
    pub local_ready: bool,
    pub campaign_slot: u8,
    pub lobby: lobby::LobbyRoster,
    pub room_load: lobby::RoomLoadExchange,
    pub settings: game_modes::LobbySettings,
    pub prop_hunt: game_modes::PropHuntRuntime,
    pub sandbox: game_modes::SandboxRuntime,
    pub characters: custom_characters::CustomCharacterModelCache,
    pub local_custom_character: String,
    pub p2_custom_character: String,
    pub remote_characters: HashMap<u8, String>,
    pub lobby_tab: usize,
    pub char_search: String,
    pub char_category_idx: usize,
    last_mode_sync_sent: Instant,
    p2_client: Option<NetClient>,
    p2_target: Option<String>,

    lan_ip: String,
    public_ip: Option<String>,
    public_ip_rx: Option<mpsc::Receiver<String>>,

    state: ConnectionState,
    status_notice: Option<(String, Instant)>,
    last_error: Option<String>,

    server: Option<HostServer>,
    client: Option<NetClient>,
    local_id: Option<u8>,
    chosen_color_slot: Option<u8>,
    local_color_slot: u8,
    session_id: String,
    host_level: String,
    current_level: String,
    remotes: RemoteMap,
    last_state_send: Instant,
    last_tick: Instant,

    pants_cache: PantsTextureCache,
    remote_ears: HashMap<u8, Option<super::ears::Pose>>,
    last_world_sync_hash: u64,
    last_world_sync_sent: Instant,
    world_sync_seq: u32,
    pending_world_sync: Option<(u32, u32, Vec<u8>)>,
    pending_host_actions: Vec<(u8, u8, u32, u8)>,
    pending_host_level_req: Option<(String, bool)>,
    force_world_sync_now: bool,
    voice_settings: VoiceSettings,
    voice: VoiceEngine,
    discord: DiscordBridge,
    pending_discord_requests: Vec<JoinRequest>,
    pending_level_switch: Option<String>,
    pending_auto_join: Option<String>,

    chat_open: bool,
    chat_focus_requested: bool,
    chat_opened_this_frame: bool,
    chat_draft: String,
    chat_log: VecDeque<ChatEntry>,
    seen_chat_ids: HashSet<u32>,
    chat_bubbles: HashMap<u8, ChatBubble>,
    local_chat_bubble: Option<ChatBubble>,
    pub lobby_browser: LobbyBrowser,
}

impl Multiplayer {
    pub fn new(initial_level: &str, auto_join: Option<String>) -> Self {
        Self::new_for_game(lobby::LobbyGame::EpicMickey, initial_level, auto_join)
    }

    pub fn new_for_game(
        game: lobby::LobbyGame,
        initial_level: &str,
        auto_join: Option<String>,
    ) -> Self {
        register_uri_protocol();
        let default_name = std::env::var("USERNAME")
            .or_else(|_| std::env::var("USER"))
            .map(|s| sanitize_username(&s))
            .unwrap_or_else(|_| "Mickey".to_owned());
        let color = preferred_color_slot(&default_name);
        let voice_settings = VoiceSettings::default();
        let voice = VoiceEngine::start(voice_settings.clone());
        let discord = DiscordBridge::start(DEFAULT_DISCORD_APP_ID.to_owned());
        let lan_ip = detect_lan_ip();
        let public_ip_rx = Some(spawn_public_ip_lookup());
        let now = Instant::now();
        let mut lobby = lobby::LobbyRoster::new(game, default_name.clone(), MAX_PLAYERS as u8);
        let _ = lobby.set_campaign(game, 0, initial_level);

        let mut mp = Self {
            panel_open: false,
            username: default_name,
            room_code_input: relay::generate_room_code(),
            host_port: DEFAULT_PORT.to_string(),
            public_addr_override: String::new(),
            join_input: auto_join.clone().unwrap_or_default(),
            discord_app_id_input: DEFAULT_DISCORD_APP_ID.to_owned(),
            game,
            local_character: lobby::LobbyCharacter::Mickey,
            local_ready: false,
            campaign_slot: 0,
            lobby,
            room_load: lobby::RoomLoadExchange::default(),
            settings: game_modes::LobbySettings::default(),
            prop_hunt: game_modes::PropHuntRuntime::default(),
            sandbox: game_modes::SandboxRuntime::new(),
            characters: custom_characters::CustomCharacterModelCache::default(),
            local_custom_character: String::new(),
            p2_custom_character: String::new(),
            remote_characters: HashMap::new(),
            lobby_tab: 0,
            char_search: String::new(),
            char_category_idx: 0,
            last_mode_sync_sent: now,
            p2_client: None,
            p2_target: None,
            lan_ip,
            public_ip: None,
            public_ip_rx,
            state: ConnectionState::Offline,
            status_notice: None,
            last_error: None,
            server: None,
            client: None,
            local_id: None,
            chosen_color_slot: None,
            local_color_slot: color,
            session_id: String::new(),
            host_level: initial_level.to_owned(),
            current_level: initial_level.to_owned(),
            remotes: RemoteMap::new(),
            last_state_send: now,
            last_tick: now,
            pants_cache: PantsTextureCache::default(),
            remote_ears: HashMap::new(),
            last_world_sync_hash: 0,
            last_world_sync_sent: now,
            world_sync_seq: 0,
            pending_world_sync: None,
            pending_host_actions: Vec::new(),
            pending_host_level_req: None,
            force_world_sync_now: false,
            voice_settings,
            voice,
            discord,
            pending_discord_requests: Vec::new(),
            pending_level_switch: None,
            pending_auto_join: auto_join,
            chat_open: false,
            chat_focus_requested: false,
            chat_opened_this_frame: false,
            chat_draft: String::new(),
            chat_log: VecDeque::with_capacity(64),
            seen_chat_ids: HashSet::new(),
            chat_bubbles: HashMap::new(),
            local_chat_bubble: None,
            lobby_browser: LobbyBrowser::new(),
        };
        if let Some(addr) = mp.pending_auto_join.take() {
            if let Some(target) = parse_join_target(&addr) {
                mp.join_input = target.clone();
                mp.join(&target);
            }
        }
        mp
    }

    #[allow(clippy::too_many_arguments)]
    pub fn apply_launcher_config(
        &mut self,
        username: Option<String>,
        character: Option<lobby::LobbyCharacter>,
        color_slot: Option<u8>,
        host_room: Option<String>,
        join_target: Option<String>,
        settings: Option<game_modes::LobbySettings>,
        custom_char_p1: Option<String>,
        custom_char_p2: Option<String>,
        em1_root: Option<&std::path::Path>,
        em2_root: Option<&std::path::Path>,
    ) {
        self.characters.ensure_catalog(em1_root, em2_root);
        if let Some(s) = settings {
            self.voice_settings.enabled = s.proximity_voice;
            self.voice_settings.proximity_range = s.voice_range;
            self.voice.update_settings(&self.voice_settings);
            self.settings = s;
        }
        if let Some(c1) = custom_char_p1 {
            self.local_custom_character = c1;
        }
        if let Some(c2) = custom_char_p2 {
            self.p2_custom_character = c2;
        }
        if let Some(name) = username {
            let clean = sanitize_username(&name);
            if !clean.is_empty() {
                self.username = clean;
            }
        }
        if let Some(ch) = character {
            self.local_character = ch;
        }
        if let Some(slot) = color_slot {
            let slot = slot % (MAX_PLAYERS as u8);
            self.chosen_color_slot = Some(slot);
            self.local_color_slot = slot;
        }
        if let Some(target) = join_target {
            if let Some(parsed) = parse_join_target(&target) {
                self.join_input = parsed.clone();
                self.join(&parsed);
            }
        } else if let Some(room) = host_room {
            if !room.trim().is_empty() && !self.is_online() {
                self.room_code_input = room;
                self.host();
            }
        }
    }

    /// True when the active game mode requires the level to run in a static/frozen state
    /// (AI, story triggers, IGCs, cutscenes, and screen fades paused so nothing breaks).
    pub fn is_static_world(&self) -> bool {
        self.settings
            .game_mode
            .runs_static_world(self.settings.sandbox.static_world)
    }

    pub fn broadcast_lobby_settings(&self) {
        if self.is_host() {
            if let Some(client) = &self.client {
                client.send_lobby_config(self.settings.encode());
            }
            self.sync_public_lobby_meta();
        }
    }

    pub fn current_public_lobby_meta(&self) -> PublicLobbyMeta {
        PublicLobbyMeta {
            public: self.settings.public_lobby,
            lobby_name: if self.settings.lobby_name.trim().is_empty() {
                format!("{}'s Lobby", self.username)
            } else {
                self.settings.lobby_name.clone()
            },
            host_name: self.username.clone(),
            game: self.game.label().to_owned(),
            game_mode: self.settings.game_mode.label().to_owned(),
            level_name: Self::pretty_level_name(&self.current_level),
            max_players: self.settings.max_players,
        }
    }

    pub fn sync_public_lobby_meta(&self) {
        if let Some(srv) = &self.server {
            srv.update_public_meta(self.current_public_lobby_meta());
        }
    }

    /// All active player IDs (local + remotes) for authoritative Prop Hunt role assignment.
    pub fn all_player_ids(&self) -> Vec<u8> {
        let mut ids: Vec<u8> = self.remotes.keys().copied().collect();
        let lid = self.local_id.unwrap_or(0);
        if !ids.contains(&lid) {
            ids.push(lid);
        }
        ids.sort_unstable();
        ids
    }

    /// Start an authoritative Prop Hunt round across all connected players (or solo/split-screen).
    pub fn start_prop_hunt_round(&mut self, split_active: bool) {
        let ids = self.all_player_ids();
        let lid = self.local_id.unwrap_or(0);
        self.prop_hunt
            .start_round_online(&self.settings.prop_hunt, &ids, lid, split_active);
    }

    /// Dispatch a local Prop Hunt action (Morph, Lock, Taunt, HunterAttack, SwapTeam):
    /// applies immediately on Host (broadcasting to all) or forwards reliably to Host from Clients!
    pub fn dispatch_prop_hunt_action(
        &mut self,
        action: game_modes::PropHuntClientAction,
        local_pos: [f32; 3],
    ) {
        let lid = self.local_id.unwrap_or(0);
        if self.is_client_only() {
            if let Some(client) = &self.client {
                if let Ok(bytes) = serde_json::to_vec(&action) {
                    client.send_mode_action(game_modes::GameMode::PropHunt as u8, bytes);
                }
            }
        } else {
            let mut positions: HashMap<u8, [f32; 3]> = self
                .remotes
                .iter()
                .map(|(&id, rp)| (id, rp.render_pos))
                .collect();
            positions.insert(lid, local_pos);
            self.prop_hunt.sync_local_entry(lid);
            self.prop_hunt
                .apply_client_action(lid, action, &positions, &self.settings.prop_hunt);
            if let Some(me) = self.prop_hunt.players.get(&lid) {
                self.prop_hunt.local_team = me.team;
                self.prop_hunt.local_hp = me.hp;
                self.prop_hunt.local_alive = me.alive;
                self.prop_hunt.local_prop_id = me.prop_id;
                self.prop_hunt.local_prop_locked = me.prop_locked;
                self.prop_hunt.local_locked_yaw = me.locked_yaw;
            }
        }
    }

    pub fn set_local_custom_character(&mut self, character_id: String) {
        self.local_custom_character = character_id.clone();
        if let Some(client) = &self.client {
            client.send_character(character_id);
        }
    }

    /// Enforce solid capsule collision against remote online players in the same level
    /// when `settings.player_collision` is enabled.
    pub fn resolve_remote_collisions(&self, p1: &mut super::physics::Player) {
        if !self.is_online() || !self.settings.player_collision {
            return;
        }
        let lh = level_hash(&self.current_level);
        const MIN_DIST: f32 = 0.82;
        for rp in self.remotes.values() {
            if !rp.has_state || rp.level_hash != lh {
                continue;
            }
            if (p1.position[1] - rp.render_pos[1]).abs() > 1.35 {
                continue;
            }
            let dx = p1.position[0] - rp.render_pos[0];
            let dz = p1.position[2] - rp.render_pos[2];
            let d2 = dx * dx + dz * dz;
            if d2 < MIN_DIST * MIN_DIST && d2 > 1e-6 {
                let d = d2.sqrt();
                let nx = dx / d;
                let nz = dz / d;
                let push = MIN_DIST - d;
                p1.position[0] += nx * push;
                p1.position[2] += nz * push;
                let vin = p1.velocity[0] * (-nx) + p1.velocity[2] * (-nz);
                if vin > 0.0 {
                    p1.velocity[0] += nx * vin;
                    p1.velocity[2] += nz * vin;
                }
            }
        }
    }

    /// Synchronize local split-screen Player 2 as an independent online slot counting toward the 16-player cap.
    pub fn sync_split_screen_slot(
        &mut self,
        split_active: bool,
        p2_pos: [f32; 3],
        p2_vel: [f32; 3],
        p2_yaw: f32,
        grounded: bool,
    ) {
        if !self.is_online() || !split_active {
            self.p2_client = None;
            self.p2_target = None;
            return;
        }
        let target = match &self.state {
            ConnectionState::HostingLan { port } => format!("127.0.0.1:{port}"),
            ConnectionState::HostingRoom { room_code, .. } => room_code.clone(),
            ConnectionState::Connected { addr } => addr.clone(),
            _ => return,
        };
        if self.p2_client.is_none() || self.p2_target.as_deref() != Some(target.as_str()) {
            let p2_name = sanitize_username(&format!("{}_P2", self.username));
            let p2_color = (self.local_color_slot + 1) % (MAX_PLAYERS as u8);
            if let Ok(c) = NetClient::connect(&target, p2_name, p2_color, self.current_level.clone()) {
                self.p2_client = Some(c);
                self.p2_target = Some(target);
            }
        }
        if let Some(c) = &self.p2_client {
            let _ = c.poll_events();
            let flags = if grounded { FLAG_GROUNDED } else { 0 };
            c.send_state(NetPlayerState {
                id: 0,
                color_slot: (self.local_color_slot + 1) % (MAX_PLAYERS as u8),
                pos: p2_pos,
                vel: p2_vel,
                yaw: p2_yaw,
                flags,
                anim_speed: (p2_vel[0] * p2_vel[0] + p2_vel[2] * p2_vel[2]).sqrt(),
                anim_clip_hash: 0,
                anim_time: 0.0,
                level_hash: level_hash(&self.current_level),
            });
        }
    }

    pub fn is_online(&self) -> bool {
        !matches!(self.state, ConnectionState::Offline)
    }

    pub fn local_player_id(&self) -> Option<u8> {
        self.local_id
    }

    pub fn is_host(&self) -> bool {
        self.server.is_some()
    }

    pub fn is_client_only(&self) -> bool {
        self.is_online() && self.server.is_none()
    }

    pub fn player_count(&self) -> usize {
        if self.is_online() {
            (1 + self.remotes.len()).min(MAX_PLAYERS)
        } else {
            1
        }
    }

    pub fn local_color_slot(&self) -> u8 {
        if self.local_id.is_some() {
            self.local_color_slot
        } else if let Some(chosen) = self.chosen_color_slot {
            chosen
        } else {
            preferred_color_slot(&self.username)
        }
    }

    pub fn select_pants_color(&mut self, slot: Option<u8>) {
        self.chosen_color_slot = slot.map(|s| s % (MAX_PLAYERS as u8));
        let desired = self.chosen_color_slot.unwrap_or_else(|| preferred_color_slot(&self.username));
        if self.local_id.is_some() {
            if let Some(client) = &self.client {
                client.send_color(desired);
            }
        } else {
            self.local_color_slot = desired;
        }
    }

    /// True whenever the text chat box or multiplayer panel is consuming keyboard input.
    pub fn wants_keyboard_input(&self) -> bool {
        self.chat_open || self.panel_open
    }

    pub fn is_chat_open(&self) -> bool {
        self.chat_open
    }

    /// Call when a new level finishes loading so GPU texture caches stay fresh and the lobby knows our level.
    pub fn on_level_loaded(&mut self, level: &str) {
        self.pants_cache.clear();
        self.remote_ears.clear();
        self.last_world_sync_hash = 0;
        self.current_level = level.to_owned();
        if let Some(client) = &self.client {
            client.send_level(self.current_level.clone());
            if self.is_client_only() {
                client.send_world_action(ACTION_LEVEL_READY, level_hash(level), 0);
            } else if self.is_host() {
                self.force_world_sync_now = true;
            }
        }
        self.sync_discord_presence();
    }

    /// Host-authoritative co-op progression: clients cannot break away from the host's level alone.
    /// Returns `true` if the transition was forwarded to the host (client must wait for host to advance the party).
    pub fn request_party_level_transition(&mut self, level: String, clean: bool) -> bool {
        if self.is_client_only() {
            if let Some(client) = &self.client {
                client.send_level_transition_req(level.clone(), clean);
                self.push_system_chat(format!(
                    "Advancing party to {} (syncing with host)...",
                    Self::pretty_level_name(&level)
                ));
            }
            return true;
        }
        false
    }

    /// Synchronize authoritative world progression state (globals, quests, jigsaws, hidden/moved entities).
    /// Host captures & broadcasts whenever anything changes (or on mid-level join); clients apply & forward paint hits.
    pub fn sync_world(&mut self, world: &mut super::assets::World, player_pos: [f32; 3]) {
        if !self.is_online() {
            world.pending_mp_jigsaw_actions.clear();
            return;
        }
        if self.is_host() {
            // 1. Apply co-op actions received from clients (paint/thinner hits, mid-level join requests)
            for (_pid, kind, a, b) in std::mem::take(&mut self.pending_host_actions) {
                if kind == ACTION_PAINT_PIECE {
                    if world.preview_jigsaw_contact(a as usize, b != 0).unwrap_or(false) {
                        self.force_world_sync_now = true;
                    }
                } else if kind == ACTION_LEVEL_READY {
                    self.force_world_sync_now = true;
                }
            }
            // 2. Honor party-wide level transition requests from clients
            if let Some((target_level, clean)) = self.pending_host_level_req.take() {
                if !target_level.is_empty() && !target_level.eq_ignore_ascii_case(&world.report.level) {
                    if clean {
                        let _ = world.level_transition.request_clean(&target_level);
                    } else {
                        let _ = world.level_transition.request(&target_level);
                    }
                    self.push_system_chat(format!(
                        "Party advancing to {}!",
                        Self::pretty_level_name(&target_level)
                    ));
                }
            }
            // 3. Local host paint/thinner hits trigger immediate sync
            if !world.pending_mp_jigsaw_actions.is_empty() {
                world.pending_mp_jigsaw_actions.clear();
                self.force_world_sync_now = true;
            }
            // 4. Periodically capture & broadcast compressed world state when changed (or forced)
            let now = Instant::now();
            if self.force_world_sync_now
                || now.duration_since(self.last_world_sync_sent) >= Duration::from_millis(250)
            {
                self.last_world_sync_sent = now;
                let snap = world.capture_mp_world_sync(player_pos);
                let mut h: u64 = 0xcbf29ce484222325;
                for &b in &snap {
                    h ^= b as u64;
                    h = h.wrapping_mul(0x100000001b3);
                }
                if h != self.last_world_sync_hash || self.force_world_sync_now {
                    self.last_world_sync_hash = h;
                    self.force_world_sync_now = false;
                    self.world_sync_seq = self.world_sync_seq.wrapping_add(1).max(1);
                    if let Some(client) = &self.client {
                        client.send_world_sync(
                            level_hash(&world.report.level),
                            self.world_sync_seq,
                            snap,
                        );
                    }
                }
            }
        } else {
            // Client: forward any local paint/thinner hits to the authoritative host
            if let Some(client) = &self.client {
                for (owner, painted) in std::mem::take(&mut world.pending_mp_jigsaw_actions) {
                    client.send_world_action(ACTION_PAINT_PIECE, owner, u8::from(painted));
                }
            } else {
                world.pending_mp_jigsaw_actions.clear();
            }
            // Client: apply latest authoritative world state snapshot from host
            if let Some((lh, _seq, payload)) = self.pending_world_sync.take() {
                if lh == level_hash(&world.report.level) {
                    let _ = world.apply_mp_world_sync(&payload);
                }
            }
        }
    }

    /// Optional level switch requested by clicking "Follow Host Level" in the lobby UI.
    pub fn take_requested_level_switch(&mut self) -> Option<String> {
        self.pending_level_switch.take()
    }

    /// Host an online lobby using a Room Code (zero port forwarding required — works over any NAT).
    pub fn host(&mut self) {
        self.disconnect();
        let uname = sanitize_username(&self.username);
        self.username = uname.clone();
        let desired_color = self.local_color_slot();
        let raw_code = self.room_code_input.clone();
        let meta = self.current_public_lobby_meta();
        match HostServer::start_online_with_meta(raw_code, self.current_level.clone(), meta) {
            Ok(srv) => {
                let room_code = srv
                    .room_code
                    .clone()
                    .unwrap_or_else(relay::generate_room_code);
                let broker = srv
                    .broker_addr
                    .clone()
                    .unwrap_or_else(|| "online relay".to_owned());
                self.room_code_input = room_code.clone();
                self.session_id = srv.session_id.clone();
                match NetClient::connect(
                    &room_code,
                    uname,
                    desired_color,
                    self.current_level.clone(),
                ) {
                    Ok(cli) => {
                        self.server = Some(srv);
                        self.client = Some(cli);
                        self.state = ConnectionState::HostingRoom {
                            room_code: room_code.clone(),
                            broker,
                        };
                        self.last_error = None;
                        self.push_system_chat(format!(
                            "Hosting online room {room_code} (up to {MAX_PLAYERS} players, no port forwarding needed!)."
                        ));
                        self.set_notice(format!("Hosting room {room_code} — share this code or Discord invite!"));
                        self.sync_discord_presence();
                    }
                    Err(e) => {
                        self.last_error = Some(format!("Local host client failed: {e:#}"));
                    }
                }
            }
            Err(e) => {
                self.last_error = Some(format!(
                    "Failed to connect to online relay: {e:#}. You can still use Direct LAN (UDP) below."
                ));
            }
        }
    }

    /// Host a direct LAN UDP server on the configured port (optional fallback for local networks).
    pub fn host_lan(&mut self) {
        self.disconnect();
        let port = self
            .host_port
            .trim()
            .parse::<u16>()
            .unwrap_or(DEFAULT_PORT);
        let uname = sanitize_username(&self.username);
        self.username = uname.clone();
        let desired_color = self.local_color_slot();
        match HostServer::start_lan(port, self.current_level.clone()) {
            Ok(srv) => {
                let bound_port = srv.bound_addr.map(|a| a.port()).unwrap_or(port);
                let local_addr = format!("127.0.0.1:{bound_port}");
                self.session_id = srv.session_id.clone();
                match NetClient::connect(
                    &local_addr,
                    uname,
                    desired_color,
                    self.current_level.clone(),
                ) {
                    Ok(cli) => {
                        self.server = Some(srv);
                        self.client = Some(cli);
                        self.state = ConnectionState::HostingLan { port: bound_port };
                        self.last_error = None;
                        self.push_system_chat(format!(
                            "Hosting Direct LAN lobby on UDP port {bound_port} (up to {MAX_PLAYERS} players)."
                        ));
                        self.set_notice(format!("Hosting Direct LAN on port {bound_port}"));
                        self.sync_discord_presence();
                    }
                    Err(e) => {
                        self.last_error = Some(format!("Local host client failed: {e:#}"));
                    }
                }
            }
            Err(e) => {
                self.last_error = Some(format!("Failed to host LAN on port {port}: {e:#}"));
            }
        }
    }

    pub fn join(&mut self, raw_target: &str) {
        let Some(addr) = parse_join_target(raw_target) else {
            self.last_error = Some(
                "Enter a Room Code (e.g. BLOT-7K3P), Discord invite link, or LAN IP:Port.".into(),
            );
            return;
        };
        self.disconnect();
        let uname = sanitize_username(&self.username);
        self.username = uname.clone();
        let desired_color = self.local_color_slot();
        match NetClient::connect(&addr, uname, desired_color, self.current_level.clone()) {
            Ok(cli) => {
                let display = cli.server_addr.clone();
                self.client = Some(cli);
                self.state = ConnectionState::Connecting(display.clone());
                self.last_error = None;
                self.push_system_chat(format!("Connecting to {display}..."));
                self.set_notice(format!("Connecting to {display}..."));
            }
            Err(e) => {
                self.last_error = Some(format!("Could not connect to {addr}: {e:#}"));
            }
        }
    }

    pub fn disconnect(&mut self) {
        let was_online = self.is_online();
        self.p2_client = None;
        self.p2_target = None;
        self.client = None;
        self.server = None;
        self.local_id = None;
        self.remotes.clear();
        self.remote_ears.clear();
        self.seen_chat_ids.clear();
        self.pending_discord_requests.clear();
        self.pending_world_sync = None;
        self.pending_host_actions.clear();
        self.pending_host_level_req = None;
        self.last_world_sync_hash = 0;
        self.state = ConnectionState::Offline;
        self.sync_discord_presence();
        if was_online {
            self.push_system_chat("Disconnected from multiplayer lobby.".into());
        }
    }

    fn invite_address(&self) -> Option<String> {
        match &self.state {
            ConnectionState::HostingRoom { room_code, .. } => Some(room_code.clone()),
            ConnectionState::HostingLan { port } => {
                let ov = self.public_addr_override.trim();
                if !ov.is_empty() {
                    return Some(if ov.contains(':') {
                        ov.to_owned()
                    } else {
                        format!("{ov}:{port}")
                    });
                }
                let host = self.public_ip.as_deref().unwrap_or(&self.lan_ip);
                Some(format!("{host}:{port}"))
            }
            ConnectionState::Connected { addr } => Some(addr.clone()),
            _ => None,
        }
    }

    fn pretty_level_name(level: &str) -> String {
        let file = level
            .rsplit(|c| c == '/' || c == '\\')
            .next()
            .unwrap_or(level);
        file.split('.').next().unwrap_or(file).replace('_', " ")
    }

    fn sync_discord_presence(&mut self) {
        let presence = if let Some(addr) = self.invite_address() {
            DiscordPresence {
                active: true,
                session_id: if self.session_id.is_empty() {
                    format!("bw-{}", level_hash(&addr))
                } else {
                    self.session_id.clone()
                },
                join_secret: encode_join_secret(&addr),
                level_label: Self::pretty_level_name(&self.current_level),
                username: self.username.clone(),
                player_count: self.player_count(),
                max_players: MAX_PLAYERS,
            }
        } else {
            DiscordPresence::default()
        };
        self.discord.update_presence(presence);
    }

    fn push_system_chat(&mut self, text: String) {
        self.chat_log.push_back(ChatEntry {
            sender: String::new(),
            text,
            color_slot: 0,
            is_system: true,
            received_at: Instant::now(),
        });
        while self.chat_log.len() > 60 {
            self.chat_log.pop_front();
        }
    }

    fn set_notice(&mut self, msg: String) {
        self.status_notice = Some((msg, Instant::now()));
    }

    /// Advance network, Discord IPC, proximity voice, and remote player interpolation once per frame.
    #[allow(clippy::too_many_arguments)]
    pub fn tick(
        &mut self,
        ctx: &egui::Context,
        level: &str,
        player_pos: [f32; 3],
        player_vel: [f32; 3],
        player_yaw: f32,
        grounded: bool,
        spinning: bool,
        spraying_ink: Option<usize>,
        anim_clip_hash: u32,
        anim_time: f32,
        listener_pos: [f32; 3],
        listener_right: [f32; 3],
    ) {
        let now = Instant::now();
        let dt = now
            .duration_since(self.last_tick)
            .as_secs_f32()
            .clamp(0.0, 0.1);
        self.last_tick = now;

        // Public IP async result
        if let Some(rx) = &self.public_ip_rx {
            if let Ok(ip) = rx.try_recv() {
                self.public_ip = Some(ip);
                self.public_ip_rx = None;
                self.sync_discord_presence();
            }
        }

        if self.current_level != level {
            self.current_level = level.to_owned();
            if let Some(client) = &self.client {
                client.send_level(self.current_level.clone());
            }
            self.sync_public_lobby_meta();
            self.sync_discord_presence();
        }

        // Hotkeys (only when not typing in another widget)
        self.chat_opened_this_frame = false;
        let wants_kb = ctx.egui_wants_keyboard_input();
        if ctx.input(|i| i.key_pressed(egui::Key::F9)) {
            self.panel_open = !self.panel_open;
            if self.panel_open {
                self.lobby_browser.ensure_started();
            }
        }
        if !self.chat_open && !self.panel_open && !wants_kb && ctx.input(|i| i.key_pressed(egui::Key::T)) {
            self.chat_open = true;
            self.chat_focus_requested = true;
            self.chat_opened_this_frame = true;
            self.chat_draft.clear();
        }

        // Proximity voice Push-to-Talk (`V` key) + listener pose
        let ptt_held = !self.chat_open
            && !wants_kb
            && ctx.input(|i| i.key_down(egui::Key::V));
        self.voice.set_ptt_held(ptt_held);
        self.voice.update_listener(ListenerPose {
            position: listener_pos,
            right: listener_right,
        });

        // Poll Discord IPC events (connected, join invite clicked, join request received)
        for ev in self.discord.poll_events() {
            match ev {
                DiscordEvent::Connected { discord_user } => {
                    self.push_system_chat(format!("Discord connected as {discord_user}."));
                    self.sync_discord_presence();
                }
                DiscordEvent::Disconnected => {}
                DiscordEvent::JoinInvite { addr } => {
                    self.join_input = addr.clone();
                    self.push_system_chat(format!("Joining Discord invite ({addr})..."));
                    self.join(&addr);
                }
                DiscordEvent::JoinRequest(req) => {
                    if !self
                        .pending_discord_requests
                        .iter()
                        .any(|r| r.user_id == req.user_id)
                    {
                        self.push_system_chat(format!(
                            "Discord join request from {} — accept in top banner!",
                            req.username
                        ));
                        self.pending_discord_requests.push(req);
                    }
                }
            }
        }

        // Poll multiplayer network events
        let mut disconnect_reason: Option<String> = None;
        let events = self
            .client
            .as_ref()
            .map(NetClient::poll_events)
            .unwrap_or_default();
        let mut presence_dirty = false;

        for ev in events {
            match ev {
                ClientEvent::Joined {
                    player_id,
                    color_slot,
                    session_id,
                    host_level,
                    players,
                } => {
                    self.local_id = Some(player_id);
                    self.local_color_slot = color_slot;
                    self.session_id = session_id;
                    self.host_level = host_level.clone();
                    if let ConnectionState::Connecting(addr) = &self.state {
                        self.state = ConnectionState::Connected { addr: addr.clone() };
                    }
                    self.apply_roster(players);
                    let cname = pants_color(color_slot).name;
                    self.push_system_chat(format!(
                        "Connected as {}! Your unique pants color: {cname}.",
                        self.username
                    ));
                    self.set_notice(format!("Connected ({cname} pants)"));
                    // Host is the rule: force client onto host's level or immediately request mid-level world sync
                    if self.is_client_only() && !host_level.is_empty() {
                        if !host_level.eq_ignore_ascii_case(&self.current_level) {
                            self.push_system_chat(format!(
                                "Syncing to host's level: {}...",
                                Self::pretty_level_name(&host_level)
                            ));
                            self.pending_level_switch = Some(host_level);
                        } else if let Some(client) = &self.client {
                            client.send_world_action(
                                ACTION_LEVEL_READY,
                                level_hash(&self.current_level),
                                0,
                            );
                        }
                    } else if self.is_host() {
                        self.force_world_sync_now = true;
                        self.broadcast_lobby_settings();
                    }
                    if !self.local_custom_character.is_empty() {
                        if let Some(client) = &self.client {
                            client.send_character(self.local_custom_character.clone());
                        }
                    }
                    presence_dirty = true;
                }
                ClientEvent::Rejected(reason) => {
                    disconnect_reason = Some(format!("Join rejected: {reason}"));
                }
                ClientEvent::Roster {
                    host_level,
                    players,
                } => {
                    let prev_count = self.remotes.len();
                    self.host_level = host_level.clone();
                    self.apply_roster(players);
                    if self.is_host() && self.remotes.len() > prev_count {
                        self.force_world_sync_now = true;
                        self.broadcast_lobby_settings();
                        self.prop_hunt.sync_dirty = true;
                        self.sandbox.sync_dirty = true;
                        if !self.local_custom_character.is_empty() {
                            if let Some(client) = &self.client {
                                client.send_character(self.local_custom_character.clone());
                            }
                        }
                    }
                    self.sync_public_lobby_meta();
                    // Host is the rule: whenever host advances to a new level, automatically pull all clients along
                    if self.is_client_only()
                        && !host_level.is_empty()
                        && !host_level.eq_ignore_ascii_case(&self.current_level)
                        && self.pending_level_switch.as_deref() != Some(host_level.as_str())
                    {
                        self.push_system_chat(format!(
                            "Host moved to {} — syncing party...",
                            Self::pretty_level_name(&host_level)
                        ));
                        self.pending_level_switch = Some(host_level);
                    }
                    presence_dirty = true;
                }
                ClientEvent::Snapshot(states) => {
                    for s in states {
                        if Some(s.id) == self.local_id {
                            self.local_color_slot = s.color_slot;
                            continue;
                        }
                        if let Some(rp) = self.remotes.get_mut(&s.id) {
                            rp.apply_snapshot(&s);
                        }
                    }
                }
                ClientEvent::Chat(c) => {
                    if self.seen_chat_ids.insert(c.msg_id) {
                        let is_sys = c.sender_id == 255;
                        if !is_sys && !c.text.trim().is_empty() {
                            let bubble = ChatBubble {
                                text: c.text.clone(),
                                color_slot: c.color_slot,
                                created_at: Instant::now(),
                            };
                            if Some(c.sender_id) == self.local_id {
                                self.local_chat_bubble = Some(bubble);
                            } else {
                                self.chat_bubbles.insert(c.sender_id, bubble);
                            }
                        }
                        self.chat_log.push_back(ChatEntry {
                            sender: c.sender,
                            text: c.text,
                            color_slot: c.color_slot,
                            is_system: is_sys,
                            received_at: Instant::now(),
                        });
                        while self.chat_log.len() > 60 {
                            self.chat_log.pop_front();
                        }
                    }
                }
                ClientEvent::Voice {
                    sender_id,
                    pos,
                    level_hash: lh,
                    ulaw,
                } => {
                    if Some(sender_id) != self.local_id && lh == level_hash(&self.current_level) {
                        let muted = self.remotes.get(&sender_id).is_some_and(|r| r.muted);
                        if !muted {
                            self.voice.push_remote_voice(sender_id, pos, &ulaw);
                        }
                        if let Some(rp) = self.remotes.get_mut(&sender_id) {
                            rp.last_voice_at = Some(now);
                        }
                    }
                }
                ClientEvent::WorldSync {
                    level_hash,
                    seq,
                    payload,
                } => {
                    if self.is_client_only() {
                        self.pending_world_sync = Some((level_hash, seq, payload));
                    }
                }
                ClientEvent::WorldAction {
                    player_id,
                    kind,
                    a,
                    b,
                } => {
                    if self.is_host() {
                        self.pending_host_actions.push((player_id, kind, a, b));
                    }
                }
                ClientEvent::LevelTransitionReq {
                    player_id: _,
                    level,
                    clean,
                } => {
                    if self.is_host() {
                        self.pending_host_level_req = Some((level, clean));
                    }
                }
                ClientEvent::LobbyConfig(bytes) => {
                    if let Some(cfg) = game_modes::LobbySettings::decode(&bytes) {
                        self.voice_settings.enabled = cfg.proximity_voice;
                        self.voice_settings.proximity_range = cfg.voice_range;
                        self.voice.update_settings(&self.voice_settings);
                        self.settings = cfg;
                        self.set_notice(format!(
                            "Lobby mode synced: {}",
                            self.settings.game_mode.label()
                        ));
                    }
                }
                ClientEvent::CharacterSync {
                    player_id,
                    character_id,
                } => {
                    if Some(player_id) != self.local_id {
                        self.remote_characters.insert(player_id, character_id);
                    }
                }
                ClientEvent::ModeSync { mode, payload } => {
                    if self.is_client_only() {
                        match game_modes::GameMode::from_u8(mode) {
                            game_modes::GameMode::Sandbox => {
                                if let Ok(sync) =
                                    serde_json::from_slice::<game_modes::SandboxSyncState>(&payload)
                                {
                                    self.sandbox.apply_sync_state(sync);
                                } else if let Ok(objs) =
                                    serde_json::from_slice::<Vec<game_modes::SandboxObject>>(&payload)
                                {
                                    self.sandbox.objects = objs;
                                }
                            }
                            game_modes::GameMode::PropHunt => {
                                let lid = self.local_id.unwrap_or(0);
                                if let Ok(sync) =
                                    serde_json::from_slice::<game_modes::PropHuntSyncState>(&payload)
                                {
                                    self.prop_hunt.apply_sync_state(lid, sync);
                                } else if let Ok((phase, timer, round)) =
                                    serde_json::from_slice::<(game_modes::PropHuntPhase, f32, u32)>(&payload)
                                {
                                    self.prop_hunt.phase = phase;
                                    self.prop_hunt.timer = timer;
                                    self.prop_hunt.round_number = round;
                                }
                            }
                            game_modes::GameMode::CampaignCoop => {}
                        }
                    }
                }
                ClientEvent::ModeAction {
                    mode,
                    player_id,
                    payload,
                } => {
                    if self.is_host() {
                        match game_modes::GameMode::from_u8(mode) {
                            game_modes::GameMode::Sandbox => {
                                if let Ok(act) =
                                    serde_json::from_slice::<game_modes::SandboxClientAction>(&payload)
                                {
                                    let cfg = self.settings.sandbox.clone();
                                    self.sandbox.apply_client_action(
                                        player_id,
                                        act,
                                        &cfg,
                                        &mut self.characters,
                                    );
                                }
                            }
                            game_modes::GameMode::PropHunt => {
                                if let Ok(act) =
                                    serde_json::from_slice::<game_modes::PropHuntClientAction>(&payload)
                                {
                                    let lid = self.local_id.unwrap_or(0);
                                    let mut positions: HashMap<u8, [f32; 3]> = self
                                        .remotes
                                        .iter()
                                        .map(|(&id, rp)| (id, rp.render_pos))
                                        .collect();
                                    positions.insert(lid, player_pos);
                                    self.prop_hunt.sync_local_entry(lid);
                                    self.prop_hunt.apply_client_action(
                                        player_id,
                                        act,
                                        &positions,
                                        &self.settings.prop_hunt,
                                    );
                                    if let Some(me) = self.prop_hunt.players.get(&lid) {
                                        self.prop_hunt.local_team = me.team;
                                        self.prop_hunt.local_hp = me.hp;
                                        self.prop_hunt.local_alive = me.alive;
                                    }
                                }
                            }
                            game_modes::GameMode::CampaignCoop => {}
                        }
                    }
                }
                ClientEvent::Disconnected(reason) => {
                    disconnect_reason = Some(reason);
                }
            }
        }

        if let Some(reason) = disconnect_reason {
            self.last_error = Some(reason.clone());
            self.disconnect();
            self.push_system_chat(reason);
        }

        if presence_dirty {
            self.sync_discord_presence();
        }

        // Interpolate all remote players smoothly every frame
        for rp in self.remotes.values_mut() {
            rp.interpolate(dt);
        }

        // Send local player pose at 40 Hz + mode sync + client mode actions + voice frames
        let lid = self.local_id.unwrap_or(0);
        if self.is_host() {
            // Host never needs to re-forward its own local Sandbox actions to itself
            self.sandbox.pending_client_actions.clear();
        }
        if let Some(client) = &self.client {
            if self.is_host() {
                let mode_due = match self.settings.game_mode {
                    game_modes::GameMode::Sandbox => {
                        self.sandbox.sync_dirty
                            || (!self.sandbox.objects.is_empty()
                                && now.duration_since(self.last_mode_sync_sent)
                                    >= Duration::from_millis(120))
                            || now.duration_since(self.last_mode_sync_sent)
                                >= Duration::from_millis(450)
                    }
                    game_modes::GameMode::PropHunt => {
                        self.prop_hunt.sync_dirty
                            || now.duration_since(self.last_mode_sync_sent)
                                >= Duration::from_millis(220)
                    }
                    game_modes::GameMode::CampaignCoop => false,
                };
                if mode_due {
                    self.last_mode_sync_sent = now;
                    match self.settings.game_mode {
                        game_modes::GameMode::Sandbox => {
                            self.sandbox.sync_dirty = false;
                            let sync = self.sandbox.capture_sync_state();
                            if let Ok(bytes) = serde_json::to_vec(&sync) {
                                client.send_mode_sync(game_modes::GameMode::Sandbox as u8, bytes);
                            }
                        }
                        game_modes::GameMode::PropHunt => {
                            self.prop_hunt.sync_dirty = false;
                            self.prop_hunt.sync_local_entry(lid);
                            let sync = self.prop_hunt.capture_sync_state();
                            if let Ok(bytes) = serde_json::to_vec(&sync) {
                                client.send_mode_sync(game_modes::GameMode::PropHunt as u8, bytes);
                            }
                        }
                        game_modes::GameMode::CampaignCoop => {}
                    }
                }
            } else if self.is_client_only() && self.settings.game_mode == game_modes::GameMode::Sandbox {
                // Forward client Sandbox actions reliably to the authoritative host!
                for act in std::mem::take(&mut self.sandbox.pending_client_actions) {
                    if let Ok(bytes) = serde_json::to_vec(&act) {
                        client.send_mode_action(game_modes::GameMode::Sandbox as u8, bytes);
                    }
                }
            }
            let lh = level_hash(&self.current_level);
            for frame in self.voice.drain_captured_frames() {
                client.send_voice(player_pos, lh, frame);
            }
            if now.duration_since(self.last_state_send) >= Duration::from_millis(25) {
                self.last_state_send = now;
                let mut flags = 0u8;
                if grounded {
                    flags |= FLAG_GROUNDED;
                } else {
                    flags |= FLAG_JUMPING;
                }
                if spinning {
                    flags |= FLAG_SPINNING;
                }
                if spraying_ink == Some(0) {
                    flags |= FLAG_SPRAY_PAINT;
                } else if spraying_ink == Some(1) {
                    flags |= FLAG_SPRAY_THINNER;
                }
                if self.voice.is_speaking() {
                    flags |= FLAG_SPEAKING;
                }
                let horiz_speed = (player_vel[0] * player_vel[0] + player_vel[2] * player_vel[2]).sqrt();
                client.send_state(NetPlayerState {
                    id: self.local_id.unwrap_or(0),
                    color_slot: self.local_color_slot,
                    pos: player_pos,
                    vel: player_vel,
                    yaw: player_yaw,
                    flags,
                    anim_speed: horiz_speed,
                    anim_clip_hash,
                    anim_time,
                    level_hash: lh,
                });
            }
        } else {
            self.sandbox.pending_client_actions.clear();
            // Drain loopback frames cleanly when offline so buffer never stalls
            let _ = self.voice.drain_captured_frames();
        }
    }

    fn apply_roster(&mut self, players: Vec<protocol::PlayerInfo>) {
        let mut active_ids = HashSet::new();
        for p in players {
            if Some(p.id) == self.local_id {
                self.local_color_slot = p.color_slot;
                self.username = p.username;
                continue;
            }
            active_ids.insert(p.id);
            self.remotes
                .entry(p.id)
                .and_modify(|rp| {
                    rp.info = p.clone();
                })
                .or_insert_with(|| RemotePlayer::from_info(p));
        }
        self.remotes.retain(|id, _| active_ids.contains(id));
    }

    /// Recolor a single Mickey draw's shorts texture to the chosen multiplayer pants color slot.
    pub fn recolor_draw_pants(&mut self, draw: &mut GpuDrawCommand, color_slot: u8) {
        self.pants_cache.apply_to_draw(draw, color_slot);
    }

    /// Append a local split-screen Player 2 Mickey onto `draws` with P2's own Havok clip,
    /// camera-specific ear pose, paintbrush, and distinct royal-blue pants color.
    #[allow(clippy::too_many_arguments)]
    pub fn append_split_p2_draws(
        &mut self,
        world: &mut super::assets::World,
        lit_player_templates: &[(usize, GpuDrawCommand)],
        ear_pose: &mut Option<super::ears::Pose>,
        ear_camera: super::ears::EarTransform,
        view: &[f32; 16],
        pos: [f32; 3],
        yaw: f32,
        anim_clip_hash: u32,
        anim_time: f32,
        flags: u8,
        draws: &mut Vec<GpuDrawCommand>,
    ) {
        // Append P2 using Prop Hunt disguise, Cross-Game Custom Character, or animated blue-pants Mickey
        if self.settings.game_mode == game_modes::GameMode::PropHunt
            && self.prop_hunt.p2_team == game_modes::PropHuntTeam::Prop
            && self.prop_hunt.p2_alive
        {
            if let Some(prop) = self.prop_hunt.prop_by_id(self.prop_hunt.p2_prop_id) {
                let prop_yaw = if self.prop_hunt.p2_prop_locked {
                    self.prop_hunt.p2_locked_yaw
                } else {
                    yaw
                };
                prop.append_at(pos, prop_yaw, 1.0, false, draws);
                return;
            }
        }
        if self.settings.custom_characters_enabled && !self.p2_custom_character.is_empty() {
            let cid = self.p2_custom_character.clone();
            let grounded = (flags & FLAG_GROUNDED) != 0;
            let spinning = (flags & FLAG_SPINNING) != 0;
            let speed = if (flags & FLAG_JUMPING) != 0 { 3.5 } else { 2.0 };
            if self
                .characters
                .append_character_draws_with_pose(
                    2, &cid, pos, yaw, speed, grounded, spinning, anim_time, 1.0, None, None, draws,
                )
                .is_some()
            {
                return;
            }
        }
        if lit_player_templates.is_empty() {
            return;
        }
        let local_color = self.local_color_slot();
        let p2_color = if local_color == 1 { 2 } else { 1 };
        append_remote_player_draws(
            &mut self.pants_cache,
            world,
            lit_player_templates,
            ear_pose,
            ear_camera,
            view,
            pos,
            yaw,
            anim_clip_hash,
            anim_time,
            0.0,
            0.0,
            p2_color,
            flags,
            draws,
        );
    }

    /// Play an authentic sound from the local Custom Character's own `.bnk` audio bank (when active).
    pub fn play_local_character_cue(&mut self, cue: custom_characters::CharacterAudioCue) {
        if self.settings.custom_characters_enabled && !self.local_custom_character.is_empty() {
            let cid = self.local_custom_character.clone();
            self.characters.play_character_cue(&cid, cue);
        }
    }

    /// Outcome of replacing P1's default Mickey mesh with a Prop Hunt disguise or Custom Character.
    pub fn apply_shadow_override(
        frame: &mut Option<std::sync::Arc<crate::render_support::model_shadow::Frame>>,
        draws: &[GpuDrawCommand],
        range: std::ops::Range<usize>,
    ) {
        let Some(existing) = frame.as_ref() else {
            return;
        };
        let casters: Vec<crate::render_support::model_shadow::Caster> = draws
            .get(range)
            .unwrap_or(&[])
            .iter()
            .filter(|d| !d.indices.is_empty() && !d.v_data.is_empty())
            .map(|d| crate::render_support::model_shadow::Caster {
                vertices: d.v_data.clone(),
                indices: d.indices.clone(),
                model: d.trans_mat,
            })
            .collect();
        if casters.is_empty() {
            *frame = None;
            return;
        }
        let mut updated = (**existing).clone();
        updated.casters = casters;
        *frame = Some(std::sync::Arc::new(updated));
    }

    /// Replace P1's default Mickey draws with either a Prop Hunt disguise prop (hiding BOTH Mickey &
    /// Magic Brush cleanly, returning `P1SwapOutcome::DisguisedProp` so drop shadow is also disabled!)
    /// or a true Cross-Game Custom Character swap (re-parenting the Magic Brush into the character's
    /// OWN live right-hand bone, or hiding it if they have no hand bone, and driving Mickey-compatible
    /// rigs directly from Mickey's live Havok behavior pose!).
    #[allow(clippy::too_many_arguments)]
    pub fn apply_local_mode_and_character_em1(
        &mut self,
        player_draw_indices: &[usize],
        brush_draw_indices: &[usize],
        p1_pos: [f32; 3],
        p1_yaw: f32,
        p1_speed: f32,
        p1_grounded: bool,
        p1_spinning: bool,
        anim_time: f32,
        live_player_pose: Option<&[epic_mickey_lib_rs::hkx_file::HkxBone]>,
        mickey_ref_bones: Option<&[epic_mickey_lib_rs::hkx_file::HkxBone]>,
        draws: &mut Vec<GpuDrawCommand>,
    ) -> P1SwapOutcome {
        if let Some(req_cid) = self.sandbox.pending_play_as_character.take() {
            self.settings.custom_characters_enabled = true;
            self.set_local_custom_character(req_cid);
        }
        let mut outcome = P1SwapOutcome::None;
        let start = draws.len();
        if self.settings.game_mode == game_modes::GameMode::PropHunt
            && self.prop_hunt.local_team == game_modes::PropHuntTeam::Prop
            && self.prop_hunt.local_alive
        {
            if let Some(prop) = self.prop_hunt.prop_by_id(self.prop_hunt.local_prop_id) {
                let pyaw = if self.prop_hunt.local_prop_locked {
                    self.prop_hunt.local_locked_yaw
                } else {
                    p1_yaw
                };
                prop.append_at(p1_pos, pyaw, 1.0, false, draws);
                // Hide BOTH Mickey body AND Magic Brush completely while disguised as a Prop!
                for &idx in player_draw_indices.iter().chain(brush_draw_indices.iter()) {
                    if let Some(d) = draws.get_mut(idx) {
                        d.indices = std::sync::Arc::new(Vec::new());
                    }
                }
                outcome = P1SwapOutcome::DisguisedProp;
            }
        } else if self.settings.custom_characters_enabled && !self.local_custom_character.is_empty() {
            let cid = self.local_custom_character.clone();
            if let Some(hand_world_opt) = self.characters.append_character_draws_with_pose(
                1,
                &cid,
                p1_pos,
                p1_yaw,
                p1_speed,
                p1_grounded,
                p1_spinning,
                anim_time,
                1.0,
                live_player_pose,
                mickey_ref_bones,
                draws,
            ) {
                for &idx in player_draw_indices {
                    if let Some(d) = draws.get_mut(idx) {
                        d.indices = std::sync::Arc::new(Vec::new());
                    }
                }
                // Re-attach the Magic Brush directly to the swapped character's live right-hand bone!
                // If the character has no hand bone, hide the brush so it never floats in midair.
                match hand_world_opt {
                    Some(hand_mat) => {
                        for &idx in brush_draw_indices {
                            if let Some(d) = draws.get_mut(idx) {
                                d.trans_mat = hand_mat;
                            }
                        }
                    }
                    None => {
                        for &idx in brush_draw_indices {
                            if let Some(d) = draws.get_mut(idx) {
                                d.indices = std::sync::Arc::new(Vec::new());
                            }
                        }
                    }
                }
                outcome = P1SwapOutcome::CustomCharacter { range: start..draws.len() };
            }
        }
        if self.settings.game_mode == game_modes::GameMode::Sandbox {
            self.sandbox
                .append_draws(&mut self.characters, anim_time, draws);
        }
        outcome
    }

    /// Apply Prop Hunt disguise, Cross-Game Custom Characters, Sandbox objects, and ALL remote
    /// online players into EM2's visible draw slice!
    #[allow(clippy::too_many_arguments)]
    pub fn apply_em2_multiplayer_draws(
        &mut self,
        p1_vis_indices: &[usize],
        p1_brush_vis_indices: &[usize],
        p1_pos: [f32; 3],
        p1_yaw: f32,
        p1_speed: f32,
        p1_grounded: bool,
        p1_spinning: bool,
        anim_time: f32,
        p1_matrix: [f32; 16],
        p1_template_draws: &[GpuDrawCommand],
        visible: &mut Vec<GpuDrawCommand>,
    ) -> P1SwapOutcome {
        if let Some(req_cid) = self.sandbox.pending_play_as_character.take() {
            self.settings.custom_characters_enabled = true;
            self.set_local_custom_character(req_cid);
        }
        // 1. Local P1 custom character or Prop Hunt disguise
        let mut outcome = P1SwapOutcome::None;
        let start = visible.len();
        if self.settings.game_mode == game_modes::GameMode::PropHunt
            && self.prop_hunt.local_team == game_modes::PropHuntTeam::Prop
            && self.prop_hunt.local_alive
        {
            if let Some(prop) = self.prop_hunt.prop_by_id(self.prop_hunt.local_prop_id) {
                let pyaw = if self.prop_hunt.local_prop_locked {
                    self.prop_hunt.local_locked_yaw
                } else {
                    p1_yaw
                };
                prop.append_at(p1_pos, pyaw, 1.0, false, visible);
                for &idx in p1_vis_indices.iter().chain(p1_brush_vis_indices.iter()) {
                    if let Some(d) = visible.get_mut(idx) {
                        d.indices = std::sync::Arc::new(Vec::new());
                    }
                }
                outcome = P1SwapOutcome::DisguisedProp;
            }
        } else if self.settings.custom_characters_enabled && !self.local_custom_character.is_empty() {
            let cid = self.local_custom_character.clone();
            if let Some(hand_world_opt) = self.characters.append_character_draws_with_pose(
                1, &cid, p1_pos, p1_yaw, p1_speed, p1_grounded, p1_spinning, anim_time, 1.0, None, None, visible,
            ) {
                for &idx in p1_vis_indices {
                    if let Some(d) = visible.get_mut(idx) {
                        d.indices = std::sync::Arc::new(Vec::new());
                    }
                }
                match hand_world_opt {
                    Some(hand_mat) => {
                        for &idx in p1_brush_vis_indices {
                            if let Some(d) = visible.get_mut(idx) {
                                d.trans_mat = hand_mat;
                            }
                        }
                    }
                    None => {
                        for &idx in p1_brush_vis_indices {
                            if let Some(d) = visible.get_mut(idx) {
                                d.indices = std::sync::Arc::new(Vec::new());
                            }
                        }
                    }
                }
                outcome = P1SwapOutcome::CustomCharacter { range: start..visible.len() };
            }
        }

        // 2. Render all online remote players in this EM2 level!
        // While local player is a blindfolded Hunter in Prop Hunt, NEVER render remote players!
        let blindfolded_hunter = self.settings.game_mode == game_modes::GameMode::PropHunt
            && self.prop_hunt.is_hunter_blindfolded(true);
        if self.is_online() && !blindfolded_hunter {
            let my_lh = level_hash(&self.current_level);
            let mut remote_ids: Vec<u8> = self.remotes.keys().copied().collect();
            remote_ids.sort_unstable();
            for id in remote_ids {
                let Some(rp) = self.remotes.get(&id) else {
                    continue;
                };
                if !rp.has_state || rp.level_hash != my_lh {
                    continue;
                }
                // Prop Hunt: render remote Props strictly as their disguised prop (zero brush/Mickey/ears!)
                if self.settings.game_mode == game_modes::GameMode::PropHunt {
                    if let Some(st) = self.prop_hunt.players.get(&id) {
                        if !st.alive {
                            continue;
                        }
                        if let Some((prop, pst)) = self.prop_hunt.prop_for_player(id) {
                            let pyaw = if pst.prop_locked { pst.locked_yaw } else { rp.render_yaw };
                            prop.append_at(rp.render_pos, pyaw, 1.0, false, visible);
                            continue;
                        }
                    }
                }
                let custom_id = self.remote_characters.get(&id).cloned().unwrap_or_default();
                let grounded = (rp.flags & FLAG_GROUNDED) != 0;
                let spinning = (rp.flags & FLAG_SPINNING) != 0;
                let actor_key = 0x2000_0000 | (id as u64);
                if self.settings.custom_characters_enabled && !custom_id.is_empty() {
                    if self
                        .characters
                        .append_character_draws_with_pose(
                            actor_key,
                            &custom_id,
                            rp.render_pos,
                            rp.render_yaw,
                            rp.anim_speed,
                            grounded,
                            spinning,
                            rp.render_anim_time,
                            1.0,
                            None,
                            None,
                            visible,
                        )
                        .is_some()
                    {
                        continue;
                    }
                }
                // Fallback: clone P1's EM2 Mickey templates repositioned to remote player + unique pants color!
                if !p1_template_draws.is_empty() {
                    let (sy, cy) = rp.render_yaw.sin_cos();
                    let rm = [
                        cy, 0., -sy, 0., 0., 1., 0., 0., sy, 0., cy, 0.,
                        rp.render_pos[0], rp.render_pos[1], rp.render_pos[2], 1.,
                    ];
                    if let Ok(delta) = super::model_body_binding::delta(&p1_matrix, &rm) {
                        for base in p1_template_draws {
                            let mut d = base.clone();
                            d.trans_mat = super::havok_2012_geometry::compose(&delta, &d.trans_mat);
                            self.pants_cache.apply_to_draw(&mut d, rp.info.color_slot);
                            visible.push(d);
                        }
                    }
                }
            }
        }

        // 3. Sandbox spawned objects
        if self.settings.game_mode == game_modes::GameMode::Sandbox {
            self.sandbox
                .append_draws(&mut self.characters, anim_time, visible);
        }
        outcome
    }

    /// Apply the local player's unique pants color to Mickey's draws AND append all remote Mickeys
    /// in the same level — each independently animated, rotated, ear-billboarded to the local camera,
    /// holding their own paintbrush, and wearing their own unique pants color.
    pub fn apply_player_draws(
        &mut self,
        world: &mut super::assets::World,
        draws: &mut Vec<GpuDrawCommand>,
        ear_camera: super::ears::EarTransform,
        view: &[f32; 16],
    ) {
        let online = self.is_online();
        if !online && self.chosen_color_slot.is_none() {
            return;
        }
        let local_color = self.local_color_slot();
        // Snapshot the SH-lit Mickey material templates before recoloring local Mickey's pants
        let lit_player_templates: Vec<(usize, GpuDrawCommand)> = if online {
            world
                .player_draws
                .iter()
                .filter_map(|&idx| draws.get(idx).cloned().map(|d| (idx, d)))
                .collect()
        } else {
            Vec::new()
        };

        // Recolor local player's pants to match their chosen or assigned unique color slot
        for &idx in &world.player_draws {
            if let Some(d) = draws.get_mut(idx) {
                self.pants_cache.apply_to_draw(d, local_color);
            }
        }

        if !online || lit_player_templates.is_empty() {
            return;
        }
        // Blindfolded Hunters in Prop Hunt NEVER see remote players until Hide Phase ends!
        if self.settings.game_mode == game_modes::GameMode::PropHunt
            && self.prop_hunt.is_hunter_blindfolded(true)
        {
            return;
        }
        let my_level_hash = level_hash(&self.current_level);

        // Render every remote player currently in this level with their OWN Prop Hunt disguise,
        // Cross-Game Custom Character (unique per-player animation tracker!), or animated Mickey
        let mut remote_ids: Vec<u8> = self.remotes.keys().copied().collect();
        remote_ids.sort_unstable();
        for id in remote_ids {
            let Some(rp) = self.remotes.get(&id) else {
                continue;
            };
            if !rp.has_state || rp.level_hash != my_level_hash {
                continue;
            }
            if self.settings.game_mode == game_modes::GameMode::PropHunt {
                if let Some(st) = self.prop_hunt.players.get(&id) {
                    if !st.alive {
                        continue;
                    }
                    if let Some((prop, pst)) = self.prop_hunt.prop_for_player(id) {
                        let pyaw = if pst.prop_locked { pst.locked_yaw } else { rp.render_yaw };
                        prop.append_at(rp.render_pos, pyaw, 1.0, false, draws);
                        continue;
                    }
                }
            }
            if self.settings.custom_characters_enabled {
                if let Some(cid) = self.remote_characters.get(&id).filter(|s| !s.is_empty()).cloned() {
                    let grounded = (rp.flags & FLAG_GROUNDED) != 0;
                    let spinning = (rp.flags & FLAG_SPINNING) != 0;
                    let actor_key = 0x2000_0000 | (id as u64);
                    if self
                        .characters
                        .append_character_draws_with_pose(
                            actor_key,
                            &cid,
                            rp.render_pos,
                            rp.render_yaw,
                            rp.anim_speed,
                            grounded,
                            spinning,
                            rp.render_anim_time,
                            1.0,
                            None,
                            None,
                            draws,
                        )
                        .is_some()
                    {
                        continue;
                    }
                }
            }
            let ear_entry = self.remote_ears.entry(id).or_insert(None);
            let cam_copy = super::ears::EarTransform {
                rotation: ear_camera.rotation,
                position: ear_camera.position,
            };
            append_remote_player_draws(
                &mut self.pants_cache,
                world,
                &lit_player_templates,
                ear_entry,
                cam_copy,
                view,
                rp.render_pos,
                rp.render_yaw,
                rp.anim_clip_hash,
                rp.render_anim_time,
                rp.anim_speed,
                rp.vel[1],
                rp.info.color_slot,
                rp.flags,
                draws,
            );
        }
    }

    /// Draw floating overhead usernames (colored to match each player's unique pants color,
    /// strictly hidden for opposing Props in Prop Hunt!), world-space overhead chat bubbles,
    /// text chat overlay, Discord join-request toast, voice HUD badge, and F9 lobby window.
    pub fn draw_overlays(
        &mut self,
        ui: &mut egui::Ui,
        viewport: egui::Rect,
        view_projection: &[f32; 16],
        local_pos: [f32; 3],
    ) {
        self.draw_nameplates(ui, viewport, view_projection, local_pos);
        self.draw_chat_bubbles(ui, viewport, view_projection, local_pos);
        self.draw_top_right_badge(ui.ctx(), viewport);
        self.draw_discord_request_toast(ui.ctx(), viewport);
        self.draw_chat_overlay(ui.ctx(), viewport);
        self.draw_floating_lobby_window(ui.ctx());
    }

    fn project_world_to_viewport(
        world_pos: [f32; 3],
        viewport: egui::Rect,
        view_projection: &[f32; 16],
    ) -> Option<egui::Pos2> {
        let clip: [f32; 4] = std::array::from_fn(|row| {
            view_projection[row] * world_pos[0]
                + view_projection[4 + row] * world_pos[1]
                + view_projection[8 + row] * world_pos[2]
                + view_projection[12 + row]
        });
        if !clip.iter().all(|v| v.is_finite())
            || clip[3] <= 0.1
            || clip[0].abs() > clip[3] * 1.15
            || clip[1].abs() > clip[3] * 1.15
            || clip[2].abs() > clip[3]
        {
            return None;
        }
        Some(
            viewport.center()
                + egui::vec2(
                    0.5 * viewport.width() * clip[0] / clip[3],
                    -0.5 * viewport.height() * clip[1] / clip[3],
                ),
        )
    }

    /// Returns `true` if a remote player's overhead nameplate / speech bubble should be hidden
    /// to protect Prop Hunt stealth (Hunters NEVER see tags/bubbles on disguised Props!).
    fn hide_overhead_in_prop_hunt(&self, remote_id: u8) -> bool {
        if self.settings.game_mode != game_modes::GameMode::PropHunt {
            return false;
        }
        if self.prop_hunt.is_hunter_blindfolded(true) {
            return true;
        }
        let remote_team = self
            .prop_hunt
            .players
            .get(&remote_id)
            .map(|s| s.team)
            .unwrap_or(game_modes::PropHuntTeam::Prop);
        // Hide ALL opposing-team nameplates & chat bubbles (and NEVER show any tag over a Prop to a Hunter!)
        remote_team != self.prop_hunt.local_team
            || (self.prop_hunt.local_team == game_modes::PropHuntTeam::Hunter
                && remote_team == game_modes::PropHuntTeam::Prop)
    }

    fn draw_nameplates(
        &self,
        ui: &egui::Ui,
        viewport: egui::Rect,
        view_projection: &[f32; 16],
        local_pos: [f32; 3],
    ) {
        if !self.is_online() {
            return;
        }
        if self.settings.game_mode == game_modes::GameMode::PropHunt
            && self.prop_hunt.is_hunter_blindfolded(true)
        {
            return;
        }
        let my_level_hash = level_hash(&self.current_level);
        let now = Instant::now();
        let painter = ui.painter().with_clip_rect(viewport);

        for (&id, rp) in &self.remotes {
            if !rp.has_state || rp.level_hash != my_level_hash {
                continue;
            }
            if self.hide_overhead_in_prop_hunt(id) {
                continue;
            }
            if self.settings.game_mode == game_modes::GameMode::PropHunt
                && self.prop_hunt.players.get(&id).is_some_and(|s| !s.alive)
            {
                continue;
            }
            let head = [rp.render_pos[0], rp.render_pos[1] + 2.15, rp.render_pos[2]];
            let dx = head[0] - local_pos[0];
            let dy = head[1] - local_pos[1];
            let dz = head[2] - local_pos[2];
            let dist = (dx * dx + dy * dy + dz * dz).sqrt();
            if dist > 70.0 {
                continue;
            }
            let Some(screen_pos) = Self::project_world_to_viewport(head, viewport, view_projection)
            else {
                continue;
            };

            let pcol = pants_color(rp.info.color_slot);
            let speaking = rp.is_speaking(now);
            let label = if speaking {
                format!("● {} [VOICE]", rp.info.username)
            } else {
                format!("● {}", rp.info.username)
            };
            let font_size = (15.5 - dist * 0.08).clamp(11.0, 15.5);
            let galley = painter.layout_no_wrap(
                label,
                egui::FontId::proportional(font_size),
                pcol.text_color(),
            );
            let pad = egui::vec2(8.0, 3.5);
            let pill_size = galley.size() + pad * 2.0;
            let pill_rect = egui::Rect::from_center_size(screen_pos, pill_size);

            painter.rect_filled(
                pill_rect,
                6.0,
                egui::Color32::from_rgba_unmultiplied(12, 15, 22, 205),
            );
            let stroke_col = if speaking {
                egui::Color32::from_rgb(90, 240, 130)
            } else {
                pcol.egui_color()
            };
            painter.rect_stroke(
                pill_rect,
                6.0,
                egui::Stroke::new(if speaking { 2.0 } else { 1.3 }, stroke_col),
                egui::StrokeKind::Inside,
            );
            painter.galley(pill_rect.min + pad, galley, pcol.text_color());
        }
    }

    /// Render crisp world-space speech bubbles above speaking players' heads (both local & remote!).
    fn draw_chat_bubbles(
        &mut self,
        ui: &egui::Ui,
        viewport: egui::Rect,
        view_projection: &[f32; 16],
        local_pos: [f32; 3],
    ) {
        let now = Instant::now();
        self.chat_bubbles
            .retain(|_, b| now.duration_since(b.created_at).as_secs_f32() < CHAT_BUBBLE_SECS);
        if self
            .local_chat_bubble
            .as_ref()
            .is_some_and(|b| now.duration_since(b.created_at).as_secs_f32() >= CHAT_BUBBLE_SECS)
        {
            self.local_chat_bubble = None;
        }
        if self.settings.game_mode == game_modes::GameMode::PropHunt
            && self.prop_hunt.is_hunter_blindfolded(true)
        {
            return;
        }

        let painter = ui.painter().with_clip_rect(viewport);
        let draw_one = |world_pos: [f32; 3], bubble: &ChatBubble, y_offset: f32| {
            let age = now.duration_since(bubble.created_at).as_secs_f32();
            let fade = if age > CHAT_BUBBLE_SECS - 1.2 {
                ((CHAT_BUBBLE_SECS - age) / 1.2).clamp(0.0, 1.0)
            } else {
                1.0
            };
            if fade <= 0.02 {
                return;
            }
            let head = [world_pos[0], world_pos[1] + y_offset, world_pos[2]];
            let Some(anchor) = Self::project_world_to_viewport(head, viewport, view_projection)
            else {
                return;
            };
            let pcol = pants_color(bubble.color_slot);
            let bg_a = (225.0 * fade) as u8;
            let fg_a = (255.0 * fade) as u8;
            let text_col = egui::Color32::from_rgba_unmultiplied(244, 248, 255, fg_a);
            let galley = painter.layout(
                bubble.text.clone(),
                egui::FontId::proportional(13.5),
                text_col,
                220.0,
            );
            let pad = egui::vec2(10.0, 6.0);
            let size = galley.size() + pad * 2.0;
            let tail_h = 7.0;
            let rect = egui::Rect::from_center_size(
                egui::pos2(anchor.x, anchor.y - size.y * 0.5 - tail_h),
                size,
            );
            let bg = egui::Color32::from_rgba_unmultiplied(15, 20, 30, bg_a);
            let border = pcol.egui_color().gamma_multiply(fade);
            painter.rect_filled(rect, 8.0, bg);
            painter.rect_stroke(
                rect,
                8.0,
                egui::Stroke::new(1.5, border),
                egui::StrokeKind::Inside,
            );
            // Speech-bubble pointer triangle pointing down toward the player's head
            let tip = egui::pos2(anchor.x, rect.bottom() + tail_h);
            let left = egui::pos2(anchor.x - 6.0, rect.bottom() - 1.0);
            let right = egui::pos2(anchor.x + 6.0, rect.bottom() - 1.0);
            painter.add(egui::Shape::convex_polygon(
                vec![left, right, tip],
                bg,
                egui::Stroke::new(1.2, border),
            ));
            painter.galley(rect.min + pad, galley, text_col);
        };

        // Local player's own chat bubble (visible right above your head!)
        if let Some(ref b) = self.local_chat_bubble {
            let y_off = if self.settings.game_mode == game_modes::GameMode::PropHunt
                && self.prop_hunt.local_team == game_modes::PropHuntTeam::Prop
            {
                self.prop_hunt
                    .prop_by_id(self.prop_hunt.local_prop_id)
                    .map_or(1.6, |p| p.height + 0.55)
            } else {
                2.05
            };
            draw_one(local_pos, b, y_off);
        }

        // Remote players' chat bubbles (respecting Prop Hunt stealth!)
        let my_lh = level_hash(&self.current_level);
        for (&id, bubble) in &self.chat_bubbles {
            if self.hide_overhead_in_prop_hunt(id) {
                continue;
            }
            let Some(rp) = self.remotes.get(&id) else {
                continue;
            };
            if !rp.has_state || rp.level_hash != my_lh {
                continue;
            }
            let dx = rp.render_pos[0] - local_pos[0];
            let dy = rp.render_pos[1] - local_pos[1];
            let dz = rp.render_pos[2] - local_pos[2];
            if dx * dx + dy * dy + dz * dz > 55.0 * 55.0 {
                continue;
            }
            draw_one(rp.render_pos, bubble, 2.55);
        }
    }

    fn draw_top_right_badge(&mut self, ctx: &egui::Context, viewport: egui::Rect) {
        let pos = egui::pos2(viewport.right() - 12.0, viewport.top() + 12.0);
        egui::Area::new(egui::Id::new("blotworx_mp_badge"))
            .order(egui::Order::Foreground)
            .pivot(egui::Align2::RIGHT_TOP)
            .fixed_pos(pos)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(egui::Color32::from_rgba_unmultiplied(15, 19, 27, 210))
                    .stroke(egui::Stroke::new(
                        1.0,
                        if self.is_online() {
                            pants_color(self.local_color_slot()).egui_color()
                        } else {
                            egui::Color32::from_rgb(65, 74, 86)
                        },
                    ))
                    .corner_radius(8.0)
                    .inner_margin(egui::Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            if self.is_online() {
                                let pcol = pants_color(self.local_color_slot());
                                let status_lbl = match &self.state {
                                    ConnectionState::HostingRoom { room_code, .. } => format!(
                                        "● {room_code} · {}/{}",
                                        self.player_count(),
                                        MAX_PLAYERS
                                    ),
                                    ConnectionState::Connected { addr }
                                        if relay::is_room_code_target(addr) =>
                                    {
                                        format!(
                                            "● {addr} · {}/{}",
                                            self.player_count(),
                                            MAX_PLAYERS
                                        )
                                    }
                                    _ => format!(
                                        "● ONLINE {}/{}",
                                        self.player_count(),
                                        MAX_PLAYERS
                                    ),
                                };
                                ui.colored_label(pcol.text_color(), status_lbl);
                                if self.voice_settings.enabled {
                                    let (v_lbl, v_col) = if self.voice_settings.mic_muted {
                                        ("MIC MUTED", egui::Color32::from_rgb(220, 90, 90))
                                    } else if self.voice.is_speaking() {
                                        ("SPEAKING", egui::Color32::from_rgb(85, 240, 125))
                                    } else if self.voice_settings.push_to_talk {
                                        ("[V] Voice", egui::Color32::from_rgb(175, 185, 200))
                                    } else {
                                        ("Open Mic", egui::Color32::from_rgb(120, 215, 160))
                                    };
                                    ui.separator();
                                    ui.colored_label(v_col, v_lbl);
                                }
                            } else {
                                ui.weak("Offline");
                            }
                            ui.separator();
                            if ui.small_button("Multiplayer · F9").clicked() {
                                self.panel_open = !self.panel_open;
                            }
                        });
                    });
            });
    }

    fn draw_discord_request_toast(&mut self, ctx: &egui::Context, viewport: egui::Rect) {
        if self.pending_discord_requests.is_empty() {
            return;
        }
        let req = self.pending_discord_requests[0].clone();
        egui::Area::new(egui::Id::new("blotworx_discord_req"))
            .order(egui::Order::Foreground)
            .pivot(egui::Align2::CENTER_TOP)
            .fixed_pos(egui::pos2(viewport.center().x, viewport.top() + 14.0))
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(egui::Color32::from_rgb(28, 32, 48))
                    .stroke(egui::Stroke::new(1.5, egui::Color32::from_rgb(88, 101, 242)))
                    .corner_radius(8.0)
                    .inner_margin(egui::Margin::symmetric(14, 8))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.colored_label(
                                egui::Color32::from_rgb(138, 150, 255),
                                format!("Discord Invite Request: {} wants to join!", req.username),
                            );
                            if ui.button("Accept").clicked() {
                                self.discord.respond_join_request(&req.user_id, true);
                                self.pending_discord_requests.remove(0);
                                self.push_system_chat(format!(
                                    "Accepted Discord join request from {}.",
                                    req.username
                                ));
                            }
                            if ui.button("Decline").clicked() {
                                self.discord.respond_join_request(&req.user_id, false);
                                self.pending_discord_requests.remove(0);
                            }
                        });
                    });
            });
    }

    fn draw_chat_overlay(&mut self, ctx: &egui::Context, viewport: egui::Rect) {
        let now = Instant::now();
        let has_recent = self
            .chat_log
            .back()
            .is_some_and(|m| now.duration_since(m.received_at) < Duration::from_secs(12));
        if !self.chat_open && !has_recent && !self.is_online() {
            return;
        }

        let chat_width = (viewport.width() * 0.34).clamp(280.0, 440.0);
        let pos = egui::pos2(viewport.left() + 14.0, viewport.bottom() - 48.0);
        egui::Area::new(egui::Id::new("blotworx_mp_chat"))
            .order(egui::Order::Foreground)
            .pivot(egui::Align2::LEFT_BOTTOM)
            .fixed_pos(pos)
            .show(ctx, |ui| {
                let bg_alpha = if self.chat_open { 225 } else if has_recent { 165 } else { 110 };
                egui::Frame::new()
                    .fill(egui::Color32::from_rgba_unmultiplied(12, 15, 22, bg_alpha))
                    .stroke(egui::Stroke::new(
                        1.0,
                        egui::Color32::from_rgba_unmultiplied(70, 80, 96, bg_alpha),
                    ))
                    .corner_radius(8.0)
                    .inner_margin(egui::Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_width(chat_width);
                        let max_msgs = if self.chat_open { 12 } else { 6 };
                        let total = self.chat_log.len();
                        let skip = total.saturating_sub(max_msgs);
                        if has_recent || self.chat_open {
                            egui::ScrollArea::vertical()
                                .max_height(if self.chat_open { 190.0 } else { 120.0 })
                                .stick_to_bottom(true)
                                .show(ui, |ui| {
                                    for msg in self.chat_log.iter().skip(skip) {
                                        if !self.chat_open
                                            && now.duration_since(msg.received_at)
                                                > Duration::from_secs(12)
                                        {
                                            continue;
                                        }
                                        ui.horizontal_wrapped(|ui| {
                                            ui.spacing_mut().item_spacing.x = 5.0;
                                            if msg.is_system {
                                                ui.colored_label(
                                                    egui::Color32::from_rgb(155, 195, 235),
                                                    &msg.text,
                                                );
                                            } else {
                                                let c = pants_color(msg.color_slot).text_color();
                                                ui.colored_label(c, format!("{}:", msg.sender));
                                                ui.colored_label(egui::Color32::from_rgb(238, 242, 250), &msg.text);
                                            }
                                        });
                                    }
                                });
                        }

                        if self.chat_open {
                            ui.add_space(4.0);
                            // Strip the opening 'T' keypress if egui delivered Event::Text("t") on the same frame
                            let opened_now = self.chat_opened_this_frame;
                            let enter_pressed = ui.input(|i| i.key_pressed(egui::Key::Enter));
                            let esc_pressed = ui.input(|i| i.key_pressed(egui::Key::Escape));
                            ui.horizontal(|ui| {
                                let resp = ui.add_sized(
                                    egui::vec2(chat_width - 66.0, 24.0),
                                    egui::TextEdit::singleline(&mut self.chat_draft)
                                        .id(egui::Id::new("blotworx_chat_input"))
                                        .char_limit(180)
                                        .hint_text("Type message (Enter to send, Esc to close)..."),
                                );
                                if opened_now {
                                    self.chat_draft.clear();
                                    resp.request_focus();
                                    self.chat_focus_requested = false;
                                } else if self.chat_focus_requested {
                                    resp.request_focus();
                                    self.chat_focus_requested = false;
                                }
                                let send_btn = ui.button("Send").clicked();
                                let send_enter = !opened_now
                                    && enter_pressed
                                    && (resp.lost_focus() || resp.has_focus());
                                if send_enter || send_btn {
                                    self.submit_chat_draft();
                                    self.chat_open = false;
                                } else if !opened_now && esc_pressed {
                                    self.chat_draft.clear();
                                    self.chat_open = false;
                                    ctx.input_mut(|i| {
                                        i.consume_key(egui::Modifiers::NONE, egui::Key::Escape);
                                    });
                                }
                            });
                        } else {
                            ui.weak("Press [T] to chat · Hold [V] for proximity voice");
                        }
                    });
            });
    }

    fn submit_chat_draft(&mut self) {
        let text = self.chat_draft.trim().to_owned();
        self.chat_draft.clear();
        if text.is_empty() {
            return;
        }
        let color_slot = self.local_color_slot();
        // Always show our own overhead speech bubble immediately for snappy feedback!
        self.local_chat_bubble = Some(ChatBubble {
            text: text.clone(),
            color_slot,
            created_at: Instant::now(),
        });
        if let Some(client) = &self.client {
            client.send_chat(text);
        } else {
            // Allow local chat + bubble testing even when offline
            self.chat_log.push_back(ChatEntry {
                sender: self.username.clone(),
                text,
                color_slot,
                is_system: false,
                received_at: Instant::now(),
            });
        }
    }

    fn draw_floating_lobby_window(&mut self, ctx: &egui::Context) {
        if !self.panel_open {
            return;
        }
        let mut open = self.panel_open;
        egui::Window::new("Blotworx Online Multiplayer (16 Players)")
            .id(egui::Id::new("blotworx_mp_window"))
            .open(&mut open)
            .resizable(true)
            .default_width(560.0)
            .show(ctx, |ui| {
                self.draw_lobby_contents(ui, ctx);
            });
        self.panel_open = open;
    }

    /// Reusable lobby UI (shown in both `F9` window and `F10 -> Multiplayer` options tab).
    pub fn draw_lobby_contents(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let my_slot = self.local_color_slot();
        let my_color = pants_color(my_slot);

        // Top Lobby Mode & Navigation Bar
        ui.horizontal_wrapped(|ui| {
            ui.strong(format!("Game: {}", self.game.label()));
            ui.separator();
            ui.colored_label(
                egui::Color32::from_rgb(100, 210, 255),
                format!("Mode: {}", self.settings.game_mode.label()),
            );
            ui.separator();
            if self.is_static_world() {
                ui.colored_label(egui::Color32::from_rgb(120, 235, 155), "Static World");
                ui.separator();
            }
            if ui.checkbox(&mut self.local_ready, "Ready").changed() {
                if let Some(id) = self.local_id {
                    self.lobby.set_ready(id, self.local_ready);
                }
            }
            if self.p2_client.is_some() {
                ui.colored_label(egui::Color32::from_rgb(96, 186, 252), "Split-Screen P2 Online");
            }
        });
        ui.add_space(4.0);

        // Mode & Settings Controls (Host or Offline editable; synced to all clients!)
        let can_edit_lobby = !self.is_client_only();
        let mut settings_dirty = false;
        ui.collapsing("Game Mode & Lobby Settings", |ui| {
            ui.add_enabled_ui(can_edit_lobby, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.strong("Mode:");
                    for mode in game_modes::GameMode::ALL {
                        let lbl = match mode.badge() {
                            Some(b) => format!("{} [{b}]", mode.label()),
                            None => mode.label().to_owned(),
                        };
                        if ui.selectable_value(&mut self.settings.game_mode, mode, lbl).changed() {
                            settings_dirty = true;
                        }
                    }
                });
                ui.weak(self.settings.game_mode.description());
                ui.horizontal_wrapped(|ui| {
                    settings_dirty |= ui.checkbox(&mut self.settings.custom_characters_enabled, "Custom Characters (EM1 + EM2)").changed();
                    settings_dirty |= ui.checkbox(&mut self.settings.player_collision, "Player Collision").changed();
                    settings_dirty |= ui.checkbox(&mut self.settings.friendly_fire, "Friendly Fire").changed();
                    settings_dirty |= ui.checkbox(&mut self.settings.shared_checkpoints, "Shared Checkpoints").changed();
                });
                match self.settings.game_mode {
                    game_modes::GameMode::PropHunt => {
                        ui.horizontal_wrapped(|ui| {
                            settings_dirty |= ui.add(egui::Slider::new(&mut self.settings.prop_hunt.round_seconds, 60..=420).text("Round (s)")).changed();
                            settings_dirty |= ui.add(egui::Slider::new(&mut self.settings.prop_hunt.hide_seconds, 10..=60).text("Hide (s)")).changed();
                            settings_dirty |= ui.add(egui::Slider::new(&mut self.settings.prop_hunt.taunt_interval_seconds, 0..=60).text("Auto-Taunt (s)")).changed();
                            settings_dirty |= ui.add(egui::Slider::new(&mut self.settings.prop_hunt.wrong_shot_penalty, 0..=3).text("Miss Penalty HP")).changed();
                            settings_dirty |= ui.checkbox(&mut self.settings.prop_hunt.allow_mid_round_morph, "Mid-Round Morph").changed();
                        });
                        ui.horizontal_wrapped(|ui| {
                            if ui.button("Start / Restart Prop Hunt Round").clicked() {
                                self.start_prop_hunt_round(self.p2_client.is_some());
                            }
                            if ui.button("Swap My Team (Prop <-> Hunter)").clicked() {
                                self.dispatch_prop_hunt_action(
                                    game_modes::PropHuntClientAction::SwapTeam,
                                    [0.0; 3],
                                );
                            }
                            if ui.button("Morph Next Prop (E)").clicked() {
                                self.prop_hunt.cycle_local_prop(1, &self.settings.prop_hunt);
                                let pid = self.prop_hunt.local_prop_id;
                                let pname = self.prop_hunt.prop_by_id(pid).map(|p| p.name.clone()).unwrap_or_default();
                                self.dispatch_prop_hunt_action(
                                    game_modes::PropHuntClientAction::Morph { prop_id: pid, prop_name: pname },
                                    [0.0; 3],
                                );
                            }
                        });
                    }
                    game_modes::GameMode::Sandbox => {
                        ui.horizontal_wrapped(|ui| {
                            settings_dirty |= ui.checkbox(&mut self.settings.sandbox.static_world, "Static World").changed();
                            settings_dirty |= ui.checkbox(&mut self.settings.sandbox.allow_noclip, "Noclip (V)").changed();
                            settings_dirty |= ui.checkbox(&mut self.settings.sandbox.god_mode, "God Mode").changed();
                            settings_dirty |= ui.checkbox(&mut self.settings.sandbox.infinite_brush, "Infinite Brush").changed();
                        });
                        ui.horizontal_wrapped(|ui| {
                            if ui.button("Open Spawn Menu (Q)").clicked() {
                                self.sandbox.menu_open = !self.sandbox.menu_open;
                            }
                            if ui.button(if self.sandbox.noclip { "Disable Noclip (V)" } else { "Enable Noclip (V)" }).clicked() {
                                self.sandbox.noclip = !self.sandbox.noclip;
                            }
                            if ui.button("Clear Spawned Objects").clicked() {
                                self.sandbox.clear_all();
                            }
                        });
                    }
                    game_modes::GameMode::CampaignCoop => {}
                }
            });
            if settings_dirty {
                self.broadcast_lobby_settings();
            }
        });

        // Cross-Game Custom Character Picker (when enabled!)
        if self.settings.custom_characters_enabled {
            let active_name = self.characters.display_name_for(&self.local_custom_character).to_owned();
            ui.collapsing(format!("Custom Character: {active_name} ({} available from EM1+EM2)", self.characters.catalog.len()), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label("Search:");
                    ui.add(egui::TextEdit::singleline(&mut self.char_search).desired_width(170.0));
                    if ui.selectable_label(self.local_custom_character.is_empty(), "Default Mickey").clicked() {
                        self.set_local_custom_character(String::new());
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    for (idx, &cat) in custom_characters::CHARACTER_CATEGORIES.iter().enumerate() {
                        ui.selectable_value(&mut self.char_category_idx, idx, cat);
                    }
                });
                let q = self.char_search.trim().to_ascii_lowercase();
                let cat_filter = custom_characters::CHARACTER_CATEGORIES
                    .get(self.char_category_idx)
                    .copied()
                    .unwrap_or("All");
                let mut picked_id: Option<String> = None;
                let mut picked_p2_id: Option<String> = None;
                egui::ScrollArea::vertical().max_height(150.0).show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for entry in &self.characters.catalog {
                            if cat_filter != "All" && entry.category != cat_filter {
                                continue;
                            }
                            if !q.is_empty() && !entry.display_name.to_ascii_lowercase().contains(&q) {
                                continue;
                            }
                            let selected = self.local_custom_character.eq_ignore_ascii_case(&entry.id);
                            let lbl = format!("[{}] {}", entry.source.tag(), entry.display_name);
                            let resp = ui.selectable_label(selected, lbl);
                            if resp.clicked() {
                                picked_id = Some(entry.id.clone());
                            }
                            if resp.secondary_clicked() {
                                picked_p2_id = Some(entry.id.clone());
                            }
                        }
                    });
                });
                ui.weak("Left-click: set P1 character · Right-click: set Split-Screen P2 character");
                if let Some(cid) = picked_id {
                    self.set_local_custom_character(cid);
                }
                if let Some(cid) = picked_p2_id {
                    self.p2_custom_character = cid;
                }
            });
        }
        ui.add_space(4.0);

        ui.horizontal_wrapped(|ui| {
            ui.strong("Username:");
            let edit = ui.add_enabled(
                !self.is_online(),
                egui::TextEdit::singleline(&mut self.username)
                    .desired_width(160.0)
                    .char_limit(24),
            );
            if edit.changed() && !self.is_online() && self.chosen_color_slot.is_none() {
                self.local_color_slot = preferred_color_slot(&self.username);
            }
            let (swatch_rect, _) =
                ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
            ui.painter()
                .rect_filled(swatch_rect, 4.0, my_color.egui_color());
            ui.painter().rect_stroke(
                swatch_rect,
                4.0,
                egui::Stroke::new(1.2, egui::Color32::WHITE),
                egui::StrokeKind::Inside,
            );
            ui.colored_label(my_color.text_color(), format!("{} Pants", my_color.name));
        });

        ui.horizontal_wrapped(|ui| {
            ui.label("Pants Color:");
            ui.spacing_mut().item_spacing.x = 4.0;
            let mut picked_slot: Option<Option<u8>> = None;
            for (idx, pcol) in PANTS_PALETTE.iter().enumerate() {
                let slot = idx as u8;
                let taken_by = self
                    .remotes
                    .values()
                    .find(|rp| rp.info.color_slot == slot)
                    .map(|rp| rp.info.username.clone());
                let is_selected = my_slot == slot;
                let sense = if taken_by.is_some() {
                    egui::Sense::hover()
                } else {
                    egui::Sense::click()
                };
                let (rect, resp) = ui.allocate_exact_size(egui::vec2(20.0, 20.0), sense);
                let fill = if taken_by.is_some() {
                    let c = pcol.egui_color();
                    egui::Color32::from_rgba_unmultiplied(c.r() / 2, c.g() / 2, c.b() / 2, 160)
                } else {
                    pcol.egui_color()
                };
                ui.painter().rect_filled(rect, 4.0, fill);
                if is_selected {
                    ui.painter().rect_stroke(
                        rect,
                        4.0,
                        egui::Stroke::new(2.2, egui::Color32::WHITE),
                        egui::StrokeKind::Inside,
                    );
                } else if resp.hovered() && taken_by.is_none() {
                    ui.painter().rect_stroke(
                        rect,
                        4.0,
                        egui::Stroke::new(1.4, egui::Color32::from_gray(220)),
                        egui::StrokeKind::Inside,
                    );
                } else if taken_by.is_some() {
                    // Draw small diagonal slash indicating taken by another player
                    ui.painter().line_segment(
                        [rect.left_bottom(), rect.right_top()],
                        egui::Stroke::new(1.5, egui::Color32::from_rgba_unmultiplied(255, 255, 255, 140)),
                    );
                }
                let tip = if let Some(owner) = &taken_by {
                    format!("{} (Taken by {owner})", pcol.name)
                } else if is_selected {
                    format!("{} (Selected)", pcol.name)
                } else {
                    format!("Choose {} Pants", pcol.name)
                };
                if resp.on_hover_text(tip).clicked() && taken_by.is_none() {
                    picked_slot = Some(Some(slot));
                }
            }
            if !self.is_online()
                && ui
                    .small_button("Auto")
                    .on_hover_text("Auto-pick pants color from your username")
                    .clicked()
            {
                picked_slot = Some(None);
            }
            if let Some(choice) = picked_slot {
                self.select_pants_color(choice);
            }
        });

        if let Some(err) = &self.last_error {
            ui.colored_label(egui::Color32::from_rgb(245, 110, 110), err);
        }
        if let Some((notice, when)) = &self.status_notice {
            if when.elapsed() < Duration::from_secs(6) {
                ui.colored_label(egui::Color32::from_rgb(110, 230, 150), notice);
            }
        }

        ui.separator();

        // 2. Host / Join Controls + Built-In Public Lobby Browser (Public ON by default!)
        if !self.is_online() {
            ui.columns(2, |cols| {
                cols[0].strong("Host Online Lobby (No Port Forwarding)");
                cols[0].horizontal(|ui| {
                    ui.label("Room Code:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.room_code_input)
                            .desired_width(110.0)
                            .char_limit(20),
                    );
                    if ui
                        .small_button("New")
                        .on_hover_text("Generate a fresh random Room Code")
                        .clicked()
                    {
                        self.room_code_input = relay::generate_room_code();
                    }
                });
                cols[0].horizontal(|ui| {
                    ui.checkbox(&mut self.settings.public_lobby, "Public Lobby (List in Browser)");
                });
                if self.settings.public_lobby {
                    cols[0].horizontal(|ui| {
                        ui.label("Lobby Name:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.settings.lobby_name)
                                .desired_width(160.0)
                                .hint_text(format!("{}'s Lobby", self.username))
                                .char_limit(32),
                        );
                    });
                }
                if cols[0].button("Host Online Game (Up to 16)").clicked() {
                    self.host();
                }
                cols[0].weak("Works over the internet with zero router setup!");

                cols[1].strong("Join Online Lobby");
                cols[1].add(
                    egui::TextEdit::singleline(&mut self.join_input)
                        .desired_width(220.0)
                        .hint_text("Room Code (BLOT-XXXX) or Discord invite"),
                );
                if cols[1].button("Join Game").clicked() {
                    let target = self.join_input.clone();
                    self.join(&target);
                }
                cols[1].weak("Paste a Room Code, Discord invite, or pick a Public Lobby below.");
            });

            // Built-in Live Public Lobby Browser
            ui.add_space(6.0);
            self.lobby_browser.ensure_started();
            let (public_lobbies, browser_status) = self.lobby_browser.snapshot();
            let mut join_browser_code: Option<String> = None;
            egui::Frame::new()
                .fill(egui::Color32::from_rgba_unmultiplied(18, 24, 34, 210))
                .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(60, 105, 165)))
                .corner_radius(6.0)
                .inner_margin(egui::Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.colored_label(
                            egui::Color32::from_rgb(115, 210, 255),
                            format!("Public Lobby Browser ({})", public_lobbies.len()),
                        );
                        ui.weak(&browser_status);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Refresh").clicked() {
                                self.lobby_browser.refresh();
                            }
                        });
                    });
                    if public_lobbies.is_empty() {
                        ui.weak("No public lobbies found yet — click Host Online Game (Public Lobby is ON by default!).");
                    } else {
                        egui::ScrollArea::vertical().id_salt("ingame_lobby_browser").max_height(125.0).show(ui, |ui| {
                            for l in &public_lobbies {
                                ui.horizontal(|ui| {
                                    ui.strong(&l.lobby_name);
                                    ui.weak(format!("({})", l.room_code));
                                    ui.colored_label(egui::Color32::from_rgb(130, 215, 255), &l.game_mode);
                                    ui.weak(format!("· {} · {}/{}", l.level_name, l.players, l.max_players));
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        if ui.small_button("Join").clicked() {
                                            join_browser_code = Some(l.room_code.clone());
                                        }
                                    });
                                });
                            }
                        });
                    }
                });
            if let Some(code) = join_browser_code {
                self.join_input = code.clone();
                self.join(&code);
            }

            ui.collapsing("Advanced: Direct LAN Host (UDP)", |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label("UDP Port:");
                    ui.add(egui::TextEdit::singleline(&mut self.host_port).desired_width(68.0));
                    ui.label("Public Override:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.public_addr_override)
                            .desired_width(135.0)
                            .hint_text(self.public_ip.as_deref().unwrap_or(&self.lan_ip)),
                    );
                    if ui.button("Host Direct LAN").clicked() {
                        self.host_lan();
                    }
                });
                ui.weak(format!(
                    "LAN IP: {} (Direct UDP only needs port forwarding for internet play; use Online Room Code above instead!)",
                    self.lan_ip
                ));
            });
        } else {
            ui.horizontal_wrapped(|ui| {
                match &self.state {
                    ConnectionState::HostingRoom { room_code, .. } => {
                        ui.colored_label(
                            egui::Color32::from_rgb(100, 235, 145),
                            format!(
                                "Hosting Room {room_code} ({}/{MAX_PLAYERS})",
                                self.player_count()
                            ),
                        );
                        if ui.button("Copy Room Code").clicked() {
                            ctx.copy_text(room_code.clone());
                            self.set_notice(format!("Copied Room Code {room_code} to clipboard!"));
                        }
                    }
                    ConnectionState::HostingLan { port } => {
                        ui.colored_label(
                            egui::Color32::from_rgb(100, 235, 145),
                            format!(
                                "Hosting LAN ({}/{MAX_PLAYERS}) · UDP :{port}",
                                self.player_count()
                            ),
                        );
                    }
                    ConnectionState::Connected { addr } => {
                        ui.colored_label(
                            egui::Color32::from_rgb(100, 210, 250),
                            format!(
                                "Connected to {addr} ({}/{MAX_PLAYERS})",
                                self.player_count()
                            ),
                        );
                        if ui.button("Copy Room Code").clicked() {
                            ctx.copy_text(addr.clone());
                            self.set_notice(format!("Copied {addr} to clipboard!"));
                        }
                    }
                    ConnectionState::Connecting(addr) => {
                        ui.colored_label(
                            egui::Color32::YELLOW,
                            format!("Connecting to {addr}..."),
                        );
                    }
                    ConnectionState::Offline => {}
                }
                if let Some(addr) = self.invite_address() {
                    if ui.button("Copy Discord Invite").clicked() {
                        let invite_text = format_discord_invite(
                            &addr,
                            &Self::pretty_level_name(&self.current_level),
                            self.player_count(),
                            MAX_PLAYERS,
                        );
                        ctx.copy_text(invite_text);
                        self.set_notice("Copied Discord invite to clipboard!".into());
                    }
                }
                if ui.button("Disconnect").clicked() {
                    self.disconnect();
                }
                if self.is_host() {
                    if ui.checkbox(&mut self.settings.public_lobby, "Public Lobby").changed() {
                        self.broadcast_lobby_settings();
                    }
                    ui.weak("· Host Authoritative (All players sync to your world)");
                } else if self.is_client_only() {
                    ui.weak("· Synced to Host's World & Progression");
                }
            });
        }

        ui.separator();

        // 3. Discord Invite Integration
        ui.collapsing("Discord Invites & Rich Presence", |ui| {
            let dc_connected = self.discord.is_connected();
            if dc_connected {
                ui.colored_label(
                    egui::Color32::from_rgb(138, 150, 255),
                    format!(
                        "● Discord Desktop Connected ({}) — Rich Presence & Join Invites active!",
                        self.discord.connected_user()
                    ),
                );
            } else {
                ui.weak("Discord Desktop IPC not detected (launch Discord desktop for native Rich Presence invites, or use Copy Discord Invite below).");
            }
            ui.horizontal_wrapped(|ui| {
                if let Some(addr) = self.invite_address() {
                    let invite_text = format_discord_invite(
                        &addr,
                        &Self::pretty_level_name(&self.current_level),
                        self.player_count(),
                        MAX_PLAYERS,
                    );
                    if ui.button("Copy Discord Invite").clicked() {
                        ctx.copy_text(invite_text);
                        self.set_notice("Copied Discord invite (with blotworx:// link) to clipboard!".into());
                    }
                    if ui.button("Copy Direct Address").clicked() {
                        ctx.copy_text(addr.clone());
                        self.set_notice(format!("Copied {addr} to clipboard!"));
                    }
                    if ui.button("Open Discord").clicked() {
                        #[cfg(target_os = "emscripten")]
                        crate::web_app::open_url("https://discord.com/channels/@me");
                        #[cfg(not(target_os = "emscripten"))]
                        let _ = open::that("https://discord.com/channels/@me");
                    }
                } else {
                    ui.weak("Host or join a lobby to generate a Discord invite.");
                }
            });
            ui.horizontal(|ui| {
                ui.label("Discord App ID:");
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.discord_app_id_input).desired_width(180.0),
                );
                if ui.small_button("Apply").clicked() || (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))) {
                    let id = self.discord_app_id_input.clone();
                    self.discord.set_app_id(id);
                }
            });
        });

        ui.separator();

        // 4. Proximity Voice Chat
        ui.collapsing("Proximity Voice Chat", |ui| {
            let mut changed = false;
            ui.horizontal_wrapped(|ui| {
                changed |= ui
                    .checkbox(&mut self.voice_settings.enabled, "Enable Proximity Voice")
                    .changed();
                changed |= ui
                    .checkbox(&mut self.voice_settings.push_to_talk, "Push-to-Talk (Hold V)")
                    .changed();
                changed |= ui
                    .checkbox(&mut self.voice_settings.mic_muted, "Mute Mic")
                    .changed();
                changed |= ui
                    .checkbox(&mut self.voice_settings.deafened, "Deafen")
                    .changed();
            });
            if !self.voice.mic_available() {
                ui.colored_label(
                    egui::Color32::from_rgb(240, 180, 90),
                    "No microphone detected (you can still hear other players in proximity chat).",
                );
            } else {
                let level = self.voice.mic_level().clamp(0.0, 1.0);
                ui.horizontal(|ui| {
                    ui.label("Mic Level:");
                    ui.add(
                        egui::ProgressBar::new(level)
                            .desired_width(180.0)
                            .text(if self.voice.is_speaking() { "Transmitting" } else { "Idle" }),
                    );
                    changed |= ui
                        .checkbox(&mut self.voice_settings.loopback_test, "Mic Loopback Test")
                        .changed();
                });
            }
            changed |= ui
                .add(egui::Slider::new(&mut self.voice_settings.voice_volume, 0.0..=2.0).text("Voice Volume"))
                .changed();
            changed |= ui
                .add(egui::Slider::new(&mut self.voice_settings.mic_gain, 0.2..=3.0).text("Mic Gain"))
                .changed();
            changed |= ui
                .add(
                    egui::Slider::new(&mut self.voice_settings.proximity_range, 8.0..=60.0)
                        .suffix(" m")
                        .text("Proximity Range"),
                )
                .changed();
            if !self.voice_settings.push_to_talk {
                changed |= ui
                    .add(
                        egui::Slider::new(&mut self.voice_settings.vad_threshold, 0.005..=0.15)
                            .text("Open-Mic Sensitivity"),
                    )
                    .changed();
            }
            if changed {
                self.voice.update_settings(&self.voice_settings);
            }
        });

        ui.separator();

        // 5. Connected Players Roster (up to 16)
        ui.strong(format!("Players ({}/{MAX_PLAYERS})", self.player_count()));
        egui::ScrollArea::vertical().max_height(150.0).show(ui, |ui| {
            // Local player row
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                ui.painter().rect_filled(r, 3.0, my_color.egui_color());
                ui.colored_label(my_color.text_color(), format!("{} (You)", self.username));
                ui.weak(format!(
                    "· {} · {}",
                    my_color.name,
                    Self::pretty_level_name(&self.current_level)
                ));
                if self.voice.is_speaking() {
                    ui.colored_label(egui::Color32::from_rgb(90, 240, 130), "[SPEAKING]");
                }
            });
            // Remote player rows
            let now = Instant::now();
            let mut ids: Vec<u8> = self.remotes.keys().copied().collect();
            ids.sort_unstable();
            for id in ids {
                if let Some(rp) = self.remotes.get_mut(&id) {
                    let pcol = pants_color(rp.info.color_slot);
                    let speaking = rp.is_speaking(now);
                    ui.horizontal(|ui| {
                        let (r, _) =
                            ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                        ui.painter().rect_filled(r, 3.0, pcol.egui_color());
                        ui.colored_label(pcol.text_color(), &rp.info.username);
                        ui.weak(format!(
                            "· {} · {}",
                            pcol.name,
                            Self::pretty_level_name(&rp.info.level)
                        ));
                        if speaking {
                            ui.colored_label(egui::Color32::from_rgb(90, 240, 130), "[VOICE]");
                        }
                        let lbl = if rp.muted { "Unmute" } else { "Mute" };
                        if ui.small_button(lbl).clicked() {
                            rp.muted = !rp.muted;
                            self.voice.set_player_muted(id, rp.muted);
                        }
                    });
                }
            }
        });

        ui.add_space(6.0);
        ui.weak("Shortcuts: F9 · Multiplayer Panel   T · Text Chat   Hold V · Proximity Voice");
    }
}
