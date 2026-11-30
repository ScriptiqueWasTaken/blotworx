//! Native `AIBrainComponent` / `Toplevel Brain` selector & NPC behavior task runtime
//! (`REL 0x195e00..0x199600`, `BEH_NPCPuddle` `REL 0x068df0..0x0691f0`,
//! `BEH_Patrol` `REL 0x1ac700..0x1ad200`, `BEH_ScriptedMove` `REL 0x1aee00..0x1af800`,
//! `BEH_Conversation` `REL 0x1a5100..0x1a5e00`, `BEH_Wander` `REL 0x1b31e0..0x1b3a00`,
//! `BEH_WatchAttraction` `REL 0x1b46fc..0x1b4d00`, and `BEH_NPCNoticeMickey`).

use super::{
    ai_selection::{self, Lifecycle, Selector},
    ai_task_runtime::Context,
    assets::World,
    combat_ai_runtime::CombatTransition,
};
use anyhow::{ensure, Context as _, Result};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default, serde::Serialize)]
pub struct State {
    pub disabled: bool,
    pub actors: BTreeSet<usize>,
    moves: BTreeMap<usize, Move>,
    patrol_wait: BTreeMap<usize, (usize, f32)>,
    wander: BTreeMap<usize, Wander>,
    alarm_response: BTreeMap<usize, AlarmResponse>,
    alarm_last_response: BTreeMap<usize, f32>,
    cooldown: BTreeMap<usize, Cooldown>,
    moving: BTreeMap<usize, bool>,
    #[serde(skip)]
    reactions: BTreeMap<usize, (bool, f32)>,
    #[serde(skip)]
    next_fidget: BTreeMap<usize, f32>,
    #[serde(skip)]
    pub(super) puddled: BTreeSet<usize>,
    pub updates: u64,
    pub selections: u64,
    pub errors: Vec<String>,
    #[serde(skip)]
    delta: f32,
}

#[derive(Clone, Copy, serde::Serialize)]
struct Move {
    destination: [f32; 3],
    radius: f32,
    turn: bool,
    speed: Option<f32>,
}

#[derive(Clone, Copy, serde::Serialize)]
enum WanderPhase {
    Start,
    Traveling { movement: Move, until: f32 },
    Stop,
    Idle { until: f32 },
}

#[derive(Clone, Copy, serde::Serialize)]
struct Wander {
    phase: WanderPhase,
    long_idle_since: f32,
}

#[derive(Clone, Copy, serde::Serialize)]
struct AlarmResponse {
    movement: Move,
    start_after: f32,
}

#[derive(Clone, Copy, serde::Serialize)]
enum Cooldown {
    Enter,
    Leave,
    FindGraphExit,
    GoToGraphExit(Move),
    Frustrated { until: f32 },
    TransitionDone(u8),
}

impl State {
    pub(super) fn wander_mode(&self, owner: usize) -> Option<u8> {
        Some(match self.wander.get(&owner)?.phase {
            WanderPhase::Start => 1,
            WanderPhase::Traveling { .. } => 2,
            WanderPhase::Stop => 3,
            WanderPhase::Idle { .. } => 4,
        })
    }

    pub(super) fn cooldown_mode(&self, owner: usize) -> Option<u8> {
        Some(match self.cooldown.get(&owner)? {
            Cooldown::Enter => 1,
            Cooldown::Leave => 2,
            Cooldown::FindGraphExit => 3,
            Cooldown::GoToGraphExit(_) => 4,
            Cooldown::Frustrated { .. } => 5,
            Cooldown::TransitionDone(mode) => *mode,
        })
    }

    pub fn retire(&mut self, owner: usize) {
        self.actors.remove(&owner);
        self.moves.remove(&owner);
        self.patrol_wait.remove(&owner);
        self.wander.remove(&owner);
        self.alarm_response.remove(&owner);
        self.alarm_last_response.remove(&owner);
        self.cooldown.remove(&owner);
        self.moving.remove(&owner);
        self.reactions.remove(&owner);
        self.next_fidget.remove(&owner);
        self.puddled.remove(&owner);
    }

    pub fn record_reaction(&mut self, owner: usize, is_paint: bool, now: f32) {
        self.reactions.insert(owner, (is_paint, now + 1.4));
    }
}

impl World {
    pub(super) fn npc_behavior_active(&self, owner: usize) -> bool {
        let authored_combat = self.uses_authored_combat(owner);
        (!self.npc_behaviors.disabled || authored_combat)
            && !self.removed_entities.contains(&owner)
            && (!authored_combat || !self.hidden_entities.contains(&owner))
            && !self.spawner_sources.contains(&owner)
            && self.ai_brains.get(&owner).is_some_and(|brain| {
                (authored_combat || !self.uses_combat_ai(owner, &brain.ai_type))
                    && !brain.behaviors.iter().any(|name| name == "RobotArmGeneral")
                    && (brain.ai_type.eq_ignore_ascii_case("Pete:SmallWorld")
                        || brain.ai_type.to_ascii_lowercase().starts_with("gremlin")
                        || !brain.scripted_move.is_empty()
                        || !brain.patrol.is_empty()
                        || !brain.conversations.is_empty()
                        || self.entities[owner]
                            .components
                            .iter()
                            .any(|c| c.class_name == "BasicAIControllerComponent"))
            })
            && self.authored_havok.contains(owner)
            && self.character_physics.get(&owner).is_some_and(|b| b.is_ok())
    }

    pub(super) fn refresh_npc_behavior(&mut self, owner: usize) -> Result<()> {
        if !self.npc_behavior_active(owner) || !self.entity_scene_active(owner) {
            return Ok(());
        }
        self.npc_behaviors.actors.insert(owner);
        if self.ai_brains[&owner].selector.updating {
            return ai_selection::execute_live(&mut Driver { world: self, owner });
        }
        let previous = self.npc_behaviors.delta;
        self.npc_behaviors.delta = 0.;
        let result = super::ai_brain_update::advance_live(
            Context { owner, delta: 0. },
            &mut Driver { world: self, owner },
        );
        self.npc_behaviors.delta = previous;
        result
    }

    pub(super) fn advance_npc_behaviors(&mut self, delta: f32) -> Result<()> {
        if self.ai_manager_enabled == Some(false) {
            return Ok(());
        }
        self.advance_enemy_alarm_sensor()?;
        let actors = self
            .ai_brains
            .keys()
            .copied()
            .filter(|&id| self.npc_behavior_active(id))
            .collect::<Vec<_>>();
        self.npc_behaviors.delta = delta;
        for owner in actors {
            if !self.entity_scene_active(owner)
                || self.ai_component_disabled(owner, "AIBrainComponent")
            {
                continue;
            }
            self.npc_behaviors.actors.insert(owner);
            if self.uses_authored_combat(owner) {
                self.sample_authored_combat(owner)?;
            }
            let result = super::ai_brain_update::advance_live(
                Context { owner, delta },
                &mut Driver { world: self, owner },
            );
            if let Err(error) = result {
                let text = format!("NPC behavior {}: {error:#}", self.entities[owner].name);
                if !self.npc_behaviors.errors.contains(&text) {
                    self.npc_behaviors.errors.push(text);
                }
            }
            self.npc_behaviors.updates += 1;
        }
        Ok(())
    }

    fn stop_npc_motion(&mut self, owner: usize, hold: bool) -> Result<()> {
        let body = self
            .character_physics
            .get(&owner)
            .and_then(|b| b.as_ref().ok())
            .context("NPC character body missing")?;
        let shape = body.shape;
        let mut velocity = self.collision.simulation_pose(shape)?.linear;
        velocity[0] = 0.;
        velocity[2] = 0.;
        if hold {
            velocity[1] = 0.;
        }
        self.collision.set_simulation_velocity(shape, velocity)?;
        self.set_npc_ai_speed(owner, false, 0.)?;
        Ok(())
    }

    fn npc_turn_toward(&mut self, owner: usize, destination: [f32; 3], delta: f32) -> Result<bool> {
        let body = self
            .character_physics
            .get(&owner)
            .and_then(|b| b.as_ref().ok())
            .context("NPC turn body missing")?;
        let pose = self.collision.simulation_pose(body.shape)?;
        let dx = destination[0] - pose.position[0];
        let dz = destination[2] - pose.position[2];
        if dx * dx + dz * dz < 0.000001 {
            return Ok(true);
        }
        let desired = (-dx).atan2(dz);
        let r = self.entities[owner].runtime_rotation;
        let current = r[6].atan2(r[8]);
        let rate = self
            .npc_relocations
            .get(&owner)
            .and_then(|s| s.turn_rates.stationary)
            .map(f32::from_bits)
            .unwrap_or(std::f32::consts::TAU);
        let step = super::physics::facing_delta(current, desired, rate, delta);
        let (s, c) = (current + step).sin_cos();
        self.warp_character_body(
            owner,
            super::native_hk_transform::from_entity([c, 0., -s, 0., 1., 0., s, 0., c], pose.position),
        )?;
        let length = (dx * dx + dz * dz).sqrt();
        self.publish_npc_ai_facing(owner, [dx / length, 0., dz / length])?;
        Ok(super::physics::facing_delta(current + step, desired, 1., 1.).abs() < 0.03)
    }

    pub(super) fn npc_face_player(&mut self, owner: usize) -> Result<()> {
        let p = self.entities[self.player_entity].transform;
        self.npc_turn_toward(owner, [p[12], p[13], p[14]], self.npc_behaviors.delta)?;
        Ok(())
    }

    fn drive_npc_move(
        &mut self,
        owner: usize,
        movement: Move,
        delta: f32,
        prefer_patrol_target: bool,
    ) -> Result<bool> {
        if movement.turn {
            return self.npc_turn_toward(owner, movement.destination, delta);
        }
        let body = self
            .character_physics
            .get(&owner)
            .and_then(|b| b.as_ref().ok())
            .context("NPC navigation body missing")?;
        let shape = body.shape;
        let pose = self.collision.simulation_pose(shape)?;
        let dx = movement.destination[0] - pose.position[0];
        let dz = movement.destination[2] - pose.position[2];
        let distance = dx.hypot(dz);
        // The final capped step can round to the same world position in Havok.
        let position_resolution = f32::EPSILON * (pose.position[0].abs() + pose.position[2].abs()).max(1.);
        if distance - movement.radius <= position_resolution {
            self.stop_npc_motion(owner, false)?;
            self.npc_walking(owner, 0., 2.0)?;
            return Ok(true);
        }
        if self.basic_motion_suspended(owner) == Some(true)
            || self.ai_component_disabled(owner, "BasicAIControllerComponent")
        {
            self.stop_npc_motion(owner, false)?;
            return Ok(false);
        }
        let direction = self.steer_ai_route(
            owner,
            shape,
            pose.position,
            movement.destination,
            prefer_patrol_target,
        )?;
        let speed = movement.speed.unwrap_or_else(|| self.entities[owner]
            .components
            .iter()
            .find(|c| c.class_name == "BasicMotionControllerComponent")
            .and_then(|c| c.properties.iter().find(|p| p.name == "Max Move Speed"))
            .and_then(|p| p.value.as_f64())
            .unwrap_or(2.) as f32);
        ensure!(
            speed.is_finite() && speed >= 0.,
            "Invalid NPC movement speed"
        );
        let target_speed = if direction == [0.; 2] {
            0.
        } else {
            speed.min((distance - movement.radius) / delta.max(0.000001))
        };
        let cur_horiz = (pose.linear[0] * direction[0] + pose.linear[2] * direction[1]).max(0.);
        let accel = 10.0f32;
        let smooth_speed = if target_speed > cur_horiz {
            (cur_horiz + accel * delta).min(target_speed)
        } else {
            target_speed
        };
        self.set_npc_ai_speed(owner, false, smooth_speed)?;
        self.collision.set_simulation_velocity(
            shape,
            [
                direction[0] * smooth_speed,
                pose.linear[1],
                direction[1] * smooth_speed,
            ],
        )?;
        self.npc_turn_toward(
            owner,
            [
                pose.position[0] + direction[0],
                pose.position[1],
                pose.position[2] + direction[1],
            ],
            delta,
        )?;
        self.npc_walking(owner, smooth_speed, speed.max(0.1))?;
        Ok(false)
    }

    fn npc_walking(&mut self, owner: usize, speed: f32, max_speed: f32) -> Result<()> {
        let norm = (speed / max_speed.max(0.1)).clamp(0., 1.);
        let _ = self
            .authored_havok
            .write_native_variable(owner, "VAR_Forward_Speed", speed.to_bits());
        let _ = self.authored_havok.write_native_variable(
            owner,
            "VAR_Normalized_Forward_Speed",
            norm.to_bits(),
        );
        let walk_speed = if self.uses_authored_combat(owner) {
            let animation_speed = |name| self.authored_havok.read_native_variable(owner, name)
                .map(f32::from_bits).filter(|value| value.is_finite())
                .with_context(|| format!("Spatter locomotion variable {name} is missing"));
            let walk = animation_speed("InternalVar_WalkAnim_MetersPerSecond")?;
            let run = animation_speed("InternalVar_RunAnim_MetersPerSecond")?;
            ensure!(walk > 0. && run > 0., "Invalid Spatter locomotion speed attributes");
            self.authored_havok.write_native_variable(owner, "VAR_Scaled_Run_Speed", (speed / run).to_bits())?;
            speed / walk
        } else {
            speed
        };
        let _ = self.authored_havok.write_native_variable(owner, "VAR_Scaled_Walk_Speed", walk_speed.to_bits());
        let moving = speed > 0.05;
        let old = self.npc_behaviors.moving.insert(owner, moving);
        if old != Some(moving) {
            let walk_ev = if moving {
                "EVENT_Start_Walking_On_Ground"
            } else {
                "EVENT_Stop_Walking_On_Ground"
            };
            if self.authored_havok.has_event(owner, walk_ev) {
                let _ = self.authored_havok.send_event(owner, walk_ev);
            } else {
                self.send_native_actor_animation_event(owner, 0xc2)?;
            }
        }
        Ok(())
    }

    /// Retail `BEH_NPCPuddle` (`REL 0x068df0..0x0691f0`), `BEH_NPCNoticeMickey`, and ambient fidgets.
    fn update_npc_ambient_idle(&mut self, owner: usize, delta: f32) -> Result<()> {
        let now = self.animation_time;
        let _ = self.stop_npc_motion(owner, false);
        let _ = self.npc_walking(owner, 0., 2.0);
        if let Some(&(is_paint, until)) = self.npc_behaviors.reactions.get(&owner) {
            if now < until {
                if is_paint {
                    let _ = self.npc_face_player(owner);
                }
                return Ok(());
            }
            self.npc_behaviors.reactions.remove(&owner);
        }

        if self.authored_havok.contains(owner) && !self.live_child_slots.contains_key(&owner) {
            let _ = self.prepare_child_slots(owner);
        }

        // REL 0x068df0..0x0691f0 (`BEH_NPCPuddle`): friendly/neutral NPCs enter puddle state
        // when PaintThinnerCounter status == 2 (thinned) and recover on repaint without dying.
        let thinned = self
            .paint_counters
            .get(&owner)
            .is_some_and(|c| c.status() == 2);
        let was_puddled = self.npc_behaviors.puddled.contains(&owner);
        if thinned {
            if !was_puddled {
                self.npc_behaviors.puddled.insert(owner);
                if self.authored_havok.contains(owner) {
                    for ev in [
                        "EVENT_Start_Puddle",
                        "EVENT_Start_Puddle_Start",
                        "EVENT_Start_Thinned",
                    ] {
                        if self.authored_havok.has_event(owner, ev) {
                            let _ = self.authored_havok.send_event(owner, ev);
                            break;
                        }
                    }
                }
            }
            let _ = self.stop_npc_motion(owner, false);
            return Ok(());
        } else if was_puddled {
            self.npc_behaviors.puddled.remove(&owner);
            if self.authored_havok.contains(owner) {
                for ev in [
                    "EVENT_Stop_Puddle",
                    "EVENT_Start_Puddle_Resolve",
                    "EVENT_ForceNormalIdle",
                ] {
                    if self.authored_havok.has_event(owner, ev) {
                        let _ = self.authored_havok.send_event(owner, ev);
                        break;
                    }
                }
            }
        }

        let npc_pos = self.entities[owner].transform;
        let player_pos = self.entities[self.player_entity].transform;
        let dx = player_pos[12] - npc_pos[12];
        let dy = player_pos[13] - npc_pos[13];
        let dz = player_pos[14] - npc_pos[14];
        let dist2 = dx * dx + dz * dz;
        let notice_dist = self
            .runtime_settings
            .get("BEH_NPCNoticeMickey_Default_NoticeDistance")
            .and_then(|v| super::config_value::decimal_float(v).ok())
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(4.5);
        if dist2 <= notice_dist * notice_dist && dy.abs() < 2.5 {
            let _ = self.npc_turn_toward(
                owner,
                [player_pos[12], player_pos[13], player_pos[14]],
                delta,
            );
        } else {
            let next = *self
                .npc_behaviors
                .next_fidget
                .entry(owner)
                .or_insert_with(|| now + 6.0 + (owner as f32 * 1.37) % 7.0);
            if now >= next {
                let jitter = 7.0 + (self.game_random.draw() as f32 / 32767.0) * 7.0;
                self.npc_behaviors.next_fidget.insert(owner, now + jitter);
                if self.authored_havok.has_event(owner, "EVENT_Start_Fidget") {
                    let _ = self.authored_havok.send_event(owner, "EVENT_Start_Fidget");
                }
            }
        }
        Ok(())
    }

    fn emit_patrol_notice(&mut self, owner: usize, target: usize, kind: u16) -> Result<()> {
        self.deferred_event_runtime.dispatch_ordinary_output(
            &mut self.entity_event_registry,
            super::entity_events::Basic {
                event_kind: kind,
                source: Some(target),
                header: Some(owner),
            },
            &mut self.outputs,
            &self.entities,
            &self.scene_resources,
            self.animation_time,
            &mut self.ai_brains,
            &self.robot_arm_controls,
            &self.cutscene_actions,
        )
    }

    fn update_npc_patrol(&mut self, owner: usize, slot: usize, delta: f32) -> Result<u32> {
        let target = self.ai_brains[&owner].patrol[&slot]
            .target
            .filter(|&t| t < self.entities.len() && !self.removed_entities.contains(&t));
        let Some(target) = target else {
            if self.uses_authored_combat(owner) {
                self.stop_npc_motion(owner, false)?;
                self.npc_walking(owner, 0., 1.)?;
                return Ok(2);
            }
            self.update_npc_ambient_idle(owner, delta)?;
            return Ok(1);
        };
        if let Some((last, until)) = self.npc_behaviors.patrol_wait.get(&owner).copied() {
            if last == target {
                if self.animation_time < until {
                    return Ok(1);
                }
                self.npc_behaviors.patrol_wait.remove(&owner);
                self.emit_patrol_notice(owner, target, 0x8e)?;
                if self.ai_brains[&owner].patrol[&slot].target == Some(target) {
                    self.advance_native_patrol_target(owner, slot)?;
                }
                return Ok(1);
            }
            self.npc_behaviors.patrol_wait.remove(&owner);
        }
        let properties = self.entities[target]
            .components
            .iter()
            .find(|c| c.class_name == "PatrolNodeComponent")
            .map(|c| &c.properties);
        let number = |name: &str, default: f32| {
            properties
                .and_then(|p| p.iter().find(|p| p.name == name))
                .and_then(|p| p.value.as_f64())
                .map(|v| v as f32)
                .unwrap_or(default)
        };
        let radius = number("GotoTolerance", 0.5).max(0.05);
        let low = number("HoldTimeMin", 0.);
        let high = number("HoldTimeMax", low);
        let p = self.entities[target].transform;
        let movement = Move {
            destination: [p[12], p[13], p[14]],
            radius,
            turn: false,
            speed: if self.uses_authored_combat(owner) {
                self.entities[owner].components.iter()
                    .find(|component| component.class_name == "BasicAIControllerComponent")
                    .and_then(|component| component.properties.iter().find(|property| property.name == "PatrolSpeed"))
                    .and_then(|property| property.value.as_f64())
                    .map(|speed| speed as f32)
            } else {
                None
            },
        };
        if self.drive_npc_move(owner, movement, delta, true)? {
            let wait = if high > low {
                low + (high - low) * (self.game_random.draw() as f32 / 32767.)
            } else {
                low
            };
            self.npc_behaviors
                .patrol_wait
                .insert(owner, (target, self.animation_time + wait.max(0.)));
            self.emit_patrol_notice(owner, target, 0x8d)?;
        }
        Ok(1)
    }

    pub(super) fn activate_npc_animation_wait(&mut self, owner: usize, task: usize) -> Result<()> {
        let definition = self.ai_brains[&owner].animation_waits[&task].task.definition;
        self.stop_npc_motion(owner, false)?;
        definition.activate(owner, &mut ActorAnimationHost { world: self, task })
    }
}

struct ActorAnimationHost<'a> {
    world: &'a mut World,
    task: usize,
}

impl super::ai_animation_wait::Host for ActorAnimationHost<'_> {
    fn animation_controller(&mut self, o: usize) -> Result<Option<usize>> {
        Ok(self.world.authored_havok.contains(o).then_some(o))
    }
    fn send_animation_event(&mut self, o: usize, e: u32) -> Result<()> {
        self.world.send_native_actor_animation_event(o, e)?;
        Ok(())
    }
    fn subscribe(&mut self, o: usize, k: u16, any: bool) -> Result<()> {
        ensure!(k == 9 && !any, "Invalid actor animation subscription");
        let task = self
            .world
            .ai_brains
            .get_mut(&o)
            .and_then(|b| b.animation_waits.get_mut(&self.task))
            .context("Actor animation task missing")?;
        let fresh = !task.subscribed;
        task.subscribed = true;
        if fresh {
            self.world
                .cutscene_actions
                .bind_animation_task(o, &mut self.world.entity_event_registry)?;
        }
        Ok(())
    }
    fn has_agent(&mut self, _: usize) -> Result<bool> {
        Ok(false)
    }
    fn agent(&mut self, _: usize) -> Result<usize> {
        anyhow::bail!("Actor uses BasicAIControllerComponent rather than Kynapse agent handle")
    }
    fn agent_heading(&mut self, _: usize, _: f32) -> Result<()> {
        anyhow::bail!("No Kynapse agent handle")
    }
    fn agent_40(&mut self, _: usize) -> Result<()> {
        anyhow::bail!("No Kynapse agent handle")
    }
    fn has_basic_controller(&mut self, o: usize) -> Result<bool> {
        Ok(self.world.npc_relocations.contains_key(&o))
    }
    fn basic_facing(&mut self, o: usize, f: [f32; 3]) -> Result<()> {
        self.world.publish_npc_ai_facing(o, f)
    }
}

struct Driver<'a> {
    world: &'a mut World,
    owner: usize,
}

impl Driver<'_> {
    fn brain(&self) -> Result<&super::ai_behavior_events::Brain> {
        self.world
            .ai_brains
            .get(&self.owner)
            .context("AI brain retired")
    }
    fn brain_mut(&mut self) -> Result<&mut super::ai_behavior_events::Brain> {
        self.world
            .ai_brains
            .get_mut(&self.owner)
            .context("AI brain retired")
    }
    fn name(&self, b: usize) -> Result<&str> {
        self.brain()?
            .behaviors
            .get(b)
            .map(String::as_str)
            .context("AI behavior absent")
    }
    fn exit_behavior(&mut self, b: usize) -> Result<()> {
        match self.name(b)? {
            "Conversation" => self.brain_mut()?.conversations.get_mut(&b).unwrap().exit(),
            "MeleeAttack" => self.world.stop_authored_melee(self.owner)?,
            "Wander" => {
                if self.world.npc_behaviors.wander.remove(&self.owner).is_some() {
                    self.world.stop_npc_motion(self.owner, false)?;
                }
            }
            "AlarmResponse" => {
                self.world.npc_behaviors.alarm_response.remove(&self.owner);
                self.world.stop_npc_motion(self.owner, false)?;
            }
            "CombatCooldown" => {
                self.world.npc_behaviors.cooldown.remove(&self.owner);
                self.world.stop_npc_motion(self.owner, false)?;
            }
            _ => {}
        }
        if self.world.uses_authored_combat(self.owner)
            && self.world.combat_ai.facts.get(&self.owner).is_some_and(|facts| facts.target.is_none())
        {
            self.world.publish_authored_combat_target(self.owner, None);
        }
        Ok(())
    }

    fn finish(&mut self, b: usize) -> Result<()> {
        if let Some(child) = self.brain()?.behavior_tasks[&b].child {
            self.world.stop_ai_child(self.owner, child)?;
            if let Some(child) = self.brain()?.behavior_tasks[&b].child {
                self.world.destroy_ai_child(self.owner, child)?;
            }
            self.brain_mut()?
                .behavior_tasks
                .get_mut(&b)
                .unwrap()
                .child = None;
        }
        self.exit_behavior(b)?;
        self.world.npc_behaviors.moves.remove(&self.owner);
        let name = self.name(b)?.to_string();
        self.world.entity_event_queue.enqueue(
            &super::entity_events::Event::BehaviorFinished(
                super::entity_events::BehaviorFinished {
                    source: Some(self.owner),
                    header: None,
                    name,
                },
            ),
            None,
        )?;
        Ok(())
    }
}

impl ai_selection::LiveHost for Driver<'_> {
    fn selector(&self) -> Result<&Selector> {
        Ok(&self.brain()?.selector)
    }
    fn selector_mut(&mut self) -> Result<&mut Selector> {
        Ok(&mut self.brain_mut()?.selector)
    }
}

impl ai_selection::LifecycleHost for Driver<'_> {
    fn lifecycle(&self) -> Result<&Lifecycle> {
        Ok(&self.brain()?.selection_lifecycle)
    }
    fn lifecycle_mut(&mut self) -> Result<&mut Lifecycle> {
        Ok(&mut self.brain_mut()?.selection_lifecycle)
    }
    fn selection_running(&self) -> Result<bool> {
        Ok(self.brain()?.selector.updating)
    }
    fn set_selection_running(&mut self, v: bool) -> Result<()> {
        self.brain_mut()?.selector.updating = v;
        Ok(())
    }
    fn lifecycle_random(&mut self) -> Result<i32> {
        Ok(self.world.game_random.draw() as i32)
    }
    fn selection_phase(&mut self) -> Result<()> {
        ai_selection::choose_live(self)?;
        self.brain_mut()?.reevaluation_requested = false;
        self.world.npc_behaviors.selections += 1;
        Ok(())
    }
}

impl ai_selection::Host for Driver<'_> {
    fn score_20(&mut self, b: usize) -> Result<i32> {
        Ok(match self.name(b)? {
            "ScriptedMove" => 44,
            "ScriptedIdle" => 43,
            "Conversation" => 42,
            "Paused" => 40,
            "NPCPuddle" => 35,
            // REL1a3f10 and REL19eebc (the latter raises priority during the attack).
            "ChaseTarget" => 5,
            "AlarmResponse" => 6,
            "MeleeAttack" if self.world.authored_melee_active(self.owner) => 34,
            "MeleeAttack" => 13,
            "CombatCooldown" => {
                let brain = self.brain()?;
                let leaving = matches!(self.world.npc_behaviors.cooldown.get(&self.owner), Some(Cooldown::Leave))
                    || self.world.combat_ai.facts.get(&self.owner)
                        .is_some_and(|facts| facts.transition == Some(CombatTransition::Leave))
                    || brain.behavior_tasks[&b].child
                        .and_then(|task| brain.animation_waits.get(&task))
                        .is_some_and(|task| task.task.definition.start_event == 0xc4);
                if leaving { 12 } else { 17 } // REL 0x1a5678
            }
            "RunHome" => 3, // REL1aea88
            "Patrol" => 4,
            "Wander" if self.world.uses_authored_combat(self.owner) => 1,
            "Wander" | "Idle" | "Sleep" | "Vend" => 2,
            _ => -1,
        })
    }
    fn current_gate_0c(&mut self, _: usize) -> Result<bool> {
        Ok(false)
    }
    fn candidate_gate_28(&mut self, _: usize) -> Result<bool> {
        Ok(false)
    }
    fn current_gate_2c(&mut self, _: usize) -> Result<bool> {
        Ok(false)
    }
    fn candidate_gate_24(&mut self, b: usize) -> Result<bool> {
        let brain = self.brain()?;
        let facts = self.world.combat_ai.facts.get(&self.owner).copied().unwrap_or_default();
        let authored_combat = self.world.uses_authored_combat(self.owner);
        Ok(match self.name(b)? {
            "ScriptedMove" => brain.scripted_move[&b].pending,
            "ScriptedIdle" => brain.motion_suspended,
            "Conversation" => brain.conversations[&b].eligible(),
            "Paused" => brain.paused[&b].active,
            "NPCPuddle" => self
                .world
                .paint_counters
                .get(&self.owner)
                .is_some_and(|c| c.status() == 2),
            "ChaseTarget" => authored_combat && !facts.disabled && facts.target.is_some()
                && (facts.reachable || facts.target == Some(self.world.player_entity)
                    && brain.attack_slot_attack_distance >= brain.attack_slot_wait_distance),
            "MeleeAttack" => {
                authored_combat
                    && !facts.disabled
                    && (self.world.authored_melee_active(self.owner) || facts.weapon.is_some())
            }
            "AlarmResponse" => authored_combat && !facts.disabled && facts.target.is_none()
                && facts.alarm.is_some() && self.world.npc_behaviors.alarm_last_response.get(&self.owner)
                    .map_or(Ok(true), |last| {
                        Ok::<_, anyhow::Error>(self.world.animation_time - *last >= self.world.authored_combat_setting(
                            self.owner, "AlarmResponse", "TimeBetweenAlarmResponses",
                        )?)
                    })?,
            "CombatCooldown" => authored_combat && !facts.disabled && facts.transition.is_some(),
            "RunHome" => authored_combat && !facts.disabled && facts.home.is_some(),
            "Patrol" => if authored_combat {
                !facts.disabled && brain.patrol[&b].target.is_some()
            } else {
                !self.world.uses_combat_ai(self.owner, &brain.ai_type)
            },
            "Wander" if authored_combat => self.world.ai_navigation.sector_count() != 0
                && self.world.runtime_health.get(&self.owner).is_none_or(|health| health.health > 0),
            "Wander" | "Idle" | "Sleep" | "Vend" => {
                !self.world.uses_combat_ai(self.owner, &brain.ai_type)
            }
            _ => false,
        })
    }
    fn random(&mut self) -> Result<i32> {
        Ok(self.world.game_random.draw() as i32)
    }
    fn leave_and_notify(&mut self, b: usize) -> Result<()> {
        self.finish(b)
    }
    fn enter_4c(&mut self, b: usize, _: bool) -> Result<()> {
        let task = self
            .brain_mut()?
            .behavior_tasks
            .get_mut(&b)
            .context("Common behavior task absent")?;
        task.mode = 0;
        task.timer = 0.;
        if self.world.uses_authored_combat(self.owner) {
            let target = match self.name(b)? {
                "CombatCooldown" | "ChaseTarget" | "MeleeAttack" => self.world.combat_ai.facts.get(&self.owner).and_then(|facts| facts.target),
                _ => None,
            };
            self.world.publish_authored_combat_target(self.owner, target);
        }
        match self.name(b)? {
            "Wander" if self.world.uses_authored_combat(self.owner) => {
                self.world.stop_npc_motion(self.owner, false)?;
                self.world.send_native_actor_animation_event(self.owner, 0xc2)?;
                self.world.npc_behaviors.wander.insert(self.owner, Wander {
                    phase: WanderPhase::Start,
                    long_idle_since: self.world.animation_time,
                });
            }
            "AlarmResponse" => begin_alarm_response(self.world, self.owner)?,
            "CombatCooldown" => {
                let mode = match self.world.combat_ai.facts[&self.owner].transition.context("Missing selected cooldown mode")? {
                    CombatTransition::Enter => Cooldown::Enter,
                    CombatTransition::Leave => Cooldown::Leave,
                    CombatTransition::BlockedPath => Cooldown::FindGraphExit,
                };
                self.world.npc_behaviors.cooldown.insert(self.owner, mode);
            }
            "ScriptedIdle" | "Paused" | "Patrol" | "NPCPuddle" | "Wander" | "Idle" | "Sleep"
            | "Vend" => {
                let held = self.brain()?.motion_suspended;
                self.world.stop_npc_motion(self.owner, held)?;
                self.world
                    .send_native_actor_animation_event(self.owner, 0xc2)?;
            }
            "Conversation" => self
                .brain_mut()?
                .conversations
                .get_mut(&b)
                .unwrap()
                .enter(),
            "ScriptedMove" => {
                let state = self.brain_mut()?.scripted_move.get_mut(&b).unwrap();
                state.pending = false;
                let p = state
                    .destination_bits
                    .context("ScriptedMove destination absent")?;
                let movement = Move {
                    destination: [
                        f32::from_bits(p[0]),
                        f32::from_bits(p[1]),
                        f32::from_bits(p[2]),
                    ],
                    radius: f32::from_bits(state.radius_bits.unwrap_or(0x3f000000)),
                    turn: matches!(state.action, Some(2 | 3)),
                    speed: None,
                };
                self.world
                    .npc_behaviors
                    .moves
                    .insert(self.owner, movement);
            }
            _ => {}
        }
        Ok(())
    }
}

impl super::ai_brain_update::LiveHost for Driver<'_> {
    fn selector(&self) -> Result<&Selector> {
        Ok(&self.brain()?.selector)
    }
    fn selector_mut(&mut self) -> Result<&mut Selector> {
        Ok(&mut self.brain_mut()?.selector)
    }
    fn lifecycle(&self) -> Result<&Lifecycle> {
        Ok(&self.brain()?.selection_lifecycle)
    }
    fn lifecycle_mut(&mut self) -> Result<&mut Lifecycle> {
        Ok(&mut self.brain_mut()?.selection_lifecycle)
    }
    fn update_allowed(&mut self, _: usize, _: usize) -> Result<bool> {
        Ok(true)
    }
    fn update_current(&mut self, b: usize, c: Context) -> Result<u32> {
        self.world
            .update_ai_behavior_task(self.owner, b, c.delta, update, completed)
    }
    fn child(&mut self, b: usize) -> Result<Option<usize>> {
        Ok(self.brain()?.behavior_tasks[&b].child)
    }
    fn stop_child(&mut self, _: usize, t: usize, o: usize) -> Result<()> {
        self.world.stop_ai_child(o, t)
    }
    fn destroy_child(&mut self, _: usize, t: usize) -> Result<()> {
        self.world.destroy_ai_child(self.owner, t)
    }
    fn clear_child(&mut self, b: usize) -> Result<()> {
        self.brain_mut()?
            .behavior_tasks
            .get_mut(&b)
            .unwrap()
            .child = None;
        Ok(())
    }
    fn exit(&mut self, b: usize, _: Context) -> Result<()> { self.exit_behavior(b) }
    fn owner_entity(&mut self, o: usize) -> Result<Option<usize>> {
        Ok(Some(o))
    }
    fn name(&mut self, b: usize) -> Result<String> {
        Ok(Driver::name(self, b)?.into())
    }
    fn enqueue_finished(&mut self, e: super::entity_events::BehaviorFinished) -> Result<()> {
        self.world
            .entity_event_queue
            .enqueue(&super::entity_events::Event::BehaviorFinished(e), None)?;
        Ok(())
    }
    fn selection_requested(&mut self, _: usize) -> Result<bool> {
        Ok(self.brain()?.reevaluation_requested)
    }
    fn select(&mut self, _: usize) -> Result<()> {
        ai_selection::execute_live(self)
    }
    fn background_active(&mut self, _: usize) -> Result<bool> {
        Ok(false)
    }
    fn background_update(&mut self, _: usize, _: Context) -> Result<()> {
        Ok(())
    }
}

fn completed(_: &mut World, _: usize, _: Context) -> Result<()> {
    Ok(())
}

fn begin_alarm_response(world: &mut World, owner: usize) -> Result<()> {
    let destination = world.combat_ai.facts[&owner].alarm.context("Missing selected alarm fact")?;
    let min = world.authored_combat_setting(owner, "AlarmResponse", "DelayMin")?;
    let max = world.authored_combat_setting(owner, "AlarmResponse", "DelayMax")?;
    let radius = world.authored_combat_setting(owner, "AlarmResponse", "Tolerance")?;
    let speed = if world.ai_brains[&owner].behaviors.iter().any(|name| name == "ChaseTarget") {
        world.authored_combat_setting(owner, "ChaseTarget", "ChaseSpeed")?
    } else {
        1.
    };
    let delay = min + (max - min) * (world.game_random.draw() as f32 / 32767.);
    world.npc_behaviors.alarm_last_response.insert(owner, world.animation_time);
    world.npc_behaviors.alarm_response.insert(owner, AlarmResponse {
        movement: Move { destination, radius, turn: false, speed: Some(speed) },
        start_after: world.animation_time + delay,
    });
    Ok(())
}

fn update_alarm_response(world: &mut World, context: Context) -> Result<u32> {
    let owner = context.owner;
    let response = world.npc_behaviors.alarm_response[&owner];
    if world.animation_time <= response.start_after {
        world.stop_npc_motion(owner, false)?;
        return Ok(1);
    }
    let complete = world.drive_npc_move(owner, response.movement, context.delta, false)?;
    Ok(if complete { 2 } else { 1 })
}

fn update_wander(world: &mut World, context: Context) -> Result<u32> {
    let owner = context.owner;
    let now = world.animation_time;
    let mut state = world.npc_behaviors.wander[&owner];
    state.phase = match state.phase {
        WanderPhase::Start => {
            let movement_time = world.authored_combat_setting(owner, "Wander", "IdleTriggerTime")?
                * (0.5 + world.game_random.draw() as f32 / 32767.);
            if movement_time <= 0. {
                WanderPhase::Stop
            } else {
                let run_probability = world.authored_combat_setting(owner, "Wander", "RunProb")?;
                let run = world.game_random.draw() as f32 / 32767. < run_probability;
                let authored_speed = world.authored_combat_setting(owner, "Wander", if run { "RunSpeed" } else { "MoveSpeed" })?;
                let speed = if world.authored_combat_flag(owner, "Wander", "GetSpeedFromBehaviorGraph")? {
                    world.authored_havok.read_native_variable(owner, "InternalVar_WalkAnim_MetersPerSecond")
                        .map(f32::from_bits).filter(|speed| *speed > 0.).unwrap_or(authored_speed)
                } else {
                    authored_speed
                };
                let position = world.entities[owner].transform[12..15].try_into()?;
                let home = world.combat_ai.home.get(&owner).map_or(position, |(home, _)| *home);
                let radius = world.ai_brains[&owner].wander_radius;
                let minimum = world.authored_combat_setting(owner, "Wander", "MinimumWanderDistance")?;
                if let Some(destination) = world.ai_navigation.wander_destination(position, home, radius, minimum, &mut world.game_random)? {
                    world.authored_havok.write_native_variable(owner, "VAR_Run_Type", u32::from(run))?;
                    WanderPhase::Traveling {
                        movement: Move { destination, radius: 0., turn: false, speed: Some(speed) },
                        until: now + movement_time,
                    }
                } else {
                    WanderPhase::Stop
                }
            }
        }
        WanderPhase::Traveling { movement, until } => {
            if now > until || world.drive_npc_move(owner, movement, context.delta, false)? {
                WanderPhase::Stop
            } else {
                state.phase
            }
        }
        WanderPhase::Stop => {
            let duration = world.authored_combat_setting(owner, "Wander", "IdleDuration")?
                * (0.5 + world.game_random.draw() as f32 / 32767.);
            world.stop_npc_motion(owner, false)?;
            world.npc_walking(owner, 0., 1.)?;
            if duration > 0. { WanderPhase::Idle { until: now + duration } } else { WanderPhase::Start }
        }
        WanderPhase::Idle { until } if now > until => WanderPhase::Start,
        WanderPhase::Idle { .. } => state.phase,
    };
    if now - state.long_idle_since > world.authored_combat_setting(owner, "Wander", "LongIdleTime")? {
        world.entity_event_queue.enqueue(&super::entity_events::Event::Action(
            super::action_event_queue::ActionEvent {
                source: Some(owner), header: None, action: 0x11,
                vector_bits: [0; 4], reference: None,
            },
        ), None)?;
        state.long_idle_since = now;
    }
    world.npc_behaviors.wander.insert(owner, state);
    Ok(1)
}

fn update_combat_transition(world: &mut World, context: Context, slot: usize) -> Result<u32> {
    let owner = context.owner;
    let facts = world.combat_ai.facts[&owner];
    let phase = world.npc_behaviors.cooldown[&owner];
    let now = world.animation_time;
    let position = world.entities[owner].transform[12..15].try_into()?;
    let next = match phase {
        Cooldown::Enter | Cooldown::Leave => return play_combat_transition(world, context, slot, phase),
        Cooldown::TransitionDone(_) => return Ok(2),
        Cooldown::FindGraphExit => {
            let radius = world.authored_combat_setting(owner, "CombatCooldown", "RadiusOnGraphExit")?;
            let target_weight = world.authored_combat_setting(owner, "CombatCooldown", "TargetToNodeWeight")?;
            let self_weight = world.authored_combat_setting(owner, "CombatCooldown", "SelfToNodeWeight")?;
            if let Some(destination) = facts.destination.and_then(|target| {
                world.ai_navigation.cooldown_destination(position, target, radius, target_weight, self_weight)
            }) {
                Cooldown::GoToGraphExit(Move {
                    destination,
                    radius: world.authored_combat_setting(owner, "CombatCooldown", "CombatCooldownTolerance")?,
                    turn: false,
                    speed: Some(world.authored_combat_setting(owner, "CombatCooldown", "CombatCooldownSpeed")?),
                })
            } else {
                Cooldown::Leave
            }
        }
        Cooldown::GoToGraphExit(movement) => {
            if facts.target.is_none() {
                Cooldown::Leave
            } else if world.drive_npc_move(owner, movement, context.delta, false)? {
                let destination = facts.destination.context("Combat cooldown target has no position")?;
                let duration = world.authored_combat_setting(owner, "CombatCooldown", "CombatCooldown")?;
                let heading = (destination[0] - position[0]).atan2(destination[2] - position[2]);
                let child = world.create_ai_animation_wait(owner, super::ai_animation_wait::Definition {
                    start_event: 0xe4,
                    done_event: 0xc1,
                    timeout: duration,
                    apply_heading: true,
                    heading: heading.rem_euclid(std::f32::consts::TAU),
                    agent_40: true,
                })?;
                world.install_ai_child(owner, slot, child, false)?;
                Cooldown::Frustrated { until: now + duration }
            } else {
                phase
            }
        }
        Cooldown::Frustrated { until } => {
            if let Some(destination) = facts.destination {
                let [x, _, z] = super::physics::sub(destination, position);
                let rotation = world.entities[owner].runtime_rotation;
                if x * rotation[2] + z * rotation[8] < std::f32::consts::FRAC_1_SQRT_2 * x.hypot(z) {
                    world.npc_turn_toward(owner, destination, context.delta)?;
                }
            }
            if now > until || facts.target.is_none() {
                if facts.target.is_some() && !facts.reachable
                    && world.authored_combat_flag(owner, "CombatCooldown", "IgnoreCooldownOnValidTarget")?
                {
                    let duration = world.authored_combat_setting(owner, "CombatCooldown", "CombatCooldown")?;
                    Cooldown::Frustrated { until: now + duration }
                } else {
                    Cooldown::Leave
                }
            } else if facts.reachable {
                return Ok(2);
            } else {
                phase
            }
        }
    };
    world.npc_behaviors.cooldown.insert(owner, next);
    Ok(1)
}

fn play_combat_transition(world: &mut World, context: Context, slot: usize, phase: Cooldown) -> Result<u32> {
    let owner = context.owner;
    // REL 0x1a5b70 and 0x1a5cbc set the combat state and wait for the graph's
    // finished-sequence event. Entry also supplies the heading to the target.
    let (start_event, heading) = match phase {
        Cooldown::Enter => {
            let Some(destination) = world.combat_ai.facts[&owner].destination else { return Ok(2) };
            let position = &world.entities[owner].transform[12..15];
            let heading = (destination[0] - position[0]).atan2(destination[2] - position[2]);
            (0xc3, Some(heading.rem_euclid(std::f32::consts::TAU)))
        }
        Cooldown::Leave => (0xc4, None),
        _ => unreachable!("Expected combat animation transition"),
    };
    world.authored_havok.write_native_variable(owner, "VAR_CombatState", u32::from(heading.is_some()))?;
    world.install_ai_animation_wait(owner, slot, super::ai_animation_wait::Definition {
        start_event,
        done_event: 0xc1,
        timeout: 5.,
        apply_heading: heading.is_some(),
        heading: heading.unwrap_or(-1.),
        agent_40: true,
    })?;
    world.npc_behaviors.cooldown.insert(owner, Cooldown::TransitionDone(if heading.is_some() { 1 } else { 2 }));
    Ok(1)
}

fn update_combat_behavior(world: &mut World, context: Context, slot: usize) -> Result<u32> {
    let owner = context.owner;
    let facts = world.combat_ai.facts.get(&owner).copied().unwrap_or_default();
    if facts.disabled {
        return Ok(2);
    }
    let behavior = world.ai_brains[&owner].behaviors[slot].as_str();
    if behavior == "MeleeAttack" {
        if world.authored_melee_active(owner) {
            world.advance_running_weapon(owner)?;
            return Ok(1);
        }
        let (Some(destination), Some((weapon, windup))) = (facts.destination, facts.weapon) else {
            return Ok(2);
        };
        if let Some(radius) = facts.attack_slot_distance {
            let speed = world.authored_combat_setting(owner, "ChaseTarget", "ChaseSpeed")?;
            let approach = Move { destination, radius, turn: false, speed: Some(speed) };
            if !world.drive_npc_move(owner, approach, context.delta, false)? {
                return Ok(1);
            }
        }
        world.stop_npc_motion(owner, false)?;
        world.npc_walking(owner, 0., 1.)?;
        if world.npc_turn_toward(owner, destination, context.delta)? {
            world.begin_authored_melee(owner, weapon, windup)?;
        }
        return Ok(1);
    }

    let (destination, speed, radius) = match behavior {
        "ChaseTarget" if facts.target.is_some() => (
            facts.destination.context("Missing chase destination")?,
            world.authored_combat_setting(owner, "ChaseTarget", "ChaseSpeed")?,
            match facts.attack_slot_distance {
                Some(distance) => distance,
                None => world.authored_combat_setting(owner, "ChaseTarget", "ChaseTolerance")?,
            },
        ),
        "RunHome" if facts.home.is_some() => (
            facts.home.unwrap(),
            world.authored_combat_setting(owner, "RunHome", "RunHomeSpeed")?,
            world.authored_combat_setting(owner, "RunHome", "RunHomeDestinationTolerance")?,
        ),
        _ => return Ok(2),
    };
    if behavior == "ChaseTarget" {
        world.publish_authored_combat_target(owner, facts.target);
        world.authored_havok.write_native_variable(owner, "VAR_Run_Type", 1)?;
    }
    world.drive_npc_move(owner, Move { destination, radius, turn: false, speed: Some(speed) }, context.delta, false)?;
    Ok(1)
}

fn update(w: &mut World, b: usize, c: Context) -> Result<u32> {
    let brain = &w.ai_brains[&c.owner];
    match brain.behaviors[b].as_str() {
        "ScriptedIdle" => {
            let held = brain.motion_suspended;
            w.stop_npc_motion(c.owner, held)?;
            Ok(if held { 1 } else { 2 })
        }
        "Paused" => {
            let active = brain.paused[&b].active;
            w.stop_npc_motion(c.owner, false)?;
            Ok(if active { 1 } else { 2 })
        }
        "Conversation" => w.update_selected_ai_conversation(c.owner),
        "Patrol" => w.update_npc_patrol(c.owner, b, c.delta),
        "Wander" if w.uses_authored_combat(c.owner) => update_wander(w, c),
        "AlarmResponse" => update_alarm_response(w, c),
        "CombatCooldown" => update_combat_transition(w, c, b),
        "ChaseTarget" | "MeleeAttack" | "RunHome" => {
            update_combat_behavior(w, c, b)
        }
        "ScriptedMove" => {
            if let Some(movement) = w.npc_behaviors.moves.get(&c.owner).copied() {
                if !w.drive_npc_move(c.owner, movement, c.delta, false)? {
                    return Ok(1);
                }
            }
            w.npc_behaviors.moves.remove(&c.owner);
            super::ai_scripted_move::CompletionHost::reached_position(w, c.owner)?;
            Ok(2)
        }
        _ => {
            let _ = w.update_npc_ambient_idle(c.owner, c.delta);
            Ok(1)
        }
    }
}
