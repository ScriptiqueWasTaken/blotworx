//! Retail `MickeyPlayerMotionController` ledge detection (`REL 0x09a110..0x09b718`)
//! and `hkpCharacterStateLedgeGrab` State 8 (`REL 0x220a0c..0x2214f8`) +
//! `hkpCharacterStateLedgeJump` State 12 (`REL 0x2214fc..0x221a44`).
use super::physics::{Collision, V};

/// Authored `MickeyPlayerMotionControllerComponent` ledge-grab properties.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Settings {
    pub enabled: bool,
    pub height: f32,
    pub translate_speed: f32,
    pub max_grab_distance: f32,
    pub max_save_distance: f32,
    pub max_save_distance_side: f32,
    pub max_velocity_check_backwards: f32,
    pub min_distance_off_ground: f32,
    pub only_in_front: bool,
    pub allow_sidle: bool,
    pub allow_during_double_jump: bool,
    pub min_double_jump_time: f32,
    pub use_button: bool,
    pub fit_shape_height: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            height: 0.2,
            translate_speed: 7.5,
            max_grab_distance: 0.35,
            max_save_distance: 1.0,
            max_save_distance_side: 0.01,
            max_velocity_check_backwards: 4.0,
            min_distance_off_ground: 1.5,
            only_in_front: false,
            allow_sidle: false,
            allow_during_double_jump: false,
            min_double_jump_time: 0.25,
            use_button: false,
            fit_shape_height: 0.7,
        }
    }
}

/// Retail State 8 (`+0x70`) sub-states (`REL 0x2213c8..0x2214f8`) and State 12.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// State 8 `+0x70 = 0..1`: translating from air catch point to hang point (`REL 0x220d74..0x220f04`).
    Reaching,
    /// State 8 `+0x70 = 2`: hanging on the ledge awaiting mantle, sideways ledge jump, or drop (`REL 0x221034..0x221308`).
    Hanging,
    /// State 8 `+0x70 = 3`: mantling up onto the ledge top until `EVENT_Stop_Mantle` (`0x1b`, `REL 0x096f28..0x097128`).
    Mantling,
    /// State 8 `+0x70 = 4`: awaiting `EVENT_Ledge_Jumping` (`0x28`) before launching State 12 sideways jump (`REL 0x2212b8..0x221308`).
    PreparingSideJump { direction: i32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// `EVENT_Start_Trying_Ledge_Grab` (`0x18`, `REL 0x221418`).
    StartTrying,
    /// `EVENT_Start_Ledge_Grab` (`0x19`, `REL 0x220e3c`).
    Reached,
    /// `EVENT_Start_Mantle` (`0x1a`, `REL 0x2211d4`).
    StartMantle,
    /// Completed mantle (`EVENT_Stop_Mantle` `0x1b` at `REL 0x096f28` or standalone physics fallback).
    MantleFinished,
    /// `EVENT_Start_Ledge_Jump` (`0x27`, `REL 0x2212e4`) with `VAR_LedgeJump_Direction` (`9` = `1` right / `2` left).
    StartLedgeJump { direction: i32 },
    /// Drop off ledge (`VAR_LedgeJump_Direction = 0` + `EVENT_Start_InAir` `0x0a`, `REL 0x221248..0x221290`).
    Drop,
}

#[derive(Clone, Copy, Debug)]
pub struct Active {
    pub phase: Phase,
    /// World-space target position while hanging (`[wall_hit.x, ledge_y - 0.70, wall_hit.z]`, `REL 0x09b658`, `0x220d2c`).
    pub hang_position: V,
    /// World-space position on top of the ledge after mantling (`-0.02 * right + 0.25 * forward`, `REL 0x096f90..0x0970a4`).
    pub top_position: V,
    /// Horizontal outward normal of the grabbed wall (points away from wall toward Mickey).
    pub wall_normal: V,
    /// Facing yaw pointing into the ledge wall (`atan2(-n.x, -n.z)`).
    pub facing_yaw: f32,
    /// Collision owner of the grabbed ledge body.
    pub owner: usize,
    /// Last sampled world position of the grabbed entity (for moving-platform carry).
    pub owner_position: Option<V>,
    /// Remaining timeout for reaching (`MickeyMaxLedgeGrabStartTime = 0.10`, `REL 0x220b34`) or standalone mantle fallback.
    pub timer: f32,
    /// Set when `MickeyBehavior.hkx` emits `EVENT_Done_Ledge_Grab_Reach` (`0x1c`, `REL 0x097130 -> 0x2214d8`).
    pub reach_done: bool,
    /// Set when `MickeyBehavior.hkx` emits `EVENT_Stop_Mantle` (`0x1b`, `REL 0x096f28 -> 0x2214c0`).
    pub mantle_done: bool,
    /// Set when `MickeyBehavior.hkx` emits `EVENT_Ledge_Jumping` (`0x28`, `REL 0x097168 -> 0x2214cc`).
    pub side_jump_launch: bool,
}

#[derive(Clone, Debug, Default)]
pub struct State {
    pub active: Option<Active>,
    /// Brief cooldown after releasing/jumping from a ledge so Mickey does not re-grab immediately (`REL 0x09a5b8`).
    pub cooldown: f32,
    /// Current `VAR_LedgeJump_Direction` (`9`: `0` none, `1` right, `2` left).
    pub ledge_jump_direction: i32,
    /// One-tick animation event produced by the ledge state machine.
    pub event: Option<Event>,
}

/// Result of stepping an active ledge grab for one fixed simulation tick.
#[derive(Clone, Copy, Debug)]
pub enum StepOutcome {
    /// Stay in State 8: write `position`, `velocity`, and `yaw`.
    Hold { position: V, velocity: V, yaw: f32 },
    /// Transition to State 12 (`LedgeJump`) / airborne launch with sideways + upward velocity (`REL 0x2218c0..0x221988`).
    Jump { position: V, velocity: V, yaw: f32 },
    /// Finished mantling onto top of ledge (`State 8 +0x70 == 6 -> State 0`, `REL 0x22130c..0x22131c`).
    MantleFinished { position: V, yaw: f32 },
    /// Release into `InAir` (`State 2`, `REL 0x22127c..0x22128c`).
    Drop { position: V, velocity: V },
}

/// Authored `mickey_collision_hull.json` outer horizontal radius (`0.39` core + `0.05` convex margin).
const HULL_OUTER_RADIUS: f32 = 0.44;
const CHARACTER_RADIUS: f32 = 0.26;
const CHARACTER_HEIGHT: f32 = 1.05;
/// `REL 0x09a618` (`s2+0x364 = 0.001f`): reject ledge grabs while ascending.
const MAX_VERTICAL_SPEED_FOR_GRAB: f32 = 0.001;
/// `MickeyFeetToHandsInLedgeGrab` (`REL 0x220ab8..0x220ad0`).
const FEET_TO_HANDS_IN_LEDGE_GRAB: f32 = 0.70;
/// `MickeyMaxLedgeGrabStartTime` (`REL 0x220b34..0x220b50`).
const MAX_LEDGE_GRAB_START_TIME: f32 = 0.10;
/// `LedgeJump_Movement` (`REL 0x2215a8..0x2215b4`).
const LEDGE_JUMP_MOVEMENT: f32 = 3.5;
/// `LedgeJump_Lift` (`REL 0x221640..0x221660`).
const LEDGE_JUMP_LIFT: f32 = 8.0;
/// Mantle clip duration fallback for headless physics tests without `MickeyBehavior.hkx` (`EVENT_Stop_Mantle` overrides in live play).
const MANTLE_DURATION: f32 = 0.533;
const RELEASE_COOLDOWN: f32 = 0.35;
/// `cos(45°)` stick threshold from `REL 0x221140..0x221258`.
const COS_45_DEG: f32 = std::f32::consts::FRAC_1_SQRT_2;

fn normalize_xz(v: V) -> Option<V> {
    let len = v[0].hypot(v[2]);
    (len > 1e-4).then(|| [v[0] / len, 0.0, v[2] / len])
}

impl State {
    pub fn reset(&mut self) {
        self.active = None;
        self.cooldown = 0.0;
        self.ledge_jump_direction = 0;
        self.event = None;
    }

    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    pub fn tick_cooldown(&mut self, dt: f32) {
        self.event = None;
        if self.cooldown > 0.0 {
            self.cooldown = (self.cooldown - dt).max(0.0);
        }
    }

    /// `REL 0x097130 -> 0x2214d8`: `EVENT_Done_Ledge_Grab_Reach` (`0x1c`) from `MickeyBehavior.hkx`.
    pub fn notify_done_reach(&mut self) {
        if let Some(active) = &mut self.active {
            active.reach_done = true;
        }
    }

    /// `REL 0x096f28 -> 0x2214c0`: `EVENT_Stop_Mantle` (`0x1b`) from `MickeyBehavior.hkx`.
    pub fn notify_stop_mantle(&mut self) {
        if let Some(active) = &mut self.active {
            active.mantle_done = true;
        }
    }

    /// `REL 0x097168 -> 0x2214cc`: `EVENT_Ledge_Jumping` (`0x28`) from `MickeyBehavior.hkx`.
    pub fn notify_ledge_jumping(&mut self) {
        if let Some(active) = &mut self.active {
            active.side_jump_launch = true;
        }
    }

    /// `REL 0x09717c -> 0x2214e4`: `EVENT_Cancel_Ledge_Jump` (`0x2a`) from `MickeyBehavior.hkx`.
    pub fn notify_cancel_ledge_jump(&mut self) {
        if let Some(active) = &mut self.active {
            if matches!(active.phase, Phase::PreparingSideJump { .. }) {
                active.phase = Phase::Hanging;
                self.ledge_jump_direction = 0;
            }
        }
    }

    /// `REL 0x09a53c..0x09b718`: probe for a grabbable ledge while airborne.
    #[allow(clippy::too_many_arguments)]
    pub fn try_detect(
        &mut self,
        world: &Collision,
        settings: &Settings,
        gate_enabled: bool,
        position: V,
        velocity: V,
        yaw: f32,
        max_slope_cos: f32,
    ) -> bool {
        if !settings.enabled || !gate_enabled || self.active.is_some() || self.cooldown > 0.0 {
            return false;
        }
        // REL 0x09a618 (s2+0x364 = 0.001f): only catch when vertical velocity <= 0.001.
        if velocity[1] > MAX_VERTICAL_SPEED_FOR_GRAB {
            return false;
        }
        // REL 0x09a88c..0x09a8cc: reject when closer to ground than MinDistanceOffGround.
        if settings.min_distance_off_ground > 0.0 {
            let ground_origin = [position[0], position[1] + 0.1, position[2]];
            if world
                .ray_hit(ground_origin, [0.0, -1.0, 0.0], settings.min_distance_off_ground)
                .is_some()
            {
                return false;
            }
        }
        let forward = [yaw.sin(), 0.0, yaw.cos()];
        // Right-handed Y-up: right = cross(forward, up) = [-forward.z, 0, forward.x].
        let right = [-forward[2], 0.0, forward[0]];
        let horiz_speed = velocity[0].hypot(velocity[2]);
        let grab_dist = CHARACTER_RADIUS + settings.max_grab_distance;
        let side_dist = CHARACTER_RADIUS + settings.max_grab_distance * 0.85;

        // REL 0x09a8d0..0x09aa80: test front, sides, and back (when speed <= MaxVelocityCheckBackwards).
        let mut probes: [Option<(V, f32)>; 4] = [None; 4];
        let mut count = 0;
        probes[count] = Some((forward, grab_dist));
        count += 1;
        if !settings.only_in_front {
            probes[count] = Some((right, side_dist));
            count += 1;
            probes[count] = Some(([-right[0], 0.0, -right[2]], side_dist));
            count += 1;
            if horiz_speed <= settings.max_velocity_check_backwards {
                probes[count] = Some(([-forward[0], 0.0, -forward[2]], side_dist));
                count += 1;
            }
        }

        for probe in probes[..count].iter().flatten() {
            if let Some(found) = Self::probe_direction(
                world,
                settings,
                position,
                probe.0,
                probe.1,
                max_slope_cos,
            ) {
                self.active = Some(found);
                self.ledge_jump_direction = 0;
                self.event = Some(Event::StartTrying);
                return true;
            }
        }
        false
    }

    fn probe_direction(
        world: &Collision,
        settings: &Settings,
        position: V,
        dir: V,
        max_dist: f32,
        max_slope_cos: f32,
    ) -> Option<Active> {
        // REL 0x09ae60..0x09b514: probe upper-body wall contact (`CanLedgeGrab` owner check + steep wall normal).
        let wall_hit = [0.80_f32, 0.62, 0.44]
            .into_iter()
            .find_map(|frac| {
                let wall_origin = [position[0], position[1] + CHARACTER_HEIGHT * frac, position[2]];
                let hit = world.ray_hit(wall_origin, dir, max_dist)?;
                (hit.normal[1].abs() <= 0.50 && world.owner_allows_ledge_grab(hit.owner))
                    .then_some(hit)
            })?;
        let wall_normal = normalize_xz(wall_hit.normal)?;
        // REL 0x220ce0: wall normal must oppose probe direction (`MickeyMaxAngleStartLedgeGrab = 30°`, cos(30°) = 0.866; allow oblique approach up to 60°).
        if wall_normal[0] * dir[0] + wall_normal[2] * dir[2] > -0.50 {
            return None;
        }

        // REL 0x09acf0 & 0x09b54c..0x09b578: downward ray just past the wall face to locate the walkable ledge top.
        let inset = 0.15;
        let top_start_y = position[1] + CHARACTER_HEIGHT + 0.45;
        let top_min_y = position[1] + FEET_TO_HANDS_IN_LEDGE_GRAB - settings.height - 0.15;
        let top_probe_len = (top_start_y - top_min_y).max(0.2);
        let top_origin = [
            wall_hit.position[0] - wall_normal[0] * inset,
            top_start_y,
            wall_hit.position[2] - wall_normal[2] * inset,
        ];
        let top_hit = world.ray_hit(top_origin, [0.0, -1.0, 0.0], top_probe_len)?;
        if top_hit.distance <= 0.02
            || top_hit.normal[1] < max_slope_cos
            || !world.owner_allows_ledge_grab(top_hit.owner)
        {
            return None;
        }
        let ledge_y = top_hit.position[1];
        let dy = ledge_y - position[1];
        if !(0.45..=CHARACTER_HEIGHT + 0.40).contains(&dy) {
            return None;
        }

        // REL 0x09a720 & 0x09afd4: verify vertical clearance (`LedgeGrabFitShapeHeight`, default 0.70m) above ledge top.
        let clearance_origin = [top_origin[0], ledge_y + 0.05, top_origin[2]];
        if settings.fit_shape_height > 0.05
            && world
                .ray_hit(clearance_origin, [0.0, 1.0, 0.0], settings.fit_shape_height)
                .is_some()
        {
            return None;
        }

        // REL 0x09b16c..0x09b288: verify hang body clearance in front of the wall at `0.1 + CHARACTER_RADIUS`.
        let hang_check_origin = [
            wall_hit.position[0] + wall_normal[0] * (0.10 + CHARACTER_RADIUS),
            ledge_y - FEET_TO_HANDS_IN_LEDGE_GRAB + 0.05,
            wall_hit.position[2] + wall_normal[2] * (0.10 + CHARACTER_RADIUS),
        ];
        if world
            .ray_hit(hang_check_origin, [0.0, 1.0, 0.0], FEET_TO_HANDS_IN_LEDGE_GRAB - 0.10)
            .is_some()
        {
            return None;
        }

        // REL 0x09b658..0x09b66c & REL 0x220cfc..0x220d30:
        // State 8 +0x80 stores `[wall_hit.x, ledge_y, wall_hit.z]`, and hang target is `ledge_y - 0.70` (`MickeyFeetToHandsInLedgeGrab`).
        // Offset horizontally by `CHARACTER_RADIUS` (0.26m) while hanging so hands touch the wall cleanly without burying torso geometry.
        let into_wall = [-wall_normal[0], 0.0, -wall_normal[2]];
        let right = [-into_wall[2], 0.0, into_wall[0]];
        let hang_position = [
            wall_hit.position[0] + wall_normal[0] * CHARACTER_RADIUS,
            ledge_y - FEET_TO_HANDS_IN_LEDGE_GRAB,
            wall_hit.position[2] + wall_normal[2] * CHARACTER_RADIUS,
        ];
        // REL 0x096f90..0x0970a4 (`EVENT_Stop_Mantle`): `-0.02 * right + 0.25 * forward` past the lip onto the ledge top.
        let top_position = [
            wall_hit.position[0] + into_wall[0] * 0.25 - right[0] * 0.02,
            ledge_y + 0.02,
            wall_hit.position[2] + into_wall[2] * 0.25 - right[2] * 0.02,
        ];
        let facing_yaw = into_wall[0].atan2(into_wall[2]);

        Some(Active {
            phase: Phase::Reaching,
            hang_position,
            top_position,
            wall_normal,
            facing_yaw,
            owner: top_hit.owner,
            owner_position: None,
            timer: MAX_LEDGE_GRAB_START_TIME,
            reach_done: false,
            mantle_done: false,
            side_jump_launch: false,
        })
    }

    /// Translate the active ledge grab along with a moving ledge entity (`REL 0x220c00..0x220c80`).
    pub fn carry_with_owner(&mut self, current_owner_pos: V) -> Option<V> {
        let active = self.active.as_mut()?;
        let delta = if let Some(prev) = active.owner_position {
            let d = [
                current_owner_pos[0] - prev[0],
                current_owner_pos[1] - prev[1],
                current_owner_pos[2] - prev[2],
            ];
            if d[0] * d[0] + d[1] * d[1] + d[2] * d[2] > 1e-10 {
                for i in 0..3 {
                    active.hang_position[i] += d[i];
                    active.top_position[i] += d[i];
                }
                Some(d)
            } else {
                None
            }
        } else {
            None
        };
        active.owner_position = Some(current_owner_pos);
        delta
    }

    /// `REL 0x220b7c..0x221a44`: advance State 8 (`Reaching` -> `Hanging` -> `Mantling` / `SideJump` / `Drop`).
    pub fn step(
        &mut self,
        settings: &Settings,
        position: V,
        desired_dir: V,
        jump_pressed: bool,
        _jump_speed: f32,
        dt: f32,
    ) -> Option<StepOutcome> {
        let active = self.active.as_mut()?;
        match active.phase {
            Phase::Reaching => {
                // REL 0x220d74..0x220f04: translate to hang_position at LedgeGrabTranslateSpeed within MickeyMaxLedgeGrabStartTime (0.10s).
                let dx = active.hang_position[0] - position[0];
                let dy = active.hang_position[1] - position[1];
                let dz = active.hang_position[2] - position[2];
                let dist = (dx * dx + dy * dy + dz * dz).sqrt();
                let speed = settings.translate_speed.max(1.0);
                active.timer -= dt;
                if dist <= speed * dt || active.timer <= 0.0 || active.reach_done {
                    let hang = active.hang_position;
                    let yaw = active.facing_yaw;
                    active.phase = Phase::Hanging;
                    self.event = Some(Event::Reached);
                    Some(StepOutcome::Hold {
                        position: hang,
                        velocity: [0.0; 3],
                        yaw,
                    })
                } else {
                    let inv = speed / dist;
                    let velocity = [dx * inv, dy * inv, dz * inv];
                    let next = [
                        position[0] + velocity[0] * dt,
                        position[1] + velocity[1] * dt,
                        position[2] + velocity[2] * dt,
                    ];
                    Some(StepOutcome::Hold {
                        position: next,
                        velocity,
                        yaw: active.facing_yaw,
                    })
                }
            }
            Phase::Hanging => {
                let hang = active.hang_position;
                let yaw = active.facing_yaw;
                let into_wall = [-active.wall_normal[0], 0.0, -active.wall_normal[2]];
                // Right-handed Y-up: right = cross(into_wall, up) = [-into_wall.z, 0, into_wall.x].
                let right = [-into_wall[2], 0.0, into_wall[0]];
                let stick_len = desired_dir[0].hypot(desired_dir[2]);
                let (forward_dot, right_dot) = if stick_len > 0.35 {
                    (
                        (desired_dir[0] * into_wall[0] + desired_dir[2] * into_wall[2]) / stick_len,
                        (desired_dir[0] * right[0] + desired_dir[2] * right[2]) / stick_len,
                    )
                } else {
                    (0.0, 0.0)
                };

                // REL 0x2212a8..0x2212f0: sideways ledge jump when pushing stick left/right (45°..135°) + pressing Jump.
                if jump_pressed && stick_len > 0.35 && forward_dot.abs() <= COS_45_DEG {
                    let direction = if right_dot >= 0.0 { 1 } else { 2 };
                    active.phase = Phase::PreparingSideJump { direction };
                    active.timer = 0.15;
                    self.ledge_jump_direction = direction;
                    self.event = Some(Event::StartLedgeJump { direction });
                    return Some(StepOutcome::Hold {
                        position: hang,
                        velocity: [0.0; 3],
                        yaw,
                    });
                }

                // REL 0x22117c..0x2211e0: CharacterControllerJumpFromMantle defaults to 0, so pressing Jump
                // OR pushing stick < 45° toward the wall enters Mantle (`+0x70 = 3`) and sends `EVENT_Start_Mantle` (`0x1a`)!
                if jump_pressed || (stick_len > 0.35 && forward_dot > COS_45_DEG) {
                    active.phase = Phase::Mantling;
                    active.timer = MANTLE_DURATION;
                    active.mantle_done = false;
                    self.event = Some(Event::StartMantle);
                    return Some(StepOutcome::Hold {
                        position: hang,
                        velocity: [0.0; 3],
                        yaw,
                    });
                }

                // REL 0x221248..0x221290: pushing stick > 135° away from wall drops into State 2 (`InAir`).
                // Clear Mickey's full convex hull (`HULL_OUTER_RADIUS` = 0.44m) from the wall before Box3D resumes.
                if stick_len > 0.35 && forward_dot < -COS_45_DEG {
                    let wall_normal = active.wall_normal;
                    let clear = (HULL_OUTER_RADIUS - CHARACTER_RADIUS + 0.02).max(0.0);
                    let drop_pos = [
                        hang[0] + wall_normal[0] * clear,
                        hang[1],
                        hang[2] + wall_normal[2] * clear,
                    ];
                    let away = [wall_normal[0] * 0.5, 0.0, wall_normal[2] * 0.5];
                    self.active = None;
                    self.cooldown = RELEASE_COOLDOWN;
                    self.ledge_jump_direction = 0;
                    self.event = Some(Event::Drop);
                    return Some(StepOutcome::Drop {
                        position: drop_pos,
                        velocity: away,
                    });
                }

                Some(StepOutcome::Hold {
                    position: hang,
                    velocity: [0.0; 3],
                    yaw,
                })
            }
            Phase::PreparingSideJump { direction } => {
                // REL 0x2212f4..0x221304 & State 12 REL 0x2218c0..0x221988:
                // Launch on `EVENT_Ledge_Jumping` (`0x28`) with LedgeJump_Movement (3.5) and LedgeJump_Lift (8.0).
                active.timer -= dt;
                let hang = active.hang_position;
                let yaw = active.facing_yaw;
                if active.side_jump_launch || active.timer <= 0.0 {
                    let wall_normal = active.wall_normal;
                    let into_wall = [-wall_normal[0], 0.0, -wall_normal[2]];
                    let right = [-into_wall[2], 0.0, into_wall[0]];
                    let sign = if direction == 1 { 1.0 } else { -1.0 };
                    let launch = [
                        right[0] * sign * LEDGE_JUMP_MOVEMENT,
                        LEDGE_JUMP_LIFT,
                        right[2] * sign * LEDGE_JUMP_MOVEMENT,
                    ];
                    let launch_yaw = launch[0].atan2(launch[2]);
                    let clear = (HULL_OUTER_RADIUS - CHARACTER_RADIUS + 0.02).max(0.0);
                    self.active = None;
                    self.cooldown = RELEASE_COOLDOWN;
                    return Some(StepOutcome::Jump {
                        position: [
                            hang[0] + wall_normal[0] * clear,
                            hang[1] + 0.10,
                            hang[2] + wall_normal[2] * clear,
                        ],
                        velocity: launch,
                        yaw: launch_yaw,
                    });
                }
                Some(StepOutcome::Hold {
                    position: hang,
                    velocity: [0.0; 3],
                    yaw,
                })
            }
            Phase::Mantling => {
                // REL 0x096f28..0x097128 & REL 0x22130c..0x22131c:
                // Complete immediately when `MickeyBehavior.hkx` delivers `EVENT_Stop_Mantle` (`0x1b`),
                // or at MANTLE_DURATION in standalone physics tests without a behavior graph.
                active.timer -= dt;
                let yaw = active.facing_yaw;
                if active.mantle_done || active.timer <= 0.0 {
                    let top = active.top_position;
                    self.active = None;
                    self.cooldown = 0.25;
                    self.ledge_jump_direction = 0;
                    self.event = Some(Event::MantleFinished);
                    Some(StepOutcome::MantleFinished { position: top, yaw })
                } else {
                    let t = (1.0 - (active.timer / MANTLE_DURATION).clamp(0.0, 1.0)).clamp(0.0, 1.0);
                    let y_t = (t * 1.35).min(1.0);
                    let xz_t = ((t - 0.35) / 0.65).clamp(0.0, 1.0);
                    let pos = [
                        active.hang_position[0]
                            + (active.top_position[0] - active.hang_position[0]) * xz_t,
                        active.hang_position[1]
                            + (active.top_position[1] - active.hang_position[1]) * y_t,
                        active.hang_position[2]
                            + (active.top_position[2] - active.hang_position[2]) * xz_t,
                    ];
                    Some(StepOutcome::Hold {
                        position: pos,
                        velocity: [0.0; 3],
                        yaw,
                    })
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blotworx::physics::Triangle;

    fn ledge_world(ledge_y: f32, floor_y: Option<f32>) -> Collision {
        let mut tris = vec![
            // Vertical wall at z = 0 facing -Z ([0, 0, -1])
            Triangle { p: [[-2.0, 0.0, 0.0], [2.0, ledge_y, 0.0], [2.0, 0.0, 0.0]] },
            Triangle { p: [[-2.0, 0.0, 0.0], [-2.0, ledge_y, 0.0], [2.0, ledge_y, 0.0]] },
            // Top ledge platform at y = ledge_y facing +Y ([0, 1, 0])
            Triangle { p: [[-2.0, ledge_y, 0.0], [-2.0, ledge_y, 2.0], [2.0, ledge_y, 2.0]] },
            Triangle { p: [[-2.0, ledge_y, 0.0], [2.0, ledge_y, 2.0], [2.0, ledge_y, 0.0]] },
        ];
        if let Some(fy) = floor_y {
            tris.push(Triangle { p: [[-4.0, fy, -4.0], [-4.0, fy, 4.0], [4.0, fy, 4.0]] });
            tris.push(Triangle { p: [[-4.0, fy, -4.0], [4.0, fy, 4.0], [4.0, fy, -4.0]] });
        }
        Collision::new(tris).unwrap()
    }

    #[test]
    fn detects_reaches_hangs_and_mantles_ledge() {
        let world = ledge_world(3.0, None);
        let settings = Settings::default();
        let mut state = State::default();
        let pos = [0.0, 2.25, -0.45];
        let max_slope_cos = 39.0f32.to_radians().cos();

        assert!(state.try_detect(&world, &settings, true, pos, [0.0, -1.0, 0.0], 0.0, max_slope_cos));
        assert_eq!(state.event, Some(Event::StartTrying));
        let active = state.active.unwrap();
        assert_eq!(active.phase, Phase::Reaching);
        assert!((active.hang_position[1] - (3.0 - FEET_TO_HANDS_IN_LEDGE_GRAB)).abs() < 1e-4);

        let mut cur = pos;
        for _ in 0..20 {
            state.tick_cooldown(1.0 / 30.0);
            if let Some(StepOutcome::Hold { position, .. }) =
                state.step(&settings, cur, [0.0; 3], false, 9.0, 1.0 / 30.0)
            {
                cur = position;
            }
            if state.active.is_some_and(|a| a.phase == Phase::Hanging) {
                break;
            }
        }
        assert_eq!(state.active.unwrap().phase, Phase::Hanging);

        state.tick_cooldown(1.0 / 30.0);
        let outcome = state.step(&settings, cur, [0.0, 0.0, 1.0], false, 9.0, 1.0 / 30.0);
        assert!(matches!(outcome, Some(StepOutcome::Hold { .. })));
        assert_eq!(state.event, Some(Event::StartMantle));
        assert_eq!(state.active.unwrap().phase, Phase::Mantling);

        let mut finished = None;
        for _ in 0..25 {
            state.tick_cooldown(1.0 / 30.0);
            match state.step(&settings, cur, [0.0; 3], false, 9.0, 1.0 / 30.0) {
                Some(StepOutcome::Hold { position, .. }) => cur = position,
                Some(StepOutcome::MantleFinished { position, .. }) => {
                    finished = Some(position);
                    break;
                }
                _ => {}
            }
        }
        let top = finished.expect("Mantle did not finish");
        assert!(top[1] >= 3.0 && top[2] > 0.2, "Unexpected top pos: {top:?}");
        assert!(!state.is_active());
    }

    #[test]
    fn rejects_ledge_when_too_close_to_ground() {
        let world = ledge_world(3.0, Some(1.5));
        let mut state = State::default();
        assert!(!state.try_detect(
            &world,
            &Settings::default(),
            true,
            [0.0, 2.25, -0.45],
            [0.0, -1.0, 0.0],
            0.0,
            39.0f32.to_radians().cos(),
        ));
    }
}
