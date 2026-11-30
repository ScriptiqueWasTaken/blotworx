// Native C11 Emscripten HTML5/WebGL2 bridge for Blotworx Engine.
// Provides WebGL2 context setup, GL proc address lookup, input event queue,
// pointer lock, gamepad polling, and virtual filesystem / browser hooks.
#include <emscripten.h>
#include <emscripten/html5.h>
#include <emscripten/html5_webgl.h>
#include <EGL/egl.h>
#include <GLES3/gl3.h>
#include <stdint.h>
#include <string.h>
#include <stdio.h>
#include <math.h>

typedef enum {
    BW_EV_NONE = 0,
    BW_EV_MOUSE_MOVE = 1,
    BW_EV_MOUSE_DOWN = 2,
    BW_EV_MOUSE_UP = 3,
    BW_EV_WHEEL = 4,
    BW_EV_KEY_DOWN = 5,
    BW_EV_KEY_UP = 6,
    BW_EV_TEXT = 7,
    BW_EV_MOUSE_DELTA = 8,
    BW_EV_FOCUS = 9,
    BW_EV_RESIZE = 10,
} BwEventKind;

typedef struct {
    int32_t kind;
    float x;
    float y;
    int32_t button_or_key;
    uint32_t modifiers; // 1=shift, 2=ctrl, 4=alt, 8=meta
    char code[32];
    char text[16];
} BwWebEvent;

#define BW_EV_CAP 512
static BwWebEvent g_events[BW_EV_CAP];
static int32_t g_ev_head = 0;
static int32_t g_ev_tail = 0;

static EMSCRIPTEN_WEBGL_CONTEXT_HANDLE g_gl_ctx = 0;
static int32_t g_css_w = 1280;
static int32_t g_css_h = 800;
static float g_dpr = 1.0f;
static int32_t g_pointer_locked = 0;
static int32_t g_want_pointer_lock = 0;
static int32_t g_focused = 1;

static void resume_web_audio(void) {
    EM_ASM({
        if (window.__bwAudio && window.__bwAudio.ctx && window.__bwAudio.ctx.state === 'suspended') {
            window.__bwAudio.ctx.resume().catch(function(){});
        }
        if (window.__bwVideos) {
            for (var k in window.__bwVideos) {
                var v = window.__bwVideos[k];
                if (v && v.el && !v.wantMuted && v.el.muted) {
                    v.el.muted = false;
                    v.el.play().catch(function(){});
                }
            }
        }
    });
}

static void try_request_pointer_lock(void) {
    EM_ASM({
        try {
            var c = document.getElementById('canvas');
            if (c && c.requestPointerLock) {
                var res = c.requestPointerLock();
                if (res && typeof res.catch === 'function') res.catch(function(){});
            }
        } catch (e) {}
    });
}

static void push_event(const BwWebEvent *ev) {
    int32_t next = (g_ev_head + 1) % BW_EV_CAP;
    if (next == g_ev_tail) {
        g_ev_tail = (g_ev_tail + 1) % BW_EV_CAP;
    }
    g_events[g_ev_head] = *ev;
    g_ev_head = next;
}

static uint32_t pack_mods(EM_BOOL shift, EM_BOOL ctrl, EM_BOOL alt, EM_BOOL meta) {
    return (shift ? 1u : 0u) | (ctrl ? 2u : 0u) | (alt ? 4u : 0u) | (meta ? 8u : 0u);
}

static void update_canvas_metrics(void) {
    double w = 1280.0, h = 800.0;
    emscripten_get_element_css_size("#canvas", &w, &h);
    if (w < 64.0) w = 1280.0;
    if (h < 64.0) h = 800.0;
    double dpr = emscripten_get_device_pixel_ratio();
    if (dpr < 0.5 || dpr > 4.0) dpr = 1.0;
    int32_t nw = (int32_t)llround(w);
    int32_t nh = (int32_t)llround(h);
    int32_t pw = (int32_t)llround(w * dpr);
    int32_t ph = (int32_t)llround(h * dpr);
    if (pw < 64) pw = 64;
    if (ph < 64) ph = 64;
    int32_t cur_pw = 0, cur_ph = 0;
    emscripten_get_canvas_element_size("#canvas", &cur_pw, &cur_ph);
    if (cur_pw != pw || cur_ph != ph) {
        emscripten_set_canvas_element_size("#canvas", pw, ph);
    }
    g_css_w = nw;
    g_css_h = nh;
    g_dpr = (float)dpr;
}

static EM_BOOL on_resize(int eventType, const EmscriptenUiEvent *e, void *userData) {
    (void)eventType; (void)e; (void)userData;
    update_canvas_metrics();
    BwWebEvent ev = {0};
    ev.kind = BW_EV_RESIZE;
    ev.x = (float)g_css_w;
    ev.y = (float)g_css_h;
    push_event(&ev);
    return EM_FALSE;
}

static EM_BOOL on_mouse_move(int eventType, const EmscriptenMouseEvent *e, void *userData) {
    (void)eventType; (void)userData;
    uint32_t mods = pack_mods(e->shiftKey, e->ctrlKey, e->altKey, e->metaKey);
    if (g_pointer_locked) {
        BwWebEvent dev = {0};
        dev.kind = BW_EV_MOUSE_DELTA;
        dev.x = (float)e->movementX;
        dev.y = (float)e->movementY;
        dev.modifiers = mods;
        push_event(&dev);
    } else {
        BwWebEvent ev = {0};
        ev.kind = BW_EV_MOUSE_MOVE;
        ev.x = (float)e->targetX;
        ev.y = (float)e->targetY;
        ev.modifiers = mods;
        push_event(&ev);
        // Also emit mouse deltas during right-drag or when pointer lock was
        // requested (e.g. before user click grants lock or in automation) so
        // camera orbit / mouse-look always responds smoothly.
        if (((e->buttons & 2) || g_want_pointer_lock) && (e->movementX != 0 || e->movementY != 0)) {
            BwWebEvent dev = {0};
            dev.kind = BW_EV_MOUSE_DELTA;
            dev.x = (float)e->movementX;
            dev.y = (float)e->movementY;
            dev.modifiers = mods;
            push_event(&dev);
        }
    }
    return EM_FALSE;
}

static EM_BOOL on_mouse_down(int eventType, const EmscriptenMouseEvent *e, void *userData) {
    (void)eventType; (void)userData;
    resume_web_audio();
    if (g_want_pointer_lock && !g_pointer_locked) {
        try_request_pointer_lock();
    }
    BwWebEvent ev = {0};
    ev.kind = BW_EV_MOUSE_DOWN;
    ev.x = (float)e->targetX;
    ev.y = (float)e->targetY;
    ev.button_or_key = e->button;
    ev.modifiers = pack_mods(e->shiftKey, e->ctrlKey, e->altKey, e->metaKey);
    push_event(&ev);
    return EM_FALSE;
}

static EM_BOOL on_mouse_up(int eventType, const EmscriptenMouseEvent *e, void *userData) {
    (void)eventType; (void)userData;
    BwWebEvent ev = {0};
    ev.kind = BW_EV_MOUSE_UP;
    ev.x = (float)e->targetX;
    ev.y = (float)e->targetY;
    ev.button_or_key = e->button;
    ev.modifiers = pack_mods(e->shiftKey, e->ctrlKey, e->altKey, e->metaKey);
    push_event(&ev);
    return EM_FALSE;
}

static EM_BOOL on_wheel(int eventType, const EmscriptenWheelEvent *e, void *userData) {
    (void)eventType; (void)userData;
    BwWebEvent ev = {0};
    ev.kind = BW_EV_WHEEL;
    ev.x = (float)(-e->deltaX);
    ev.y = (float)(-e->deltaY);
    ev.button_or_key = (int32_t)e->deltaMode;
    ev.modifiers = pack_mods(e->mouse.shiftKey, e->mouse.ctrlKey, e->mouse.altKey, e->mouse.metaKey);
    push_event(&ev);
    return EM_TRUE;
}

static int is_input_focused_in_dom(void) {
    return EM_ASM_INT({
        var el = document.activeElement;
        if (!el) return 0;
        var tag = el.tagName;
        return (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') ? 1 : 0;
    });
}

static EM_BOOL on_key(int eventType, const EmscriptenKeyboardEvent *e, void *userData) {
    (void)userData;
    if (is_input_focused_in_dom()) {
        return EM_FALSE;
    }
    int down = (eventType == EMSCRIPTEN_EVENT_KEYDOWN);
    if (down) {
        resume_web_audio();
    }
    BwWebEvent ev = {0};
    ev.kind = down ? BW_EV_KEY_DOWN : BW_EV_KEY_UP;
    ev.button_or_key = e->repeat ? 1 : 0;
    ev.modifiers = pack_mods(e->shiftKey, e->ctrlKey, e->altKey, e->metaKey);
    strncpy(ev.code, e->code, sizeof(ev.code) - 1);
    strncpy(ev.text, e->key, sizeof(ev.text) - 1);
    push_event(&ev);

    if (down && !e->ctrlKey && !e->altKey && !e->metaKey) {
        size_t len = strlen(e->key);
        if (len >= 1 && len <= 4 && (unsigned char)e->key[0] >= 0x20) {
            // Printable character (UTF-8 single glyph)
            BwWebEvent tev = {0};
            tev.kind = BW_EV_TEXT;
            strncpy(tev.text, e->key, sizeof(tev.text) - 1);
            push_event(&tev);
        }
    }
    // Prevent default browser scrolling on Space / Arrows / Tab / F10
    if (strcmp(e->code, "Space") == 0 ||
        strcmp(e->code, "ArrowUp") == 0 ||
        strcmp(e->code, "ArrowDown") == 0 ||
        strcmp(e->code, "ArrowLeft") == 0 ||
        strcmp(e->code, "ArrowRight") == 0 ||
        strcmp(e->code, "Tab") == 0 ||
        strcmp(e->code, "F10") == 0 ||
        strcmp(e->code, "Backspace") == 0) {
        return EM_TRUE;
    }
    return EM_FALSE;
}

static EM_BOOL on_pointerlock(int eventType, const EmscriptenPointerlockChangeEvent *e, void *userData) {
    (void)eventType; (void)userData;
    g_pointer_locked = e->isActive ? 1 : 0;
    return EM_FALSE;
}

static EM_BOOL on_focus(int eventType, const EmscriptenFocusEvent *e, void *userData) {
    (void)e; (void)userData;
    g_focused = (eventType == EMSCRIPTEN_EVENT_FOCUS) ? 1 : 0;
    BwWebEvent ev = {0};
    ev.kind = BW_EV_FOCUS;
    ev.button_or_key = g_focused;
    push_event(&ev);
    return EM_FALSE;
}

EM_JS(void, bw_web_mount_fs, (void), {
    try { FS.mkdir('/persist'); } catch (e) {}
    try {
        if (typeof IDBFS !== 'undefined') {
            FS.mount(IDBFS, {}, '/persist');
            FS.syncfs(true, function(err) {
                if (err) console.warn('[Blotworx Web] IDBFS load:', err);
                else console.log('[Blotworx Web] IDBFS /persist synced');
            });
        }
    } catch (e) {
        console.warn('[Blotworx Web] IDBFS unavailable, using memory /persist:', e);
    }
    try { FS.mkdir('/game'); } catch (e) {}
    try { FS.mkdir('/game/em1'); } catch (e) {}
    try { FS.mkdir('/game/em2'); } catch (e) {}
    if (window.onBlotworxWasmReady) {
        window.onBlotworxWasmReady();
    }
});

int32_t bw_web_init(void) {
    update_canvas_metrics();
    EmscriptenWebGLContextAttributes attrs;
    emscripten_webgl_init_context_attributes(&attrs);
    attrs.alpha = EM_FALSE;
    attrs.depth = EM_TRUE;
    attrs.stencil = EM_TRUE;
    attrs.antialias = EM_FALSE;
    attrs.premultipliedAlpha = EM_FALSE;
    attrs.preserveDrawingBuffer = EM_TRUE;
    attrs.powerPreference = EM_WEBGL_POWER_PREFERENCE_HIGH_PERFORMANCE;
    attrs.majorVersion = 2;
    attrs.minorVersion = 0;
    attrs.enableExtensionsByDefault = EM_TRUE;

    g_gl_ctx = emscripten_webgl_create_context("#canvas", &attrs);
    if (g_gl_ctx <= 0) {
        fprintf(stderr, "[Blotworx Web] Failed to create WebGL2 context (code %d)\n", (int)g_gl_ctx);
        return 0;
    }
    emscripten_webgl_make_context_current(g_gl_ctx);
    // Enable useful WebGL2 extensions if available (float render targets, anisotropic filtering, S3TC/DXT)
    emscripten_webgl_enable_extension(g_gl_ctx, "EXT_color_buffer_float");
    emscripten_webgl_enable_extension(g_gl_ctx, "EXT_texture_filter_anisotropic");
    emscripten_webgl_enable_extension(g_gl_ctx, "OES_texture_float_linear");
    emscripten_webgl_enable_extension(g_gl_ctx, "WEBGL_compressed_texture_s3tc");
    emscripten_webgl_enable_extension(g_gl_ctx, "WEBGL_compressed_texture_s3tc_srgb");

    emscripten_set_resize_callback(EMSCRIPTEN_EVENT_TARGET_WINDOW, NULL, EM_FALSE, on_resize);
    emscripten_set_mousemove_callback("#canvas", NULL, EM_FALSE, on_mouse_move);
    emscripten_set_mousedown_callback("#canvas", NULL, EM_FALSE, on_mouse_down);
    emscripten_set_mouseup_callback(EMSCRIPTEN_EVENT_TARGET_WINDOW, NULL, EM_FALSE, on_mouse_up);
    emscripten_set_wheel_callback("#canvas", NULL, EM_FALSE, on_wheel);
    emscripten_set_keydown_callback(EMSCRIPTEN_EVENT_TARGET_WINDOW, NULL, EM_FALSE, on_key);
    emscripten_set_keyup_callback(EMSCRIPTEN_EVENT_TARGET_WINDOW, NULL, EM_FALSE, on_key);
    emscripten_set_pointerlockchange_callback(EMSCRIPTEN_EVENT_TARGET_DOCUMENT, NULL, EM_FALSE, on_pointerlock);
    emscripten_set_focus_callback(EMSCRIPTEN_EVENT_TARGET_WINDOW, NULL, EM_FALSE, on_focus);
    emscripten_set_blur_callback(EMSCRIPTEN_EVENT_TARGET_WINDOW, NULL, EM_FALSE, on_focus);

    // Ensure /persist (backed by IndexedDB IDBFS) and /game directories exist
    bw_web_mount_fs();
    return 1;
}

void *bw_web_gl_proc_addr(const char *name) {
    return (void *)emscripten_webgl_get_proc_address(name);
}

void bw_web_canvas_size(int32_t *css_w, int32_t *css_h, float *dpr) {
    update_canvas_metrics();
    if (css_w) *css_w = g_css_w;
    if (css_h) *css_h = g_css_h;
    if (dpr) *dpr = g_dpr;
}

int32_t bw_web_pop_event(BwWebEvent *out) {
    if (g_ev_tail == g_ev_head) return 0;
    *out = g_events[g_ev_tail];
    g_ev_tail = (g_ev_tail + 1) % BW_EV_CAP;
    return 1;
}

double bw_web_time_seconds(void) {
    return emscripten_get_now() * 0.001;
}

int32_t bw_web_focused(void) {
    return g_focused;
}

void bw_web_set_title(const char *title) {
    EM_ASM({
        document.title = UTF8ToString($0);
    }, title);
}

void bw_web_set_cursor_grab(int32_t grab) {
    g_want_pointer_lock = grab ? 1 : 0;
    if (grab && !g_pointer_locked) {
        try_request_pointer_lock();
    } else if (!grab && g_pointer_locked) {
        emscripten_exit_pointerlock();
    }
}

void bw_web_set_cursor_visible(int32_t visible) {
    EM_ASM({
        var c = document.getElementById('canvas');
        if (c) c.style.cursor = $0 ? 'default' : 'none';
    }, visible);
}

void bw_web_open_url(const char *url) {
    EM_ASM({
        window.open(UTF8ToString($0), '_blank', 'noopener');
    }, url);
}

void bw_web_request_folder_picker(const char *game_hint) {
    EM_ASM({
        if (window.blotworxOpenFolderPicker) {
            window.blotworxOpenFolderPicker(UTF8ToString($0));
        }
    }, game_hint);
}

int32_t bw_web_poll_gamepad(int32_t index, uint16_t *buttons_out, float axes_out[6]) {
    if (buttons_out) *buttons_out = 0;
    if (axes_out) memset(axes_out, 0, sizeof(float) * 6);
    EmscriptenGamepadEvent pad;
    if (emscripten_sample_gamepad_data() != EMSCRIPTEN_RESULT_SUCCESS) return 0;
    if (emscripten_get_gamepad_status(index, &pad) != EMSCRIPTEN_RESULT_SUCCESS || !pad.connected) return 0;
    // Standard W3C Gamepad mapping -> XInput bitmask used by Blotworx input.rs
    uint16_t b = 0;
    #define BTN(i) ((i) < pad.numButtons && pad.digitalButton[i])
    if (BTN(12)) b |= 0x0001; // DPad Up
    if (BTN(13)) b |= 0x0002; // DPad Down
    if (BTN(14)) b |= 0x0004; // DPad Left
    if (BTN(15)) b |= 0x0008; // DPad Right
    if (BTN(9))  b |= 0x0010; // Start
    if (BTN(8))  b |= 0x0020; // Back / Select
    if (BTN(10)) b |= 0x0040; // Left Thumb
    if (BTN(11)) b |= 0x0080; // Right Thumb
    if (BTN(4))  b |= 0x0100; // LB
    if (BTN(5))  b |= 0x0200; // RB
    if (BTN(0))  b |= 0x1000; // A
    if (BTN(1))  b |= 0x2000; // B
    if (BTN(2))  b |= 0x4000; // X
    if (BTN(3))  b |= 0x8000; // Y
    #undef BTN
    if (buttons_out) *buttons_out = b;
    if (axes_out) {
        axes_out[0] = (pad.numAxes > 0) ? (float)pad.axis[0] : 0.0f;
        axes_out[1] = (pad.numAxes > 1) ? (float)(-pad.axis[1]) : 0.0f;
        axes_out[2] = (pad.numAxes > 2) ? (float)pad.axis[2] : 0.0f;
        axes_out[3] = (pad.numAxes > 3) ? (float)(-pad.axis[3]) : 0.0f;
        axes_out[4] = (pad.numButtons > 6) ? (float)pad.analogButton[6] : 0.0f;
        axes_out[5] = (pad.numButtons > 7) ? (float)pad.analogButton[7] : 0.0f;
    }
    return 1;
}

void bw_web_set_main_loop(void (*callback)(void)) {
    emscripten_set_main_loop(callback, 0, 1);
}

void bw_web_log(const char *msg) {
    EM_ASM({
        console.log(UTF8ToString($0));
    }, msg);
}

void bw_web_log_err(const char *msg) {
    EM_ASM({
        console.error(UTF8ToString($0));
    }, msg);
}

// Check if JS has mounted a new game root (/game/em1 or /game/em2)
int32_t bw_web_take_mounted_game(char *out_buf, int32_t cap) {
    return EM_ASM_INT({
        if (!window.__bwMountedQueue || window.__bwMountedQueue.length === 0) return 0;
        var next = window.__bwMountedQueue.shift();
        stringToUTF8(next, $0, $1);
        return 1;
    }, out_buf, cap);
}

EM_JS(void, bw_web_sync_persist, (void), {
    try {
        if (typeof IDBFS !== 'undefined') {
            FS.syncfs(false, function(err) {
                if (err) console.warn('[Blotworx Web] IDBFS save:', err);
            });
        }
    } catch (e) {}
});

EM_JS(void, bw_web_audio_push_pcm, (const float *samples, int32_t frames, int32_t sample_rate), {
    if (!samples || frames <= 0 || sample_rate <= 0) return;
    try {
        var AudioCtx = window.AudioContext || window.webkitAudioContext;
        if (!AudioCtx) return;
        if (!window.__bwAudio) {
            window.__bwAudio = { ctx: new AudioCtx({ sampleRate: sample_rate }), nextTime: 0 };
        }
        var a = window.__bwAudio;
        var ctx = a.ctx;
        if (ctx.state === 'suspended') return;
        var buf = ctx.createBuffer(2, frames, sample_rate);
        var ch0 = buf.getChannelData(0);
        var ch1 = buf.getChannelData(1);
        var base = samples >> 2;
        var f32 = HEAPF32;
        for (var i = 0; i < frames; i++) {
            ch0[i] = f32[base + i * 2];
            ch1[i] = f32[base + i * 2 + 1];
        }
        var src = ctx.createBufferSource();
        src.buffer = buf;
        src.connect(ctx.destination);
        var now = ctx.currentTime;
        if (a.nextTime < now + 0.015) a.nextTime = now + 0.02;
        if (a.nextTime - now > 0.35) return;
        src.start(a.nextTime);
        a.nextTime += frames / sample_rate;
    } catch (e) {}
});

EM_JS(double, bw_web_audio_queued_seconds, (void), {
    if (!window.__bwAudio || !window.__bwAudio.ctx) return 0.0;
    var a = window.__bwAudio;
    var diff = a.nextTime - a.ctx.currentTime;
    return diff > 0.0 ? diff : 0.0;
});

EM_JS(int32_t, bw_web_video_open, (const char *url_ptr, int32_t looping, int32_t muted), {
    try {
        var url = UTF8ToString(url_ptr);
        if (!window.__bwVideos) {
            window.__bwVideos = {};
            window.__bwNextVideoId = 1;
        }
        var id = window.__bwNextVideoId++;
        var el = document.createElement('video');
        el.crossOrigin = 'anonymous';
        el.playsInline = true;
        el.loop = !!looping;
        el.muted = !!muted;
        el.preload = 'auto';
        el.src = url;
        var canvas = document.createElement('canvas');
        var ctx = canvas.getContext('2d', { willReadFrequently: true });
        var rec = { el: el, canvas: canvas, ctx: ctx, lastTime: -1.0, err: 0, wantMuted: !!muted, frameCount: 0 };
        el.addEventListener('error', function() { rec.err = 1; });
        window.__bwVideos[id] = rec;
        var p = el.play();
        if (p && typeof p.catch === 'function') {
            p.catch(function() {
                // Autoplay with audio blocked before gesture: retry muted so video plays immediately
                el.muted = true;
                var p2 = el.play();
                if (p2 && typeof p2.catch === 'function') p2.catch(function() {});
            });
        }
        return id;
    } catch (e) {
        return 0;
    }
});

EM_JS(int32_t, bw_web_video_poll, (int32_t id, int32_t *out_w, int32_t *out_h, double *out_time, int32_t *out_ended, int32_t *out_err), {
    var rec = window.__bwVideos && window.__bwVideos[id];
    if (!rec) {
        if (out_err) HEAP32[out_err >> 2] = 1;
        return -1;
    }
    var el = rec.el;
    if (out_err) HEAP32[out_err >> 2] = rec.err ? 1 : 0;
    if (out_ended) HEAP32[out_ended >> 2] = el.ended ? 1 : 0;
    if (out_time) HEAPF64[out_time >> 3] = el.currentTime || 0.0;
    if (rec.err) return -1;
    if (el.readyState < 2 || !el.videoWidth || !el.videoHeight) return 0;
    if (out_w) HEAP32[out_w >> 2] = el.videoWidth;
    if (out_h) HEAP32[out_h >> 2] = el.videoHeight;
    if (rec.frameCount === 0 || el.currentTime !== rec.lastTime) {
        rec.lastTime = el.currentTime;
        rec.frameCount++;
        return 1;
    }
    return 0;
});

EM_JS(int32_t, bw_web_video_copy_rgba, (int32_t id, uint8_t *dst_ptr, int32_t cap_bytes), {
    var rec = window.__bwVideos && window.__bwVideos[id];
    if (!rec) return 0;
    var el = rec.el;
    var w = el.videoWidth | 0;
    var h = el.videoHeight | 0;
    var need = w * h * 4;
    if (w <= 0 || h <= 0 || need > cap_bytes) return 0;
    if (rec.canvas.width !== w || rec.canvas.height !== h) {
        rec.canvas.width = w;
        rec.canvas.height = h;
    }
    rec.ctx.drawImage(el, 0, 0, w, h);
    var img = rec.ctx.getImageData(0, 0, w, h);
    HEAPU8.set(img.data, dst_ptr);
    return need;
});

EM_JS(void, bw_web_video_close, (int32_t id), {
    var rec = window.__bwVideos && window.__bwVideos[id];
    if (!rec) return;
    try {
        rec.el.pause();
        rec.el.removeAttribute('src');
        rec.el.load();
    } catch (e) {}
    delete window.__bwVideos[id];
});
