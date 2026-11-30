// WebGL2 / OpenGL ES 3.00 RenderBackend for Ruffle Scaleform (.gfx) UI movies.
// Shares the active `glow::Context` with the 3D renderer and egui_glow, saving
// and restoring all WebGL2 state around every offscreen UI render pass.

use anyhow::{anyhow, Result};
use bytemuck::{Pod, Zeroable};
use glow::HasContext;
use ruffle_render::{
    backend::{
        BitmapCacheEntry, Context3D, Context3DProfile, PixelBenderOutput, PixelBenderTarget,
        RenderBackend, ShapeHandle, ShapeHandleImpl, ViewportDimensions,
    },
    bitmap::{
        Bitmap, BitmapHandle, BitmapHandleImpl, BitmapSource, PixelRegion, PixelSnapping,
        RgbaBufRead, SyncHandle,
    },
    commands::{CommandHandler, CommandList, RenderBlendMode},
    error::Error as RenderError,
    lines::{emulate_line, emulate_line_rect},
    matrix::Matrix,
    matrix3d::Matrix3D,
    pixel_bender::{PixelBenderShader, PixelBenderShaderHandle},
    pixel_bender_support::PixelBenderShaderArgument,
    quality::StageQuality,
    shape_utils::{DistilledShape, GradientType},
    tessellator::{DrawType as TessDrawType, Gradient as TessGradient, ShapeTessellator},
    transform::Transform,
};
use std::{
    any::Any,
    borrow::Cow,
    cell::RefCell,
    fmt,
    num::NonZeroU32,
    sync::Arc,
};
use swf::{BlendMode, Color, ColorTransform, GradientInterpolation, GradientSpread};

const GRADIENT_RAMP_WIDTH: usize = 256;

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
struct ColorVert {
    pos: [f32; 2],
    color: [f32; 4],
}

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
struct UvVert {
    pos: [f32; 2],
    uv: [f32; 3],
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum MaskState {
    NoMask,
    DrawMaskStencil,
    DrawMaskedContent,
    ClearMaskStencil,
}

struct GlStateGuard {
    gl: Arc<glow::Context>,
    prev_draw_fbo: Option<glow::NativeFramebuffer>,
    prev_read_fbo: Option<glow::NativeFramebuffer>,
    prev_viewport: [i32; 4],
    prev_scissor: bool,
    prev_depth: bool,
    prev_stencil: bool,
    prev_cull: bool,
    prev_blend: bool,
    prev_program: Option<glow::NativeProgram>,
    prev_vao: Option<glow::NativeVertexArray>,
    prev_vbo: Option<glow::NativeBuffer>,
    prev_ebo: Option<glow::NativeBuffer>,
    prev_active_tex: u32,
    prev_tex2d: Option<glow::NativeTexture>,
    prev_sampler: Option<glow::NativeSampler>,
    prev_unpack_align: i32,
    prev_pack_align: i32,
}

impl GlStateGuard {
    unsafe fn save(gl: Arc<glow::Context>) -> Self {
        let prev_draw_fbo = NonZeroU32::new(gl.get_parameter_i32(glow::DRAW_FRAMEBUFFER_BINDING) as u32)
            .map(glow::NativeFramebuffer);
        let prev_read_fbo = NonZeroU32::new(gl.get_parameter_i32(glow::READ_FRAMEBUFFER_BINDING) as u32)
            .map(glow::NativeFramebuffer);
        let mut prev_viewport = [0i32; 4];
        gl.get_parameter_i32_slice(glow::VIEWPORT, &mut prev_viewport);
        let prev_scissor = gl.is_enabled(glow::SCISSOR_TEST);
        let prev_depth = gl.is_enabled(glow::DEPTH_TEST);
        let prev_stencil = gl.is_enabled(glow::STENCIL_TEST);
        let prev_cull = gl.is_enabled(glow::CULL_FACE);
        let prev_blend = gl.is_enabled(glow::BLEND);
        let prev_program = NonZeroU32::new(gl.get_parameter_i32(glow::CURRENT_PROGRAM) as u32)
            .map(glow::NativeProgram);
        let prev_vao = NonZeroU32::new(gl.get_parameter_i32(glow::VERTEX_ARRAY_BINDING) as u32)
            .map(glow::NativeVertexArray);
        let prev_vbo = NonZeroU32::new(gl.get_parameter_i32(glow::ARRAY_BUFFER_BINDING) as u32)
            .map(glow::NativeBuffer);
        let prev_ebo = NonZeroU32::new(gl.get_parameter_i32(glow::ELEMENT_ARRAY_BUFFER_BINDING) as u32)
            .map(glow::NativeBuffer);
        let prev_active_tex = gl.get_parameter_i32(glow::ACTIVE_TEXTURE) as u32;
        let prev_tex2d = NonZeroU32::new(gl.get_parameter_i32(glow::TEXTURE_BINDING_2D) as u32)
            .map(glow::NativeTexture);
        let prev_sampler = NonZeroU32::new(gl.get_parameter_i32(glow::SAMPLER_BINDING) as u32)
            .map(glow::NativeSampler);
        let prev_unpack_align = gl.get_parameter_i32(glow::UNPACK_ALIGNMENT);
        let prev_pack_align = gl.get_parameter_i32(glow::PACK_ALIGNMENT);
        Self {
            gl,
            prev_draw_fbo,
            prev_read_fbo,
            prev_viewport,
            prev_scissor,
            prev_depth,
            prev_stencil,
            prev_cull,
            prev_blend,
            prev_program,
            prev_vao,
            prev_vbo,
            prev_ebo,
            prev_active_tex,
            prev_tex2d,
            prev_sampler,
            prev_unpack_align,
            prev_pack_align,
        }
    }
}

impl Drop for GlStateGuard {
    fn drop(&mut self) {
        unsafe {
            let gl = &self.gl;
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, self.prev_draw_fbo);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, self.prev_read_fbo);
            gl.viewport(
                self.prev_viewport[0],
                self.prev_viewport[1],
                self.prev_viewport[2],
                self.prev_viewport[3],
            );
            gl.color_mask(true, true, true, true);
            gl.stencil_mask(0xFF);
            if self.prev_scissor { gl.enable(glow::SCISSOR_TEST); } else { gl.disable(glow::SCISSOR_TEST); }
            if self.prev_depth { gl.enable(glow::DEPTH_TEST); } else { gl.disable(glow::DEPTH_TEST); }
            if self.prev_stencil { gl.enable(glow::STENCIL_TEST); } else { gl.disable(glow::STENCIL_TEST); }
            if self.prev_cull { gl.enable(glow::CULL_FACE); } else { gl.disable(glow::CULL_FACE); }
            if self.prev_blend { gl.enable(glow::BLEND); } else { gl.disable(glow::BLEND); }
            gl.blend_equation(glow::FUNC_ADD);
            gl.blend_func_separate(
                glow::ONE,
                glow::ONE_MINUS_SRC_ALPHA,
                glow::ONE_MINUS_DST_ALPHA,
                glow::ONE,
            );
            gl.use_program(self.prev_program);
            gl.bind_vertex_array(self.prev_vao);
            gl.bind_buffer(glow::ARRAY_BUFFER, self.prev_vbo);
            gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, self.prev_ebo);
            gl.active_texture(self.prev_active_tex);
            gl.bind_texture(glow::TEXTURE_2D, self.prev_tex2d);
            gl.bind_sampler(0, self.prev_sampler);
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, self.prev_unpack_align);
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, self.prev_pack_align);
        }
    }
}

struct GlowBitmap {
    gl: Arc<glow::Context>,
    texture: glow::NativeTexture,
    width: u32,
    height: u32,
    fbo: RefCell<Option<(glow::NativeFramebuffer, glow::NativeRenderbuffer)>>,
}

impl fmt::Debug for GlowBitmap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GlowBitmap")
            .field("width", &self.width)
            .field("height", &self.height)
            .finish()
    }
}

impl BitmapHandleImpl for GlowBitmap {}

impl Drop for GlowBitmap {
    fn drop(&mut self) {
        unsafe {
            if let Some((fbo, rbo)) = self.fbo.borrow_mut().take() {
                self.gl.delete_framebuffer(fbo);
                self.gl.delete_renderbuffer(rbo);
            }
            self.gl.delete_texture(self.texture);
        }
    }
}

impl GlowBitmap {
    fn ensure_fbo(&self) -> Option<glow::NativeFramebuffer> {
        let mut slot = self.fbo.borrow_mut();
        if let Some((fbo, _)) = *slot {
            return Some(fbo);
        }
        unsafe {
            let fbo = self.gl.create_framebuffer().ok()?;
            let rbo = self.gl.create_renderbuffer().ok()?;
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            self.gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(self.texture),
                0,
            );
            self.gl.bind_renderbuffer(glow::RENDERBUFFER, Some(rbo));
            self.gl.renderbuffer_storage(
                glow::RENDERBUFFER,
                glow::DEPTH24_STENCIL8,
                self.width.max(1) as i32,
                self.height.max(1) as i32,
            );
            self.gl.framebuffer_renderbuffer(
                glow::FRAMEBUFFER,
                glow::DEPTH_STENCIL_ATTACHMENT,
                glow::RENDERBUFFER,
                Some(rbo),
            );
            *slot = Some((fbo, rbo));
            Some(fbo)
        }
    }
}

fn as_glow_bitmap(handle: &BitmapHandle) -> &GlowBitmap {
    <dyn Any>::downcast_ref(&*handle.0).expect("BitmapHandle must be GlowBitmap")
}

#[derive(Debug)]
struct GlowSyncHandle {
    handle: BitmapHandle,
}

impl SyncHandle for GlowSyncHandle {}

struct GlowGradient {
    gl: Arc<glow::Context>,
    texture: glow::NativeTexture,
    focal_point: f32,
    interpolation: i32,
    shape: i32,
    repeat: i32,
}

impl Drop for GlowGradient {
    fn drop(&mut self) {
        unsafe {
            self.gl.delete_texture(self.texture);
        }
    }
}

enum GlowDrawType {
    Color,
    Gradient {
        gradient_index: usize,
    },
    Bitmap {
        handle: BitmapHandle,
        is_smoothed: bool,
        is_repeating: bool,
    },
}

struct GlowDraw {
    gl: Arc<glow::Context>,
    draw_type: GlowDrawType,
    vao: glow::NativeVertexArray,
    vbo: glow::NativeBuffer,
    ebo: glow::NativeBuffer,
    num_indices: i32,
    num_mask_indices: i32,
}

impl Drop for GlowDraw {
    fn drop(&mut self) {
        unsafe {
            self.gl.delete_vertex_array(self.vao);
            self.gl.delete_buffer(self.vbo);
            self.gl.delete_buffer(self.ebo);
        }
    }
}

struct GlowShape {
    draws: Vec<GlowDraw>,
    gradients: Vec<GlowGradient>,
}

impl fmt::Debug for GlowShape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GlowShape")
            .field("draws", &self.draws.len())
            .finish()
    }
}

impl ShapeHandleImpl for GlowShape {}

fn as_glow_shape(handle: &ShapeHandle) -> &GlowShape {
    <dyn Any>::downcast_ref(&*handle.0).expect("ShapeHandle must be GlowShape")
}

struct RenderTargetFbo {
    gl: Arc<glow::Context>,
    fbo: glow::NativeFramebuffer,
    color_tex: glow::NativeTexture,
    depth_stencil: glow::NativeRenderbuffer,
    width: u32,
    height: u32,
}

impl RenderTargetFbo {
    fn new(gl: Arc<glow::Context>, width: u32, height: u32) -> Result<Self> {
        let width = width.max(1);
        let height = height.max(1);
        unsafe {
            let color_tex = gl.create_texture().map_err(|e| anyhow!("UI FBO texture: {e}"))?;
            gl.bind_texture(glow::TEXTURE_2D, Some(color_tex));
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                width as i32,
                height as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );

            let depth_stencil = gl
                .create_renderbuffer()
                .map_err(|e| anyhow!("UI depth/stencil RBO: {e}"))?;
            gl.bind_renderbuffer(glow::RENDERBUFFER, Some(depth_stencil));
            gl.renderbuffer_storage(
                glow::RENDERBUFFER,
                glow::DEPTH24_STENCIL8,
                width as i32,
                height as i32,
            );

            let fbo = gl.create_framebuffer().map_err(|e| anyhow!("UI FBO: {e}"))?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(color_tex),
                0,
            );
            gl.framebuffer_renderbuffer(
                glow::FRAMEBUFFER,
                glow::DEPTH_STENCIL_ATTACHMENT,
                glow::RENDERBUFFER,
                Some(depth_stencil),
            );
            let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
            if status != glow::FRAMEBUFFER_COMPLETE {
                gl.delete_framebuffer(fbo);
                gl.delete_renderbuffer(depth_stencil);
                gl.delete_texture(color_tex);
                anyhow::bail!("UI FBO incomplete: 0x{status:x}");
            }
            Ok(Self {
                gl,
                fbo,
                color_tex,
                depth_stencil,
                width,
                height,
            })
        }
    }
}

impl Drop for RenderTargetFbo {
    fn drop(&mut self) {
        unsafe {
            self.gl.delete_framebuffer(self.fbo);
            self.gl.delete_renderbuffer(self.depth_stencil);
            self.gl.delete_texture(self.color_tex);
        }
    }
}

struct ColorProgram {
    program: glow::NativeProgram,
    u_mvp: Option<glow::NativeUniformLocation>,
    u_mult: Option<glow::NativeUniformLocation>,
    u_add: Option<glow::NativeUniformLocation>,
}

struct BitmapProgram {
    program: glow::NativeProgram,
    u_mvp: Option<glow::NativeUniformLocation>,
    u_mult: Option<glow::NativeUniformLocation>,
    u_add: Option<glow::NativeUniformLocation>,
    u_tex: Option<glow::NativeUniformLocation>,
}

struct GradientProgram {
    program: glow::NativeProgram,
    u_mvp: Option<glow::NativeUniformLocation>,
    u_mult: Option<glow::NativeUniformLocation>,
    u_add: Option<glow::NativeUniformLocation>,
    u_focal: Option<glow::NativeUniformLocation>,
    u_interp: Option<glow::NativeUniformLocation>,
    u_shape: Option<glow::NativeUniformLocation>,
    u_repeat: Option<glow::NativeUniformLocation>,
    u_ramp: Option<glow::NativeUniformLocation>,
}

struct AlphaMaskProgram {
    program: glow::NativeProgram,
    u_maskee: Option<glow::NativeUniformLocation>,
    u_mask: Option<glow::NativeUniformLocation>,
}

struct Programs {
    gl: Arc<glow::Context>,
    color: ColorProgram,
    bitmap: BitmapProgram,
    gradient: GradientProgram,
    alpha_mask: AlphaMaskProgram,
    quad_color_vao: glow::NativeVertexArray,
    quad_color_vbo: glow::NativeBuffer,
    quad_uv_vao: glow::NativeVertexArray,
    quad_uv_vbo: glow::NativeBuffer,
    quad_ebo: glow::NativeBuffer,
    samplers: [glow::NativeSampler; 4], // [clamp_nearest, clamp_linear, repeat_nearest, repeat_linear]
}

impl Drop for Programs {
    fn drop(&mut self) {
        unsafe {
            self.gl.delete_program(self.color.program);
            self.gl.delete_program(self.bitmap.program);
            self.gl.delete_program(self.gradient.program);
            self.gl.delete_program(self.alpha_mask.program);
            self.gl.delete_vertex_array(self.quad_color_vao);
            self.gl.delete_buffer(self.quad_color_vbo);
            self.gl.delete_vertex_array(self.quad_uv_vao);
            self.gl.delete_buffer(self.quad_uv_vbo);
            self.gl.delete_buffer(self.quad_ebo);
            for s in self.samplers {
                self.gl.delete_sampler(s);
            }
        }
    }
}

fn compile_program(gl: &glow::Context, vs_src: &str, fs_src: &str) -> Result<glow::NativeProgram> {
    unsafe {
        let vs = gl.create_shader(glow::VERTEX_SHADER).map_err(|e| anyhow!(e))?;
        gl.shader_source(vs, vs_src);
        gl.compile_shader(vs);
        if !gl.get_shader_compile_status(vs) {
            let log = gl.get_shader_info_log(vs);
            gl.delete_shader(vs);
            anyhow::bail!("UI VS compile failed: {log}");
        }
        let fs = gl.create_shader(glow::FRAGMENT_SHADER).map_err(|e| anyhow!(e))?;
        gl.shader_source(fs, fs_src);
        gl.compile_shader(fs);
        if !gl.get_shader_compile_status(fs) {
            let log = gl.get_shader_info_log(fs);
            gl.delete_shader(vs);
            gl.delete_shader(fs);
            anyhow::bail!("UI FS compile failed: {log}");
        }
        let prog = gl.create_program().map_err(|e| anyhow!(e))?;
        gl.attach_shader(prog, vs);
        gl.attach_shader(prog, fs);
        gl.link_program(prog);
        gl.delete_shader(vs);
        gl.delete_shader(fs);
        if !gl.get_program_link_status(prog) {
            let log = gl.get_program_info_log(prog);
            gl.delete_program(prog);
            anyhow::bail!("UI program link failed: {log}");
        }
        Ok(prog)
    }
}

impl Programs {
    fn new(gl: Arc<glow::Context>) -> Result<Self> {
        let color_vs = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 a_pos;
layout(location = 1) in vec4 a_color;
uniform mat4 u_mvp;
uniform vec4 u_mult;
uniform vec4 u_add;
out vec4 v_color;
void main() {
    gl_Position = u_mvp * vec4(a_pos, 0.0, 1.0);
    vec4 c = clamp(a_color * u_mult + u_add, 0.0, 1.0);
    v_color = vec4(c.rgb * c.a, c.a);
}
"#;
        let color_fs = r#"#version 300 es
precision highp float;
in vec4 v_color;
out vec4 o_color;
void main() {
    o_color = v_color;
}
"#;

        let bitmap_vs = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 a_pos;
layout(location = 1) in vec3 a_uv;
uniform mat4 u_mvp;
out vec2 v_uv;
void main() {
    gl_Position = u_mvp * vec4(a_pos, 0.0, 1.0);
    v_uv = a_uv.xy / a_uv.z;
}
"#;
        let bitmap_fs = r#"#version 300 es
precision highp float;
precision highp sampler2D;
in vec2 v_uv;
uniform sampler2D u_tex;
uniform vec4 u_mult;
uniform vec4 u_add;
out vec4 o_color;
void main() {
    vec4 color = texture(u_tex, v_uv);
    if (color.a > 0.0) {
        color = vec4(color.rgb / color.a, color.a);
        color = clamp(color * u_mult + u_add, 0.0, 1.0);
        color = vec4(color.rgb * color.a, color.a);
    }
    o_color = color;
}
"#;

        let gradient_fs = r#"#version 300 es
precision highp float;
precision highp sampler2D;
in vec2 v_uv;
uniform sampler2D u_ramp;
uniform vec4 u_mult;
uniform vec4 u_add;
uniform float u_focal;
uniform int u_interp;
uniform int u_shape;
uniform int u_repeat;
out vec4 o_color;

vec4 linear_to_srgb(vec4 lin) {
    vec3 a = 12.92 * lin.rgb;
    vec3 b = 1.055 * pow(max(lin.rgb, vec3(0.0)), vec3(1.0 / 2.4)) - 0.055;
    vec3 c = mix(a, b, step(vec3(0.0031308), lin.rgb));
    return vec4(c, lin.a);
}

float find_t(vec2 uv) {
    if (u_shape == 1) {
        return uv.x;
    } else if (u_shape == 2) {
        return length(uv * 2.0 - 1.0);
    } else {
        vec2 p = uv * 2.0 - 1.0;
        vec2 d = vec2(u_focal, 0.0) - p;
        float l = length(d);
        if (l <= 1e-6) return 0.0;
        d = d / l;
        float denom = sqrt(max(0.0, 1.0 - u_focal * u_focal * d.y * d.y)) + u_focal * d.x;
        return l / max(denom, 1e-6);
    }
}

void main() {
    float t = find_t(v_uv);
    if (u_repeat == 1) {
        t = clamp(t, 0.0, 1.0);
    } else if (u_repeat == 2) {
        if (t < 0.0) t = -t;
        if ((int(floor(t)) & 1) == 0) {
            t = fract(t);
        } else {
            t = 1.0 - fract(t);
        }
    } else if (u_repeat == 3) {
        t = fract(t);
    }
    vec4 color = texture(u_ramp, vec2(t, 0.5));
    if (u_interp != 0) {
        color = linear_to_srgb(color);
    }
    vec4 out_c = clamp(color * u_mult + u_add, 0.0, 1.0);
    float a = clamp(out_c.a, 0.0, 1.0);
    o_color = vec4(out_c.rgb * a, a);
}
"#;

        let alpha_mask_vs = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 a_pos;
layout(location = 1) in vec3 a_uv;
out vec2 v_uv;
void main() {
    gl_Position = vec4(a_pos * 2.0 - 1.0, 0.0, 1.0);
    v_uv = a_uv.xy;
}
"#;
        let alpha_mask_fs = r#"#version 300 es
precision highp float;
precision highp sampler2D;
in vec2 v_uv;
uniform sampler2D u_maskee;
uniform sampler2D u_mask;
out vec4 o_color;
void main() {
    vec4 c = texture(u_maskee, v_uv);
    float ma = texture(u_mask, v_uv).a;
    o_color = c * ma;
}
"#;

        unsafe {
            let color_p = compile_program(&gl, color_vs, color_fs)?;
            let bitmap_p = compile_program(&gl, bitmap_vs, bitmap_fs)?;
            let gradient_p = compile_program(&gl, bitmap_vs, gradient_fs)?;
            let alpha_mask_p = compile_program(&gl, alpha_mask_vs, alpha_mask_fs)?;

            let color = ColorProgram {
                u_mvp: gl.get_uniform_location(color_p, "u_mvp"),
                u_mult: gl.get_uniform_location(color_p, "u_mult"),
                u_add: gl.get_uniform_location(color_p, "u_add"),
                program: color_p,
            };
            let bitmap = BitmapProgram {
                u_mvp: gl.get_uniform_location(bitmap_p, "u_mvp"),
                u_mult: gl.get_uniform_location(bitmap_p, "u_mult"),
                u_add: gl.get_uniform_location(bitmap_p, "u_add"),
                u_tex: gl.get_uniform_location(bitmap_p, "u_tex"),
                program: bitmap_p,
            };
            let gradient = GradientProgram {
                u_mvp: gl.get_uniform_location(gradient_p, "u_mvp"),
                u_mult: gl.get_uniform_location(gradient_p, "u_mult"),
                u_add: gl.get_uniform_location(gradient_p, "u_add"),
                u_focal: gl.get_uniform_location(gradient_p, "u_focal"),
                u_interp: gl.get_uniform_location(gradient_p, "u_interp"),
                u_shape: gl.get_uniform_location(gradient_p, "u_shape"),
                u_repeat: gl.get_uniform_location(gradient_p, "u_repeat"),
                u_ramp: gl.get_uniform_location(gradient_p, "u_ramp"),
                program: gradient_p,
            };
            let alpha_mask = AlphaMaskProgram {
                u_maskee: gl.get_uniform_location(alpha_mask_p, "u_maskee"),
                u_mask: gl.get_uniform_location(alpha_mask_p, "u_mask"),
                program: alpha_mask_p,
            };

            let quad_indices: [u32; 6] = [0, 1, 2, 0, 2, 3];
            let quad_ebo = gl.create_buffer().map_err(|e| anyhow!(e))?;
            gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(quad_ebo));
            gl.buffer_data_u8_slice(
                glow::ELEMENT_ARRAY_BUFFER,
                bytemuck::cast_slice(&quad_indices),
                glow::STATIC_DRAW,
            );

            let quad_color_verts = [
                ColorVert { pos: [0.0, 0.0], color: [1.0, 1.0, 1.0, 1.0] },
                ColorVert { pos: [1.0, 0.0], color: [1.0, 1.0, 1.0, 1.0] },
                ColorVert { pos: [1.0, 1.0], color: [1.0, 1.0, 1.0, 1.0] },
                ColorVert { pos: [0.0, 1.0], color: [1.0, 1.0, 1.0, 1.0] },
            ];
            let quad_color_vao = gl.create_vertex_array().map_err(|e| anyhow!(e))?;
            let quad_color_vbo = gl.create_buffer().map_err(|e| anyhow!(e))?;
            gl.bind_vertex_array(Some(quad_color_vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(quad_color_vbo));
            gl.buffer_data_u8_slice(
                glow::ARRAY_BUFFER,
                bytemuck::cast_slice(&quad_color_verts),
                glow::STATIC_DRAW,
            );
            gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(quad_ebo));
            setup_color_vao(&gl);

            let quad_uv_verts = [
                UvVert { pos: [0.0, 0.0], uv: [0.0, 0.0, 1.0] },
                UvVert { pos: [1.0, 0.0], uv: [1.0, 0.0, 1.0] },
                UvVert { pos: [1.0, 1.0], uv: [1.0, 1.0, 1.0] },
                UvVert { pos: [0.0, 1.0], uv: [0.0, 1.0, 1.0] },
            ];
            let quad_uv_vao = gl.create_vertex_array().map_err(|e| anyhow!(e))?;
            let quad_uv_vbo = gl.create_buffer().map_err(|e| anyhow!(e))?;
            gl.bind_vertex_array(Some(quad_uv_vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(quad_uv_vbo));
            gl.buffer_data_u8_slice(
                glow::ARRAY_BUFFER,
                bytemuck::cast_slice(&quad_uv_verts),
                glow::DYNAMIC_DRAW,
            );
            gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(quad_ebo));
            setup_uv_vao(&gl);
            gl.bind_vertex_array(None);

            let make_sampler = |repeat: bool, smooth: bool| -> Result<glow::NativeSampler> {
                let s = gl.create_sampler().map_err(|e| anyhow!(e))?;
                let filter = if smooth { glow::LINEAR } else { glow::NEAREST } as i32;
                let wrap = if repeat { glow::REPEAT } else { glow::CLAMP_TO_EDGE } as i32;
                gl.sampler_parameter_i32(s, glow::TEXTURE_MIN_FILTER, filter);
                gl.sampler_parameter_i32(s, glow::TEXTURE_MAG_FILTER, filter);
                gl.sampler_parameter_i32(s, glow::TEXTURE_WRAP_S, wrap);
                gl.sampler_parameter_i32(s, glow::TEXTURE_WRAP_T, wrap);
                Ok(s)
            };
            let samplers = [
                make_sampler(false, false)?,
                make_sampler(false, true)?,
                make_sampler(true, false)?,
                make_sampler(true, true)?,
            ];

            Ok(Self {
                gl,
                color,
                bitmap,
                gradient,
                alpha_mask,
                quad_color_vao,
                quad_color_vbo,
                quad_uv_vao,
                quad_uv_vbo,
                quad_ebo,
                samplers,
            })
        }
    }

    fn sampler(&self, is_repeating: bool, is_smoothed: bool) -> glow::NativeSampler {
        let idx = (usize::from(is_repeating) << 1) | usize::from(is_smoothed);
        self.samplers[idx]
    }
}

unsafe fn setup_color_vao(gl: &glow::Context) {
    let stride = std::mem::size_of::<ColorVert>() as i32;
    gl.enable_vertex_attrib_array(0);
    gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, stride, 0);
    gl.enable_vertex_attrib_array(1);
    gl.vertex_attrib_pointer_f32(1, 4, glow::FLOAT, false, stride, 8);
}

unsafe fn setup_uv_vao(gl: &glow::Context) {
    let stride = std::mem::size_of::<UvVert>() as i32;
    gl.enable_vertex_attrib_array(0);
    gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, stride, 0);
    gl.enable_vertex_attrib_array(1);
    gl.vertex_attrib_pointer_f32(1, 3, glow::FLOAT, false, stride, 8);
}

fn premultiply_rgba(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba.len());
    for px in rgba.chunks_exact(4) {
        let a = px[3] as u16;
        out.push(((px[0] as u16 * a + 127) / 255) as u8);
        out.push(((px[1] as u16 * a + 127) / 255) as u8);
        out.push(((px[2] as u16 * a + 127) / 255) as u8);
        out.push(px[3]);
    }
    out
}

fn srgb_to_linear_channel(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn bake_gradient_ramp(gradient: &TessGradient) -> [u8; GRADIENT_RAMP_WIDTH * 4] {
    let mut out = [0u8; GRADIENT_RAMP_WIDTH * 4];
    let linear = gradient.interpolation == GradientInterpolation::LinearRgb;
    let mut records: Vec<(f32, [f32; 4])> = gradient
        .records
        .iter()
        .map(|r| {
            let mut rgba = [
                f32::from(r.color.r) / 255.0,
                f32::from(r.color.g) / 255.0,
                f32::from(r.color.b) / 255.0,
                f32::from(r.color.a) / 255.0,
            ];
            if linear {
                rgba[0] = srgb_to_linear_channel(rgba[0]);
                rgba[1] = srgb_to_linear_channel(rgba[1]);
                rgba[2] = srgb_to_linear_channel(rgba[2]);
            }
            (f32::from(r.ratio) / 255.0, rgba)
        })
        .collect();
    if records.is_empty() {
        records.push((0.0, [0.0, 0.0, 0.0, 0.0]));
    }
    for i in 0..GRADIENT_RAMP_WIDTH {
        let t = i as f32 / (GRADIENT_RAMP_WIDTH - 1) as f32;
        let rgba = if t <= records[0].0 {
            records[0].1
        } else if t >= records[records.len() - 1].0 {
            records[records.len() - 1].1
        } else {
            let mut sampled = records[0].1;
            for w in records.windows(2) {
                let (r0, c0) = w[0];
                let (r1, c1) = w[1];
                if t >= r0 && t <= r1 {
                    let frac = if (r1 - r0).abs() > 1e-6 {
                        (t - r0) / (r1 - r0)
                    } else {
                        0.0
                    };
                    sampled = [
                        c0[0] + (c1[0] - c0[0]) * frac,
                        c0[1] + (c1[1] - c0[1]) * frac,
                        c0[2] + (c1[2] - c0[2]) * frac,
                        c0[3] + (c1[3] - c0[3]) * frac,
                    ];
                    break;
                }
            }
            sampled
        };
        out[i * 4] = (rgba[0].clamp(0.0, 1.0) * 255.0).round() as u8;
        out[i * 4 + 1] = (rgba[1].clamp(0.0, 1.0) * 255.0).round() as u8;
        out[i * 4 + 2] = (rgba[2].clamp(0.0, 1.0) * 255.0).round() as u8;
        out[i * 4 + 3] = (rgba[3].clamp(0.0, 1.0) * 255.0).round() as u8;
    }
    out
}

fn build_global_matrix(width: u32, height: u32) -> Matrix3D {
    let vw = (width.max(1) as f32) * 0.5;
    let vh = (height.max(1) as f32) * 0.5;
    // Pure 2D orthographic projection in GL FBO space:
    // x in [0..width] -> [-1..+1], y in [0..height] -> [-1..+1], z -> 0.0.
    // Keeping z_ndc = 0.0 (center of WebGL2's [-1, +1] clip range) prevents far-plane
    // clipping that occurs with wgpu's PerspectiveProjection (which maps z=0 to z_ndc=+1).
    // Row 0 of the FBO maps to y=0 (top of stage), matching both GL texture V=0
    // and top-down egui::ColorImage readback with zero vertical flip.
    Matrix3D {
        raw_data: [
            1.0 / vw, 0.0, 0.0, 0.0,
            0.0, 1.0 / vh, 0.0, 0.0,
            0.0, 0.0, 0.0, 0.0,
            -1.0, -1.0, 0.0, 1.0,
        ],
    }
}

fn build_mvp(global: &Matrix3D, matrix: &Matrix, tz: f64) -> [f32; 16] {
    let world = Matrix3D {
        raw_data: [
            matrix.a,
            matrix.b,
            0.0,
            0.0,
            matrix.c,
            matrix.d,
            0.0,
            0.0,
            0.0,
            0.0,
            1.0,
            0.0,
            matrix.tx.to_pixels() as f32,
            matrix.ty.to_pixels() as f32,
            tz as f32,
            1.0,
        ],
    };
    global.multiply(&world).raw_data
}

pub struct GlowRenderBackend {
    gl: Arc<glow::Context>,
    programs: Programs,
    target: RenderTargetFbo,
    scratch: Vec<RenderTargetFbo>,
    tessellator: ShapeTessellator,
    viewport: ViewportDimensions,
    has_frame: bool,
}

impl GlowRenderBackend {
    pub fn new(gl: Arc<glow::Context>, size: (u32, u32)) -> Result<Self> {
        let _guard = unsafe { GlStateGuard::save(gl.clone()) };
        let programs = Programs::new(gl.clone())?;
        let width = size.0.max(1);
        let height = size.1.max(1);
        let target = RenderTargetFbo::new(gl.clone(), width, height)?;
        Ok(Self {
            gl,
            programs,
            target,
            scratch: Vec::new(),
            tessellator: ShapeTessellator::new(),
            viewport: ViewportDimensions {
                width,
                height,
                scale_factor: 1.0,
            },
            has_frame: false,
        })
    }

    pub fn capture_color_image(&self) -> Result<egui::ColorImage> {
        if !self.has_frame {
            anyhow::bail!("HUD frame unavailable");
        }
        let width = self.target.width as usize;
        let height = self.target.height as usize;
        let mut pixels = vec![egui::Color32::TRANSPARENT; width * height];
        unsafe {
            let _guard = GlStateGuard::save(self.gl.clone());
            self.gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(self.target.fbo));
            self.gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
            let bytes: &mut [u8] = bytemuck::cast_slice_mut(&mut pixels);
            self.gl.read_pixels(
                0,
                0,
                self.target.width as i32,
                self.target.height as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(bytes)),
            );
        }
        Ok(egui::ColorImage::new([width, height], pixels))
    }

    pub fn capture_frame(&self) -> Option<image::RgbaImage> {
        let color = self.capture_color_image().ok()?;
        let [w, h] = color.size;
        let mut raw = vec![0u8; w * h * 4];
        for (i, px) in color.pixels.iter().enumerate() {
            let [r, g, b, a] = px.to_array();
            if a == 0 {
                raw[i * 4..i * 4 + 4].copy_from_slice(&[0, 0, 0, 0]);
            } else if a == 255 {
                raw[i * 4..i * 4 + 4].copy_from_slice(&[r, g, b, 255]);
            } else {
                let inv = 255.0 / f32::from(a);
                raw[i * 4] = (f32::from(r) * inv).round().clamp(0.0, 255.0) as u8;
                raw[i * 4 + 1] = (f32::from(g) * inv).round().clamp(0.0, 255.0) as u8;
                raw[i * 4 + 2] = (f32::from(b) * inv).round().clamp(0.0, 255.0) as u8;
                raw[i * 4 + 3] = a;
            }
        }
        image::RgbaImage::from_raw(w as u32, h as u32, raw)
    }

    fn take_scratch(&mut self, width: u32, height: u32) -> Option<RenderTargetFbo> {
        if let Some(pos) = self
            .scratch
            .iter()
            .position(|f| f.width == width && f.height == height)
        {
            return Some(self.scratch.swap_remove(pos));
        }
        RenderTargetFbo::new(self.gl.clone(), width, height).ok()
    }

    fn return_scratch(&mut self, fbo: RenderTargetFbo) {
        if self.scratch.len() < 4 {
            self.scratch.push(fbo);
        }
    }

    fn render_commands_to_fbo(
        &mut self,
        fbo: glow::NativeFramebuffer,
        width: u32,
        height: u32,
        clear: Option<Color>,
        commands: CommandList,
    ) {
        let global = build_global_matrix(width, height);
        unsafe {
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            self.gl.viewport(0, 0, width as i32, height as i32);
            self.gl.disable(glow::SCISSOR_TEST);
            self.gl.disable(glow::DEPTH_TEST);
            self.gl.disable(glow::CULL_FACE);
            self.gl.disable(glow::STENCIL_TEST);
            self.gl.enable(glow::BLEND);
            self.gl.color_mask(true, true, true, true);
            self.gl.stencil_mask(0xFF);
            apply_blend_mode(&self.gl, BlendMode::Normal);
            if let Some(c) = clear {
                let a = f32::from(c.a) / 255.0;
                self.gl.clear_color(
                    (f32::from(c.r) / 255.0) * a,
                    (f32::from(c.g) / 255.0) * a,
                    (f32::from(c.b) / 255.0) * a,
                    a,
                );
                self.gl.clear_stencil(0);
                self.gl.clear(glow::COLOR_BUFFER_BIT | glow::STENCIL_BUFFER_BIT);
            } else {
                self.gl.clear_stencil(0);
                self.gl.clear(glow::STENCIL_BUFFER_BIT);
            }
        }
        let mut runner = GlowCommandRunner {
            backend: self,
            fbo,
            width,
            height,
            global,
            mask_state: MaskState::NoMask,
            num_masks: 0,
        };
        commands.execute(&mut runner);
    }

    fn upload_shape_draw(
        &mut self,
        draw: ruffle_render::tessellator::Draw,
        bitmap_source: &dyn BitmapSource,
    ) -> Option<GlowDraw> {
        if draw.vertices.is_empty() || draw.indices.is_empty() {
            return None;
        }
        let num_indices = draw.indices.len() as i32;
        let num_mask_indices = draw.mask_index_count as i32;
        let (draw_type, is_color, color_verts, uv_verts) = match draw.draw_type {
            TessDrawType::Color => {
                let verts: Vec<ColorVert> = draw
                    .vertices
                    .into_iter()
                    .map(|v| ColorVert {
                        pos: [v.x, v.y],
                        color: [
                            f32::from(v.color.r) / 255.0,
                            f32::from(v.color.g) / 255.0,
                            f32::from(v.color.b) / 255.0,
                            f32::from(v.color.a) / 255.0,
                        ],
                    })
                    .collect();
                (GlowDrawType::Color, true, verts, Vec::new())
            }
            TessDrawType::Gradient { matrix, gradient } => {
                let verts: Vec<UvVert> = draw
                    .vertices
                    .into_iter()
                    .map(|v| UvVert {
                        pos: [v.x, v.y],
                        uv: [
                            matrix[0][0] * v.x + matrix[1][0] * v.y + matrix[2][0],
                            matrix[0][1] * v.x + matrix[1][1] * v.y + matrix[2][1],
                            1.0,
                        ],
                    })
                    .collect();
                (
                    GlowDrawType::Gradient {
                        gradient_index: gradient,
                    },
                    false,
                    Vec::new(),
                    verts,
                )
            }
            TessDrawType::Bitmap(bmp) => {
                let handle = bitmap_source.bitmap_handle(bmp.bitmap_id, self)?;
                let m = bmp.matrix;
                let verts: Vec<UvVert> = draw
                    .vertices
                    .into_iter()
                    .map(|v| UvVert {
                        pos: [v.x, v.y],
                        uv: [
                            m[0][0] * v.x + m[1][0] * v.y + m[2][0],
                            m[0][1] * v.x + m[1][1] * v.y + m[2][1],
                            1.0,
                        ],
                    })
                    .collect();
                (
                    GlowDrawType::Bitmap {
                        handle,
                        is_smoothed: bmp.is_smoothed,
                        is_repeating: bmp.is_repeating,
                    },
                    false,
                    Vec::new(),
                    verts,
                )
            }
        };

        unsafe {
            let gl = &self.gl;
            let vao = gl.create_vertex_array().ok()?;
            let vbo = gl.create_buffer().ok()?;
            let ebo = gl.create_buffer().ok()?;
            gl.bind_vertex_array(Some(vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            if is_color {
                gl.buffer_data_u8_slice(
                    glow::ARRAY_BUFFER,
                    bytemuck::cast_slice(&color_verts),
                    glow::STATIC_DRAW,
                );
                gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(ebo));
                gl.buffer_data_u8_slice(
                    glow::ELEMENT_ARRAY_BUFFER,
                    bytemuck::cast_slice(&draw.indices),
                    glow::STATIC_DRAW,
                );
                setup_color_vao(gl);
            } else {
                gl.buffer_data_u8_slice(
                    glow::ARRAY_BUFFER,
                    bytemuck::cast_slice(&uv_verts),
                    glow::STATIC_DRAW,
                );
                gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(ebo));
                gl.buffer_data_u8_slice(
                    glow::ELEMENT_ARRAY_BUFFER,
                    bytemuck::cast_slice(&draw.indices),
                    glow::STATIC_DRAW,
                );
                setup_uv_vao(gl);
            }
            gl.bind_vertex_array(None);
            Some(GlowDraw {
                gl: self.gl.clone(),
                draw_type,
                vao,
                vbo,
                ebo,
                num_indices,
                num_mask_indices,
            })
        }
    }

    fn upload_gradient(&self, gradient: &TessGradient) -> Option<GlowGradient> {
        let ramp = bake_gradient_ramp(gradient);
        unsafe {
            let gl = &self.gl;
            let texture = gl.create_texture().ok()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                GRADIENT_RAMP_WIDTH as i32,
                1,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&ramp)),
            );
            Some(GlowGradient {
                gl: self.gl.clone(),
                texture,
                focal_point: gradient.focal_point.to_f32().clamp(-0.98, 0.98),
                interpolation: i32::from(gradient.interpolation == GradientInterpolation::LinearRgb),
                shape: match gradient.gradient_type {
                    GradientType::Linear => 1,
                    GradientType::Radial => 2,
                    GradientType::Focal => 3,
                },
                repeat: match gradient.repeat_mode {
                    GradientSpread::Pad => 1,
                    GradientSpread::Reflect => 2,
                    GradientSpread::Repeat => 3,
                },
            })
        }
    }
}

unsafe fn apply_blend_mode(gl: &glow::Context, mode: BlendMode) {
    match mode {
        BlendMode::Add => {
            gl.blend_equation(glow::FUNC_ADD);
            gl.blend_func_separate(glow::ONE, glow::ONE, glow::ONE, glow::ONE);
        }
        BlendMode::Subtract => {
            gl.blend_equation(glow::FUNC_REVERSE_SUBTRACT);
            gl.blend_func_separate(glow::ONE, glow::ONE, glow::ONE, glow::ONE);
        }
        BlendMode::Multiply => {
            gl.blend_equation(glow::FUNC_ADD);
            gl.blend_func_separate(
                glow::DST_COLOR,
                glow::ONE_MINUS_SRC_ALPHA,
                glow::DST_ALPHA,
                glow::ONE_MINUS_SRC_ALPHA,
            );
        }
        BlendMode::Screen => {
            gl.blend_equation(glow::FUNC_ADD);
            gl.blend_func_separate(
                glow::ONE_MINUS_DST_COLOR,
                glow::ONE,
                glow::ONE_MINUS_DST_ALPHA,
                glow::ONE,
            );
        }
        BlendMode::Lighten => {
            gl.blend_equation(glow::MAX);
            gl.blend_func_separate(glow::ONE, glow::ONE, glow::ONE, glow::ONE);
        }
        BlendMode::Darken => {
            gl.blend_equation(glow::MIN);
            gl.blend_func_separate(glow::ONE, glow::ONE, glow::ONE, glow::ONE);
        }
        BlendMode::Alpha => {
            gl.blend_equation(glow::FUNC_ADD);
            gl.blend_func_separate(glow::ZERO, glow::ONE, glow::ZERO, glow::SRC_ALPHA);
        }
        BlendMode::Erase => {
            gl.blend_equation(glow::FUNC_ADD);
            gl.blend_func_separate(
                glow::ZERO,
                glow::ONE_MINUS_SRC_ALPHA,
                glow::ZERO,
                glow::ONE_MINUS_SRC_ALPHA,
            );
        }
        _ => {
            gl.blend_equation(glow::FUNC_ADD);
            gl.blend_func_separate(
                glow::ONE,
                glow::ONE_MINUS_SRC_ALPHA,
                glow::ONE,
                glow::ONE_MINUS_SRC_ALPHA,
            );
        }
    }
}

struct GlowCommandRunner<'a> {
    backend: &'a mut GlowRenderBackend,
    fbo: glow::NativeFramebuffer,
    width: u32,
    height: u32,
    global: Matrix3D,
    mask_state: MaskState,
    num_masks: i32,
}

impl GlowCommandRunner<'_> {
    fn sync_mask_state(&self) {
        unsafe {
            let gl = &self.backend.gl;
            match self.mask_state {
                MaskState::NoMask => {
                    gl.disable(glow::STENCIL_TEST);
                    gl.color_mask(true, true, true, true);
                }
                MaskState::DrawMaskStencil => {
                    gl.enable(glow::STENCIL_TEST);
                    gl.color_mask(false, false, false, false);
                    gl.stencil_func(glow::EQUAL, (self.num_masks - 1).max(0), 0xFF);
                    gl.stencil_op(glow::KEEP, glow::KEEP, glow::INCR);
                    gl.stencil_mask(0xFF);
                }
                MaskState::DrawMaskedContent => {
                    gl.enable(glow::STENCIL_TEST);
                    gl.color_mask(true, true, true, true);
                    gl.stencil_func(glow::EQUAL, self.num_masks, 0xFF);
                    gl.stencil_op(glow::KEEP, glow::KEEP, glow::KEEP);
                    gl.stencil_mask(0x00);
                }
                MaskState::ClearMaskStencil => {
                    gl.enable(glow::STENCIL_TEST);
                    gl.color_mask(false, false, false, false);
                    gl.stencil_func(glow::EQUAL, self.num_masks, 0xFF);
                    gl.stencil_op(glow::KEEP, glow::KEEP, glow::DECR);
                    gl.stencil_mask(0xFF);
                }
            }
        }
    }

    fn restore_target(&self) {
        unsafe {
            let gl = &self.backend.gl;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.fbo));
            gl.viewport(0, 0, self.width as i32, self.height as i32);
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);
            gl.enable(glow::BLEND);
            apply_blend_mode(gl, BlendMode::Normal);
        }
        self.sync_mask_state();
    }

    fn draw_textured_quad(
        &self,
        texture: glow::NativeTexture,
        is_repeating: bool,
        is_smoothed: bool,
        mvp: &[f32; 16],
        mult: &[f32; 4],
        add: &[f32; 4],
        u0: f32,
        v0: f32,
        u1: f32,
        v1: f32,
    ) {
        let verts = [
            UvVert { pos: [0.0, 0.0], uv: [u0, v0, 1.0] },
            UvVert { pos: [1.0, 0.0], uv: [u1, v0, 1.0] },
            UvVert { pos: [1.0, 1.0], uv: [u1, v1, 1.0] },
            UvVert { pos: [0.0, 1.0], uv: [u0, v1, 1.0] },
        ];
        unsafe {
            let gl = &self.backend.gl;
            let p = &self.backend.programs;
            gl.use_program(Some(p.bitmap.program));
            gl.uniform_matrix_4_f32_slice(p.bitmap.u_mvp.as_ref(), false, mvp);
            gl.uniform_4_f32_slice(p.bitmap.u_mult.as_ref(), mult);
            gl.uniform_4_f32_slice(p.bitmap.u_add.as_ref(), add);
            gl.uniform_1_i32(p.bitmap.u_tex.as_ref(), 0);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            gl.bind_sampler(0, Some(p.sampler(is_repeating, is_smoothed)));
            gl.bind_vertex_array(Some(p.quad_uv_vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(p.quad_uv_vbo));
            gl.buffer_sub_data_u8_slice(glow::ARRAY_BUFFER, 0, bytemuck::cast_slice(&verts));
            gl.draw_elements(glow::TRIANGLES, 6, glow::UNSIGNED_INT, 0);
        }
    }
}

impl CommandHandler for GlowCommandRunner<'_> {
    fn render_bitmap(
        &mut self,
        bitmap: BitmapHandle,
        transform: Transform,
        smoothing: bool,
        pixel_snapping: PixelSnapping,
        region: PixelRegion,
    ) {
        let bmp = as_glow_bitmap(&bitmap);
        let mut matrix = transform.matrix;
        pixel_snapping.apply(&mut matrix);
        matrix *= Matrix::scale(region.width() as f32, region.height() as f32);
        let mvp = build_mvp(&self.global, &matrix, transform.tz);
        let mult = transform.color_transform.mult_rgba_normalized();
        let add = transform.color_transform.add_rgba_normalized();
        let w = bmp.width.max(1) as f32;
        let h = bmp.height.max(1) as f32;
        self.draw_textured_quad(
            bmp.texture,
            false,
            smoothing,
            &mvp,
            &mult,
            &add,
            region.x_min as f32 / w,
            region.y_min as f32 / h,
            region.x_max as f32 / w,
            region.y_max as f32 / h,
        );
    }

    fn render_stage3d(&mut self, bitmap: BitmapHandle, transform: Transform) {
        let bmp = as_glow_bitmap(&bitmap);
        let region = PixelRegion::for_whole_size(bmp.width, bmp.height);
        self.render_bitmap(bitmap, transform, false, PixelSnapping::Never, region);
    }

    fn render_shape(&mut self, shape: ShapeHandle, transform: Transform) {
        let mesh = as_glow_shape(&shape);
        let mvp = build_mvp(&self.global, &transform.matrix, transform.tz);
        let mult = transform.color_transform.mult_rgba_normalized();
        let add = transform.color_transform.add_rgba_normalized();
        let is_mask = matches!(
            self.mask_state,
            MaskState::DrawMaskStencil | MaskState::ClearMaskStencil
        );
        unsafe {
            let gl = &self.backend.gl;
            let p = &self.backend.programs;
            for draw in &mesh.draws {
                let count = if is_mask {
                    draw.num_mask_indices
                } else {
                    draw.num_indices
                };
                if count <= 0 {
                    continue;
                }
                match &draw.draw_type {
                    GlowDrawType::Color => {
                        gl.use_program(Some(p.color.program));
                        gl.uniform_matrix_4_f32_slice(p.color.u_mvp.as_ref(), false, &mvp);
                        gl.uniform_4_f32_slice(p.color.u_mult.as_ref(), &mult);
                        gl.uniform_4_f32_slice(p.color.u_add.as_ref(), &add);
                    }
                    GlowDrawType::Gradient { gradient_index } => {
                        let Some(grad) = mesh.gradients.get(*gradient_index) else {
                            continue;
                        };
                        gl.use_program(Some(p.gradient.program));
                        gl.uniform_matrix_4_f32_slice(p.gradient.u_mvp.as_ref(), false, &mvp);
                        gl.uniform_4_f32_slice(p.gradient.u_mult.as_ref(), &mult);
                        gl.uniform_4_f32_slice(p.gradient.u_add.as_ref(), &add);
                        gl.uniform_1_f32(p.gradient.u_focal.as_ref(), grad.focal_point);
                        gl.uniform_1_i32(p.gradient.u_interp.as_ref(), grad.interpolation);
                        gl.uniform_1_i32(p.gradient.u_shape.as_ref(), grad.shape);
                        gl.uniform_1_i32(p.gradient.u_repeat.as_ref(), grad.repeat);
                        gl.uniform_1_i32(p.gradient.u_ramp.as_ref(), 0);
                        gl.active_texture(glow::TEXTURE0);
                        gl.bind_texture(glow::TEXTURE_2D, Some(grad.texture));
                        gl.bind_sampler(0, Some(p.sampler(false, true)));
                    }
                    GlowDrawType::Bitmap {
                        handle,
                        is_smoothed,
                        is_repeating,
                    } => {
                        let bmp = as_glow_bitmap(handle);
                        gl.use_program(Some(p.bitmap.program));
                        gl.uniform_matrix_4_f32_slice(p.bitmap.u_mvp.as_ref(), false, &mvp);
                        gl.uniform_4_f32_slice(p.bitmap.u_mult.as_ref(), &mult);
                        gl.uniform_4_f32_slice(p.bitmap.u_add.as_ref(), &add);
                        gl.uniform_1_i32(p.bitmap.u_tex.as_ref(), 0);
                        gl.active_texture(glow::TEXTURE0);
                        gl.bind_texture(glow::TEXTURE_2D, Some(bmp.texture));
                        gl.bind_sampler(0, Some(p.sampler(*is_repeating, *is_smoothed)));
                    }
                }
                gl.bind_vertex_array(Some(draw.vao));
                gl.draw_elements(glow::TRIANGLES, count, glow::UNSIGNED_INT, 0);
            }
        }
    }

    fn render_alpha_mask(&mut self, maskee_commands: CommandList, mask_commands: CommandList) {
        let Some(maskee_fbo) = self.backend.take_scratch(self.width, self.height) else {
            maskee_commands.execute(self);
            return;
        };
        let Some(mask_fbo) = self.backend.take_scratch(self.width, self.height) else {
            self.backend.return_scratch(maskee_fbo);
            maskee_commands.execute(self);
            return;
        };
        self.backend.render_commands_to_fbo(
            maskee_fbo.fbo,
            self.width,
            self.height,
            Some(Color::TRANSPARENT),
            maskee_commands,
        );
        self.backend.render_commands_to_fbo(
            mask_fbo.fbo,
            self.width,
            self.height,
            Some(Color::TRANSPARENT),
            mask_commands,
        );
        self.restore_target();
        let verts = [
            UvVert { pos: [0.0, 0.0], uv: [0.0, 0.0, 1.0] },
            UvVert { pos: [1.0, 0.0], uv: [1.0, 0.0, 1.0] },
            UvVert { pos: [1.0, 1.0], uv: [1.0, 1.0, 1.0] },
            UvVert { pos: [0.0, 1.0], uv: [0.0, 1.0, 1.0] },
        ];
        unsafe {
            let gl = &self.backend.gl;
            let p = &self.backend.programs;
            gl.use_program(Some(p.alpha_mask.program));
            gl.uniform_1_i32(p.alpha_mask.u_maskee.as_ref(), 0);
            gl.uniform_1_i32(p.alpha_mask.u_mask.as_ref(), 1);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(maskee_fbo.color_tex));
            gl.bind_sampler(0, Some(p.sampler(false, false)));
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, Some(mask_fbo.color_tex));
            gl.bind_sampler(1, Some(p.sampler(false, false)));
            gl.bind_vertex_array(Some(p.quad_uv_vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(p.quad_uv_vbo));
            gl.buffer_sub_data_u8_slice(glow::ARRAY_BUFFER, 0, bytemuck::cast_slice(&verts));
            gl.draw_elements(glow::TRIANGLES, 6, glow::UNSIGNED_INT, 0);
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.bind_sampler(1, None);
            gl.active_texture(glow::TEXTURE0);
        }
        self.backend.return_scratch(maskee_fbo);
        self.backend.return_scratch(mask_fbo);
    }

    fn draw_rect(&mut self, color: Color, matrix: Matrix) {
        let mvp = build_mvp(&self.global, &matrix, 0.0);
        let ct = ColorTransform::multiply_from(color);
        let mult = ct.mult_rgba_normalized();
        let add = ct.add_rgba_normalized();
        unsafe {
            let gl = &self.backend.gl;
            let p = &self.backend.programs;
            gl.use_program(Some(p.color.program));
            gl.uniform_matrix_4_f32_slice(p.color.u_mvp.as_ref(), false, &mvp);
            gl.uniform_4_f32_slice(p.color.u_mult.as_ref(), &mult);
            gl.uniform_4_f32_slice(p.color.u_add.as_ref(), &add);
            gl.bind_vertex_array(Some(p.quad_color_vao));
            gl.draw_elements(glow::TRIANGLES, 6, glow::UNSIGNED_INT, 0);
        }
    }

    fn draw_line(&mut self, color: Color, matrix: Matrix) {
        let mut cl = CommandList::new();
        emulate_line(&mut cl, color, matrix);
        cl.execute(self);
    }

    fn draw_line_rect(&mut self, color: Color, matrix: Matrix) {
        let mut cl = CommandList::new();
        emulate_line_rect(&mut cl, color, matrix);
        cl.execute(self);
    }

    fn push_mask(&mut self) {
        self.num_masks += 1;
        self.mask_state = MaskState::DrawMaskStencil;
        self.sync_mask_state();
    }

    fn activate_mask(&mut self) {
        self.mask_state = MaskState::DrawMaskedContent;
        self.sync_mask_state();
    }

    fn deactivate_mask(&mut self) {
        self.mask_state = MaskState::ClearMaskStencil;
        self.sync_mask_state();
    }

    fn pop_mask(&mut self) {
        self.num_masks = (self.num_masks - 1).max(0);
        self.mask_state = if self.num_masks == 0 {
            MaskState::NoMask
        } else {
            MaskState::DrawMaskedContent
        };
        self.sync_mask_state();
    }

    fn blend(&mut self, commands: CommandList, blend_mode: RenderBlendMode) {
        let mode = match blend_mode {
            RenderBlendMode::Builtin(m) => m,
            RenderBlendMode::Shader(_) => BlendMode::Normal,
        };
        if matches!(mode, BlendMode::Normal) {
            commands.execute(self);
            return;
        }
        let Some(temp) = self.backend.take_scratch(self.width, self.height) else {
            commands.execute(self);
            return;
        };
        self.backend.render_commands_to_fbo(
            temp.fbo,
            self.width,
            self.height,
            Some(Color::TRANSPARENT),
            commands,
        );
        self.restore_target();
        unsafe {
            apply_blend_mode(&self.backend.gl, mode);
        }
        let mvp = build_mvp(
            &self.global,
            &Matrix::scale(self.width as f32, self.height as f32),
            0.0,
        );
        self.draw_textured_quad(
            temp.color_tex,
            false,
            false,
            &mvp,
            &[1.0, 1.0, 1.0, 1.0],
            &[0.0, 0.0, 0.0, 0.0],
            0.0,
            0.0,
            1.0,
            1.0,
        );
        unsafe {
            apply_blend_mode(&self.backend.gl, BlendMode::Normal);
        }
        self.backend.return_scratch(temp);
    }
}

impl RenderBackend for GlowRenderBackend {
    fn viewport_dimensions(&self) -> ViewportDimensions {
        self.viewport
    }

    fn set_viewport_dimensions(&mut self, dimensions: ViewportDimensions) {
        let width = dimensions.width.max(1);
        let height = dimensions.height.max(1);
        self.viewport = ViewportDimensions {
            width,
            height,
            scale_factor: dimensions.scale_factor,
        };
        if width != self.target.width || height != self.target.height {
            let _guard = unsafe { GlStateGuard::save(self.gl.clone()) };
            if let Ok(new_target) = RenderTargetFbo::new(self.gl.clone(), width, height) {
                self.target = new_target;
                self.scratch.clear();
                self.has_frame = false;
            }
        }
    }

    fn register_shape(
        &mut self,
        shape: DistilledShape,
        bitmap_source: &dyn BitmapSource,
    ) -> ShapeHandle {
        self.register_shape_with_scale(shape, bitmap_source, 1.0)
    }

    fn register_shape_with_scale(
        &mut self,
        shape: DistilledShape,
        bitmap_source: &dyn BitmapSource,
        scale: f32,
    ) -> ShapeHandle {
        let _guard = unsafe { GlStateGuard::save(self.gl.clone()) };
        let mesh = self
            .tessellator
            .tessellate_shape_with_scale(shape, bitmap_source, scale);
        let gradients: Vec<GlowGradient> = mesh
            .gradients
            .iter()
            .filter_map(|g| self.upload_gradient(g))
            .collect();
        let mut draws = Vec::with_capacity(mesh.draws.len());
        for d in mesh.draws {
            if let Some(gd) = self.upload_shape_draw(d, bitmap_source) {
                draws.push(gd);
            }
        }
        ShapeHandle(Arc::new(GlowShape { draws, gradients }))
    }

    fn render_offscreen(
        &mut self,
        handle: BitmapHandle,
        commands: CommandList,
        _quality: StageQuality,
        _bounds: PixelRegion,
    ) -> Option<Box<dyn SyncHandle>> {
        let _guard = unsafe { GlStateGuard::save(self.gl.clone()) };
        let (fbo, width, height) = {
            let bmp = as_glow_bitmap(&handle);
            (bmp.ensure_fbo()?, bmp.width, bmp.height)
        };
        self.render_commands_to_fbo(fbo, width, height, None, commands);
        Some(Box::new(GlowSyncHandle { handle }))
    }

    fn is_offscreen_supported(&self) -> bool {
        true
    }

    fn submit_frame(
        &mut self,
        clear: Color,
        commands: CommandList,
        cache_entries: Vec<BitmapCacheEntry>,
    ) {
        let _guard = unsafe { GlStateGuard::save(self.gl.clone()) };
        for entry in cache_entries {
            let (fbo, width, height) = {
                let bmp = as_glow_bitmap(&entry.handle);
                match bmp.ensure_fbo() {
                    Some(fbo) => (fbo, bmp.width, bmp.height),
                    None => continue,
                }
            };
            self.render_commands_to_fbo(fbo, width, height, Some(entry.clear), entry.commands);
        }
        let fbo = self.target.fbo;
        let width = self.target.width;
        let height = self.target.height;
        self.render_commands_to_fbo(fbo, width, height, Some(clear), commands);
        self.has_frame = true;
    }

    fn create_empty_texture(
        &mut self,
        width: NonZeroU32,
        height: NonZeroU32,
    ) -> std::result::Result<BitmapHandle, RenderError> {
        let _guard = unsafe { GlStateGuard::save(self.gl.clone()) };
        let w = width.get();
        let h = height.get();
        let zeros = vec![0u8; (w as usize) * (h as usize) * 4];
        unsafe {
            let texture = self
                .gl
                .create_texture()
                .map_err(|_| RenderError::Unimplemented(Cow::Borrowed("GlowTexture")))?;
            self.gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            self.gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            self.gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
            self.gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            self.gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            self.gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
            self.gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                w as i32,
                h as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&zeros)),
            );
            Ok(BitmapHandle(Arc::new(GlowBitmap {
                gl: self.gl.clone(),
                texture,
                width: w,
                height: h,
                fbo: RefCell::new(None),
            })))
        }
    }

    fn register_bitmap(
        &mut self,
        bitmap: Bitmap<'_>,
    ) -> std::result::Result<BitmapHandle, RenderError> {
        let _guard = unsafe { GlStateGuard::save(self.gl.clone()) };
        let rgba = bitmap.to_rgba();
        let w = rgba.width();
        let h = rgba.height();
        let premul = premultiply_rgba(rgba.data());
        unsafe {
            let texture = self
                .gl
                .create_texture()
                .map_err(|_| RenderError::Unimplemented(Cow::Borrowed("GlowTexture")))?;
            self.gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            self.gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            self.gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
            self.gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            self.gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            self.gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
            self.gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                w.max(1) as i32,
                h.max(1) as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(if w > 0 && h > 0 { Some(&premul) } else { None }),
            );
            Ok(BitmapHandle(Arc::new(GlowBitmap {
                gl: self.gl.clone(),
                texture,
                width: w.max(1),
                height: h.max(1),
                fbo: RefCell::new(None),
            })))
        }
    }

    fn update_texture(
        &mut self,
        handle: &BitmapHandle,
        bitmap: Bitmap<'_>,
        region: PixelRegion,
    ) -> std::result::Result<(), RenderError> {
        let _guard = unsafe { GlStateGuard::save(self.gl.clone()) };
        let bmp = as_glow_bitmap(handle);
        let rgba = bitmap.to_rgba();
        let src_w = rgba.width() as usize;
        let rx = region.x_min as usize;
        let ry = region.y_min as usize;
        let rw = region.width() as usize;
        let rh = region.height() as usize;
        if rw == 0 || rh == 0 {
            return Ok(());
        }
        let mut sub = Vec::with_capacity(rw * rh * 4);
        let data = rgba.data();
        for y in 0..rh {
            let row_start = ((ry + y) * src_w + rx) * 4;
            let row_end = row_start + rw * 4;
            if row_end <= data.len() {
                for px in data[row_start..row_end].chunks_exact(4) {
                    let a = px[3] as u16;
                    sub.push(((px[0] as u16 * a + 127) / 255) as u8);
                    sub.push(((px[1] as u16 * a + 127) / 255) as u8);
                    sub.push(((px[2] as u16 * a + 127) / 255) as u8);
                    sub.push(px[3]);
                }
            }
        }
        if sub.len() == rw * rh * 4 {
            unsafe {
                self.gl.bind_texture(glow::TEXTURE_2D, Some(bmp.texture));
                self.gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
                self.gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    region.x_min as i32,
                    region.y_min as i32,
                    rw as i32,
                    rh as i32,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(&sub)),
                );
            }
        }
        Ok(())
    }

    fn create_context3d(
        &mut self,
        _profile: Context3DProfile,
    ) -> std::result::Result<Box<dyn Context3D>, RenderError> {
        Err(RenderError::Unimplemented(Cow::Borrowed("Context3D")))
    }

    fn debug_info(&self) -> Cow<'static, str> {
        Cow::Borrowed("Blotworx WebGL2 GlowRenderBackend")
    }

    fn name(&self) -> &'static str {
        "glow"
    }

    fn set_quality(&mut self, _quality: StageQuality) {}

    fn compile_pixelbender_shader(
        &mut self,
        _shader: PixelBenderShader,
    ) -> std::result::Result<PixelBenderShaderHandle, RenderError> {
        Err(RenderError::Unimplemented(Cow::Borrowed("PixelBender")))
    }

    fn run_pixelbender_shader(
        &mut self,
        _handle: PixelBenderShaderHandle,
        _arguments: &[PixelBenderShaderArgument],
        _target: &PixelBenderTarget,
    ) -> std::result::Result<PixelBenderOutput, RenderError> {
        Err(RenderError::Unimplemented(Cow::Borrowed("PixelBender")))
    }

    fn resolve_sync_handle(
        &mut self,
        handle: Box<dyn SyncHandle>,
        with_rgba: RgbaBufRead,
    ) -> std::result::Result<(), RenderError> {
        let any: Box<dyn Any> = handle;
        let Some(sync) = any.downcast_ref::<GlowSyncHandle>() else {
            return Err(RenderError::Unimplemented(Cow::Borrowed("GlowTexture")));
        };
        let _guard = unsafe { GlStateGuard::save(self.gl.clone()) };
        let bmp = as_glow_bitmap(&sync.handle);
        let Some(fbo) = bmp.ensure_fbo() else {
            return Err(RenderError::Unimplemented(Cow::Borrowed("GlowTexture")));
        };
        let mut buf = vec![0u8; (bmp.width as usize) * (bmp.height as usize) * 4];
        unsafe {
            self.gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(fbo));
            self.gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
            self.gl.read_pixels(
                0,
                0,
                bmp.width as i32,
                bmp.height as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut buf)),
            );
        }
        with_rgba(&buf, bmp.width * 4);
        Ok(())
    }
}
