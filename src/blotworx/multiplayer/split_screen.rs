//! Local 2-player Split-Screen runtime shared by both Epic Mickey and Epic Mickey 2.
//!
//! Runs two independent local players in one engine instance and one shared world:
//! - Independent controls, aim, camera, and viewport-confined HUD
//! - Seamless P2 join / leave and controller hot-plug / reconnect
//! - Automatic full-screen merge during cinematics, pre-rendered movies, and shared dialogue
//! - Independent deaths/respawns and shared checkpoint reload when both players fall
//! - Safe area-unload relocation so neither player is stranded when streaming unloads a zone

use crate::blotworx::{controller, ears, input, physics};
use crate::render_support::viewport3d::{self, Viewport3DState};
use egui::{Color32, Pos2, Rect, RichText, Stroke};
use std::collections::HashMap;

/// Runtime state for Local Player 2 in split-screen co-op.
pub struct LocalSplitScreen {
    pub active: bool,
    pub horizontal: bool,
    pub p2_controller: Option<controller::Controller>,
    pub p2_camera: Viewport3DState,
    pub p2_aim: [f32; 2],
    pub p2_prev_buttons: u16,
    pub p2_jump_pending: bool,
    pub p2_health: i32,
    pub p2_max_health: i32,
    pub p2_paint: f32,
    pub p2_thinner: f32,
    pub p2_dead_timer: f32,
    pub p2_anim_time: f32,
    pub p2_spin_timer: f32,
    pub p2_spraying_ink: Option<usize>,
    pub p2_last_actions: input::P2Actions,
    pub pad_slots: [Option<u32>; 2],
    pub reconnect_notice: Option<(String, f32)>,
    pub p2_relocations: u64,
    /// Per-viewport Mickey ear poses so both P1 and P2 ears billboard authentically
    /// to each viewer's own camera without cross-camera state fights.
    pub p1_view_p2_ears: Option<ears::Pose>,
    pub p2_view_p1_ears: Option<ears::Pose>,
    pub p2_view_p2_ears: Option<ears::Pose>,
    /// EM2 Oswald base draw transforms when P2 takes direct control of Oswald.
    pub em2_oswald_origin: Option<[f32; 16]>,
    pub em2_oswald_draws: HashMap<usize, [f32; 16]>,
}

impl Default for LocalSplitScreen {
    fn default() -> Self {
        Self {
            active: false,
            horizontal: false,
            p2_controller: None,
            p2_camera: Self::clean_camera(60.0),
            p2_aim: [0.5, 0.5],
            p2_prev_buttons: 0,
            p2_jump_pending: false,
            p2_health: 5,
            p2_max_health: 5,
            p2_paint: 30.0,
            p2_thinner: 30.0,
            p2_dead_timer: 0.0,
            p2_anim_time: 0.0,
            p2_spin_timer: 0.0,
            p2_spraying_ink: None,
            p2_last_actions: input::P2Actions::default(),
            pad_slots: [None, None],
            reconnect_notice: None,
            p2_relocations: 0,
            p1_view_p2_ears: None,
            p2_view_p1_ears: None,
            p2_view_p2_ears: None,
            em2_oswald_origin: None,
            em2_oswald_draws: HashMap::new(),
        }
    }
}

impl LocalSplitScreen {
    fn clean_camera(fov: f32) -> Viewport3DState {
        let mut cam = Viewport3DState::default();
        cam.show_grid = false;
        cam.show_limitations = false;
        cam.show_markers = false;
        cam.show_labels = false;
        cam.distance = 5.0;
        cam.fov_degrees = fov;
        cam
    }

    pub fn join(&mut self, p1_pos: [f32; 3], p1_yaw: f32, motion: physics::Motion, fov: f32) {
        let offset = [
            p1_pos[0] + p1_yaw.cos() * 1.35,
            p1_pos[1] + 0.25,
            p1_pos[2] - p1_yaw.sin() * 1.35,
        ];
        let mut ctrl = controller::Controller::new(physics::Player::new(offset, motion));
        ctrl.player.yaw = p1_yaw;
        ctrl.camera_yaw = p1_yaw + std::f32::consts::FRAC_PI_2;
        ctrl.camera_pitch = 0.24;
        self.p2_camera = Self::clean_camera(fov);
        self.p2_camera.camera_target = [offset[0], offset[1] + 1.0, offset[2]];
        self.p2_camera.yaw = ctrl.camera_yaw;
        self.p2_camera.pitch = ctrl.camera_pitch;
        self.p2_controller = Some(ctrl);
        self.p2_health = self.p2_max_health;
        self.p2_paint = 30.0;
        self.p2_thinner = 30.0;
        self.p2_dead_timer = 0.0;
        self.p2_anim_time = 0.0;
        self.p1_view_p2_ears = None;
        self.p2_view_p1_ears = None;
        self.p2_view_p2_ears = None;
        self.em2_oswald_origin = None;
        self.em2_oswald_draws.clear();
        self.active = true;
    }

    pub fn leave(&mut self) {
        self.active = false;
        self.p2_controller = None;
        self.p2_dead_timer = 0.0;
        self.p1_view_p2_ears = None;
        self.p2_view_p1_ears = None;
        self.p2_view_p2_ears = None;
        self.em2_oswald_origin = None;
        self.em2_oswald_draws.clear();
    }

    /// Synchronize all rendering flags, shadow frames, clip planes, and graphics profiles from
    /// P1's primary camera so P2's camera renders the complete world with identical lighting,
    /// projected shadows, volume shadows, and Classic/Classic+/Remix settings.
    pub fn sync_camera_from(&mut self, primary: &Viewport3DState) {
        self.p2_camera.finish = primary.finish;
        self.p2_camera.smooth_textures = primary.smooth_textures;
        self.p2_camera.surfaces = primary.surfaces;
        self.p2_camera.fov_degrees = primary.fov_degrees;
        self.p2_camera.native_material = primary.native_material.clone();
        self.p2_camera.model_shadow = primary.model_shadow.clone();
        self.p2_camera.volume_shadow_mesh = primary.volume_shadow_mesh.clone();
        self.p2_camera.volume_shadows = primary.volume_shadows.clone();
        self.p2_camera.lighting_mode = primary.lighting_mode;
        self.p2_camera.render_mode = primary.render_mode;
        self.p2_camera.backface_culling = primary.backface_culling;
        self.p2_camera.flip_winding = primary.flip_winding;
        self.p2_camera.view_culling = primary.view_culling;
        self.p2_camera.near_clip = primary.near_clip;
        self.p2_camera.far_clip = primary.far_clip;
        self.p2_camera.limitations_overlay = primary.limitations_overlay;
        self.p2_camera.show_grid = false;
        self.p2_camera.show_limitations = false;
        self.p2_camera.show_markers = false;
        self.p2_camera.show_labels = false;
        self.p2_camera.camera_override = None;
    }

    /// Pull P2's orbit camera inward when walls lie between P2 and the desired camera eye,
    /// preventing walls from clipping behind P2's camera and turning invisible.
    pub fn update_p2_camera_distance(
        &mut self,
        max_distance: f32,
        resolve_distance: impl FnOnce([f32; 3], [f32; 3], f32) -> f32,
    ) {
        let (sy, cy) = self.p2_camera.yaw.sin_cos();
        let (sp, cp) = self.p2_camera.pitch.sin_cos();
        let dir = [cy * cp, sp, sy * cp];
        let clamped = resolve_distance(self.p2_camera.camera_target, dir, max_distance);
        self.p2_camera.distance = clamped.clamp(0.65, max_distance.max(0.65));
    }

    /// Compute P2's camera transform in Gamebryo's ear convention plus view matrix and billboard basis.
    pub fn p2_ear_camera(&self) -> (ears::EarTransform, [f32; 16], [f32; 3], [f32; 3], [f32; 3]) {
        let (sy, cy) = self.p2_camera.yaw.sin_cos();
        let (sp, cp) = self.p2_camera.pitch.sin_cos();
        let direction = [cy * cp, sp, sy * cp];
        let target = self.p2_camera.camera_target;
        let dist = self.p2_camera.distance;
        let eye = [
            target[0] + direction[0] * dist,
            target[1] + direction[1] * dist,
            target[2] + direction[2] * dist,
        ];
        let ear_cam = ears::EarTransform {
            rotation: [[-sy, -cy * sp, -cy * cp], [0., cp, -sp], [cy, -sy * sp, -sy * cp]],
            position: eye,
        };
        let view = viewport3d::look_at_matrix(eye, target, [0., 1., 0.]);
        let right = [sy, 0., -cy];
        let up = [-cy * sp, cp, -sy * sp];
        (ear_cam, view, eye, right, up)
    }

    /// World-space aim ray `(origin, unit_dir)` fired from P2's camera through P2's aim reticle.
    pub fn p2_aim_ray(&self) -> Option<([f32; 3], [f32; 3])> {
        let p2 = self.p2_controller.as_ref()?;
        let (_, _, eye, right, up) = self.p2_ear_camera();
        let target = self.p2_camera.camera_target;
        let fx = target[0] - eye[0];
        let fy = target[1] - eye[1];
        let fz = target[2] - eye[2];
        let fl = (fx * fx + fy * fy + fz * fz).sqrt().max(1e-5);
        let fwd = [fx / fl, fy / fl, fz / fl];
        let half_tan = (self.p2_camera.fov_degrees.to_radians() * 0.5).tan();
        let nx = (self.p2_aim[0] * 2.0 - 1.0) * half_tan * 0.9;
        let ny = (1.0 - self.p2_aim[1] * 2.0) * half_tan;
        let dx = fwd[0] + right[0] * nx + up[0] * ny;
        let dy = fwd[1] + right[1] * nx + up[1] * ny;
        let dz = fwd[2] + right[2] * nx + up[2] * ny;
        let dl = (dx * dx + dy * dy + dz * dz).sqrt().max(1e-5);
        let origin = [p2.player.position[0], p2.player.position[1] + 0.95, p2.player.position[2]];
        Some((origin, [dx / dl, dy / dl, dz / dl]))
    }

    pub fn p2_flags(&self) -> u8 {
        use super::protocol::{FLAG_GROUNDED, FLAG_JUMPING, FLAG_SPINNING, FLAG_SPRAY_PAINT, FLAG_SPRAY_THINNER};
        let mut f = 0u8;
        if let Some(p2) = self.p2_controller.as_ref() {
            if p2.player.grounded {
                f |= FLAG_GROUNDED;
            } else {
                f |= FLAG_JUMPING;
            }
        }
        if self.p2_spin_timer > 0.0 {
            f |= FLAG_SPINNING;
        }
        match self.p2_spraying_ink {
            Some(0) => f |= FLAG_SPRAY_PAINT,
            Some(1) => f |= FLAG_SPRAY_THINNER,
            _ => {}
        }
        f
    }

    /// Enforce solid capsule-vs-capsule collision between Player 1 and Player 2 so neither player
    /// can walk through the other. Respects world walls so separation never shoves a player out of bounds.
    pub fn resolve_player_collision(
        &mut self,
        p1: &mut physics::Player,
        collision: &physics::Collision,
    ) -> bool {
        if !self.active {
            return false;
        }
        let Some(p2_ctrl) = self.p2_controller.as_mut() else {
            return false;
        };
        let p2 = &mut p2_ctrl.player;
        let dy = p2.position[1] - p1.position[1];
        if dy.abs() > 1.35 {
            return false;
        }
        let dx = p2.position[0] - p1.position[0];
        let dz = p2.position[2] - p1.position[2];
        let dist_sq = dx * dx + dz * dz;
        const MIN_DIST: f32 = 0.84; // 2 * 0.42m character capsule radius
        if dist_sq >= MIN_DIST * MIN_DIST {
            return false;
        }
        let dist = dist_sq.sqrt();
        let (nx, nz) = if dist > 1e-4 {
            (dx / dist, dz / dist)
        } else {
            (p1.yaw.cos(), -p1.yaw.sin())
        };
        let overlap = MIN_DIST - dist;

        let clear_fraction = |origin: [f32; 3], delta: [f32; 3]| -> f32 {
            let probe_origin = [origin[0], origin[1] + 0.65, origin[2]];
            match collision.with_player_queries(|| collision.sphere_hits(probe_origin, delta, 0.28)) {
                Ok(hits) => hits
                    .iter()
                    .map(|h| h.fraction)
                    .filter(|f| f.is_finite() && *f >= 0.0)
                    .min_by(|a, b| a.total_cmp(b))
                    .map_or(1.0, |f| (f - 0.05).clamp(0.0, 1.0)),
                Err(_) => 1.0,
            }
        };

        let half = overlap * 0.5;
        let p1_want = [-nx * half, 0.0, -nz * half];
        let p2_want = [nx * half, 0.0, nz * half];
        let f1 = clear_fraction(p1.position, p1_want);
        let f2 = clear_fraction(p2.position, p2_want);
        let p1_shift = half * f1;
        let p2_shift = half * f2;
        // If one player is pressed against a wall, give the remaining separation to the other player.
        let rem = (overlap - p1_shift - p2_shift).max(0.0);
        let extra_p1 = if rem > 1e-4 && f1 > 0.5 {
            rem * clear_fraction(
                [p1.position[0] - nx * p1_shift, p1.position[1], p1.position[2] - nz * p1_shift],
                [-nx * rem, 0.0, -nz * rem],
            )
        } else {
            0.0
        };
        let extra_p2 = if rem - extra_p1 > 1e-4 && f2 > 0.5 {
            let r2 = rem - extra_p1;
            r2 * clear_fraction(
                [p2.position[0] + nx * p2_shift, p2.position[1], p2.position[2] + nz * p2_shift],
                [nx * r2, 0.0, nz * r2],
            )
        } else {
            0.0
        };

        let total_p1 = p1_shift + extra_p1;
        let total_p2 = p2_shift + extra_p2;
        p1.position[0] -= nx * total_p1;
        p1.position[2] -= nz * total_p1;
        p2.position[0] += nx * total_p2;
        p2.position[2] += nz * total_p2;

        // Cancel inward velocity components along the separation normal so players slide solidly.
        let v1_in = p1.velocity[0] * nx + p1.velocity[2] * nz;
        if v1_in > 0.0 {
            p1.velocity[0] -= nx * v1_in;
            p1.velocity[2] -= nz * v1_in;
        }
        let v2_in = p2.velocity[0] * (-nx) + p2.velocity[2] * (-nz);
        if v2_in > 0.0 {
            p2.velocity[0] += nx * v2_in;
            p2.velocity[2] += nz * v2_in;
        }

        self.p2_camera.camera_target = [p2.position[0], p2.position[1] + 1.1, p2.position[2]];
        true
    }

    /// Poll both controllers, handle hot-plug reconnect notices, and support Controller 2 Start join.
    pub fn poll_controllers(
        &mut self,
        dt: f32,
        p1_pos: [f32; 3],
        p1_yaw: f32,
        motion: &physics::Motion,
        fov: f32,
    ) -> (input::Pad, input::Pad) {
        let (p1_pad, p2_pad, slots) = input::poll_split_pads();
        if let Some((_, rem)) = &mut self.reconnect_notice {
            *rem -= dt;
            if *rem <= 0.0 {
                self.reconnect_notice = None;
            }
        }
        for i in 0..2 {
            if self.pad_slots[i].is_some() && slots[i].is_none() {
                self.reconnect_notice = Some((format!("Controller {} disconnected — reconnect to resume", i + 1), 4.0));
            } else if self.pad_slots[i].is_none() && slots[i].is_some() && self.active {
                self.reconnect_notice = Some((format!("Controller {} connected", i + 1), 2.5));
            }
        }
        self.pad_slots = slots;
        // Pressing Start (0x0010) on Controller 2 seamlessly joins P2!
        let p2_edges = p2_pad.buttons & !self.p2_prev_buttons;
        if !self.active && slots[1].is_some() && (p2_edges & 0x0010 != 0) {
            self.join(p1_pos, p1_yaw, motion.clone(), fov);
        }
        if p2_edges & 0x1000 != 0 {
            self.p2_jump_pending = true;
        }
        self.p2_prev_buttons = p2_pad.buttons;
        (p1_pad, p2_pad)
    }

    /// Compute split viewport rects; automatically merges to full screen during cinematics/dialogue/movies.
    pub fn viewport_rects(&self, full: Rect, merged_fullscreen: bool) -> (Rect, Option<Rect>) {
        if !self.active || merged_fullscreen {
            return (full, None);
        }
        if self.horizontal {
            let mid_y = full.center().y;
            let p1 = Rect::from_min_max(full.min, Pos2::new(full.max.x, mid_y - 1.0));
            let p2 = Rect::from_min_max(Pos2::new(full.min.x, mid_y + 1.0), full.max);
            (p1, Some(p2))
        } else {
            let mid_x = full.center().x;
            let p1 = Rect::from_min_max(full.min, Pos2::new(mid_x - 1.0, full.max.y));
            let p2 = Rect::from_min_max(Pos2::new(mid_x + 1.0, full.min.y), full.max);
            (p1, Some(p2))
        }
    }

    /// Step P2 locomotion, camera, paint/thinner ammo, and independent death/respawn in the shared collision world.
    /// Returns `true` if BOTH players are down and a shared checkpoint reload should trigger.
    pub fn step_p2(
        &mut self,
        collision: &physics::Collision,
        input_state: &egui::InputState,
        p2_pad: input::Pad,
        p1_pos: [f32; 3],
        p1_alive: bool,
        dt: f32,
        sensitivity: f32,
        invert_y: bool,
        distance: f32,
        fov: f32,
    ) -> bool {
        if !self.active {
            return false;
        }
        let Some(ctrl) = self.p2_controller.as_mut() else {
            return false;
        };
        // Independent death & respawn for P2 (respawns near P1 if P1 is alive; triggers checkpoint if both down)
        if self.p2_health <= 0 {
            if !p1_alive {
                return true;
            }
            self.p2_dead_timer += dt;
            if self.p2_dead_timer >= 2.0 {
                self.p2_health = self.p2_max_health;
                self.p2_dead_timer = 0.0;
                ctrl.player.accept_script_relocation([p1_pos[0] + 1.2, p1_pos[1] + 0.5, p1_pos[2]], ctrl.player.yaw);
            }
            return false;
        }
        let jump = std::mem::take(&mut self.p2_jump_pending);
        let inp = input::p2_movement_controls(input_state, p2_pad, jump, sensitivity, invert_y);
        let _ = ctrl.advance(collision, f64::from(dt), true, inp);
        self.p2_anim_time += dt;

        // Independent aim reticle control for P2 (right stick or subtle lead)
        self.p2_aim[0] = (self.p2_aim[0] + p2_pad.right[0] * dt * 0.9).clamp(0.08, 0.92);
        self.p2_aim[1] = (self.p2_aim[1] - p2_pad.right[1] * dt * 0.9).clamp(0.08, 0.92);

        // Paint / thinner usage and regeneration + spin attack timer for P2
        let actions = input::p2_actions(input_state, p2_pad, self.p2_prev_buttons);
        self.p2_last_actions = actions;
        self.p2_spin_timer = (self.p2_spin_timer - dt).max(0.0);
        if actions.spin_pressed && self.p2_spin_timer <= 0.0 {
            self.p2_spin_timer = 0.42;
        }
        let painting = actions.paint && self.p2_paint > 0.1;
        let thinning = actions.thinner && self.p2_thinner > 0.1;
        self.p2_spraying_ink = if painting {
            Some(0)
        } else if thinning {
            Some(1)
        } else {
            None
        };
        if painting {
            self.p2_paint = (self.p2_paint - 1.5 * dt).max(0.0);
        } else {
            self.p2_paint = (self.p2_paint + 1.5 * dt).min(30.0);
        }
        if thinning {
            self.p2_thinner = (self.p2_thinner - 2.0 * dt).max(0.0);
        } else {
            self.p2_thinner = (self.p2_thinner + 1.5 * dt).min(30.0);
        }

        // Fall-out-of-world rescue for P2
        if ctrl.player.position[1] < p1_pos[1] - 35.0 {
            self.p2_health = (self.p2_health - 1).max(0);
            if self.p2_health > 0 {
                ctrl.player.accept_script_relocation([p1_pos[0] + 1.2, p1_pos[1] + 0.5, p1_pos[2]], ctrl.player.yaw);
            }
        }

        self.p2_camera.camera_target = [
            ctrl.player.position[0],
            ctrl.player.position[1] + 1.1,
            ctrl.player.position[2],
        ];
        self.p2_camera.yaw = ctrl.camera_yaw;
        self.p2_camera.pitch = ctrl.camera_pitch;
        self.p2_camera.distance = distance;
        self.p2_camera.fov_degrees = fov;
        false
    }

    /// Relocate P2 (and optionally P1) to valid ground inside the surviving zone BEFORE unloading an area they occupy.
    pub fn relocate_before_area_unload(
        &mut self,
        collision: &physics::Collision,
        safe_anchor: [f32; 3],
        unloading_bounds: Option<([f32; 3], [f32; 3])>,
    ) {
        let Some(ctrl) = self.p2_controller.as_mut() else {
            return;
        };
        let pos = ctrl.player.position;
        let in_unloading = unloading_bounds.is_none_or(|(lo, hi)| {
            pos[0] >= lo[0] - 2.0
                && pos[0] <= hi[0] + 2.0
                && pos[1] >= lo[1] - 2.0
                && pos[1] <= hi[1] + 2.0
                && pos[2] >= lo[2] - 2.0
                && pos[2] <= hi[2] + 2.0
        });
        if !in_unloading {
            return;
        }
        // Probe downward from safe_anchor to snap onto valid ground in the surviving area.
        let mut target = [safe_anchor[0] + 1.2, safe_anchor[1] + 0.5, safe_anchor[2]];
        if let Ok(hits) = collision.sphere_hits([target[0], target[1] + 3.0, target[2]], [0., -8.0, 0.], 0.25) {
            if let Some(best) = hits.iter().min_by(|a, b| a.fraction.total_cmp(&b.fraction)) {
                target[1] = best.position[1] + 0.1;
            }
        }
        ctrl.player.accept_script_relocation(target, ctrl.player.yaw);
        self.p2_camera.camera_target = [target[0], target[1] + 1.1, target[2]];
        self.p2_relocations += 1;
    }

    /// Draw viewport-confined HUD for P2 inside `rect` plus a clean split divider & reconnect toast.
    pub fn draw_p2_hud(&self, ui: &mut egui::Ui, full: Rect, p2_rect: Rect, label: &str) {
        let painter = ui.painter_at(full);
        let divider = Stroke::new(2.0, Color32::from_rgb(20, 24, 34));
        if self.horizontal {
            let y = full.center().y;
            painter.line_segment([Pos2::new(full.min.x, y), Pos2::new(full.max.x, y)], divider);
        } else {
            let x = full.center().x;
            painter.line_segment([Pos2::new(x, full.min.y), Pos2::new(x, full.max.y)], divider);
        }

        let p2_painter = ui.painter_at(p2_rect);
        // P2 aim reticle strictly confined to P2's viewport
        let aim_pos = Pos2::new(
            p2_rect.min.x + p2_rect.width() * self.p2_aim[0],
            p2_rect.min.y + p2_rect.height() * self.p2_aim[1],
        );
        p2_painter.circle_stroke(aim_pos, 9.0, Stroke::new(2.0, Color32::from_rgb(72, 168, 255)));
        p2_painter.circle_filled(aim_pos, 2.5, Color32::WHITE);

        // P2 compact HUD card in top-right of P2's viewport (clear of center divider & P1 HUD)
        let hud_rect = Rect::from_min_size(
            Pos2::new((p2_rect.max.x - 200.0).max(p2_rect.min.x + 8.0), p2_rect.min.y + 12.0),
            egui::vec2(188.0, 62.0),
        );
        p2_painter.rect_filled(hud_rect, 8.0, Color32::from_rgba_unmultiplied(14, 18, 28, 210));
        p2_painter.rect_stroke(hud_rect, 8.0, Stroke::new(1.5, Color32::from_rgb(56, 134, 244)), egui::StrokeKind::Inside);

        let hearts = format!(
            "{}  HP {}/{}",
            label,
            self.p2_health.max(0),
            self.p2_max_health
        );
        p2_painter.text(
            hud_rect.min + egui::vec2(10.0, 8.0),
            egui::Align2::LEFT_TOP,
            hearts,
            egui::FontId::proportional(13.0),
            Color32::from_rgb(235, 242, 255),
        );
        // Paint bar
        let bar_w = 166.0;
        let paint_bg = Rect::from_min_size(hud_rect.min + egui::vec2(10.0, 29.0), egui::vec2(bar_w, 8.0));
        p2_painter.rect_filled(paint_bg, 3.0, Color32::from_rgb(26, 34, 48));
        let paint_fill = Rect::from_min_size(paint_bg.min, egui::vec2(bar_w * (self.p2_paint / 30.0).clamp(0., 1.), 8.0));
        p2_painter.rect_filled(paint_fill, 3.0, Color32::from_rgb(42, 168, 255));
        // Thinner bar
        let thin_bg = Rect::from_min_size(hud_rect.min + egui::vec2(10.0, 42.0), egui::vec2(bar_w, 8.0));
        p2_painter.rect_filled(thin_bg, 3.0, Color32::from_rgb(26, 34, 48));
        let thin_fill = Rect::from_min_size(thin_bg.min, egui::vec2(bar_w * (self.p2_thinner / 30.0).clamp(0., 1.), 8.0));
        p2_painter.rect_filled(thin_fill, 3.0, Color32::from_rgb(76, 224, 92));

        if let Some((msg, _)) = &self.reconnect_notice {
            let toast = Rect::from_center_size(Pos2::new(full.center().x, full.max.y - 38.0), egui::vec2(380.0, 30.0));
            painter.rect_filled(toast, 6.0, Color32::from_rgba_unmultiplied(20, 24, 34, 228));
            painter.text(
                toast.center(),
                egui::Align2::CENTER_CENTER,
                RichText::new(msg).text(),
                egui::FontId::proportional(13.0),
                Color32::from_rgb(250, 210, 120),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_screen_player_collision_prevents_walkthrough() {
        let mut split = LocalSplitScreen::default();
        let motion = physics::Motion::default();
        let mut p1 = physics::Player::new([0.0, 0.0, 0.0], motion.clone());
        split.join([0.0, 0.0, 0.0], 0.0, motion, 60.0);
        // Force P2 right on top of P1, walking into P1
        let p2 = &mut split.p2_controller.as_mut().unwrap().player;
        p2.position = [0.2, 0.0, 0.0];
        p1.velocity = [3.0, 0.0, 0.0];
        p2.velocity = [-3.0, 0.0, 0.0];
        let collision = physics::Collision::new(Vec::new()).unwrap();
        assert!(split.resolve_player_collision(&mut p1, &collision));
        let p2 = &split.p2_controller.as_ref().unwrap().player;
        let dx = p2.position[0] - p1.position[0];
        let dz = p2.position[2] - p1.position[2];
        let sep = (dx * dx + dz * dz).sqrt();
        assert!(sep >= 0.839, "Expected solid capsule separation >= 0.84m, got {sep}");
        assert!(p1.velocity[0] <= 0.001, "P1 inward velocity must be cancelled");
        assert!(p2.velocity[0] >= -0.001, "P2 inward velocity must be cancelled");
    }

    #[test]
    fn split_screen_sync_camera_preserves_render_state_and_hides_grid() {
        let mut split = LocalSplitScreen::default();
        let mut p1_cam = Viewport3DState::default();
        p1_cam.show_grid = true;
        p1_cam.near_clip = 0.25;
        p1_cam.far_clip = 1234.0;
        p1_cam.backface_culling = false;
        p1_cam.view_culling = false;
        p1_cam.fov_degrees = 75.0;
        split.sync_camera_from(&p1_cam);
        assert!(!split.p2_camera.show_grid);
        assert!(!split.p2_camera.show_limitations);
        assert_eq!(split.p2_camera.near_clip, 0.25);
        assert_eq!(split.p2_camera.far_clip, 1234.0);
        assert!(!split.p2_camera.backface_culling);
        assert!(!split.p2_camera.view_culling);
        assert_eq!(split.p2_camera.fov_degrees, 75.0);
    }
}
