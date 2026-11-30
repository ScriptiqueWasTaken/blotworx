//! Native retail boss & large-enemy controllers disassembled from `MickeyF213923.213924.rel`:
//! - `BEH_TheBlobVacuum` (`REL 0x063390..0x065b50`, `[BEH_TheBlobVacuum_Default]`)
//! - `BEH_TronPete` (`REL 0x10a80c..0x10d500`, `[BEH_TronPete_TronPete]`, states `0..9`, phases `0..6`)
//! - `BEH_AnimatronicHook` (`REL 0x10da98..0x10f870`, `vtable 0x4d66ec`, states `0..11`, phases `0..2`)
//! - `BEH_ShadowBlot` & `ShadowBlot*State` (`REL 0x0ef710..0x0fb000`, `0x133500..0x137200`, `[BEH_ShadowBlot_Default]`)
//! - `BEH_BlotTentacleSweep` (`REL 0x067570`) & `ClockTower` (`REL 0x05c918` + arena callbacks)

use super::assets::World;
use anyhow::Result;
use std::collections::BTreeMap;

#[derive(Default)]
pub struct State {
    vacuum: BTreeMap<usize, Vacuum>,
    bosses: BTreeMap<usize, BossRuntime>,
    pub boss_attacks: u64,
    pub blotling_spawns: u64,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum ShadowBlotState {
    #[default]
    Wait,
    Idle,
    Melee,
    Throw,
    ChargeWindup,
    ChargeLoop,
    ChargeRecover,
    DiveWindup,
    DiveLaunch,
    DiveSplat,
    DiveRecover,
    EmergeEnter,
    EmergeVulnerable,
    EmergeExit,
    SpawnBlotling,
}

#[derive(Default)]
struct BossRuntime {
    awake: bool,
    state_id: u8,
    phase: u32,
    next_attack: f32,
    next_spawn: f32,
    stunned_until: f32,
    was_stunned: bool,
    ink_accumulated: f32,
    paint_accumulated: f32,
    thinner_accumulated: f32,
    attack_cycle: u32,
    last_attack_kind: u8,
    blot_state: ShadowBlotState,
    state_until: f32,
    volley_remaining: u8,
    volley_next_shot: f32,
    orbit_dir: f32,
    smooth_vel: [f32; 3],
    swoop_target: Option<[f32; 3]>,
    lunge_until: f32,
    lunge_dir: [f32; 2],
    initial_health: Option<i32>,
    hits_since_emerge: u32,
}

#[derive(Default)]
struct Vacuum {
    until: f32,
    next_attack: f32,
    choked_until: f32,
    effective_thinner: f32,
}

impl State {
    pub(super) fn retire(&mut self, entity: usize) {
        self.vacuum.remove(&entity);
        self.bosses.remove(&entity);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum BossKind {
    TronPete,
    AnimatronicHook,
    ShadowBlot,
    ShadowBlotGround,
    ShadowBlotHands,
    ClockTower,
}

impl BossKind {
    pub(super) fn of(ai_type: &str) -> Option<Self> {
        let low = ai_type.to_ascii_lowercase();
        if low.split(':').next() == Some("tronpete") {
            Some(Self::TronPete)
        } else if low.contains("animatronichook") {
            Some(Self::AnimatronicHook)
        } else if low.contains("shadowblothands") {
            Some(Self::ShadowBlotHands)
        } else if low.contains("shadowblotground") {
            Some(Self::ShadowBlotGround)
        } else if low.contains("shadowblot") {
            Some(Self::ShadowBlot)
        } else if low.contains("clocktower") {
            Some(Self::ClockTower)
        } else {
            None
        }
    }
}

impl World {
    fn is_blob(&self, actor: usize) -> bool {
        self.ai_brains.get(&actor).is_some_and(|brain| {
            brain.behaviors.iter().any(|behavior| {
                behavior == "TheBlobVacuum" || behavior.eq_ignore_ascii_case("SlobberVacuum")
            })
        })
    }

    fn blob_vacuum_setting(&self, name: &str, fallback: f32) -> f32 {
        self.runtime_settings
            .get(&format!("BEH_TheBlobVacuum_Default_{name}"))
            .and_then(|value| super::config_value::decimal_float(value).ok())
            .filter(|value| value.is_finite() && *value >= 0.)
            .unwrap_or(fallback)
    }

    /// `REL 0x063390..0x065b50`: `BEH_TheBlobVacuum` stimulus listener on `TheBlob` & `TheBlobMouth`.
    pub(super) fn record_blob_vacuum_stimuli(&mut self, target: usize, stimuli: &[(u32, f32)]) {
        let actor = if self.entities[target]
            .name
            .to_ascii_lowercase()
            .contains("theblobmouth")
        {
            self.transform_hierarchy
                .get(&target)
                .map_or(target, |node| node.parent)
        } else {
            target
        };
        if let Some(vacuum) = self.boss_controllers.vacuum.get_mut(&actor) {
            if vacuum.until > self.animation_time {
                vacuum.effective_thinner += stimuli
                    .iter()
                    .filter(|&&(kind, amount)| kind == 0 && amount > 0.)
                    .map(|&(_, amount)| amount)
                    .sum::<f32>();
            }
        }
    }

    /// `REL 0x063390..0x065b50`: `BEH_TheBlobVacuum` update tick.
    pub(super) fn advance_blob_vacuum(
        &mut self,
        actor: usize,
        can_start: bool,
        paused: bool,
        shape: usize,
        pose: [f32; 3],
        aim: [f32; 3],
        facing: [f32; 2],
    ) -> Result<bool> {
        if !self.is_blob(actor)
            || !self
                .authored_havok
                .has_event(actor, "EVENT_Start_AttackVacuum")
        {
            return Ok(false);
        }
        let now = self.animation_time;
        let x = pose[0] - aim[0];
        let z = pose[2] - aim[2];
        let distance = x.hypot(z);
        let forward = (-x * facing[0] - z * facing[1]) / distance.max(0.001);
        let cone = self
            .blob_vacuum_setting("ConeHalfAngle", 45.)
            .to_radians()
            .cos();
        let abort_distance = self.blob_vacuum_setting("AbortDistance", 4.);
        let choke_damage = self.blob_vacuum_setting("DamageToChoke", 8.);
        let vacuum_duration = self.blob_vacuum_setting("VacuumTime", 6.);
        let state = self.boss_controllers.vacuum.entry(actor).or_default();
        if state.choked_until > now {
            return Ok(true);
        }
        if state.until > 0. {
            let loop_active = self
                .authored_havok
                .active_state_time(actor, "Vacuum_loop")
                .is_some();
            let choke = state.effective_thinner >= choke_damage && choke_damage > 0.;
            if choke
                || now >= state.until
                || paused
                || (loop_active && distance <= abort_distance)
            {
                state.until = 0.;
                if choke {
                    state.choked_until = now + 4.5;
                    state.next_attack = now + 7.5;
                }
                let event = if choke {
                    "EVENT_Start_AttackVacuumChoke"
                } else {
                    "EVENT_Finish_AttackVacuum"
                };
                self.authored_havok.send_event(actor, event)?;
            } else if loop_active
                && forward >= cone
                && distance > 0.001
                && self.script_player_available
                && self.ai_line_of_sight_clear(shape, pose, aim, self.player_entity)?
            {
                let near = self.blob_vacuum_setting("SuctionMaxSpeed", 10.);
                let far = self.blob_vacuum_setting("SuctionMinSpeed", 6.);
                let weight = ((distance - abort_distance) / 7.).clamp(0., 1.);
                let pull = near + (far - near) * weight;
                let velocity = &mut self.script_player.velocity;
                let direction = [x / distance, z / distance];
                let along = velocity[0] * direction[0] + velocity[2] * direction[1];
                let add = (pull - along).max(0.);
                velocity[0] += direction[0] * add;
                velocity[2] += direction[1] * add;
            }
            return Ok(true);
        }
        if self
            .authored_havok
            .active_state_time(actor, "VacuumAttack")
            .is_some()
        {
            return Ok(true);
        }
        if !can_start || paused || now < state.next_attack || forward < cone {
            return Ok(false);
        }
        let Some(weapon) = self.child_entity_by_name(actor, "theblobvacuum")? else {
            return Ok(false);
        };
        let Some(component) = self.entities[weapon]
            .components
            .iter()
            .find(|c| c.class_name == "WeaponComponent")
        else {
            return Ok(false);
        };
        let value = |name| {
            component
                .properties
                .iter()
                .find(|p| p.name == name)
                .and_then(|p| p.value.as_f64())
                .map(|value| value as f32)
        };
        let (Some(minimum), Some(maximum), Some(refire)) = (
            value("WeaponMinRange"),
            value("WeaponMaxRange"),
            value("WeaponMinRefireTime"),
        ) else {
            return Ok(false);
        };
        if !(minimum..=maximum).contains(&distance) {
            return Ok(false);
        }
        self.authored_havok
            .send_event(actor, "EVENT_Start_AttackVacuum")?;
        self.boss_controllers.vacuum.insert(
            actor,
            Vacuum {
                until: now + vacuum_duration.max(1.0),
                next_attack: now + refire,
                choked_until: 0.,
                effective_thinner: 0.,
            },
        );
        Ok(true)
    }

    pub(super) fn boss_kind(&self, actor: usize) -> Option<BossKind> {
        BossKind::of(&self.ai_brains.get(&actor)?.ai_type)
    }

    /// Resolves `ShadowBlotMouth` or child hitboxes back to the owning boss entity (`REL 0x0f02e0..0x0f03b0`).
    fn resolve_boss_stimulus_owner(&self, target: usize) -> Option<(usize, BossKind)> {
        if let Some(kind) = self.boss_kind(target) {
            return Some((target, kind));
        }
        let parent = self.transform_hierarchy.get(&target)?.parent;
        self.boss_kind(parent).map(|kind| (parent, kind))
    }

    /// Observes Havok/Lua `AnimEvent` transitions on bosses (`REL 0x10c58c`, `REL 0x10ea34`, `REL 0x133dc4`).
    pub(super) fn record_boss_anim_event(&mut self, actor: usize, event: &str) {
        let Some(kind) = self.boss_kind(actor) else {
            return;
        };
        let now = self.animation_time;
        let startup_phase = self
            .runtime_settings
            .get("BEH_TronPete_TronPete_StartupPhase")
            .and_then(|v| v.trim().parse::<u32>().ok())
            .unwrap_or(0);
        let state = self.boss_controllers.bosses.entry(actor).or_default();
        match kind {
            BossKind::TronPete => match event {
                // REL 0x10c58c: 0x97 EVENT_WakeUp transitions State 2 -> active combat
                "EVENT_WakeUp" => {
                    state.awake = true;
                    state.state_id = 1;
                    state.phase = state.phase.max(startup_phase);
                    state.next_attack = state.next_attack.max(now + 1.25);
                }
                // The authored valve script issues these after accepting a fill.
                // REL 0x10c404 and 0x10c51c keep separate paint and thinner
                // paths and restart progression when the outcome changes.
                "EVENT_PaintTron" | "EVENT_ThinTron" => {
                    let previous = state.phase;
                    state.phase = match (event, previous) {
                        ("EVENT_PaintTron", 0 | 2 | 4) => 1,
                        ("EVENT_PaintTron", 1) => 3,
                        ("EVENT_PaintTron", 3) => 5,
                        ("EVENT_ThinTron", 0 | 1 | 3) => 2,
                        ("EVENT_ThinTron", 2) => 4,
                        ("EVENT_ThinTron", 4) => 6,
                        _ => previous,
                    };
                    state.stunned_until = 0.;
                    state.was_stunned = false;
                    if previous == 3 && state.phase == 5 {
                        self.emit_entity_output(actor, "TronPeteDefeated_Paint", self.player_entity);
                    }
                    self.emit_entity_output(actor, "OnAdvanceBossStage", self.player_entity);
                }
                "EVENT_GoToSleep"
                | "EVENT_RezOut"
                | "EVENT_DeRez"
                | "EVENT_StartCollapse"
                | "EVENT_Talk1_intro"
                | "EVENT_Talk2_intro"
                | "EVENT_Talk3_intro"
                | "EVENT_TalkDisc" => {
                    state.awake = false;
                    state.state_id = 2;
                }
                _ => {}
            },
            BossKind::AnimatronicHook => match event {
                // REL 0x10ea34 -> 0x10ef64: 0x97 EVENT_WakeUp transitions State 0 -> active combat
                "EVENT_WakeUp" | "EVENT_EnableMotion" => {
                    state.awake = true;
                    state.state_id = 1;
                    state.next_attack = state.next_attack.max(now + 1.2);
                }
                "EVENT_GoToSleep" | "EVENT_Start_Cutscene" | "EVENT_Start_Intro" => {
                    state.awake = false;
                    state.state_id = 0;
                }
                _ => {}
            },
            BossKind::ShadowBlot | BossKind::ShadowBlotGround | BossKind::ShadowBlotHands => {
                match event {
                    "EVENT_Stop_Intro"
                    | "EVENT_Start_IdleEnterTop"
                    | "EVENT_Start_IdleEnterBottom"
                    | "EVENT_EnableMotion" => {
                        state.awake = true;
                        state.blot_state = ShadowBlotState::Idle;
                        state.next_attack = state.next_attack.max(now + 1.5);
                        state.next_spawn = state.next_spawn.max(now + 10.0);
                    }
                    "EVENT_Start_Intro"
                    | "EVENT_Start_Cutscene"
                    | "EVENT_Start_Outro"
                    | "EVENT_DisableLifeColor" => {
                        state.awake = false;
                        state.blot_state = ShadowBlotState::Wait;
                    }
                    _ => {}
                }
            }
            BossKind::ClockTower => {}
        }
    }

    /// Handles Havok animation event IDs emitted by boss behavior graphs (`REL 0x10caac..0x10ee14`).
    pub(super) fn advance_boss_animation_event(&mut self, actor: usize, event: u32) -> Result<()> {
        let Some(kind) = self.boss_kind(actor) else {
            return Ok(());
        };
        match kind {
            BossKind::TronPete => {
                // REL 0x10caac..0x10d1fc: 1-way (0x12a/0x166), 3-way (0x168), and 5-way (0x16a) fan volleys
                let fan_count = match event {
                    0x12a | 0x166 => Some(1usize),
                    0x168 => Some(3usize),
                    0x16a => Some(5usize),
                    _ => None,
                };
                if let Some(count) = fan_count {
                    self.fire_tron_pete_fan_volley(actor, count);
                }
            }
            BossKind::AnimatronicHook => {
                // REL 0x10ed90..0x10ee14: 0x188 strips Hook's clothes/armor child slot & advances phase
                if event == 0x188 {
                    self.strip_hook_armor_piece(actor);
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// `REL 0x10caac..0x10d1fc`: Fires 1, 3, or 5 fan projectiles at `0.392699 rad` (`22.5°`) spacing.
    fn fire_tron_pete_fan_volley(&mut self, actor: usize, count: usize) {
        let _ = self.prepare_child_slots(actor);
        let weapon = self.live_child_slots.get(&actor).and_then(|slots| {
            slots.iter().flatten().copied().find(|&child| {
                !self.removed_entities.contains(&child)
                    && self.entities[child]
                        .components
                        .iter()
                        .any(|c| c.class_name == "ShooterComponent")
            })
        });
        let Some(weapon) = weapon else {
            return;
        };
        let src = self.entities[actor].transform;
        let dst = self.entities[self.player_entity].transform;
        let dx = dst[12] - src[12];
        let dz = dst[14] - src[14];
        let dist = dx.hypot(dz).max(0.5);
        let base_angle = dx.atan2(dz);
        let half = (count as f32 - 1.0) * 0.5;
        // REL 0x10cb80: step = 0.39269908 rad (pi / 8 = 22.5 deg)
        let step_rad = std::f32::consts::FRAC_PI_8;
        for i in 0..count {
            let offset = (i as f32 - half) * step_rad;
            let angle = base_angle + offset;
            let (s, c) = angle.sin_cos();
            let aim = [src[12] + s * dist, dst[13], src[14] + c * dist];
            self.projectiles.queue(actor, weapon, aim);
        }
    }

    /// `REL 0x10ed90..0x10ee14`: Strips `AI_AnimatronicHook_Clothes` / armor child entity and advances Hook's phase.
    fn strip_hook_armor_piece(&mut self, actor: usize) {
        let _ = self.prepare_child_slots(actor);
        let piece = self.live_child_slots.get(&actor).and_then(|slots| {
            slots.iter().flatten().copied().find(|&child| {
                !self.removed_entities.contains(&child)
                    && !self.hidden_entities.contains(&child)
                    && {
                        let low = self.entities[child].name.to_ascii_lowercase();
                        low.contains("clothes") || low.contains("coat") || low.contains("hat") || low.contains("armor")
                    }
            })
        });
        if let Some(child) = piece {
            let _ = self.set_entity_hidden(child, true);
        }
        let st = self.boss_controllers.bosses.entry(actor).or_default();
        st.phase = (st.phase + 1).min(2);
    }

    pub(super) fn record_boss_stimuli(&mut self, target: usize, stimuli: &[(u32, f32)]) {
        let Some((actor, kind)) = self.resolve_boss_stimulus_owner(target) else {
            return;
        };
        let now = self.animation_time;
        let paint_amt: f32 = stimuli
            .iter()
            .filter(|&&(k, a)| k == 1 && a > 0.)
            .map(|&(_, a)| a)
            .sum();
        let thin_amt: f32 = stimuli
            .iter()
            .filter(|&&(k, a)| k == 0 && a > 0.)
            .map(|&(_, a)| a)
            .sum();
        let hit_spin = stimuli.iter().any(|&(k, a)| matches!(k, 3 | 8) && a > 0.);
        let hit_ink = paint_amt > 0. || thin_amt > 0.;
        let state = self.boss_controllers.bosses.entry(actor).or_default();
        match kind {
            BossKind::TronPete => {
                // REL 0x10bdec..0x10be40: Deflected disc / Spin enters State 9 (dazed, opening back valve)
                // and emits 0x8026 (TronPeteStunned).
                if hit_spin {
                    state.state_id = 9;
                    state.stunned_until = state.stunned_until.max(now + 6.0);
                    state.was_stunned = true;
                    state.lunge_until = 0.;
                    state.volley_remaining = 0;
                    if self.authored_havok.contains(actor) {
                        for ev in [
                            "EVENT_ReactDazed",
                            "EVENT_DiscRightTired",
                            "EVENT_ReactHitCenter",
                        ] {
                            if self.authored_havok.has_event(actor, ev) {
                                let _ = self.authored_havok.send_event(actor, ev);
                                break;
                            }
                        }
                    }
                    self.emit_entity_output(actor, "TronPeteStunned", self.player_entity);
                    self.emit_entity_output(actor, "OnBossStunned", self.player_entity);
                }
            }
            BossKind::AnimatronicHook => {
                // REL 0x10e500..0x10ee14: Spin staggers Hook; thinning clothes strips armor (0x188)
                if hit_spin {
                    state.stunned_until = state.stunned_until.max(now + 1.8);
                    state.was_stunned = true;
                    state.lunge_until = 0.;
                    if self.authored_havok.contains(actor) {
                        for ev in ["EVENT_Start_HitReaction", "EVENT_Start_HitReact"] {
                            if self.authored_havok.has_event(actor, ev) {
                                let _ = self.authored_havok.send_event(actor, ev);
                                break;
                            }
                        }
                    }
                } else if thin_amt > 0. {
                    state.thinner_accumulated += thin_amt;
                    if state.thinner_accumulated >= 10.0 {
                        state.thinner_accumulated = 0.;
                        self.strip_hook_armor_piece(actor);
                    }
                }
            }
            BossKind::ShadowBlot | BossKind::ShadowBlotGround | BossKind::ShadowBlotHands => {
                if hit_ink {
                    state.ink_accumulated += paint_amt + thin_amt;
                    state.paint_accumulated += paint_amt;
                    state.thinner_accumulated += thin_amt;
                    state.hits_since_emerge = state.hits_since_emerge.saturating_add(1);
                    if self.authored_havok.contains(actor) {
                        let ev = if state.blot_state == ShadowBlotState::EmergeVulnerable
                            && self
                                .authored_havok
                                .has_event(actor, "EVENT_Start_EmergeVulnerableHit")
                        {
                            "EVENT_Start_EmergeVulnerableHit"
                        } else if self.authored_havok.has_event(actor, "EVENT_Start_ReactHitAir") {
                            "EVENT_Start_ReactHitAir"
                        } else {
                            "EVENT_Start_HitReact"
                        };
                        if self.authored_havok.has_event(actor, ev) {
                            let _ = self.authored_havok.send_event(actor, ev);
                        }
                        if matches!(
                            state.blot_state,
                            ShadowBlotState::ChargeLoop | ShadowBlotState::DiveLaunch
                        ) {
                            state.blot_state = ShadowBlotState::Idle;
                            state.state_until = 0.;
                            state.swoop_target = None;
                            if self.authored_havok.has_event(actor, "EVENT_Finish_AttackCharge") {
                                let _ = self
                                    .authored_havok
                                    .send_event(actor, "EVENT_Finish_AttackCharge");
                            }
                        }
                    }
                }
            }
            BossKind::ClockTower => {
                if hit_ink || hit_spin {
                    state.stunned_until = state.stunned_until.max(now + 1.2);
                    state.was_stunned = true;
                    if self.authored_havok.contains(actor) {
                        let _ = self.authored_havok.send_event(actor, "EVENT_Start_HitReact");
                    }
                }
            }
        }
    }

    fn nearest_boss_attraction(&self, source: [f32; 3], max_dist: f32) -> Option<[f32; 3]> {
        let mut best: Option<(f32, [f32; 3])> = None;
        let max_sq = max_dist * max_dist;
        for (&idx, (template, _)) in &self.havok_actors {
            if (template != "painttv" && template != "paintwatch")
                || self.removed_entities.contains(&idx)
                || self.hidden_entities.contains(&idx)
                || !self.entity_scene_active(idx)
            {
                continue;
            }
            let t = self.entities[idx].transform;
            let p = [t[12], t[13], t[14]];
            let d2 = (p[0] - source[0]).powi(2) + (p[2] - source[2]).powi(2);
            if d2 <= max_sq && best.is_none_or(|(bd, _)| d2 < bd) {
                best = Some((d2, p));
            }
        }
        best.map(|(_, p)| p)
    }

    /// Advances retail boss controllers (`REL 0x10a80c`, `0x10da98`, `0x0ef710`).
    pub(super) fn advance_boss_controller(
        &mut self,
        actor: usize,
        paused: bool,
        dead: bool,
        shape: usize,
        source: [f32; 3],
        player_pos: [f32; 3],
        delta: f32,
    ) -> Result<bool> {
        let Some(kind) = self.boss_kind(actor) else {
            return Ok(false);
        };
        if paused || dead {
            return Ok(false);
        }
        let now = self.animation_time;

        // REL 0x10c58c (TronPete State 2), REL 0x10ea34 (AnimatronicHook State 0),
        // REL 0x13356c (ShadowBlotWaitState): hold inactive until awakened and cutscene completes.
        if kind != BossKind::ClockTower {
            if self.cutscene_input.restricted || !self.script_player_available {
                let _ = self.collision.set_simulation_velocity(shape, [0., 0., 0.]);
                return Ok(true);
            }
            let awake = self
                .boss_controllers
                .bosses
                .get(&actor)
                .is_some_and(|s| s.awake);
            if !awake {
                let global_ready = match kind {
                    BossKind::TronPete => self.globals.get("FightStarted").is_some_and(|v| v != 0),
                    BossKind::AnimatronicHook => {
                        self.globals.get("FightStarted").is_some_and(|v| v != 0)
                            || self.globals.get("HookFightStarted").is_some_and(|v| v != 0)
                            || (player_pos[0] - source[0]).hypot(player_pos[2] - source[2]) <= 24.0
                    }
                    BossKind::ShadowBlot
                    | BossKind::ShadowBlotGround
                    | BossKind::ShadowBlotHands => {
                        self.globals
                            .get("SBB_IntroStart_Played")
                            .is_some_and(|v| v != 0)
                    }
                    BossKind::ClockTower => true,
                };
                if global_ready {
                    let st = self.boss_controllers.bosses.entry(actor).or_default();
                    st.awake = true;
                    st.next_attack = now + 1.5;
                    st.next_spawn = now + 10.0;
                } else {
                    let _ = self.collision.set_simulation_velocity(shape, [0., 0., 0.]);
                    return Ok(true);
                }
            }
        }

        let dx = player_pos[0] - source[0];
        let dy = player_pos[1] - source[1];
        let dz = player_pos[2] - source[2];
        let distance = dx.hypot(dz);

        // Compute life stage from remaining health or LifeStage1..3 (`[BEH_ShadowBlot_Default]`)
        let health_now = self.runtime_health.get(&actor).map(|h| h.health);
        {
            let state = self.boss_controllers.bosses.entry(actor).or_default();
            if state.initial_health.is_none() {
                state.initial_health = health_now.filter(|&h| h > 0);
            }
            if let (Some(cur), Some(init)) = (health_now, state.initial_health) {
                let ratio = (cur as f32 / init.max(1) as f32).clamp(0., 1.);
                let next_phase = if ratio > 0.67 {
                    0
                } else if ratio > 0.335 {
                    1
                } else {
                    2
                };
                if next_phase > state.phase && kind != BossKind::TronPete {
                    state.phase = next_phase;
                }
            }
        }

        // Stun / dazed recovery (`REL 0x10bc00..0x10bcf0` emits 0x802c `TronPeteRecovered`)
        if now < self.boss_controllers.bosses[&actor].stunned_until {
            let _ = self.collision.set_simulation_velocity(shape, [0., 0., 0.]);
            let _ = self
                .authored_havok
                .write_native_variable(actor, "VAR_Forward_Speed", 0u32);
            return Ok(true);
        } else if self.boss_controllers.bosses[&actor].was_stunned {
            self.boss_controllers.bosses.get_mut(&actor).unwrap().was_stunned = false;
            self.boss_controllers.bosses.get_mut(&actor).unwrap().state_id = 1;
            if kind == BossKind::TronPete {
                self.emit_entity_output(actor, "TronPeteRecovered", self.player_entity);
            }
            for ev in [
                "EVENT_ReactDazedRecover",
                "EVENT_Done_Stunned",
                "EVENT_Finish_Disc",
                "EVENT_Stop_Stun",
                "EVENT_ForceNormalIdle",
            ] {
                if self.authored_havok.has_event(actor, ev) {
                    let _ = self.authored_havok.send_event(actor, ev);
                    break;
                }
            }
        }

        // AttractAISensor distraction (`SENS_Attract_TronPete` State 7 `REL 0x10add0`,
        // `SENS_Attract_AnimatronicHook` State 6 `REL 0x10dcb0`, `BEH_ShadowBlotWatchAttraction`)
        let attract_dist = match kind {
            BossKind::TronPete => self.boss_setting("SENS_Attract_TronPete_ViewConeDistance", 100.0),
            BossKind::AnimatronicHook => {
                self.boss_setting("SENS_Attract_AnimatronicHook_ViewConeDistance", 100.0)
            }
            BossKind::ShadowBlot | BossKind::ShadowBlotGround | BossKind::ShadowBlotHands => {
                self.boss_setting("BEH_ShadowBlotWatchAttraction_Default_AttractionViewDistance", 10.0)
            }
            BossKind::ClockTower => 0.0,
        };
        if attract_dist > 0.0 {
            if let Some(att_pos) = self.nearest_boss_attraction(source, attract_dist.min(20.0)) {
                let adx = att_pos[0] - source[0];
                let adz = att_pos[2] - source[2];
                let adist = adx.hypot(adz);
                if adist > 0.05 {
                    let desired_yaw = (-adx).atan2(adz);
                    let rot = self.entities[actor].runtime_rotation;
                    let current = rot[6].atan2(rot[8]);
                    let step = super::physics::facing_delta(current, desired_yaw, 5.0, delta);
                    let (s, c) = (current + step).sin_cos();
                    let _ = self.warp_character_body(
                        actor,
                        super::native_hk_transform::from_entity(
                            [c, 0., -s, 0., 1., 0., s, 0., c],
                            source,
                        ),
                    );
                }
                let _ = self.collision.set_simulation_velocity(shape, [0., 0., 0.]);
                let _ = self
                    .authored_havok
                    .write_native_variable(actor, "VAR_Forward_Speed", 0u32);
                return Ok(true);
            }
        }

        if kind != BossKind::ClockTower && distance > 0.05 {
            let desired_yaw = (-dx).atan2(dz);
            let rot = self.entities[actor].runtime_rotation;
            let current = rot[6].atan2(rot[8]);
            let turn_rate = if kind == BossKind::TronPete { 6.0 } else { 5.0 };
            let step = super::physics::facing_delta(current, desired_yaw, turn_rate, delta);
            let (s, c) = (current + step).sin_cos();
            let transform = super::native_hk_transform::from_entity(
                [c, 0., -s, 0., 1., 0., s, 0., c],
                source,
            );
            let _ = self.warp_character_body(actor, transform);
            let _ = self.publish_npc_ai_facing(actor, [dx / distance, 0., dz / distance]);
        }

        let _ = self.prepare_child_slots(actor);
        let mut ranged_weapon = None;
        let mut melee_weapon = None;
        if let Some(slots) = self.live_child_slots.get(&actor) {
            for child in slots.iter().flatten().copied() {
                if self.removed_entities.contains(&child) {
                    continue;
                }
                if ranged_weapon.is_none()
                    && self.entities[child]
                        .components
                        .iter()
                        .any(|c| c.class_name == "ShooterComponent")
                {
                    ranged_weapon = Some(child);
                }
                if melee_weapon.is_none()
                    && self.entities[child]
                        .components
                        .iter()
                        .any(|c| c.class_name == "TriggerDamageComponent")
                {
                    melee_weapon = Some(child);
                }
            }
        }

        let cur_phase = self.boss_controllers.bosses[&actor].phase;
        let state_next_attack = self.boss_controllers.bosses[&actor].next_attack;
        let state_next_spawn = self.boss_controllers.bosses[&actor].next_spawn;
        let lunge_until = self.boss_controllers.bosses[&actor].lunge_until;
        let lunge_dir = self.boss_controllers.bosses[&actor].lunge_dir;

        match kind {
            BossKind::TronPete => {
                // REL 0x10aa8c..0x10ac50: Phase 0 rate=1.25s, ConfigFiles RateAttackTimeLimit=2.0
                let base_rate = self.boss_setting("BEH_TronPete_TronPete_RateAttackTimeLimit", 2.0);
                let rate_limit = match cur_phase {
                    0 => base_rate.min(1.8).max(1.25),
                    1 | 2 => (base_rate * 0.85).max(1.35),
                    _ => (base_rate * 0.7).max(1.15),
                };
                let volley_rem = self.boss_controllers.bosses[&actor].volley_remaining;
                let volley_due = self.boss_controllers.bosses[&actor].volley_next_shot;
                if volley_rem > 0 && now >= volley_due {
                    let st = self.boss_controllers.bosses.get_mut(&actor).unwrap();
                    st.volley_remaining = volley_rem - 1;
                    st.volley_next_shot = now + 0.28;
                    let fan_count = match cur_phase {
                        0 => 1,
                        1 | 2 => 3,
                        _ => 5,
                    };
                    self.fire_tron_pete_fan_volley(actor, fan_count);
                }
                if now < lunge_until {
                    let rush_speed = 9.0;
                    let _ = self.collision.set_simulation_velocity(
                        shape,
                        [lunge_dir[0] * rush_speed, 0., lunge_dir[1] * rush_speed],
                    );
                    let _ = self.authored_havok.write_native_variable(
                        actor,
                        "VAR_Forward_Speed",
                        rush_speed.to_bits(),
                    );
                    return Ok(true);
                }
                let view_dist = self.boss_setting("SENS_SeeEnemy_TronPete_ViewConeDistance", 25.0).max(25.0);
                if distance <= view_dist + 7.0 && now >= state_next_attack {
                    let st = self.boss_controllers.bosses.get_mut(&actor).unwrap();
                    st.attack_cycle = st.attack_cycle.wrapping_add(1);
                    let cycle = st.attack_cycle;
                    let last = st.last_attack_kind;
                    self.boss_controllers.boss_attacks += 1;

                    let pick = if distance <= 4.5 && last != 0 {
                        0
                    } else {
                        match cycle % 5 {
                            1 | 4 => 1, // Identity Disc (ReflectiveProjectile)
                            2 => 2,     // Fan Shot (1 / 3 / 5 shots per phase table REL 0x10aa8c)
                            3 => 3,     // Hellfire Thinner Lob
                            _ => 4,     // Shields / Phase-5+ Rush
                        }
                    };
                    st.last_attack_kind = pick;
                    st.next_attack = now + rate_limit + if pick == 3 { 0.7 } else { 0.0 };

                    match pick {
                        0 => {
                            for ev in ["EVENT_Stomp", "EVENT_ReactStompBack", "EVENT_SmallHop"] {
                                if self.authored_havok.has_event(actor, ev) {
                                    let _ = self.authored_havok.send_event(actor, ev);
                                    break;
                                }
                            }
                        }
                        1 => {
                            let disc_ev = if cycle % 2 == 0 {
                                "EVENT_Start_DiscRight"
                            } else {
                                "EVENT_Start_Disc"
                            };
                            for ev in [disc_ev, "EVENT_Start_Disc", "EVENT_Start_AttackRanged"] {
                                if self.authored_havok.has_event(actor, ev) {
                                    let _ = self.authored_havok.send_event(actor, ev);
                                    break;
                                }
                            }
                            if let Some(weapon) = ranged_weapon {
                                self.projectiles.queue(actor, weapon, player_pos);
                            }
                        }
                        2 => {
                            let shot_ev = match cur_phase {
                                0 => "EVENT_Start_Shot",
                                1 | 2 => "EVENT_Start_DoubleShot",
                                _ => "EVENT_Start_TripleShot",
                            };
                            for ev in [shot_ev, "EVENT_Start_Shot", "EVENT_Start_AttackRanged"] {
                                if self.authored_havok.has_event(actor, ev) {
                                    let _ = self.authored_havok.send_event(actor, ev);
                                    break;
                                }
                            }
                            let fan_count = match cur_phase {
                                0 => 1,
                                1 | 2 => 3,
                                _ => 5,
                            };
                            self.fire_tron_pete_fan_volley(actor, fan_count);
                        }
                        3 => {
                            let lob_ev = match cur_phase {
                                0 => "EVENT_Start_Hellfire",
                                1 | 2 => "EVENT_Start_TripleHellfire",
                                _ => "EVENT_Start_QuintupleHellfire",
                            };
                            for ev in [lob_ev, "EVENT_Start_Hellfire", "EVENT_Start_AttackRanged"] {
                                if self.authored_havok.has_event(actor, ev) {
                                    let _ = self.authored_havok.send_event(actor, ev);
                                    break;
                                }
                            }
                            if let Some(weapon) = ranged_weapon {
                                self.projectiles.queue(
                                    actor,
                                    weapon,
                                    [player_pos[0], player_pos[1] + 0.5, player_pos[2]],
                                );
                            }
                        }
                        _ => {
                            if cur_phase >= 4 && distance > 5.0 {
                                let inv = 1.0 / distance.max(0.01);
                                let st = self.boss_controllers.bosses.get_mut(&actor).unwrap();
                                st.lunge_dir = [dx * inv, dz * inv];
                                st.lunge_until = now + 0.55;
                                for ev in ["EVENT_StepForward", "EVENT_SmallHop"] {
                                    if self.authored_havok.has_event(actor, ev) {
                                        let _ = self.authored_havok.send_event(actor, ev);
                                        break;
                                    }
                                }
                            } else {
                                for ev in ["EVENT_RaiseShields", "EVENT_Taunt1", "EVENT_Taunt2"] {
                                    if self.authored_havok.has_event(actor, ev) {
                                        let _ = self.authored_havok.send_event(actor, ev);
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
                Ok(true)
            }
            BossKind::AnimatronicHook => {
                // REL 0x10da98..0x10f870: AnimatronicHook states 0..11, 0.314159 rad turn tolerance
                let rot = self.entities[actor].runtime_rotation;
                let facing = [rot[2], rot[8]];
                let aligned = distance <= 0.05
                    || (facing[0] * dx + facing[1] * dz) / distance >= 0.314159_f32.cos();
                if now < lunge_until {
                    let lunge_speed = 8.5 + cur_phase as f32 * 1.2;
                    let _ = self.collision.set_simulation_velocity(
                        shape,
                        [lunge_dir[0] * lunge_speed, 0., lunge_dir[1] * lunge_speed],
                    );
                    let _ = self.authored_havok.write_native_variable(
                        actor,
                        "VAR_Forward_Speed",
                        lunge_speed.to_bits(),
                    );
                    return Ok(true);
                }
                let chase_speed = 4.6 + cur_phase as f32 * 0.7;
                if distance > 3.2 {
                    let dir = self.steer_ai_route(actor, shape, source, player_pos, false)?;
                    let _ = self.collision.set_simulation_velocity(
                        shape,
                        [dir[0] * chase_speed, 0., dir[1] * chase_speed],
                    );
                    let _ = self.authored_havok.write_native_variable(
                        actor,
                        "VAR_Forward_Speed",
                        chase_speed.to_bits(),
                    );
                    if self
                        .authored_havok
                        .has_event(actor, "EVENT_Start_Walking_On_Ground")
                    {
                        let _ = self
                            .authored_havok
                            .send_event(actor, "EVENT_Start_Walking_On_Ground");
                    }
                    if aligned && distance <= 12.0 && now >= state_next_attack {
                        let st = self.boss_controllers.bosses.get_mut(&actor).unwrap();
                        st.attack_cycle = st.attack_cycle.wrapping_add(1);
                        let cycle = st.attack_cycle;
                        st.next_attack = now + (2.3 - cur_phase as f32 * 0.3).max(1.4);
                        self.boss_controllers.boss_attacks += 1;
                        if cycle % 2 == 0 {
                            let inv = 1.0 / distance.max(0.01);
                            st.lunge_dir = [dx * inv, dz * inv];
                            st.lunge_until = now + 0.5;
                            let _ = self
                                .authored_havok
                                .write_native_variable(actor, "VAR_Attack_Type", 1);
                            for ev in ["EVENT_Start_AttackCharge", "EVENT_Start_AttackMelee"] {
                                if self.authored_havok.has_event(actor, ev) {
                                    let _ = self.authored_havok.send_event(actor, ev);
                                    break;
                                }
                            }
                        } else if let Some(weapon) = ranged_weapon {
                            if self
                                .authored_havok
                                .has_event(actor, "EVENT_Start_AttackRanged")
                            {
                                let _ = self
                                    .authored_havok
                                    .send_event(actor, "EVENT_Start_AttackRanged");
                            }
                            self.projectiles.queue(actor, weapon, player_pos);
                        }
                    }
                } else {
                    let _ = self.collision.set_simulation_velocity(shape, [0., 0., 0.]);
                    let _ = self
                        .authored_havok
                        .write_native_variable(actor, "VAR_Forward_Speed", 0u32);
                    if aligned && now >= state_next_attack {
                        let st = self.boss_controllers.bosses.get_mut(&actor).unwrap();
                        st.next_attack = now + (1.75 - cur_phase as f32 * 0.25).max(1.1);
                        st.attack_cycle = st.attack_cycle.wrapping_add(1);
                        let combo_var = (st.attack_cycle % 3) as u32;
                        self.boss_controllers.boss_attacks += 1;
                        let _ = self.authored_havok.write_native_variable(
                            actor,
                            "VAR_Attack_Type",
                            combo_var,
                        );
                        if self
                            .authored_havok
                            .has_event(actor, "EVENT_Start_AttackMelee")
                        {
                            let _ = self
                                .authored_havok
                                .send_event(actor, "EVENT_Start_AttackMelee");
                        }
                    }
                }
                Ok(true)
            }
            BossKind::ShadowBlot | BossKind::ShadowBlotGround | BossKind::ShadowBlotHands => {
                // REL 0x0ef710..0x0fb000 & 0x133500..0x137200 (`[BEH_ShadowBlot_Default]`):
                let stage = (cur_phase + 1).clamp(1, 3);
                let near_range = self.boss_setting("BEH_ShadowBlot_Default_AttackRangeNear", 19.0);
                let mid_range = self.boss_setting("BEH_ShadowBlot_Default_AttackRangeMid", 20.0);
                let view_height = self.boss_setting("BEH_ShadowBlot_Default_ViewHeight", 8.0);
                let air_max_speed = self.boss_setting(
                    &format!("BEH_ShadowBlot_Default_InAirMaxSpeed{stage}"),
                    12.0,
                );
                let charge_speed = self.boss_setting(
                    &format!("BEH_ShadowBlot_Default_ChargeSpeed{stage}"),
                    20.0,
                );
                let emerge_time =
                    self.boss_setting(&format!("BEH_ShadowBlot_Default_EmergeTime{stage}"), 8.0);
                let emerge_inhale = self.boss_setting(
                    &format!("BEH_ShadowBlot_Default_EmergeInhaleStrength{stage}"),
                    4.0,
                );
                let throw_count = self.boss_setting(
                    &format!("BEH_ShadowBlot_Default_ThrowThinnerMax{stage}"),
                    (stage + 2) as f32,
                ) as u8;
                let dive_hit_threshold = self.boss_setting(
                    &format!("BEH_ShadowBlot_Default_BrainStartDiveBombHit{stage}"),
                    stage as f32,
                ) as u32;

                if kind == BossKind::ShadowBlotHands {
                    let _ = self.collision.set_simulation_velocity(shape, [0., 0., 0.]);
                    if distance <= 7.5 && now >= state_next_attack {
                        let st = self.boss_controllers.bosses.get_mut(&actor).unwrap();
                        st.next_attack = now + (2.5 - cur_phase as f32 * 0.35).max(1.5);
                        st.attack_cycle = st.attack_cycle.wrapping_add(1);
                        self.boss_controllers.boss_attacks += 1;
                        if self
                            .authored_havok
                            .has_event(actor, "EVENT_Start_AttackMelee")
                        {
                            let _ = self
                                .authored_havok
                                .send_event(actor, "EVENT_Start_AttackMelee");
                        }
                    }
                    return Ok(true);
                }

                let smooth_move = |world: &mut World, desired: [f32; 3], accel: f32| {
                    let prev = world.boss_controllers.bosses[&actor].smooth_vel;
                    let t = (accel * delta).clamp(0.0, 1.0);
                    let next = [
                        prev[0] + (desired[0] - prev[0]) * t,
                        prev[1] + (desired[1] - prev[1]) * t,
                        prev[2] + (desired[2] - prev[2]) * t,
                    ];
                    world
                        .boss_controllers
                        .bosses
                        .get_mut(&actor)
                        .unwrap()
                        .smooth_vel = next;
                    let _ = world.collision.set_simulation_velocity(shape, next);
                    let horiz = next[0].hypot(next[2]);
                    let _ = world.authored_havok.write_native_variable(
                        actor,
                        "VAR_Forward_Speed",
                        horiz.to_bits(),
                    );
                };

                let blot_state = self.boss_controllers.bosses[&actor].blot_state;
                let state_until = self.boss_controllers.bosses[&actor].state_until;
                let volley_rem = self.boss_controllers.bosses[&actor].volley_remaining;
                let volley_due = self.boss_controllers.bosses[&actor].volley_next_shot;

                if volley_rem > 0 && now >= volley_due {
                    let st = self.boss_controllers.bosses.get_mut(&actor).unwrap();
                    st.volley_remaining = volley_rem - 1;
                    st.volley_next_shot = now + 0.24;
                    if let Some(weapon) = ranged_weapon {
                        let spread = (volley_rem as f32 - 2.0) * 1.25;
                        let perp = [-dz / distance.max(0.01), dx / distance.max(0.01)];
                        let aim = [
                            player_pos[0] + perp[0] * spread,
                            player_pos[1] + 0.6,
                            player_pos[2] + perp[1] * spread,
                        ];
                        self.projectiles.queue(actor, weapon, aim);
                    }
                }

                match blot_state {
                    ShadowBlotState::Wait | ShadowBlotState::Idle => {
                        let grounded_blot = kind == BossKind::ShadowBlotGround;
                        let desired_vel = if grounded_blot {
                            if distance > 5.0 {
                                let dir =
                                    self.steer_ai_route(actor, shape, source, player_pos, false)?;
                                let spd = self.boss_setting(
                                    "BEH_ChaseTarget_ShadowBlotGround_SlowChaseSpeed",
                                    5.0,
                                );
                                [dir[0] * spd, 0.0, dir[1] * spd]
                            } else {
                                [0.0, 0.0, 0.0]
                            }
                        } else {
                            let ideal_dist = 14.5;
                            let radial_err = distance - ideal_dist;
                            let inv = 1.0 / distance.max(0.05);
                            let radial_speed = (radial_err * 1.35).clamp(-air_max_speed, air_max_speed);
                            let orbit_dir = {
                                let st = self.boss_controllers.bosses.get_mut(&actor).unwrap();
                                if st.orbit_dir == 0.0 {
                                    st.orbit_dir = 1.0;
                                }
                                st.orbit_dir
                            };
                            let tangent_speed = 5.2 * orbit_dir;
                            let tx = -dz * inv;
                            let tz = dx * inv;
                            let target_y = player_pos[1] + view_height * 0.65;
                            let vy = ((target_y - source[1]) * 2.2).clamp(-6.0, 6.0);
                            [
                                dx * inv * radial_speed + tx * tangent_speed,
                                vy,
                                dz * inv * radial_speed + tz * tangent_speed,
                            ]
                        };
                        smooth_move(self, desired_vel, 4.5);

                        // REL 0x0efb48: NumBlotlings1..3 & OnShadowBlotSpawnBlotlingStart (0x8050)
                        let num_blotlings = self.boss_setting(
                            &format!("BEH_ShadowBlot_Default_NumBlotlings{stage}"),
                            cur_phase as f32,
                        ) as usize;
                        if num_blotlings > 0 && now >= state_next_spawn {
                            let st = self.boss_controllers.bosses.get_mut(&actor).unwrap();
                            st.next_spawn = now + (20.0 - cur_phase as f32 * 3.0).max(12.0);
                            st.blot_state = ShadowBlotState::SpawnBlotling;
                            st.state_until = now + 1.35;
                            self.boss_controllers.blotling_spawns += num_blotlings as u64;
                            if self
                                .authored_havok
                                .has_event(actor, "EVENT_Start_SpawnBlotling")
                            {
                                let _ = self
                                    .authored_havok
                                    .send_event(actor, "EVENT_Start_SpawnBlotling");
                            }
                            self.emit_entity_output(
                                actor,
                                "OnShadowBlotSpawnBlotlingStart",
                                self.player_entity,
                            );
                            self.emit_entity_output(actor, "OnSpawnBlotling", self.player_entity);
                            return Ok(true);
                        }

                        if now >= state_next_attack {
                            let band = if distance <= near_range {
                                "Near"
                            } else if distance <= mid_range {
                                "Mid"
                            } else {
                                "Far"
                            };
                            let attack_delay = self.boss_setting(
                                &format!("BEH_ShadowBlot_Default_BrainAttackTime{band}{stage}"),
                                0.5,
                            )
                            .max(1.8);
                            let w_melee = self.boss_setting(
                                &format!(
                                    "BEH_ShadowBlot_Default_BrainAttackTypeMelee{band}{stage}"
                                ),
                                0.0,
                            );
                            let w_throw = self.boss_setting(
                                &format!(
                                    "BEH_ShadowBlot_Default_BrainAttackTypeThrow{band}{stage}"
                                ),
                                100.0,
                            );
                            let w_charge = self.boss_setting(
                                &format!(
                                    "BEH_ShadowBlot_Default_BrainAttackTypeCharge{band}{stage}"
                                ),
                                0.0,
                            );
                            let hits_since_emerge =
                                self.boss_controllers.bosses[&actor].hits_since_emerge;
                            let rand_unit = (self.game_random.draw() as f32) / 32767.0;

                            let st = self.boss_controllers.bosses.get_mut(&actor).unwrap();
                            st.attack_cycle = st.attack_cycle.wrapping_add(1);
                            let cycle = st.attack_cycle;
                            st.orbit_dir = -st.orbit_dir;
                            st.next_attack = now + attack_delay;
                            self.boss_controllers.boss_attacks += 1;

                            if !grounded_blot && cycle % 5 == 0 {
                                // ShadowBlotEmergeState (`REL 0x13473c`)
                                st.hits_since_emerge = 0;
                                st.blot_state = ShadowBlotState::EmergeEnter;
                                st.state_until = now + 1.1;
                                if self
                                    .authored_havok
                                    .has_event(actor, "EVENT_Start_EmergeEnter")
                                {
                                    let _ = self
                                        .authored_havok
                                        .send_event(actor, "EVENT_Start_EmergeEnter");
                                }
                            } else if !grounded_blot
                                && hits_since_emerge >= dive_hit_threshold.max(1)
                                && cycle % 3 == 0
                            {
                                // ShadowBlotDiveBombState (`REL 0x136b10`)
                                st.hits_since_emerge = 0;
                                st.blot_state = ShadowBlotState::DiveWindup;
                                st.state_until = now + 0.95;
                                st.swoop_target = Some(player_pos);
                                if self
                                    .authored_havok
                                    .has_event(actor, "EVENT_Start_AttackDiveBomb")
                                {
                                    let _ = self
                                        .authored_havok
                                        .send_event(actor, "EVENT_Start_AttackDiveBomb");
                                }
                            } else {
                                let total = (w_melee + w_throw + w_charge).max(1.0);
                                let roll = rand_unit * total;
                                if roll < w_melee || distance <= 7.0 {
                                    st.blot_state = ShadowBlotState::Melee;
                                    st.state_until = now + 1.3;
                                    let melee_ev = if cycle % 2 == 0 {
                                        "EVENT_Start_AttackMelee"
                                    } else {
                                        "EVENT_Start_AttackMeleeSlam"
                                    };
                                    for ev in [melee_ev, "EVENT_Start_AttackMelee"] {
                                        if self.authored_havok.has_event(actor, ev) {
                                            let _ = self.authored_havok.send_event(actor, ev);
                                            break;
                                        }
                                    }
                                } else if roll < w_melee + w_throw {
                                    st.blot_state = ShadowBlotState::Throw;
                                    st.state_until = now + 1.5;
                                    st.volley_remaining = throw_count.saturating_sub(1);
                                    st.volley_next_shot = now + 0.25;
                                    for ev in [
                                        "EVENT_Start_AttackThrow",
                                        "EVENT_Start_AttackRanged",
                                    ] {
                                        if self.authored_havok.has_event(actor, ev) {
                                            let _ = self.authored_havok.send_event(actor, ev);
                                            break;
                                        }
                                    }
                                    if let Some(weapon) = ranged_weapon {
                                        self.projectiles.queue(actor, weapon, player_pos);
                                    }
                                } else {
                                    st.blot_state = ShadowBlotState::ChargeWindup;
                                    st.state_until = now + 0.85;
                                    st.swoop_target = Some(player_pos);
                                    if self
                                        .authored_havok
                                        .has_event(actor, "EVENT_Start_AttackCharge")
                                    {
                                        let _ = self
                                            .authored_havok
                                            .send_event(actor, "EVENT_Start_AttackCharge");
                                    }
                                }
                            }
                        }
                    }
                    ShadowBlotState::Melee | ShadowBlotState::Throw => {
                        smooth_move(self, [0., 0., 0.], 8.0);
                        if now >= state_until {
                            self.boss_controllers.bosses.get_mut(&actor).unwrap().blot_state =
                                ShadowBlotState::Idle;
                        }
                    }
                    ShadowBlotState::ChargeWindup => {
                        let lift_y = player_pos[1] + view_height * 0.55;
                        smooth_move(
                            self,
                            [0., ((lift_y - source[1]) * 3.0).clamp(-5.0, 8.0), 0.],
                            6.0,
                        );
                        if now >= state_until {
                            let st = self.boss_controllers.bosses.get_mut(&actor).unwrap();
                            st.blot_state = ShadowBlotState::ChargeLoop;
                            st.state_until = now + 1.5;
                            st.swoop_target = Some(player_pos);
                            if self
                                .authored_havok
                                .has_event(actor, "EVENT_Start_AttackChargeLoop")
                            {
                                let _ = self
                                    .authored_havok
                                    .send_event(actor, "EVENT_Start_AttackChargeLoop");
                            }
                        }
                    }
                    ShadowBlotState::ChargeLoop => {
                        let target = self.boss_controllers.bosses[&actor]
                            .swoop_target
                            .unwrap_or(player_pos);
                        let sdx = target[0] - source[0];
                        let sdy = (target[1] + 1.6) - source[1];
                        let sdz = target[2] - source[2];
                        let sdist = (sdx * sdx + sdy * sdy + sdz * sdz).sqrt();
                        let hit_tol =
                            self.boss_setting("BEH_ChargeAttack_ShadowBlot_TargetHitTolerance", 4.0);
                        if sdist < hit_tol.min(2.6) || now >= state_until {
                            let st = self.boss_controllers.bosses.get_mut(&actor).unwrap();
                            st.blot_state = ShadowBlotState::ChargeRecover;
                            st.state_until = now + 0.85;
                            st.swoop_target = None;
                            if self
                                .authored_havok
                                .has_event(actor, "EVENT_Finish_AttackCharge")
                            {
                                let _ = self
                                    .authored_havok
                                    .send_event(actor, "EVENT_Finish_AttackCharge");
                            }
                        } else {
                            smooth_move(
                                self,
                                [
                                    sdx / sdist * charge_speed,
                                    sdy / sdist * charge_speed,
                                    sdz / sdist * charge_speed,
                                ],
                                9.0,
                            );
                        }
                    }
                    ShadowBlotState::ChargeRecover => {
                        let hover_y = player_pos[1] + view_height;
                        smooth_move(
                            self,
                            [0., ((hover_y - source[1]) * 2.5).clamp(-4.0, 7.0), 0.],
                            5.0,
                        );
                        if now >= state_until {
                            self.boss_controllers.bosses.get_mut(&actor).unwrap().blot_state =
                                ShadowBlotState::Idle;
                        }
                    }
                    ShadowBlotState::DiveWindup => {
                        let overhead = [
                            player_pos[0],
                            player_pos[1] + view_height + 4.5,
                            player_pos[2],
                        ];
                        let ddx = overhead[0] - source[0];
                        let ddy = overhead[1] - source[1];
                        let ddz = overhead[2] - source[2];
                        smooth_move(
                            self,
                            [
                                (ddx * 1.6).clamp(-10.0, 10.0),
                                (ddy * 2.2).clamp(-4.0, 9.0),
                                (ddz * 1.6).clamp(-10.0, 10.0),
                            ],
                            6.0,
                        );
                        if now >= state_until {
                            let st = self.boss_controllers.bosses.get_mut(&actor).unwrap();
                            st.blot_state = ShadowBlotState::DiveLaunch;
                            st.state_until = now + 1.05;
                            st.swoop_target = Some(player_pos);
                            if self
                                .authored_havok
                                .has_event(actor, "EVENT_Start_AttackDiveBombLaunch")
                            {
                                let _ = self
                                    .authored_havok
                                    .send_event(actor, "EVENT_Start_AttackDiveBombLaunch");
                            }
                        }
                    }
                    ShadowBlotState::DiveLaunch => {
                        let target = self.boss_controllers.bosses[&actor]
                            .swoop_target
                            .unwrap_or(player_pos);
                        let ddx = target[0] - source[0];
                        let ddy = (target[1] + 0.6) - source[1];
                        let ddz = target[2] - source[2];
                        let dist3 = (ddx * ddx + ddy * ddy + ddz * ddz).sqrt();
                        if dist3 < 1.8 || source[1] <= target[1] + 1.2 || now >= state_until {
                            let st = self.boss_controllers.bosses.get_mut(&actor).unwrap();
                            st.blot_state = ShadowBlotState::DiveSplat;
                            st.state_until = now + 1.1;
                            if self
                                .authored_havok
                                .has_event(actor, "EVENT_Start_AttackDiveBombSplat")
                            {
                                let _ = self
                                    .authored_havok
                                    .send_event(actor, "EVENT_Start_AttackDiveBombSplat");
                            }
                        } else {
                            let dive_spd = charge_speed * 1.15;
                            smooth_move(
                                self,
                                [
                                    ddx / dist3 * dive_spd,
                                    ddy / dist3 * dive_spd,
                                    ddz / dist3 * dive_spd,
                                ],
                                12.0,
                            );
                        }
                    }
                    ShadowBlotState::DiveSplat => {
                        smooth_move(self, [0., 0., 0.], 12.0);
                        if now >= state_until {
                            let st = self.boss_controllers.bosses.get_mut(&actor).unwrap();
                            st.blot_state = ShadowBlotState::DiveRecover;
                            st.state_until = now + 0.9;
                            if self
                                .authored_havok
                                .has_event(actor, "EVENT_Finish_AttackDiveBombSplat")
                            {
                                let _ = self
                                    .authored_havok
                                    .send_event(actor, "EVENT_Finish_AttackDiveBombSplat");
                            }
                        }
                    }
                    ShadowBlotState::DiveRecover => {
                        let hover_y = player_pos[1] + view_height;
                        smooth_move(
                            self,
                            [0., ((hover_y - source[1]) * 2.8).clamp(-3.0, 8.0), 0.],
                            6.0,
                        );
                        if now >= state_until {
                            self.boss_controllers.bosses.get_mut(&actor).unwrap().blot_state =
                                ShadowBlotState::Idle;
                        }
                    }
                    ShadowBlotState::EmergeEnter => {
                        let ground_y = player_pos[1] + 0.4;
                        smooth_move(
                            self,
                            [0., ((ground_y - source[1]) * 2.5).clamp(-7.0, 3.0), 0.],
                            6.0,
                        );
                        if now >= state_until {
                            let st = self.boss_controllers.bosses.get_mut(&actor).unwrap();
                            st.blot_state = ShadowBlotState::EmergeVulnerable;
                            st.state_until = now + emerge_time;
                            if self
                                .authored_havok
                                .has_event(actor, "EVENT_Start_EmergeVulnerable")
                            {
                                let _ = self
                                    .authored_havok
                                    .send_event(actor, "EVENT_Start_EmergeVulnerable");
                            }
                        }
                    }
                    ShadowBlotState::EmergeVulnerable => {
                        smooth_move(self, [0., 0., 0.], 10.0);
                        // REL 0x13473c: EmergeInhaleStrength1..3 = 4.0 pulls Mickey toward ShadowBlotMouth
                        if self.script_player_available && distance > 2.5 && distance <= 22.0 {
                            let pull_dir = [-dx / distance, -dz / distance];
                            let vel = &mut self.script_player.velocity;
                            let along = vel[0] * pull_dir[0] + vel[2] * pull_dir[1];
                            let add = (emerge_inhale - along).max(0.0);
                            vel[0] += pull_dir[0] * add * (delta * 5.0).min(1.0);
                            vel[2] += pull_dir[1] * add * (delta * 5.0).min(1.0);
                        }
                        if now >= state_until {
                            let st = self.boss_controllers.bosses.get_mut(&actor).unwrap();
                            st.blot_state = ShadowBlotState::EmergeExit;
                            st.state_until = now + 1.0;
                            if self
                                .authored_havok
                                .has_event(actor, "EVENT_Start_EmergeExit")
                            {
                                let _ = self
                                    .authored_havok
                                    .send_event(actor, "EVENT_Start_EmergeExit");
                            }
                        }
                    }
                    ShadowBlotState::EmergeExit | ShadowBlotState::SpawnBlotling => {
                        let hover_y = player_pos[1] + view_height;
                        smooth_move(
                            self,
                            [0., ((hover_y - source[1]) * 2.2).clamp(-3.0, 7.0), 0.],
                            5.0,
                        );
                        if now >= state_until {
                            self.boss_controllers.bosses.get_mut(&actor).unwrap().blot_state =
                                ShadowBlotState::Idle;
                        }
                    }
                }
                Ok(true)
            }
            BossKind::ClockTower => {
                let cadence = (3.4 - cur_phase as f32 * 0.45).max(2.0);
                if distance <= 32.0 && now >= state_next_attack {
                    let st = self.boss_controllers.bosses.get_mut(&actor).unwrap();
                    st.next_attack = now + cadence;
                    st.attack_cycle = st.attack_cycle.wrapping_add(1);
                    self.boss_controllers.boss_attacks += 1;
                    if melee_weapon.is_some()
                        && self
                            .authored_havok
                            .has_event(actor, "EVENT_Start_AttackMelee")
                    {
                        let _ = self
                            .authored_havok
                            .send_event(actor, "EVENT_Start_AttackMelee");
                    } else if let Some(weapon) = ranged_weapon {
                        let _ = self
                            .authored_havok
                            .send_event(actor, "EVENT_Start_AttackRanged");
                        self.projectiles.queue(actor, weapon, player_pos);
                    }
                }
                let _ = dy;
                Ok(true)
            }
        }
    }

    fn boss_setting(&self, key: &str, default: f32) -> f32 {
        self.runtime_settings
            .get(key)
            .and_then(|v| super::config_value::decimal_float(v).ok())
            .filter(|v| v.is_finite())
            .unwrap_or(default)
    }
}
