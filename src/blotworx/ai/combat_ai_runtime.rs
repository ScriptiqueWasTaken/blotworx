//! Native combat AI, perception (`SENS_*`), Kynapse route/local steering, weapon/charge/explode
//! tasks, `BEH_BunnyChildren*` (`REL 0x052c9c..0x054ca0`), and `BEH_PlayingCardSuitSetup`
//! (`REL 0x05b880..0x05c88c`) disassembled from `MickeyF213923.213924.rel`.

use super::assets::World;
use anyhow::{Context, Result};
use std::collections::{BTreeMap, BTreeSet};

#[derive(serde::Serialize)]
pub struct Decision {
    pause_reason: Option<&'static str>,
    dead: bool,
    hostile: bool,
    in_range: bool,
    movement_requested: bool,
    scripted_patrol: bool,
    target: usize,
    distance: f32,
    source: [f32; 3],
    destination: [f32; 3],
    direction: [f32; 2],
    navigation_floor: Option<(usize, super::ai_runtime_mesh::Floor)>,
    navigation_position: Option<[f32; 3]>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct CombatFacts {
    pub target: Option<usize>,
    pub destination: Option<[f32; 3]>,
    pub weapon: Option<(usize, f32)>,
    pub attack_slot_distance: Option<f32>,
    pub home: Option<[f32; 3]>,
    pub alarm: Option<[f32; 3]>,
    pub reachable: bool,
    pub transition: Option<CombatTransition>,
    pub disabled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum CombatTransition {
    Enter,
    Leave,
    BlockedPath,
}

#[derive(Clone, Copy, PartialEq)]
enum BunnyState {
    Pursuit,
    Clinging,
    CarryingToHazard([f32; 3], f32),
}

struct PlayingCardSetup {
    suit: usize,
    pips: Vec<usize>,
    detached: bool,
}

#[derive(Default)]
pub struct State {
    pub(super) patrol: BTreeMap<usize, usize>,
    attack_at: BTreeMap<usize, f32>,
    moving: BTreeMap<usize, bool>,
    pub(super) stunned_until: BTreeMap<usize, f32>,
    steering: BTreeMap<usize, Steering>,
    attacking: BTreeMap<usize, Attack>,
    detonations: BTreeMap<usize, bool>,
    perception_profiles: BTreeMap<String, Perception>,
    last_seen: BTreeMap<usize, ([f32; 3], f32)>,
    sight_checks: BTreeMap<usize, (bool, f32)>,
    pub(super) home: BTreeMap<usize, ([f32; 3], f32)>,
    pub(super) facts: BTreeMap<usize, CombatFacts>,
    pub(super) player_footstep: Option<([f32; 3], f32)>,
    pub(super) last_alarm: Option<([f32; 3], f32)>,
    alarm_reports: Vec<usize>,
    alarm_sent_at: BTreeMap<usize, f32>,
    alarm_facts: BTreeMap<usize, ([f32; 3], f32)>,
    bunny_states: BTreeMap<usize, BunnyState>,
    bunny_cooldown_until: BTreeMap<usize, f32>,
    bunny_fat_until: BTreeMap<usize, f32>,
    bunny_attached: BTreeSet<usize>,
    playing_cards: BTreeMap<usize, PlayingCardSetup>,
    detached_pip_expire: BTreeMap<usize, f32>,
    pub diagnostics: Vec<String>,
    pub attacks: u64,
    pub charge_windups: u64,
    pub charge_rolls: u64,
    pub charge_contacts: u64,
    pub charge_recoveries: u64,
    pub movement_updates: u64,
    pub decisions: BTreeMap<usize, Decision>,
}

impl State {
    pub(super) fn set_patrol_destination(&mut self, owner: usize, target: Option<usize>) {
        if let Some(target) = target {
            self.patrol.insert(owner, target);
        } else {
            self.patrol.remove(&owner);
        }
    }

    pub(super) fn retire(&mut self, entity: usize) {
        self.alarm_sent_at.remove(&entity);
        self.alarm_facts.remove(&entity);
        self.alarm_reports.retain(|&enemy| enemy != entity);
        self.patrol.remove(&entity);
        self.attack_at.remove(&entity);
        self.moving.remove(&entity);
        self.stunned_until.remove(&entity);
        self.steering.remove(&entity);
        self.attacking.remove(&entity);
        self.detonations.remove(&entity);
        self.last_seen.remove(&entity);
        self.sight_checks.remove(&entity);
        self.home.remove(&entity);
        self.facts.remove(&entity);
        self.bunny_states.remove(&entity);
        self.bunny_cooldown_until.remove(&entity);
        self.bunny_fat_until.remove(&entity);
        self.bunny_attached.remove(&entity);
        self.playing_cards.remove(&entity);
        self.detached_pip_expire.remove(&entity);
        self.decisions.remove(&entity);
    }

    pub fn attached_bunny_speed_multiplier(&self, per_bunny: f32) -> f32 {
        if self.bunny_attached.is_empty() {
            1.0
        } else {
            per_bunny.powi(self.bunny_attached.len() as i32)
        }
    }
}

#[derive(Clone, Copy)]
struct Perception {
    cones: [(f32, f32); 3],
    memory: f32,
    hearing_range: f32,
    hearing_memory: f32,
}

impl Perception {
    fn from_settings(settings: &BTreeMap<String, String>, sensor: &str, kind: &str) -> Self {
        let read = |sensor: &str, property: &str, fallback| {
            let mut scope = kind;
            loop {
                let key = format!("SENS_{sensor}_{scope}_{property}");
                if let Some(value) = settings.get(&key) {
                    if let Ok(value) = super::config_value::decimal_float(value) {
                        if value.is_finite() {
                            return value;
                        }
                    }
                }
                let Some((parent, _)) = scope.rsplit_once(':') else {
                    break;
                };
                scope = parent;
            }
            settings
                .get(&format!("SENS_{sensor}_Default_{property}"))
                .and_then(|value| super::config_value::decimal_float(value).ok())
                .filter(|value| value.is_finite())
                .unwrap_or(fallback)
        };
        let cone = |distance, angle, range, degrees| {
            let angle = read(sensor, angle, degrees).clamp(0., 360.);
            (
                read(sensor, distance, range),
                (angle.to_radians() * 0.5).cos(),
            )
        };
        Self {
            cones: [
                cone("ViewConeDistance", "ViewConeAngle", 15., 155.),
                cone("ViewConeDistance1", "ViewConeAngle1", 0., 0.),
                cone("ViewConeDistance2", "ViewConeAngle2", 0., 0.),
            ],
            memory: read(sensor, "FactExistsDuration", 4.).max(0.),
            hearing_range: read("HearEnemyFootsteps", "HearFootstepDistance", 5.).max(0.),
            hearing_memory: read("HearEnemyFootsteps", "FactExistsDuration", 4.).max(0.),
        }
    }
}

#[derive(Clone, Copy)]
struct Steering {
    until: f32,
    source: [f32; 3],
    destination: [f32; 3],
    direction: [f32; 2],
}

#[derive(Clone, Copy)]
struct Attack {
    windup_end: Option<f32>,
    windup_idle: f32,
    weapon: usize,
    ranged_target: Option<usize>,
    ranged_aim: Option<[f32; 3]>,
    charge: Option<Charge>,
    phase: AttackPhase,
    contact_open: bool,
    hit: bool,
    uses_slot: bool,
    walk_attack: bool,
    abort_at: f32,
}

#[derive(Clone, Copy)]
struct Charge {
    distance: f32,
    move_speed: f32,
    top_speed: f32,
    ramp_time: f32,
    blocked_time: f32,
    started: f32,
    origin: [f32; 3],
    direction: [f32; 2],
    progress: f32,
    stopped: f32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WeaponKind {
    Melee = 0,
    Ranged = 1,
    Charge = 2,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AttackPhase {
    Windup,
    AwaitStrike,
    Striking,
    Recovery,
}

const PLAYING_CARD_PIP_SOCKETS: [&str; 5] = [
    "skeleton:leftuppersymbol",
    "skeleton:rightuppersymbol",
    "skeleton:leftlowersymbol",
    "skeleton:rightlowersymbol",
    "skeleton:centersymbol",
];

impl World {
    pub(super) fn uses_authored_combat(&self, owner: usize) -> bool {
        self.ai_brains.get(&owner).is_some_and(|brain| {
            brain.ai_type.split(':').next() == Some("SpatterMelee")
                && brain.behaviors.iter().any(|name| name == "MeleeAttack")
                && brain.behaviors.iter().any(|name| name == "ChaseTarget")
        })
    }

    pub(super) fn uses_combat_ai(&self, actor: usize, kind: &str) -> bool {
        let low = kind.to_ascii_lowercase();
        super::boss_controllers::BossKind::of(kind).is_some()
            || low.contains("spatter")
            || low.contains("fodder")
            || low.contains("kamikaze")
            || low.contains("beetleworx")
            || low.contains("theblob")
            || low.contains("slobber")
            || low.contains("sweeper")
            || low.contains("seer")
            || low.contains("spladoosh")
            || low.contains("playingcard")
            || low.contains("bunnychildren")
            || self.ai_brains.get(&actor).is_some_and(|b| {
                b.behaviors.iter().any(|beh| {
                    beh.starts_with("BunnyChildren") || beh == "PlayingCardSuitSetup"
                })
            })
            || (self
                .music_team(actor)
                .is_some_and(|(team, _)| team == 2 || team == 3)
                && self.entities[actor]
                    .components
                    .iter()
                    .any(|c| c.class_name == "ArsenalComponent"))
    }

    fn scoped_beh_value<T>(
        &self,
        behavior: &str,
        scope_type: &str,
        prop: &str,
        parse: impl Fn(&str) -> Option<T>,
    ) -> Option<T> {
        let mut scope = scope_type;
        loop {
            let key = format!("BEH_{behavior}_{scope}_{prop}");
            if let Some(value) = self.runtime_settings.get(&key).and_then(|v| parse(v)) {
                return Some(value);
            }
            let Some((parent, _)) = scope.rsplit_once(':') else {
                break;
            };
            scope = parent;
        }
        self.runtime_settings
            .get(&format!("BEH_{behavior}_Default_{prop}"))
            .and_then(|v| parse(v))
    }

    fn scoped_beh_float(&self, behavior: &str, scope_type: &str, prop: &str, fallback: f32) -> f32 {
        self.scoped_beh_value(behavior, scope_type, prop, |v| {
            super::config_value::decimal_float(v).ok().filter(|value| value.is_finite())
        }).unwrap_or(fallback)
    }

    pub(super) fn authored_combat_setting(&self, owner: usize, behavior: &str, prop: &str) -> Result<f32> {
        let value = self.scoped_beh_float(behavior, &self.ai_brains[&owner].ai_type, prop, f32::NAN);
        anyhow::ensure!(value.is_finite(), "Missing authored {behavior}.{prop}");
        Ok(value)
    }

    pub(super) fn authored_combat_flag(&self, owner: usize, behavior: &str, prop: &str) -> Result<bool> {
        self.scoped_beh_value(behavior, &self.ai_brains[&owner].ai_type, prop, |value| {
            super::config_value::boolean(Some(value)).ok()
        }).with_context(|| format!("Missing authored {behavior}.{prop}"))
    }

    pub(super) fn advance_enemy_alarm_sensor(&mut self) -> Result<()> {
        let reports = std::mem::take(&mut self.combat_ai.alarm_reports);
        let now = self.animation_time;
        self.combat_ai.alarm_facts.retain(|_, (_, expiry)| *expiry >= now);
        if reports.is_empty() {
            return Ok(());
        }
        let setting = |name| -> Result<f32> {
            let value = self.runtime_settings.get(name).with_context(|| format!("Missing authored {name}"))?;
            super::config_value::decimal_float(value).map_err(|error| anyhow::anyhow!("{name}: {error}"))
        };
        let radius = setting("SENS_EnemyAlarm_Default_HearAlarmDistance")?;
        let duration = setting("SENS_EnemyAlarm_Default_FactExistsDuration")?;
        for (&owner, brain) in &self.ai_brains {
            if !self.uses_authored_combat(owner) || !self.entity_scene_active(owner)
                || self.hidden_entities.contains(&owner)
                || !brain.sensors.iter().any(|sensor| sensor == "EnemyAlarm")
            {
                continue;
            }
            let owner_team = self.music_team(owner).map_or(0, |(team, _)| team);
            let source: [f32; 3] = self.entities[owner].transform[12..15].try_into()?;
            for &enemy in &reports {
                if self.removed_entities.contains(&enemy) || !self.entity_scene_active(enemy)
                    || self.runtime_health.get(&enemy).is_some_and(|health| health.health <= 0)
                {
                    continue;
                }
                let team = self.music_team(enemy).map_or(0, |(team, _)| team);
                // REL 0x1d2460 checks the reported enemy's relation to the listener.
                let hostile = team == 5 || owner_team == 5
                    || team != 4 && owner_team != 4 && ((team == 2) != (owner_team == 2));
                let position = self.entities[enemy].transform[12..15].try_into()?;
                if hostile && super::physics::length(super::physics::sub(position, source)) <= radius {
                    self.combat_ai.alarm_facts.insert(owner, (position, now + duration));
                }
            }
        }
        Ok(())
    }

    pub(super) fn sample_authored_combat(&mut self, owner: usize) -> Result<()> {
        let body = self.character_physics[&owner].as_ref().map_err(|error| anyhow::anyhow!("{error}"))?;
        let (shape, body_owner) = (body.shape, body.owner);
        let source = self.collision.simulation_pose(shape)?.position;
        let status = self.paint_counters.get(&owner).map_or(0, |counter| counter.status());
        if status == 2 {
            self.publish_combat_puddle(owner);
        }
        let brain = &self.ai_brains[&owner];
        let disabled = !self.collision.owner_in_world(body_owner)?
            || self.basic_motion_suspended(owner) == Some(true)
            || self.ai_component_disabled(owner, "BasicAIControllerComponent")
            || self.story_runtime.conversation.contains(&owner)
            || brain.motion_suspended
            || brain.paused.values().any(|state| state.active)
            || status == 2
            || self.runtime_health.get(&owner).is_some_and(|health| health.health <= 0)
            || self.combat_ai.stunned_until.get(&owner).is_some_and(|end| *end > self.animation_time);
        let mut facts = CombatFacts { disabled, ..Default::default() };
        if !disabled {
            let has_sensor = brain.sensors.iter().any(|sensor| sensor == "SeeEnemy");
            let scope = brain.ai_type.clone();
            let tether = brain.tether_radius;
            let attack_distance = brain.attack_slot_attack_distance;
            let wait_distance = brain.attack_slot_wait_distance;
            let most_valued_target = brain.most_valued_target;
            let can_reach_most_valued_target = brain.can_reach_most_valued_target;
            let returning = brain.selector.current.is_some_and(|slot| brain.behaviors[slot] == "RunHome");
            let home = self.combat_ai.home.entry(owner).or_insert((source, tether)).0;
            let player = self.player_entity;
            let candidate = if status == 1 {
                self.nearest_hostile_for_ally(owner, source)
            } else if self.music_team(owner).is_none_or(|(team, _)| team == 2)
                && !self.runtime_health.get(&player).is_some_and(|health| health.health <= 0)
            {
                Some((player, self.entities[player].transform[12..15].try_into()?))
            } else {
                None
            };
            if let Some((target, destination)) = candidate.filter(|(_, position)| {
                tether == 0. || super::physics::length(super::physics::sub(*position, home)) <= tether
            }) {
                let profile = *self.combat_ai.perception_profiles.entry(scope.clone())
                    .or_insert_with(|| Perception::from_settings(&self.runtime_settings, "SeeEnemy", &scope));
                let [dx, dy, dz] = super::physics::sub(destination, source);
                let distance = dx.hypot(dz);
                let rotation = self.entities[owner].runtime_rotation;
                let facing = (rotation[2] * dx + rotation[8] * dz) / distance.max(f32::EPSILON);
                let visible = has_sensor
                    && profile.cones.iter().any(|&(range, cosine)| distance <= range && facing >= cosine)
                    && self.ai_line_of_sight_clear(shape, source, destination, target)?;
                if visible {
                    self.combat_ai.last_seen.insert(owner, (destination, self.animation_time + profile.memory));
                }
                let remembered = self.combat_ai.last_seen.get(&owner)
                    .filter(|(_, until)| *until >= self.animation_time)
                    .map(|(position, _)| *position);
                if let Some(position) = remembered {
                    facts.target = Some(target);
                    facts.destination = Some(position);
                    // REL 0x1a5730 and 0x18ca10 only consult the blackboard
                    // result when it belongs to the current combat target.
                    facts.reachable = most_valued_target != Some(target)
                        || can_reach_most_valued_target;
                }
                let refire_wait = self.combat_ai.attack_at.get(&owner)
                    .is_some_and(|end| self.animation_time < *end);
                if visible && !refire_wait && self.prepare_child_slots(owner)? {
                    let cap = self.runtime_settings.get("AttackConfig_MaxConcurrentMeleeAttackers")
                        .and_then(|value| value.trim().parse::<usize>().ok())
                        .context("Missing authored melee attack slot capacity")?;
                    let uses_slot = self.uses_attack_slot(owner);
                    let has_slot = !uses_slot || self.combat_ai.attacking.iter()
                        .filter(|(id, attack)| **id != owner && attack.uses_slot && attack.ranged_target.is_none())
                        .count() < cap;
                    if uses_slot {
                        facts.attack_slot_distance = Some(if has_slot { attack_distance } else { wait_distance });
                    }
                    if has_slot {
                        facts.weapon = self.select_combat_weapon(owner, distance.hypot(dy), f32::INFINITY, WeaponKind::Melee);
                    }
                }
            }
            if tether > 0. {
                let limit = if returning {
                    self.authored_combat_setting(owner, "RunHome", "RunHomeDestinationTolerance")?
                } else {
                    tether
                };
                if super::physics::length(super::physics::sub(source, home)) > limit {
                    facts.home = Some(home);
                }
            }
            // REL 0x1a56e0: combat entry and loss of the current target are separate modes.
            if let Some(state) = self.authored_havok.read_native_variable(owner, "VAR_CombatState") {
                let transition_in = self.scoped_beh_value("CombatCooldown", &scope, "TransitionIn", |v| {
                    v.trim().parse::<bool>().ok()
                }).unwrap_or(false);
                facts.transition = match (facts.target, state) {
                    (Some(_), state) if state != 1 && transition_in && facts.reachable => Some(CombatTransition::Enter),
                    (None, state) if state != 0 => Some(CombatTransition::Leave),
                    (Some(target), 1) if !facts.reachable
                        && self.authored_combat_setting(owner, "CombatCooldown", "CombatCooldown")? > 0.
                        && (target == self.player_entity
                            || self.authored_combat_flag(owner, "CombatCooldown", "AngryAtOtherAIs")?) =>
                        Some(CombatTransition::BlockedPath),
                    _ => None,
                };
            }
            facts.alarm = self.combat_ai.alarm_facts.get(&owner).map(|(position, _)| *position);
        }
        let previous = self.combat_ai.facts.insert(owner, facts).unwrap_or_default();
        if (previous.target, previous.weapon, previous.disabled, previous.home, previous.attack_slot_distance, previous.transition, previous.alarm, previous.reachable)
            != (facts.target, facts.weapon, facts.disabled, facts.home, facts.attack_slot_distance, facts.transition, facts.alarm, facts.reachable)
        {
            self.ai_brains.get_mut(&owner).unwrap().reevaluation_requested = true;
        }
        Ok(())
    }

    pub(super) fn authored_melee_active(&self, owner: usize) -> bool {
        self.combat_ai.attacking.contains_key(&owner)
    }

    pub(super) fn weapon_trace(&self, owner: usize) -> Option<(usize, &'static str, bool, bool)> {
        self.combat_ai.attacking.get(&owner).map(|attack| {
            let phase = match attack.phase {
                AttackPhase::Windup => "windup",
                AttackPhase::AwaitStrike => "await strike",
                AttackPhase::Striking => "strike",
                AttackPhase::Recovery => "recovery",
            };
            (attack.weapon, phase, attack.contact_open, attack.hit)
        })
    }

    pub(super) fn publish_authored_combat_target(&mut self, owner: usize, target: Option<usize>) {
        let previous = std::mem::replace(&mut self.ai_brains.get_mut(&owner).unwrap().combat_target, target);
        if previous == target {
            return;
        }
        if let Some(previous) = previous {
            self.emit_entity_output(owner, "OnExitCombat", previous);
        }
        if let Some(target) = target {
            if target == self.player_entity {
                self.emit_entity_output(owner, "OnPlayerSighted", target);
            }
            self.emit_entity_output(owner, "OnEnterCombat", target);
        }
    }

    pub(super) fn begin_authored_melee(&mut self, owner: usize, weapon: usize, windup_idle: f32) -> Result<()> {
        let component = self.entities[weapon].components.iter()
            .find(|component| component.class_name == "WeaponComponent")
            .context("Selected melee weapon has no weapon component")?;
        let property = |name| component.properties.iter().find(|p| p.name == name).map(|p| &p.value);
        let variant = property("WeaponAnimationVariable").and_then(|p| p.as_i64())
            .context("Melee weapon has no animation variant")?;
        let minimum = property("WeaponMinRefireTime").and_then(|p| p.as_f64())
            .context("Melee weapon has no minimum refire time")? as f32;
        let maximum = property("WeaponMaxRefireTime").and_then(|p| p.as_f64())
            .context("Melee weapon has no maximum refire time")? as f32;
        let refire = if maximum > minimum {
            minimum + (maximum - minimum) * (self.game_random.draw() as f32 / 32767.)
        } else {
            minimum
        };
        let attack_speed = self.ai_brains[&owner].attack_speed;
        let attack_speed = if attack_speed > 0. { attack_speed } else { 1. };
        self.authored_havok.write_native_variable(owner, "VAR_Attack_Type", variant as u32)?;
        self.authored_havok.write_native_variable(owner, "VAR_Attack_Speed", attack_speed.to_bits())?;
        self.authored_havok.send_event(owner, "EVENT_Start_AttackMelee")?;
        self.combat_ai.attack_at.insert(owner, self.animation_time + refire);
        self.combat_ai.attacking.insert(owner, Attack {
            windup_end: None, windup_idle, weapon, ranged_target: None, ranged_aim: None,
            charge: None, phase: AttackPhase::Windup, contact_open: false, hit: false,
            uses_slot: self.uses_attack_slot(owner), walk_attack: false, abort_at: f32::INFINITY,
        });
        Ok(())
    }

    pub(super) fn stop_authored_melee(&mut self, owner: usize) -> Result<()> {
        if self.combat_ai.attacking.remove(&owner).is_some() {
            self.authored_havok.send_event(owner, "EVENT_ForceNormalIdle")?;
        }
        Ok(())
    }

    fn publish_combat_puddle(&mut self, owner: usize) {
        if !self.authored_havok.contains(owner)
            || self.runtime_health.get(&owner).is_some_and(|health| health.health <= 0)
            || !self.npc_behaviors.puddled.insert(owner)
        {
            return;
        }
        for event in ["EVENT_Start_Puddle", "EVENT_Start_Thinned", "EVENT_Start_Death"] {
            if self.authored_havok.has_event(owner, event) {
                let _ = self.authored_havok.send_event(owner, event);
                break;
            }
        }
        self.emit_entity_output(owner, "OnThinned", self.player_entity);
    }

    /// `REL 0x053fdc`: Detaches all clinging Bunny Children when Mickey performs a Spin Attack.
    pub(super) fn detach_bunny_children_on_player_spin(&mut self) {
        if self.combat_ai.bunny_attached.is_empty() {
            return;
        }
        let cooldown = self.scoped_beh_float(
            "BunnyChildrenHinderMovement",
            "Default",
            "TimeBetweenUses",
            1.0,
        );
        let until = self.animation_time + cooldown.max(0.5);
        let attached: Vec<usize> = self.combat_ai.bunny_attached.iter().copied().collect();
        self.combat_ai.bunny_attached.clear();
        let p = self.entities[self.player_entity].transform;
        for (i, bunny) in attached.into_iter().enumerate() {
            self.combat_ai
                .bunny_states
                .insert(bunny, BunnyState::Pursuit);
            self.combat_ai.bunny_cooldown_until.insert(bunny, until);
            let angle = (i as f32) * 1.256637;
            let (s, c) = angle.sin_cos();
            if let Some(Ok(body)) = self.character_physics.get(&bunny) {
                let _ = self
                    .collision
                    .set_simulation_velocity(body.shape, [s * 5.0, 3.2, c * 5.0]);
            }
            if self.authored_havok.contains(bunny) {
                for ev in [
                    "EVENT_Stop_Cling",
                    "EVENT_Start_Knockback_FallDown",
                    "EVENT_ForceNormalIdle",
                ] {
                    if self.authored_havok.has_event(bunny, ev) {
                        let _ = self.authored_havok.send_event(bunny, ev);
                        break;
                    }
                }
            }
            let _ = p;
        }
    }

    /// `REL 0x053ae4..0x054ca0`: `BEH_BunnyChildrenHinderMovement` + `Fat` (`0x052c9c`) + `FleeMickey` (`0x0532a4`).
    fn advance_bunny_child(
        &mut self,
        entity: usize,
        shape: usize,
        source: [f32; 3],
        player_pos: [f32; 3],
        paused: bool,
        dead: bool,
        delta: f32,
    ) -> Result<bool> {
        let is_bunny = self.ai_brains.get(&entity).is_some_and(|b| {
            b.ai_type.to_ascii_lowercase().contains("bunnychildren")
                || b.behaviors
                    .iter()
                    .any(|beh| beh.starts_with("BunnyChildren"))
        });
        if !is_bunny {
            return Ok(false);
        }
        let now = self.animation_time;

        // Expire `BEH_BunnyChildrenFat` (`REL 0x052c9c..0x053218`, Havok var `VAR_IsFat` = 0x17)
        let is_fat = if let Some(&fat_until) = self.combat_ai.bunny_fat_until.get(&entity) {
            if now >= fat_until {
                self.combat_ai.bunny_fat_until.remove(&entity);
                if self.authored_havok.contains(entity) {
                    let _ = self
                        .authored_havok
                        .write_native_variable(entity, "VAR_IsFat", 0);
                }
                false
            } else {
                true
            }
        } else {
            false
        };

        if paused || dead || self.cutscene_input.restricted || !self.script_player_available {
            if self.combat_ai.bunny_attached.remove(&entity) {
                self.combat_ai
                    .bunny_states
                    .insert(entity, BunnyState::Pursuit);
            }
            return Ok(false);
        }

        let ai_type = self.ai_brains[&entity].ai_type.clone();
        let has_hinder = self.ai_brains[&entity]
            .behaviors
            .iter()
            .any(|b| b == "BunnyChildrenHinderMovement");
        let flee_only = is_fat
            || (!has_hinder
                && self.ai_brains[&entity]
                    .behaviors
                    .iter()
                    .any(|b| b == "BunnyChildrenFleeMickey"));

        let dx = player_pos[0] - source[0];
        let dz = player_pos[2] - source[2];
        let dist = dx.hypot(dz);

        if flee_only {
            // REL 0x0532a4..0x0538ec (`BEH_BunnyChildrenFleeMickey`): FleeSpeed=5.0, FleeDistance=30.0
            if self.combat_ai.bunny_attached.remove(&entity) {
                self.combat_ai
                    .bunny_states
                    .insert(entity, BunnyState::Pursuit);
            }
            let flee_dist =
                self.scoped_beh_float("BunnyChildrenFleeMickey", &ai_type, "FleeDistance", 30.0);
            let flee_speed =
                self.scoped_beh_float("BunnyChildrenFleeMickey", &ai_type, "FleeSpeed", 5.0);
            if dist < flee_dist {
                let inv = 1.0 / dist.max(0.01);
                let away = [
                    source[0] - dx * inv * 6.0,
                    source[1],
                    source[2] - dz * inv * 6.0,
                ];
                let dir = self.steer_ai_route(entity, shape, source, away, false)?;
                let pose = self.collision.simulation_pose(shape)?;
                self.collision.set_simulation_velocity(
                    shape,
                    [dir[0] * flee_speed, pose.linear[1], dir[1] * flee_speed],
                )?;
                if self.authored_havok.contains(entity) {
                    let _ = self.authored_havok.write_native_variable(
                        entity,
                        "VAR_Forward_Speed",
                        flee_speed.to_bits(),
                    );
                }
            }
            return Ok(true);
        }

        let attach_dist =
            self.scoped_beh_float("BunnyChildrenHinderMovement", &ai_type, "AttachDistance", 0.5);
        let carry_height =
            self.scoped_beh_float("BunnyChildrenHinderMovement", &ai_type, "CarryHeight", 0.5);
        let hazard_dist =
            self.scoped_beh_float("BunnyChildrenHinderMovement", &ai_type, "HazardDistance", 10.0);
        let hindrance = self.scoped_beh_float(
            "BunnyChildrenHinderMovement",
            &ai_type,
            "HindranceMultiplier",
            0.8,
        );
        let pursuit_speed =
            self.scoped_beh_float("BunnyChildrenHinderMovement", &ai_type, "PursuitSpeed", 5.0);
        let cooldown = self.scoped_beh_float(
            "BunnyChildrenHinderMovement",
            &ai_type,
            "TimeBetweenUses",
            1.0,
        );
        let required_carry = self
            .scoped_beh_float(
                "BunnyChildrenHinderMovement",
                &ai_type,
                "NumberRequiredForCarry",
                5.0,
            )
            .max(1.0) as usize;

        let state = self
            .combat_ai
            .bunny_states
            .get(&entity)
            .copied()
            .unwrap_or(BunnyState::Pursuit);

        match state {
            BunnyState::Pursuit => {
                let cooldown_until = self
                    .combat_ai
                    .bunny_cooldown_until
                    .get(&entity)
                    .copied()
                    .unwrap_or(0.0);
                // REL 0x0541c8..0x054428: attach within 1.5 * AttachDistance (0.75m)
                if now >= cooldown_until && dist <= attach_dist * 1.5 && (player_pos[1] - source[1]).abs() < 1.8 {
                    self.combat_ai.bunny_attached.insert(entity);
                    self.combat_ai
                        .bunny_states
                        .insert(entity, BunnyState::Clinging);
                    if self.authored_havok.contains(entity) {
                        let _ = self
                            .authored_havok
                            .write_native_variable(entity, "VAR_Forward_Speed", 0u32);
                        // REL 0x0542c0: randomize clinging anim speed in [0.7, 1.3]
                        let jitter =
                            0.7 + 0.6 * (self.game_random.draw() as f32 / 32767.0);
                        let _ = self.authored_havok.write_native_variable(
                            entity,
                            "VAR_Idle_Variation",
                            jitter.to_bits(),
                        );
                        if !self
                            .authored_havok
                            .send_native_event(entity, 0x100)
                            .unwrap_or(false)
                        {
                            for ev in ["EVENT_Start_Cling", "EVENT_Start_Attach"] {
                                if self.authored_havok.has_event(entity, ev) {
                                    let _ = self.authored_havok.send_event(entity, ev);
                                    break;
                                }
                            }
                        }
                    }
                    self.emit_entity_output(entity, "OnBunnyChildAttached", self.player_entity);
                    return Ok(true);
                }
                if dist <= 18.0 {
                    let dir = self.steer_ai_route(entity, shape, source, player_pos, false)?;
                    let pose = self.collision.simulation_pose(shape)?;
                    self.collision.set_simulation_velocity(
                        shape,
                        [
                            dir[0] * pursuit_speed,
                            pose.linear[1],
                            dir[1] * pursuit_speed,
                        ],
                    )?;
                    if dir != [0.; 2] {
                        let yaw = (-dir[0]).atan2(dir[1]);
                        let (s, c) = yaw.sin_cos();
                        let _ = self.warp_character_body(
                            entity,
                            super::native_hk_transform::from_entity(
                                [c, 0., -s, 0., 1., 0., s, 0., c],
                                source,
                            ),
                        );
                    }
                    if self.authored_havok.contains(entity) {
                        let _ = self.authored_havok.write_native_variable(
                            entity,
                            "VAR_Forward_Speed",
                            pursuit_speed.to_bits(),
                        );
                        let _ = self
                            .authored_havok
                            .send_event(entity, "EVENT_Start_Walking_On_Ground");
                    }
                    return Ok(true);
                }
                Ok(false)
            }
            BunnyState::Clinging => {
                // REL 0x05442c..0x054650: Cling on orbit ring around Mickey at AttachDistance (0.5m)
                // and scale Mickey's horizontal speed by HindranceMultiplier^N (0.8^N).
                let count = self.combat_ai.bunny_attached.len().max(1);
                let slot = self
                    .combat_ai
                    .bunny_attached
                    .iter()
                    .position(|&id| id == entity)
                    .unwrap_or(0);
                let angle = (slot as f32) * std::f32::consts::TAU / (count as f32);
                let (s, c) = angle.sin_cos();
                let cling_pos = [
                    player_pos[0] + s * attach_dist,
                    player_pos[1] + 0.15,
                    player_pos[2] + c * attach_dist,
                ];
                let yaw = (-(-s)).atan2(-c);
                let (ys, yc) = yaw.sin_cos();
                let _ = self.warp_character_body(
                    entity,
                    super::native_hk_transform::from_entity(
                        [yc, 0., -ys, 0., 1., 0., ys, 0., yc],
                        cling_pos,
                    ),
                );
                let _ = self.collision.set_simulation_velocity(shape, [0., 0., 0.]);

                if slot == 0 {
                    let mult = hindrance.clamp(0.2, 1.0).powi(count as i32);
                    self.script_player.velocity[0] *= mult.powf((delta * 30.0).min(1.0));
                    self.script_player.velocity[2] *= mult.powf((delta * 30.0).min(1.0));

                    // REL 0x054580..0x054650: when attached count >= NumberRequiredForCarry (5),
                    // leader finds nearest hazard within HazardDistance (10.0) and enters State 3!
                    if count >= required_carry {
                        let hazard_goal =
                            self.nearest_bunny_hazard(player_pos, hazard_dist).unwrap_or([
                                player_pos[0] + 4.0,
                                player_pos[1],
                                player_pos[2],
                            ]);
                        self.combat_ai.bunny_states.insert(
                            entity,
                            BunnyState::CarryingToHazard(hazard_goal, now + 2.0),
                        );
                    }
                }
                Ok(true)
            }
            BunnyState::CarryingToHazard(goal, expire_at) => {
                // REL 0x054654..0x054958: Carry Mickey at CarryHeight (0.5m) & PursuitSpeed (5.0)
                // toward the hazard, then detach all and apply Knockback (Stimulus 3)!
                let hdx = goal[0] - player_pos[0];
                let hdz = goal[2] - player_pos[2];
                let hdist = hdx.hypot(hdz);
                if hdist <= 1.1 || now >= expire_at {
                    let dir = if hdist > 0.01 {
                        [hdx / hdist, 0.0, hdz / hdist]
                    } else {
                        [1.0, 0.0, 0.0]
                    };
                    let until = now + cooldown.max(1.0);
                    let attached: Vec<usize> =
                        self.combat_ai.bunny_attached.iter().copied().collect();
                    self.combat_ai.bunny_attached.clear();
                    for b in attached {
                        self.combat_ai.bunny_states.insert(b, BunnyState::Pursuit);
                        self.combat_ai.bunny_cooldown_until.insert(b, until);
                    }
                    let _ = self.begin_player_knockback(dir, 500.0);
                    return Ok(true);
                }
                let inv = 1.0 / hdist.max(0.01);
                let vx = hdx * inv * pursuit_speed;
                let vz = hdz * inv * pursuit_speed;
                self.script_player.velocity = [vx, carry_height, vz];
                self.script_player.grounded = false;
                let cling_pos = [player_pos[0], player_pos[1] + 0.1, player_pos[2]];
                let _ = self.warp_character_body(
                    entity,
                    super::native_hk_transform::from_entity(
                        [1., 0., 0., 0., 1., 0., 0., 0., 1.],
                        cling_pos,
                    ),
                );
                Ok(true)
            }
        }
    }

    fn nearest_bunny_hazard(&self, origin: [f32; 3], max_dist: f32) -> Option<[f32; 3]> {
        let max_sq = max_dist * max_dist;
        let mut best: Option<(f32, [f32; 3])> = None;
        for (idx, ent) in self.entities.iter().enumerate() {
            if self.removed_entities.contains(&idx) || !self.entity_scene_active(idx) {
                continue;
            }
            let is_hazard = ent
                .components
                .iter()
                .any(|c| c.class_name == "TriggerDamageComponent")
                || ent.name.to_ascii_lowercase().contains("thinner");
            if !is_hazard {
                continue;
            }
            let p = [ent.transform[12], ent.transform[13], ent.transform[14]];
            let d2 = (p[0] - origin[0]).powi(2) + (p[2] - origin[2]).powi(2);
            if d2 > 1.0 && d2 <= max_sq && best.is_none_or(|(bd, _)| d2 < bd) {
                best = Some((d2, p));
            }
        }
        best.map(|(_, p)| p)
    }

    /// `REL 0x05b880..0x05c88c`: `BEH_PlayingCardSuitSetup` — spawns suit pips onto the 5 card sockets,
    /// detaches pips with dynamic motion + `DetachedPipLifetime * (1 ± 0.1)` on death (`0x8046`),
    /// and randomizes suit on `0x115` (`EVENT_ChangeSuit`).
    fn advance_playing_card_suits(&mut self, entity: usize, dead: bool) {
        let is_card = self.ai_brains.get(&entity).is_some_and(|b| {
            b.ai_type.to_ascii_lowercase().starts_with("playingcard")
                || b.behaviors.iter().any(|beh| beh == "PlayingCardSuitSetup")
        });
        if !is_card {
            return;
        }
        let ai_type = self.ai_brains[&entity].ai_type.clone();
        if !self.combat_ai.playing_cards.contains_key(&entity) {
            let suit = self
                .scoped_beh_float("PlayingCardSuitSetup", &ai_type, "SuitTemplateIndex", 0.0)
                .clamp(0.0, 3.0) as usize;
            let pips = self.spawn_playing_card_pips(entity, &ai_type, suit);
            self.combat_ai.playing_cards.insert(
                entity,
                PlayingCardSetup {
                    suit,
                    pips,
                    detached: false,
                },
            );
        }
        if dead {
            self.detach_playing_card_pips(entity, &ai_type);
        }
    }

    fn spawn_playing_card_pips(
        &mut self,
        entity: usize,
        ai_type: &str,
        suit: usize,
    ) -> Vec<usize> {
        let num_pips = self
            .scoped_beh_float("PlayingCardSuitSetup", ai_type, "NumberOfPips", 0.0)
            .clamp(0.0, 5.0) as usize;
        if num_pips == 0 {
            return Vec::new();
        }
        let template_name = self.entities[entity]
            .components
            .iter()
            .find(|c| c.class_name == "TemplateSpawnerComponent")
            .and_then(|spawner| {
                spawner
                    .properties
                    .iter()
                    .find(|p| p.name == "Templates To Spawn")
                    .and_then(|p| p.value.as_array())
                    .and_then(|arr| {
                        arr.get(suit)
                            .or_else(|| arr.first())
                            .and_then(|v| v.as_str())
                            .map(str::to_owned)
                    })
            });
        let Some(template_name) = template_name else {
            return Vec::new();
        };
        let origin: [f32; 3] = self.entities[entity].transform[12..15]
            .try_into()
            .unwrap_or([0.; 3]);
        let rotation = self.entities[entity].runtime_rotation;
        let mut spawned = Vec::new();
        for socket in PLAYING_CARD_PIP_SOCKETS.iter().take(num_pips) {
            if let Ok(pip) = self.spawn_palette_root(entity, &template_name, origin, rotation, "") {
                if let Some(comp) = self.entities[pip]
                    .components
                    .iter_mut()
                    .find(|c| c.class_name == "JPSTransformationComponent")
                {
                    if let Some(prop) = comp
                        .properties
                        .iter_mut()
                        .find(|p| p.name == "Bone Attach Name")
                    {
                        prop.value = serde_json::json!(socket);
                    } else {
                        comp.properties.push(
                            epic_mickey_lib_rs::scene_file::Property::new(
                                "String".into(),
                                "Bone Attach Name".into(),
                                false,
                                false,
                                false,
                                serde_json::json!(socket),
                            ),
                        );
                    }
                }
                let _ = self.change_transform_parent(pip, Some(entity));
                spawned.push(pip);
            }
        }
        spawned
    }

    fn detach_playing_card_pips(&mut self, entity: usize, ai_type: &str) {
        let Some(card) = self.combat_ai.playing_cards.get_mut(&entity) else {
            return;
        };
        if card.detached {
            return;
        }
        card.detached = true;
        let pips = std::mem::take(&mut card.pips);
        let base_life = self.scoped_beh_float(
            "PlayingCardSuitSetup",
            ai_type,
            "DetachedPipLifetime",
            5.0,
        );
        for pip in pips {
            if self.removed_entities.contains(&pip) {
                continue;
            }
            let _ = self.change_transform_parent(pip, None);
            let _ = self.set_entity_motion_enabled(pip, true);
            // REL 0x05c4a0..0x05c4d8: lifetime = DetachedPipLifetime * (1.0 + 0.2 * (rand / 32767.0 - 0.5))
            let rand_unit = (self.game_random.draw() as f32) / 32767.0;
            let lifetime = base_life * (1.0 + 0.2 * (rand_unit - 0.5));
            self.combat_ai
                .detached_pip_expire
                .insert(pip, self.animation_time + lifetime.max(0.5));
        }
    }

    fn randomize_playing_card_suit(&mut self, entity: usize) {
        let Some(ai_type) = self.ai_brains.get(&entity).map(|b| b.ai_type.clone()) else {
            return;
        };
        if let Some(old) = self.combat_ai.playing_cards.remove(&entity) {
            for pip in old.pips {
                let _ = self.queue_entity_retirement(pip);
            }
        }
        // REL 0x05c818..0x05c88c: suit = (int)(4.0 * rand() / 32767.0)
        let suit = (((self.game_random.draw() as usize) * 4) / 32768).min(3);
        let pips = self.spawn_playing_card_pips(entity, &ai_type, suit);
        self.combat_ai.playing_cards.insert(
            entity,
            PlayingCardSetup {
                suit,
                pips,
                detached: false,
            },
        );
    }

    /// Alert combat enemies immediately when struck and trigger friendly NPC paint/thinner/bunny reactions.
    pub(super) fn record_ai_combat_stimuli(
        &mut self,
        target: usize,
        activator: Option<usize>,
        stimuli: &[(u32, f32)],
    ) {
        if target == self.player_entity || !self.ai_brains.contains_key(&target) {
            return;
        }
        let has_thinner = stimuli
            .iter()
            .any(|&(k, a)| k == 0 && a > 0. && self.stimulus_reflect_factor(target, "Thinner") == 0.0);
        let has_paint = stimuli
            .iter()
            .any(|&(k, a)| k == 1 && a > 0. && self.stimulus_reflect_factor(target, "Paint") == 0.0);
        let has_spin = stimuli.iter().any(|&(k, a)| {
            matches!(k, 3 | 8) && a > 0. && self.stimulus_reflect_factor(target, "Spin") == 0.0
        });
        if !has_thinner && !has_paint && !has_spin {
            return;
        }
        let now = self.animation_time;
        let ai_type = self.ai_brains[&target].ai_type.clone();

        // REL 0x052c9c (`BEH_BunnyChildrenFat`) & REL 0x053fdc (`BEH_BunnyChildrenHinderMovement` spin detach)
        if ai_type.to_ascii_lowercase().contains("bunnychildren")
            || self.ai_brains[&target]
                .behaviors
                .iter()
                .any(|b| b.starts_with("BunnyChildren"))
        {
            if has_paint {
                let fat_time =
                    self.scoped_beh_float("BunnyChildrenFat", &ai_type, "FatTime", 5.0);
                self.combat_ai
                    .bunny_fat_until
                    .insert(target, now + fat_time.max(1.0));
                self.combat_ai.bunny_attached.remove(&target);
                self.combat_ai
                    .bunny_states
                    .insert(target, BunnyState::Pursuit);
                if self.authored_havok.contains(target) {
                    let _ = self
                        .authored_havok
                        .write_native_variable(target, "VAR_IsFat", 1);
                    let _ = self.authored_havok.send_native_event(target, 0xb7);
                }
            }
            if has_spin && self.combat_ai.bunny_attached.remove(&target) {
                let cooldown = self.scoped_beh_float(
                    "BunnyChildrenHinderMovement",
                    &ai_type,
                    "TimeBetweenUses",
                    1.0,
                );
                self.combat_ai
                    .bunny_states
                    .insert(target, BunnyState::Pursuit);
                self.combat_ai
                    .bunny_cooldown_until
                    .insert(target, now + cooldown.max(0.5));
            }
        }

        if !self.uses_combat_ai(target, &ai_type) {
            self.npc_behaviors
                .record_reaction(target, has_paint && !has_thinner, now);
            if self.authored_havok.contains(target) {
                let ev = if has_paint && !has_thinner {
                    "EVENT_Start_Cheer"
                } else {
                    "EVENT_Start_HitReact"
                };
                if self.authored_havok.has_event(target, ev) {
                    let _ = self.authored_havok.send_event(target, ev);
                }
            }
            return;
        }

        let attacker = activator.unwrap_or(self.player_entity);
        let attacker_pos: [f32; 3] = self
            .entities
            .get(attacker)
            .and_then(|e| e.transform[12..15].try_into().ok())
            .unwrap_or_else(|| {
                self.entities[self.player_entity].transform[12..15]
                    .try_into()
                    .unwrap_or([0.; 3])
            });
        let target_pos: [f32; 3] = self.entities[target].transform[12..15]
            .try_into()
            .unwrap_or([0.; 3]);
        let memory = self
            .combat_ai
            .perception_profiles
            .get(&ai_type)
            .map_or(5.0, |p| p.memory.max(4.0));
        self.combat_ai
            .last_seen
            .insert(target, (attacker_pos, now + memory));

        let target_status = self.paint_counters.get(&target).map_or(0, |c| c.status());
        if target_status != 1 && !self.uses_authored_combat(target) {
            let allies: Vec<usize> = self
                .ai_brains
                .keys()
                .copied()
                .filter(|&other| {
                    other != target
                        && !self.uses_authored_combat(other)
                        && !self.removed_entities.contains(&other)
                        && !self.hidden_entities.contains(&other)
                        && self.entity_scene_active(other)
                        && self.paint_counters.get(&other).map_or(0, |c| c.status()) != 1
                        && {
                            let p = &self.entities[other].transform;
                            let dx = p[12] - target_pos[0];
                            let dz = p[14] - target_pos[2];
                            dx * dx + dz * dz <= 8.5 * 8.5
                        }
                })
                .collect();
            for ally in allies {
                self.combat_ai
                    .last_seen
                    .entry(ally)
                    .or_insert((attacker_pos, now + memory * 0.85));
            }
        }

        let dead = self
            .runtime_health
            .get(&target)
            .is_some_and(|h| h.health <= 0);
        let stunned = self
            .combat_ai
            .stunned_until
            .get(&target)
            .is_some_and(|&t| t > now);
        if !dead
            && !stunned
            && !self.combat_ai.attacking.contains_key(&target)
            && self.authored_havok.contains(target)
            && self.authored_havok.has_event(target, "EVENT_Start_HitReact")
        {
            let _ = self.authored_havok.send_event(target, "EVENT_Start_HitReact");
        }
    }

    fn nearby_watch_slowdown(&self, actor: usize, source: [f32; 3]) -> f32 {
        let has_watch = self.ai_brains.get(&actor).is_some_and(|b| {
            b.behaviors
                .iter()
                .any(|name| name.contains("WatchAttraction"))
        });
        if !has_watch {
            return 1.0;
        }
        let radius = self
            .runtime_settings
            .get("BEH_WatchAttraction_Default_AttractionRadius")
            .or_else(|| self.runtime_settings.get("Watch_Radius"))
            .and_then(|v| super::config_value::decimal_float(v).ok())
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(12.0);
        let radius_sq = radius * radius;
        let active = self.havok_actors.iter().any(|(&idx, (template, _))| {
            template == "paintwatch"
                && !self.removed_entities.contains(&idx)
                && !self.hidden_entities.contains(&idx)
                && self.entity_scene_active(idx)
                && {
                    let t = self.entities[idx].transform;
                    let dx = t[12] - source[0];
                    let dy = t[13] - source[1];
                    let dz = t[14] - source[2];
                    dx * dx + dy * dy + dz * dz <= radius_sq
                }
        });
        if active {
            self.runtime_settings
                .get("Watch_SlowFactor")
                .and_then(|v| super::config_value::decimal_float(v).ok())
                .filter(|v| v.is_finite() && *v > 0.0 && *v <= 1.0)
                .unwrap_or(0.35)
        } else {
            1.0
        }
    }

    /// `REL 0x3c6200..0x3c6a74`: `StimulusReflectComponent` per-stimulus reflection factor.
    pub(super) fn stimulus_reflect_factor(&self, entity: usize, kind: &str) -> f32 {
        let prop_name = format!("{kind} Reflect");
        self.entities
            .get(entity)
            .and_then(|e| {
                e.components
                    .iter()
                    .find(|c| c.class_name == "StimulusReflectComponent")
            })
            .and_then(|c| c.properties.iter().find(|p| p.name == prop_name))
            .and_then(|p| p.value.as_f64())
            .map(|v| v as f32)
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(0.0)
    }

    fn nearby_tv_sketch(&self, source: [f32; 3]) -> Option<[f32; 3]> {
        let mut best: Option<(f32, [f32; 3])> = None;
        for (&idx, (template, _)) in &self.havok_actors {
            if template != "painttv"
                || self.removed_entities.contains(&idx)
                || self.hidden_entities.contains(&idx)
                || !self.entity_scene_active(idx)
            {
                continue;
            }
            let ent = &self.entities[idx];
            let p = [ent.transform[12], ent.transform[13], ent.transform[14]];
            let d2 = (p[0] - source[0]).powi(2) + (p[2] - source[2]).powi(2);
            if d2 <= 14.0 * 14.0 && (p[1] - source[1]).abs() < 4.5 {
                if best.is_none_or(|(bd, _)| d2 < bd) {
                    best = Some((d2, p));
                }
            }
        }
        best.map(|(_, p)| p)
    }

    fn nearest_hostile_for_ally(&self, actor: usize, source: [f32; 3]) -> Option<(usize, [f32; 3])> {
        let mut best: Option<(f32, usize, [f32; 3])> = None;
        for (&other, brain) in &self.ai_brains {
            if other == actor
                || !brain.valid_target
                || self.removed_entities.contains(&other)
                || self.hidden_entities.contains(&other)
                || !self.entity_scene_active(other)
                || !self.uses_combat_ai(other, &brain.ai_type)
            {
                continue;
            }
            let other_status = self.paint_counters.get(&other).map_or(0, |c| c.status());
            let other_dead = self
                .runtime_health
                .get(&other)
                .is_some_and(|h| h.health <= 0)
                || other_status == 2;
            if other_dead || other_status == 1 {
                continue;
            }
            if !self.music_team(other).is_none_or(|(team, _)| team == 2) {
                continue;
            }
            let p = [
                self.entities[other].transform[12],
                self.entities[other].transform[13],
                self.entities[other].transform[14],
            ];
            let d2 = (p[0] - source[0]).powi(2) + (p[2] - source[2]).powi(2);
            if d2 <= 18.0 * 18.0 && (p[1] - source[1]).abs() < 4.5 {
                if best.is_none_or(|(bd, _, _)| d2 < bd) {
                    best = Some((d2, other, p));
                }
            }
        }
        best.map(|(_, id, p)| (id, p))
    }

    fn enemy_separation(actor: usize, source: [f32; 3], positions: &[(usize, [f32; 3])]) -> [f32; 2] {
        let mut sep = [0.0f32; 2];
        for &(other, p) in positions {
            if other == actor {
                continue;
            }
            let dx = source[0] - p[0];
            let dz = source[2] - p[2];
            let d2 = dx * dx + dz * dz;
            if d2 > 0.0001 && d2 < 1.35 * 1.35 && (source[1] - p[1]).abs() < 2.0 {
                let d = d2.sqrt();
                let push = (1.35 - d) / 1.35;
                sep[0] += (dx / d) * push;
                sep[1] += (dz / d) * push;
            }
        }
        let len = sep[0].hypot(sep[1]);
        if len > 1.0 {
            [sep[0] / len, sep[1] / len]
        } else {
            sep
        }
    }

    fn uses_attack_slot(&self, entity: usize) -> bool {
        let mut name = self.ai_brains[&entity].ai_type.as_str();
        loop {
            let key = format!("AttackConfig_{name}_AttacksAlwaysAllowed");
            if let Some(value) = self.runtime_settings.get(&key) {
                return value.eq_ignore_ascii_case("false") || value == "0";
            }
            let Some((parent, _)) = name.rsplit_once(':') else {
                return false;
            };
            name = parent;
        }
    }

    fn select_combat_weapon(
        &self,
        actor: usize,
        distance: f32,
        max_reach: f32,
        kind: WeaponKind,
    ) -> Option<(usize, f32)> {
        let active = self.entities[actor]
            .components
            .iter()
            .find(|c| c.class_name == "ArsenalComponent")?
            .properties
            .iter()
            .find(|p| p.name == "ActiveWeapon")?
            .value
            .as_u64()
            .and_then(|index| usize::try_from(index).ok())?;
        self.live_child_slots
            .get(&actor)?
            .iter()
            .flatten()
            .copied()
            .filter(|child| !self.removed_entities.contains(child))
            .filter_map(|child| {
                self.entities[child]
                    .components
                    .iter()
                    .find(|c| c.class_name == "WeaponComponent")
                    .map(|component| (child, component))
            })
            .enumerate()
            .filter_map(|(index, (weapon, component))| {
                let field = |name| {
                    component
                        .properties
                        .iter()
                        .find(|p| p.name == name)
                        .map(|p| &p.value)
                };
                let ranged = kind == WeaponKind::Ranged;
                let component_name = if ranged {
                    "ShooterComponent"
                } else {
                    "TriggerDamageComponent"
                };
                if field("WeaponShots").and_then(|shots| shots.as_i64()) == Some(0)
                    || field("WeaponType")?.as_u64()? != kind as u64
                    || field("WeaponFiringMethod")?.as_u64()? != u64::from(!ranged)
                    || !self.entities[weapon]
                        .components
                        .iter()
                        .any(|c| c.class_name == component_name)
                {
                    return None;
                }
                let minimum = field("WeaponMinRange")?.as_f64()? as f32;
                let maximum = field("WeaponMaxRange")?.as_f64()? as f32;
                let windup = field("Weapon Windup Idle Time")?.as_f64()? as f32;
                (distance >= minimum && distance <= maximum.min(max_reach))
                    .then_some((index != active, weapon, windup))
            })
            .min_by_key(|&(alternate, _, _)| alternate)
            .map(|(_, weapon, windup)| (weapon, windup))
    }

    pub(super) fn melee_weapon_trigger_enabled(&self, weapon: usize) -> Option<bool> {
        let parent = self.transform_hierarchy.get(&weapon)?.parent;
        if let Some(attack) = self.combat_ai.attacking.get(&parent) {
            if attack.weapon == weapon {
                return Some(attack.contact_open);
            }
        }
        let brain = self.ai_brains.get(&parent)?;
        if !self.uses_combat_ai(parent, &brain.ai_type) {
            return None;
        }
        let component = self.entities[weapon]
            .components
            .iter()
            .find(|c| c.class_name == "WeaponComponent")?;
        let event = match component
            .properties
            .iter()
            .find(|p| p.name == "WeaponType")?
            .value
            .as_u64()?
        {
            0 => "EVENT_Start_AttackMelee",
            2 => "EVENT_Start_AttackCharge",
            _ => return None,
        };
        (self.authored_havok.has_event(parent, event)
            || event == "EVENT_Start_AttackMelee"
                && self.authored_havok.has_event(parent, "EVENT_WalkAttack_Start"))
        .then_some(false)
    }

    pub(super) fn record_melee_weapon_contact(&mut self, weapon: usize) {
        if self.melee_weapon_trigger_enabled(weapon) != Some(true) {
            return;
        }
        let parent = self.transform_hierarchy[&weapon].parent;
        let attack = self.combat_ai.attacking.get_mut(&parent).unwrap();
        if !attack.hit {
            attack.hit = true;
            self.combat_ai.attacks += 1;
            self.combat_ai.charge_contacts += u64::from(attack.charge.is_some());
        }
    }

    pub(super) fn advance_running_weapon(&mut self, entity: usize) -> Result<()> {
    if let Some(attack) = self.combat_ai.attacking.get_mut(&entity) {
        if attack.charge.is_none()
            && attack.ranged_target.is_none()
            && matches!(
                attack.phase,
                AttackPhase::AwaitStrike | AttackPhase::Striking
            )
            && (attack.hit
                || self.authored_havok.active_state_clip_finished(
                    entity,
                    if attack.walk_attack {
                        "WalkAttack_Strike"
                    } else {
                        "MeleeAttack_Attack"
                    },
                ))
        {
            attack.phase = AttackPhase::Recovery;
            attack.contact_open = false;
            let event = if attack.hit {
                "EVENT_Finish_AttackMeleeSuccess"
            } else {
                "EVENT_Finish_AttackMeleeFail"
            };
            self.authored_havok.send_event(entity, event)?;
        } else if attack.phase == AttackPhase::Windup
            && (attack
                .windup_end
                .is_some_and(|end| self.animation_time >= end)
                || attack.charge.is_none()
                    && attack.ranged_target.is_none()
                    && self
                        .authored_havok
                        .active_state_time(entity, "MeleeAttack_Windup_Idle00")
                        .is_some_and(|time| time >= attack.windup_idle))
        {
            attack.phase = AttackPhase::AwaitStrike;
            let event = if attack.ranged_target.is_some() {
                "EVENT_Finish_AttackRangedWindup"
            } else {
                "EVENT_Finish_AttackMeleeWindup"
            };
            self.authored_havok.send_event(entity, event)?;
        }
    }
        Ok(())
    }

    pub(super) fn advance_combat_attack_animation(
        &mut self,
        actor: usize,
        event: u32,
    ) -> Result<()> {
        // REL 0x05c818..0x05c88c: PlayingCard EVENT_ChangeSuit (0x115)
        if event == 0x115 {
            self.randomize_playing_card_suit(actor);
        }
        self.advance_boss_animation_event(actor, event)?;
        if self.combat_ai.detonations.get(&actor) == Some(&false)
            && self
                .animation_events
                .as_ref()
                .ok()
                .and_then(|catalog| catalog.id("EVENT_Done_Explode"))
                == Some(event)
        {
            return self.finish_explode_detonation(actor);
        }
        let aim = if matches!(event, 0x98 | 0x99) {
            let target = self.combat_ai.attacking.get(&actor).and_then(|attack| {
                if attack.phase == AttackPhase::AwaitStrike {
                    attack.ranged_target
                } else {
                    None
                }
            });
            match target {
                Some(target) => self.entity_position_or_bound_center(target)?,
                None => None,
            }
        } else {
            None
        };
        let Some(attack) = self.combat_ai.attacking.get_mut(&actor) else {
            return Ok(());
        };
        if attack.charge.is_some() {
            if event == 0xc1 && attack.phase == AttackPhase::Recovery {
                self.combat_ai.attacking.remove(&actor);
            }
            return Ok(());
        }
        if attack.ranged_target.is_some() {
            match (event, attack.phase) {
                (0x95, AttackPhase::Windup) if attack.windup_end.is_none() => {
                    attack.windup_end = Some(self.animation_time + attack.windup_idle);
                }
                (0x98 | 0x99, AttackPhase::AwaitStrike) => attack.ranged_aim = aim,
                (0x7a | 0x9a, AttackPhase::AwaitStrike) => {
                    if let Some(aim) = attack.ranged_aim {
                        self.projectiles.queue(actor, attack.weapon, aim);
                    }
                    attack.phase = AttackPhase::Recovery;
                }
                (0x97 | 0xc1, AttackPhase::AwaitStrike | AttackPhase::Recovery) => {
                    self.combat_ai.attacking.remove(&actor);
                }
                _ => {}
            }
            return Ok(());
        }
        match (event, attack.phase) {
            (0x75, AttackPhase::Windup) if attack.windup_end.is_none() => {
                attack.windup_end = Some(self.animation_time + attack.windup_idle);
            }
            (0x7a, AttackPhase::AwaitStrike) => {
                attack.phase = AttackPhase::Striking;
                attack.contact_open = true;
            }
            (0x7b, _) => attack.contact_open = false,
            (0xc1, AttackPhase::Recovery) => {
                self.combat_ai.attacking.remove(&actor);
            }
            (0xc1, AttackPhase::AwaitStrike | AttackPhase::Striking) if attack.walk_attack => {
                self.combat_ai.attacking.remove(&actor);
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn clear_ai_combat_target(&mut self, entity: usize) {
        let Some(brain) = self.ai_brains.get_mut(&entity) else {
            return;
        };
        brain.combat_target = None;
        self.combat_ai.steering.remove(&entity);
        self.combat_ai.last_seen.remove(&entity);
        self.combat_ai.sight_checks.remove(&entity);
        self.combat_ai.facts.remove(&entity);
        if self.combat_ai.attacking.remove(&entity).is_some() {
            let _ = self.authored_havok.send_event(entity, "EVENT_ForceNormalIdle");
        }
    }

    pub(super) fn ai_line_of_sight_clear(
        &mut self,
        shape: usize,
        source: [f32; 3],
        destination: [f32; 3],
        target: usize,
    ) -> Result<bool> {
        let collision = &self.collision;
        let actor_filter = collision
            .simulation_filter(shape)
            .context("AI source body has no collision filter")?;
        let target_owner = if target == self.player_entity {
            self.player_physics.as_ref().map(|b| b.owner)
        } else {
            self.character_physics
                .get(&target)
                .and_then(|b| b.as_ref().ok())
                .map(|b| b.owner)
        };
        self.dynamic_runtime_filter.query(None, |filter| {
            collision.with_query_body_excluded(shape, |collision| {
                let origin = [source[0], source[1] + 0.75, source[2]];
                let translation = [
                    destination[0] - source[0],
                    destination[1] - source[1],
                    destination[2] - source[2],
                ];
                Ok(!collision.ray_hits(origin, translation)?.iter().any(|hit| {
                    hit.fraction < 0.98
                        && Some(hit.owner) != target_owner
                        && collision.owner_is_solid(hit.owner)
                        && collision.simulation_filter(hit.shape).is_some_and(|word| {
                            filter.collision_info(actor_filter, word) >> 24 != 0
                        })
                }))
            })?
        })
    }

    /// Routes through Kynapse (`ai_navigation.waypoint`) and evaluates swept solid clearance + support height.
    pub(super) fn steer_ai_route(
        &mut self,
        entity: usize,
        shape: usize,
        source: [f32; 3],
        destination: [f32; 3],
        prefer_patrol_target: bool,
    ) -> Result<[f32; 2]> {
        const LOOKAHEAD: f32 = 1.1;
        let previous = self.combat_ai.steering.get(&entity).copied();
        if let Some(cached) = previous {
            if cached.until > self.animation_time
                && (source[0] - cached.source[0]).hypot(source[2] - cached.source[2])
                    < LOOKAHEAD * 0.5
                && super::physics::length(super::physics::sub(cached.destination, destination))
                    < 0.8
            {
                return Ok(cached.direction);
            }
        }
        let route_target = self
            .ai_navigation
            .waypoint(source, destination)
            .unwrap_or(destination);
        let dx = route_target[0] - source[0];
        let dz = route_target[2] - source[2];
        let length = (dx * dx + dz * dz).sqrt();
        if length < 0.001 {
            return Ok([0.; 2]);
        }
        let forward = [dx / length, dz / length];
        let to_goal = [destination[0] - source[0], destination[2] - source[2]];
        let goal_distance = to_goal[0].hypot(to_goal[1]);
        let direct = (prefer_patrol_target && goal_distance > 0.001)
            .then(|| [to_goal[0] / goal_distance, to_goal[1] / goal_distance]);
        let stuck = self.combat_ai.moving.get(&entity) == Some(&true)
            && previous.is_some_and(|old| {
                old.direction != [0.; 2]
                    && super::physics::length(super::physics::sub(source, old.source)) < 0.035
            });
        let mut best = ([0.; 2], f32::NEG_INFINITY);
        let collision = &self.collision;
        let actor_filter = collision
            .simulation_filter(shape)
            .context("AI steering source has no collision filter")?;
        let mut characters = self
            .character_physics
            .values()
            .filter_map(|b| b.as_ref().ok().map(|b| b.owner))
            .collect::<std::collections::HashSet<_>>();
        if let Some(player) = &self.player_physics {
            characters.insert(player.owner);
        }
        let dynamic_sources = &self.dynamic_runtime_sources;
        let constructions = &self.dynamic_constructions;
        self.dynamic_runtime_filter.query(None, |filter| {
            collision.with_query_body_excluded(shape, |collision| -> Result<()> {
                let candidates = direct
                    .filter(|_| !stuck)
                    .map(|heading| (heading, 0., goal_distance.min(LOOKAHEAD), true))
                    .into_iter()
                    .chain(
                        [0f32, 45., -45., 90., -90., 135., -135.]
                            .map(|angle| (forward, angle, LOOKAHEAD, false)),
                    );
                let mut direct_obstruction = None;
                'headings: for (heading, degrees, distance, toward_goal) in candidates {
                    if stuck && degrees == 0. {
                        continue;
                    }
                    let (sin, cos) = degrees.to_radians().sin_cos();
                    let direction = [
                        heading[0] * cos - heading[1] * sin,
                        heading[0] * sin + heading[1] * cos,
                    ];
                    let travel = [direction[0] * distance, 0., direction[1] * distance];
                    let origin = [source[0], source[1] + 0.7, source[2]];
                    let mut blocked = false;
                    for side in [-0.27f32, 0., 0.27] {
                        let start = [
                            origin[0] - direction[1] * side,
                            origin[1],
                            origin[2] + direction[0] * side,
                        ];
                        if let Some(hit) =
                            collision.ray_hits(start, travel)?.into_iter().find(|hit| {
                                collision.owner_is_solid(hit.owner)
                                    && collision.simulation_filter(hit.shape).is_some_and(|word| {
                                        filter.collision_info(actor_filter, word) >> 24 != 0
                                    })
                            })
                        {
                            if toward_goal {
                                direct_obstruction = Some(hit.owner);
                            } else if degrees == 0.
                                && direct_obstruction == Some(hit.owner)
                                && dynamic_sources.iter().any(|(source, owner)| {
                                    *owner == hit.owner
                                        && constructions[source]
                                            .bodies
                                            .iter()
                                            .zip(&constructions[source].node_bindings)
                                            .any(|(body, binding)| {
                                                binding.is_some()
                                                    && body.motion.current.motion_type() == 4
                                                    && body.shapes.contains(&hit.shape)
                                            })
                                })
                            {
                                break 'headings;
                            }
                            blocked = true;
                            break;
                        }
                    }
                    if blocked {
                        continue;
                    }
                    let probe = [
                        source[0] + travel[0],
                        source[1] + 0.65,
                        source[2] + travel[2],
                    ];
                    let ground = collision
                        .ray_hits(probe, [0., -1.4, 0.])?
                        .into_iter()
                        .filter(|hit| {
                            collision.owner_is_solid(hit.owner)
                                && hit.normal[1] > 0.55
                                && !characters.contains(&hit.owner)
                                && collision.simulation_filter(hit.shape).is_some_and(|word| {
                                    filter.collision_info(actor_filter, word) >> 24 != 0
                                })
                        })
                        .map(|hit| hit.position[1])
                        .filter(|height| *height - source[1] <= 0.45 && source[1] - *height <= 0.65)
                        .max_by(f32::total_cmp);
                    let Some(height) = ground else {
                        continue;
                    };
                    let persistence = previous.map_or(0., |old| {
                        old.direction[0] * direction[0] + old.direction[1] * direction[1]
                    });
                    let score = cos * 2. + persistence * 0.35 - (height - source[1]).abs() * 0.2;
                    if score > best.1 {
                        best = (direction, score);
                    }
                    if degrees == 0. {
                        break;
                    }
                }
                Ok(())
            })?
        })?;
        self.combat_ai.steering.insert(
            entity,
            Steering {
                until: self.animation_time + 0.2,
                source,
                destination,
                direction: best.0,
            },
        );
        Ok(best.0)
    }

    pub(super) fn apply_character_knockback(
        &mut self,
        entity: usize,
        direction: [f32; 3],
        amount: f32,
    ) -> Result<()> {
        if entity == self.player_entity {
            return self.begin_player_knockback(direction, amount);
        } else if let Some(Ok(body)) = self.character_physics.get(&entity) {
            self.collision
                .apply_owner_impulse(body.owner, direction.map(|v| v * amount))?;
            self.begin_npc_knockback_animation(entity)?;
        } else {
            anyhow::bail!("Knockback target lacks its character body");
        }
        Ok(())
    }

    fn npc_knockback_event(&mut self, entity: usize, name: &str) -> Result<bool> {
        let id = self
            .animation_events
            .as_ref()
            .ok()
            .and_then(|catalog| catalog.id(name));
        match id {
            Some(id) if self.authored_havok.contains(entity) => {
                self.authored_havok.send_native_event(entity, id)
            }
            _ => Ok(false),
        }
    }

    fn begin_npc_knockback_animation(&mut self, entity: usize) -> Result<()> {
        let previous = self
            .combat_ai
            .stunned_until
            .insert(entity, self.animation_time + 0.9);
        self.combat_ai.attacking.remove(&entity);
        if previous.is_none_or(|end| end <= self.animation_time) {
            self.npc_knockback_event(entity, "EVENT_Start_Knockback_FallDown")?;
        }
        Ok(())
    }

    pub(super) fn apply_spin_hit(&mut self, entity: usize, origin: [f32; 3]) -> Result<()> {
        if self.stimulus_reflect_factor(entity, "Spin") > 0.0 {
            return Ok(());
        }
        let Some(brain) = self.ai_brains.get(&entity) else {
            return Ok(());
        };
        let family = brain.ai_type.to_ascii_lowercase();
        let spin_reactive = family.contains("spatter")
            || family.contains("fodder")
            || family.contains("playingcard")
            || family.contains("bunnychildren");
        if !spin_reactive || family.contains("kamikaze") {
            return Ok(());
        }
        if let Some(Ok(body)) = self.character_physics.get(&entity) {
            let pose = self.collision.simulation_pose(body.shape)?;
            let dx = pose.position[0] - origin[0];
            let dz = pose.position[2] - origin[2];
            let length = (dx * dx + dz * dz).sqrt().max(0.01);
            self.collision
                .set_simulation_velocity(body.shape, [dx / length * 6., 3., dz / length * 6.])?;
        }
        self.begin_npc_knockback_animation(entity)?;
        if !self
            .paint_counters
            .get(&entity)
            .is_some_and(|c| c.status() == 1)
        {
            let emission = super::projectile_stimulus::Emission {
                stimulus: 8,
                amount: 1.,
                position: origin,
                direction: [0.; 3],
                target: Some(entity as u64),
                owner: Some(self.player_entity as u64),
                tag: "PlayerSpin".into(),
                delivery: super::projectile_stimulus::Delivery::Target,
            };
            self.receive_combat(entity, &[emission])?;
        }
        Ok(())
    }

    pub(super) fn combat_ai_lua(
        &mut self,
        lua: &mlua::Lua,
        name: &str,
        args: mlua::MultiValue,
    ) -> mlua::Result<mlua::MultiValue> {
        let Some(value) = args.front() else {
            return Ok(mlua::MultiValue::new());
        };
        let Some(entity) = self.scripts.resolve_world_argument(value)? else {
            return Ok(mlua::MultiValue::new());
        };
        if name == "GetCurrentTeam" {
            let team = self.entities[entity]
                .components
                .iter()
                .find(|c| c.class_name == "TeamComponent")
                .and_then(|component| {
                    let team = |name| {
                        component
                            .properties
                            .iter()
                            .find(|property| property.name == name)
                            .and_then(|property| property.value.as_i64())
                    };
                    team("CurrentTeam")
                        .filter(|team| *team != 0)
                        .or_else(|| team("Team"))
                })
                .unwrap_or(0);
            let team = if team == 2
                && self
                    .paint_counters
                    .get(&entity)
                    .is_some_and(|c| c.status() == 1)
            {
                3
            } else {
                team
            };
            return Ok(mlua::MultiValue::from_vec(vec![mlua::Value::Integer(
                team as mlua::Integer,
            )]));
        }
        let _ = lua;
        Ok(mlua::MultiValue::new())
    }

    fn resolve_charge_weapon(&self, actor: usize, weapon: usize, windup: f32) -> Result<(Charge, f32)> {
        let component = self.entities[weapon]
            .components
            .iter()
            .find(|c| c.class_name == "WeaponComponent")
            .context("Charge weapon component missing")?;
        let distance = component
            .properties
            .iter()
            .find(|p| p.name == "Weapon Charge Distance")
            .and_then(|p| p.value.as_f64())
            .unwrap_or(6.0) as f32;
        let ai_type = self
            .ai_brains
            .get(&actor)
            .map(|b| b.ai_type.as_str())
            .unwrap_or("FodderBlotling");
        let move_speed = self.scoped_beh_float(
            "ChargeAttack",
            ai_type,
            "MoveSpeed",
            self.scoped_beh_float("ChargeAttack", "FodderBlotling", "MoveSpeed", 6.0),
        );
        let top_speed = self.scoped_beh_float(
            "ChargeAttack",
            ai_type,
            "TopMoveSpeed",
            self.scoped_beh_float("ChargeAttack", "FodderBlotling", "TopMoveSpeed", move_speed),
        );
        let ramp_time = self.scoped_beh_float(
            "ChargeAttack",
            ai_type,
            "RampUpTime",
            self.scoped_beh_float("ChargeAttack", "FodderBlotling", "RampUpTime", 0.25),
        );
        let blocked_time = self.scoped_beh_float(
            "ChargeAttack",
            ai_type,
            "TimeStoppedToDetectHit",
            self.scoped_beh_float(
                "ChargeAttack",
                "FodderBlotling",
                "TimeStoppedToDetectHit",
                0.2,
            ),
        );
        let idle = if windup < 0. {
            self.scoped_beh_float(
                "ChargeAttack",
                ai_type,
                "WindupIdleTime",
                self.scoped_beh_float("ChargeAttack", "FodderBlotling", "WindupIdleTime", 0.4),
            )
        } else {
            windup
        };
        Ok((
            Charge {
                distance,
                move_speed,
                top_speed,
                ramp_time,
                blocked_time,
                started: 0.,
                origin: [0.; 3],
                direction: [0.; 2],
                progress: 0.,
                stopped: 0.,
            },
            idle,
        ))
    }

    fn finish_explode_detonation(&mut self, entity: usize) -> Result<()> {
        use super::projectile_stimulus::{Delivery, Emission};
        let Some(component) = self.entities[entity]
            .components
            .iter()
            .find(|c| c.class_name == "ExplodeComponent")
        else {
            return Ok(());
        };
        let field = |name| {
            component
                .properties
                .iter()
                .find(|p| p.name == name)
                .map(|p| &p.value)
        };
        let numbers = |name| {
            field(name)
                .and_then(|value| value.as_array())
                .into_iter()
                .flatten()
        };
        let stimuli = numbers("StimulusTypeList")
            .zip(numbers("StimulusAmountList"))
            .zip(numbers("StimulusRadiusList"))
            .filter_map(|((kind, amount), radius)| {
                Some((
                    u32::try_from(kind.as_u64()?).ok()?,
                    amount.as_f64()? as f32,
                    radius.as_f64()? as f32,
                ))
            })
            .filter(|&(_, amount, radius)| amount.is_finite() && radius.is_finite() && radius > 0.)
            .collect::<Vec<_>>();
        let check_sight = field("Check Line Of Sight")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let retire = field("RemoveEntity")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let source = self.entities[entity].transform[12..15].try_into()?;
        let shape = self
            .character_physics
            .get(&entity)
            .and_then(|body| body.as_ref().ok())
            .map(|body| body.shape);
        self.combat_ai.detonations.insert(entity, true);
        let mut pending = BTreeMap::<usize, Vec<Emission>>::new();
        for &(stimulus, amount, radius) in &stimuli {
            for target in self.area_stimulus_recipients(source, radius, Some(entity))? {
                if target == entity {
                    continue;
                }
                let Some(position) = self.entity_position_or_bound_center(target)? else {
                    continue;
                };
                if let Some(shape) = shape {
                    if check_sight
                        && !self.ai_line_of_sight_clear(shape, source, position, target)?
                    {
                        continue;
                    }
                }
                let offset = super::physics::sub(position, source);
                let length = super::physics::length(offset).max(0.001);
                pending.entry(target).or_default().push(Emission {
                    stimulus,
                    amount,
                    position: source,
                    direction: offset.map(|value| value / length),
                    target: Some(target as u64),
                    owner: Some(entity as u64),
                    tag: String::new(),
                    delivery: Delivery::Target,
                });
            }
        }
        if let Some(&(_, _, thin_radius)) = stimuli.iter().find(|&&(k, _, _)| k == 0) {
            if let Ok(overlaps) = self.collision.overlap_sphere(source, thin_radius) {
                let owners = overlaps
                    .into_iter()
                    .map(|hit| hit.owner)
                    .collect::<std::collections::BTreeSet<_>>();
                for owner in owners {
                    let _ = self.brush_jigsaw_contact(owner, false);
                }
            }
        }
        for (target, emissions) in pending {
            self.receive_combat(target, &emissions)?;
        }
        self.emit_entity_output(entity, "OnExplode", entity);
        if retire {
            self.emit_entity_output(entity, "OnDeath", entity);
            self.emit_entity_output(entity, "OnDefeated", entity);
            self.queue_entity_retirement(entity)?;
        }
        Ok(())
    }

    pub(super) fn advance_combat_ai(&mut self, delta: f32) -> Result<()> {
        // Retire expired detached Playing Card suit pips (`REL 0x05c4d8`)
        let expired_pips: Vec<usize> = self
            .combat_ai
            .detached_pip_expire
            .iter()
            .filter_map(|(&pip, &until)| (self.animation_time >= until).then_some(pip))
            .collect();
        for pip in expired_pips {
            self.combat_ai.detached_pip_expire.remove(&pip);
            if !self.removed_entities.contains(&pip) {
                let _ = self.queue_entity_retirement(pip);
            }
        }

        let finished: Vec<_> = self
            .combat_ai
            .stunned_until
            .iter()
            .filter_map(|(&entity, &end)| (end <= self.animation_time).then_some(entity))
            .collect();
        for entity in finished {
            self.combat_ai.stunned_until.remove(&entity);
            if !self.removed_entities.contains(&entity)
                && self.entity_scene_active(entity)
                && !self.npc_knockback_event(entity, "EVENT_Stop_Knockback_InAir")?
            {
                self.npc_knockback_event(entity, "EVENT_Start_Knockback_Recover")?;
            }
        }
        let melee_setting = |name: &str, default| {
            self.runtime_settings
                .get(name)
                .and_then(|value| super::config_value::decimal_float(value).ok())
                .unwrap_or(default)
        };
        let melee_radius = melee_setting("SpatterMelee_AttackRadius", 1.25);
        let melee_chase = melee_setting("SpatterMelee_ChaseSpeed", 5.);
        let melee_walk = melee_setting("SpatterMelee_DefaultSpeed", 3.);
        let friendly_distance = melee_setting("SpatterFriendlyFollowTolerance", 2.5);
        let kamikaze_reach = melee_setting(
            "BEH_KamikazeCountdown_Default_TriggerDistance",
            melee_setting("BEH_KamikazeChase_Default_ChaseTolerance", 1.5),
        );
        let kamikaze_speed = melee_setting("BEH_KamikazeChase_Default_ChaseSpeed", 5.8);
        let attack_cap = |key, default| {
            self.runtime_settings
                .get(key)
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(default)
        };
        let melee_slots = attack_cap("AttackConfig_MaxConcurrentMeleeAttackers", 1);
        let ranged_slots = attack_cap("AttackConfig_MaxConcurrentRangedAttackers", 2);
        self.combat_ai
            .detonations
            .retain(|entity, _| !self.removed_entities.contains(entity));
        self.combat_ai.last_seen.retain(|entity, (_, expiry)| {
            *expiry >= self.animation_time && !self.removed_entities.contains(entity)
        });
        self.combat_ai
            .home
            .retain(|entity, _| !self.removed_entities.contains(entity));
        self.combat_ai.sight_checks.retain(|entity, (_, next)| {
            *next + 1. >= self.animation_time && !self.removed_entities.contains(entity)
        });
        self.combat_ai
            .bunny_attached
            .retain(|entity| !self.removed_entities.contains(entity));
        let ai_positions: Vec<(usize, [f32; 3])> = self
            .ai_brains
            .keys()
            .copied()
            .filter(|&other| {
                !self.removed_entities.contains(&other)
                    && !self.hidden_entities.contains(&other)
                    && self.entity_scene_active(other)
            })
            .map(|other| {
                let t = &self.entities[other].transform;
                (other, [t[12], t[13], t[14]])
            })
            .collect();
        let ids = self
            .ai_brains
            .iter()
            .filter(|&(&entity, brain)| {
                self.uses_combat_ai(entity, &brain.ai_type) && !self.uses_authored_combat(entity)
            })
            .map(|(&id, _)| id)
            .collect::<Vec<_>>();
        for entity in ids {
            if !self.entity_scene_active(entity)
                || self.removed_entities.contains(&entity)
                || self.hidden_entities.contains(&entity)
            {
                continue;
            }
            let Some(Ok(body)) = self.character_physics.get(&entity) else {
                continue;
            };
            let (shape, owner) = (body.shape, body.owner);
            let brain = &self.ai_brains[&entity];
            if !brain.should_spawn && !self.combat_ai.home.contains_key(&entity) {
                continue;
            }
            if !self.collision.owner_in_world(owner)? {
                continue;
            }
            let pose = self.collision.simulation_pose(shape)?;
            if self.animation_time
                < self
                    .combat_ai
                    .stunned_until
                    .get(&entity)
                    .copied()
                    .unwrap_or(0.)
            {
                self.combat_ai.attacking.remove(&entity);
                continue;
            }
            let exposed =
                self.ai_manager_enabled != Some(false) && self.advance_enemy_armor(entity)?;
            let pause_reason = if exposed {
                Some("exposed weak point")
            } else if self.story_runtime.conversation.contains(&entity) {
                Some("conversation")
            } else if self.ai_manager_enabled == Some(false) {
                Some("AI manager paused")
            } else if self.ai_component_disabled(entity, "BasicAIControllerComponent") {
                Some("AI controller disabled")
            } else if self.ai_component_disabled(entity, "AIBrainComponent") {
                Some("AI brain disabled")
            } else if self.basic_motion_suspended(entity) == Some(true) {
                Some("motion component disabled")
            } else if self.ai_brains[&entity].motion_suspended {
                Some("brain motion suspended")
            } else if self.ai_brains[&entity].paused.values().any(|p| p.active) {
                Some("paused behavior")
            } else {
                None
            };
            let paused = pause_reason.is_some();
            let status = self.paint_counters.get(&entity).map_or(0, |c| c.status());
            if status == 2 {
                self.publish_combat_puddle(entity);
            }
            let dead = self
                .runtime_health
                .get(&entity)
                .is_some_and(|h| h.health <= 0)
                || status == 2;

            // REL 0x05b880..0x05c88c: Playing Card suit setup & pip detachment
            self.advance_playing_card_suits(entity, dead);

            let source = pose.position;
            if !self.combat_ai.home.contains_key(&entity) {
                let b = &self.ai_brains[&entity];
                let radius = if b
                    .behaviors
                    .iter()
                    .any(|name| name == "RunHome" || name == "BeetleworxCrawlerRunHome")
                {
                    b.tether_radius
                } else {
                    0.
                };
                self.combat_ai.home.insert(entity, (source, radius));
            }
            self.publish_ai_actor_position(entity)?;
            let navigation_position = self
                .npc_relocations
                .get(&entity)
                .and_then(|state| state.navigation_position);
            let navigation_floor = self
                .npc_relocations
                .get(&entity)
                .and_then(|state| state.navigation_floor);
            let player = self.player_entity;
            let player_position: [f32; 3] = self.entities[player].transform[12..15].try_into()?;

            // REL 0x053ae4..0x054ca0: Bunny Children cling, hindrance, fat, flee, and carry-to-hazard
            if self.advance_bunny_child(
                entity,
                shape,
                source,
                player_position,
                paused,
                dead,
                delta,
            )? {
                continue;
            }

            let player_dx = player_position[0] - source[0];
            let player_dz = player_position[2] - source[2];
            let player_distance = player_dx.hypot(player_dz);
            let rotation = self.entities[entity].runtime_rotation;
            let facing = [rotation[2], rotation[8]];
            let ai_type = self.ai_brains[&entity].ai_type.as_str();
            let stationary = ai_type.eq_ignore_ascii_case("KamikazeBlotlingStationary");
            let profiles = &mut self.combat_ai.perception_profiles;
            if !profiles.contains_key(ai_type) {
                let sensor = if stationary { "SeePlayer" } else { "SeeEnemy" };
                profiles.insert(
                    ai_type.to_owned(),
                    Perception::from_settings(&self.runtime_settings, sensor, ai_type),
                );
            }
            let profile = profiles[ai_type];
            let dot = (facing[0] * player_dx + facing[1] * player_dz) / player_distance.max(0.001);
            let close = player_distance <= 1.5;
            let in_range = (player_position[1] - source[1]).abs() < 4.
                && (close
                    || profile
                        .cones
                        .iter()
                        .any(|&(range, cosine)| player_distance <= range && dot >= cosine));
            let previous_target = self.ai_brains[&entity].combat_target;
            let (home, tether) = self.combat_ai.home[&entity];
            let distance_to_home = (source[0] - home[0]).hypot(source[2] - home[2]);
            let player_outside_tether = tether > 0.
                && (player_position[0] - home[0]).hypot(player_position[2] - home[2]) > tether;
            let returning = tether > 0.
                && status != 1
                && distance_to_home > 0.5
                && (distance_to_home > tether || player_outside_tether && previous_target.is_none());
            let can_attack = status != 1
                && !dead
                && !paused
                && !returning
                && !player_outside_tether
                && self.music_team(entity).is_none_or(|(team, _)| team == 2);
            let sees_player = if can_attack && in_range {
                match self.combat_ai.sight_checks.get(&entity) {
                    Some(&(clear, next)) if next > self.animation_time => clear,
                    _ => {
                        let clear = self.ai_line_of_sight_clear(
                            shape,
                            source,
                            player_position,
                            player,
                        )?;
                        self.combat_ai
                            .sight_checks
                            .insert(entity, (clear, self.animation_time + 0.12));
                        clear
                    }
                }
            } else {
                self.combat_ai.sight_checks.remove(&entity);
                false
            };
            if sees_player {
                self.combat_ai.last_seen.insert(
                    entity,
                    (player_position, self.animation_time + profile.memory),
                );
                if self.ai_brains[&entity].behaviors.iter().any(|behavior| behavior == "FodderBlotlingSpotEnemy") {
                    let interval = self.authored_combat_setting(entity, "FodderBlotlingSpotEnemy", "TimeBetweenAlarms")?;
                    if self.combat_ai.alarm_sent_at.get(&entity).is_none_or(|last| self.animation_time - *last >= interval) {
                        // REL 0xcb650 broadcasts kind 0x74 with the resolved enemy in its header.
                        self.combat_ai.alarm_sent_at.insert(entity, self.animation_time);
                        self.combat_ai.alarm_reports.push(player);
                    }
                }
                if self.ai_brains[&entity]
                    .sensors
                    .iter()
                    .any(|s| s == "EnemyAlarm")
                {
                    self.combat_ai.last_alarm = Some((player_position, self.animation_time));
                    self.emit_entity_output(entity, "OnEnemyAlarm", player);
                }
            } else if can_attack {
                if let Some((position, time)) = self.combat_ai.player_footstep {
                    let expiry = time + profile.hearing_memory;
                    let audible = super::physics::length(super::physics::sub(position, source))
                        <= profile.hearing_range;
                    let newer = self
                        .combat_ai
                        .last_seen
                        .get(&entity)
                        .is_none_or(|&(_, previous)| expiry > previous);
                    if audible
                        && newer
                        && self.animation_time < time + 0.2
                        && self.animation_time < expiry
                    {
                        self.combat_ai.last_seen.insert(entity, (position, expiry));
                    }
                }
                if let Some((alarm_pos, alarm_time)) = self.combat_ai.last_alarm {
                    let responds = self.ai_brains[&entity]
                        .behaviors
                        .iter()
                        .any(|b| b == "AlarmResponse")
                        || self.ai_brains[&entity].sensors.iter().any(|s| {
                            s == "EnemyAlarm"
                                || s == "HearFriendlyBarks"
                                || s == "SeeSpatterMelee"
                                || s == "SeeSpatterRanged"
                        });
                    let alarm_dist = self
                        .runtime_settings
                        .get("SENS_EnemyAlarm_Default_AlarmDistance")
                        .and_then(|v| super::config_value::decimal_float(v).ok())
                        .filter(|v| v.is_finite() && *v > 0.0)
                        .unwrap_or(18.0);
                    let expiry = alarm_time + profile.memory.max(4.0);
                    if responds
                        && self.animation_time < expiry
                        && super::physics::length(super::physics::sub(alarm_pos, source))
                            <= alarm_dist
                    {
                        self.combat_ai
                            .last_seen
                            .insert(entity, (alarm_pos, expiry));
                    }
                }
            }
            let remembered = self
                .combat_ai
                .last_seen
                .get(&entity)
                .map(|&(position, _)| position);
            let ally_combat = (status == 1 && !dead && !paused)
                .then(|| self.nearest_hostile_for_ally(entity, source))
                .flatten();
            let tv_distraction =
                (status != 1 && !dead && !paused && self.boss_kind(entity).is_none())
                    .then(|| self.nearby_tv_sketch(source))
                    .flatten();

            let hostile = (can_attack
                && tv_distraction.is_none()
                && (remembered.is_some()
                    || previous_target == Some(player)
                        && self.combat_ai.attacking.contains_key(&entity)))
                || ally_combat.is_some();
            let combat_target_entity = ally_combat.map(|(id, _)| id).unwrap_or(player);
            self.ai_brains.get_mut(&entity).unwrap().combat_target =
                hostile.then_some(combat_target_entity);
            if hostile && previous_target != Some(combat_target_entity) {
                if combat_target_entity == player {
                    self.emit_entity_output(entity, "OnPlayerSighted", player);
                }
                self.emit_entity_output(entity, "OnEnterCombat", combat_target_entity);
                self.prepare_cannon_weapons(entity)?;
            } else if !hostile && previous_target.is_some() && !exposed {
                self.emit_entity_output(entity, "OnExitCombat", previous_target.unwrap());
            }
            let patrol_target = (!hostile && tv_distraction.is_none())
                .then(|| self.combat_ai.patrol.get(&entity).copied())
                .flatten()
                .filter(|&id| id < self.entities.len() && !self.removed_entities.contains(&id));
            let target = if let Some((ally_foe, _)) = ally_combat {
                ally_foe
            } else {
                patrol_target.unwrap_or(player)
            };
            let destination: [f32; 3] = if let Some((_, ally_foe_pos)) = ally_combat {
                ally_foe_pos
            } else if let Some(tv_pos) = tv_distraction {
                tv_pos
            } else if hostile {
                remembered.unwrap_or(player_position)
            } else if returning && patrol_target.is_none() {
                home
            } else {
                self.entities[target].transform[12..15].try_into()?
            };
            let dx = destination[0] - source[0];
            let dz = destination[2] - source[2];
            let distance = dx.hypot(dz);
            let ai_type = self.ai_brains[&entity].ai_type.to_ascii_lowercase();
            let family = ai_type.split([':', '_']).next().unwrap_or(&ai_type);
            let melee_spatter = family == "spattermelee" || family == "playingcard";
            let ranged_only = family.contains("ranged") || family.contains("sweeper");
            let stationary = stationary || family == "kamikazeblotlingstationary";
            let spatter = family.starts_with("spatter")
                || family.contains("slobber")
                || family.contains("sweeper")
                || family.contains("fodder")
                || family == "playingcard";
            let sees_combat_target = sees_player || ally_combat.is_some();
            let kamikaze = ai_type.contains("kamikaze")
                && self.entities[entity]
                    .components
                    .iter()
                    .any(|c| c.class_name == "ExplodeComponent")
                && self.authored_havok.has_event(entity, "EVENT_Start_Explode");
            if kamikaze
                && sees_combat_target
                && distance <= kamikaze_reach
                && (destination[1] - source[1]).abs() < 1.5
                && !self.combat_ai.detonations.contains_key(&entity)
                && self.ai_line_of_sight_clear(shape, source, destination, target)?
            {
                self.authored_havok.send_event(entity, "EVENT_Start_Explode")?;
                self.combat_ai.detonations.insert(entity, false);
            }
            if let Some(&done) = self.combat_ai.detonations.get(&entity) {
                if !done
                    && self
                        .authored_havok
                        .active_state_clip_finished(entity, "Explode_Default")
                {
                    self.finish_explode_detonation(entity)?;
                }
                self.collision
                    .set_simulation_velocity(shape, [0., pose.linear[1], 0.])?;
                continue;
            }
            let follows_mickey = status == 1
                && ally_combat.is_none()
                && !stationary
                && patrol_target.is_none()
                && spatter
                && player_distance < 18.;
            let attack_expired = self
                .combat_ai
                .attacking
                .get(&entity)
                .is_some_and(|attack| self.animation_time >= attack.abort_at);
            if paused || dead || !hostile || attack_expired {
                if self.combat_ai.attacking.remove(&entity).is_some()
                    && !dead
                    && !exposed
                    && self.authored_havok.contains(entity)
                {
                    self.authored_havok
                        .send_event(entity, "EVENT_ForceNormalIdle")?;
                }
            }
            let mut charge_motion = None;
            if let Some(attack) = self.combat_ai.attacking.get_mut(&entity) {
                if let Some(charge) = &mut attack.charge {
                    if attack.phase == AttackPhase::Windup
                        && ["ChargeAttack_WindupIdle", "ChargeAttack_WindupIdle00"]
                            .iter()
                            .any(|name| {
                                self.authored_havok
                                    .active_state_time(entity, name)
                                    .is_some_and(|time| time >= attack.windup_idle)
                            })
                    {
                        charge.direction = [dx / distance.max(0.001), dz / distance.max(0.001)];
                        charge.origin = source;
                        charge.started = self.animation_time;
                        attack.phase = AttackPhase::Striking;
                        self.authored_havok
                            .send_event(entity, "EVENT_Finish_AttackChargeWindup")?;
                    }
                    if attack.phase == AttackPhase::Striking {
                        if !attack.contact_open {
                            attack.contact_open = self
                                .authored_havok
                                .active_state_time(entity, "ChargeAttack_Attack")
                                .is_some()
                                || self
                                    .authored_havok
                                    .active_state_time(entity, "ChargeAttack_Spin00")
                                    .is_some();
                            self.combat_ai.charge_rolls += u64::from(attack.contact_open);
                        }
                        if attack.contact_open {
                            let progress = (source[0] - charge.origin[0]) * charge.direction[0]
                                + (source[2] - charge.origin[2]) * charge.direction[1];
                            if progress - charge.progress < 0.01 {
                                charge.stopped += delta;
                            } else {
                                charge.stopped = 0.;
                            }
                            charge.progress = progress;
                            if attack.hit
                                || progress >= charge.distance
                                || charge.stopped > charge.blocked_time
                            {
                                attack.phase = AttackPhase::Recovery;
                                self.combat_ai.charge_recoveries += 1;
                                attack.contact_open = false;
                                self.authored_havok
                                    .send_event(entity, "EVENT_Finish_AttackCharge")?;
                            } else {
                                let elapsed = self.animation_time - charge.started;
                                let amount = if charge.ramp_time > 0. {
                                    (elapsed / charge.ramp_time).min(1.)
                                } else {
                                    1.
                                };
                                let speed = charge.move_speed
                                    + (charge.top_speed - charge.move_speed) * amount;
                                charge_motion = Some((charge.direction, speed));
                            }
                        }
                    }
                }
            }
            let attacking = self.combat_ai.attacking.contains_key(&entity);
            let walk_attack = family == "beetleworxcrawler"
                && self.authored_havok.has_event(entity, "EVENT_WalkAttack_Start");
            if self.advance_boss_controller(
                entity,
                paused,
                dead,
                shape,
                source,
                player_position,
                delta,
            )? {
                continue;
            }
            if self.advance_blob_vacuum(
                entity,
                sees_player && !attacking,
                paused || dead,
                shape,
                source,
                player_position,
                facing,
            )? {
                self.collision
                    .set_simulation_velocity(shape, [0., pose.linear[1], 0.])?;
                self.authored_havok
                    .write_native_variable(entity, "VAR_Forward_Speed", 0)?;
                continue;
            }
            let mut selected = None;
            if sees_combat_target
                && !attacking
                && self.authored_havok.contains(entity)
                && self.prepare_child_slots(entity)?
            {
                let reach = if melee_spatter {
                    melee_radius
                } else {
                    f32::INFINITY
                };
                if (destination[1] - source[1]).abs() < 1.5
                    && (walk_attack
                        || self
                            .authored_havok
                            .has_event(entity, "EVENT_Start_AttackMelee"))
                {
                    selected = self
                        .select_combat_weapon(entity, distance, reach, WeaponKind::Melee)
                        .map(|v| (v, WeaponKind::Melee));
                }
                if selected.is_none()
                    && self
                        .authored_havok
                        .has_event(entity, "EVENT_Start_AttackRanged")
                {
                    selected = self
                        .select_combat_weapon(entity, distance, f32::INFINITY, WeaponKind::Ranged)
                        .map(|v| (v, WeaponKind::Ranged));
                }
                if selected.is_none()
                    && distance > 0.001
                    && (destination[1] - source[1]).abs() < 1.5
                    && self
                        .authored_havok
                        .has_event(entity, "EVENT_Start_AttackCharge")
                    && self
                        .authored_havok
                        .has_event(entity, "EVENT_Finish_AttackChargeWindup")
                {
                    selected = self
                        .select_combat_weapon(entity, distance, f32::INFINITY, WeaponKind::Charge)
                        .map(|v| (v, WeaponKind::Charge));
                }
            }
            let target_heading = (distance > 0.001).then(|| [dx / distance, dz / distance]);
            let facing_target = target_heading
                .is_some_and(|heading| facing[0] * heading[0] + facing[1] * heading[1] >= 0.9);
            let wants_kite = hostile
                && ranged_only
                && !paused
                && !dead
                && !attacking
                && distance < 3.2
                && distance > 0.05;
            let slot_busy = selected.is_some_and(|(_, kind)| {
                let ranged = kind == WeaponKind::Ranged;
                self.uses_attack_slot(entity)
                    && self
                        .combat_ai
                        .attacking
                        .values()
                        .filter(|a| a.uses_slot && a.ranged_target.is_some() == ranged)
                        .count()
                        >= if ranged { ranged_slots } else { melee_slots }
            });
            let wants_strafe = hostile
                && slot_busy
                && !stationary
                && !paused
                && !dead
                && !attacking
                && distance > 0.5
                && distance < 5.0;
            let wants_move = !paused
                && (!stationary || patrol_target.is_some())
                && self
                    .npc_relocations
                    .get(&entity)
                    .is_none_or(|s| s.input_flags & 2 != 0)
                && !dead
                && !attacking
                && (selected.is_none() || wants_strafe)
                && (patrol_target.is_some()
                    || hostile
                    || follows_mickey
                    || returning
                    || tv_distraction.is_some())
                && (wants_kite
                    || wants_strafe
                    || distance
                        > if tv_distraction.is_some() {
                            2.2
                        } else if follows_mickey {
                            friendly_distance
                        } else if !hostile {
                            0.25
                        } else if melee_spatter {
                            0.55
                        } else {
                            1.3
                        });
            let direction = if let Some((direction, _)) = charge_motion {
                direction
            } else if wants_kite {
                let away = [
                    source[0] - dx / distance * 3.0,
                    source[1],
                    source[2] - dz / distance * 3.0,
                ];
                self.steer_ai_route(entity, shape, source, away, false)?
            } else if wants_strafe {
                let sign = if entity % 2 == 0 { 1.0 } else { -1.0 };
                let tx = -dz / distance * sign;
                let tz = dx / distance * sign;
                let orbit_pt = [source[0] + tx * 2.0, source[1], source[2] + tz * 2.0];
                self.steer_ai_route(entity, shape, source, orbit_pt, false)?
            } else if wants_move {
                let mut dir = self.steer_ai_route(entity, shape, source, destination, false)?;
                if hostile && dir != [0.; 2] {
                    let sep = Self::enemy_separation(entity, source, &ai_positions);
                    let bx = dir[0] + sep[0] * 0.45;
                    let bz = dir[1] + sep[1] * 0.45;
                    let blen = bx.hypot(bz);
                    if blen > 0.01 {
                        dir = [bx / blen, bz / blen];
                    }
                }
                dir
            } else {
                [0.; 2]
            };
            self.combat_ai.decisions.insert(
                entity,
                Decision {
                    pause_reason,
                    dead,
                    hostile,
                    in_range,
                    movement_requested: wants_move || charge_motion.is_some(),
                    scripted_patrol: patrol_target.is_some(),
                    target,
                    distance,
                    source,
                    destination,
                    direction,
                    navigation_floor,
                    navigation_position,
                },
            );
            let follows_route = wants_move && direction != [0.; 2];
            let desired =
                if wants_strafe || wants_kite || tv_distraction.is_some() && !follows_route {
                    target_heading
                } else if follows_route || charge_motion.is_some() {
                    Some(direction)
                } else if selected.is_some()
                    || self
                        .combat_ai
                        .attacking
                        .get(&entity)
                        .is_some_and(|attack| attack.phase == AttackPhase::Windup)
                {
                    target_heading
                } else {
                    None
                };
            let requested_speed = if let Some((_, speed)) = charge_motion {
                speed
            } else if follows_route {
                let patrol_speed = patrol_target.and_then(|_| {
                    self.entities[entity]
                        .components
                        .iter()
                        .find(|component| component.class_name == "BasicAIControllerComponent")?
                        .properties
                        .iter()
                        .find(|property| property.name == "PatrolSpeed")?
                        .value
                        .as_f64()
                        .map(|speed| speed as f32)
                });
                patrol_speed.unwrap_or_else(|| {
                    if wants_strafe || wants_kite {
                        melee_walk * 0.75
                    } else if tv_distraction.is_some() {
                        melee_walk
                    } else if kamikaze && hostile {
                        kamikaze_speed
                    } else if follows_mickey {
                        melee_walk.min((distance - friendly_distance) * 2.)
                    } else if melee_spatter {
                        if hostile {
                            melee_chase
                        } else {
                            melee_walk
                        }
                    } else if distance > 3. {
                        3.
                    } else {
                        2.
                    }
                })
            } else {
                0.
            };
            let disallow_moving_turns = self
                .ai_brains
                .get(&entity)
                .is_some_and(|b| b.disallow_moving_turns);
            let speed = if hostile && follows_route {
                let alignment = facing[0] * direction[0] + facing[1] * direction[1];
                if disallow_moving_turns && alignment < 0.85 {
                    0.0
                } else {
                    let projected =
                        (pose.linear[0] * direction[0] + pose.linear[2] * direction[1]).max(0.);
                    let acceleration = self.entities[entity]
                        .components
                        .iter()
                        .find(|c| c.class_name == "BasicMotionControllerComponent")
                        .and_then(|c| {
                            c.properties
                                .iter()
                                .find(|p| p.name == "GroundControlAccel")
                        })
                        .and_then(|p| p.value.as_f64())
                        .filter(|v| *v > 0. && v.is_finite())
                        .map_or(16., |v| v as f32);
                    let corner_speed = requested_speed * ((alignment - 0.5) * 2.).clamp(0., 1.);
                    (projected + acceleration * delta).min(corner_speed)
                }
            } else if disallow_moving_turns && follows_route {
                let alignment = facing[0] * direction[0] + facing[1] * direction[1];
                if alignment < 0.85 {
                    0.0
                } else {
                    requested_speed
                }
            } else {
                requested_speed
            };
            let moving = speed > 0.05;
            if self.entities[entity]
                .components
                .iter()
                .any(|c| c.class_name == "BasicAIControllerComponent")
            {
                if let Some(heading) = desired {
                    self.publish_npc_ai_facing(entity, [heading[0], 0., heading[1]])?;
                }
                self.set_npc_ai_speed(entity, false, speed)?;
            }
            if self.basic_motion_suspended(entity) != Some(true) {
                self.collision.set_simulation_velocity(
                    shape,
                    [direction[0] * speed, pose.linear[1], direction[1] * speed],
                )?;
            }
            let mut turn_speed = 0.;
            if moving {
                self.combat_ai.movement_updates += 1;
            }
            if let Some(desired) = desired {
                let yaw = (-desired[0]).atan2(desired[1]);
                let current = (-facing[0]).atan2(facing[1]);
                let rate = self
                    .npc_relocations
                    .get(&entity)
                    .and_then(|rec| {
                        let bits = if moving {
                            rec.turn_rates.moving
                        } else {
                            rec.turn_rates.stationary
                        };
                        bits.map(f32::from_bits)
                    })
                    .unwrap_or(std::f32::consts::TAU);
                anyhow::ensure!(
                    rate.is_finite() && rate >= 0.,
                    "NPC angular solver requires validation for negative/nonfinite turn rates"
                );
                let step = super::physics::facing_delta(current, yaw, rate, delta);
                turn_speed = step / delta.max(0.00001);
                if step.abs() > 0.0001 {
                    let (s, c) = (current + step).sin_cos();
                    let transform = super::native_hk_transform::from_entity(
                        [c, 0., -s, 0., 1., 0., s, 0., c],
                        source,
                    );
                    self.warp_character_body(entity, transform)?;
                }
            }
            if self.authored_havok.contains(entity) {
                let authored_max_speed = self.entities[entity]
                    .components
                    .iter()
                    .find(|c| c.class_name == "BasicMotionControllerComponent")
                    .and_then(|c| c.properties.iter().find(|p| p.name == "Max Move Speed"))
                    .and_then(|p| p.value.as_f64())
                    .map(|v| v as f32)
                    .filter(|v| v.is_finite() && *v > 0.0);
                let brain_attack = self.ai_brains.get(&entity).map_or(0.0, |b| b.attack_speed);
                let berserk_mult = if status == 1
                    && self.ai_brains.get(&entity).is_some_and(|b| {
                        b.behaviors
                            .iter()
                            .any(|n| n == "BeetleworxCannonBerserk")
                    }) {
                    1.5
                } else {
                    1.0
                };
                let authored_attack_speed = if brain_attack > 0.0 {
                    brain_attack
                } else {
                    1.0
                } * berserk_mult
                    * self.nearby_watch_slowdown(entity, source);
                let (walk_ref, run_ref) = self
                    .authored_havok
                    .locomotion_attributes(entity)
                    .unwrap_or_else(|| {
                        let run = authored_max_speed.unwrap_or(if melee_spatter {
                            melee_chase
                        } else {
                            3.
                        });
                        let walk = if melee_spatter {
                            melee_walk
                        } else {
                            (run * 0.6).max(0.5)
                        };
                        (walk, run)
                    });
                let run_reference = if melee_spatter {
                    melee_chase.max(run_ref)
                } else {
                    run_ref
                };
                let normalized_speed = (speed / run_reference.max(f32::EPSILON)).clamp(0., 1.);
                for (name, value) in [
                    ("VAR_Normalized_Forward_Speed", normalized_speed),
                    ("VAR_Forward_Speed", speed),
                    ("VAR_Scaled_Run_Speed", speed / run_ref.max(f32::EPSILON)),
                    ("VAR_Scaled_Walk_Speed", speed / walk_ref.max(f32::EPSILON)),
                    ("VAR_Turn_Speed", turn_speed),
                    ("VAR_Attack_Speed", authored_attack_speed),
                ] {
                    self.authored_havok
                        .write_native_variable(entity, name, value.to_bits())?;
                }
                self.authored_havok.write_native_variable(
                    entity,
                    "VAR_Run_Type",
                    u32::from(hostile),
                )?;
                let previous = self.combat_ai.moving.insert(entity, moving);
                if previous != Some(moving) && charge_motion.is_none() {
                    let event = if moving {
                        "EVENT_Start_Walking_On_Ground"
                    } else {
                        "EVENT_Stop_Walking_On_Ground"
                    };
                    let _ = self.authored_havok.send_event(entity, event);
                }
            }
            if self.combat_ai.attacking.contains_key(&entity) {
                self.advance_running_weapon(entity)?;
            } else if let Some(((weapon, windup), kind)) = selected {
                if !facing_target
                    || self.animation_time
                        < self.combat_ai.attack_at.get(&entity).copied().unwrap_or(0.)
                {
                    continue;
                }
                if !self.ai_line_of_sight_clear(shape, source, destination, target)? {
                    continue;
                }
                let uses_slot = self.uses_attack_slot(entity);
                let ranged = kind == WeaponKind::Ranged;
                if uses_slot
                    && self
                        .combat_ai
                        .attacking
                        .values()
                        .filter(|attack| {
                            attack.uses_slot && attack.ranged_target.is_some() == ranged
                        })
                        .count()
                        >= if ranged { ranged_slots } else { melee_slots }
                {
                    continue;
                }
                let weapon_component = self.entities[weapon]
                    .components
                    .iter_mut()
                    .find(|component| component.class_name == "WeaponComponent")
                    .context("Selected attack has no weapon component")?;
                let variant = weapon_component
                    .properties
                    .iter()
                    .find(|p| p.name == "WeaponAnimationVariable")
                    .and_then(|p| p.value.as_i64())
                    .unwrap_or(0);
                let min_refire = weapon_component
                    .properties
                    .iter()
                    .find(|p| p.name == "WeaponMinRefireTime")
                    .and_then(|p| p.value.as_f64())
                    .unwrap_or(0.) as f32;
                let max_refire = weapon_component
                    .properties
                    .iter()
                    .find(|p| p.name == "WeaponMaxRefireTime")
                    .and_then(|p| p.value.as_f64())
                    .unwrap_or(0.) as f32;
                let attack_cooldown = if max_refire > min_refire {
                    let frac = (self.game_random.draw() as f32) / 32767.0;
                    min_refire + (max_refire - min_refire) * frac
                } else if min_refire > 0.0 {
                    min_refire
                } else {
                    1.0
                };
                if let Some(shots) = weapon_component
                    .properties
                    .iter_mut()
                    .find(|p| p.name == "WeaponShots")
                {
                    if let Some(remaining) =
                        shots.value.as_i64().filter(|&remaining| remaining > 0)
                    {
                        shots.value = serde_json::json!(remaining - 1);
                    }
                }
                self.authored_havok
                    .write_native_variable(entity, "VAR_Attack_Type", variant as u32)?;
                self.combat_ai
                    .attack_at
                    .insert(entity, self.animation_time + attack_cooldown);
                let (charge, windup) = if kind == WeaponKind::Charge {
                    let (charge, windup) = match self.resolve_charge_weapon(entity, weapon, windup)
                    {
                        Ok(values) => values,
                        Err(error) => {
                            let reason =
                                format!("Charge weapon {}: {error:#}", self.entities[weapon].name);
                            if !self.combat_ai.diagnostics.contains(&reason) {
                                self.combat_ai.diagnostics.push(reason);
                            }
                            continue;
                        }
                    };
                    (Some(charge), windup)
                } else {
                    (None, windup.max(0.))
                };
                let walk_attack = kind == WeaponKind::Melee && walk_attack;
                self.combat_ai.attacking.insert(
                    entity,
                    Attack {
                        windup_end: None,
                        windup_idle: windup,
                        weapon,
                        ranged_target: (kind == WeaponKind::Ranged).then_some(target),
                        charge,
                        ranged_aim: None,
                        uses_slot,
                        walk_attack,
                        abort_at: self.animation_time + 8. + windup,
                        phase: if walk_attack {
                            AttackPhase::AwaitStrike
                        } else {
                            AttackPhase::Windup
                        },
                        contact_open: false,
                        hit: false,
                    },
                );
                let event = match kind {
                    WeaponKind::Melee if walk_attack => "EVENT_WalkAttack_Start",
                    WeaponKind::Melee => "EVENT_Start_AttackMelee",
                    WeaponKind::Ranged => "EVENT_Start_AttackRanged",
                    WeaponKind::Charge => {
                        self.combat_ai.charge_windups += 1;
                        "EVENT_Start_AttackCharge"
                    }
                };
                self.authored_havok.send_event(entity, event)?;
            }
        }
        Ok(())
    }
}

#[cfg(any(test, debug_assertions))]
pub(in crate::blotworx) mod tests {
    use super::*;
    use anyhow::{ensure, Context};

    #[test]
    #[ignore = "requires original EM1 files in BLOTWORX_TEST_DATA"]
    fn scripted_patrol_is_not_rejected_by_combat_perception_range() -> Result<()> {
        let root = std::env::var_os("BLOTWORX_TEST_DATA").context("Set BLOTWORX_TEST_DATA")?;
        let mut world = super::super::assets::load(
            std::path::Path::new(&root),
            "Levels/GV_ZoneA_Start.level",
            &egui::Context::default(),
        )?;
        while world.cutscene_input.count != 0 {
            world.run_callback_fixture("UnrestrictCutSceneInput()")?;
        }
        world.run_callback_fixture(
            "UnpauseAllAI(); AIController_SetDisabled('gremlinvillage_zonea.SpatterMelee 02',false); EnableMotion('gremlinvillage_zonea.SpatterMelee 02')",
        )?;
        let entity = world
            .scripts
            .resolve_name("gremlinvillage_zonea.SpatterMelee 02")
            .context("Original Spatter missing")?;
        assert!(world.uses_authored_combat(entity));
        let patrol_slot = world.ai_brains[&entity].patrol.keys().copied().next().unwrap();
        let initial_target = world.ai_brains[&entity].patrol[&patrol_slot].target;
        world.run_callback_fixture(
            "SetNextPatrolNode('gremlinvillage_zonea.SpatterMelee 02','gremlinvillage_zonea.SpatterMelee 01')",
        )?;
        assert_eq!(world.ai_brains[&entity].patrol[&patrol_slot].target, initial_target);
        let source = world.entities[entity].transform;
        let target = world.entities.iter().position(|target| {
            let dx = target.transform[12] - source[12];
            let dz = target.transform[14] - source[14];
            dx * dx + dz * dz > 18. * 18.
                && target.components.iter().any(|c| c.class_name == "PatrolNodeComponent")
        }).context("Original distant PatrolNode missing")?;
        let name = world.entities[target].name.clone();
        world.run_callback_fixture(&format!(
            "SetNextPatrolNode('gremlinvillage_zonea.SpatterMelee 02',{name:?}); RestrictCutSceneInput()",
        ))?;
        world.advance_combat_ai(super::super::STEP)?;
        world.advance_npc_behaviors(super::super::STEP)?;
        let brain = &world.ai_brains[&entity];
        assert_eq!(brain.patrol[&patrol_slot].target, Some(target));
        assert_eq!(brain.selector.current, Some(patrol_slot));
        assert!(world.cutscene_input.restricted);
        assert!(world.combat_ai.facts[&entity].target.is_none());
        assert!(!world.combat_ai.decisions.contains_key(&entity));
        world.run_callback_fixture("ClearNextPatrolNode('gremlinvillage_zonea.SpatterMelee 02')")?;
        world.advance_npc_behaviors(super::super::STEP)?;
        assert!(world.ai_brains[&entity].patrol[&patrol_slot].target.is_none());
        assert_ne!(world.ai_brains[&entity].selector.current, Some(patrol_slot));
        Ok(())
    }

    #[test]
    #[ignore = "requires original EM1 files in BLOTWORX_TEST_DATA"]
    fn inactive_scene_does_not_steer_or_animate_retained_characters() -> Result<()> {
        let root = std::env::var_os("BLOTWORX_TEST_DATA").context("Set BLOTWORX_TEST_DATA")?;
        let mut world = super::super::assets::load(
            std::path::Path::new(&root),
            "Levels/GV_ZoneA_Start.level",
            &egui::Context::default(),
        )?;
        let entity = world
            .scripts
            .resolve_name("gremlinvillage_zonea.SpatterMelee 02")
            .context("Original Spatter missing")?;
        let shape = world.character_physics[&entity]
            .as_ref()
            .map_err(|e| anyhow::anyhow!("{e}"))?
            .shape;
        ensure!(
            !world.hidden_entities.contains(&entity),
            "Fixture must exercise scene activation independently of hiding"
        );
        let scene = world.entities[entity].scene.clone();
        ensure!(
            world.entity_scene_active(entity),
            "Fixture scene was not active"
        );
        world.scene_resources.deactivated(&scene);
        world.combat_ai.facts.remove(&entity);
        world.combat_ai.moving.remove(&entity);
        world
            .collision
            .set_simulation_velocity(shape, [0.25, -0.5, 0.75])?;
        let before = world.collision.simulation_pose(shape)?;
        world.advance_npc_behaviors(super::super::STEP)?;
        ensure!(
            !world.combat_ai.facts.contains_key(&entity),
            "Inactive NPC received steering/attack updates"
        );
        ensure!(
            !world.combat_ai.moving.contains_key(&entity),
            "Inactive NPC received a locomotion animation request"
        );
        let after = world.collision.simulation_pose(shape)?;
        ensure!(
            after.linear == before.linear && after.position == before.position,
            "Inactive NPC's retained physics state changed"
        );
        world.scene_resources.published(&scene);
        world.advance_npc_behaviors(super::super::STEP)?;
        ensure!(
            world.combat_ai.facts.contains_key(&entity),
            "Reactivated NPC did not resume updates"
        );
        Ok(())
    }

    #[cfg_attr(test, test)]
    #[cfg_attr(test, ignore = "requires original EM1 files in BLOTWORX_TEST_DATA")]
    pub(in crate::blotworx) fn original_steam_callback_pushes_live_player_toward_its_marker_without_damage(
    ) -> Result<()> {
        use super::super::{
            controller::{Controller, Input, TickPhase},
            knockback,
        };
        let root = std::env::var_os("BLOTWORX_TEST_DATA").context("Set BLOTWORX_TEST_DATA")?;
        let mut world = super::super::assets::load(
            std::path::Path::new(&root),
            "Levels/GV_ZoneA_Start.level",
            &egui::Context::default(),
        )?;
        world.advance_models(0.)?;
        world.attach_player_body()?;
        let mut player = world.take_startup_player();
        player.position = [55.545353, 0.0424811, 15.26334];
        player.previous = player.position;
        world.entities[world.player_entity].set_controller_pose(player.position, player.yaw);
        player.prepare_input_step(
            &world.collision,
            [0.; 2],
            [0., 0., 1.],
            false,
            super::super::STEP,
        );
        let before_velocity = player.velocity;
        let marker = world
            .scripts
            .resolve_name("gremlinvillage_zonea.PositionMarker 09")
            .context("Steam direction marker missing")?;
        let marker_position = world.entities[marker].transform[12..15].try_into()?;
        let direction =
            super::super::script_stimulus::direction(player.position, marker_position, 0.)?
                .unwrap();
        let initial = player.position;
        let health = world.runtime_health[&world.player_entity].health;
        world.with_live_player(&mut player, |world| {
            world.run_callback_fixture("GV_ZoneA_KnockBackTest()")
        })?;
        assert_eq!(
            player.velocity, before_velocity,
            "Stimulus callback bypassed the native phase0/1 launch schedule"
        );
        let runtime = world
            .player_knockback
            .as_ref()
            .context("Steam callback did not admit native knockback")?;
        assert!(runtime.state.active && player.native_knockback);
        assert_eq!(
            runtime.state.launch_velocity,
            knockback::launch(direction, 667., &runtime.settings)?
        );
        assert!(
            (super::super::physics::length([
                runtime.state.launch_velocity[0],
                0.,
                runtime.state.launch_velocity[2]
            ]) - 12.)
                .abs()
                < 0.00001,
            "Original player cap 1.2 did not produce native 12 m/s horizontal launch"
        );
        assert_eq!(
            player.position, initial,
            "Knockback must not teleport the player"
        );
        assert_eq!(
            world.runtime_health[&world.player_entity].health, health,
            "Knockback was treated as damage"
        );
        let admissions = world.player_knockback.as_ref().unwrap().state.admissions;
        world.with_live_player(&mut player, |world| {
            world.run_callback_fixture(
                "StimulusEntityWithAliasInEntityDirectionInRadius('gremlinvillage_zonea.Trigger 10', ST_KNOCKBACK, 667, 0.00001, GetPlayer(), 'gremlinvillage_zonea.PositionMarker 09', '')",
            )
        })?;
        assert_eq!(
            world.player_knockback.as_ref().unwrap().state.admissions,
            admissions,
            "Out-of-radius directional stimulus was delivered"
        );
        let mut preview = super::super::authored_preview::Preview::new(&mut world)?;
        let mut controller = Controller::new(player);
        let mut clips = std::collections::BTreeSet::new();
        let mut timeline = Vec::new();
        let mut last_phase = None;
        let mut maximum_distance = 0f32;
        for _ in 0..360 {
            world.frame_clock.publish(true, true);
            controller.advance_with_tick_phases(
                &mut world,
                |w| &w.collision,
                1. / 30.,
                true,
                Input::default(),
                |phase, player, tick, _, _, world| -> Result<()> {
                    if phase == TickPhase::BeforeMovement {
                        world.prepare_scene_motion(super::super::STEP)?;
                        world.publish_player_ground_record(player)?;
                        world.advance_player_knockback(player, super::super::STEP)?;
                    }
                    if phase == TickPhase::SimulatePhysics {
                        world.advance_player_physics(player, super::super::STEP)?;
                    }
                    if phase == TickPhase::AfterMovement {
                        world.player_controller_tick(&mut preview, player)?;
                        let frames = std::mem::take(&mut preview.playback.emitted_frames);
                        world.with_live_player(player, |world| {
                            world.export_player_animation_frames(frames)
                        })?;
                        world.synchronize_player_knockback(player);
                        for node in &world.player_graph.plan.nodes {
                            if let Some(clip) = world.player_graph.state.clips.get(&node.object) {
                                clips.insert(clip.settings.animation_name.clone());
                            }
                        }
                        let state = world.player_knockback.as_ref().unwrap().state.clone();
                        let now = (state.phase, state.active);
                        if Some(now) != last_phase {
                            timeline.push(serde_json::json!({
                                "tick": tick,
                                "state": state,
                                "position": player.position,
                                "velocity": player.velocity,
                                "support": player.support_state.map(|s| s as u32),
                            }));
                            last_phase = Some(now);
                        }
                    }
                    Ok(())
                },
            )?;
            maximum_distance = maximum_distance.max(super::super::physics::length(
                super::super::physics::sub(controller.player.position, initial),
            ));
            if world.player_knockback.as_ref().unwrap().state.recoveries > 0 {
                break;
            }
        }
        let state = &world.player_knockback.as_ref().unwrap().state;
        std::fs::write(
            "target/player-knockback-gameplay-validation.json",
            serde_json::to_vec_pretty(&serde_json::json!({
                "ticks": controller.ticks,
                "state": state,
                "timeline": timeline,
                "clips": clips,
                "maximum_distance": maximum_distance,
                "respawns": controller.player.respawns,
                "health_before": health,
                "health_after": world.runtime_health[&world.player_entity].health,
            }))?,
        )?;
        anyhow::ensure!(
            state.recoveries == 1 && !controller.player.native_knockback,
            "Original get-up animation did not release native motion 10"
        );
        anyhow::ensure!(
            controller.player.respawns == 0,
            "Knockback fixture fell out of the authored level"
        );
        anyhow::ensure!(
            maximum_distance > 0.5,
            "Native knockback did not move its shared character body"
        );
        anyhow::ensure!(
            clips
                .iter()
                .any(|clip| clip.to_ascii_lowercase().contains("knockback")),
            "Original knockback clip was not played"
        );
        anyhow::ensure!(
            clips
                .iter()
                .any(|clip| clip.eq_ignore_ascii_case("Mickey_GetUp.hkx")),
            "Original get-up clip was not played"
        );
        assert_eq!(
            world.runtime_health[&world.player_entity].health, health,
            "Knockback alone subtracted health"
        );
        assert_eq!(
            world
                .collision
                .simulation_pose(world.player_physics.as_ref().unwrap().shape)?
                .position,
            controller.player.position
        );
        Ok(())
    }
}
