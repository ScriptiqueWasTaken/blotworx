//! Authentic Rust recreation of the original Epic Mickey UI using the player's
//! own retail game assets (`HUDElements/Flash/cooked/*.dds`, `HUDElements/icons/*_tex.nif_wii`,
//! and `HUDElements/Extras_ConceptArt/*_tex.nif_wii`).

use egui::{Align2, Color32, ColorImage, CornerRadius, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Vec2};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

// Ink & parchment colors matching Epic Mickey Wii Scaleform Flash typography
const INK_SEPIA: Color32 = Color32::from_rgb(28, 20, 14);
const INK_DARK: Color32 = Color32::from_rgb(16, 12, 10);
const INK_MUTED: Color32 = Color32::from_rgb(86, 68, 50);
const PARCHMENT_FALLBACK: Color32 = Color32::from_rgb(236, 222, 188);
const PARCHMENT_TINT: Color32 = Color32::from_rgb(246, 236, 208);
const GOLD_TRIM: Color32 = Color32::from_rgb(198, 148, 62);
const GOLD_BRIGHT: Color32 = Color32::from_rgb(248, 204, 106);

const PAINT_DEEP: Color32 = Color32::from_rgb(22, 126, 255);
const PAINT_BRIGHT: Color32 = Color32::from_rgb(96, 232, 255);
const THINNER_DEEP: Color32 = Color32::from_rgb(40, 186, 36);
const THINNER_BRIGHT: Color32 = Color32::from_rgb(166, 255, 72);

// ── Retail EM1 Texture Atlas (cached per egui::Context) ─────────────────────

#[derive(Default)]
struct RetailUiCache {
    em1_root: Option<PathBuf>,
    textures: HashMap<String, Option<TextureHandle>>,
}

impl RetailUiCache {
    fn ensure_root(&mut self) {
        if self.em1_root.is_none() {
            self.em1_root = super::launcher::mounted_em1();
            #[cfg(target_os = "emscripten")]
            if self.em1_root.is_none() {
                let p = PathBuf::from("/game/em1");
                if p.join("HUDElements").is_dir() {
                    self.em1_root = Some(p);
                }
            }
        }
    }

    fn load_candidates(&mut self, ctx: &egui::Context, key: &str, rel_paths: &[&str]) -> Option<TextureHandle> {
        if let Some(cached) = self.textures.get(key) {
            return cached.clone();
        }
        self.ensure_root();
        let mut loaded = None;
        if let Some(root) = &self.em1_root {
            for rel in rel_paths {
                let full = root.join(rel);
                let Ok(bytes) = std::fs::read(&full) else { continue };
                let Some((rgba, w, h)) = crate::render_support::nif::decode_image_bytes(&bytes) else { continue };
                if w == 0 || h == 0 || rgba.len() < (w as usize * h as usize * 4) {
                    continue;
                }
                let img = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba[..(w as usize * h as usize * 4)]);
                let handle = ctx.load_texture(format!("em1-ui:{key}"), img, TextureOptions::LINEAR);
                loaded = Some(handle);
                break;
            }
        }
        self.textures.insert(key.to_owned(), loaded.clone());
        loaded
    }

    fn sprite(&mut self, ctx: &egui::Context, name: &str) -> Option<TextureHandle> {
        let cooked = format!("HUDElements/Flash/cooked/{name}");
        self.load_candidates(ctx, name, &[&cooked])
    }

    /// Load a Flash DXT1 sprite that was cooked on an opaque white matte
    /// (clipped by Scaleform vector masks at runtime) and flood-fill clear
    /// only border-connected white background pixels, preserving interior art.
    fn sprite_white_matted(&mut self, ctx: &egui::Context, name: &str) -> Option<TextureHandle> {
        let key = format!("matted:{name}");
        if let Some(cached) = self.textures.get(&key) {
            return cached.clone();
        }
        self.ensure_root();
        let mut loaded = None;
        if let Some(root) = &self.em1_root {
            let full = root.join("HUDElements/Flash/cooked").join(name);
            if let Ok(bytes) = std::fs::read(&full) {
                if let Some((mut rgba, w, h)) = crate::render_support::nif::decode_image_bytes(&bytes) {
                    let (wu, hu) = (w as usize, h as usize);
                    if wu > 0 && hu > 0 && rgba.len() >= wu * hu * 4 {
                        strip_white_border_matte(&mut rgba, wu, hu);
                        let img = ColorImage::from_rgba_unmultiplied([wu, hu], &rgba[..wu * hu * 4]);
                        loaded = Some(ctx.load_texture(format!("em1-ui:{key}"), img, TextureOptions::LINEAR));
                    }
                }
            }
        }
        self.textures.insert(key, loaded.clone());
        loaded
    }

    fn icon(&mut self, ctx: &egui::Context, stem: &str) -> Option<TextureHandle> {
        let low = stem.trim().trim_end_matches(".nif_wii").trim_end_matches(".nif").trim_end_matches("_tex");
        let p1 = format!("HUDElements/icons/{low}_tex.nif_wii");
        let p2 = format!("HUDElements/icons/ui_icon_{low}_tex.nif_wii");
        let p3 = format!("HUDElements/Flash/cooked/{low}.dds");
        let p4 = format!("HUDElements/Flash/cooked/{low}.tga.dds");
        self.load_candidates(ctx, &format!("icon:{low}"), &[&p1, &p2, &p3, &p4])
    }

    fn portrait_for(&mut self, ctx: &egui::Context, speaker: &str, explicit: Option<&str>) -> Option<TextureHandle> {
        if let Some(key) = explicit.filter(|s| !s.trim().is_empty()) {
            let clean = key.replace('\\', "/");
            let base = clean.rsplit('/').next().unwrap_or(&clean);
            if let Some(tex) = self.icon(ctx, base) {
                return Some(tex);
            }
        }
        let low = speaker.trim().to_ascii_lowercase();
        let slug: String = low
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let slug = slug.trim_matches('_');

        let mut candidates: Vec<String> = Vec::new();
        if low.contains("gus") {
            candidates.push("HUDElements/icons/ui_icon_gremlin_gus_tex.nif_wii".into());
            candidates.push("HUDElements/icons/ui_icon_gus_tex.nif_wii".into());
        } else if low.contains("oswald") {
            candidates.push("HUDElements/icons/ui_icon_oswald_tex.nif_wii".into());
        } else if low.contains("mickey") {
            candidates.push("HUDElements/icons/ui_icon_mickey_mouse_tex.nif_wii".into());
        } else if low.contains("mad doctor") || low.contains("doctor") {
            candidates.push("HUDElements/icons/ui_icon_mad_doctor_tex.nif_wii".into());
        } else if low.contains("horace") {
            candidates.push("HUDElements/icons/ui_icon_horace_tex.nif_wii".into());
            candidates.push("HUDElements/icons/ui_icon_horace_horsecollar_tex.nif_wii".into());
        } else if low.contains("clarabelle") {
            candidates.push("HUDElements/icons/ui_icon_clarabelle_tex.nif_wii".into());
        } else if low.contains("hook") {
            candidates.push("HUDElements/icons/ui_icon_captain_hook_tex.nif_wii".into());
            candidates.push("HUDElements/icons/ui_icon_hook_tex.nif_wii".into());
        } else if low.contains("smee") {
            candidates.push("HUDElements/icons/ui_icon_smee_tex.nif_wii".into());
        } else if low.contains("pete") {
            candidates.push("HUDElements/icons/ui_icon_pete_tex.nif_wii".into());
            candidates.push("HUDElements/icons/ui_icon_big_bad_pete_tex.nif_wii".into());
        } else if low.contains("donald") {
            candidates.push("HUDElements/icons/ui_icon_animatronic_donald_tex.nif_wii".into());
        } else if low.contains("goofy") {
            candidates.push("HUDElements/icons/ui_icon_animatronic_goofy_tex.nif_wii".into());
        } else if low.contains("daisy") {
            candidates.push("HUDElements/icons/ui_icon_animatronic_daisy_tex.nif_wii".into());
        }
        if !slug.is_empty() {
            candidates.push(format!("HUDElements/icons/ui_icon_{slug}_tex.nif_wii"));
            candidates.push(format!("HUDElements/icons/ui_icon_gremlin_{slug}_tex.nif_wii"));
        }
        let refs: Vec<&str> = candidates.iter().map(String::as_str).collect();
        self.load_candidates(ctx, &format!("portrait:{slug}"), &refs)
    }
}

fn cache_id() -> egui::Id {
    egui::Id::new("blotworx-em1-retail-ui-atlas")
}

pub fn load_art(ctx: &egui::Context, root: &Path, candidates: &[&str]) -> Option<TextureHandle> {
    with_atlas(ctx, |atlas| {
        if atlas.em1_root.is_none() {
            atlas.em1_root = Some(root.to_owned());
        }
        let key = candidates.first().copied().unwrap_or("art");
        atlas.load_candidates(ctx, key, candidates)
    })
}

fn with_atlas<R>(ctx: &egui::Context, f: impl FnOnce(&mut RetailUiCache) -> R) -> R {
    let arc = ctx.data_mut(|d| {
        d.get_temp_mut_or_insert_with::<Arc<Mutex<RetailUiCache>>>(cache_id(), || {
            Arc::new(Mutex::new(RetailUiCache::default()))
        })
        .clone()
    });
    let mut guard = arc.lock().unwrap();
    f(&mut guard)
}

/// Register the active EM1 retail root so all HUD, dialogue, pause, and title
/// views load textures directly from the player's own game files.
pub(crate) fn set_em1_root(ctx: &egui::Context, root: &Path) {
    with_atlas(ctx, |atlas| {
        if atlas.em1_root.as_deref() != Some(root) {
            atlas.em1_root = Some(root.to_path_buf());
            atlas.textures.clear();
        }
    });
}

/// Load a retail EM1 texture by relative path (for Title / Concept Art / Logo).
pub(crate) fn load_em1_texture(ctx: &egui::Context, key: &str, rel_paths: &[&str]) -> Option<TextureHandle> {
    with_atlas(ctx, |atlas| atlas.load_candidates(ctx, key, rel_paths))
}

/// Flood-fill from the image border to clear opaque white/near-white DXT1 matte
/// backgrounds on Flash sprites (brush icons, cursor arrow) without touching
/// white highlights inside the sprite silhouette.
fn strip_white_border_matte(rgba: &mut [u8], w: usize, h: usize) {
    let is_bg = |rgba: &[u8], idx: usize| -> bool {
        let o = idx * 4;
        let (r, g, b, a) = (rgba[o], rgba[o + 1], rgba[o + 2], rgba[o + 3]);
        if a < 16 {
            return true;
        }
        let mn = r.min(g).min(b);
        let mx = r.max(g).max(b);
        mn >= 210 && (mx - mn) <= 22
    };
    let mut visited = vec![false; w * h];
    let mut queue = std::collections::VecDeque::new();
    for x in 0..w {
        for y in [0, h - 1] {
            let idx = y * w + x;
            if !visited[idx] && is_bg(rgba, idx) {
                visited[idx] = true;
                queue.push_back((x, y));
            }
        }
    }
    for y in 0..h {
        for x in [0, w - 1] {
            let idx = y * w + x;
            if !visited[idx] && is_bg(rgba, idx) {
                visited[idx] = true;
                queue.push_back((x, y));
            }
        }
    }
    while let Some((x, y)) = queue.pop_front() {
        let o = (y * w + x) * 4;
        rgba[o + 3] = 0;
        for (dx, dy) in [(-1isize, 0isize), (1, 0), (0, -1), (0, 1)] {
            let nx = x as isize + dx;
            let ny = y as isize + dy;
            if nx >= 0 && ny >= 0 && (nx as usize) < w && (ny as usize) < h {
                let nidx = ny as usize * w + nx as usize;
                if !visited[nidx] && is_bg(rgba, nidx) {
                    visited[nidx] = true;
                    queue.push_back((nx as usize, ny as usize));
                }
            }
        }
    }
    // Soften 1px anti-aliased fringe against cleared matte pixels.
    for y in 0..h {
        for x in 0..w {
            let idx = y * w + x;
            if visited[idx] {
                continue;
            }
            let touches_bg = [(-1isize, 0isize), (1, 0), (0, -1), (0, 1)].iter().any(|&(dx, dy)| {
                let nx = x as isize + dx;
                let ny = y as isize + dy;
                nx >= 0 && ny >= 0 && (nx as usize) < w && (ny as usize) < h && visited[ny as usize * w + nx as usize]
            });
            if touches_bg {
                let o = idx * 4;
                let mn = rgba[o].min(rgba[o + 1]).min(rgba[o + 2]);
                let mx = rgba[o].max(rgba[o + 1]).max(rgba[o + 2]);
                if mn >= 180 && (mx - mn) <= 28 {
                    rgba[o + 3] = ((255 - mn) as u16 * 3).min(255) as u8;
                }
            }
        }
    }
}

// ── 9-Slice Retail Parchment Renderer ───────────────────────────────────────

/// Draw a 9-sliced texture (e.g. `general_paper_9_slice.tga.dds`) preserving
/// unstretched corners while cleanly stretching edges and interior.
pub(crate) fn draw_nine_slice(painter: &egui::Painter, tex: &TextureHandle, rect: Rect, border: f32, tint: Color32) {
    let b = border.min(rect.width() * 0.45).min(rect.height() * 0.45);
    let u = 0.30f32; // standard Scaleform 9-slice margin (~19px on 64x64)
    let xs = [rect.min.x, rect.min.x + b, rect.max.x - b, rect.max.x];
    let ys = [rect.min.y, rect.min.y + b, rect.max.y - b, rect.max.y];
    let us = [0.0, u, 1.0 - u, 1.0];
    let vs = [0.0, u, 1.0 - u, 1.0];

    for row in 0..3 {
        for col in 0..3 {
            let dst = Rect::from_min_max(Pos2::new(xs[col], ys[row]), Pos2::new(xs[col + 1], ys[row + 1]));
            let uv = Rect::from_min_max(Pos2::new(us[col], vs[row]), Pos2::new(us[col + 1], vs[row + 1]));
            if dst.width() > 0.1 && dst.height() > 0.1 {
                painter.image(tex.id(), dst, uv, tint);
            }
        }
    }
}

fn draw_image(painter: &egui::Painter, tex: &TextureHandle, rect: Rect, tint: Color32) {
    painter.image(
        tex.id(),
        rect,
        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
        tint,
    );
}

// ── Live Gameplay HUD Snapshot ──────────────────────────────────────────────

#[derive(Clone, Debug, Default)]
pub(crate) struct HudSnapshot {
    pub is_em2: bool,
    pub visible: bool,
    pub show_ammo: bool,
    pub health: f32,
    pub max_health: f32,
    pub oswald_health: Option<(f32, f32)>,
    pub paint: f32,
    pub paint_max: f32,
    pub thinner: f32,
    pub thinner_max: f32,
    pub e_tickets: i32,
    pub scrap_metal: Option<i32>,
    pub pins: Option<i32>,
    pub countdown: Option<String>,
}

/// Extract live HUD snapshot from an EM1 `World`.
pub(crate) fn em1_snapshot(world: &super::assets::World) -> HudSnapshot {
    let visible = world.story_runtime.hud && !world.screen_fade.hide_gameplay_hud;

    let mut health = 5.0f32;
    let mut max_health = 5.0f32;
    let mut paint = 100.0f32;
    let mut paint_max = 100.0f32;
    let mut thinner = 100.0f32;
    let mut thinner_max = 100.0f32;
    let mut e_tickets = 0i32;

    if let Some(entity) = world.entities.get(world.player_entity) {
        if let Some(hc) = entity.components.iter().find(|c| c.class_name == "HealthComponent") {
            if let Some(v) = hc.properties.iter().find(|p| p.name == "MaxHealth").and_then(|p| p.value.as_f64()) {
                max_health = v as f32;
            }
            if let Some(v) = hc.properties.iter().find(|p| p.name == "Health").and_then(|p| p.value.as_f64()) {
                health = v as f32;
            }
        }
        if let Some(ic) = entity.components.iter().find(|c| c.class_name == "InventoryComponent") {
            let prop = |name: &str| {
                ic.properties
                    .iter()
                    .find(|p| p.name == name)
                    .and_then(|p| p.value.as_f64())
            };
            if let Some(v) = prop("PaintMax") { paint_max = v as f32; }
            if let Some(v) = prop("Paint") { paint = v as f32; }
            if let Some(v) = prop("ThinnerMax") { thinner_max = v as f32; }
            if let Some(v) = prop("Thinner") { thinner = v as f32; }
            if let Some(v) = prop("ETicket") { e_tickets = v.round() as i32; }
        }
    }
    if let Some(live) = world.runtime_health.get(&world.player_entity) {
        health = live.health as f32;
    }
    if let Some(live) = &world.ammo.inventory {
        paint = live.amounts[0];
        thinner = live.amounts[1];
        if let Some(m) = live.maxima[0] { paint_max = m; }
        if let Some(m) = live.maxima[1] { thinner_max = m; }
    }
    let show_ammo = !world.side_scroll_disables("SideScrollDisablePaint")
        && (paint_max > 0.0 || thinner_max > 0.0);
    let owned_pins = world
        .collectibles
        .entries
        .iter()
        .filter(|e| e.count > 0)
        .count() as i32;
    let pins = (owned_pins > 0).then_some(owned_pins);
    let countdown = world.countdown.visible.then(|| world.countdown.display.clone());

    HudSnapshot {
        is_em2: false,
        visible,
        show_ammo,
        health: health.max(0.0),
        max_health: max_health.max(1.0),
        oswald_health: None,
        paint: paint.max(0.0),
        paint_max: paint_max.max(1.0),
        thinner: thinner.max(0.0),
        thinner_max: thinner_max.max(1.0),
        e_tickets: e_tickets.max(0),
        scrap_metal: None,
        pins,
        countdown,
    }
}

/// Draw the authentic retail Epic Mickey gameplay HUD using decoded game assets.
pub(crate) fn draw_gameplay_hud(ui: &egui::Ui, rect: Rect, snap: &HudSnapshot) {
    if !snap.visible {
        return;
    }
    let ctx = ui.ctx();
    let painter = ui.painter().with_clip_rect(rect);
    let time = ctx.input(|i| i.time) as f32;
    let s = (rect.height() / 720.0).clamp(0.75, 1.35);

    // Fetch retail EM1 HUD textures (loaded once, cached in egui::Context)
    let (
        heart_tex,
        oswald_tex,
        paint_brush_tex,
        thinner_brush_tex,
        seg_bknd_tex,
        seg_hl_tex,
        ticket_bg_tex,
        ticket_icon_tex,
        paper_tex,
        moon_tex,
    ) = with_atlas(ctx, |a| {
        (
            a.load_candidates(ctx, "hud_heart", &[
                "HUDElements/icons/ui_icon_mickey_head_tex.nif_wii",
                "HUDElements/Flash/cooked/ui_icon_mickey_head.dds",
            ]),
            a.load_candidates(ctx, "hud_oswald", &[
                "HUDElements/icons/ui_icon_oswald_tex.nif_wii",
                "HUDElements/Flash/cooked/ui_icon_oswald.dds",
            ]),
            a.sprite_white_matted(ctx, "ui_ammobar_brush_paint.dds"),
            a.sprite_white_matted(ctx, "ui_ammobar_brush_thinner.dds"),
            a.sprite(ctx, "ui_ammo_segment_bknd.dds"),
            a.sprite(ctx, "ui_ammo_segment_hl.dds"),
            a.sprite(ctx, "hud_ticket_bkgd.dds"),
            a.load_candidates(ctx, "hud_ticket", &[
                "HUDElements/Flash/cooked/general_ticket.tga.dds",
                "HUDElements/Flash/cooked/ticket.dds",
            ]),
            a.sprite(ctx, "general_paper_9_slice.tga.dds"),
            a.sprite(ctx, "hud_timer_fullmoon.dds"),
        )
    });

    let pad_x = 22.0 * s;
    let pad_y = 18.0 * s;
    let origin = rect.min + Vec2::new(pad_x, pad_y);

    // ── Top-Left: Retail Mickey Health Hearts ────────────────────────────────
    let max_hearts = (snap.max_health.round() as usize).clamp(1, 10);
    let heart_size = 36.0 * s;
    let heart_step = 34.0 * s;
    for i in 0..max_hearts {
        let filled = (i as f32 + 0.5) <= snap.health;
        let pulse = if filled && snap.health <= 1.25 {
            1.0 + 0.08 * (time * 7.5).sin().abs()
        } else {
            1.0
        };
        let sz = heart_size * pulse;
        let center = Pos2::new(
            origin.x + heart_size * 0.5 + i as f32 * heart_step,
            origin.y + heart_size * 0.5,
        );
        let r = Rect::from_center_size(center, Vec2::splat(sz));
        if let Some(tex) = &heart_tex {
            // Subtle drop shadow
            draw_image(&painter, tex, r.translate(Vec2::new(1.5 * s, 2.0 * s)), Color32::from_black_alpha(150));
            let tint = if filled { Color32::WHITE } else { Color32::from_rgba_unmultiplied(45, 45, 55, 165) };
            draw_image(&painter, tex, r, tint);
        } else {
            let col = if filled { Color32::from_rgb(220, 36, 56) } else { Color32::from_black_alpha(140) };
            painter.circle_filled(center, sz * 0.36, col);
        }
    }

    let mut next_y = origin.y + heart_size + 6.0 * s;

    // ── Top-Left: Retail Paint & Thinner Meters (original EM1 bar layout) ────
    if snap.show_ammo {
        let bar_w = 192.0 * s;
        let bar_h = 18.0 * s;
        let icon_sz = 26.0 * s;
        let paint_ratio = (snap.paint / snap.paint_max.max(0.001)).clamp(0.0, 1.0);
        let thinner_ratio = (snap.thinner / snap.thinner_max.max(0.001)).clamp(0.0, 1.0);

        draw_retail_ammo_bar(
            &painter,
            Pos2::new(origin.x, next_y),
            icon_sz,
            bar_w,
            bar_h,
            paint_ratio,
            PAINT_DEEP,
            PAINT_BRIGHT,
            paint_brush_tex.as_ref(),
            seg_bknd_tex.as_ref(),
            seg_hl_tex.as_ref(),
            s,
        );
        next_y += bar_h + 9.0 * s;

        draw_retail_ammo_bar(
            &painter,
            Pos2::new(origin.x, next_y),
            icon_sz,
            bar_w,
            bar_h,
            thinner_ratio,
            THINNER_DEEP,
            THINNER_BRIGHT,
            thinner_brush_tex.as_ref(),
            seg_bknd_tex.as_ref(),
            seg_hl_tex.as_ref(),
            s,
        );
        next_y += bar_h + 10.0 * s;
    }

    // Optional Oswald hearts (EM2 co-op)
    if let Some((os_cur, os_max)) = snap.oswald_health {
        let count = (os_max.round() as usize).clamp(1, 8);
        let os_sz = 28.0 * s;
        for i in 0..count {
            let filled = (i as f32 + 0.5) <= os_cur;
            let r = Rect::from_min_size(Pos2::new(origin.x + i as f32 * (26.0 * s), next_y), Vec2::splat(os_sz));
            if let Some(tex) = &oswald_tex {
                draw_image(&painter, tex, r.translate(Vec2::new(1.0 * s, 1.5 * s)), Color32::from_black_alpha(150));
                draw_image(&painter, tex, r, if filled { Color32::WHITE } else { Color32::from_rgba_unmultiplied(45, 50, 65, 150) });
            } else {
                painter.circle_filled(r.center(), os_sz * 0.35, if filled { Color32::from_rgb(48, 132, 255) } else { Color32::from_black_alpha(140) });
            }
        }
    }

    // ── Top-Right: Retail EM1 E-Ticket Counter ───────────────────────────────
    let top_right_y = if cfg!(target_os = "emscripten") { 52.0 * s } else { 18.0 * s };
    let banner_w = 148.0 * s;
    let banner_h = 40.0 * s;
    let banner_rect = Rect::from_min_size(
        Pos2::new(rect.max.x - pad_x - banner_w, rect.min.y + top_right_y),
        Vec2::new(banner_w, banner_h),
    );
    if let Some(tex) = &ticket_bg_tex {
        draw_image(&painter, tex, banner_rect.translate(Vec2::new(0.0, 2.0 * s)), Color32::from_black_alpha(140));
        draw_image(&painter, tex, banner_rect, Color32::WHITE);
    } else if let Some(paper) = &paper_tex {
        draw_nine_slice(&painter, paper, banner_rect, 12.0 * s, Color32::WHITE);
    } else {
        painter.rect_filled(banner_rect, CornerRadius::same(6), PARCHMENT_FALLBACK);
    }
    if let Some(icon) = &ticket_icon_tex {
        let icon_rect = Rect::from_center_size(
            Pos2::new(banner_rect.min.x + 24.0 * s, banner_rect.center().y),
            Vec2::splat(36.0 * s),
        );
        draw_image(&painter, icon, icon_rect, Color32::WHITE);
    }
    let count_str = format!("{}", snap.e_tickets);
    painter.text(
        Pos2::new(banner_rect.max.x - 16.0 * s + 1.0, banner_rect.center().y + 1.5),
        Align2::RIGHT_CENTER,
        &count_str,
        FontId::proportional(22.0 * s),
        Color32::from_black_alpha(180),
    );
    painter.text(
        Pos2::new(banner_rect.max.x - 16.0 * s, banner_rect.center().y),
        Align2::RIGHT_CENTER,
        &count_str,
        FontId::proportional(22.0 * s),
        Color32::from_rgb(255, 240, 186),
    );

    // Secondary collectibles (Scrap / Pins) on retail parchment tag
    let mut badge_y = banner_rect.max.y + 6.0 * s;
    for (label, val) in [
        ("Scrap", snap.scrap_metal.filter(|&v| v > 0 || snap.is_em2)),
        ("Pins", snap.pins.filter(|&v| v > 0)),
    ] {
        if let Some(count) = val {
            let br = Rect::from_min_size(
                Pos2::new(banner_rect.min.x + 18.0 * s, badge_y),
                Vec2::new(banner_w - 18.0 * s, 26.0 * s),
            );
            if let Some(paper) = &paper_tex {
                draw_nine_slice(&painter, paper, br, 8.0 * s, PARCHMENT_TINT);
            } else {
                painter.rect_filled(br, CornerRadius::same(5), PARCHMENT_FALLBACK);
            }
            painter.text(Pos2::new(br.min.x + 10.0 * s, br.center().y), Align2::LEFT_CENTER, label, FontId::proportional(13.0 * s), INK_MUTED);
            painter.text(Pos2::new(br.max.x - 10.0 * s, br.center().y), Align2::RIGHT_CENTER, format!("{count}"), FontId::proportional(15.0 * s), INK_SEPIA);
            badge_y += 30.0 * s;
        }
    }

    // ── Top-Center: Retail Moon Countdown Timer ──────────────────────────────
    if let Some(countdown) = &snap.countdown {
        let timer_rect = Rect::from_center_size(
            Pos2::new(rect.center().x, rect.min.y + 36.0 * s),
            Vec2::new(146.0 * s, 42.0 * s),
        );
        if let Some(paper) = &paper_tex {
            draw_nine_slice(&painter, paper, timer_rect, 12.0 * s, PARCHMENT_TINT);
        } else {
            painter.rect_filled(timer_rect, CornerRadius::same(8), PARCHMENT_FALLBACK);
        }
        if let Some(moon) = &moon_tex {
            let mr = Rect::from_center_size(Pos2::new(timer_rect.min.x + 24.0 * s, timer_rect.center().y), Vec2::splat(28.0 * s));
            draw_image(&painter, moon, mr, Color32::WHITE);
        }
        painter.text(
            Pos2::new(timer_rect.center().x + 12.0 * s, timer_rect.center().y),
            Align2::CENTER_CENTER,
            countdown,
            FontId::proportional(20.0 * s),
            INK_SEPIA,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_retail_ammo_bar(
    painter: &egui::Painter,
    pos: Pos2,
    icon_sz: f32,
    bar_w: f32,
    bar_h: f32,
    ratio: f32,
    deep: Color32,
    bright: Color32,
    brush_icon: Option<&TextureHandle>,
    seg_bknd: Option<&TextureHandle>,
    seg_hl: Option<&TextureHandle>,
    s: f32,
) {
    let tube = Rect::from_min_size(Pos2::new(pos.x + icon_sz * 0.72, pos.y + (icon_sz - bar_h) * 0.5), Vec2::new(bar_w, bar_h));
    let cr = CornerRadius::same((bar_h * 0.45) as u8);

    // Shadow + background segment texture
    painter.rect_filled(tube.translate(Vec2::new(1.5 * s, 2.0 * s)), cr, Color32::from_black_alpha(150));
    if let Some(bknd) = seg_bknd {
        draw_image(painter, bknd, tube, Color32::from_rgba_unmultiplied(220, 220, 225, 225));
    } else {
        painter.rect_filled(tube, cr, Color32::from_rgb(18, 22, 32));
    }

    // Live liquid fill inside the tube
    let inner = tube.shrink(2.2 * s);
    let fill_w = (inner.width() * ratio).max(0.0);
    if fill_w > 1.0 {
        let fill = Rect::from_min_size(inner.min, Vec2::new(fill_w, inner.height()));
        let fcr = CornerRadius::same((inner.height() * 0.4) as u8);
        painter.rect_filled(fill, fcr, deep);
        let top_band = Rect::from_min_size(fill.min, Vec2::new(fill.width(), fill.height() * 0.48));
        painter.rect_filled(top_band, fcr, bright.gamma_multiply(0.8));
    }

    // Retail glass specular overlay & segment dividers
    if let Some(hl) = seg_hl {
        let glare = Rect::from_min_size(inner.min, Vec2::new(inner.width(), inner.height() * 0.46));
        draw_image(painter, hl, glare, Color32::from_white_alpha(145));
    }
    for seg in 1..5 {
        let x = inner.min.x + inner.width() * (seg as f32 / 5.0);
        painter.line_segment([Pos2::new(x, tube.min.y + 1.0 * s), Pos2::new(x, tube.max.y - 1.0 * s)], Stroke::new(1.3 * s, Color32::from_black_alpha(145)));
    }
    painter.rect_stroke(tube, cr, Stroke::new(1.8 * s, INK_DARK), StrokeKind::Outside);
    painter.rect_stroke(tube, cr, Stroke::new(1.1 * s, GOLD_TRIM), StrokeKind::Inside);

    // Original retail paintbrush icon on the left
    let icon_rect = Rect::from_min_size(pos, Vec2::splat(icon_sz));
    if let Some(icon) = brush_icon {
        draw_image(painter, icon, icon_rect.translate(Vec2::new(1.0 * s, 1.5 * s)), Color32::from_black_alpha(160));
        draw_image(painter, icon, icon_rect, Color32::WHITE);
    } else {
        painter.circle_filled(icon_rect.center(), icon_sz * 0.42, deep);
    }
}

/// Draw the retail EM1 aiming reticle sprite (`reticles_i1.dds`), tinted Paint/Thinner.
pub(crate) fn draw_brush_reticle(ui: &egui::Ui, rect: Rect, pos: Pos2, is_paint: bool) {
    let ctx = ui.ctx();
    let painter = ui.painter().with_clip_rect(rect);
    let tint = if is_paint { PAINT_BRIGHT } else { THINNER_BRIGHT };
    let reticle = with_atlas(ctx, |a| {
        a.load_candidates(ctx, "hud_reticle", &[
            "HUDElements/Flash/cooked/reticles_i1.dds",
            "HUDElements/Flash/cooked/reticles_i3.dds",
        ])
    });
    if let Some(tex) = reticle {
        let r = Rect::from_center_size(pos, Vec2::splat(34.0));
        draw_image(&painter, &tex, r.translate(Vec2::new(1.0, 1.0)), Color32::from_black_alpha(140));
        draw_image(&painter, &tex, r, tint);
    } else {
        painter.circle_stroke(pos, 10.0, Stroke::new(2.0, tint));
    }
}

// ── Authentic Retail EM1 Dialogue Box (`dialogbox_generic.gfx`) ─────────────

pub(crate) fn draw_dialogue_box(
    ui: &egui::Ui,
    speaker: &str,
    text: &str,
    portrait_key: Option<&str>,
    choices: Option<&[String]>,
    selected: &mut usize,
    pad_edges: u16,
) -> Option<usize> {
    let mut answer = None;
    let interactive = choices.is_some();
    let choices = choices.unwrap_or_default();
    *selected = (*selected).min(choices.len().saturating_sub(1));

    if !choices.is_empty() {
        if ui.input(|i| i.key_pressed(egui::Key::ArrowDown) || i.key_pressed(egui::Key::ArrowRight))
            || pad_edges & 0x000a != 0
        {
            *selected = (*selected + 1) % choices.len();
        }
        if ui.input(|i| i.key_pressed(egui::Key::ArrowUp) || i.key_pressed(egui::Key::ArrowLeft))
            || pad_edges & 0x0005 != 0
        {
            *selected = (*selected + choices.len() - 1) % choices.len();
        }
    }

    let ctx = ui.ctx();
    let (paper_tex, portrait_tex, btn_a_tex, btn_b_tex) = with_atlas(ctx, |a| {
        (
            a.sprite(ctx, "general_paper_9_slice.tga.dds"),
            a.portrait_for(ctx, speaker, portrait_key),
            a.sprite(ctx, "general_icon_button_a.tga.dds"),
            a.sprite(ctx, "general_icon_button_b.tga.dds"),
        )
    });

    let screen = ctx.content_rect();
    let s = (screen.height() / 720.0).clamp(0.78, 1.25);
    let time = ctx.input(|i| i.time) as f32;
    let box_w = (screen.width() - 72.0 * s).clamp(340.0, 740.0 * s);
    let has_choices = interactive && !choices.is_empty();
    let box_h = if has_choices {
        (134.0 + choices.len() as f32 * 38.0) * s
    } else {
        126.0 * s
    };
    let area_pos = Pos2::new(
        screen.center().x - box_w * 0.5,
        screen.max.y - box_h - 24.0 * s,
    );

    egui::Area::new(egui::Id::new("em1-retail-dialogue"))
        .fixed_pos(area_pos)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            let (rect, _) = ui.allocate_exact_size(Vec2::new(box_w, box_h), Sense::hover());
            let painter = ui.painter();

            // Drop shadow + real 9-sliced EM1 parchment scroll
            painter.rect_filled(rect.translate(Vec2::new(0.0, 5.0 * s)), CornerRadius::same((10.0 * s) as u8), Color32::from_black_alpha(155));
            if let Some(paper) = &paper_tex {
                draw_nine_slice(painter, paper, rect, 22.0 * s, PARCHMENT_TINT);
            } else {
                painter.rect_filled(rect, CornerRadius::same((10.0 * s) as u8), PARCHMENT_FALLBACK);
                painter.rect_stroke(rect, CornerRadius::same((10.0 * s) as u8), Stroke::new(2.0 * s, INK_SEPIA), StrokeKind::Inside);
            }

            // Left retail character portrait inside warm ink medallion (omitted for narrators without a portrait)
            let text_left = if let Some(portrait) = &portrait_tex {
                let portrait_sz = 82.0 * s;
                let portrait_rect = Rect::from_min_size(
                    Pos2::new(rect.min.x + 18.0 * s, rect.min.y + 18.0 * s),
                    Vec2::splat(portrait_sz),
                );
                painter.rect_filled(
                    portrait_rect,
                    CornerRadius::same((10.0 * s) as u8),
                    Color32::from_rgba_unmultiplied(112, 88, 58, 45),
                );
                draw_image(painter, portrait, portrait_rect.shrink(4.0 * s), Color32::WHITE);
                painter.rect_stroke(
                    portrait_rect,
                    CornerRadius::same((10.0 * s) as u8),
                    Stroke::new(1.8 * s, Color32::from_rgba_unmultiplied(72, 52, 34, 165)),
                    StrokeKind::Inside,
                );
                portrait_rect.max.x + 16.0 * s
            } else {
                rect.min.x + 24.0 * s
            };
            let text_right = rect.max.x - (if interactive && choices.is_empty() { 76.0 * s } else { 24.0 * s });
            let clean_speaker = if speaker.trim().is_empty() { "Wasteland" } else { speaker.trim() };

            painter.text(
                Pos2::new(text_left, rect.min.y + 20.0 * s),
                Align2::LEFT_TOP,
                clean_speaker,
                FontId::proportional(20.0 * s),
                INK_DARK,
            );
            // Subtle ink underline below speaker title
            painter.line_segment(
                [Pos2::new(text_left, rect.min.y + 45.0 * s), Pos2::new(text_right, rect.min.y + 45.0 * s)],
                Stroke::new(1.2 * s, Color32::from_rgba_unmultiplied(92, 70, 46, 120)),
            );

            // Dialogue body copy in crisp dark ink on parchment
            let body_w = (text_right - text_left).max(120.0);
            let galley = painter.layout(text.to_owned(), FontId::proportional(18.0 * s), INK_SEPIA, body_w);
            painter.galley(Pos2::new(text_left, rect.min.y + 52.0 * s), galley, INK_SEPIA);

            if !interactive {
                return;
            }

            if choices.is_empty() {
                // Animated retail Wii (A) button sprite at bottom-right
                let bob = (time * 4.5).sin() * 2.5 * s;
                let btn_rect = Rect::from_min_size(
                    Pos2::new(rect.max.x - 56.0 * s, rect.max.y - 52.0 * s + bob),
                    Vec2::splat(38.0 * s),
                );
                let resp = ui.interact(btn_rect, egui::Id::new("em1-dialogue-next"), Sense::click());
                if let Some(btn_a) = &btn_a_tex {
                    let scale = if resp.hovered() { 1.1 } else { 1.0 };
                    let r = Rect::from_center_size(btn_rect.center(), btn_rect.size() * scale);
                    draw_image(painter, btn_a, r, Color32::WHITE);
                } else {
                    painter.circle_filled(btn_rect.center(), 15.0 * s, INK_SEPIA);
                    painter.text(btn_rect.center(), Align2::CENTER_CENTER, "A", FontId::proportional(15.0 * s), Color32::WHITE);
                }
                let pressed = ui.input(|i| i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Space))
                    || pad_edges & 0x1000 != 0;
                if resp.clicked() || pressed {
                    answer = Some(0);
                }
            } else {
                let choices_top = rect.max.y - (choices.len() as f32 * 36.0 * s) - 12.0 * s;
                for (index, label) in choices.iter().enumerate() {
                    let pill = Rect::from_min_size(
                        Pos2::new(text_left, choices_top + index as f32 * 36.0 * s),
                        Vec2::new((rect.max.x - 22.0 * s - text_left).max(160.0), 30.0 * s),
                    );
                    let resp = ui.interact(pill, egui::Id::new(("em1-dialogue-choice", index)), Sense::click());
                    if resp.hovered() {
                        *selected = index;
                    }
                    let active = *selected == index;
                    let fill = if active {
                        Color32::from_rgba_unmultiplied(44, 32, 20, 220)
                    } else {
                        Color32::from_rgba_unmultiplied(120, 96, 68, 55)
                    };
                    painter.rect_filled(pill, CornerRadius::same((6.0 * s) as u8), fill);
                    let icon = if index == 0 { btn_a_tex.as_ref() } else if index == 1 { btn_b_tex.as_ref() } else { None };
                    if let Some(tex) = icon {
                        let ir = Rect::from_center_size(Pos2::new(pill.min.x + 16.0 * s, pill.center().y), Vec2::splat(24.0 * s));
                        draw_image(painter, tex, ir, Color32::WHITE);
                    }
                    painter.text(
                        Pos2::new(pill.min.x + 34.0 * s, pill.center().y),
                        Align2::LEFT_CENTER,
                        label,
                        FontId::proportional(16.0 * s),
                        if active { GOLD_BRIGHT } else { INK_SEPIA },
                    );
                    if resp.clicked() {
                        answer = Some(index);
                    }
                }
                if ui.input(|i| i.key_pressed(egui::Key::Enter)) || pad_edges & 0x1000 != 0 {
                    answer = Some(*selected);
                }
            }
        });

    answer
}

// ── Authentic Retail EM1 Pause Menu (using retail parchment & pause sprites) ─

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PauseAction {
    Resume,
    CycleProfile,
    LevelSelect,
    OpenSettings,
    ExitToLauncher,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_pause_menu(
    ctx: &egui::Context,
    title: &str,
    area: &str,
    hosted: bool,
    profile_name: &str,
    hud: Option<&HudSnapshot>,
    selected: &mut usize,
    pad_edges: u16,
) -> Option<PauseAction> {
    let mut items: Vec<(String, PauseAction)> = vec![
        ("Resume Game".into(), PauseAction::Resume),
        (format!("Graphics Profile: {profile_name}"), PauseAction::CycleProfile),
    ];
    if hosted {
        items.push(("Level Select".into(), PauseAction::LevelSelect));
    }
    items.push(("Options & Controls (F10)".into(), PauseAction::OpenSettings));
    items.push((
        if hosted { "Return to Blotworx".into() } else { "Quit".into() },
        PauseAction::ExitToLauncher,
    ));

    let count = items.len();
    *selected = (*selected).min(count.saturating_sub(1));

    let (move_delta, activate, back) = ctx.input(|i| {
        let down = i.key_pressed(egui::Key::ArrowDown) || i.key_pressed(egui::Key::S);
        let up = i.key_pressed(egui::Key::ArrowUp) || i.key_pressed(egui::Key::W);
        (
            i32::from(down) - i32::from(up),
            i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Space),
            i.key_pressed(egui::Key::Escape),
        )
    });
    let pad_delta = if pad_edges & 0x0002 != 0 { 1 } else if pad_edges & 0x0001 != 0 { -1 } else { 0 };
    let delta = if pad_delta != 0 { pad_delta } else { move_delta };
    if delta != 0 {
        *selected = (*selected as i32 + delta).rem_euclid(count as i32) as usize;
    }
    if back || pad_edges & 0x2000 != 0 {
        return Some(PauseAction::Resume);
    }

    let (paper_tex, detail_tex, arrow_tex, btn_a_tex, btn_b_tex, logo_tex) = with_atlas(ctx, |a| {
        (
            a.sprite(ctx, "general_paper_9_slice.tga.dds"),
            a.sprite(ctx, "pausemenu_bkgd_detail_03.dds"),
            a.sprite_white_matted(ctx, "pausemenu_arrow.dds"),
            a.sprite(ctx, "general_icon_button_a.tga.dds"),
            a.sprite(ctx, "general_icon_button_b.tga.dds"),
            a.load_candidates(ctx, "pause_em1_logo", &[
                "HUDElements/icons/FE_MainMenu_EM_Logo_ENG_tex.nif_wii",
                "HUDElements/Flash/cooked/fe_mainmenu_em_logo_eng.dds",
            ]),
        )
    });

    let screen = ctx.content_rect();
    let s = (screen.height() / 720.0).clamp(0.78, 1.25);
    let mut chosen = None;

    egui::Area::new(egui::Id::new("em1-retail-pause"))
        .fixed_pos(screen.min)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            let (full, _) = ui.allocate_exact_size(screen.size(), Sense::click());
            let painter = ui.painter();

            // Dimmed ink wash over 3D world
            painter.rect_filled(full, 0.0, Color32::from_rgba_premultiplied(10, 10, 16, 178));

            let card_w = (460.0 * s).min(screen.width() - 40.0);
            let card_h = (190.0 + items.len() as f32 * 48.0 + if hud.is_some() { 44.0 } else { 0.0 }) * s;
            let card = Rect::from_center_size(full.center(), Vec2::new(card_w, card_h));

            // Shadow + retail 9-sliced EM1 parchment scroll
            painter.rect_filled(card.translate(Vec2::new(0.0, 8.0 * s)), CornerRadius::same((12.0 * s) as u8), Color32::from_black_alpha(180));
            if let Some(paper) = &paper_tex {
                draw_nine_slice(painter, paper, card, 28.0 * s, PARCHMENT_TINT);
            } else {
                painter.rect_filled(card, CornerRadius::same((12.0 * s) as u8), PARCHMENT_FALLBACK);
            }
            // Subtle retail pause background watermark detail inside scroll
            if let Some(detail) = &detail_tex {
                draw_image(painter, detail, card.shrink(18.0 * s), Color32::from_white_alpha(42));
            }

            // Header: retail logo for EM1 or title text
            let mut y = card.min.y + 24.0 * s;
            if title == "EPIC MICKEY" {
                if let Some(logo) = &logo_tex {
                    let lr = Rect::from_center_size(Pos2::new(card.center().x, y + 22.0 * s), Vec2::new(190.0 * s, 54.0 * s));
                    draw_image(painter, logo, lr, Color32::WHITE);
                    y += 56.0 * s;
                } else {
                    painter.text(Pos2::new(card.center().x, y + 14.0 * s), Align2::CENTER_CENTER, title, FontId::proportional(28.0 * s), INK_DARK);
                    y += 38.0 * s;
                }
            } else {
                painter.text(Pos2::new(card.center().x, y + 16.0 * s), Align2::CENTER_CENTER, title, FontId::proportional(28.0 * s), INK_DARK);
                y += 40.0 * s;
            }
            painter.text(Pos2::new(card.center().x, y), Align2::CENTER_CENTER, area, FontId::proportional(15.0 * s), INK_MUTED);
            y += 16.0 * s;
            painter.line_segment(
                [Pos2::new(card.min.x + 32.0 * s, y), Pos2::new(card.max.x - 32.0 * s, y)],
                Stroke::new(1.3 * s, Color32::from_rgba_unmultiplied(92, 68, 42, 130)),
            );
            y += 14.0 * s;

            if let Some(snap) = hud {
                let summary = format!(
                    "Hearts {}/{}   ·   Paint {}%   ·   Thinner {}%   ·   E-Tickets {}",
                    snap.health.round() as i32,
                    snap.max_health.round() as i32,
                    ((snap.paint / snap.paint_max.max(1.0)) * 100.0).round() as i32,
                    ((snap.thinner / snap.thinner_max.max(1.0)) * 100.0).round() as i32,
                    snap.e_tickets,
                );
                painter.text(Pos2::new(card.center().x, y + 10.0 * s), Align2::CENTER_CENTER, summary, FontId::proportional(13.5 * s), INK_SEPIA);
                y += 34.0 * s;
            }

            for (index, (label, action)) in items.iter().enumerate() {
                let btn = Rect::from_min_size(
                    Pos2::new(card.min.x + 34.0 * s, y + index as f32 * 48.0 * s),
                    Vec2::new(card.width() - 68.0 * s, 38.0 * s),
                );
                let resp = ui.interact(btn, egui::Id::new(("em1-pause-btn", index)), Sense::click());
                if resp.hovered() {
                    *selected = index;
                }
                let active = *selected == index;
                let fill = if active {
                    Color32::from_rgba_unmultiplied(38, 28, 18, 232)
                } else {
                    Color32::from_rgba_unmultiplied(120, 96, 66, 48)
                };
                painter.rect_filled(btn, CornerRadius::same((8.0 * s) as u8), fill);
                painter.rect_stroke(
                    btn,
                    CornerRadius::same((8.0 * s) as u8),
                    Stroke::new(if active { 1.8 * s } else { 1.0 * s }, if active { GOLD_TRIM } else { Color32::from_rgba_unmultiplied(92, 68, 42, 100) }),
                    StrokeKind::Inside,
                );
                if active {
                    if let Some(arrow) = &arrow_tex {
                        let ar = Rect::from_center_size(Pos2::new(btn.min.x + 18.0 * s, btn.center().y), Vec2::splat(20.0 * s));
                        draw_image(painter, arrow, ar, Color32::WHITE);
                    }
                }
                painter.text(
                    btn.center(),
                    Align2::CENTER_CENTER,
                    label,
                    FontId::proportional(17.5 * s),
                    if active { GOLD_BRIGHT } else { INK_SEPIA },
                );
                if resp.clicked() || (active && (activate || pad_edges & 0x1000 != 0)) {
                    chosen = Some(*action);
                }
            }

            // Footer Wii A / B prompt icons
            let fy = card.max.y - 22.0 * s;
            if let Some(tex) = &btn_a_tex {
                draw_image(painter, tex, Rect::from_center_size(Pos2::new(card.center().x - 108.0 * s, fy), Vec2::splat(22.0 * s)), Color32::WHITE);
            }
            painter.text(Pos2::new(card.center().x - 92.0 * s, fy), Align2::LEFT_CENTER, "Select", FontId::proportional(13.0 * s), INK_SEPIA);
            if let Some(tex) = &btn_b_tex {
                draw_image(painter, tex, Rect::from_center_size(Pos2::new(card.center().x + 24.0 * s, fy), Vec2::splat(22.0 * s)), Color32::WHITE);
            }
            painter.text(Pos2::new(card.center().x + 40.0 * s, fy), Align2::LEFT_CENTER, "Resume", FontId::proportional(13.0 * s), INK_SEPIA);
        });

    chosen
}
