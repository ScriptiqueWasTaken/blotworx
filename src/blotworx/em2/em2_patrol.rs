//! Script-issued PC patrols (9d0660/9d0730). The retail wrapper validates a
//! controller and PatrolNodeComponent before dispatching the brain action.
//! Follow authored direct routes on Box3D while the PC navigation agent,
//! fidgets, and node animation actions are being reconstructed.
use super::{assets::RuntimeEntity, physics::Collision};
use epic_mickey_lib_rs::scene_file::Component;
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Clone, Copy, serde::Serialize)]
enum Phase {
    Moving,
    AtNode(f32),
}

#[derive(Clone, Copy, serde::Serialize)]
struct Route {
    target: usize,
    phase: Phase,
    reverse: bool,
    speed: f32,
    blocked: bool,
}

#[derive(Default)]
struct Buddy {
    target: Option<usize>,
    wander_enabled: bool,
    speed: f32,
    blocked: bool,
}

struct FollowSettings {
    distant_speed: f32,
    close_speed: f32,
    near_distance: f32,
    distant_distance: f32,
}

pub(super) struct Motion {
    pub owner: usize,
    pub previous: f32,
    pub speed: f32,
    pub patrol_speed: f32,
    pub pose: Option<([f32; 3], [f32; 9])>,
}

#[derive(Default)]
pub(super) struct Frame {
    pub motion: Vec<Motion>,
    pub outputs: Vec<(usize, &'static str, usize)>,
}

pub(super) struct State {
    routes: BTreeMap<usize, Route>,
    buddies: BTreeMap<usize, Buddy>,
    follow: FollowSettings,
    stopped: Vec<Motion>,
    paused: bool,
    in_conversation: HashSet<usize>,
    reached: u64,
}

fn component<'a>(entity: &'a RuntimeEntity, class: &str) -> Option<&'a Component> {
    entity
        .components
        .iter()
        .find(|component| component.class_name == class)
}

fn field<'a>(component: &'a Component, name: &str) -> Option<&'a serde_json::Value> {
    component
        .properties
        .iter()
        .find(|property| property.name == name)
        .map(|property| &property.value)
}

fn scalar(component: &Component, name: &str, default: f32) -> f32 {
    field(component, name)
        .and_then(serde_json::Value::as_f64)
        .map_or(default, |value| value as f32)
}

fn flag(component: &Component, name: &str) -> bool {
    field(component, name)
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

fn reference(component: &Component, name: &str) -> Option<u32> {
    field(component, name)
        .and_then(serde_json::Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .filter(|&id| id != 0)
}

fn stop(owner: usize, previous: f32) -> Motion {
    Motion {
        owner,
        previous,
        speed: 0.,
        patrol_speed: previous,
        pose: None,
    }
}

fn ground_step(
    collision: &Collision,
    position: [f32; 3],
    direction: [f32; 3],
    travel: f32,
    height: f32,
) -> anyhow::Result<Option<([f32; 3], [f32; 9])>> {
    let next = [
        position[0] + direction[0] * travel,
        position[1],
        position[2] + direction[2] * travel,
    ];
    let support = collision.with_player_queries(|| {
        let chest = [position[0], position[1] + height * 0.5, position[2]];
        if collision
            .ray_hit(chest, direction, travel)
            .is_some_and(|hit| hit.normal[1].abs() < 0.5)
        {
            return None;
        }
        let start = [next[0], next[1] + height, next[2]];
        collision
            .ray_hit(start, [0., -1., 0.], height * 2.)
            .filter(|hit| hit.normal[1] > 0.)
    });
    let Some(floor) = support else {
        return Ok(None);
    };
    let rotation = super::facing_rotation::from_direction([direction[0], 0., direction[2], 0.])?;
    Ok(Some(([next[0], floor.position[1], next[2]], rotation)))
}

impl State {
    pub(super) fn new(settings: &BTreeMap<String, String>) -> anyhow::Result<Self> {
        let value = |name, default| {
            settings
                .get(name)
                .map(|raw| super::config_value::decimal_float(raw).map_err(anyhow::Error::msg))
                .transpose()
                .map(|setting| setting.unwrap_or(default))
        };
        Ok(Self {
            routes: BTreeMap::new(),
            buddies: BTreeMap::new(),
            stopped: Vec::new(),
            paused: false,
            in_conversation: HashSet::new(),
            reached: 0,
            follow: FollowSettings {
                distant_speed: value("BEH_BuddyFollow_Default_FollowSpeed", 8.)?,
                close_speed: value("BEH_BuddyFollow_Default_FollowCloselySpeed", 4.)?,
                near_distance: value("BEH_BuddyFollow_Default_NoFollowDistance", 2.5)?,
                distant_distance: value("BEH_BuddyFollow_Default_MinFollowDistance", 8.)?,
            },
        })
    }

    pub(super) fn set_paused(&mut self, paused: bool) { self.paused = paused; }

    pub(super) fn set_conversation(&mut self, owner: usize, active: bool) {
        if active { self.in_conversation.insert(owner); }
        else { self.in_conversation.remove(&owner); }
    }

    pub(super) fn buddy_command(&mut self, owner: usize, player: usize, event: i32) -> bool {
        if !matches!(event, 0x13 | 0x14 | 0x44 | 0x45) {
            return false;
        }
        let buddy = self.buddies.entry(owner).or_default();
        match event {
            0x13 => buddy.target = Some(player),
            0x14 => {
                buddy.target = None;
                buddy.blocked = false;
                if buddy.speed > 0. {
                    self.stopped
                        .push(stop(owner, std::mem::take(&mut buddy.speed)));
                }
            }
            _ => buddy.wander_enabled = event == 0x44,
        }
        true
    }
    pub fn set(
        &mut self,
        owner: usize,
        target: Option<usize>,
        entities: &[RuntimeEntity],
    ) -> Option<usize> {
        component(&entities[owner], "BasicAIControllerComponent")?;
        if let Some(target) = target {
            component(&entities[target], "PatrolNodeComponent")?;
        }
        let prior = self.routes.remove(&owner);
        if let Some(target) = target {
            self.routes.insert(
                owner,
                Route {
                    target,
                    phase: Phase::Moving,
                    reverse: prior.is_some_and(|route| route.reverse),
                    speed: prior.map_or(0., |route| route.speed),
                    blocked: false,
                },
            );
        } else if let Some(route) = prior.filter(|route| route.speed > 0.) {
            self.stopped.push(stop(owner, route.speed));
        }
        prior
            .filter(|route| matches!(route.phase, Phase::AtNode(_)))
            .map(|route| route.target)
    }

    pub fn resume(&mut self, owner: usize) {
        if let Some(route) = self.routes.get_mut(&owner) {
            if matches!(route.phase, Phase::AtNode(_)) {
                route.phase = Phase::AtNode(0.);
            }
        }
    }

    pub fn retire(&mut self, owner: usize) {
        self.routes.remove(&owner);
        self.buddies.remove(&owner);
        self.in_conversation.remove(&owner);
        self.stopped.retain(|motion| motion.owner != owner);
    }

    pub fn advance(
        &mut self,
        delta: f32,
        entities: &[RuntimeEntity],
        ids: &HashMap<u32, usize>,
        retired: &HashSet<usize>,
        collision: &Collision,
        rng: &mut super::game_random::Pc,
    ) -> anyhow::Result<Frame> {
        let mut frame = Frame {
            motion: std::mem::take(&mut self.stopped),
            ..Frame::default()
        };
        let mut finished = Vec::new();
        let live_node = |owner: usize| {
            !retired.contains(&owner)
                && component(&entities[owner], "PatrolNodeComponent").is_some()
        };
        for (&owner, route) in &mut self.routes {
            if self.paused || self.in_conversation.contains(&owner) {
                if route.speed > 0. { frame.motion.push(stop(owner, std::mem::take(&mut route.speed))); }
                continue;
            }
            if !live_node(route.target) {
                if route.speed > 0. {
                    frame.motion.push(stop(owner, route.speed));
                }
                finished.push(owner);
                continue;
            }
            let actor = &entities[owner];
            let target = &entities[route.target];
            let node = component(target, "PatrolNodeComponent").unwrap();
            let controller = component(actor, "BasicAIControllerComponent").unwrap();
            if flag(controller, "AIController Start Disabled") {
                continue;
            }
            if let Phase::AtNode(time) = &mut route.phase {
                *time -= delta;
                if *time > 0. {
                    continue;
                }
                let next = if route.reverse {
                    entities
                        .iter()
                        .enumerate()
                        .rev()
                        .find_map(|(index, entity)| {
                            if !live_node(index) {
                                return None;
                            }
                            let candidate = component(entity, "PatrolNodeComponent").unwrap();
                            ["BranchNextNode", "DefaultNextNode"]
                                .iter()
                                .any(|field| reference(candidate, field) == Some(target.id))
                                .then_some(index)
                        })
                } else {
                    let branch = rng.fraction() as f32 <= scalar(node, "BranchProbability", 0.);
                    reference(
                        node,
                        if branch {
                            "BranchNextNode"
                        } else {
                            "DefaultNextNode"
                        },
                    )
                    .and_then(|id| ids.get(&id).copied())
                    .filter(|&index| live_node(index))
                };
                frame
                    .outputs
                    .push((route.target, "OnLeftPatrolNode", owner));
                if let Some(next) = next {
                    route.target = next;
                    route.phase = Phase::Moving;
                } else {
                    finished.push(owner);
                }
                continue;
            }
            let Some(position) = super::em2_script_pose::position(actor) else {
                finished.push(owner);
                continue;
            };
            let Some(goal) = super::em2_script_pose::position(target) else {
                finished.push(owner);
                continue;
            };
            let vector: [f32; 3] = std::array::from_fn(|i| goal[i] - position[i]);
            let horizontal = vector[0].hypot(vector[2]);
            let tolerance = scalar(node, "GotoTolerance", 1.).max(f32::EPSILON);
            let speed = scalar(controller, "PatrolSpeed", 0.);
            let prior = route.speed;
            if horizontal.hypot(vector[1]) <= tolerance {
                self.reached += 1;
                frame
                    .outputs
                    .push((route.target, "OnReachedPatrolNode", owner));
                route.reverse =
                    !flag(node, "ForceForward") && (flag(node, "ForceBackward") || route.reverse);
                let min = scalar(node, "HoldTimeMin", 0.);
                let max = scalar(node, "HoldTimeMax", 0.);
                route.phase = Phase::AtNode(if min < 0. {
                    f32::MAX
                } else {
                    min + (max - min) * rng.fraction() as f32
                });
                if let Some(angle) = field(node, "FaceDirectionAngle")
                    .and_then(|value| value.get(0))
                    .and_then(serde_json::Value::as_f64)
                    .map(|angle| (angle as f32).to_radians())
                {
                    let (x, z) = angle.sin_cos();
                    let rotation = super::facing_rotation::from_direction([x, 0., z, 0.])?;
                    frame.motion.push(Motion {
                        owner,
                        previous: prior,
                        speed: 0.,
                        patrol_speed: speed,
                        pose: Some((position, rotation)),
                    });
                } else if prior > 0. {
                    frame.motion.push(stop(owner, prior));
                }
                route.speed = 0.;
                route.blocked = false;
                continue;
            }
            if horizontal <= f32::EPSILON || speed <= 0. || delta <= 0. {
                continue;
            }
            let direction = [vector[0] / horizontal, 0., vector[2] / horizontal];
            let travel = (speed * delta).min(horizontal);
            let Some(pose) =
                ground_step(collision, position, direction, travel, tolerance.min(1.))?
            else {
                if prior > 0. {
                    frame.motion.push(stop(owner, prior));
                }
                route.speed = 0.;
                route.blocked = true;
                continue;
            };
            route.speed = travel / delta;
            route.blocked = false;
            frame.motion.push(Motion {
                owner,
                previous: prior,
                speed: route.speed,
                patrol_speed: speed,
                pose: Some(pose),
            });
        }
        for owner in finished {
            self.routes.remove(&owner);
        }
        if delta > 0. {
            self.advance_buddies(delta, entities, retired, collision, &mut frame.motion)?;
        }
        Ok(frame)
    }

    fn advance_buddies(
        &mut self,
        delta: f32,
        entities: &[RuntimeEntity],
        retired: &HashSet<usize>,
        collision: &Collision,
        motions: &mut Vec<Motion>,
    ) -> anyhow::Result<()> {
        for (&owner, buddy) in &mut self.buddies {
            if self.paused || self.in_conversation.contains(&owner) {
                if buddy.speed > 0. { motions.push(stop(owner, std::mem::take(&mut buddy.speed))); }
                continue;
            }
            if self.routes.contains_key(&owner) {
                buddy.speed = 0.;
                continue;
            }
            let Some(target) = buddy.target else { continue };
            if retired.contains(&target) {
                if buddy.speed > 0. {
                    motions.push(stop(owner, std::mem::take(&mut buddy.speed)));
                }
                buddy.target = None;
                continue;
            }
            let Some(position) = super::em2_script_pose::position(&entities[owner]) else {
                continue;
            };
            let Some(goal) = super::em2_script_pose::position(&entities[target]) else {
                continue;
            };
            let [x, z] = [goal[0] - position[0], goal[2] - position[2]];
            let distance = x.hypot(z);
            let previous = buddy.speed;
            if distance <= self.follow.near_distance.max(f32::EPSILON) {
                if previous > 0. {
                    motions.push(stop(owner, previous));
                }
                buddy.speed = 0.;
                buddy.blocked = false;
                continue;
            }
            let maximum = if distance >= self.follow.distant_distance {
                self.follow.distant_speed
            } else {
                self.follow.close_speed
            };
            let travel = (maximum * delta).min(distance - self.follow.near_distance);
            if travel <= 0. {
                continue;
            }
            let direction = [x / distance, 0., z / distance];
            let pose = ground_step(collision, position, direction, travel, 1.)?;
            buddy.blocked = pose.is_none();
            buddy.speed = if buddy.blocked { 0. } else { travel / delta };
            if pose.is_some() || previous > 0. {
                motions.push(Motion {
                    owner,
                    previous,
                    speed: buddy.speed,
                    patrol_speed: maximum,
                    pose,
                });
            }
        }
        Ok(())
    }

    pub fn summary(&self, entities: &[RuntimeEntity]) -> serde_json::Value {
        serde_json::json!({"reached": self.reached, "paused":self.paused, "conversation_actors":self.in_conversation.len(), "active": self.routes.iter().map(|(&owner, route)| {
            serde_json::json!({"entity": entities[owner].name, "node": entities[route.target].name,
                "stage": route.phase, "speed": route.speed, "blocked": route.blocked,
                "position": super::em2_script_pose::position(&entities[owner])})
        }).collect::<Vec<_>>(), "buddies": self.buddies.iter().map(|(&owner, buddy)| serde_json::json!({
            "entity": entities[owner].name, "following": buddy.target.map(|target| &entities[target].name),
            "wander_enabled": buddy.wander_enabled, "speed": buddy.speed, "blocked": buddy.blocked,
            "position": super::em2_script_pose::position(&entities[owner]),
        })).collect::<Vec<_>>()})
    }
}
