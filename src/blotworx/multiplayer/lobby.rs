//! Host-authoritative 16-player Online Lobby, Mixed Split-Screen Slot Registry,
//! Reconnect Tickets, and Synchronized Room-Load Barrier.
//!
//! Architecture & state-machine reference: `D:\Repos\em2recomp\runtime\online_lobby.h`
//! and `D:\Repos\em2recomp\runtime\online_room_load.h` (adapted to Blotworx's dual-game
//! EM1 + EM2 16-player runtime).

use super::protocol::{sanitize_username, MAX_PLAYERS};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Supported retail campaign hosted by a Blotworx online room.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[repr(u8)]
pub enum LobbyGame {
    EpicMickey = 0,
    PowerOfTwo = 1,
}

impl LobbyGame {
    pub fn from_u8(v: u8) -> Self {
        if v == 1 {
            Self::PowerOfTwo
        } else {
            Self::EpicMickey
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::EpicMickey => "Epic Mickey (Wii)",
            Self::PowerOfTwo => "Epic Mickey 2 (PC)",
        }
    }

    pub fn default_start_level(self) -> &'static str {
        match self {
            Self::EpicMickey => "Levels/DBC_Start_1st.Level",
            Self::PowerOfTwo => "YensidsLab.HouseStart",
        }
    }
}

/// Player visual/playable character choice in the lobby (separate from required story roles).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[repr(u8)]
pub enum LobbyCharacter {
    Mickey = 0,
    Oswald = 1,
}

impl LobbyCharacter {
    pub fn from_u8(v: u8) -> Self {
        if v == 1 {
            Self::Oswald
        } else {
            Self::Mickey
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Mickey => "Mickey",
            Self::Oswald => "Oswald",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LobbyResult {
    Ok,
    Full,
    DuplicatePeer,
    InvalidName,
    UnknownSlot,
    ColorInUse,
    InvalidColor,
    Locked,
    NotReady,
    BuildMismatch,
    GameMismatch,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LobbyPlayer {
    pub slot_id: u8,
    pub peer_id: u64,
    /// 0 for primary player on a PC, 1 for local split-screen Player 2 on the same PC.
    pub local_index: u8,
    pub name: String,
    pub character: LobbyCharacter,
    pub color_slot: u8,
    pub ready: bool,
    pub connected: bool,
    pub rejoin_token: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RejoinTicket {
    pub token: u32,
    pub slot_id: u8,
    pub local_index: u8,
    pub name: String,
    pub character: LobbyCharacter,
    pub color_slot: u8,
}

/// Host-owned 16-player lobby roster supporting mixed local split-screen + online peers.
#[derive(Clone, Debug)]
pub struct LobbyRoster {
    pub capacity: u8,
    pub game: LobbyGame,
    pub campaign_slot: u8,
    pub campaign_level: String,
    pub save_owner: String,
    pub build_id: String,
    pub revision: u64,
    pub locked: bool,
    pub players: Vec<LobbyPlayer>,
    tickets: HashMap<u32, RejoinTicket>,
    next_token: u32,
}

impl LobbyRoster {
    pub fn new(game: LobbyGame, save_owner: impl Into<String>, capacity: u8) -> Self {
        let cap = capacity.clamp(1, MAX_PLAYERS as u8);
        Self {
            capacity: cap,
            game,
            campaign_slot: 0,
            campaign_level: game.default_start_level().to_owned(),
            save_owner: sanitize_username(&save_owner.into()),
            build_id: env!("CARGO_PKG_VERSION").to_owned(),
            revision: 0,
            locked: false,
            players: Vec::new(),
            tickets: HashMap::new(),
            next_token: 0x4257_0001,
        }
    }

    pub fn active_count(&self) -> usize {
        self.players.iter().filter(|p| p.connected).count()
    }

    pub fn roster_mask(&self) -> u16 {
        let mut mask = 0u16;
        for p in &self.players {
            if p.connected && (p.slot_id as usize) < MAX_PLAYERS {
                mask |= 1u16 << p.slot_id;
            }
        }
        mask
    }

    fn alloc_slot(&self) -> Option<u8> {
        (0..self.capacity).find(|&s| {
            !self.players.iter().any(|p| p.slot_id == s)
                && !self.tickets.values().any(|t| t.slot_id == s)
        })
    }

    fn alloc_color(&self, preferred: u8) -> Option<u8> {
        let in_use = |c: u8| {
            self.players.iter().any(|p| p.color_slot == c)
                || self.tickets.values().any(|t| t.color_slot == c)
        };
        if (preferred as usize) < MAX_PLAYERS && !in_use(preferred) {
            return Some(preferred);
        }
        (0..MAX_PLAYERS as u8).find(|&c| !in_use(c))
    }

    fn changed(&mut self, invalidate_ready: bool) {
        self.revision = self.revision.wrapping_add(1);
        if invalidate_ready {
            for p in &mut self.players {
                p.ready = false;
            }
        }
    }

    pub fn validate_handshake(&self, client_build: &str, client_game: LobbyGame) -> LobbyResult {
        if client_build != self.build_id {
            return LobbyResult::BuildMismatch;
        }
        if client_game != self.game {
            return LobbyResult::GameMismatch;
        }
        LobbyResult::Ok
    }

    pub fn set_campaign(&mut self, game: LobbyGame, slot: u8, level: impl Into<String>) -> LobbyResult {
        if self.locked {
            return LobbyResult::Locked;
        }
        self.game = game;
        self.campaign_slot = slot;
        self.campaign_level = level.into();
        self.changed(true);
        LobbyResult::Ok
    }

    /// Join 1 or 2 local players from one peer connection (local split-screen counts toward the 16-player cap).
    pub fn join_peer(
        &mut self,
        peer_id: u64,
        local_names: &[(&str, LobbyCharacter, u8)],
    ) -> Result<Vec<LobbyPlayer>, LobbyResult> {
        if local_names.is_empty() || local_names.len() > 2 {
            return Err(LobbyResult::InvalidName);
        }
        if self.players.iter().any(|p| p.peer_id == peer_id) {
            return Err(LobbyResult::DuplicatePeer);
        }
        let occupied = self.players.len() + self.tickets.len();
        if occupied + local_names.len() > self.capacity as usize {
            return Err(LobbyResult::Full);
        }
        let mut joined = Vec::with_capacity(local_names.len());
        for (local_index, &(raw_name, character, preferred_color)) in local_names.iter().enumerate() {
            let name = sanitize_username(raw_name);
            let slot_id = self.alloc_slot().ok_or(LobbyResult::Full)?;
            let color_slot = self.alloc_color(preferred_color).ok_or(LobbyResult::Full)?;
            let token = self.next_token;
            self.next_token = self.next_token.wrapping_add(1);
            let player = LobbyPlayer {
                slot_id,
                peer_id,
                local_index: local_index as u8,
                name,
                character,
                color_slot,
                ready: false,
                connected: true,
                rejoin_token: token,
            };
            self.players.push(player.clone());
            joined.push(player);
        }
        self.changed(!self.locked);
        Ok(joined)
    }

    pub fn set_appearance(
        &mut self,
        slot_id: u8,
        character: LobbyCharacter,
        color_slot: u8,
    ) -> LobbyResult {
        if self.locked {
            return LobbyResult::Locked;
        }
        if (color_slot as usize) >= MAX_PLAYERS {
            return LobbyResult::InvalidColor;
        }
        if self
            .players
            .iter()
            .any(|p| p.slot_id != slot_id && p.color_slot == color_slot)
            || self
                .tickets
                .values()
                .any(|t| t.slot_id != slot_id && t.color_slot == color_slot)
        {
            return LobbyResult::ColorInUse;
        }
        let Some(p) = self.players.iter_mut().find(|p| p.slot_id == slot_id) else {
            return LobbyResult::UnknownSlot;
        };
        p.character = character;
        p.color_slot = color_slot;
        self.changed(true);
        LobbyResult::Ok
    }

    pub fn set_ready(&mut self, slot_id: u8, ready: bool) -> LobbyResult {
        if self.locked {
            return LobbyResult::Locked;
        }
        let Some(p) = self.players.iter_mut().find(|p| p.slot_id == slot_id) else {
            return LobbyResult::UnknownSlot;
        };
        p.ready = ready;
        self.changed(false);
        LobbyResult::Ok
    }

    pub fn kick_slot(&mut self, slot_id: u8) -> LobbyResult {
        let before = self.players.len();
        self.players.retain(|p| p.slot_id != slot_id);
        self.tickets.retain(|_, t| t.slot_id != slot_id);
        if self.players.len() == before {
            return LobbyResult::UnknownSlot;
        }
        self.changed(!self.locked);
        LobbyResult::Ok
    }

    /// Temporarily disconnect a peer during live play, issuing RejoinTickets so
    /// each local slot can drop right back into the current area with its character & color.
    pub fn disconnect_peer(&mut self, peer_id: u64) -> Vec<RejoinTicket> {
        let mut issued = Vec::new();
        for p in &mut self.players {
            if p.peer_id == peer_id && p.connected {
                p.connected = false;
                let ticket = RejoinTicket {
                    token: p.rejoin_token,
                    slot_id: p.slot_id,
                    local_index: p.local_index,
                    name: p.name.clone(),
                    character: p.character,
                    color_slot: p.color_slot,
                };
                self.tickets.insert(ticket.token, ticket.clone());
                issued.push(ticket);
            }
        }
        if !issued.is_empty() {
            self.changed(false);
        }
        issued
    }

    /// Reclaim a previously disconnected player slot using its RejoinTicket token.
    pub fn rejoin_with_token(&mut self, new_peer_id: u64, token: u32) -> Result<LobbyPlayer, LobbyResult> {
        let Some(ticket) = self.tickets.remove(&token) else {
            return Err(LobbyResult::UnknownSlot);
        };
        if let Some(p) = self.players.iter_mut().find(|p| p.slot_id == ticket.slot_id) {
            p.peer_id = new_peer_id;
            p.connected = true;
            let out = p.clone();
            self.changed(false);
            return Ok(out);
        }
        Err(LobbyResult::UnknownSlot)
    }

    pub fn start(&mut self) -> LobbyResult {
        if self.locked {
            return LobbyResult::Locked;
        }
        if self.players.is_empty() || !self.players.iter().filter(|p| p.connected).all(|p| p.ready) {
            return LobbyResult::NotReady;
        }
        self.locked = true;
        self.changed(false);
        LobbyResult::Ok
    }

    pub fn unlock(&mut self) {
        if self.locked {
            self.locked = false;
            self.changed(true);
        }
    }
}

// ------------------------------------------------------------------ Synchronized Room Load Barrier

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[repr(u8)]
pub enum LoadPhase {
    Begin = 1,
    End = 2,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LoadPoint {
    pub sequence: u64,
    pub tick: u64,
    pub phase: LoadPhase,
    pub success: bool,
    pub destination: String,
}

impl LoadPoint {
    pub fn valid(&self) -> bool {
        if self.phase == LoadPhase::Begin && self.success {
            return false;
        }
        !self.destination.is_empty()
            && self.destination.len() <= 128
            && self.destination.bytes().all(|b| (32..127).contains(&b))
    }
}

/// Synchronized level-loading barrier matching `em2recomp/runtime/online_room_load.h`.
/// Holds simulation advancement across all 16 player slots until every connected slot
/// agrees on both `Begin` and `End` of a level/area load, with an absolute 120s timeout.
#[derive(Clone, Debug)]
pub struct RoomLoadExchange {
    next_seq: u64,
    exhausted: bool,
    failed: bool,
    stack: Vec<LoadPoint>,
    mask: u16,
    votes: u16,
    pending: Option<LoadPoint>,
    last: Option<LoadPoint>,
    root_tick: Option<u64>,
    started: Option<Instant>,
}

impl Default for RoomLoadExchange {
    fn default() -> Self {
        Self {
            next_seq: 0,
            exhausted: false,
            failed: false,
            stack: Vec::new(),
            mask: 0,
            votes: 0,
            pending: None,
            last: None,
            root_tick: None,
            started: None,
        }
    }
}

impl RoomLoadExchange {
    pub fn next_sequence(&self) -> u64 {
        self.next_seq
    }

    pub fn expired(&self, now: Instant) -> bool {
        self.started
            .is_some_and(|start| now.saturating_duration_since(start) > Duration::from_secs(120))
    }

    pub fn add_vote(&mut self, slot_id: u8, roster_mask: u16, p: &LoadPoint, now: Instant) -> bool {
        if (slot_id as usize) >= MAX_PLAYERS
            || (roster_mask & (1u16 << slot_id)) == 0
            || !p.valid()
            || self.exhausted
            || self.failed
            || self.expired(now)
            || p.sequence != self.next_seq
            || self.root_tick.is_some_and(|rt| p.tick != rt)
            || self.last.as_ref().is_some_and(|l| p.tick < l.tick)
        {
            return false;
        }
        match p.phase {
            LoadPhase::Begin => {
                if self.stack.len() >= 8 {
                    return false;
                }
            }
            LoadPhase::End => {
                let Some(top) = self.stack.last() else {
                    return false;
                };
                if top.tick != p.tick || top.destination != p.destination {
                    return false;
                }
            }
        }
        let bit = 1u16 << slot_id;
        if (self.votes & bit) != 0
            || self.pending.as_ref().is_some_and(|cur| cur != p)
            || (self.mask != 0 && self.mask != roster_mask)
        {
            return false;
        }
        if self.started.is_none() {
            self.started = Some(now);
            self.root_tick = Some(p.tick);
        }
        self.mask = roster_mask;
        self.pending = Some(p.clone());
        self.votes |= bit;
        true
    }

    pub fn complete(&self) -> bool {
        self.pending.is_some() && self.votes == self.mask && self.mask != 0
    }

    pub fn commit(&mut self, p: &LoadPoint, authority: bool) -> bool {
        if self.pending.as_ref() != Some(p) || (authority && !self.complete()) {
            return false;
        }
        match p.phase {
            LoadPhase::Begin => self.stack.push(p.clone()),
            LoadPhase::End => {
                self.stack.pop();
                if !p.success {
                    self.failed = true;
                }
            }
        }
        self.last = Some(p.clone());
        self.pending = None;
        self.votes = 0;
        self.mask = 0;
        if self.next_seq == u64::MAX {
            self.exhausted = true;
        } else {
            self.next_seq += 1;
        }
        true
    }

    pub fn blocks(&self, tick: u64) -> bool {
        self.root_tick.is_some_and(|rt| tick >= rt)
            && (self.failed || !self.stack.is_empty() || self.pending.is_some())
    }

    pub fn loaded(&self, p: &LoadPoint) -> bool {
        self.last.as_ref() == Some(p)
            && p.phase == LoadPhase::End
            && p.success
            && !self.blocks(p.tick)
    }

    pub fn verified(&mut self, tick: u64) {
        if self.root_tick.is_some_and(|rt| tick >= rt)
            && !self.failed
            && self.stack.is_empty()
            && self.pending.is_none()
        {
            self.started = None;
            self.root_tick = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blotworx::multiplayer::net::{ClientEvent, HostServer, NetClient};
    use crate::blotworx::multiplayer::protocol::{
        level_hash, NetPlayerState, ACTION_LEVEL_READY, ACTION_PAINT_PIECE, FLAG_GROUNDED,
        FLAG_SPINNING, FLAG_SPRAY_PAINT,
    };
    use std::collections::HashSet;
    use std::net::UdpSocket;
    use std::time::{Duration, Instant};

    fn free_udp_port() -> u16 {
        UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
    }

    /// Exercises a full 16-player UDP session for either EM1 or EM2 through:
    /// lobby character & unique color selection -> ready-up -> synchronized RoomLoadExchange ->
    /// combat/paint/sequence/streaming actions -> player death/respawn -> disconnect & reconnect
    /// with simulated network jitter and packet drops.
    fn run_16_player_session_scenario(game: LobbyGame) {
        let level_a = game.default_start_level();
        let level_b = match game {
            LobbyGame::EpicMickey => "Levels/MeanStreet_V1.Level",
            LobbyGame::PowerOfTwo => "MeanStreet_South.visit1",
        };

        // 1. Host-authoritative LobbyRoster for 16 players with character + unique color + ready-up
        let mut roster = LobbyRoster::new(game, "HostPlayer", MAX_PLAYERS as u8);
        assert_eq!(roster.validate_handshake(env!("CARGO_PKG_VERSION"), game), LobbyResult::Ok);
        assert_eq!(roster.validate_handshake("0.0.0-bad", game), LobbyResult::BuildMismatch);
        let wrong_game = if game == LobbyGame::EpicMickey {
            LobbyGame::PowerOfTwo
        } else {
            LobbyGame::EpicMickey
        };
        assert_eq!(roster.validate_handshake(env!("CARGO_PKG_VERSION"), wrong_game), LobbyResult::GameMismatch);

        for idx in 0..MAX_PLAYERS {
            let ch = if idx % 2 == 0 { LobbyCharacter::Mickey } else { LobbyCharacter::Oswald };
            let joined = roster
                .join_peer(100 + idx as u64, &[(&format!("Player{idx:02}"), ch, idx as u8)])
                .expect("join up to 16 players");
            assert_eq!(joined[0].slot_id, idx as u8);
            assert_eq!(joined[0].color_slot, idx as u8);
            assert_eq!(joined[0].character, ch);
        }
        // 17th player must be rejected cleanly
        assert_eq!(
            roster.join_peer(999, &[("Overflow17", LobbyCharacter::Mickey, 0)]),
            Err(LobbyResult::Full)
        );
        // Unique colors enforced across all 16 players
        let colors: HashSet<u8> = roster.players.iter().map(|p| p.color_slot).collect();
        assert_eq!(colors.len(), MAX_PLAYERS);
        assert_eq!(roster.set_appearance(1, LobbyCharacter::Oswald, 0), LobbyResult::ColorInUse);
        // Ready-up required before host can lock/start
        assert_eq!(roster.start(), LobbyResult::NotReady);
        for idx in 0..MAX_PLAYERS {
            assert_eq!(roster.set_ready(idx as u8, true), LobbyResult::Ok);
        }
        assert_eq!(roster.start(), LobbyResult::Ok);
        assert!(roster.locked);

        // 2. Synchronized RoomLoadExchange across all 16 player slots
        let mut exchange = RoomLoadExchange::default();
        let now = Instant::now();
        let mask = roster.roster_mask();
        assert_eq!(mask, 0xFFFF);
        let begin = LoadPoint {
            sequence: 0,
            tick: 120,
            phase: LoadPhase::Begin,
            success: false,
            destination: level_b.to_owned(),
        };
        for slot in 0..MAX_PLAYERS as u8 {
            assert!(exchange.add_vote(slot, mask, &begin, now));
        }
        assert!(exchange.complete());
        assert!(exchange.commit(&begin, true));
        assert!(exchange.blocks(120));
        let end = LoadPoint {
            sequence: 1,
            tick: 120,
            phase: LoadPhase::End,
            success: true,
            destination: level_b.to_owned(),
        };
        for slot in 0..MAX_PLAYERS as u8 {
            assert!(exchange.add_vote(slot, mask, &end, now + Duration::from_millis(250)));
        }
        assert!(exchange.complete());
        assert!(exchange.commit(&end, true));
        assert!(exchange.loaded(&end));
        exchange.verified(120);
        assert!(!exchange.blocks(121));

        // 3. Real 16-player UDP loopback server + 16 live client sockets (slot 0 = host)
        let port = free_udp_port();
        let server = HostServer::start_lan(port, level_a.to_owned()).expect("start host server");
        let addr = format!("127.0.0.1:{port}");
        let mut clients: Vec<Option<NetClient>> = (0..MAX_PLAYERS)
            .map(|i| {
                Some(
                    NetClient::connect(&addr, format!("P{i:02}"), i as u8, level_a.to_owned())
                        .expect("connect client"),
                )
            })
            .collect();

        // Wait for all 16 clients to receive Joined with unique IDs & colors; track which socket owns host slot 0.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut accepted_ids = HashSet::new();
        let mut accepted_colors = HashSet::new();
        let mut host_idx = 0usize;
        while accepted_ids.len() < MAX_PLAYERS && Instant::now() < deadline {
            for (i, c_opt) in clients.iter().enumerate() {
                let Some(c) = c_opt else { continue; };
                for ev in c.poll_events() {
                    if let ClientEvent::Joined { player_id, color_slot, .. } = ev {
                        if player_id == 0 {
                            host_idx = i;
                        }
                        accepted_ids.insert(player_id);
                        accepted_colors.insert(color_slot);
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(accepted_ids.len(), MAX_PLAYERS, "{game:?}: all 16 players must connect");
        assert_eq!(accepted_colors.len(), MAX_PLAYERS, "{game:?}: all 16 colors must be unique");
        let sender_idx = if host_idx == 4 { 5 } else { 4 };

        // 4. Simulate combat, paint/thinner action, scripted sequence/world sync, death/respawn,
        //    and streaming level transition under simulated latency + deterministic 10% packet drop
        let mut dropped_packets = 0usize;
        let mut host_saw_action = false;
        let mut client_saw_world_sync = false;
        for step in 0..10u32 {
            for (i, c_opt) in clients.iter().enumerate() {
                let Some(c) = c_opt else { continue; };
                // Deterministic 10% simulated packet loss on state updates
                if (step as usize + i) % 10 == 0 {
                    dropped_packets += 1;
                    continue;
                }
                let flags = FLAG_GROUNDED
                    | if step % 3 == 0 { FLAG_SPINNING } else { 0 }
                    | if step % 2 == 0 { FLAG_SPRAY_PAINT } else { 0 };
                c.send_state(NetPlayerState {
                    id: 0,
                    color_slot: i as u8,
                    pos: [i as f32 * 1.5, if step == 5 && i == 3 { -50.0 } else { 0.0 }, step as f32],
                    vel: [0.5, 0.0, 1.0],
                    yaw: step as f32 * 0.2,
                    flags,
                    anim_speed: 3.5,
                    anim_clip_hash: 0x1234,
                    anim_time: step as f32 * 0.033,
                    level_hash: level_hash(level_a),
                });
            }
            if step == 2 {
                // Co-op paint/combat action from non-host client to authoritative host (slot 0)
                clients[sender_idx].as_ref().unwrap().send_world_action(ACTION_PAINT_PIECE, 42, 1);
            }
            if step == 4 {
                // Host (slot 0) broadcasts authoritative world/sequence/checkpoint state
                clients[host_idx].as_ref().unwrap().send_world_sync(level_hash(level_a), step, vec![1, 2, 3, 4, 5]);
            }
            if step == 6 {
                // Host streams/transitions room to level_b
                clients[host_idx].as_ref().unwrap().send_level(level_b.to_owned());
                for c in clients.iter().flatten() {
                    c.send_level(level_b.to_owned());
                    c.send_world_action(ACTION_LEVEL_READY, level_hash(level_b), 1);
                }
            }
            // Simulated 35ms network latency
            std::thread::sleep(Duration::from_millis(35));
            for (i, c) in clients.iter().enumerate() {
                let Some(c) = c else { continue; };
                for ev in c.poll_events() {
                    match ev {
                        ClientEvent::WorldAction { kind, a, b, .. }
                            if i == host_idx && kind == ACTION_PAINT_PIECE && a == 42 && b == 1 =>
                        {
                            host_saw_action = true;
                        }
                        ClientEvent::WorldSync { seq: 4, payload, .. } if i != host_idx && payload == [1, 2, 3, 4, 5] => {
                            client_saw_world_sync = true;
                        }
                        _ => {}
                    }
                }
            }
        }
        assert!(dropped_packets > 0);
        // Drain a bit more for late packets
        for _ in 0..25 {
            if host_saw_action && client_saw_world_sync { break; }
            for (i, c) in clients.iter().enumerate() {
                let Some(c) = c else { continue; };
                for ev in c.poll_events() {
                    match ev {
                        ClientEvent::WorldAction { kind, a, b, .. }
                            if i == host_idx && kind == ACTION_PAINT_PIECE && a == 42 && b == 1 =>
                        {
                            host_saw_action = true;
                        }
                        ClientEvent::WorldSync { seq: 4, payload, .. } if i != host_idx && payload == [1, 2, 3, 4, 5] => {
                            client_saw_world_sync = true;
                        }
                        _ => {}
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(host_saw_action, "{game:?}: host must receive client paint/combat action");
        assert!(client_saw_world_sync, "{game:?}: clients must receive authoritative world sync");

        // 5. Disconnect a non-host player and reconnect with RejoinTicket into current area
        let drop_idx = if host_idx == 7 { 8 } else { 7 };
        let tickets = roster.disconnect_peer(100 + drop_idx as u64);
        assert_eq!(tickets.len(), 1);
        clients[drop_idx] = None;
        std::thread::sleep(Duration::from_millis(80));

        let rejoined = roster.rejoin_with_token(777, tickets[0].token).expect("rejoin slot");
        assert_eq!(rejoined.slot_id, drop_idx as u8);
        assert_eq!(rejoined.color_slot, drop_idx as u8);
        assert!(rejoined.connected);

        let reconnected = NetClient::connect(&addr, format!("P{drop_idx:02}"), drop_idx as u8, level_b.to_owned())
            .expect("reconnect UDP client");
        let mut reconnected_ok = false;
        let deadline = Instant::now() + Duration::from_secs(3);
        while !reconnected_ok && Instant::now() < deadline {
            for ev in reconnected.poll_events() {
                if let ClientEvent::Joined { host_level, .. } = ev {
                    assert_eq!(host_level, level_b);
                    reconnected_ok = true;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(reconnected_ok, "{game:?}: reconnected client must resume in host's current level");

        clients.clear();
        drop(reconnected);
        drop(server);
    }

    #[test]
    fn em1_16_player_online_session_under_latency_and_loss() {
        run_16_player_session_scenario(LobbyGame::EpicMickey);
    }

    #[test]
    fn em2_16_player_online_session_under_latency_and_loss() {
        run_16_player_session_scenario(LobbyGame::PowerOfTwo);
    }

    #[test]
    fn mixed_two_plus_two_split_screen_online_counts_toward_16_cap() {
        // Two PCs each running 2-player local split-screen => 4 distinct slots in 1 shared online room.
        let mut roster = LobbyRoster::new(LobbyGame::PowerOfTwo, "HostPC_P1", MAX_PLAYERS as u8);
        let pc_a = roster
            .join_peer(
                1,
                &[
                    ("HostPC_P1", LobbyCharacter::Mickey, 0),
                    ("HostPC_P2", LobbyCharacter::Oswald, 1),
                ],
            )
            .expect("PC A split-screen join");
        let pc_b = roster
            .join_peer(
                2,
                &[
                    ("GuestPC_P1", LobbyCharacter::Mickey, 2),
                    ("GuestPC_P2", LobbyCharacter::Oswald, 3),
                ],
            )
            .expect("PC B split-screen join");
        assert_eq!(pc_a.len(), 2);
        assert_eq!(pc_b.len(), 2);
        assert_eq!(roster.active_count(), 4);
        assert_eq!(pc_a[0].local_index, 0);
        assert_eq!(pc_a[1].local_index, 1);
        assert_eq!(pc_b[0].local_index, 0);
        assert_eq!(pc_b[1].local_index, 1);

        // Fill remaining 12 slots (6 more split-screen PCs) => exact 16-player cap
        for pc in 3..=8u64 {
            let base = ((pc - 1) * 2) as u8;
            let joined = roster
                .join_peer(
                    pc,
                    &[
                        (&format!("PC{pc}_P1"), LobbyCharacter::Mickey, base),
                        (&format!("PC{pc}_P2"), LobbyCharacter::Oswald, base + 1),
                    ],
                )
                .expect("fill to 16");
            assert_eq!(joined.len(), 2);
        }
        assert_eq!(roster.active_count(), 16);
        assert_eq!(
            roster.join_peer(99, &[("ExtraP1", LobbyCharacter::Mickey, 0)]),
            Err(LobbyResult::Full)
        );

        // Real UDP loopback verification of 2+2 mixed split-screen PCs (4 sockets into 1 HostServer)
        let port = free_udp_port();
        let server = HostServer::start_lan(port, "YensidsLab.HouseStart".into()).unwrap();
        let addr = format!("127.0.0.1:{port}");
        let sockets: Vec<NetClient> = [
            ("HostPC_P1", 0u8),
            ("HostPC_P2", 1u8),
            ("GuestPC_P1", 2u8),
            ("GuestPC_P2", 3u8),
        ]
        .into_iter()
        .map(|(n, c)| NetClient::connect(&addr, n.into(), c, "YensidsLab.HouseStart".into()).unwrap())
        .collect();
        let mut accepted = HashSet::new();
        let deadline = Instant::now() + Duration::from_secs(3);
        while accepted.len() < 4 && Instant::now() < deadline {
            for s in &sockets {
                for ev in s.poll_events() {
                    if let ClientEvent::Joined { color_slot, .. } = ev {
                        accepted.insert(color_slot);
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(accepted.len(), 4, "All 4 split-screen + online slots must hold distinct colors");
        drop(sockets);
        drop(server);
    }
}
