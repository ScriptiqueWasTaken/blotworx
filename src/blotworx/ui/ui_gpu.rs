// Gameplay UI GPU backend: wgpu on desktop, shared WebGL2 GlowRenderBackend on Emscripten.
#[cfg(target_os = "emscripten")]
#[path = "ui_gpu_glow.rs"]
mod glow_backend;

use anyhow::{Context, Result};
#[cfg(not(target_os = "emscripten"))]
use std::sync::Arc;

#[cfg(not(target_os = "emscripten"))]
pub(super) type Renderer =
    ruffle_render_wgpu::backend::WgpuRenderBackend<ruffle_render_wgpu::target::TextureTarget>;

#[cfg(target_os = "emscripten")]
pub(super) type Renderer = glow_backend::GlowRenderBackend;

#[derive(serde::Serialize)]
pub struct Info {
    adapter: String,
    backend: String,
    driver: String,
    flags: String,
    native_api_validation: bool,
    debug_information: bool,
    gpu_based_validation: bool,
}

#[cfg(not(target_os = "emscripten"))]
fn base_flags(diagnostic: bool) -> wgpu::InstanceFlags {
    if diagnostic {
        wgpu::InstanceFlags::debugging().difference(wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL)
    } else {
        wgpu::InstanceFlags::empty()
    }
}

pub fn create(diagnostic: bool) -> Result<(Renderer, Info)> {
    create_sized(diagnostic, (853, 480))
}

#[cfg(target_os = "emscripten")]
pub(super) fn create_sized(_diagnostic: bool, size: (u32, u32)) -> Result<(Renderer, Info)> {
    let gl = crate::web_app::shared_gl().context("WebGL2 context not yet initialized for UI")?;
    let renderer = glow_backend::GlowRenderBackend::new(gl, size)
        .context("Create WebGL2 gameplay HUD graphics")?;
    let info = Info {
        adapter: "WebGL2".to_owned(),
        backend: "GlowWebGL2".to_owned(),
        driver: "Browser".to_owned(),
        flags: "WebGL2".to_owned(),
        native_api_validation: false,
        debug_information: false,
        gpu_based_validation: false,
    };
    Ok((renderer, info))
}

#[cfg(not(target_os = "emscripten"))]
pub(super) fn create_sized(diagnostic: bool, size: (u32, u32)) -> Result<(Renderer, Info)> {
    // Match Ruffle's indirect-validation exclusion: it does not issue indirect
    // draws, and that validation requires a device feature Ruffle may not use.
    let flags = base_flags(diagnostic)
        .with_env()
        .difference(wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL);
    let defaults: &[wgpu::Backends] = if cfg!(windows) {
        &[wgpu::Backends::DX12, wgpu::Backends::VULKAN]
    } else {
        &[wgpu::Backends::PRIMARY]
    };
    let configured = wgpu::Backends::from_env().map(|backend| [backend]);
    let mut selected = None;
    let mut failures = Vec::new();
    for &backends in configured.as_ref().map_or(defaults, |choices| &choices[..]) {
        log::info!(target: "blotworx_phase", "Opening UI graphics backend {backends:?}");
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends,
            flags,
            backend_options: Default::default(),
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        match pollster::block_on(ruffle_render_wgpu::backend::request_adapter_and_device(
            backends,
            &instance,
            None,
            wgpu::PowerPreference::HighPerformance,
        )) {
            Ok((adapter, device, queue)) => {
                selected = Some((instance, adapter, device, queue));
                break;
            }
            Err(error) => failures.push(format!("{backends:?}: {error}")),
        }
    }
    let (instance, adapter, device, queue) =
        selected.with_context(|| format!("UI graphics device: {}", failures.join("; ")))?;
    let adapter_info = adapter.get_info();
    log::info!(target: "blotworx_phase", "UI graphics ready on {:?} {}", adapter_info.backend, adapter_info.name);
    let info = Info {
        adapter: adapter_info.name,
        backend: format!("{:?}", adapter_info.backend),
        driver: adapter_info.driver,
        flags: format!("{flags:?}"),
        native_api_validation: flags.contains(wgpu::InstanceFlags::VALIDATION),
        debug_information: flags.contains(wgpu::InstanceFlags::DEBUG),
        gpu_based_validation: flags.contains(wgpu::InstanceFlags::GPU_BASED_VALIDATION),
    };
    let descriptors = ruffle_render_wgpu::descriptors::Descriptors::new(instance, adapter, device, queue);
    let target = ruffle_render_wgpu::target::TextureTarget::new(&descriptors.device, size)
        .map_err(|error| anyhow::anyhow!("HUD target: {error}"))?;
    let renderer = Renderer::new(Arc::new(descriptors), target)
        .map_err(|error| anyhow::anyhow!("HUD renderer: {error}"))
        .context("Create production gameplay HUD graphics")?;
    Ok((renderer, info))
}

#[cfg(not(target_os = "emscripten"))]
pub(super) fn capture_color_image(renderer: &Renderer) -> Result<egui::ColorImage> {
    let target = renderer.target();
    let info = target.buffer.as_ref().context("HUD frame unavailable")?;
    let (buffer, dimensions) = info.buffer.inner();
    Ok(ruffle_render_wgpu::utils::capture_image(
        renderer.device(),
        buffer,
        dimensions,
        None,
        |rgba, stride| {
            let width = target.size.width as usize;
            let height = target.size.height as usize;
            let mut pixels = vec![egui::Color32::TRANSPARENT; width * height];
            let row_bytes = width * 4;
            let bytes: &mut [u8] = bytemuck::cast_slice_mut(&mut pixels);
            for (output, input) in bytes
                .chunks_exact_mut(row_bytes)
                .zip(rgba.chunks_exact(stride as usize))
            {
                output.copy_from_slice(&input[..row_bytes]);
            }
            egui::ColorImage::new([width, height], pixels)
        },
    ))
}

#[cfg(target_os = "emscripten")]
pub(super) fn capture_color_image(renderer: &Renderer) -> Result<egui::ColorImage> {
    renderer.capture_color_image()
}

pub(super) fn capture_frame(renderer: &Renderer) -> Option<image::RgbaImage> {
    renderer.capture_frame()
}

#[cfg(all(test, not(target_os = "emscripten")))]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires hardware graphics adapter"]
    fn production_keeps_wgpu_resource_validation() -> Result<()> {
        let (renderer, info) = create(false)?;
        let device = renderer.device();
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let _invalid = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Intentional invalid HUD validation fixture"),
            size: 4,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::VERTEX,
            mapped_at_creation: false,
        });
        let error = pollster::block_on(scope.pop())
            .context("wgpu accepted an invalid mapped vertex-buffer usage")?;
        anyhow::ensure!(
            matches!(error, wgpu::Error::Validation { .. }),
            "Expected logical API validation error: {error}"
        );
        std::fs::write(
            "target/hud-production-resource-validation.json",
            serde_json::to_vec_pretty(&serde_json::json!({
                "graphics": info,
                "invalid_buffer_rejected": true,
                "error": error.to_string()
            }))?,
        )?;
        Ok(())
    }
    #[test]
    fn production_does_not_inherit_cargo_driver_debugging() {
        assert!(base_flags(false).is_empty());
    }
    #[test]
    fn diagnostic_layers_are_explicit_and_indirect_validation_stays_excluded() {
        let flags = base_flags(true);
        assert!(flags.contains(wgpu::InstanceFlags::DEBUG | wgpu::InstanceFlags::VALIDATION));
        assert!(!flags.intersects(
            wgpu::InstanceFlags::GPU_BASED_VALIDATION | wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL
        ));
    }
}
