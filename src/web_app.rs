//! WebAssembly (Emscripten + WebGL2) platform host for Blotworx Engine.
//! Provides a drop-in `eframe`-compatible runner backed by `egui`, `egui_glow`,
//! and `web/emscripten_bridge.c`, plus browser storage, gamepad, and file-picker hooks.
#![cfg(target_os = "emscripten")]

use glow::HasContext;
use std::{
    cell::RefCell,
    ffi::{c_char, c_void, CStr, CString},
    path::{Path, PathBuf},
    sync::Arc,
};

#[repr(C)]
#[derive(Clone, Copy)]
struct BwWebEvent {
    kind: i32,
    x: f32,
    y: f32,
    button_or_key: i32,
    modifiers: u32,
    code: [u8; 32],
    text: [u8; 16],
}

impl Default for BwWebEvent {
    fn default() -> Self {
        Self {
            kind: 0,
            x: 0.,
            y: 0.,
            button_or_key: 0,
            modifiers: 0,
            code: [0; 32],
            text: [0; 16],
        }
    }
}

extern "C" {
    fn bw_web_init() -> i32;
    fn bw_web_gl_proc_addr(name: *const c_char) -> *const c_void;
    fn bw_web_canvas_size(css_w: *mut i32, css_h: *mut i32, dpr: *mut f32);
    fn bw_web_pop_event(out: *mut BwWebEvent) -> i32;
    fn bw_web_time_seconds() -> f64;
    fn bw_web_focused() -> i32;
    fn bw_web_set_title(title: *const c_char);
    fn bw_web_set_cursor_grab(grab: i32);
    fn bw_web_set_cursor_visible(visible: i32);
    fn bw_web_open_url(url: *const c_char);
    fn bw_web_request_folder_picker(game_hint: *const c_char);
    fn bw_web_poll_gamepad(index: i32, buttons_out: *mut u16, axes_out: *mut f32) -> i32;
    fn bw_web_set_main_loop(callback: extern "C" fn());
    fn bw_web_log(msg: *const c_char);
    fn bw_web_log_err(msg: *const c_char);
    fn bw_web_take_mounted_game(out_buf: *mut c_char, cap: i32) -> i32;
    fn bw_web_sync_persist();
    fn bw_web_audio_push_pcm(samples: *const f32, frames: i32, sample_rate: i32);
    fn bw_web_audio_queued_seconds() -> f64;
    fn bw_web_video_open(url: *const c_char, looping: i32, muted: i32) -> i32;
    fn bw_web_video_poll(
        id: i32,
        out_w: *mut i32,
        out_h: *mut i32,
        out_time: *mut f64,
        out_ended: *mut i32,
        out_err: *mut i32,
    ) -> i32;
    fn bw_web_video_copy_rgba(id: i32, dst: *mut u8, cap: i32) -> i32;
    fn bw_web_video_close(id: i32);
}

pub(crate) fn video_open(url: &str, looping: bool, muted: bool) -> i32 {
    if let Ok(c) = CString::new(url) {
        unsafe { bw_web_video_open(c.as_ptr(), i32::from(looping), i32::from(muted)) }
    } else {
        0
    }
}

pub(crate) struct WebVideoPoll {
    pub has_frame: bool,
    pub width: u32,
    pub height: u32,
    pub time: f64,
    pub ended: bool,
    pub error: bool,
}

pub(crate) fn video_poll(id: i32) -> WebVideoPoll {
    let mut w = 0i32;
    let mut h = 0i32;
    let mut time = 0.0f64;
    let mut ended = 0i32;
    let mut err = 0i32;
    let res = unsafe { bw_web_video_poll(id, &mut w, &mut h, &mut time, &mut ended, &mut err) };
    WebVideoPoll {
        has_frame: res > 0,
        width: w.max(0) as u32,
        height: h.max(0) as u32,
        time,
        ended: ended != 0,
        error: err != 0 || res < 0,
    }
}

pub(crate) fn video_copy_rgba(id: i32, dst: &mut [u8]) -> usize {
    let n = unsafe { bw_web_video_copy_rgba(id, dst.as_mut_ptr(), dst.len() as i32) };
    n.max(0) as usize
}

pub(crate) fn video_close(id: i32) {
    if id > 0 {
        unsafe { bw_web_video_close(id); }
    }
}

thread_local! {
    static SHARED_GL: RefCell<Option<Arc<glow::Context>>> = const { RefCell::new(None) };
}

pub(crate) fn shared_gl() -> Option<Arc<glow::Context>> {
    SHARED_GL.with(|cell| cell.borrow().clone())
}

pub(crate) fn sync_persist() {
    unsafe { bw_web_sync_persist(); }
}

pub(crate) fn audio_push_pcm(interleaved_stereo: &[f32], sample_rate: u32) {
    let frames = (interleaved_stereo.len() / 2) as i32;
    if frames > 0 {
        unsafe {
            bw_web_audio_push_pcm(interleaved_stereo.as_ptr(), frames, sample_rate as i32);
        }
    }
}

pub(crate) fn audio_queued_seconds() -> f64 {
    unsafe { bw_web_audio_queued_seconds() }
}

pub(crate) fn storage() -> Option<PathBuf> {
    Some(PathBuf::from("/persist"))
}

pub(crate) fn open_url(url: &str) {
    if let Ok(c) = CString::new(url) {
        unsafe { bw_web_open_url(c.as_ptr()); }
    }
}

pub(crate) fn request_folder_picker(hint: &str) {
    if let Ok(c) = CString::new(hint) {
        unsafe { bw_web_request_folder_picker(c.as_ptr()); }
    }
}

pub(crate) fn take_mounted_game() -> Option<String> {
    let mut buf = [0u8; 512];
    let ok = unsafe { bw_web_take_mounted_game(buf.as_mut_ptr().cast(), buf.len() as i32) };
    if ok != 0 {
        let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        return String::from_utf8(buf[..len].to_vec()).ok();
    }
    None
}

pub(crate) fn gamepad(index: usize) -> (u16, [f32; 6]) {
    let mut buttons = 0u16;
    let mut axes = [0.0f32; 6];
    unsafe {
        bw_web_poll_gamepad(index as i32, &mut buttons, axes.as_mut_ptr());
    }
    (buttons, axes)
}

struct WebLogger;
impl log::Log for WebLogger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::Level::Info
    }
    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            let line = format!("[{}] {}: {}", record.level(), record.target(), record.args());
            if let Ok(c) = CString::new(line) {
                if record.level() == log::Level::Error {
                    unsafe { bw_web_log_err(c.as_ptr()); }
                } else {
                    unsafe { bw_web_log(c.as_ptr()); }
                }
            }
        }
    }
    fn flush(&self) {}
}

static WEB_LOGGER: WebLogger = WebLogger;

pub(crate) fn init_logger() {
    let _ = log::set_logger(&WEB_LOGGER);
    log::set_max_level(log::LevelFilter::Info);
    std::panic::set_hook(Box::new(|info| {
        let msg = format!("[Blotworx Web PANIC] {info}");
        if let Ok(c) = CString::new(msg) {
            unsafe { bw_web_log_err(c.as_ptr()); }
        }
    }));
}

// FileDialog adapter for web: triggers the browser's directory picker overlay.
pub(crate) struct FileDialog {
    hint: &'static str,
}
impl FileDialog {
    pub fn new() -> Self {
        Self { hint: "auto" }
    }
    pub fn set_title(self, _: &str) -> Self {
        self
    }
    pub fn add_filter(self, _: &str, _: &[&str]) -> Self {
        self
    }
    pub fn set_directory(self, _: impl AsRef<Path>) -> Self {
        self
    }
    pub fn set_file_name(self, _: &str) -> Self {
        self
    }
    pub fn pick_file(self) -> Option<PathBuf> {
        request_folder_picker(self.hint);
        None
    }
    pub fn pick_folder(self) -> Option<PathBuf> {
        request_folder_picker(self.hint);
        None
    }
    pub fn save_file(self) -> Option<PathBuf> {
        None
    }
}

fn cstr_slice(bytes: &[u8]) -> &str {
    let len = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..len]).unwrap_or("")
}

fn map_modifiers(bits: u32) -> egui::Modifiers {
    let shift = bits & 1 != 0;
    let ctrl = bits & 2 != 0;
    let alt = bits & 4 != 0;
    let mac_cmd = bits & 8 != 0;
    egui::Modifiers {
        alt,
        ctrl,
        shift,
        mac_cmd,
        command: ctrl || mac_cmd,
    }
}

fn map_mouse_button(button: i32) -> Option<egui::PointerButton> {
    match button {
        0 => Some(egui::PointerButton::Primary),
        1 => Some(egui::PointerButton::Middle),
        2 => Some(egui::PointerButton::Secondary),
        3 => Some(egui::PointerButton::Extra1),
        4 => Some(egui::PointerButton::Extra2),
        _ => None,
    }
}

fn map_key(code: &str) -> Option<egui::Key> {
    use egui::Key;
    Some(match code {
        "ArrowDown" => Key::ArrowDown,
        "ArrowLeft" => Key::ArrowLeft,
        "ArrowRight" => Key::ArrowRight,
        "ArrowUp" => Key::ArrowUp,
        "Escape" => Key::Escape,
        "Tab" => Key::Tab,
        "Backspace" => Key::Backspace,
        "Enter" | "NumpadEnter" => Key::Enter,
        "Space" => Key::Space,
        "Insert" => Key::Insert,
        "Delete" => Key::Delete,
        "Home" => Key::Home,
        "End" => Key::End,
        "PageUp" => Key::PageUp,
        "PageDown" => Key::PageDown,
        "Comma" => Key::Comma,
        "Period" => Key::Period,
        "Minus" | "NumpadSubtract" => Key::Minus,
        "Equal" => Key::Equals,
        "NumpadAdd" => Key::Plus,
        "Slash" | "NumpadDivide" => Key::Slash,
        "Backslash" => Key::Backslash,
        "Semicolon" => Key::Semicolon,
        "Quote" => Key::Quote,
        "Backquote" => Key::Backtick,
        "BracketLeft" => Key::OpenBracket,
        "BracketRight" => Key::CloseBracket,
        "Digit0" | "Numpad0" => Key::Num0,
        "Digit1" | "Numpad1" => Key::Num1,
        "Digit2" | "Numpad2" => Key::Num2,
        "Digit3" | "Numpad3" => Key::Num3,
        "Digit4" | "Numpad4" => Key::Num4,
        "Digit5" | "Numpad5" => Key::Num5,
        "Digit6" | "Numpad6" => Key::Num6,
        "Digit7" | "Numpad7" => Key::Num7,
        "Digit8" | "Numpad8" => Key::Num8,
        "Digit9" | "Numpad9" => Key::Num9,
        "KeyA" => Key::A,
        "KeyB" => Key::B,
        "KeyC" => Key::C,
        "KeyD" => Key::D,
        "KeyE" => Key::E,
        "KeyF" => Key::F,
        "KeyG" => Key::G,
        "KeyH" => Key::H,
        "KeyI" => Key::I,
        "KeyJ" => Key::J,
        "KeyK" => Key::K,
        "KeyL" => Key::L,
        "KeyM" => Key::M,
        "KeyN" => Key::N,
        "KeyO" => Key::O,
        "KeyP" => Key::P,
        "KeyQ" => Key::Q,
        "KeyR" => Key::R,
        "KeyS" => Key::S,
        "KeyT" => Key::T,
        "KeyU" => Key::U,
        "KeyV" => Key::V,
        "KeyW" => Key::W,
        "KeyX" => Key::X,
        "KeyY" => Key::Y,
        "KeyZ" => Key::Z,
        "F1" => Key::F1,
        "F2" => Key::F2,
        "F3" => Key::F3,
        "F4" => Key::F4,
        "F5" => Key::F5,
        "F6" => Key::F6,
        "F7" => Key::F7,
        "F8" => Key::F8,
        "F9" => Key::F9,
        "F10" => Key::F10,
        "F11" => Key::F11,
        "F12" => Key::F12,
        _ => return None,
    })
}

pub(crate) mod eframe {
    use super::*;
    pub use glow;

    pub struct Frame {
        gl: Arc<glow::Context>,
    }

    impl Frame {
        pub fn gl(&self) -> Option<&Arc<glow::Context>> {
            Some(&self.gl)
        }
    }

    pub struct CreationContext {
        pub egui_ctx: egui::Context,
        pub gl: Option<Arc<glow::Context>>,
    }

    pub struct NativeOptions {
        pub depth_buffer: u8,
        pub viewport: egui::ViewportBuilder,
        pub glow_options: egui_glow::GlowConfiguration,
    }

    impl Default for NativeOptions {
        fn default() -> Self {
            Self {
                depth_buffer: 24,
                viewport: egui::ViewportBuilder::default(),
                glow_options: egui_glow::GlowConfiguration::default(),
            }
        }
    }

    pub trait App {
        fn ui(&mut self, ui: &mut egui::Ui, frame: &mut Frame);
        fn on_exit(&mut self, _gl: Option<&glow::Context>) {}
    }

    pub type AppCreator<'a> = Box<
        dyn FnOnce(&CreationContext) -> Result<Box<dyn App>, Box<dyn std::error::Error + Send + Sync>>
            + 'a,
    >;

    struct WebRunner {
        ctx: egui::Context,
        gl: Arc<glow::Context>,
        painter: egui_glow::Painter,
        app: Box<dyn App>,
        frame: Frame,
        pointer_pos: egui::Pos2,
        modifiers: egui::Modifiers,
    }

    thread_local! {
        static RUNNER: RefCell<Option<WebRunner>> = const { RefCell::new(None) };
    }

    extern "C" fn main_loop_tick() {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        RUNNER.with(|cell| {
            let mut borrow = cell.borrow_mut();
            let Some(runner) = borrow.as_mut() else {
                return;
            };
            let mut css_w = 1280i32;
            let mut css_h = 800i32;
            let mut dpr = 1.0f32;
            unsafe { bw_web_canvas_size(&mut css_w, &mut css_h, &mut dpr); }
            let css_w = css_w.max(64) as f32;
            let css_h = css_h.max(64) as f32;
            let px_w = (css_w * dpr).round().max(64.0) as u32;
            let px_h = (css_h * dpr).round().max(64.0) as u32;

            let mut events = Vec::new();
            let mut ev = BwWebEvent::default();
            while unsafe { bw_web_pop_event(&mut ev) } != 0 {
                runner.modifiers = map_modifiers(ev.modifiers);
                match ev.kind {
                    1 => {
                        runner.pointer_pos = egui::pos2(ev.x, ev.y);
                        events.push(egui::Event::PointerMoved(runner.pointer_pos));
                    }
                    2 | 3 => {
                        runner.pointer_pos = egui::pos2(ev.x, ev.y);
                        if let Some(button) = map_mouse_button(ev.button_or_key) {
                            events.push(egui::Event::PointerButton {
                                pos: runner.pointer_pos,
                                button,
                                pressed: ev.kind == 2,
                                modifiers: runner.modifiers,
                            });
                        }
                    }
                    4 => {
                        let unit = match ev.button_or_key {
                            1 => egui::MouseWheelUnit::Line,
                            2 => egui::MouseWheelUnit::Page,
                            _ => egui::MouseWheelUnit::Point,
                        };
                        events.push(egui::Event::MouseWheel {
                            unit,
                            delta: egui::vec2(ev.x, ev.y),
                            modifiers: runner.modifiers,
                            phase: egui::TouchPhase::Move,
                        });
                    }
                    5 | 6 => {
                        let code = cstr_slice(&ev.code);
                        if let Some(key) = map_key(code) {
                            events.push(egui::Event::Key {
                                key,
                                physical_key: Some(key),
                                pressed: ev.kind == 5,
                                repeat: ev.button_or_key != 0,
                                modifiers: runner.modifiers,
                            });
                        }
                    }
                    7 => {
                        let text = cstr_slice(&ev.text);
                        if !text.is_empty() {
                            events.push(egui::Event::Text(text.to_owned()));
                        }
                    }
                    8 => {
                        events.push(egui::Event::MouseMoved(egui::vec2(ev.x, ev.y)));
                    }
                    9 => {
                        events.push(egui::Event::WindowFocused(ev.button_or_key != 0));
                    }
                    _ => {}
                }
            }

            let mut raw = egui::RawInput::default();
            raw.time = Some(unsafe { bw_web_time_seconds() });
            raw.focused = unsafe { bw_web_focused() != 0 };
            raw.screen_rect = Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(css_w, css_h),
            ));
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(dpr);
            raw.events = events;

            let mut full = runner.ctx.run_ui(raw, |ui| {
                runner.app.ui(ui, &mut runner.frame);
            });

            // Handle viewport commands (title, pointer lock, cursor visibility)
            for (_, viewport) in &full.viewport_output {
                for cmd in &viewport.commands {
                    match cmd {
                        egui::ViewportCommand::Title(title) => {
                            if let Ok(c) = CString::new(title.as_str()) {
                                unsafe { bw_web_set_title(c.as_ptr()); }
                            }
                        }
                        egui::ViewportCommand::CursorGrab(mode) => {
                            let grab = !matches!(mode, egui::CursorGrab::None);
                            unsafe { bw_web_set_cursor_grab(i32::from(grab)); }
                        }
                        egui::ViewportCommand::CursorVisible(visible) => {
                            unsafe { bw_web_set_cursor_visible(i32::from(*visible)); }
                        }
                        _ => {}
                    }
                }
            }

            let primitives = runner.ctx.tessellate(full.shapes, dpr);
            unsafe {
                runner.gl.viewport(0, 0, px_w as i32, px_h as i32);
                runner.gl.clear_color(0.055, 0.067, 0.11, 1.0);
                runner.gl.clear(glow::COLOR_BUFFER_BIT | glow::DEPTH_BUFFER_BIT);
            }
            runner.painter.paint_and_update_textures(
                [px_w, px_h],
                dpr,
                &primitives,
                &mut full.textures_delta,
            );
        });
        }));
    }

    pub fn run_native(
        app_name: &str,
        _native_options: NativeOptions,
        app_creator: AppCreator<'_>,
    ) -> Result<(), String> {
        init_logger();
        let ok = unsafe { bw_web_init() };
        if ok == 0 {
            return Err("Failed to initialize WebGL2 context on #canvas".to_owned());
        }
        if let Ok(c) = CString::new(app_name) {
            unsafe { bw_web_set_title(c.as_ptr()); }
        }
        let gl = Arc::new(unsafe {
            glow::Context::from_loader_function(|name| {
                let c = CString::new(name).unwrap_or_default();
                bw_web_gl_proc_addr(c.as_ptr())
            })
        });
        SHARED_GL.with(|cell| *cell.borrow_mut() = Some(gl.clone()));
        let painter = egui_glow::Painter::new(
            gl.clone(),
            "",
            Some(egui_glow::ShaderVersion::Es300),
            false,
        )
        .map_err(|e| format!("WebGL2 egui_glow Painter init failed: {e}"))?;
        let egui_ctx = egui::Context::default();
        let cc = CreationContext {
            egui_ctx: egui_ctx.clone(),
            gl: Some(gl.clone()),
        };
        let app = app_creator(&cc).map_err(|e| format!("Blotworx web app init failed: {e}"))?;
        RUNNER.with(|cell| {
            *cell.borrow_mut() = Some(WebRunner {
                ctx: egui_ctx,
                gl: gl.clone(),
                painter,
                app,
                frame: Frame { gl },
                pointer_pos: egui::Pos2::ZERO,
                modifiers: egui::Modifiers::NONE,
            });
        });
        unsafe { bw_web_set_main_loop(main_loop_tick); }
        Ok(())
    }
}
