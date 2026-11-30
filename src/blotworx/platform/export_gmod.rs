//! Epic Mickey -> Garry's Mod (Source Engine) Map & Addon Exporter.
//! Exports a loaded Blotworx retail level (e.g. EM1 Mean Street `Levels/MeanStreet_V1.level`)
//! into a self-contained Garry's Mod addon containing:
//! - Power-of-2 VTF v7.2 textures + VMT materials (with alpha test/translucency & skybox UnlitGeneric)
//! - Spatially chunked static-prop visual models (.smd -> .mdl)
//! - Exact convex-prism VPhysics collision models (.phy) for solid walkable streets & buildings
//! - Interactive Paint/Thinner Toon props (prop_dynamic)
//! - Sealed Hammer VMF map with retail Mean Street lights, fog, twilight skybox, and spawns
//! - Automatic compilation via GMod's studiomdl.exe, vbsp.exe, vvis.exe, vrad.exe
//! - Working Epic Mickey Magic Brush SWEP (weapon_em_brush) to paint & thin toon props live!

use super::assets::World;
use anyhow::{anyhow, bail, Context, Result};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Hammer units per EM1 meter (GMod player = 72u ≈ 1.8m; EM1 Mickey ≈ 1.1m -> roomy streets & doors).
const SOURCE_SCALE: f32 = 44.0;
const MAX_TEX_DIM: u32 = 512;
const MIN_TEX_DIM: u32 = 16;
const MAX_TRIS_PER_VISUAL_CHUNK: usize = 12_000;
const MAX_MATS_PER_VISUAL_CHUNK: usize = 24;
const MAX_PRISMS_PER_COLL_CHUNK: usize = 56;
const MAX_COLL_CHUNKS: usize = 240;
const MAX_TOON_PROPS: usize = 64;
const CELL_SIZE_HU: f32 = 1100.0;

fn transform_point(m: &[f32; 16], p: [f32; 3]) -> [f32; 3] {
    [
        m[0] * p[0] + m[4] * p[1] + m[8] * p[2] + m[12],
        m[1] * p[0] + m[5] * p[1] + m[9] * p[2] + m[13],
        m[2] * p[0] + m[6] * p[1] + m[10] * p[2] + m[14],
    ]
}

fn transform_normal(m: &[f32; 16], n: [f32; 3]) -> [f32; 3] {
    let rx = m[0] * n[0] + m[4] * n[1] + m[8] * n[2];
    let ry = m[1] * n[0] + m[5] * n[1] + m[9] * n[2];
    let rz = m[2] * n[0] + m[6] * n[1] + m[10] * n[2];
    let len = (rx * rx + ry * ry + rz * rz).sqrt();
    if len > 1e-5 {
        [rx / len, ry / len, rz / len]
    } else {
        [0.0, 1.0, 0.0]
    }
}

/// Right-handed EM1 Y-up -> Source Z-up (det = +1, preserves triangle winding!).
fn em_to_source_pos(p: [f32; 3], origin: [f32; 3]) -> [f32; 3] {
    [
        (p[0] - origin[0]) * SOURCE_SCALE,
        -(p[2] - origin[2]) * SOURCE_SCALE,
        (p[1] - origin[1]) * SOURCE_SCALE,
    ]
}

fn em_to_source_dir(n: [f32; 3]) -> [f32; 3] {
    let v = [n[0], -n[2], n[1]];
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if len > 1e-5 {
        [v[0] / len, v[1] / len, v[2] / len]
    } else {
        [0.0, 0.0, 1.0]
    }
}

fn nearest_pow2_clamped(n: u32) -> u32 {
    let mut p = MIN_TEX_DIM;
    while p < n && p < MAX_TEX_DIM {
        p <<= 1;
    }
    p.clamp(MIN_TEX_DIM, MAX_TEX_DIM)
}

fn resize_rgba(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    if sw == dw && sh == dh && src.len() >= (sw as usize * sh as usize * 4) {
        return src[..(sw as usize * sh as usize * 4)].to_vec();
    }
    let mut dst = vec![255u8; (dw as usize) * (dh as usize) * 4];
    if sw == 0 || sh == 0 || src.len() < (sw as usize * sh as usize * 4) {
        return dst;
    }
    for y in 0..dh {
        let fy = (y as f32 + 0.5) * (sh as f32 / dh as f32) - 0.5;
        let y0 = (fy.floor() as i32).clamp(0, sh as i32 - 1) as usize;
        let y1 = (y0 + 1).min(sh as usize - 1);
        let wy = (fy - y0 as f32).clamp(0.0, 1.0);
        for x in 0..dw {
            let fx = (x as f32 + 0.5) * (sw as f32 / dw as f32) - 0.5;
            let x0 = (fx.floor() as i32).clamp(0, sw as i32 - 1) as usize;
            let x1 = (x0 + 1).min(sw as usize - 1);
            let wx = (fx - x0 as f32).clamp(0.0, 1.0);

            let i00 = (y0 * sw as usize + x0) * 4;
            let i10 = (y0 * sw as usize + x1) * 4;
            let i01 = (y1 * sw as usize + x0) * 4;
            let i11 = (y1 * sw as usize + x1) * 4;
            let out = (y as usize * dw as usize + x as usize) * 4;
            for c in 0..4 {
                let top = src[i00 + c] as f32 * (1.0 - wx) + src[i10 + c] as f32 * wx;
                let bot = src[i01 + c] as f32 * (1.0 - wx) + src[i11 + c] as f32 * wx;
                dst[out + c] = (top * (1.0 - wy) + bot * wy).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    dst
}

fn downsample_half(src: &[u8], w: u32, h: u32) -> (Vec<u8>, u32, u32) {
    let nw = (w / 2).max(1);
    let nh = (h / 2).max(1);
    let mut dst = vec![0u8; (nw as usize) * (nh as usize) * 4];
    for y in 0..nh {
        let sy0 = (y * 2).min(h - 1) as usize;
        let sy1 = (y * 2 + 1).min(h - 1) as usize;
        for x in 0..nw {
            let sx0 = (x * 2).min(w - 1) as usize;
            let sx1 = (x * 2 + 1).min(w - 1) as usize;
            let idx = [
                (sy0 * w as usize + sx0) * 4,
                (sy0 * w as usize + sx1) * 4,
                (sy1 * w as usize + sx0) * 4,
                (sy1 * w as usize + sx1) * 4,
            ];
            let out = (y as usize * nw as usize + x as usize) * 4;
            for c in 0..4 {
                let sum: u32 = idx.iter().map(|&i| src[i + c] as u32).sum();
                dst[out + c] = ((sum + 2) / 4) as u8;
            }
        }
    }
    (dst, nw, nh)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AlphaMode {
    Opaque,
    AlphaTest,
    Translucent,
}

fn classify_alpha(rgba: &[u8]) -> AlphaMode {
    let mut transparent = 0usize;
    let mut semi = 0usize;
    let total = rgba.len() / 4;
    if total == 0 {
        return AlphaMode::Opaque;
    }
    for px in rgba.chunks_exact(4) {
        let a = px[3];
        if a < 245 {
            transparent += 1;
            if a > 25 && a < 230 {
                semi += 1;
            }
        }
    }
    if transparent * 100 < total {
        AlphaMode::Opaque
    } else if semi * 3 > transparent {
        AlphaMode::Translucent
    } else {
        AlphaMode::AlphaTest
    }
}

/// Write a valid Valve Texture Format v7.2 uncompressed RGBA8888 file with full mipmaps.
fn write_vtf_v72(path: &Path, rgba: &[u8], width: u32, height: u32, has_alpha: bool) -> Result<()> {
    let w = nearest_pow2_clamped(width);
    let h = nearest_pow2_clamped(height);
    let base = resize_rgba(rgba, width, height, w, h);

    // Compute average RGB reflectivity
    let mut sum_r = 0.0f64;
    let mut sum_g = 0.0f64;
    let mut sum_b = 0.0f64;
    let pixels = (w as usize * h as usize).max(1);
    for px in base.chunks_exact(4) {
        sum_r += px[0] as f64 / 255.0;
        sum_g += px[1] as f64 / 255.0;
        sum_b += px[2] as f64 / 255.0;
    }
    let refl = [
        (sum_r / pixels as f64) as f32,
        (sum_g / pixels as f64) as f32,
        (sum_b / pixels as f64) as f32,
    ];

    // Generate full mipmap chain (largest first in vec, then written smallest -> largest)
    let mut mips: Vec<Vec<u8>> = Vec::new();
    let mut cur = base;
    let mut cw = w;
    let mut ch = h;
    loop {
        mips.push(cur.clone());
        if cw == 1 && ch == 1 {
            break;
        }
        let (next, nw, nh) = downsample_half(&cur, cw, ch);
        cur = next;
        cw = nw;
        ch = nh;
    }

    let mut header = Vec::with_capacity(80);
    header.extend_from_slice(b"VTF\0");
    header.extend_from_slice(&7u32.to_le_bytes()); // major version
    header.extend_from_slice(&2u32.to_le_bytes()); // minor version (7.2 = universal Source/GMod)
    header.extend_from_slice(&80u32.to_le_bytes()); // header size
    header.extend_from_slice(&(w as u16).to_le_bytes());
    header.extend_from_slice(&(h as u16).to_le_bytes());
    let flags: u32 = if has_alpha { 0x0000_2000 } else { 0x0000_0000 }; // EIGHTBITALPHA
    header.extend_from_slice(&flags.to_le_bytes());
    header.extend_from_slice(&1u16.to_le_bytes()); // frames
    header.extend_from_slice(&0u16.to_le_bytes()); // firstFrame
    header.extend_from_slice(&[0u8; 4]); // padding0
    header.extend_from_slice(&refl[0].to_le_bytes());
    header.extend_from_slice(&refl[1].to_le_bytes());
    header.extend_from_slice(&refl[2].to_le_bytes());
    header.extend_from_slice(&[0u8; 4]); // padding1
    header.extend_from_slice(&1.0f32.to_le_bytes()); // bumpmapScale
    header.extend_from_slice(&0u32.to_le_bytes()); // IMAGE_FORMAT_RGBA8888 = 0
    header.push(mips.len() as u8); // mipmapCount
    header.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes()); // IMAGE_FORMAT_NONE for low-res
    header.push(0u8); // lowResImageWidth
    header.push(0u8); // lowResImageHeight
    header.extend_from_slice(&1u16.to_le_bytes()); // depth
    header.resize(80, 0);

    let mut file = fs::File::create(path).with_context(|| format!("Create VTF {}", path.display()))?;
    file.write_all(&header)?;
    for mip in mips.iter().rev() {
        file.write_all(mip)?;
    }
    Ok(())
}

fn write_vmt(path: &Path, basetexture: &str, alpha: AlphaMode, unlit: bool) -> Result<()> {
    let shader = if unlit { "UnlitGeneric" } else { "VertexLitGeneric" };
    let mut s = format!(
        "\"{shader}\"\n{{\n\t\"$basetexture\" \"{basetexture}\"\n\t\"$surfaceprop\" \"concrete\"\n\t\"$nocull\" \"1\"\n"
    );
    match alpha {
        AlphaMode::Opaque => {}
        AlphaMode::AlphaTest => {
            s.push_str("\t\"$alphatest\" \"1\"\n\t\"$alphatestreference\" \"0.45\"\n");
        }
        AlphaMode::Translucent => {
            s.push_str("\t\"$translucent\" \"1\"\n");
        }
    }
    s.push_str("}\n");
    fs::write(path, s).with_context(|| format!("Write VMT {}", path.display()))
}

#[derive(Clone, Copy)]
struct SmdVert {
    pos: [f32; 3],
    nrm: [f32; 3],
    uv: [f32; 2],
}

#[derive(Clone)]
struct SmdTri {
    mat_idx: usize,
    v: [SmdVert; 3],
}

fn write_smd(path: &Path, tris: &[SmdTri], mat_names: &[String]) -> Result<()> {
    let mut f = std::io::BufWriter::new(fs::File::create(path)?);
    writeln!(f, "version 1")?;
    writeln!(f, "nodes")?;
    writeln!(f, "0 \"root\" -1")?;
    writeln!(f, "end")?;
    writeln!(f, "skeleton")?;
    writeln!(f, "time 0")?;
    writeln!(f, "0 0.000000 0.000000 0.000000 0.000000 0.000000 0.000000")?;
    writeln!(f, "end")?;
    writeln!(f, "triangles")?;
    for tri in tris {
        writeln!(f, "{}", mat_names[tri.mat_idx])?;
        for v in &tri.v {
            writeln!(
                f,
                "0 {:.4} {:.4} {:.4} {:.4} {:.4} {:.4} {:.5} {:.5}",
                v.pos[0], v.pos[1], v.pos[2], v.nrm[0], v.nrm[1], v.nrm[2], v.uv[0], v.uv[1]
            )?;
        }
    }
    writeln!(f, "end")?;
    f.flush()?;
    Ok(())
}

/// Write a collision SMD where each source triangle is extruded into a valid,
/// outward-wound 8-triangle convex triangular prism with its own unique material/group.
fn write_collision_prisms_smd(path: &Path, prisms: &[([f32; 3], [f32; 3], [f32; 3])], thickness: f32) -> Result<()> {
    let mut f = std::io::BufWriter::new(fs::File::create(path)?);
    writeln!(f, "version 1")?;
    writeln!(f, "nodes")?;
    writeln!(f, "0 \"root\" -1")?;
    writeln!(f, "end")?;
    writeln!(f, "skeleton")?;
    writeln!(f, "time 0")?;
    writeln!(f, "0 0.000000 0.000000 0.000000 0.000000 0.000000 0.000000")?;
    writeln!(f, "end")?;
    writeln!(f, "triangles")?;

    let mut emit_tri = |mat: &str, a: [f32; 3], b: [f32; 3], c: [f32; 3]| -> Result<()> {
        let e1 = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let e2 = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let nx = e1[1] * e2[2] - e1[2] * e2[1];
        let ny = e1[2] * e2[0] - e1[0] * e2[2];
        let nz = e1[0] * e2[1] - e1[1] * e2[0];
        let len = (nx * nx + ny * ny + nz * nz).sqrt();
        if len < 1e-4 {
            return Ok(());
        }
        let n = [nx / len, ny / len, nz / len];
        writeln!(f, "{mat}")?;
        for p in [a, b, c] {
            writeln!(
                f,
                "0 {:.4} {:.4} {:.4} {:.4} {:.4} {:.4} 0.0 0.0",
                p[0], p[1], p[2], n[0], n[1], n[2]
            )?;
        }
        Ok(())
    };

    for (idx, &(v0, v1, v2)) in prisms.iter().enumerate() {
        let e1 = [v1[0] - v0[0], v1[1] - v0[1], v1[2] - v0[2]];
        let e2 = [v2[0] - v0[0], v2[1] - v0[1], v2[2] - v0[2]];
        let nx = e1[1] * e2[2] - e1[2] * e2[1];
        let ny = e1[2] * e2[0] - e1[0] * e2[2];
        let nz = e1[0] * e2[1] - e1[1] * e2[0];
        let len = (nx * nx + ny * ny + nz * nz).sqrt();
        if len < 1e-3 {
            continue;
        }
        let n = [nx / len, ny / len, nz / len];
        let b0 = [v0[0] - n[0] * thickness, v0[1] - n[1] * thickness, v0[2] - n[2] * thickness];
        let b1 = [v1[0] - n[0] * thickness, v1[1] - n[1] * thickness, v1[2] - n[2] * thickness];
        let b2 = [v2[0] - n[0] * thickness, v2[1] - n[1] * thickness, v2[2] - n[2] * thickness];
        // StudioMDL separates concave convex-pieces cleanly when each piece has its own material/smooth group
        let mat = format!("phys_{idx}");
        // Top & bottom
        emit_tri(&mat, v0, v1, v2)?;
        emit_tri(&mat, b0, b2, b1)?;
        // 3 sides (verified outward winding)
        emit_tri(&mat, v0, b0, b1)?;
        emit_tri(&mat, v0, b1, v1)?;
        emit_tri(&mat, v1, b1, b2)?;
        emit_tri(&mat, v1, b2, v2)?;
        emit_tri(&mat, v2, b2, b0)?;
        emit_tri(&mat, v2, b0, v0)?;
    }

    writeln!(f, "end")?;
    f.flush()?;
    Ok(())
}

fn write_dummy_idle_smd(path: &Path) -> Result<()> {
    fs::write(
        path,
        "version 1\nnodes\n0 \"root\" -1\nend\nskeleton\ntime 0\n0 0 0 0 0 0 0\nend\n",
    )?;
    Ok(())
}

fn write_nodraw_dummy_smd(path: &Path, center: [f32; 3]) -> Result<()> {
    let s = format!(
        "version 1\nnodes\n0 \"root\" -1\nend\nskeleton\ntime 0\n0 0 0 0 0 0 0\nend\ntriangles\ntools/toolsnodraw\n0 {:.2} {:.2} {:.2} 0 0 1 0 0\n0 {:.2} {:.2} {:.2} 0 0 1 1 0\n0 {:.2} {:.2} {:.2} 0 0 1 0 1\nend\n",
        center[0], center[1], center[2],
        center[0] + 1.0, center[1], center[2],
        center[0], center[1] + 1.0, center[2],
    );
    fs::write(path, s)?;
    Ok(())
}

fn write_qc(
    path: &Path,
    model_rel: &str,
    cdmaterials: &str,
    ref_smd: &str,
    idle_smd: &str,
    coll_smd: Option<(&str, usize)>,
    static_prop: bool,
) -> Result<()> {
    let mut s = format!(
        "$modelname \"{model_rel}\"\n$cdmaterials \"{cdmaterials}\"\n$surfaceprop \"concrete\"\n"
    );
    if static_prop {
        s.push_str("$staticprop\n");
    }
    s.push_str(&format!(
        "$body \"body\" \"{ref_smd}\"\n$sequence \"idle\" \"{idle_smd}\" fps 1\n"
    ));
    if let Some((col, max_pieces)) = coll_smd {
        s.push_str(&format!(
            "$collisionmodel \"{col}\"\n{{\n\t$concave\n\t$maxconvexpieces {}\n\t$automass\n}}\n",
            max_pieces.max(16)
        ));
    }
    fs::write(path, s)?;
    Ok(())
}

fn tri_area(a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> (f32, [f32; 3]) {
    let e1 = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let e2 = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
    let nx = e1[1] * e2[2] - e1[2] * e2[1];
    let ny = e1[2] * e2[0] - e1[0] * e2[2];
    let nz = e1[0] * e2[1] - e1[1] * e2[0];
    let len = (nx * nx + ny * ny + nz * nz).sqrt();
    if len > 1e-5 {
        (0.5 * len, [nx / len, ny / len, nz / len])
    } else {
        (0.0, [0.0, 0.0, 1.0])
    }
}

fn emit_vmf_box_brush(
    out: &mut String,
    next_id: &mut u32,
    min: [f32; 3],
    max: [f32; 3],
    material: &str,
) {
    let id = *next_id;
    *next_id += 1;
    let [x0, y0, z0] = [min[0].round(), min[1].round(), min[2].round()];
    let [x1, y1, z1] = [max[0].round(), max[1].round(), max[2].round()];
    let planes: [([f32; 3], [f32; 3], [f32; 3], &str, &str); 6] = [
        // Top (+Z)
        ([x0, y1, z1], [x1, y1, z1], [x1, y0, z1], "[1 0 0 0] 0.25", "[0 -1 0 0] 0.25"),
        // Bottom (-Z)
        ([x0, y0, z0], [x1, y0, z0], [x1, y1, z0], "[1 0 0 0] 0.25", "[0 -1 0 0] 0.25"),
        // Left (-X)
        ([x0, y1, z1], [x0, y0, z1], [x0, y0, z0], "[0 1 0 0] 0.25", "[0 0 -1 0] 0.25"),
        // Right (+X)
        ([x1, y1, z0], [x1, y0, z0], [x1, y0, z1], "[0 1 0 0] 0.25", "[0 0 -1 0] 0.25"),
        // Back (+Y)
        ([x1, y1, z1], [x0, y1, z1], [x0, y1, z0], "[1 0 0 0] 0.25", "[0 0 -1 0] 0.25"),
        // Front (-Y)
        ([x1, y0, z0], [x0, y0, z0], [x0, y0, z1], "[1 0 0 0] 0.25", "[0 0 -1 0] 0.25"),
    ];
    out.push_str(&format!("\tsolid\n\t{{\n\t\t\"id\" \"{id}\"\n"));
    for (p0, p1, p2, uaxis, vaxis) in planes {
        let sid = *next_id;
        *next_id += 1;
        out.push_str(&format!(
            "\t\tside\n\t\t{{\n\t\t\t\"id\" \"{sid}\"\n\t\t\t\"plane\" \"({} {} {}) ({} {} {}) ({} {} {})\"\n\t\t\t\"material\" \"{material}\"\n\t\t\t\"uaxis\" \"{uaxis}\"\n\t\t\t\"vaxis\" \"{vaxis}\"\n\t\t\t\"rotation\" \"0\"\n\t\t\t\"lightmapscale\" \"64\"\n\t\t\t\"smoothing_groups\" \"0\"\n\t\t}}\n",
            p0[0], p0[1], p0[2], p1[0], p1[1], p1[2], p2[0], p2[1], p2[2]
        ));
    }
    out.push_str("\t}\n");
}

fn clean_win_path(p: &Path) -> String {
    let abs = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let s = abs.to_string_lossy();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_owned()
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let to = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &to)?;
        } else {
            fs::copy(entry.path(), to)?;
        }
    }
    Ok(())
}

fn run_tool(exe: &Path, args: &[&str], cwd: &Path, label: &str) -> Result<String> {
    let mut child = Command::new(exe)
        .args(args)
        .current_dir(cwd)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .with_context(|| format!("Launch {label} ({})", exe.display()))?;
    let timeout = if label.starts_with("studiomdl") {
        std::time::Duration::from_secs(20)
    } else {
        std::time::Duration::from_secs(180)
    };
    let start = std::time::Instant::now();
    loop {
        if child.try_wait()?.is_some() {
            let out = child.wait_with_output()?;
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            if !out.status.success() {
                bail!(
                    "{label} failed (exit {:?}):\n--- stdout ---\n{}\n--- stderr ---\n{}",
                    out.status.code(),
                    stdout.chars().take(2000).collect::<String>(),
                    stderr.chars().take(1000).collect::<String>()
                );
            }
            return Ok(stdout.into_owned());
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            bail!("{label} timed out after {}s", timeout.as_secs());
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

fn is_character_entity(ent: &super::assets::RuntimeEntity) -> bool {
    let lower = ent.name.to_ascii_lowercase();
    let has = |c: &str| ent.components.iter().any(|comp| comp.class_name == c);
    has("AIBrainComponent")
        || lower.contains("mickey")
        || lower.contains("gremlin")
        || lower.contains("spatter")
        || lower.contains("blotling")
        || lower.contains("beetleworx")
        || lower.contains("pete")
        || lower.contains("oswald")
        || lower.contains("horace")
        || lower.contains("usher")
        || lower.contains("animatronic")
        || lower.contains("npc")
        || lower.contains("character_")
}

fn is_toon_paintable(ent: &super::assets::RuntimeEntity) -> bool {
    let lower = ent.name.to_ascii_lowercase();
    ent.components.iter().any(|c| {
        matches!(
            c.class_name.as_str(),
            "JigsawPaintComponent" | "WholeModelPaintComponent"
        )
    }) || lower.contains("toon")
}

pub fn export_level_to_gmod(
    data_root: &Path,
    level_path: &str,
    gmod_root: &Path,
    map_name: &str,
) -> Result<PathBuf> {
    let garrysmod_dir = gmod_root.join("garrysmod");
    let bin_dir = gmod_root.join("bin");
    let bin64_dir = bin_dir.join("win64");
    let studiomdl = bin_dir.join("studiomdl.exe");
    let vbsp = if bin64_dir.join("vbsp.exe").is_file() {
        bin64_dir.join("vbsp.exe")
    } else {
        bin_dir.join("vbsp.exe")
    };
    let vvis = if bin64_dir.join("vvis.exe").is_file() {
        bin64_dir.join("vvis.exe")
    } else {
        bin_dir.join("vvis.exe")
    };
    let vrad = if bin64_dir.join("vrad.exe").is_file() {
        bin64_dir.join("vrad.exe")
    } else {
        bin_dir.join("vrad.exe")
    };

    if !studiomdl.is_file() {
        bail!("studiomdl.exe not found at {}", studiomdl.display());
    }
    if !vbsp.is_file() {
        bail!("vbsp.exe not found at {}", vbsp.display());
    }

    println!("[export-gmod] Loading retail level '{level_path}' from {}...", data_root.display());
    let ctx = egui::Context::default();
    let world = super::assets::load(data_root, level_path, &ctx)
        .with_context(|| format!("Load retail level {level_path}"))?;

    let mut draws = world.draws.clone();
    let _ = world.apply_model_geometry(&mut draws);
    let _ = world.apply_model_materials(&mut draws);

    let player_ent = world.player_entity;
    let player_pos = [
        world.entities[player_ent].transform[12],
        world.entities[player_ent].transform[13],
        world.entities[player_ent].transform[14],
    ];
    let spawn = if player_pos.iter().all(|v| v.is_finite()) && player_pos != [0.0; 3] {
        player_pos
    } else {
        world.report.spawn
    };
    let origin = [spawn[0], 0.0, spawn[2]];

    // Prepare clean staging mod directory inside target/gmod_export/<map_name>
    let staging = PathBuf::from("target").join("gmod_export").join(map_name);
    if staging.exists() {
        let _ = fs::remove_dir_all(&staging);
    }
    let mat_ns = format!("em1_{map_name}");
    let mdl_ns = format!("em1_{map_name}");
    let staging_mats = staging.join("materials").join("models").join(&mat_ns);
    let staging_src = staging.join("qc_src");
    let staging_maps = staging.join("maps");
    fs::create_dir_all(&staging_mats)?;
    fs::create_dir_all(&staging_src)?;
    fs::create_dir_all(&staging_maps)?;
    fs::create_dir_all(staging.join("models").join(&mdl_ns))?;

    // Write gameinfo.txt so Source SDK tools resolve our staging materials/models + GMod & HL2 VPKs
    let gmod_root_esc = clean_win_path(gmod_root).replace('\\', "/");
    let gmod_game_esc = clean_win_path(&garrysmod_dir).replace('\\', "/");
    let gameinfo = format!(
        "\"GameInfo\"\n{{\n\tgame\t\"Blotworx Export\"\n\ttype\tsingleplayer_only\n\tFileSystem\n\t{{\n\t\tSteamAppId\t4000\n\t\tSearchPaths\n\t\t{{\n\t\t\tmod+mod_write+default_write_path\t|gameinfo_path|.\n\t\t\tgame\t\"{gmod_game_esc}/garrysmod.vpk\"\n\t\t\tgame\t\"{gmod_root_esc}/sourceengine/hl2_textures.vpk\"\n\t\t\tgame\t\"{gmod_root_esc}/sourceengine/hl2_misc.vpk\"\n\t\t\tgame\t\"{gmod_game_esc}\"\n\t\t\tgame\t\"{gmod_root_esc}/sourceengine\"\n\t\t}}\n\t}}\n}}\n"
    );
    fs::write(staging.join("gameinfo.txt"), gameinfo)?;

    // Collect player hierarchy so we exclude Mickey & attachments
    let mut player_entities: HashSet<usize> = HashSet::from([player_ent]);
    for (&child, local) in &world.transform_hierarchy {
        let mut p = local.parent;
        for _ in 0..8 {
            if p == player_ent {
                player_entities.insert(child);
                break;
            }
            if let Some(next) = world.transform_hierarchy.get(&p) {
                p = next.parent;
            } else {
                break;
            }
        }
    }

    let mut draw_owner: HashMap<usize, usize> = HashMap::new();
    for (ent_idx, ent) in world.entities.iter().enumerate() {
        if world.removed_entities.contains(&ent_idx)
            || world.hidden_entities.contains(&ent_idx)
            || !world.entity_scene_active(ent_idx)
            || player_entities.contains(&ent_idx)
        {
            continue;
        }
        for d in ent.draws.clone() {
            draw_owner.insert(d, ent_idx);
        }
    }

    // Deduplicated textures -> VTF + VMT
    struct MaterialTable<'a> {
        staging_mats: &'a Path,
        mat_ns: &'a str,
        names: Vec<String>,
        alphas: Vec<AlphaMode>,
        ptr_to_mat: HashMap<(usize, bool), usize>,
        color_to_mat: HashMap<([u8; 4], bool), usize>,
    }
    impl MaterialTable<'_> {
        fn get_or_create_tex(
            &mut self,
            rgba: &[u8],
            w: u32,
            h: u32,
            ptr_key: usize,
            unlit: bool,
        ) -> Result<usize> {
            if let Some(&idx) = self.ptr_to_mat.get(&(ptr_key, unlit)) {
                return Ok(idx);
            }
            let idx = self.names.len();
            let name = format!("tex_{idx:03}");
            let alpha = if unlit {
                AlphaMode::Opaque
            } else {
                classify_alpha(rgba)
            };
            write_vtf_v72(
                &self.staging_mats.join(format!("{name}.vtf")),
                rgba,
                w,
                h,
                alpha != AlphaMode::Opaque,
            )?;
            write_vmt(
                &self.staging_mats.join(format!("{name}.vmt")),
                &format!("models/{}/{name}", self.mat_ns),
                alpha,
                unlit,
            )?;
            self.names.push(name);
            self.alphas.push(alpha);
            self.ptr_to_mat.insert((ptr_key, unlit), idx);
            Ok(idx)
        }
        fn get_or_create_solid(&mut self, rgba_col: [u8; 4], unlit: bool) -> Result<usize> {
            let q = [
                rgba_col[0] & 0xF0,
                rgba_col[1] & 0xF0,
                rgba_col[2] & 0xF0,
                rgba_col[3] & 0xF0,
            ];
            if let Some(&idx) = self.color_to_mat.get(&(q, unlit)) {
                return Ok(idx);
            }
            let idx = self.names.len();
            let name = format!("col_{idx:03}");
            let mut solid = Vec::with_capacity(16 * 16 * 4);
            for _ in 0..(16 * 16) {
                solid.extend_from_slice(&rgba_col);
            }
            let alpha = if !unlit && rgba_col[3] < 240 {
                AlphaMode::Translucent
            } else {
                AlphaMode::Opaque
            };
            write_vtf_v72(
                &self.staging_mats.join(format!("{name}.vtf")),
                &solid,
                16,
                16,
                alpha != AlphaMode::Opaque,
            )?;
            write_vmt(
                &self.staging_mats.join(format!("{name}.vmt")),
                &format!("models/{}/{name}", self.mat_ns),
                alpha,
                unlit,
            )?;
            self.names.push(name);
            self.alphas.push(alpha);
            self.color_to_mat.insert((q, unlit), idx);
            Ok(idx)
        }
    }
    let mut mats = MaterialTable {
        staging_mats: &staging_mats,
        mat_ns: &mat_ns,
        names: Vec::new(),
        alphas: Vec::new(),
        ptr_to_mat: HashMap::new(),
        color_to_mat: HashMap::new(),
    };

    // Buckets of triangles
    let mut env_cells: BTreeMap<(i32, i32), Vec<SmdTri>> = BTreeMap::new();
    let mut skybox_tris: Vec<SmdTri> = Vec::new();
    let mut toon_groups: BTreeMap<usize, (String, Vec<SmdTri>)> = BTreeMap::new();
    let mut coll_candidates: Vec<(f32, bool, ([f32; 3], [f32; 3], [f32; 3]))> = Vec::new();

    let mut env_min = [f32::INFINITY; 3];
    let mut env_max = [f32::NEG_INFINITY; 3];

    for (d_idx, draw) in draws.iter().enumerate() {
        if draw.projected_shadow || world.hidden_entity_draws.contains(&d_idx) {
            continue;
        }
        let v_count = draw.v_data.len() / 12;
        if v_count == 0 || draw.indices.len() < 3 {
            continue;
        }
        let Some(&ent_idx) = draw_owner.get(&d_idx) else {
            continue;
        };
        let ent = &world.entities[ent_idx];
        let is_sky = draw.skybox || ent.name.to_ascii_lowercase().contains("skybox") || ent.name.to_ascii_lowercase().contains("skydome");
        if !is_sky && is_character_entity(ent) {
            continue;
        }

        // Select best diffuse texture
        let best_img = draw
            .tex_bytes
            .as_ref()
            .filter(|(rgba, w, h)| !rgba.is_empty() && *w > 0 && *h > 0)
            .map(|(rgba, w, h)| (rgba, *w, *h))
            .or_else(|| {
                draw.material_images
                    .iter()
                    .filter(|img| !img.rgba.is_empty() && img.width >= 16 && img.height >= 16)
                    .max_by_key(|img| img.width * img.height)
                    .or_else(|| draw.material_images.iter().find(|img| !img.rgba.is_empty()))
                    .map(|img| (&img.rgba, img.width, img.height))
            });

        let mat_idx = if let Some((rgba, w, h)) = best_img {
            let ptr = std::sync::Arc::as_ptr(rgba) as usize;
            mats.get_or_create_tex(rgba, w, h, ptr, is_sky)?
        } else {
            // Average vertex color
            let mut avg = [0.0f32; 4];
            let mut cnt = 0.0f32;
            for chunk in draw.v_data.chunks_exact(12).take(64) {
                avg[0] += chunk[8] * draw.color[0];
                avg[1] += chunk[9] * draw.color[1];
                avg[2] += chunk[10] * draw.color[2];
                avg[3] += chunk[11] * draw.color[3];
                cnt += 1.0;
            }
            let c = if cnt > 0.0 {
                [
                    ((avg[0] / cnt).clamp(0.15, 1.0) * 255.0) as u8,
                    ((avg[1] / cnt).clamp(0.15, 1.0) * 255.0) as u8,
                    ((avg[2] / cnt).clamp(0.15, 1.0) * 255.0) as u8,
                    ((avg[3] / cnt).clamp(0.0, 1.0) * 255.0) as u8,
                ]
            } else {
                [180, 180, 180, 255]
            };
            mats.get_or_create_solid(c, is_sky)?
        };

        let is_opaque_collidable = !is_sky && mats.alphas[mat_idx] != AlphaMode::Translucent;
        let is_toon = !is_sky && is_toon_paintable(ent);

        // Pre-transform vertices
        let mut verts: Vec<SmdVert> = Vec::with_capacity(v_count);
        for chunk in draw.v_data.chunks_exact(12) {
            let wp = transform_point(&draw.trans_mat, [chunk[0], chunk[1], chunk[2]]);
            let wn = transform_normal(&draw.trans_mat, [chunk[3], chunk[4], chunk[5]]);
            let sp = em_to_source_pos(wp, origin);
            let sn = em_to_source_dir(wn);
            let mut u = chunk[6];
            let mut v = chunk[7];
            if let Some(uvt) = &draw.uv_transform {
                let tu = u * uvt.scale[0] + uvt.translation[0];
                let tv = v * uvt.scale[1] + uvt.translation[1];
                u = tu;
                v = tv;
            }
            verts.push(SmdVert {
                pos: sp,
                nrm: sn,
                uv: [u, 1.0 - v],
            });
        }

        for tri in draw.indices.chunks_exact(3) {
            let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
            if i0 >= verts.len() || i1 >= verts.len() || i2 >= verts.len() {
                continue;
            }
            let (v0, v1, v2) = (verts[i0], verts[i1], verts[i2]);
            // Skip triangles outside Source's ±15000 playable bounds (except skybox)
            let cx = (v0.pos[0] + v1.pos[0] + v2.pos[0]) / 3.0;
            let cy = (v0.pos[1] + v1.pos[1] + v2.pos[1]) / 3.0;
            let cz = (v0.pos[2] + v1.pos[2] + v2.pos[2]) / 3.0;
            if !cx.is_finite() || !cy.is_finite() || !cz.is_finite() {
                continue;
            }
            let smd_tri = SmdTri {
                mat_idx,
                v: [v0, v1, v2],
            };

            if is_sky {
                skybox_tris.push(smd_tri);
                continue;
            }
            if cx.abs() > 14000.0 || cy.abs() > 14000.0 || cz.abs() > 14000.0 {
                continue;
            }
            for p in [v0.pos, v1.pos, v2.pos] {
                for a in 0..3 {
                    env_min[a] = env_min[a].min(p[a]);
                    env_max[a] = env_max[a].max(p[a]);
                }
            }

            if is_toon && (toon_groups.contains_key(&ent_idx) || toon_groups.len() < MAX_TOON_PROPS) {
                toon_groups
                    .entry(ent_idx)
                    .or_insert_with(|| (ent.name.clone(), Vec::new()))
                    .1
                    .push(smd_tri);
            } else {
                let gx = (cx / CELL_SIZE_HU).floor() as i32;
                let gy = (cy / CELL_SIZE_HU).floor() as i32;
                env_cells.entry((gx, gy)).or_default().push(smd_tri);

                if is_opaque_collidable {
                    let (area, nrm) = tri_area(v0.pos, v1.pos, v2.pos);
                    if area >= 24.0 {
                        let walkable = nrm[2].abs() >= 0.35;
                        coll_candidates.push((area, walkable, (v0.pos, v1.pos, v2.pos)));
                    }
                }
            }
        }
    }

    if !env_min[0].is_finite() {
        bail!("No exportable geometry found in {level_path}");
    }

    let mat_names = mats.names;
    println!(
        "[export-gmod] Extracted {} textures, {} spatial cells, {} toon props, {} collision candidate tris, {} skybox tris",
        mat_names.len(),
        env_cells.len(),
        toon_groups.len(),
        coll_candidates.len(),
        skybox_tris.len()
    );

    let idle_name = "idle.smd";
    write_dummy_idle_smd(&staging_src.join(idle_name))?;

    let cdmaterials = format!("models/{mat_ns}/");
    let mut qc_jobs: Vec<PathBuf> = Vec::new();
    let mut static_prop_models: Vec<(String, [f32; 3], bool)> = Vec::new(); // (model_rel, origin, solid_vphys)
    let mut dynamic_toon_props: Vec<(String, String, [f32; 3])> = Vec::new(); // (targetname, model_rel, origin)

    // 1. Visual static environment chunks (split by max tris & max materials)
    let mut env_chunk_idx = 0usize;
    for (_cell, tris) in env_cells {
        let mut cur_tris: Vec<SmdTri> = Vec::new();
        let mut cur_mats: HashSet<usize> = HashSet::new();
        let flush_chunk = |chunk_tris: &mut Vec<SmdTri>,
                           chunk_mats: &mut HashSet<usize>,
                           idx: &mut usize,
                           qc_jobs: &mut Vec<PathBuf>,
                           static_props: &mut Vec<(String, [f32; 3], bool)>|
         -> Result<()> {
            if chunk_tris.is_empty() {
                return Ok(());
            }
            let stem = format!("env_{:03}", *idx);
            *idx += 1;
            let smd_name = format!("{stem}.smd");
            let qc_name = format!("{stem}.qc");
            let model_rel = format!("{mdl_ns}/{stem}.mdl");
            write_smd(&staging_src.join(&smd_name), chunk_tris, &mat_names)?;
            write_qc(
                &staging_src.join(&qc_name),
                &model_rel,
                &cdmaterials,
                &smd_name,
                idle_name,
                None,
                true,
            )?;
            qc_jobs.push(staging_src.join(&qc_name));
            static_props.push((format!("models/{model_rel}"), [0.0, 0.0, 0.0], false));
            chunk_tris.clear();
            chunk_mats.clear();
            Ok(())
        };

        for tri in tris {
            let adds_mat = !cur_mats.contains(&tri.mat_idx);
            if !cur_tris.is_empty()
                && (cur_tris.len() >= MAX_TRIS_PER_VISUAL_CHUNK
                    || (adds_mat && cur_mats.len() >= MAX_MATS_PER_VISUAL_CHUNK))
            {
                flush_chunk(
                    &mut cur_tris,
                    &mut cur_mats,
                    &mut env_chunk_idx,
                    &mut qc_jobs,
                    &mut static_prop_models,
                )?;
            }
            cur_mats.insert(tri.mat_idx);
            cur_tris.push(tri);
        }
        flush_chunk(
            &mut cur_tris,
            &mut cur_mats,
            &mut env_chunk_idx,
            &mut qc_jobs,
            &mut static_prop_models,
        )?;
    }

    // 2. Skybox visual prop (scaled to sit inside the sealed map bounds!)
    if !skybox_tris.is_empty() {
        // Compute skybox bounds and rescale if it exceeds ±13500
        let mut smin = [f32::INFINITY; 3];
        let mut smax = [f32::NEG_INFINITY; 3];
        for t in &skybox_tris {
            for v in &t.v {
                for a in 0..3 {
                    smin[a] = smin[a].min(v.pos[a]);
                    smax[a] = smax[a].max(v.pos[a]);
                }
            }
        }
        let max_ext = smin
            .iter()
            .chain(smax.iter())
            .map(|x| x.abs())
            .fold(1.0f32, f32::max);
        let sky_scale = if max_ext > 11000.0 {
            11000.0 / max_ext
        } else {
            1.0
        };
        for t in &mut skybox_tris {
            for v in &mut t.v {
                v.pos = [
                    v.pos[0] * sky_scale,
                    v.pos[1] * sky_scale,
                    v.pos[2] * sky_scale,
                ];
            }
        }
        // Keep <= 24 materials & 12k tris
        skybox_tris.truncate(MAX_TRIS_PER_VISUAL_CHUNK);
        let mut used_mats = HashSet::new();
        skybox_tris.retain(|t| {
            if used_mats.contains(&t.mat_idx) || used_mats.len() < MAX_MATS_PER_VISUAL_CHUNK {
                used_mats.insert(t.mat_idx);
                true
            } else {
                false
            }
        });
        write_smd(&staging_src.join("skybox.smd"), &skybox_tris, &mat_names)?;
        let model_rel = format!("{mdl_ns}/skybox.mdl");
        write_qc(
            &staging_src.join("skybox.qc"),
            &model_rel,
            &cdmaterials,
            "skybox.smd",
            idle_name,
            None,
            true,
        )?;
        qc_jobs.push(staging_src.join("skybox.qc"));
        static_prop_models.push((format!("models/{model_rel}"), [0.0, 0.0, 0.0], false));
    }

    // 3. Collision chunks: prioritize walkable floors/ramps & large walls, group spatially into <= 90 prisms each
    coll_candidates.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal))
    });
    let max_total_prisms = MAX_COLL_CHUNKS * MAX_PRISMS_PER_COLL_CHUNK;
    coll_candidates.truncate(max_total_prisms);

    let mut coll_cells: BTreeMap<(i32, i32), Vec<([f32; 3], [f32; 3], [f32; 3])>> = BTreeMap::new();
    for (_area, _walk, tri) in coll_candidates {
        let cx = (tri.0[0] + tri.1[0] + tri.2[0]) / 3.0;
        let cy = (tri.0[1] + tri.1[1] + tri.2[1]) / 3.0;
        let gx = (cx / 900.0).floor() as i32;
        let gy = (cy / 900.0).floor() as i32;
        coll_cells.entry((gx, gy)).or_default().push(tri);
    }

    let mut coll_chunk_idx = 0usize;
    for (_cell, tris) in coll_cells {
        for chunk in tris.chunks(MAX_PRISMS_PER_COLL_CHUNK) {
            if coll_chunk_idx >= MAX_COLL_CHUNKS {
                break;
            }
            let stem = format!("col_{coll_chunk_idx:03}");
            coll_chunk_idx += 1;
            let ref_smd = format!("{stem}_ref.smd");
            let col_smd = format!("{stem}_phys.smd");
            let qc_name = format!("{stem}.qc");
            let model_rel = format!("{mdl_ns}/{stem}.mdl");
            let center = chunk[0].0;
            write_nodraw_dummy_smd(&staging_src.join(&ref_smd), center)?;
            write_collision_prisms_smd(&staging_src.join(&col_smd), chunk, 6.0)?;
            write_qc(
                &staging_src.join(&qc_name),
                &model_rel,
                &cdmaterials,
                &ref_smd,
                idle_name,
                Some((&col_smd, chunk.len() + 16)),
                true,
            )?;
            qc_jobs.push(staging_src.join(&qc_name));
            static_prop_models.push((format!("models/{model_rel}"), [0.0, 0.0, 0.0], true));
        }
    }

    // 4. Interactive Toon Props (paintable & thinnable in GMod with the Magic Brush!)
    for (t_idx, (_ent_idx, (_ent_name, mut tris))) in toon_groups.into_iter().enumerate() {
        if tris.is_empty() {
            continue;
        }
        let mut tmin = [f32::INFINITY; 3];
        let mut tmax = [f32::NEG_INFINITY; 3];
        for t in &tris {
            for v in &t.v {
                for a in 0..3 {
                    tmin[a] = tmin[a].min(v.pos[a]);
                    tmax[a] = tmax[a].max(v.pos[a]);
                }
            }
        }
        let center = [
            (tmin[0] + tmax[0]) * 0.5,
            (tmin[1] + tmax[1]) * 0.5,
            (tmin[2] + tmax[2]) * 0.5,
        ];
        // Re-center vertices around prop origin
        let mut used_mats = HashSet::new();
        tris.retain(|t| {
            if used_mats.contains(&t.mat_idx) || used_mats.len() < MAX_MATS_PER_VISUAL_CHUNK {
                used_mats.insert(t.mat_idx);
                true
            } else {
                false
            }
        });
        tris.truncate(MAX_TRIS_PER_VISUAL_CHUNK);
        for t in &mut tris {
            for v in &mut t.v {
                v.pos = [
                    v.pos[0] - center[0],
                    v.pos[1] - center[1],
                    v.pos[2] - center[2],
                ];
            }
        }
        let mut phys_tris: Vec<(f32, ([f32; 3], [f32; 3], [f32; 3]))> = tris
            .iter()
            .filter_map(|t| {
                let (area, _) = tri_area(t.v[0].pos, t.v[1].pos, t.v[2].pos);
                (area >= 20.0).then_some((area, (t.v[0].pos, t.v[1].pos, t.v[2].pos)))
            })
            .collect();
        phys_tris.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        phys_tris.truncate(48);
        let prisms: Vec<_> = phys_tris.into_iter().map(|(_, p)| p).collect();

        let stem = format!("toon_{t_idx:03}");
        let ref_smd = format!("{stem}.smd");
        let col_smd = format!("{stem}_phys.smd");
        let qc_name = format!("{stem}.qc");
        let model_rel = format!("{mdl_ns}/{stem}.mdl");
        write_smd(&staging_src.join(&ref_smd), &tris, &mat_names)?;
        let coll_opt = if !prisms.is_empty() {
            write_collision_prisms_smd(&staging_src.join(&col_smd), &prisms, 5.0)?;
            Some((col_smd.as_str(), prisms.len() + 8))
        } else {
            None
        };
        write_qc(
            &staging_src.join(&qc_name),
            &model_rel,
            &cdmaterials,
            &ref_smd,
            idle_name,
            coll_opt,
            false,
        )?;
        qc_jobs.push(staging_src.join(&qc_name));
        dynamic_toon_props.push((
            format!("em_toon_{t_idx:03}"),
            format!("models/{model_rel}"),
            center,
        ));
    }

    // 5. Compile all .qc files in parallel via studiomdl.exe
    println!(
        "[export-gmod] Compiling {} Source .mdl models ({} visual env, {} collision chunks, {} toon props)...",
        qc_jobs.len(),
        env_chunk_idx,
        coll_chunk_idx,
        dynamic_toon_props.len()
    );
    let staging_arg = clean_win_path(&staging);
    let threads = std::thread::available_parallelism()
        .map(|n| n.get().min(8))
        .unwrap_or(4);
    let next_job = std::sync::atomic::AtomicUsize::new(0);
    let compiled_ok = std::sync::atomic::AtomicUsize::new(0);
    let failures = std::sync::Mutex::new(Vec::<String>::new());

    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                let idx = next_job.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if idx >= qc_jobs.len() {
                    break;
                }
                let qc = &qc_jobs[idx];
                let qc_name = qc.file_name().unwrap().to_string_lossy().into_owned();
                match run_tool(
                    &studiomdl,
                    &["-game", &staging_arg, "-nop4", "-nox360", &qc_name],
                    &staging_src,
                    &format!("studiomdl {qc_name}"),
                ) {
                    Ok(_) => {
                        compiled_ok.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    Err(e) => {
                        failures.lock().unwrap().push(format!("{qc_name}: {e}"));
                    }
                }
            });
        }
    });
    let ok_count = compiled_ok.load(std::sync::atomic::Ordering::Relaxed);
    let fail_list = failures.into_inner().unwrap();
    println!(
        "[export-gmod] StudioMDL finished: {ok_count}/{} models compiled ({} warnings/failures)",
        qc_jobs.len(),
        fail_list.len()
    );
    if ok_count == 0 {
        bail!(
            "All StudioMDL compiles failed! First error:\n{}",
            fail_list.first().cloned().unwrap_or_default()
        );
    }

    // 6. Generate sealed Hammer VMF
    let pad_xy = 1400.0f32;
    let box_min = [
        (env_min[0] - pad_xy).clamp(-15000.0, -512.0),
        (env_min[1] - pad_xy).clamp(-15000.0, -512.0),
        (env_min[2] - 512.0).clamp(-15000.0, -256.0),
    ];
    let box_max = [
        (env_max[0] + pad_xy).clamp(512.0, 15000.0),
        (env_max[1] + pad_xy).clamp(512.0, 15000.0),
        (env_max[2] + 3200.0).clamp(1024.0, 15000.0),
    ];
    let wall_t = 128.0f32;

    let mut vmf = String::with_capacity(256 * 1024);
    let mut next_id = 1u32;
    vmf.push_str(
        "versioninfo\n{\n\t\"editorversion\" \"400\"\n\t\"editorbuild\" \"8000\"\n\t\"mapversion\" \"1\"\n\t\"formatversion\" \"100\"\n\t\"prefab\" \"0\"\n}\n",
    );
    vmf.push_str("world\n{\n\t\"id\" \"1\"\n\t\"mapversion\" \"1\"\n\t\"classname\" \"worldspawn\"\n\t\"skyname\" \"sky_day01_09\"\n\t\"maxpropscreenwidth\" \"-1\"\n");
    next_id += 1;

    // Sealed 6-wall hollow skybox shell around the entire Mean Street bounds
    // Floor
    emit_vmf_box_brush(
        &mut vmf,
        &mut next_id,
        [box_min[0] - wall_t, box_min[1] - wall_t, box_min[2] - wall_t],
        [box_max[0] + wall_t, box_max[1] + wall_t, box_min[2]],
        "tools/toolsskybox",
    );
    // Ceiling
    emit_vmf_box_brush(
        &mut vmf,
        &mut next_id,
        [box_min[0] - wall_t, box_min[1] - wall_t, box_max[2]],
        [box_max[0] + wall_t, box_max[1] + wall_t, box_max[2] + wall_t],
        "tools/toolsskybox",
    );
    // -X wall
    emit_vmf_box_brush(
        &mut vmf,
        &mut next_id,
        [box_min[0] - wall_t, box_min[1], box_min[2]],
        [box_min[0], box_max[1], box_max[2]],
        "tools/toolsskybox",
    );
    // +X wall
    emit_vmf_box_brush(
        &mut vmf,
        &mut next_id,
        [box_max[0], box_min[1], box_min[2]],
        [box_max[0] + wall_t, box_max[1], box_max[2]],
        "tools/toolsskybox",
    );
    // -Y wall
    emit_vmf_box_brush(
        &mut vmf,
        &mut next_id,
        [box_min[0] - wall_t, box_min[1] - wall_t, box_min[2]],
        [box_max[0] + wall_t, box_min[1], box_max[2]],
        "tools/toolsskybox",
    );
    // +Y wall
    emit_vmf_box_brush(
        &mut vmf,
        &mut next_id,
        [box_min[0] - wall_t, box_max[1], box_min[2]],
        [box_max[0] + wall_t, box_max[1] + wall_t, box_max[2]],
        "tools/toolsskybox",
    );
    vmf.push_str("}\n");

    let mut add_entity = |classname: &str, kv: &[(&str, String)]| {
        let id = next_id;
        next_id += 1;
        vmf.push_str(&format!("entity\n{{\n\t\"id\" \"{id}\"\n\t\"classname\" \"{classname}\"\n"));
        for (k, v) in kv {
            vmf.push_str(&format!("\t\"{k}\" \"{v}\"\n"));
        }
        vmf.push_str("}\n");
    };

    // Mean Street atmospheric lighting: twilight Wasteland key + warm ambient
    add_entity(
        "light_environment",
        &[
            ("origin", format!("0 0 {:.1}", box_max[2] - 256.0)),
            ("angles", "0 225 0".into()),
            ("pitch", "-48".into()),
            ("_light", "255 232 205 260".into()),
            ("_ambient", "150 165 215 160".into()),
            ("_lightHDR", "-1 -1 -1 1".into()),
            ("_ambientHDR", "-1 -1 -1 1".into()),
            ("SunSpreadAngle", "4".into()),
        ],
    );

    // Subtle Wasteland twilight fog
    add_entity(
        "env_fog_controller",
        &[
            ("origin", "0 0 256".into()),
            ("fogenable", "1".into()),
            ("fogcolor", "42 46 72".into()),
            ("fogstart", "2400".into()),
            ("fogend", "9500".into()),
            ("fogmaxdensity", "0.42".into()),
        ],
    );

    // Export retail Mean Street point/spot lights (streetlamps, shop windows, marquee!)
    let mut light_count = 0usize;
    for light in &world.lights {
        if light_count >= 110 {
            break;
        }
        if light.light_type != 2 && light.light_type != 3 {
            continue;
        }
        let sp = em_to_source_pos(light.position, origin);
        if sp[0] < box_min[0] + 32.0
            || sp[0] > box_max[0] - 32.0
            || sp[1] < box_min[1] + 32.0
            || sp[1] > box_max[1] - 32.0
            || sp[2] < box_min[2] + 32.0
            || sp[2] > box_max[2] - 32.0
        {
            continue;
        }
        let intensity = (light.dimmer.clamp(0.2, 3.0) * 180.0).round() as i32;
        let r = (light.diffuse[0].clamp(0.1, 1.0) * 255.0).round() as u8;
        let g = (light.diffuse[1].clamp(0.1, 1.0) * 255.0).round() as u8;
        let b = (light.diffuse[2].clamp(0.1, 1.0) * 255.0).round() as u8;
        if (r as u32 + g as u32 + b as u32) < 60 {
            continue;
        }
        add_entity(
            "light",
            &[
                ("origin", format!("{:.1} {:.1} {:.1}", sp[0], sp[1], sp[2])),
                ("_light", format!("{r} {g} {b} {intensity}")),
                ("_quadratic_attn", "1".into()),
                ("_fifty_percent_distance", "380".into()),
                ("_zero_percent_distance", "1100".into()),
            ],
        );
        light_count += 1;
    }

    // Player spawn points at Mean Street's retail spawn plaza
    let sp_spawn = em_to_source_pos(spawn, origin);
    let spawn_z = sp_spawn[2] + 36.0;
    add_entity(
        "info_player_start",
        &[
            ("origin", format!("{:.1} {:.1} {:.1}", sp_spawn[0], sp_spawn[1], spawn_z)),
            ("angles", "0 90 0".into()),
        ],
    );
    for i in 0..12 {
        let angle = (i as f32 / 12.0) * std::f32::consts::TAU;
        let rx = sp_spawn[0] + angle.cos() * 120.0;
        let ry = sp_spawn[1] + angle.sin() * 120.0;
        add_entity(
            "info_player_deathmatch",
            &[
                ("origin", format!("{rx:.1} {ry:.1} {spawn_z:.1}")),
                ("angles", "0 90 0".into()),
            ],
        );
    }

    // Place all compiled static props (visual + collision)
    for (model_path, pos, solid_vphys) in &static_prop_models {
        // Only emit if StudioMDL actually produced the .mdl
        if !staging.join(model_path).is_file() {
            continue;
        }
        let is_sky = model_path.ends_with("skybox.mdl");
        add_entity(
            "prop_static",
            &[
                ("origin", format!("{:.2} {:.2} {:.2}", pos[0], pos[1], pos[2])),
                ("angles", "0 270 0".into()),
                ("model", model_path.clone()),
                ("solid", if *solid_vphys { "6" } else { "0" }.into()),
                ("disableshadows", if *solid_vphys || is_sky { "1" } else { "0" }.into()),
                ("disablevertexlighting", if *solid_vphys || is_sky { "1" } else { "0" }.into()),
                ("fademindist", "-1".into()),
                ("fademaxdist", "0".into()),
            ],
        );
    }

    // Place interactive Toon props as prop_dynamic so the Magic Brush SWEP can paint & thin them!
    for (targetname, model_path, pos) in &dynamic_toon_props {
        if !staging.join(model_path).is_file() {
            continue;
        }
        add_entity(
            "prop_dynamic",
            &[
                ("targetname", targetname.clone()),
                ("origin", format!("{:.2} {:.2} {:.2}", pos[0], pos[1], pos[2])),
                ("angles", "0 270 0".into()),
                ("model", model_path.clone()),
                ("solid", "6".into()),
                ("disableshadows", "0".into()),
            ],
        );
    }

    let vmf_path = staging_maps.join(format!("{map_name}.vmf"));
    let bsp_path = staging_maps.join(format!("{map_name}.bsp"));
    fs::write(&vmf_path, vmf)?;
    let vmf_str = clean_win_path(&vmf_path);

    // 7. Compile VMF -> BSP (vbsp, vvis, vrad)
    println!("[export-gmod] Running vbsp.exe...");
    let vbsp_out = run_tool(&vbsp, &["-game", &staging_arg, &vmf_str], &staging_maps, "vbsp")?;
    if vbsp_out.contains("leaked") {
        println!("[export-gmod] WARNING: vbsp reported a leak!");
    }
    if !bsp_path.is_file() {
        bail!("vbsp did not produce {}", bsp_path.display());
    }
    let bsp_str = clean_win_path(&bsp_path);

    if vvis.is_file() {
        println!("[export-gmod] Running vvis.exe -fast...");
        let _ = run_tool(&vvis, &["-game", &staging_arg, "-fast", &bsp_str], &staging_maps, "vvis");
    }
    if vrad.is_file() {
        println!("[export-gmod] Running vrad.exe -fast -staticproplighting...");
        let _ = run_tool(
            &vrad,
            &[
                "-game",
                &staging_arg,
                "-fast",
                "-staticproplighting",
                "-staticproppolys",
                "-noextra",
                &bsp_str,
            ],
            &staging_maps,
            "vrad",
        );
    }

    // 8. Install self-contained Garry's Mod addon into garrysmod/addons/epic_mickey_meanstreet/
    let addon_dir = garrysmod_dir.join("addons").join("epic_mickey_meanstreet");
    if addon_dir.exists() {
        let _ = fs::remove_dir_all(&addon_dir);
    }
    fs::create_dir_all(addon_dir.join("maps"))?;
    fs::create_dir_all(addon_dir.join("lua").join("weapons"))?;
    fs::create_dir_all(addon_dir.join("lua").join("autorun"))?;

    fs::copy(&bsp_path, addon_dir.join("maps").join(format!("{map_name}.bsp")))?;
    copy_dir_recursive(&staging.join("models"), &addon_dir.join("models"))?;
    copy_dir_recursive(&staging.join("materials"), &addon_dir.join("materials"))?;

    fs::write(
        addon_dir.join("addon.json"),
        r#"{
  "title": "Epic Mickey - Mean Street",
  "type": "map",
  "tags": ["fun", "scenic"],
  "ignore": ["*.psd", "*.vcproj", "*.svn*"]
}
"#,
    )?;

    fs::write(
        addon_dir.join("lua").join("autorun").join("em1_meanstreet.lua"),
        format!(
            r#"-- Epic Mickey: Mean Street Garry's Mod helper
if SERVER then
    hook.Add("PlayerLoadout", "EM1_MeanStreet_GiveBrush", function(ply)
        if string.lower(game.GetMap()) == "{map_name}" then
            timer.Simple(0.1, function()
                if IsValid(ply) and not ply:HasWeapon("weapon_em_brush") then
                    ply:Give("weapon_em_brush")
                end
            end)
        end
    end)

    -- Mark exported em_toon_* props as paintable/thinnable on map start
    local function InitToonProps()
        for _, ent in ipairs(ents.FindByName("em_toon_*")) do
            if IsValid(ent) then
                ent:SetNWBool("EM_IsToon", true)
                ent:SetNWBool("EM_Thinned", false)
            end
        end
    end
    hook.Add("InitPostEntity", "EM1_MeanStreet_InitToon", InitToonProps)
    hook.Add("PostCleanupMap", "EM1_MeanStreet_InitToonCleanup", InitToonProps)
end
"#
        ),
    )?;

    fs::write(
        addon_dir.join("lua").join("weapons").join("weapon_em_brush.lua"),
        MAGIC_BRUSH_LUA,
    )?;

    println!("[export-gmod] Installed Garry's Mod addon at: {}", addon_dir.display());
    Ok(addon_dir)
}

const MAGIC_BRUSH_LUA: &str = r#"AddCSLuaFile()

SWEP.PrintName = "Magic Brush (Paint & Thinner)"
SWEP.Author = "Blotworx Exporter"
SWEP.Instructions = "LMB: Paint (Restore Toon Props / Heal) | RMB: Thinner (Dissolve Toon Props / Damage) | R: Spin Attack"
SWEP.Category = "Epic Mickey"
SWEP.Spawnable = true
SWEP.AdminOnly = false

SWEP.Primary.ClipSize = -1
SWEP.Primary.DefaultClip = -1
SWEP.Primary.Automatic = true
SWEP.Primary.Ammo = "none"

SWEP.Secondary.ClipSize = -1
SWEP.Secondary.DefaultClip = -1
SWEP.Secondary.Automatic = true
SWEP.Secondary.Ammo = "none"

SWEP.Slot = 2
SWEP.SlotPos = 1
SWEP.DrawAmmo = false
SWEP.DrawCrosshair = true
SWEP.ViewModel = "models/weapons/c_crowbar.mdl"
SWEP.WorldModel = "models/weapons/w_crowbar.mdl"
SWEP.UseHands = true

function SWEP:Initialize()
    self:SetHoldType("melee")
    self.NextSpin = 0
end

local function IsToonProp(ent)
    if not IsValid(ent) then return false end
    if ent:GetNWBool("EM_IsToon", false) then return true end
    local name = ent.GetName and ent:GetName() or ""
    if string.StartWith(name, "em_toon_") then return true end
    return ent:GetClass() == "prop_physics"
end

local function SetToonThinned(ent, thinned)
    if not IsValid(ent) then return end
    ent:SetNWBool("EM_Thinned", thinned)
    if thinned then
        ent:SetRenderMode(RENDERMODE_TRANSCOLOR)
        ent:SetColor(Color(80, 255, 110, 65))
        ent:SetCollisionGroup(COLLISION_GROUP_IN_VEHICLE)
        ent:SetNotSolid(true)
    else
        ent:SetRenderMode(RENDERMODE_NORMAL)
        ent:SetColor(Color(255, 255, 255, 255))
        ent:SetCollisionGroup(COLLISION_GROUP_NONE)
        ent:SetNotSolid(false)
    end
end

local function FindToonTarget(ply)
    local startPos = ply:GetShootPos()
    local dir = ply:GetAimVector()
    -- Standard trace hits solid props & NPCs
    local tr = util.TraceLine({
        start = startPos,
        endpos = startPos + dir * 700,
        filter = ply,
        mask = MASK_SHOT
    })
    if IsValid(tr.Entity) then return tr.Entity, tr.HitPos end

    -- Also check thinned (non-solid) toon props near the aim ray so Paint can restore them!
    local bestEnt, bestDist = nil, 700
    for _, ent in ipairs(ents.FindByName("em_toon_*")) do
        if IsValid(ent) and ent:GetNWBool("EM_Thinned", false) then
            local toEnt = ent:WorldSpaceCenter() - startPos
            local proj = toEnt:Dot(dir)
            if proj > 0 and proj < bestDist then
                local perp = (toEnt - dir * proj):Length()
                local rad = math.max(ent:BoundingRadius(), 48)
                if perp < rad then
                    bestEnt = ent
                    bestDist = proj
                end
            end
        end
    end
    return bestEnt, tr.HitPos
end

function SWEP:Spray(isPaint)
    local owner = self:GetOwner()
    if not IsValid(owner) then return end
    self:SetNextPrimaryFire(CurTime() + 0.08)
    self:SetNextSecondaryFire(CurTime() + 0.08)

    local target, hitPos = FindToonTarget(owner)

    local ed = EffectData()
    ed:SetOrigin(hitPos)
    ed:SetStart(owner:GetShootPos() + owner:GetAimVector() * 24)
    ed:SetScale(isPaint and 2 or 3)
    util.Effect(isPaint and "watersplash" or "Sparks", ed)

    if SERVER then
        if IsValid(target) then
            if IsToonProp(target) then
                if isPaint and target:GetNWBool("EM_Thinned", false) then
                    SetToonThinned(target, false)
                    target:EmitSound("ambient/water/drip2.wav", 75, 130)
                elseif (not isPaint) and not target:GetNWBool("EM_Thinned", false) then
                    SetToonThinned(target, true)
                    target:EmitSound("ambient/levels/canals/toxic_slime_sizzle2.wav", 75, 115)
                end
            elseif target:IsNPC() or target:IsPlayer() then
                if isPaint then
                    target:SetHealth(math.min(target:GetMaxHealth(), target:Health() + 5))
                    if target:IsNPC() then
                        target:AddEntityRelationship(owner, D_LI, 99)
                    end
                else
                    local dmg = DamageInfo()
                    dmg:SetDamage(8)
                    dmg:SetAttacker(owner)
                    dmg:SetInflictor(self)
                    dmg:SetDamageType(DMG_ACID)
                    target:TakeDamageInfo(dmg)
                end
            end
        end
    end
end

function SWEP:PrimaryAttack()
    self:Spray(true)
end

function SWEP:SecondaryAttack()
    self:Spray(false)
end

function SWEP:Reload()
    if CurTime() < (self.NextSpin or 0) then return end
    self.NextSpin = CurTime() + 0.65
    local owner = self:GetOwner()
    if not IsValid(owner) then return end
    self:SendWeaponAnim(ACT_VM_MISSCENTER)
    owner:SetAnimation(PLAYER_ATTACK1)
    if SERVER then
        owner:EmitSound("weapons/iceaxe/iceaxe_swing1.wav", 75, 125)
        local center = owner:WorldSpaceCenter()
        for _, ent in ipairs(ents.FindInSphere(center, 150)) do
            if ent ~= owner and IsValid(ent) then
                local dir = (ent:WorldSpaceCenter() - center):GetNormalized()
                if ent:IsNPC() or ent:IsPlayer() then
                    local dmg = DamageInfo()
                    dmg:SetDamage(25)
                    dmg:SetAttacker(owner)
                    dmg:SetInflictor(self)
                    dmg:SetDamageForce(dir * 12000)
                    ent:TakeDamageInfo(dmg)
                elseif IsValid(ent:GetPhysicsObject()) then
                    ent:GetPhysicsObject():ApplyForceCenter(dir * 18000)
                end
            end
        end
    end
end
"#;

pub fn export_gmod_cli(
    data_root: &Path,
    level_path: &str,
    gmod_root: &Path,
    map_name: &str,
) -> Result<()> {
    let out = export_level_to_gmod(data_root, level_path, gmod_root, map_name)?;
    println!("[export-gmod] Done! Load Garry's Mod and run: map {map_name}");
    println!("[export-gmod] Addon path: {}", out.display());
    Ok(())
}
