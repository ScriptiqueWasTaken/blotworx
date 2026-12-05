//! PC EM2 startup bootstrap. Does not substitute an EM1 world or scripts.
#[cfg(target_os = "emscripten")]
use crate::web_app::eframe;
use anyhow::{Context, Result, ensure};
use std::{collections::{HashMap, HashSet}, path::Path, sync::{Arc, mpsc}};
use crate::render_support::{scene, viewport3d::{self, GpuDrawCommand, Viewport3DState}};
use epic_mickey_lib_rs::{packfile::VirtualFile,scene_file::SceneFile};
use super::em2_level_manager::PreparedResource;

fn archive_path(root: &Path, stem: &str) -> Result<std::path::PathBuf> {
    let name = format!("{stem}.pak");
    std::fs::read_dir(root.join("packfiles"))?.filter_map(Result::ok)
        .find(|e|e.file_name().to_string_lossy().eq_ignore_ascii_case(&name))
        .map(|e|e.path()).with_context(||format!("Missing EM2 archive {name}"))
}
fn safe_stem(path: &str) -> Result<&str> {
    ensure!(!path.contains(':') && !path.split(['/', '\\']).any(|s|s==".."), "Unsafe EM2 resource path");
    Path::new(path).file_stem().and_then(|s|s.to_str()).context("Missing EM2 resource name")
}
type StreamPreparation = (u64, mpsc::Receiver<Result<PreparedStream>>);
struct PreparedStream {
    reports: Vec<PreparedResource>,
    banks: Vec<(String, super::em2_audio::PreparedBank, super::em2_audio_player::PreparedBank)>,
    active_scenes: HashSet<String>,
    admitted_archives: Vec<String>,
    scene: Option<PreparedScene>,
}

struct PreparedScene {
    sources: Vec<SceneFile>,
    names: Vec<String>,
    files: Vec<VirtualFile>,
    graph: super::em2_children::Graph,
    entities: super::scene_event_runtime::SceneEntities,
    cameras: super::gamebryo_camera::State,
    children: super::em2_child_pose::State,
    actors: Vec<AnimatedActor>,
    draws: SceneDrawBatch,
    last_identity: u32,
}
fn scene_key(path:&str) -> String { path.replace('\\',"/").to_ascii_lowercase() }
fn scene_member(resource:&str) -> Option<String> {
    scene_key(resource).strip_suffix(".gsa").map(|stem|format!("{stem}.bin"))
}

fn prepare_stream_resources(root: &Path, language: &str, request:super::em2_level_manager::StreamRequest,
    resident:HashSet<String>, last_identity:u32, settings:Arc<std::collections::BTreeMap<String,String>>,
    camera_targets:Vec<String>) -> Result<PreparedStream> {
    let active_scenes:HashSet<_>=request.active.iter().filter_map(|resource|scene_member(&resource.path)).collect();
    let mut archives = HashMap::new();
    let mut scenes=HashMap::new();
    let mut reports=Vec::with_capacity(request.incoming.len());
    let mut banks=Vec::new();
    for resource in request.incoming {
        let path = resource.path;
        let extension = Path::new(&path).extension().and_then(|name| name.to_str())
            .map(str::to_ascii_lowercase);
        let mut report = PreparedResource {path: path.clone(), archive_members: 0, scene_entities: None, bank_objects: None};
        match extension.as_deref() {
            Some("gsa" | "asl") => {
                let archive = archive_path(root, safe_stem(&path)?)?;
                if !archives.contains_key(&archive) {
                    archives.insert(archive.clone(), crate::pack_io::index(&archive)?);
                }
                let members = &archives[&archive];
                report.archive_members = members.len();
                if extension.as_deref() == Some("gsa") {
                    let name = scene_member(&path).unwrap();
                    let member = members.iter().find(|entry| scene_key(&entry.path)==name)
                        .with_context(|| format!("Missing streamed scene {name} in {}", archive.display()))?;
                    let scene = super::scene_loading::parse_scene(&name, &member.read(&archive)?)?;
                    report.scene_entities = Some(scene.scene.len());
                    scenes.insert(name,scene);
                }
            }
            Some("bnk") => {
                use super::audio_bank_framing::{Bank, Format};
                let file = super::em2_audio::resolve_bank_path(root, language, &path)?;
                let bytes = std::fs::read(&file)?;
                let raw = Bank::parse(&bytes, Format::Pc72)?;
                let playback = super::em2_audio_player::PreparedBank::parse(&file, &raw)?;
                let catalog = super::em2_audio::PreparedBank::parse(&path, file, bytes.len(), &raw)?;
                report.bank_objects = Some(raw.objects.len());
                banks.push((path, catalog, playback));
            }
            _ => anyhow::bail!("Unsupported streamed resource {path}"),
        }
        reports.push(report);
    }
    let mut names=Vec::new();
    for path in request.active.iter().filter_map(|resource|scene_member(&resource.path)) {
        if !resident.contains(&path) && !names.contains(&path) { names.push(path); }
    }
    let scene=if names.is_empty() { None } else {
        let mut seen=HashSet::new();
        let mut files=Vec::new();
        let mut split=super::streamed_animation_resources::Catalog::default();
        let extensions=[".asl",".gsa"];
        let stems=extensions.into_iter().flat_map(|suffix|
            request.active.iter().filter(move |resource|scene_key(&resource.path).ends_with(suffix)))
            .map(|resource| safe_stem(&resource.path));
        let mut loaded=HashSet::new();
        for stem in stems.chain([Ok("globalscripts"),Ok("_Dynamic"),Ok("default_mickey_costume"),Ok("default_oswald_costume")]) {
            let stem=stem?;
            if !loaded.insert(stem.to_ascii_lowercase()) { continue; }
            let path=archive_path(root,stem)?;
            split.mount(&path)?;
            for file in crate::pack_io::read(std::fs::read(path)?)?.pak.files {
                if seen.insert(scene_key(&file.path)) { files.push(file); }
            }
        }
        let chunk=root.join("animations.chf");
        if chunk.is_file() { split.mount_chunks(&chunk)?; }
        let split=Arc::new(split);
        let mut sources=Vec::with_capacity(names.len());
        for name in &names {
            let mut scene=match scenes.remove(name) {
                Some(scene)=>scene,
                None=>{
                    let file=files.iter().find(|file|scene_key(&file.path)==*name)
                        .with_context(||format!("Active scene missing from admitted archives: {name}"))?;
                    super::scene_loading::parse_scene(name,&file.data)?
                }
            };
            super::player_source::unplace_pc_player_copies(&mut scene);
            sources.push(scene);
        }
        let graph=super::em2_children::expand_after(&mut sources,&mut names,&files,last_identity)?;
        let last_identity=last_identity.max(super::em2_children::maximum_scene_identity(&sources));
        let entities=super::scene_event_runtime::SceneEntities::decode(&sources,&names)?;
        let mut cameras=entities.prepare_cameras(&files,camera_targets);
        let mut children=super::em2_child_pose::State::load(&graph,&sources,&files,&settings);
        let mut actors=Vec::new(); let mut actor_indices=HashMap::new();
        for (index,source) in sources.iter().enumerate() {
            for entity in source.objects.iter().filter(|entity|source.scene.contains(&entity.link_id)) {
                let components=scene::get_effective_components(entity,&source.objects);
                if !components.iter().any(|c|c.class_name=="AnimationComponent") { continue; }
                let id=entity.link_id.to_u32();
                let mut actor=AnimatedActor::load(index,id,&entity.name,&components,&files);
                if let Some(character)=actor.playback.as_mut() { character.set_split_catalog(split.clone()); }
                actor_indices.insert((index,id),actors.len());
                actors.push(actor);
            }
        }
        let mut draws=prepare_scene_draws(root,&sources,&names,&files,"",&mut actors,&actor_indices,
            SceneDrawOwners::Incoming(&entities.source_owners,&mut cameras))?;
        children.bind_draws(&draws.draw_sources);
        for actor in &mut actors { actor.apply(&mut draws.draws); }
        // Render assets already have owners in the draw batch. Keep only data
        // collision, scripts, and runtime particle material preparation need.
        files.retain(|file| {
            let path=scene_key(&file.path);
            path.ends_with(".hkx")||path.ends_with(".nif")||path.ends_with(".lua")||path.ends_with(".bsq")||path.ends_with(".igcx")||path.ends_with(".dds")||path.ends_with(".tga")
        });
        Some(PreparedScene {sources,names,files,graph,entities,cameras,children,actors,draws,last_identity})
    };
    let mut admitted_archives = request.active.iter()
        .filter(|resource| [".gsa", ".asl"].iter().any(|suffix| scene_key(&resource.path).ends_with(suffix)))
        .map(|resource| safe_stem(&resource.path).map(|stem| format!("{stem}.pak")))
        .collect::<Result<Vec<_>>>()?;
    admitted_archives.sort_unstable();
    admitted_archives.dedup();
    Ok(PreparedStream { reports,banks,active_scenes,admitted_archives,scene })
}

// Native LightManager::AttachBakedLighting resolves decimal placed entity IDs
// under the .nlf root, then walks NiIntegersExtraData child slots in the model.
// SourceName is descriptive: many distinct props all have the same mesh name.
type LightingMeshes = HashMap<Vec<u32>, Vec<u8>>;
#[derive(Default)]
struct BakedLighting {
    scenes: HashMap<String, HashMap<u32, LightingMeshes>>,
    applied: usize,
    rejected: usize,
}
impl BakedLighting {
    fn load_level(&mut self, files: &[VirtualFile]) -> (usize, usize) {
        use epic_mickey_lib_rs::nif_file::{NifFile, NiObject};
        let (mut lit_files, mut meshes) = (0, 0);
        for file in files {
            let path = file.path.replace('\\', "/").to_ascii_lowercase();
            let Some((scene, _)) = path.strip_suffix(".lit").and_then(|path| path.rsplit_once(".nlf.")) else { continue };
            let Ok(nif) = NifFile::load_bytes(&file.data) else {
                self.rejected += 1;
                continue;
            };
            lit_files += 1;
            let entities = self.scenes.entry(scene.to_owned()).or_default();
            for root in nif.roots.iter().flatten().filter_map(|&id| nif.blocks.get(id as usize)) {
                for owner in root.children().iter().flatten().filter_map(|&id| nif.blocks.get(id as usize)) {
                    let Ok(id) = owner.name().parse::<u32>() else { continue };
                    let streams = entities.entry(id).or_default();
                    for mesh in owner.children().iter().flatten().filter_map(|&id| nif.blocks.get(id as usize)) {
                        let NiObject::NiMesh(mesh) = mesh else { continue };
                        let child_path = mesh.base.base.base.extra_data_links.iter().flatten()
                            .filter_map(|&link| nif.blocks.get(link as usize))
                            .find_map(|extra| Self::child_path(extra, nif.source_is_little_endian));
                        let stream = mesh.stream_refs.iter()
                            .find(|stream| stream.semantics.len() == 1 && stream.semantics[0].name == "COLOR" && stream.semantics[0].index == 0)
                            .and_then(|stream| nif.blocks.get(stream.stream_link as usize));
                        let (Some(child_path), Some(NiObject::NiDataStream(stream))) = (child_path, stream) else {
                            self.rejected += 1;
                            continue;
                        };
                        // F_NORMUINT8_4, the PC baked COLOR0 layout. Keep the
                        // original lanes and normalize only when uploading.
                        if stream.component_formats != [0x00040110] || stream.buffer.len() % 4 != 0 {
                            self.rejected += 1;
                            continue;
                        }
                        streams.insert(child_path, stream.buffer.clone());
                        meshes += 1;
                    }
                }
            }
        }
        (lit_files, meshes)
    }
    fn child_path(extra: &epic_mickey_lib_rs::nif_file::NiObject, little_endian: bool) -> Option<Vec<u32>> {
        use epic_mickey_lib_rs::nif_file::NiObject;
        let NiObject::Unknown(raw) = extra else { return None };
        if raw.type_name != "NiIntegersExtraData" { return None; }
        let read = |bytes: &[u8]| {
            let word = bytes.try_into().unwrap();
            if little_endian { u32::from_le_bytes(word) } else { u32::from_be_bytes(word) }
        };
        let count = read(raw.raw_data.get(4..8)?);
        let path = raw.raw_data.get(8..)?;
        (path.len() % 4 == 0 && path.len() / 4 == count as usize)
            .then(|| path.chunks_exact(4).map(read).collect())
    }
    fn model_paths(nif: &epic_mickey_lib_rs::nif_file::NifFile) -> HashMap<usize, Vec<u32>> {
        use epic_mickey_lib_rs::nif_file::NiObject;
        let mut paths = HashMap::new();
        let mut visited = HashSet::new();
        let Some(&root) = nif.roots.iter().flatten().next() else { return paths };
        let mut pending = vec![(root, Vec::new())];
        while let Some((id, path)) = pending.pop() {
            if !visited.insert(id) { continue; }
            let Some(block) = nif.blocks.get(id as usize) else { continue };
            if matches!(block, NiObject::NiMesh(_)) {
                paths.insert(id as usize, path);
                continue;
            }
            for (index, child) in block.children().iter().enumerate().rev() {
                if let Some(child) = child {
                    let mut p = path.clone();
                    p.push(index as u32);
                    pending.push((*child, p));
                }
            }
        }
        paths
    }
    fn apply(&mut self, mesh: &scene::CachedNifMesh, scene: &str, owner: u32, child_path: &[u32]) -> Option<Arc<Vec<f32>>> {
        let colors = self.scenes.get(scene)?.get(&owner)?.get(child_path)?;
        let source = mesh.colour_indices.as_ref().or(mesh.source_indices.as_ref())?;
        if mesh.colour_count.is_none() || source.len() != mesh.v_data.len() / 12
            || source.iter().any(|&index| index as usize >= colors.len() / 4) {
            self.rejected += 1;
            return None;
        }
        let mut vertices = (*mesh.v_data).clone();
        for (row, &index) in vertices.chunks_exact_mut(12).zip(source) {
            let offset = index as usize * 4;
            for (value, &sample) in row[8..12].iter_mut().zip(&colors[offset..offset + 4]) {
                *value = f32::from(sample) / 255.0;
            }
        }
        self.applied += 1;
        Some(Arc::new(vertices))
    }
}

pub(super) fn is_install(root: &Path) -> bool {
    if cfg!(target_os = "emscripten") {
        root.join("packfiles").is_dir()
            && root.join("packfiles/levels.pak").is_file()
            && !root.join("HUDElements/Flash/cooked/startscreen.gfx").is_file()
    } else {
        root.join("DEM2.exe").is_file() && root.join("packfiles").is_dir()
    }
}
pub(super) fn run(options: super::Options, root: &Path) -> Result<()> {
    let (tx, rx) = mpsc::channel();
    if options.inspect.is_some() {
        build(options, root, tx, None)?;
        return Ok(());
    }
    let wants_capture = options.capture.is_some();
    let root = root.to_owned();
    eframe::run_native(
        "Blotworx Engine - EM2 (F6: shared-controller playtest)",
        eframe::NativeOptions {
            depth_buffer: 24,
            viewport: egui::ViewportBuilder::default().with_inner_size([1280., 800.]),
            // BLOTWORX_VSYNC=0 draws as fast as the GPU allows instead of at the monitor's refresh rate
            glow_options: egui_glow::GlowConfiguration {
                #[cfg(not(target_arch = "wasm32"))]
                vsync: std::env::var("BLOTWORX_VSYNC").map_or(true,|v|v!="0"),
                ..Default::default()
            },
            ..Default::default()
        },
        Box::new(move |cc| Ok(start_app(&cc.egui_ctx, options, root, tx))),
    ).map_err(|e| anyhow::anyhow!(e.to_string()))?;
    if wants_capture { rx.try_recv().context("EM2 capture interrupted")??; }
    Ok(())
}

pub(super) fn start_app(
    context: &egui::Context, options: super::Options, root: std::path::PathBuf,
    errors: mpsc::Sender<Result<()>>,
) -> Box<dyn eframe::App> {
    let wants_capture = options.capture.is_some();
    let pending = begin_scene_load(context, &root, options.clone(), errors.clone(), None);
    Box::new(Startup { pending: Some(pending), scene: None, movie: None,
        pause: Default::default(),
        #[cfg(feature = "blotworx-ui-render")]
        pc_hud: None,
        error: None, wants_capture, startup_errors: errors, root, options })
}

struct SceneRestore {
    kind: SceneArrival,
    previous_ticks: u64,
}

enum SceneArrival {
    Checkpoint(super::em2_checkpoint::Restore),
    Level { globals: super::em2_global_state::State, progress: super::scene_event_runtime::LevelProgress },
}

type PendingScene = (super::loading_screen::Screen, mpsc::Receiver<Result<Bootstrap>>);

fn begin_scene_load(
    context: &egui::Context, root: &Path, options: super::Options,
    errors: mpsc::Sender<Result<()>>, restore: Option<SceneRestore>,
) -> PendingScene {
    let screen = super::loading_screen::Screen::em2(context, root);
    let (send, pending) = mpsc::channel();
    let context = context.clone();
    let root = root.to_owned();
    #[cfg(target_os = "emscripten")]
    {
        let result = build(options, &root, errors, restore)
            .and_then(|scene| scene.context("EM2 startup produced no scene"));
        let _ = send.send(result);
        context.request_repaint();
    }
    #[cfg(not(target_os = "emscripten"))]
    std::thread::spawn(move || {
        let result = build(options, &root, errors, restore)
            .and_then(|scene| scene.context("EM2 startup produced no scene"));
        let _ = send.send(result);
        context.request_repaint();
    });
    (screen, pending)
}

pub(super) struct LevelChoice {
    pub name: String,
    pub starts: Vec<(String, String)>,
}

struct LevelArchive {
    levels: Vec<(String, super::compiled_level::Level)>,
}

impl LevelArchive {
    fn read(root: &Path) -> Result<Self> {
        let archive = archive_path(root, "levels")?;
        let mut file = std::fs::File::open(&archive)?;
        let mut levels = Vec::new();
        for member in crate::pack_io::index(&archive)? {
            let path = member.path.replace('\\', "/");
            let lower = path.to_ascii_lowercase();
            if !lower.starts_with("levels/") || !lower.ends_with(".lvlc") { continue; }
            let name = safe_stem(&path)?.to_owned();
            match member.read_from(&mut file).and_then(|data| super::compiled_level::Level::parse(&data)) {
                Ok(level) => levels.push((name, level)),
                Err(error) => log::warn!("Skipping EM2 level {name}: {error:#}"),
            }
        }
        Ok(Self { levels })
    }

    fn resolve_zone<'a>(&'a self, level: &'a super::compiled_level::Level, name: &str)
        -> Option<&'a super::compiled_level::Zone>
    {
        level.zones.iter().find(|zone| zone.name.eq_ignore_ascii_case(name))
            .or_else(|| self.levels.iter().flat_map(|(_, level)| &level.zones)
                .find(|zone| zone.name.eq_ignore_ascii_case(name)))
    }
}

fn startup_links(state: &super::compiled_level::State) -> impl Iterator<Item = &super::compiled_level::Link> {
    let has_load = state.links.iter().any(|link| link.kind == 1);
    state.links.iter().filter(move |link| if has_load { link.kind == 1 } else { link.kind == 2 || link.kind == 3 })
}

pub(super) fn level_catalog(root: &Path) -> Result<Vec<LevelChoice>> {
    let archive = LevelArchive::read(root)?;
    let mut levels = Vec::new();
    for (name, level) in &archive.levels {
        let starts: Vec<_> = level.states.iter().filter(|state| {
            !state.links.is_empty()
                && state.links.iter().all(|link| archive.resolve_zone(level, &link.zone).is_some())
                && startup_links(state).any(|link| {
                    archive.resolve_zone(level, &link.zone).is_some_and(|zone|
                        zone.files.iter().any(|file| file.path.to_ascii_lowercase().ends_with(".gsa")))
                })
        }).map(|state| {
            let state = state.name.rsplit('.').next().unwrap_or(&state.name);
            (state.to_string(), format!("{name}.{state}"))
        }).collect();
        if !starts.is_empty() {
            levels.push(LevelChoice { name: name.clone(), starts });
        }
    }
    ensure!(!levels.is_empty(), "No playable level starts found in levels.pak");
    levels.sort_by_cached_key(|level| level.name.to_ascii_lowercase());
    Ok(levels)
}

pub(super) fn menu_art(context: &egui::Context, root: &Path) -> Result<egui::TextureHandle> {
    ui_texture(context, root, "UIMainMenu", "background_main_tex.nif")
}

fn ui_texture(context: &egui::Context, root: &Path, pack: &str, filename: &str) -> Result<egui::TextureHandle> {
    let archive = archive_path(root, pack)?;
    let member = crate::pack_io::index(&archive)?.into_iter().find(|member|
        member.path.rsplit('/').next().is_some_and(|name| name.eq_ignore_ascii_case(filename))
    ).with_context(|| format!("Missing {filename} in {pack}.pak"))?;
    let bytes = member.read(&archive)?;
    let image = crate::blotworx::launcher::decode_menu_art(&bytes)?;
    Ok(context.load_texture(filename, image, egui::TextureOptions::LINEAR))
}

struct Startup {
    pending: Option<PendingScene>,
    scene: Option<Bootstrap>,
    movie: Option<super::movie::Player>,
    pause: super::launcher::PauseMenu,
    #[cfg(feature = "blotworx-ui-render")]
    pc_hud: Option<super::ui_movie::PcStage>,
    error: Option<String>,
    wants_capture: bool,
    startup_errors: mpsc::Sender<Result<()>>,
    root: std::path::PathBuf,
    options: super::Options,
}

impl eframe::App for Startup {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let restore = if self.pending.is_none() && self.movie.is_none() { self.scene.as_mut().and_then(|scene| {
            let events = scene.scene_events.as_mut()?;
            if let Some((destination, progress)) = events.take_level_change() {
                Some((destination, SceneArrival::Level { globals: scene.global_state.clone(), progress }))
            } else {
                events.take_checkpoint_restore().map(|checkpoint| (checkpoint.snapshot.state.clone(), SceneArrival::Checkpoint(checkpoint)))
            }
        }) } else { None };
        if let Some((destination, kind)) = restore {
            let scene = self.scene.as_mut().unwrap();
            let mut options = self.options.clone();
            options.level = destination;
            options.shared_playtest = scene.playtest.is_some();
            options.debug = scene.collision_debug;
            let previous_ticks = scene.previous_ticks + scene.ticks;
            if let Some(audio) = &scene.audio_player { audio.set_paused(true); }
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::CursorGrab(egui::CursorGrab::None));
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::CursorVisible(true));
            self.pending = Some(begin_scene_load(
                ui.ctx(), &self.root, options, self.startup_errors.clone(),
                Some(SceneRestore { kind, previous_ticks }),
            ));
        }
        if let Some((screen, receiver)) = &mut self.pending {
            if !screen.ready_to_dismiss() {
                screen.paint(ui);
                return;
            }
            let result = match receiver.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => {
                    screen.paint(ui);
                    if !self.wants_capture {
                        super::loading_screen::report_button(ui.ctx(), None, None, Some(screen.elapsed()));
                    }
                    return;
                }
                Err(mpsc::TryRecvError::Disconnected) => Err(anyhow::anyhow!("EM2 startup worker stopped")),
            };
            self.pending = None;
            match result {
                Ok(mut scene) => {
                    if let Some(mut previous) = self.scene.take() {
                        previous.on_exit(frame.gl().map(Arc::as_ref));
                        viewport3d::clear_gpu_cache();
                    }
                    self.pause = Default::default();
                    #[cfg(feature = "blotworx-ui-render")]
                    { self.pc_hud = None; }
                    if let Some(animation) = scene.prepared_texture_animation.take() { super::em2_tex_anim::replace(animation); }
                    if !self.wants_capture {
                        scene.usable_buttons = [
                            ui_texture(ui.ctx(), &scene.movie_root, "UIControllerButton", "button_a_pcr_tex.nif").ok(),
                            ui_texture(ui.ctx(), &scene.movie_root, "UIControllerButton", "button_a_xbox_tex.nif").ok(),
                        ];
                    }
                    scene.aim_reticle = ui_texture(ui.ctx(), &scene.movie_root, "UIhud", "cursor_generic_mickey_tex.nif")
                        .map_err(|error| log::warn!("EM2 aim reticle: {error:#}")).ok();
                    #[cfg(feature = "blotworx-ui-render")]
                    match super::ui_movie::PcStage::load(&scene.movie_root, "UIhud.pak", "ui/flash/hud/hud.gfx") {
                        Ok(hud) => self.pc_hud = Some(hud),
                        Err(error) => log::warn!("EM2 HUD movie: {error:#}"),
                    }
                    scene.last_frame = std::time::Instant::now();
                    self.scene = Some(scene);
                }
                Err(error) if self.wants_capture => {
                    let _ = self.startup_errors.send(Err(error));
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
                Err(error) if self.scene.is_some() => {
                    let previous = self.scene.as_mut().unwrap();
                    previous.report["level_transition_error"] = serde_json::json!(format!("{error:#}"));
                    previous.last_frame = std::time::Instant::now();
                    previous.mouse_applied = None;
                    if let Some(audio) = &previous.audio_player { audio.set_paused(previous.world_paused); }
                    log::error!("EM2 level transition: {error:#}");
                }
                Err(error) => self.error = Some(format!("{error:#}")),
            }
        }
        if let Some(scene) = &mut self.scene {
            scene.update(ui, &mut self.movie, &mut self.pause,
                #[cfg(feature = "blotworx-ui-render")]
                &mut self.pc_hud,
            );
        } else if let Some(error) = &self.error {
            ui.heading("Couldn’t load Epic Mickey 2");
            ui.label(error);
            if super::launcher::is_hosted(ui.ctx()) {
                if ui.button("Back to level select").clicked() { super::launcher::open_em2_levels(ui.ctx()); }
            }
            super::loading_screen::report_button(ui.ctx(), None, Some(error), None);
        }
    }

    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        if let Some(scene) = &mut self.scene { scene.on_exit(gl); }
    }
}

fn build(
    options: super::Options, root: &Path, tx: mpsc::Sender<Result<()>>,
    restore: Option<SceneRestore>,
) -> Result<Option<Bootstrap>> {
    let mut settings=std::collections::BTreeMap::new();let mut audio_language=None;
    for (name,command) in [("ConfigFiles.ini",false),("cmdline.txt",true)] {
        let path=root.join(name);if !path.is_file(){continue;}
        let text=std::fs::read_to_string(path)?;
        settings.extend(crate::render_support::game_config::runtime_settings(&text,command));
        if let Some(language)=crate::render_support::game_config::setting_value(&text,"DefaultAudioLanguage",command){audio_language=Some(language);}
    }
    let settings = Arc::new(settings);
    let movie_language=audio_language.context("EM2 ConfigFiles.ini must supply DefaultAudioLanguage")?;
    let movie_skip_seconds=settings.get("UI_SkipMovie_SkipButtonHoldTime")
        .map(|value|super::config_value::decimal_float(value).map_err(anyhow::Error::msg)).transpose()?.or(Some(3.));
    let movie_root=root.to_owned();let cursor_settings=super::em2_cursor_camera::Settings::load(root);let capture_movie_frame=options.capture_movie_frame;
    let levels = LevelArchive::read(root)?;
    // `--level Level.state` (e.g. MeanStreet_South.visit2) picks the EM2 level and state to start in
    // (EM2 Studio playtests); otherwise the authored new-game start, Yen Sid's Lab HouseStart.
    let requested=options.level.trim();
    let (level_name,state_name)=match requested.split_once('.') {
        Some((l,s)) if !l.contains(['/','\\']) && !s.eq_ignore_ascii_case("level") => (l.to_string(),Some(s.to_string())),
        _ if !requested.is_empty() && !requested.contains(['/','\\','.']) => (requested.to_string(),None),
        _ => ("YensidsLab".to_string(),Some("HouseStart".to_string())),
    };
    let (_, source_level) = levels.levels.iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(&level_name))
        .with_context(|| format!("Level descriptor levels/{level_name}.lvlc is absent"))?;
    let mut graph = source_level.clone();
    let mut known: HashSet<_> = graph.zones.iter().map(|zone| zone.name.to_ascii_lowercase()).collect();
    for link in graph.states.iter().flat_map(|state| &state.links) {
        if known.insert(link.zone.to_ascii_lowercase()) {
            if let Some(zone) = levels.resolve_zone(source_level, &link.zone) {
                graph.zones.push(zone.clone());
            }
        }
    }
    let level = Arc::new(graph);
    let state_index=match &state_name {
        Some(s)=>level.states.iter().position(|x|x.name.eq_ignore_ascii_case(&format!("{level_name}.{s}"))||x.name.eq_ignore_ascii_case(s)||x.name.rsplit('.').next().is_some_and(|n|n.eq_ignore_ascii_case(s))).with_context(||format!("{level_name} has no state {s}"))?,
        None=>level.states.iter().position(|x|x.links.iter().any(|l|l.kind==1)).unwrap_or(0),
    };
    let state=level.states.get(state_index).with_context(||format!("{level_name} has no startup states"))?;
    let mut scene_resources=Vec::new(); let mut asset_resources=Vec::new(); let mut bank_resources=Vec::new();
    for link in startup_links(state) {
        let zone=level.zones.iter().find(|z|z.name.eq_ignore_ascii_case(&link.zone)).with_context(||format!("Unknown startup zone {}",link.zone))?;
        for file in &zone.files {
            if file.path.to_ascii_lowercase().ends_with(".gsa") { scene_resources.push(file.path.clone()); }
            if file.path.to_ascii_lowercase().ends_with(".asl") { asset_resources.push(file.path.clone()); }
            if file.path.to_ascii_lowercase().ends_with(".bnk") { bank_resources.push(file.path.clone()); }
        }
    }
    ensure!(!scene_resources.is_empty(), "{level_name} / {} has no startup scenes", state.name);
    let mut files: Vec<VirtualFile>=Vec::new(); let mut seen=HashSet::new(); let mut scenes=Vec::new();
    // ASL archives carry shared models/textures omitted from individual scene
    // packs. Publish this catalog before resolving any scene references.
    let mut split_catalog=super::streamed_animation_resources::Catalog::default();
    let mut loaded_archives=HashSet::new(); let mut scene_names=Vec::new();
    for resource in asset_resources.iter().chain(scene_resources.iter()) {
        let archive = archive_path(root, safe_stem(resource)?)?;
        if loaded_archives.insert(archive.clone()) {
            split_catalog.mount(&archive)?;
            let pack = crate::pack_io::read(std::fs::read(&archive)?)?;
            for file in pack.pak.files {
                if seen.insert(file.path.to_ascii_lowercase()) { files.push(file); }
            }
        }
        if resource.to_ascii_lowercase().ends_with(".gsa") {
            let wanted = format!("{}.bin", &resource[..resource.len()-4]);
            if scene_names.iter().any(|name: &String| name.eq_ignore_ascii_case(&wanted)) { continue; }
            let source = files.iter().find(|file| file.path.eq_ignore_ascii_case(&wanted))
                .with_context(|| format!("Scene {wanted} missing from {}", archive.display()))?;
            scenes.push(super::scene_loading::parse_scene(&wanted, &source.data)?);
            scene_names.push(wanted);
        }
    }
    // Native PlayerManager creates the archetype from the dynamic palette;
    // CostumeManager mounts its selected model separately from scene packs.
    for stem in ["globalscripts","_Dynamic","default_mickey_costume","default_oswald_costume"] {
        let archive=archive_path(root,stem)?;
        split_catalog.mount(&archive)?;
        let pack=crate::pack_io::read(std::fs::read(&archive)?)?;
        for file in pack.pak.files {if seen.insert(file.path.to_ascii_lowercase()){files.push(file);}}
    }
    let chunk_archive=root.join("animations.chf");
    if chunk_archive.is_file(){split_catalog.mount_chunks(&chunk_archive)?;}
    let split_catalog=Arc::new(split_catalog);
    let spawn_archives = asset_resources.iter().chain(&scene_resources).map(|path| safe_stem(path.as_str()))
        .chain([Ok("globalscripts"), Ok("_Dynamic"), Ok("default_mickey_costume"), Ok("default_oswald_costume")])
        .map(|stem| stem.map(|name| format!("{name}.pak"))).collect::<Result<Vec<_>>>()?;
    let spawn_resources = super::resource_store::Store::new(root, &spawn_archives)?;
    let globals_archive=archive_path(root,"ApprenticeGlobal")?;
    let global_index = crate::pack_io::index(&globals_archive)?;
    let collectible_member = global_index.iter()
        .find(|member| member.path.eq_ignore_ascii_case("collectibles.clb"))
        .context("Missing EM2 collectible database")?;
    let items = super::em2_items::State::load(&collectible_member.read(&globals_archive)?)?;
    let global_member=global_index.into_iter()
        .find(|m|m.path.eq_ignore_ascii_case("apprentice/globalstate/ApprenticeGlobalState.bsq"))
        .context("Missing EM2 global state database")?;
    let mut global_state=super::em2_global_state::State::load(&global_member.read(&globals_archive)?)?;
    let checkpoint = restore.as_ref().and_then(|restore| match &restore.kind {
        SceneArrival::Checkpoint(checkpoint) => Some(checkpoint.snapshot.as_ref()),
        SceneArrival::Level { .. } => None,
    });
    if let Some(restore) = &restore {
        let previous = match &restore.kind {
            SceneArrival::Checkpoint(checkpoint) => &checkpoint.snapshot.globals,
            SceneArrival::Level { globals, .. } => globals,
        };
        global_state.clone_from(previous);
    }
    let dynamic=files.iter().find(|f|f.path.eq_ignore_ascii_case("palettes/_dynamic.bin")).context("Missing dynamic player palette")?;
    let palette=super::scene_loading::parse_scene(&dynamic.path,&dynamic.data)?;
    let mut replaced_players=Vec::new();
    for (source, path) in scenes.iter_mut().zip(&scene_names) {
        for (id, name) in super::player_source::unplace_pc_player_copies(source) {
            replaced_players.push(serde_json::json!({"scene":path,"id":id,"name":name}));
        }
    }
    // LVLC's shared Lab zone contains only the HouseStart PlayerStart pair.
    // These other states resume at markers used by the shipped tutorial's
    // portal/checkpoint scripts. The castle entrance marker is in Stream_1.
    let start_alias = match state.name.as_str() {
        "yensidslab.maproom" => Some("YS_MapCheckpointMarker"),
        "yensidslab.brushroom" => Some("YSL_BrushroomRespawn"),
        "yensidslab.observatory" => Some("YSL_MickeyHouseRespawn"),
        "yensidslab.mapoutro" => Some("MickeyGrabHatMarker"),
        "darkbeautycastle_v1.stream_1" => Some("DBC_CheckPointMarker_Entrance"),
        _ => None,
    };
    // DBC_Checkpoint_Save("entrance") names separate starts for both players.
    let companion_alias = if state.name == "darkbeautycastle_v1.stream_1" { Some("DBC_HallwayMickeyStart") } else { start_alias };
    let resolve_start = |slot: usize, alias: Option<&'static str>| {
        if checkpoint.is_some_and(|checkpoint| checkpoint.spawns[slot].is_some()) { return Ok(None); }
        alias.map(|alias| super::player_source::named_pc_start(&scenes, alias).map(|pose| (alias, pose))).transpose()
    };
    let authored_starts = [resolve_start(0, start_alias)?, resolve_start(1, companion_alias)?];
    let prepare_player = |palette: &epic_mickey_lib_rs::scene_file::SceneFile, slot: usize, control: i32| {
        let archetype = super::player_source::pc_archetype(slot as u32, control)
            .context("Invalid EM2 player control type")?;
        if let Some((checkpoint, spawn)) = checkpoint.and_then(|cp| cp.spawns[slot].map(|spawn| (cp, spawn))) {
            super::player_source::prepare_at(
                palette, archetype, slot as u32, checkpoint.request.markers[slot].clone(), spawn.transform(),
            )
        } else if let Some((alias, transform)) = authored_starts[slot].as_ref() {
            super::player_source::prepare_at(palette, archetype, slot as u32, (*alias).into(), transform.clone())
        } else {
            super::player_source::prepare(&scenes, palette, archetype, slot as u32)
        }
    };
    let player = prepare_player(&palette, 0, 0)?;
    let mut player_report=player.summary();
    let player_spawn=scene::get_entity_transform(player.entity(),&player.scene.objects).translation;
    let mut player_hull=None;
    match player.collision_hull(&files) {
        Ok((path,hull,support))=>{
            let min: [f32;3]=std::array::from_fn(|axis|hull.vertices.iter().map(|p|p[axis]).fold(f32::INFINITY,f32::min));
            let max: [f32;3]=std::array::from_fn(|axis|hull.vertices.iter().map(|p|p[axis]).fold(f32::NEG_INFINITY,f32::max));
            player_report["collision_hull"]=serde_json::json!({"resource":path,"vertices":hull.vertices.len(),"packed_vertices":support.packed_vertices.len(),
                "radius":hull.radius,"bounds_min":min,"bounds_max":max,"stored_center":support.stored_center,"simulation_active":false});
            player_hull=Some(hull);
        },
        Err(error)=>{player_report["collision_error"]=serde_json::json!(format!("{error:#}"));},
    }

    let player_name=player.entity().name.clone();
    let ear_settings = if settings.get("DynamicEars").is_some_and(|value| value.eq_ignore_ascii_case("false")) {
        None
    } else {
        Some(super::ears::Settings::load(&settings)?)
    };
    // EM2's own movement tuning, from the player's authored MickeyPlayerMotionControllerComponent
    // (EM1's values are only the starting point for anything the template doesn't set).
    let mut player_motion=super::physics::Motion::default();
    {
        let components=scene::get_effective_components(player.entity(),&player.scene.objects);
        let property=|name:&str|components.iter().flat_map(|c|&c.properties).find(|p|p.name==name).map(|p|&p.value);
        match super::authored_motion::apply(property,&mut player_motion) {
            Ok(())=>player_report["motion"]=serde_json::to_value(&player_motion).unwrap_or_default(),
            Err(error)=>{player_report["motion_error"]=serde_json::json!(format!("{error:#}"));player_motion=super::physics::Motion::default();},
        }
        // EM2 skid / 180 turn settings (MickeyPlayerMotionControllerComponent)
        // The entity only stores values that differ from the component defaults. Defaults: the
        // shared EM1/EM2 MickeyPlayerMotionController template (identical in all 192 EM1 examples,
        // and every value EM2 does store matches it).
        let defaults:Vec<(&str,serde_json::Value)>=[("SkidMaxInput",0.1),("SkidMinSpeed",0.4),("SkidTime",0.2),("SkidTimeToCheck",0.09999),
            ("The180MinInput",0.225),("The180MinSpeed",0.2),("The180TimeToCheck",0.16666),("The180Cosine",-0.6),("The180MinTimeBetween180s",0.09999),
            ("The180OrSkidMinTimeOnGround",0.09999),("The180Time",0.39999),("The180DecelRate",12.0)].into_iter().map(|(k,v)|(k,serde_json::json!(v))).collect();
        let with_defaults=|name:&str|property(name).or_else(||defaults.iter().find(|(k,_)|*k==name).map(|(_,v)|v));
        match super::locomotion_actions::Settings::load(with_defaults) {
            Ok(settings)=>{player_motion.em2_moves=Some(settings);},
            Err(error)=>{player_report["em2_moves_error"]=serde_json::json!(format!("{error:#}"));},
        }
        if let Some(v)=property("The180MinAllowedSpeed").and_then(|v|v.as_f64()) {player_motion.turn_min_allowed_speed=v as f32;}
        player_report["em2_moves"]=serde_json::to_value(&player_motion.em2_moves).unwrap_or_default();
        player_report["motion_properties"]=serde_json::json!(components.iter().filter(|c|c.class_name.contains("Motion")||c.class_name.contains("PlayerController"))
            .map(|c|serde_json::json!({"class":c.class_name,"properties":c.properties.iter().map(|p|(p.name.clone(),p.value.clone())).collect::<serde_json::Map<_,_>>()})).collect::<Vec<_>>());
    }
    // PC CreatePlayers (979fa0..97a197) creates the AI companion in
    // single-player mode before tutorial scripts can disable/recreate it.
    // Allocate from the growing palette so opaque entity/component IDs cannot
    // collide between the two independently authored archetypes.
    let companion = prepare_player(&player.scene, 1, 1)?;
    let mut companion_report=companion.summary();
    let companion_name=companion.entity().name.clone();
    companion_report["control_type"]=serde_json::json!(1);
    companion_report["role"]=serde_json::json!("AI companion; behavior and full lifecycle are not active");
    let mut actors_source=companion.scene;
    actors_source.scene.splice(0..0,player.scene.scene.iter().cloned());
    scenes.push(actors_source);scene_names.push(dynamic.path.clone());
    drop(player);
    let child_graph=super::em2_children::expand(&mut scenes,&mut scene_names,&files)?;
    let camera_trackers=super::em2_camera_tracking::prepare(&mut scenes,&mut scene_names,&child_graph.templates,[&player_name,&companion_name])?;
    let default_cameras=super::em2_camera_manager::prepare(&mut scenes,&mut scene_names,&child_graph.templates)?;
    let mut child_poses=super::em2_child_pose::State::load(&child_graph,&scenes,&files,&settings);
    let mut actors=Vec::new();let mut actor_indices=HashMap::new();
    for (scene_index,source) in scenes.iter().enumerate() {
        for entity in source.objects.iter().filter(|e|source.scene.contains(&e.link_id)) {
            let components=scene::get_effective_components(entity,&source.objects);
            if !components.iter().any(|c|c.class_name=="AnimationComponent"){continue;}
            let mut actor=AnimatedActor::load(scene_index,entity.link_id.to_u32(),&entity.name,&components,&files);
            if let Some(character) = actor.playback.as_mut() {
                character.set_split_catalog(split_catalog.clone());
                if entity.name == player_name && ear_settings.is_some() {
                    if let Err(error) = character.enable_ears() {
                        log::warn!("EM2 Mickey ear rig: {error:#}");
                    }
                }
            }
            actor_indices.insert((scene_index,entity.link_id.to_u32()),actors.len());actors.push(actor);
        }
    }
    let (mut static_collision,static_collision_error)=match player_hull.as_ref() {
        Some(hull)=>match super::scene_static_collision::load(&scenes,&files,hull,player_spawn) {
            Ok(loaded)=>(Some(loaded),None),Err(error)=>(None,Some(format!("{error:#}"))),
        },
        None=>(None,Some("Player collision hull was not admitted".to_owned())),
    };
    let collision_report=serde_json::json!({"world":static_collision.as_ref().map(|loaded|&loaded.report),"error":static_collision_error});
    let jigsaw_paint = static_collision.as_mut().map(|loaded| std::mem::take(&mut loaded.jigsaw_paint)).unwrap_or_default();
    let registry=scenes.iter().flat_map(|scene|scene.objects.iter().filter(|entity|scene.scene.contains(&entity.link_id)))
        .enumerate().map(|(i,entity)|(i,entity.name.clone())).collect::<Vec<_>>();
    let mut scripts=super::actor_scripts::Scripts::new(&registry)?;
    let player_owner=registry.iter().find(|(_,name)|*name==player_name).context("Admitted player is absent from script registry")?.0;
    scripts.set_player(player_owner)?;
    let companion_owner=registry.iter().find(|(_,name)|*name==companion_name).context("Admitted companion is absent from script registry")?.0;
    scripts.set_em2_companion(companion_owner,true)?;
    scripts.configure_em2_interface()?;
    for file in &files {if file.path.to_ascii_lowercase().ends_with(".lua") {scripts.import_source(&file.path,&file.data)?;}}
    // ScriptManager::LoadGlobalScripts mounts the archive and executes this
    // module first; its Openfile calls retain their original execution order.
    let global_script="environments/_shared/scripts/globalscripts.lua".to_owned();
    let mut requested_scripts=vec![global_script.clone()];
    let mut known_scripts=HashSet::from([global_script.to_ascii_lowercase()]);
    for source in &scenes {for entity in &source.objects {
        if !source.scene.contains(&entity.link_id){continue;}
        for component in scene::get_effective_components(entity,&source.objects) {
            if component.class_name!="ScriptComponent"{continue;}
            for property in component.properties.iter().filter(|p|p.name=="Lua File Path") {
                for path in super::actor_scripts::authored_paths(&property.value)? {
                    if known_scripts.insert(path.to_ascii_lowercase()){requested_scripts.push(path);}
                }
            }
        }
    }}
    let mut script_module_errors=Vec::new();
    let mut startup_music = super::em2_music::Cache::default();
    let mut startup_music_overrides = super::em2_music::Overrides::default();
    for path in &requested_scripts {
        let result=scripts.with_world_host(|lua,name,args| match name {
            "SetMusicEvent"|"SetMusicTarget"|"GetMusicEvent"|"GetMusicTarget" => startup_music.call(lua, name, args),
            "AddMusicStateOverride"|"ReplaceMusicStateOverride"|"RemoveMusicStateOverride"|"RemoveAllMusicStateOverride" => {
                startup_music_overrides.call(lua, name, args, |_, _| {})
            }
            "AudioEffectStart"|"AudioEffectStop"|"AudioPostEventOn"|"AudioSetState"|"AudioSetSwitch"|"AudioSetParameter" => {
                Ok(mlua::MultiValue::new())
            }
            _ => global_state.call(lua, name, args),
        },
            |scripts|scripts.ensure_resource_module(path));
        if let Err(error)=result {
            script_module_errors.push(serde_json::json!({"path":path,"error":format!("{error:#}")}));
            break;
        }
    }
    if script_module_errors.is_empty() {
        if let Some(path)=options.runtime_script.as_ref() {scripts.load(&path.to_string_lossy(),&std::fs::read(path)?)?;}
    }
    let (mut scene_events,scene_events_error)=if !script_module_errors.is_empty() {
        (None,Some("Required script startup failed; scene callbacks were not dispatched".to_owned()))
    } else {match player_hull.as_ref() {
        Some(hull)=>match super::scene_event_runtime::Runtime::load_pc(&scenes,&scene_names,hull,player_owner,&mut scripts,&settings,super::em2_audio::Catalog::load(root,&movie_language,&bank_resources),items,super::em2_level_manager::Manager::new(level.clone(),state_index)?,&files,&palette,jigsaw_paint,super::d3d9_shader::Catalog::open(&archive_path(root,"shaders")?)?) {
            Ok(mut events)=>{
                events.configure_save_slot(options.save_directory.clone(), options.save_slot);
                match events.install_children(&child_graph).and_then(|()|events.install_camera_trackers(&camera_trackers)).and_then(|()|events.install_default_cameras(&default_cameras,&settings)){Ok(())=>(Some(events),None),Err(error)=>(None,Some(format!("{error:#}")))}
            }
            Err(error)=>(None,Some(format!("{error:#}"))),
        },None=>(None,Some("Scene events require the source player hull".to_owned())),
    }};
    if let Some(restore) = &restore {
        let events = scene_events.as_mut()
            .with_context(|| format!("Cannot restore EM2 progress: {}", scene_events_error.as_deref().unwrap_or("Missing scene runtime")))?;
        events.resume_script_clock(restore.previous_ticks);
        match &restore.kind {
            SceneArrival::Checkpoint(checkpoint) => events.restore_checkpoint(checkpoint, &mut scripts)?,
            SceneArrival::Level { progress, .. } => events.restore_level_progress(progress)?,
        }
    } else if !(level_name.eq_ignore_ascii_case("YensidsLab") && state.name.ends_with("HouseStart")) {
        if let Some(events) = scene_events.as_mut() { events.unlock_campaign_abilities()?; }
    }
    let event_report=serde_json::json!({"world":scene_events.as_ref().map(|events|events.summary()),"error":scene_events_error});
    let script_report=serde_json::json!({"requested_modules":requested_scripts,"module_errors":script_module_errors,
        "memory":scripts.memory_summary(),"scheduler":scripts.task_snapshot(),"queued_world_commands":scripts.queued_world_commands()?,
        "engine":"shared native Lua VM with HKS instruction adapter"});
    let SceneDrawBatch {mut draws,draw_sources,projection_centers,hidden_draws,lights,light_scenes,target,
        authored_camera,native_materials,sketch_material,texture_animation,report:mut render_report} =
        prepare_scene_draws(root,&scenes,&scene_names,&files,&player_name,&mut actors,&actor_indices,SceneDrawOwners::Initial(scene_events.as_mut()))?;
    child_poses.bind_draws(&draw_sources);
    let model_bodies=static_collision.as_ref().map(|world|super::model_body_binding::State::prepare(&world.dynamic_sources,&scenes,&files,&draw_sources));
    let model_body_report=model_bodies.as_ref().map(|state|state.report.clone());
    for actor in &mut actors {actor.apply(&mut draws);}
    let actor_report=actors.iter().map(AnimatedActor::summary).collect::<Vec<_>>();
    for (name,report) in [(&player_name,&mut player_report),(&companion_name,&mut companion_report)] {
        if let Some(actor)=actors.iter().find(|actor|&actor.name==name) {
            report["animation"]=actor.playback.as_ref().map(|c|c.summary()).unwrap_or(serde_json::Value::Null);
            report["animation_error"]=serde_json::json!(actor.error);
            report["draws"]=serde_json::json!(actor.draws.len());
        }
    }
    let arrival = match restore.as_ref().map(|restore| &restore.kind) {
        Some(SceneArrival::Checkpoint(_)) => "checkpoint",
        Some(SceneArrival::Level { .. }) => "campaign_transition",
        None => "initial",
    };
    let world_report=serde_json::json!({"game":"EM2 PC","startup_state":state.name,"arrival":arrival,"diagnostic_script":options.runtime_script,"scene_resources":scene_resources,
        "asset_resources":asset_resources,"scenes":scenes.len(),"replaced_placed_players":replaced_players,
        "child_entities":child_graph.summary(),"child_poses":child_poses.summary(),"camera_tracker_sources":camera_trackers,"actors":actor_report,"companion":companion_report,"global_state":global_state.summary(),"player":player_report,"scripts":script_report,"scene_events":event_report,"collision":collision_report,"body_bindings":model_body_report,
        "gameplay_implemented":false,"material_mode":"original PC effects with live viewport bridge; unresolved inputs use diffuse fallback","compiled_level":&*level});
    let serde_json::Value::Object(world_report)=world_report else { unreachable!() };
    render_report.extend(world_report);
    let report=serde_json::Value::Object(render_report);
    if let Some(path)=options.inspect.as_ref() { std::fs::write(path,serde_json::to_vec_pretty(&report)?)?; return Ok(None); }
    if scene_events.is_none() {
        if let Some(path)=options.capture.as_ref() {std::fs::write(path.with_extension("runtime.json"),serde_json::to_vec_pretty(&report)?)?;}
        anyhow::bail!("EM2 scene initialization failed: {}",scene_events_error.as_deref().unwrap_or("No scene runtime"));
    }
    ensure!(!draws.is_empty(),"EM2 startup loaded no drawable meshes: {report}");
    let mut vp=Viewport3DState::default();vp.show_grid=false;vp.show_limitations=false;
    // EM2 scene finishing (tone, saturation, bloom), calibrated against the PC game. BLOTWORX_EM2_GRADE
    // overrides it: "exposure,contrast,saturation,gamma,warmth,bloom,threshold".
    // Off unless asked for: the finishing pass costs a full-screen pass every frame.
    if let Ok(s)=std::env::var("BLOTWORX_EM2_GRADE"){let mut g=crate::render_support::scene_finish::Settings::default();{let v:Vec<f32>=s.split(',').filter_map(|x|x.trim().parse().ok()).collect();
        for (i,x) in v.iter().enumerate(){match i{0=>g.exposure=*x,1=>g.contrast=*x,2=>g.saturation=*x,3=>g.gamma=*x,4=>g.warmth=*x,5=>g.bloom=*x,6=>g.threshold=*x,_=>{}}}}
     vp.finish=g;}
    if let Some(matrix)=authored_camera {
        let forward=[matrix[8],matrix[9],matrix[10]];
        vp.distance=5.;
        vp.camera_target=std::array::from_fn(|i|matrix[12+i]+forward[i]*vp.distance);
        vp.yaw=(-forward[2]).atan2(-forward[0]);
        vp.pitch=(-forward[1]).clamp(-1.,1.).asin();
    } else if let Some(target)=target { vp.camera_target=target; vp.distance=30.; }
    if let Some(focus)=options.actor_focus.as_deref(){
        let name=if focus.eq_ignore_ascii_case("player"){&player_name}
            else if focus.eq_ignore_ascii_case("companion") || focus.eq_ignore_ascii_case("oswald"){&companion_name}else{focus};
        let actor=actors.iter().find(|actor|actor.name.eq_ignore_ascii_case(name)).context("Unknown startup actor focus")?;
        let mut min=[f32::INFINITY;3];let mut max=[f32::NEG_INFINITY;3];
        for &index in &actor.draws {let draw=&draws[index];for vertex in draw.v_data.chunks_exact(12){
            for axis in 0..3 {let v=draw.trans_mat[axis]*vertex[0]+draw.trans_mat[4+axis]*vertex[1]+draw.trans_mat[8+axis]*vertex[2]+draw.trans_mat[12+axis];min[axis]=min[axis].min(v);max[axis]=max[axis].max(v);}
        }}
        ensure!(min.iter().chain(&max).all(|v|v.is_finite()),"Actor focus has no rendered bounds");
        vp.camera_target=std::array::from_fn(|i|(min[i]+max[i])*0.5);
        let radius=(0..3).map(|i|(max[i]-min[i]).powi(2)).sum::<f32>().sqrt()*0.5;
        vp.distance=radius/(vp.fov_degrees.to_radians()*0.5).sin()*1.1;
    }
    if let Some(target)=options.capture_camera_target { vp.camera_target=target; }
    // BLOTWORX_CAPTURE_VIEW=yaw,pitch,distance (radians, units): orbit angle for --capture-camera-target shots
    if let Ok(view)=std::env::var("BLOTWORX_CAPTURE_VIEW") {
        let v:Vec<f32>=view.split(',').filter_map(|x|x.trim().parse().ok()).collect();
        if let [yaw,pitch,distance]=v[..] {vp.yaw=yaw;vp.pitch=pitch;vp.distance=distance;}
    }
    // Draws own shared vertex/index/pixel allocations. Release packed sources,
    // scene graphs and import caches before entering the presentation loop.
    let scene_slots:HashMap<_,_>=scene_resources.iter().filter_map(|path|scene_member(path))
        .filter_map(|name|scene_names.iter().position(|path|scene_key(path)==name).map(|index|(name,index))).collect();
    let next_scene=scenes.len();
    let last_scene_identity=super::em2_children::maximum_scene_identity(&scenes);
    drop(files);drop(scenes);
    let collision_debug=options.debug;
    let collision_lines=if collision_debug {collision_overlay(static_collision.as_ref(),model_bodies.as_ref())}else{Vec::new()};
    // EM2 sound effects, ambience and music (not in screenshot captures)
    let audio_player=if options.capture.is_none() || std::env::var_os("BLOTWORX_AUDIO_REPORT").is_some() {scene_events.as_ref().and_then(|events|{
        match super::em2_audio_player::Player::load(&events.audio_bank_files(),&root.join("Audio"),&movie_language) {
            Ok(mut player)=>{if !player.errors.is_empty(){log::warn!("EM2 audio: {} bank records skipped: {}",player.errors.len(),player.errors[0]);}if checkpoint.is_none() { player.start_level_music(); } Some(player)},
            Err(error)=>{log::error!("EM2 audio unavailable: {error:#}");None},
        }
    })} else {None};
    let playtest=if (options.shared_playtest||options.input_playback.is_some()) && static_collision.is_some() && scene_events.is_some(){
        // BLOTWORX_EM2_START_AT=x,y,z starts the shared controller at a chosen point (testing aid).
        let start=std::env::var("BLOTWORX_EM2_START_AT").ok().and_then(|v|{let p:Vec<f32>=v.split(',').filter_map(|x|x.trim().parse().ok()).collect();<[f32;3]>::try_from(p).ok()}).unwrap_or(player_spawn);
        let mut controller=super::controller::Controller::new(super::physics::Player::new(start,player_motion.clone()));
        if let Some(events)=scene_events.as_ref(){let pose=events.playtest_player_matrix();controller.player.yaw=pose[8].atan2(pose[10]);}
        controller.pitch_limits=cursor_settings.pitch_limits();controller.camera_yaw=vp.yaw;controller.camera_pitch=vp.pitch;Some(controller)
    }else{None};
    if let Some(events) = scene_events.as_mut().filter(|_| playtest.is_some()) {
        if let Err(error) = events.enable_playtest_dialogue(&movie_root, &movie_language) {
            log::warn!("EM2 dialogue assets unavailable: {error:#}");
        }
    }
    let playback=options.input_playback;
    if let Some(recording)=playback.as_ref(){
        ensure!(recording.frames.iter().all(|f|!f.anvil_root_pressed&&!f.respawn_pressed),
            "EM2 input playback does not implement the anvil or respawn actions");
    }
    let mut native_materials:super::d3d9_draw::Materials = native_materials.into_iter().collect();
    if let Some(events) = scene_events.as_mut() { native_materials.extend(events.drain_emitter_materials()); }
    let native_renderer=Arc::new(std::sync::Mutex::new(super::d3d9_draw::Renderer::new(native_materials,Box::new(super::d3d9_draw::ViewportScene {profiles:scene_events.as_ref().map(|events|events.pc_render_profiles())}))));
    vp.native_material=Some(native_renderer.clone());
    vp.pixel_probe=options.render_probe;
    let capture=options.capture;
    let capture_tick=options.capture_tick.unwrap_or(3);
    let previous_ticks = restore.map_or(0, |restore| restore.previous_ticks);
    let mut preferences = super::options_menu::Preferences::load();
    if let Some(profile) = options.graphics_profile { preferences.profile = profile; }
    let mut multiplayer = super::multiplayer::Multiplayer::new_for_game(
        super::multiplayer::lobby::LobbyGame::PowerOfTwo,
        &state.name,
        None,
    );
    let auto_em1 = options.mp_em1_root.clone().or_else(super::launcher::mounted_em1);
    multiplayer.apply_launcher_config(
        options.mp_username.clone(),
        options.mp_character,
        options.mp_color_slot,
        options.host_room.clone(),
        options.join.clone(),
        options.mp_settings.clone(),
        options.mp_custom_char_p1.clone(),
        options.mp_custom_char_p2.clone(),
        auto_em1.as_deref(),
        options.mp_em2_root.as_deref().or(Some(root)),
    );
    Ok(Some(Bootstrap {rumble:Default::default(),aim_reticle:None,prepared_texture_animation:Some(texture_animation),ear_settings, gamepad_prompts:false, usable_buttons:[None,None], world_paused:false, preferences,options_open:std::env::var_os("BLOTWORX_OPTIONS_OPEN").is_some(),options_tab:0,preferences_dirty:false,options_f6:false,follow_camera:Default::default(),smooth:None,perf:[0.;3],player_motion:player_motion.clone(),jump_latch:false,spin_latch:false,use_latch:false,look_accum:[0.;2],cursor_cam:super::em2_cursor_camera::CursorCamera::new(cursor_settings.clone()),mouse_captured:true,mouse_applied:None,audio_player,projection_centers,dialogue_pad:0,playtest_origin:None,playtest_draws:HashMap::new(),playback,playtest,playtest_pad:0,child_poses,draw_sources,movie_root,movie_language,movie_skip_seconds,capture_movie_frame,global_state,scene_events,startup_error_reported:false,static_collision,model_bodies,hidden_draws,collision_debug,collision_lines,vp,draws,lights,scripts,actors,capture,capture_tick,frame:0,ticks:0,previous_ticks,stream_preparation:None,stream_ready:None,stream_settings:settings,native_renderer,sketch_material,scene_slots,next_scene,last_scene_identity,light_scenes,spawn_resources,spawn_animations:split_catalog,capture_requested:false,last_frame:std::time::Instant::now(),accumulator:0.,report,tx,split_requested:options.split_screen,split:super::multiplayer::split_screen::LocalSplitScreen::default(),multiplayer}))
}
struct SceneDrawBatch {
    draws: Vec<GpuDrawCommand>,
    draw_sources: Vec<super::model_body_binding::DrawSource>,
    projection_centers: Vec<Option<[f32; 3]>>,
    hidden_draws: HashSet<usize>,
    lights: Vec<viewport3d::GpuLight>,
    light_scenes: Vec<usize>,
    target: Option<[f32; 3]>,
    authored_camera: Option<[f32; 16]>,
    native_materials: NativeMaterials,
    sketch_material: Option<Arc<crate::render_support::nif::MaterialBindings>>,
    texture_animation: super::em2_tex_anim::State,
    report: serde_json::Map<String,serde_json::Value>,
}

enum SceneDrawOwners<'a> {
    Initial(Option<&'a mut super::scene_event_runtime::Runtime>),
    Incoming(&'a HashMap<(usize,u32),usize>, &'a mut super::gamebryo_camera::State),
}
impl SceneDrawOwners<'_> {
    fn is_camera(&self,scene:usize,id:u32)->bool {
        match self {
            Self::Initial(events)=>events.as_ref().is_some_and(|events|events.camera_source(scene,id)),
            Self::Incoming(owners,cameras)=>owners.get(&(scene,id)).is_some_and(|owner|cameras.contains(*owner)),
        }
    }
    fn bind(&mut self,scene:usize,id:u32,path:&str,draw:usize,mesh:&scene::CachedNifMesh)->Result<()> {
        match self {
            Self::Initial(Some(events))=>events.bind_gamebryo_draw(scene,id,path,draw,mesh),
            Self::Initial(None)=>Ok(()),
            Self::Incoming(owners,cameras)=>cameras.bind_draw(owners[&(scene,id)],path,draw,mesh),
        }
    }
}

fn prepare_scene_draws(
    root: &Path,
    scenes: &[epic_mickey_lib_rs::scene_file::SceneFile],
    scene_names: &[String],
    files: &[VirtualFile],
    player_name: &str,
    actors: &mut [AnimatedActor],
    actor_indices: &HashMap<(usize,u32),usize>,
    mut render_owners: SceneDrawOwners<'_>,
) -> Result<SceneDrawBatch> {
    ensure!(scenes.len()==scene_names.len(),"Scene draw source identities differ");
    let mut texture_animation=super::em2_tex_anim::State::default();
    let mut draws=Vec::new();let mut projection_centers=Vec::new();let mut projection_sources=HashMap::<String,Result<std::collections::BTreeMap<u32,Result<super::scene_bounds::Sphere,String>>,String>>::new(); let mut draw_sources=Vec::new(); let mut hidden_draws=HashSet::new(); let mut startup_hidden=Vec::new(); let mut cache=HashMap::new(); let mut missing=Vec::new(); let mut entity_count=0;
    let mut particle_blocks=HashMap::<String,HashSet<usize>>::new();let mut particle_system_draws=Vec::new();
    let mut target=None; let mut lights=Vec::new(); let mut light_scenes=Vec::new();
    let mut player_entities=Vec::new(); let mut authored_camera=None;
    let nif_baked = std::env::var("BLOTWORX_EM2_NIF_BAKED").map_or(true, |value| value != "0");
    let baked_only = std::env::var("BLOTWORX_EM2_BAKED_ONLY").map_or(true, |value| value != "0");
    let mut baked_lighting=BakedLighting::default();
    let (lit_files,lit_meshes)=baked_lighting.load_level(files);
    eprintln!("[lit] level baked lighting: {lit_meshes} meshes from {lit_files} .lit files");
    let mut lighting_paths=HashMap::<String,HashMap<usize,Vec<u32>>>::new();
    let mut textures=HashMap::new(); let mut failed_textures=HashSet::new();
    let mut shader_catalog=super::d3d9_shader::Catalog::open(&archive_path(root,"shaders")?)?;
    // BLOTWORX_DUMP_FX=dir[:name,name...]: write the GLSL and parameters of whole effects (post-process study)
    if let Ok(spec)=std::env::var("BLOTWORX_DUMP_FX") {
        let (dir,names)=spec.split_once('|').unwrap_or((spec.as_str(),"screenspace_depthfog,pp_bloom,pp_colourcorrection,pp_fxaa,gen3_fx_fog_offscreen,pp_copybackbuffer"));
        for name in names.split(',') {
            let mut out=String::new();
            match shader_catalog.get(name) {
                Err(e)=>out+=&format!("error {e}\n"),
                Ok(effect)=>match effect.layout.as_ref() {
                    Err(e)=>out+=&format!("layout error {e}\n"),
                    Ok(layout)=>{
                        out+="==== PARAMETERS\n";
                        for (i,p) in layout.parameters.iter().enumerate() {out+=&format!("[{i}] {:?}\n    annotations {:?}\n",p.value,effect.binding_annotations.get(i));}
                        for t in &layout.techniques {for p in &t.passes {
                            let (tn,pn)=(t.name.clone().unwrap_or_default(),p.name.clone().unwrap_or_default());
                            out+=&format!("==== TECHNIQUE {tn} PASS {pn}\n");
                            match effect.translate_pass(&tn,&pn) {
                                Err(e)=>out+=&format!("translate error {e:#}\n"),
                                Ok(pass)=>{
                                    if let Ok(states)=effect.render_states(&pass) {out+=&format!("states {:?}\n",states.iter().map(|s|(s.state,s.value)).collect::<Vec<_>>());}
                                    for (stage,t,program) in [("VERTEX",&pass.vertex,pass.vertex_program),("PIXEL",&pass.pixel,pass.pixel_program)] {
                                        out+=&format!("---- {stage}\n");
                                        if let Some(table)=effect.programs.get(program).and_then(|p|p.constants.as_ref()) {out+=&format!("CTAB {:?}\n",table.constants);}
                                        for u in &t.uniforms {out+=&format!("uniform kind={} c{} count={} constant={} name={:?}\n",u.kind,u.index,u.count,u.constant,u.name);}
                                        for s in &t.samplers {out+=&format!("sampler kind={} s{} name={:?}\n",s.kind,s.index,s.name);}
                                        out+=&t.source;out+="\n";
                                    }
                                },
                            }
                        }}
                    },
                },
            }
            let _=std::fs::create_dir_all(dir);let _=std::fs::write(std::path::Path::new(dir).join(format!("{name}.txt")),out);
        }
    }
    let mut material_errors=std::collections::BTreeSet::new();
    let mut resource_catalog=super::d3d9_material::Catalog::new(files)?;
    let mut native_materials:NativeMaterials=HashMap::new(); let mut r3mt_entities=0usize;
    let sketch_material = if matches!(&render_owners, SceneDrawOwners::Initial(_)) {
        let shader = "Gen3_SFX_sketchOpaque";
        let material = Arc::new(crate::render_support::nif::MaterialBindings {
            shader: Some(shader.into()), legacy_alpha_flags: Some(1), ..Default::default()
        });
        let result = shader_catalog.get_material(shader, None).map_err(anyhow::Error::msg)
            .and_then(|selection| resource_catalog.prepare(selection, &[])).map(Arc::new)
            .map_err(|error| format!("{shader}: {error:#}"));
        if let Err(error) = &result { material_errors.insert(error.clone()); }
        native_materials.insert(Arc::as_ptr(&material) as usize, (Arc::downgrade(&material), result));
        Some(material)
    } else { None };
    for (scene_index,source) in scenes.iter().enumerate() {
        let scene_key = scene_names[scene_index].replace('\\', "/").to_ascii_lowercase();
        let scene_key = scene_key.strip_suffix(".bin").unwrap_or(&scene_key);
        let incoming=scene::runtime_lights_filtered(source,|entity|!super::em2_entity_startup::State::decode(entity.unknown,entity.unknown_em2).start_hidden);
        light_scenes.extend(std::iter::repeat_n(scene_index,incoming.len()));
        lights.extend(incoming);
        for entity in &source.objects {
            if !source.scene.contains(&entity.link_id) { continue; }
            entity_count+=1;
            let startup=super::em2_entity_startup::State::decode(entity.unknown,entity.unknown_em2);
            if startup.start_hidden {startup_hidden.push(serde_json::json!({"scene":scene_index,"entity":entity.name,"state":startup}));}
            let matrix=scene::runtime_matrix(entity,&source.objects);
            // Preserve the same inherited light assignment as the shared EM1
            // importer. An empty group means dynamic/all lights in the renderer.
            let components=scene::get_effective_components(entity,&source.objects);
            let light_group:Arc<str>=components.iter().flat_map(|component|&component.properties)
                .find(|property|property.name=="Light Group")
                .and_then(|property|property.value.as_str()).map(Arc::from)
                .unwrap_or_else(||Arc::from(""));
            // R3MTEffectsComponent colour overrides (R3MTConstantColor_0..3, R3MTColorRegister_0..2),
            // used by the game's effect shaders as the "MeshData" ConstantColor/ColorRegister inputs.
            // Slots 0-3 = constant colours, 4-6 = colour registers; disabled slots hold -1.
            let r3mt:Option<[[f32;4];7]>=components.iter().find(|c|c.class_name=="R3MTEffectsComponent").and_then(|effects|{
                let mut regs=[[-1f32;4];7];let mut any=false;
                for (slot,key) in (0..4).map(|i|(i,format!("R3MTConstantColor_{i}"))).chain((0..3).map(|i|(4+i,format!("R3MTColorRegister_{i}")))) {
                    if !effects.properties.iter().any(|p|p.name==format!("{key}_Enable")&&p.value.as_bool()==Some(true)) {continue;}
                    let Some(v)=effects.properties.iter().find(|p|p.name==key).map(|p|&p.value) else {continue};
                    let ch=|n:&str|v.get(n).and_then(|x|x.as_f64()).unwrap_or(1.) as f32;
                    regs[slot]=[ch("r"),ch("g"),ch("b"),ch("a")];any=true;
                }
                any.then_some(regs)
            });
            if r3mt.is_some() {r3mt_entities+=1;}
            // Until the startup script selects its camera, start inspection at
            // the authored house camera, never at an unrelated Player_Marker.
            if entity.name.eq_ignore_ascii_case("ysl_yensidslab_mickeyhouse.MickeyTVIGCCam") {
                authored_camera=Some(matrix);
            }
            let is_player=entity.name==player_name;
            let actor_index=actor_indices.get(&(scene_index,entity.link_id.to_u32())).copied();
            if is_player {
                target=Some([matrix[12],matrix[13],matrix[14]]); player_entities.push(entity.name.clone());
            }
            // An actor's inherited AnimationComponent owns the skinned model.
            // A local portrait or material texture can also end in .nif.
            let actor_model = components.iter().find(|component| component.class_name == "AnimationComponent")
                .and_then(|component| component.properties.iter().find(|property| property.name == "NIF File Path"))
                .and_then(|property| property.value.as_str()).filter(|path| !path.is_empty()).map(str::to_owned);
            let Some(path) = actor_model.or_else(|| scene::find_entity_nif_path_with_master(entity,&source.objects)) else {continue};
            let key=scene::ensure_nif_cached(&path,files,&mut cache);
            let meshes=&cache[&key];
            // the level's sky (beyond the far plane): drawn in the renderer's sky pass
            let is_sky={let p=path.to_ascii_lowercase();p.contains("skybox")||p.contains("skydome")};
            if meshes.is_empty() {
                if !render_owners.is_camera(scene_index,entity.link_id.to_u32()) {missing.push(path);}
                continue;
            }
            if !particle_blocks.contains_key(&key){
                let file=crate::wii_mesh::resolve_model(files,&path).context("Cached model source is unavailable for particle classification")?;
                let nif=epic_mickey_lib_rs::nif_file::NifFile::load_bytes(&file.data).map_err(anyhow::Error::msg)?;
                particle_blocks.insert(key.clone(),super::scene_bounds::particle_geometry_blocks(&nif));
                lighting_paths.insert(key.clone(), BakedLighting::model_paths(&nif));
                let bounds=(||->Result<_>{
                    let graph=super::scene_bounds::Hierarchy::load_with_source(&nif,&file.data)?;
                    texture_animation.register_model(&key,&graph);
                    let parent=epic_mickey_lib_rs::nif_file::NiTransform {scale:1.,..Default::default()};
                    let mut bounds=graph.mesh_world_bounds(&parent,&Default::default(),false,false)?;
                    for (id,bound) in &mut bounds {
                        if graph.nodes[id].needs_runtime_bound {*bound=Err(format!("Mesh {id} requires its runtime bound producer"));}
                    }Ok(bounds)
                })().map_err(|error|format!("{error:#}"));
                projection_sources.insert(key.clone(),bounds);
            }
            for mesh in meshes {
                if particle_blocks[&key].contains(&mesh.mesh_index){
                    particle_system_draws.push(serde_json::json!({"entity":entity.name,"asset":path,"block":mesh.mesh_index,"scope":"Particle-system preview geometry is not a static game draw; live particle playback pending"}));continue;
                }
                if let Some(shader)=mesh.material.shader.as_deref() {
                    let identity=Arc::as_ptr(&mesh.material) as usize;
                    if !native_materials.contains_key(&identity) {
                        let result = prepare_native_material(&mut shader_catalog, &mut resource_catalog, shader, &mesh.material);
                        if let Err(error)=&result {material_errors.insert(error.clone());}
                        native_materials.insert(identity,(Arc::downgrade(&mesh.material),result));
                    }
                }
                let shader_time=if native_materials.get(&(Arc::as_ptr(&mesh.material) as usize)).and_then(|(_,result)|result.as_ref().ok()).is_some_and(|resources|resources.mesh_time) {
                    let existing=match mesh.material.attributes.as_ref() {
                        Some(Ok(table))=>match table.get("NDL_UpdateTime") {Some(crate::nif_shader_attributes::Attribute::Float(word))=>Some(f32::from_bits(*word)),_=>None},
                        Some(Err(error))=>anyhow::bail!("Mesh time attribute source: {error}"),None=>None,
                    };
                    Some(crate::nif_shader_time::Clock::new(existing)?)
                }else{None};
                let tex_bytes=mesh.texture_name.as_deref().and_then(|name| {
                    let key=name.replace('\\',"/").trim_start_matches('/').to_ascii_lowercase();
                    textures.entry(key.clone()).or_insert_with(|| {
                        let decoded=crate::render_support::nif::find_pak_texture(files,name)
                            .and_then(|f|crate::render_support::nif::decode_image_bytes(&f.data))
                            .map(|(pixels,w,h)|(Arc::new(pixels),w,h));
                        if decoded.is_none() {failed_textures.insert(key);}
                        decoded
                    }).clone()
                });
                if let Some(index)=actor_index {actors[index].bind(draws.len(),mesh);}
                render_owners.bind(scene_index,entity.link_id.to_u32(),&path,draws.len(),mesh)?;
                if startup.start_hidden {hidden_draws.insert(draws.len());}
                draw_sources.push(super::model_body_binding::DrawSource {scene:scene_index,entity:entity.link_id.to_u32(),mesh:mesh.mesh_index as u32,path:mesh.hierarchy_path.clone(),original_transform:matrix});
                projection_centers.push(projection_sources.get(&key).and_then(|result|result.as_ref().ok()).and_then(|bounds|bounds.get(&(mesh.mesh_index as u32))).and_then(|result|result.as_ref().ok()).map(|bound|bound.center));
                let static_environment = !is_sky && mesh.material.shader.as_deref().is_some_and(|shader|
                    shader.starts_with("Gen3_StaticEnv") || shader.starts_with("Gen3_StatEnv"));
                let baked_colors = lighting_paths[&key].get(&mesh.mesh_index)
                    .and_then(|child_path| baked_lighting.apply(mesh, scene_key, entity.link_id.to_u32(), child_path));
                if let Some(path) = std::env::var_os("BLOTWORX_LIT_REPORT") {
                    use std::io::Write;
                    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                        let _ = writeln!(file, "{}\t{}\t{}\t{:?}\t{}", if baked_colors.is_some() {"LIT"} else {"MISS"},
                            key, entity.link_id.to_u32(), lighting_paths[&key].get(&mesh.mesh_index),
                            mesh.material.shader.as_deref().unwrap_or("-"));
                    }
                }
                // The original Gen3 prop shaders consume authored vertex colours. Only static
                // environment meshes use the baked fallback, which suppresses runtime lighting.
                let baked = baked_only && (baked_colors.is_some() || (static_environment && nif_baked));
                draws.push(GpuDrawCommand { shader_time,source_attributes:mesh.source_attributes.clone(),projected_shadow:false,skybox:is_sky,force_scene_visible:false,extra_uvs:mesh.extra_uvs.clone(),projection_bound:None,
                    material_registers:r3mt,shader_uv_transforms:None,material_indirect:None,material_images:Arc::new(Vec::new()),baked,baked_error:None,
                    preview:None,uv_transform:mesh.uv_transform.clone(),material:Some(mesh.material.clone()),sampler:mesh.sampler,
                    v_data:baked_colors.unwrap_or_else(||mesh.v_data.clone()),indices:mesh.indices.clone(),trans_mat:matrix,color:[1.;4],tex_bytes,
                    aabb_min:mesh.aabb_min,aabb_max:mesh.aabb_max,light_group:light_group.clone() });
                texture_animation.register_draw(&key,mesh.mesh_index as u32,draws.last().unwrap());
            }
        }
    }
    log::debug!("EM2 baked COLOR0 streams: {} applied and {} rejected", baked_lighting.applied, baked_lighting.rejected);
    eprintln!("[texanim] {} draws with animated texture transforms",texture_animation.count());
    let native_material_report=native_materials.values().map(|(source,result)|serde_json::json!({"shader":source.upgrade().and_then(|m|m.shader.clone()),"resources":result.as_ref().ok().map(|r|r.summary()),"error":result.as_ref().err()})).collect::<Vec<_>>();
    let projection_report=projection_sources.iter().map(|(path,bounds)|serde_json::json!({"asset":path,"ready":bounds.as_ref().map(|bounds|bounds.values().filter(|value|value.is_ok()).count()).unwrap_or(0),"error":bounds.as_ref().err(),"runtime_bounds_required":bounds.as_ref().map(|bounds|bounds.values().filter(|value|value.is_err()).count()).unwrap_or(0)})).collect::<Vec<_>>();
    let report = serde_json::json!({"r3mt_override_entities":r3mt_entities,"projection_bound_sources":projection_report,
        "original_material_resources":native_material_report,"original_image_sources":resource_catalog.summary(),
        "original_shaders":shader_catalog.summary(),"material_errors":material_errors,
        "particle_system_draws":particle_system_draws,"camera_target":target,"authored_camera":authored_camera,
        "player_entities":player_entities,"lights":lights.len(),"placed_entities":entity_count,"draws":draws.len(),
        "failed_models":missing,"failed_textures":failed_textures,"decoded_textures":textures.len(),
        "mesh_time_controllers":draws.iter().filter(|draw|draw.shader_time.is_some()).count(),
        "baked_lighting":{"archives":lit_files,"streams":lit_meshes,"draws":baked_lighting.applied,"rejected":baked_lighting.rejected},
        "startup_hidden_entities":startup_hidden,"startup_hidden_draws":hidden_draws.len()});
    let serde_json::Value::Object(report)=report else { unreachable!() };
    Ok(SceneDrawBatch {draws,draw_sources,projection_centers,hidden_draws,lights,light_scenes,target,sketch_material,
        authored_camera,native_materials,texture_animation,report})
}

fn collision_overlay(world:Option<&super::scene_static_collision::Loaded>, bindings:Option<&super::model_body_binding::State>)->Vec<viewport3d::GpuLineSegment> {
    let Some(world)=world else{return Vec::new();};
    let mut lines=world.debug_lines();
    if let Some(bindings)=bindings {lines.extend(bindings.debug_lines(&world.dynamic_sources));}
    lines
}
/// Each authored animation component owns an independent graph/skin clock.
/// The common Character implementation is shared with EM1; this collection
/// does not invent AI decisions or gameplay animation inputs.
struct AnimatedActor {
    scene:usize,entity:u32,name:String,playback:Option<super::character_runtime::Character>,
    error:Option<String>,draws:Vec<usize>,retired:bool,
}
impl AnimatedActor {
    fn load(scene:usize,entity:u32,name:&str,components:&[epic_mickey_lib_rs::scene_file::Component],files:&[VirtualFile])->Self {
        let (playback,error)=match super::character_runtime::Character::load(components,files) {
            Ok(playback)=>(Some(playback),None),Err(error)=>(None,Some(format!("{error:#}"))),
        };
        Self {scene,entity,name:name.into(),playback,error,draws:Vec::new(),retired:false}
    }
    fn retire(&mut self,draws:&mut [GpuDrawCommand],hidden:&mut HashSet<usize>) {
        if self.retired{return;}
        self.retired=true;self.playback=None;
        for &index in &self.draws {hidden.insert(index);draws[index].release_retired_assets();}
    }
    fn failed(&mut self,error:anyhow::Error) {self.error=Some(format!("{error:#}"));self.playback=None;}
    fn bind(&mut self,index:usize,mesh:&scene::CachedNifMesh) {
        self.draws.push(index);
        if let Some(playback)=self.playback.as_mut(){if let Err(error)=playback.bind(index,mesh){self.failed(error);}}
    }
    fn apply(&mut self,draws:&mut [GpuDrawCommand]) {
        if let Some(playback)=self.playback.as_ref(){if let Err(error)=playback.apply(draws){self.failed(error);}}
    }
    fn advance(&mut self, draws: &mut [GpuDrawCommand],
        camera: Option<(&super::ears::Settings, super::ears::EarTransform)>) {
        if let Some(playback) = self.playback.as_mut() {
            if let Err(error) = playback.advance(1, draws, camera) { self.failed(error); }
        }
    }
    fn summary(&self)->serde_json::Value {
        serde_json::json!({"scene":self.scene,"entity":self.entity,"name":self.name,"draws":self.draws.len(),
            "animation":self.playback.as_ref().map(|p|p.summary()),"error":self.error,"retired":self.retired,
            "scope":"authored graph playback; gameplay inputs and full actor lifecycle remain unconnected"})
    }
}
pub(super) fn prepare_native_material(
    shaders: &mut super::d3d9_shader::Catalog,
    resources: &mut super::d3d9_material::Catalog<'_>,
    shader: &str,
    bindings: &crate::render_support::nif::MaterialBindings,
) -> Result<Arc<super::d3d9_material::Resources>, String> {
    shaders.get_material(shader, None).map_err(anyhow::Error::msg).and_then(|effect| {
        let maps = bindings.textures.iter().map(|map| super::d3d9_material::Map {
            shader: map.shader_id.is_some(), slot: map.slot, path: map.path.clone(),
        }).collect::<Vec<_>>();
        if std::env::var_os("BLOTWORX_DEBUG_MAPS").is_some() {
            eprintln!("[maps] {shader}: {:?}", bindings.textures.iter().map(|map|
                (map.shader_id, map.slot, map.uv_set, map.path.rsplit(['/', '\\']).next().unwrap_or("")))
                .collect::<Vec<_>>());
        }
        resources.prepare(effect, &maps).map(Arc::new)
    }).map_err(|error| format!("{shader}: {error:#}"))
}

type NativeMaterials=HashMap<usize,(std::sync::Weak<crate::render_support::nif::MaterialBindings>,Result<Arc<super::d3d9_material::Resources>,String>)>;
struct Bootstrap {rumble:super::input::Rumble,ear_settings:Option<super::ears::Settings>, gamepad_prompts:bool, usable_buttons:[Option<egui::TextureHandle>; 2], world_paused:bool, preferences:super::options_menu::Preferences,options_open:bool,options_tab:usize,preferences_dirty:bool,options_f6:bool,follow_camera:super::em2_follow_camera::FollowCamera,smooth:Option<Smooth>,perf:[f64;3],player_motion:super::physics::Motion,jump_latch:bool,spin_latch:bool,use_latch:bool,look_accum:[f32;2],cursor_cam:super::em2_cursor_camera::CursorCamera,mouse_captured:bool,mouse_applied:Option<bool>,audio_player:Option<super::em2_audio_player::Player>,projection_centers:Vec<Option<[f32;3]>>,dialogue_pad:u16,playtest_origin:Option<[f32;16]>,playtest_draws:HashMap<usize,[f32;16]>,playback:Option<super::input_playback::Playback>,playtest:Option<super::controller::Controller>,playtest_pad:u16,child_poses:super::em2_child_pose::State,draw_sources:Vec<super::model_body_binding::DrawSource>,movie_root:std::path::PathBuf,movie_language:String,movie_skip_seconds:Option<f32>,capture_movie_frame:Option<u32>, global_state:super::em2_global_state::State,scene_events:Option<super::scene_event_runtime::Runtime>,startup_error_reported:bool,model_bodies:Option<super::model_body_binding::State>, hidden_draws:HashSet<usize>, collision_debug:bool,collision_lines:Vec<viewport3d::GpuLineSegment>, static_collision:Option<super::scene_static_collision::Loaded>, actors:Vec<AnimatedActor>,ticks:u64,capture_requested:bool,last_frame:std::time::Instant,accumulator:f32, scripts:super::actor_scripts::Scripts, vp:Viewport3DState, draws:Vec<GpuDrawCommand>,lights:Vec<viewport3d::GpuLight>,capture:Option<std::path::PathBuf>,capture_tick:u64,
    aim_reticle: Option<egui::TextureHandle>,
    prepared_texture_animation: Option<super::em2_tex_anim::State>,
    previous_ticks: u64,
    stream_preparation: Option<StreamPreparation>,
    stream_ready: Option<(u64, PreparedStream)>,
    stream_settings: Arc<std::collections::BTreeMap<String, String>>,
    native_renderer: Arc<std::sync::Mutex<super::d3d9_draw::Renderer>>,
    sketch_material: Option<Arc<crate::render_support::nif::MaterialBindings>>,
    scene_slots: HashMap<String, usize>,
    next_scene: usize,
    last_scene_identity: u32,
    spawn_resources: super::resource_store::Store,
    spawn_animations: Arc<super::streamed_animation_resources::Catalog>,
    light_scenes: Vec<usize>,
    split_requested: bool,
    split: super::multiplayer::split_screen::LocalSplitScreen,
    multiplayer: super::multiplayer::Multiplayer,
    frame:u64, report:serde_json::Value,tx:std::sync::mpsc::Sender<Result<()>> }
impl Bootstrap {
    fn publish_spawns(&mut self) -> Result<()> {
        let Some(events) = self.scene_events.as_mut() else { return Ok(()); };
        for pending in events.take_spawns() {
            let result = self.install_spawn(&pending);
            self.scene_events.as_mut().unwrap().finish_spawn(&pending, result, &mut self.scripts)?;
        }
        Ok(())
    }

    fn install_spawn(&mut self, pending: &super::em2_spawns::Pending) -> Result<()> {
        let events = self.scene_events.as_mut().context("Spawn runtime unavailable")?;
        let world = self.static_collision.as_mut().context("Spawn collision unavailable")?;
        let mut sources = vec![pending.scene_file()];
        if pending.snap_to_ground {
            let root = &mut sources[0].objects[0];
            let mut pose = scene::get_entity_transform(root, std::slice::from_ref(root));
            let half = [1.; 3];
            let adjusted = world.collision.with_player_queries(|| super::spawn_selection::raise_from_contacts(pose.translation,
                half[1], |center| world.collision.box_contact_height(center, half, 0.05, |_| true)))?;
            if let Some(position) = adjusted {
                pose.translation = position;
                scene::set_entity_transform(root, pose);
            }
        }
        let mut names = vec![pending.name.clone()];
        let mut graph = super::em2_children::expand_from_templates(&mut sources, &mut names,
            events.spawn_templates()?, events.spawn_identity())?;
        let last_issued = super::em2_children::maximum_scene_identity(&sources);
        events.reserve_spawn_identity(last_issued);
        if sources.len() > 1 {
            let children = sources.pop().unwrap();
            sources[0].scene.extend(children.scene);
            sources[0].objects.extend(children.objects);
            names.pop();
            for link in &mut graph.links {
                link.parent_scene = 0;
                link.child_scene = 0;
            }
            for failure in &mut graph.errors { failure.scene = 0; }
        }
        let files = super::em2_spawns::load_resources(&sources[0], &mut self.spawn_resources)?;
        let entities = super::scene_event_runtime::SceneEntities::decode(&sources, &names)?;
        let mut cameras = entities.prepare_cameras(&files, Vec::new());
        let mut children = super::em2_child_pose::State::load(&graph, &sources, &files, &self.stream_settings);
        let mut actors = Vec::new();
        let mut actor_indices = HashMap::new();
        for source in &sources[0].objects {
            if !source.components.iter().any(|component| component.class_name == "AnimationComponent") { continue; }
            let id = source.link_id.to_u32();
            let mut actor = AnimatedActor::load(0, id, &source.name, &source.components, &files);
            if let Some(playback) = &mut actor.playback { playback.set_split_catalog(self.spawn_animations.clone()); }
            actor_indices.insert((0, id), actors.len());
            actors.push(actor);
        }
        let mut draws = prepare_scene_draws(&self.movie_root, &sources, &names, &files, "", &mut actors,
            &actor_indices, SceneDrawOwners::Incoming(&entities.source_owners, &mut cameras))?;
        children.bind_draws(&draws.draw_sources);
        for actor in &mut actors { actor.apply(&mut draws.draws); }
        let jigsaws = world.append_scenes(&sources, &files, pending.scene, events.player_position())?;
        let draw_base = self.draws.len();
        if let Err(error) = events.install_spawn_runtime(pending, entities, &graph, cameras, &files, draw_base,
            jigsaws, &mut self.scripts, &mut self.global_state)
        {
            for id in &sources[0].scene { world.retire_source(pending.scene, id.to_u32())?; }
            return Err(error);
        }
        self.child_poses.append(children, pending.scene, draw_base);
        for actor in &mut actors {
            actor.scene = pending.scene;
            for draw in &mut actor.draws { *draw += draw_base; }
            if let Some(playback) = &mut actor.playback { playback.rebase_draws(draw_base); }
        }
        self.actors.extend(actors);
        self.draws.extend(draws.draws);
        self.draw_sources.extend(draws.draw_sources.into_iter().map(|mut source| { source.scene = pending.scene; source }));
        self.projection_centers.extend(draws.projection_centers);
        self.hidden_draws.extend(draws.hidden_draws.into_iter().map(|index| index + draw_base));
        self.lights.extend(draws.lights);
        self.light_scenes.extend(draws.light_scenes.into_iter().map(|_| pending.scene));
        self.native_renderer.lock().unwrap().admit_materials(draws.native_materials.into_iter().collect());
        super::em2_tex_anim::admit(draws.texture_animation);
        Ok(())
    }

    fn presented_camera(&self, size:egui::Vec2)->Result<Option<super::nif_camera::Frame>> {
        let Some(events)=&self.scene_events else { return Ok(None) };
        events.playtest_camera_frame(|| Ok(self.orbit_camera(size)))
    }

    fn orbit_camera(&self, size: egui::Vec2) -> super::nif_camera::Frame {
        let vp = &self.vp;
        let (sy, cy) = vp.yaw.sin_cos();
        let (sp, cp) = vp.pitch.sin_cos();
        let direction = [-cy * cp, -sp, -sy * cp];
        let eye = std::array::from_fn(|i| vp.camera_target[i] - direction[i] * vp.distance);
        let top = (vp.fov_degrees.to_radians() * 0.5).tan();
        let right = top * (size.x / size.y.max(1.)).max(0.1);
        super::nif_camera::Frame {
            eye, direction, up: [-cy * sp, cp, -sy * sp], left: [-sy, 0., cy],
            frustum: [-right, right, top, -top, vp.near_clip, vp.far_clip], orthographic: false, native_lens: None,
        }
    }

    fn player_projector(&self, blend: Option<&([f32; 16], HashSet<usize>)>) -> Result<Option<Arc<crate::render_support::model_shadow::Frame>>> {
        use crate::render_support::model_shadow::{Caster, Frame, WorldReceivers};
        let Some(events) = &self.scene_events else { return Ok(None) };
        let source = events.playtest_player_source();
        if events.hidden_source(source.0, source.1) { return Ok(None); }
        let Some(actor) = self.actors.iter().find(|actor| (actor.scene, actor.entity) == source && !actor.retired) else { return Ok(None) };
        let mut casters = Vec::new();
        let mut bounds = Vec::new();
        let mut horizontal_min = [f32::INFINITY; 2];
        let mut horizontal_max = [f32::NEG_INFINITY; 2];
        for &index in &actor.draws {
            let draw = &self.draws[index];
            if draw.indices.is_empty() || !draw.material.as_ref().and_then(|material| material.shader.as_deref())
                .is_some_and(|shader| shader.starts_with("Gen3_Char")) { continue; }
            let model = blend.filter(|(_, indices)| indices.contains(&index)).map_or(draw.trans_mat,
                |(offset, _)| super::havok_2012_geometry::compose(offset, &draw.trans_mat));
            let (low, high) = viewport3d::transform_aabb(draw.aabb_min, draw.aabb_max, &model);
            let center = std::array::from_fn(|axis| (low[axis] + high[axis]) * 0.5);
            let radius = (0..3).map(|axis| ((high[axis] - low[axis]) * 0.5).powi(2)).sum::<f32>().sqrt();
            if !radius.is_finite() || radius <= 0. { continue; }
            for (index, axis) in [0, 2].into_iter().enumerate() {
                horizontal_min[index] = horizontal_min[index].min(low[axis]);
                horizontal_max[index] = horizontal_max[index].max(high[axis]);
            }
            bounds.push(super::scene_bounds::Sphere {center, radius});
            casters.push(Caster { vertices: draw.v_data.clone(), indices: draw.indices.clone(), model });
        }
        // Use the shared model-to-texture projector for the drop shadow. The
        // PC spotlight shadow and screen-shadow material passes are separate.
        let Some(projector) = super::projected_shadow::fit(bounds, [0., -1., 0.], 2., 200.)? else { return Ok(None) };
        Ok(Some(Arc::new(Frame {
            view_projection: viewport3d::mat4_mul(&projector.camera.projection()?, &projector.camera.view()),
            projection: [0.; 12], clip: [0.; 12], casters,
            world_receivers: Some(WorldReceivers {
                horizontal_min: horizontal_min.map(|v| v - 0.05),
                horizontal_max: horizontal_max.map(|v| v + 0.05),
                maximum_y: events.player_position()[1] + 0.15,
            }),
        })))
    }
    fn advance_playtest(&mut self,ctx:&egui::Context,first:bool)->Result<()> {
        if self.playtest.is_none() { return Ok(()); }
        let viewport = ctx.input(|input| input.viewport_rect().size());
        let camera = self.presented_camera(viewport)?;
        let camera_direction = camera.map(|frame| frame.direction);
        let aim_camera = camera.unwrap_or_else(|| self.orbit_camera(viewport));
        let Some(controller)=self.playtest.as_mut() else{return Ok(())};
        let world=self.static_collision.as_mut().context("Shared playtest collision unavailable")?;
        let events=self.scene_events.as_mut().context("Shared playtest scene unavailable")?;
        let pad=super::input::poll();
        // jump presses and right-drag camera movement are collected every drawn frame (see
        // update) and handed to the first tick that follows, so none are lost between ticks
        let jump_pending=(pad.buttons&0x1000!=0&&self.playtest_pad&0x1000==0)||self.jump_latch;
        let sensitivity = self.preferences.sensitivity * self.preferences.em2.camera_multiplier();
        let invert_y = self.preferences.invert_y;
        let mut input=ctx.input(|i|super::input::movement_controls(i,pad,jump_pending,sensitivity,invert_y,false));
        input.jump_pressed &= first;
        if first {input.camera_delta=std::mem::take(&mut self.look_accum);self.jump_latch=false;}
        // gamepad right stick: left/right inverted on request (matches the mouse)
        input.camera_stick[0]=-input.camera_stick[0];
        let mut explicit_use = first && self.use_latch;
        if first { self.use_latch = false; }
        let (mut paint, mut thinner) = ctx.input(|input| (
            pad.triggers[1] > 30 || (self.mouse_captured && input.focused && input.pointer.primary_down()),
            pad.triggers[0] > 30 || (self.mouse_captured && input.focused && input.pointer.secondary_down()),
        ));
        let mut spin_pressed = first && ((pad.buttons & 0x4000 != 0 && self.playtest_pad & 0x4000 == 0) || self.spin_latch);
        if first { self.spin_latch = false; }
        if let Some(playback)=self.playback.as_ref(){
            let replay_tick = (self.previous_ticks + self.ticks) as usize;
            let frame=playback.frames.get(replay_tick).context("EM2 playtest input recording exhausted")?;input=frame.input;explicit_use=frame.interact_pressed;spin_pressed=frame.spin_pressed;
            paint = frame.paint;
            thinner = frame.thinner;
            if let Some([x, y]) = frame.aim {
                self.cursor_cam.cursor = [2. * x - 1., 1. - 2. * y];
            }
            if let Some(answer)=frame.dialogue_choice {events.answer_playtest_dialogue(answer,&mut self.global_state,&mut self.scripts)?;}
        }
        let em2_static_world = self.multiplayer.is_static_world();
        let em2_blindfolded = self.multiplayer.settings.game_mode == super::multiplayer::game_modes::GameMode::PropHunt
            && self.multiplayer.prop_hunt.is_hunter_blindfolded(true);
        let in_sandbox = self.multiplayer.settings.game_mode == super::multiplayer::game_modes::GameMode::Sandbox;
        let em2_free_move = em2_static_world || in_sandbox;
        if self.options_open || em2_blindfolded || (!em2_free_move && events.playtest_dialogue_blocks_input()) || self.multiplayer.wants_keyboard_input() || (in_sandbox && self.multiplayer.sandbox.menu_open) {
            input = Default::default();
            explicit_use = false;
            spin_pressed = false;
            paint = false;
            thinner = false;
            if em2_blindfolded {
                self.look_accum = [0.; 2];
                controller.player.velocity = [0.0; 3];
            }
        }
        if !em2_free_move && !events.player_movement_enabled() { input.movement = [0.; 2]; }
        controller.player.script_input_restricted = if em2_free_move {
            em2_blindfolded
        } else {
            events.playtest_input_restricted()
        };
        if controller.player.script_input_restricted {explicit_use=false;input.jump_pressed=false;}

        // Use precedes Jump in the authored basic ability registration. For
        // immediate markers consume the edge only after OnUse admission.
        if !em2_static_world && (input.jump_pressed||explicit_use)&&controller.player.grounded
            && events.try_playtest_use(controller.player.position,(controller.ticks+1) as f32*super::STEP)? {
            input.jump_pressed=false;input.jump_held=false;
        }
        if !em2_free_move && self.playback.is_none() && !events.playtest_jump_enabled() {
            input.jump_pressed = false;
            input.jump_held = false;
        }
        controller.motion_enabled = !self.multiplayer.sandbox.noclip && !em2_blindfolded;
        if input.jump_pressed && controller.player.grounded && controller.motion_enabled {
            self.multiplayer.play_local_character_cue(super::multiplayer::custom_characters::CharacterAudioCue::Jump);
        }
        if spin_pressed && controller.motion_enabled {
            self.multiplayer.play_local_character_cue(super::multiplayer::custom_characters::CharacterAudioCue::Spin);
            if in_sandbox {
                self.multiplayer.sandbox.apply_attack_at(controller.player.position, 2.8, 2);
            }
        }
        self.playtest_pad=pad.buttons;
        let origin=*self.playtest_origin.get_or_insert_with(||events.playtest_player_matrix());
        controller.advance_with_tick_phases_and_camera(
            &mut &world.collision, |collision| *collision, super::STEP as f64, true, input,
            |_| Ok(camera_direction), |_, _, _, _, _, _| Ok::<_, anyhow::Error>(()),
        ).map_err(|e|anyhow::anyhow!("{e}"))?;
        let position=controller.player.position;
        events.advance_spin(world, position, controller.player.grounded, spin_pressed && controller.motion_enabled, super::STEP)?;
        let mut fire = None;
        if (paint || thinner) && controller.motion_enabled {
            let [x, y] = self.cursor_cam.cursor;
            let size = [viewport.x.round() as u32, viewport.y.round() as u32];
            let pixel = [
                ((x + 1.) * 0.5 * size[0] as f32).round() as i32,
                ((1. - y) * 0.5 * size[1] as f32).round() as i32,
            ];
            let ink = if paint { super::brush::Ink::Paint } else { super::brush::Ink::Thinner };
            fire = aim_camera.cursor_camera().window_ray(pixel, size)?.map(|ray| (ink, ray));
        }
        events.advance_brush(world, position, fire, super::STEP)?;
        if controller.motion_enabled {events.publish_playtest_player_pose(position,controller.player.yaw)?;}
        let source=events.playtest_player_source();
        if controller.motion_enabled {
            let animation = self.actors.iter_mut().find(|actor| (actor.scene, actor.entity) == source)
                .and_then(|actor| actor.playback.as_mut());
            if let Some(animation) = animation {
                if let Err(error) = animation.apply_playtest_motion(&controller.player) {
                    self.report["player_animation_error"] = serde_json::json!(format!("{error:#}"));
                }
            }
        }
        update_playtest_draw_pose(&mut self.draws,&self.draw_sources,&mut self.playtest_draws,&origin,source,&events.playtest_player_matrix())?;
        // EM2 follow camera (framed on the ground he jumped from; pulled in by walls)
        {
            let collision=&world.collision;
            let (pitch,yaw)=(controller.camera_pitch,controller.camera_yaw);
            // same orbit as the viewport: eye = target + distance * (cos y cos p, sin p, sin y cos p)
            let dir=[yaw.cos()*pitch.cos(),pitch.sin(),yaw.sin()*pitch.cos()];
            let sweep=|start:[f32;3],delta:[f32;3]|->Option<f32> {
                let hits=collision.with_player_queries(||collision.sphere_hits(start,delta,0.1)).ok()?;
                hits.iter().map(|h|h.fraction).filter(|f|f.is_finite()&&*f>=0.).min_by(|a,b|a.total_cmp(b))
            };
            let floor=|p:[f32;3],down:f32|sweep(p,[0.,-down,0.]).map(|f|p[1]-down*f);
            let blocked=|from:[f32;3],dist:f32|sweep(from,[dir[0]*dist,dir[1]*dist,dir[2]*dist]).map(|f|f*dist);
            let half_fov=(self.vp.fov_degrees.to_radians()*0.5).max(0.1);
            let (look,dist)=self.follow_camera.update(position,controller.player.grounded,dir[1],half_fov,super::STEP,floor,blocked);
            self.vp.camera_target=look;self.vp.distance=dist;self.vp.yaw=yaw;self.vp.pitch=pitch;
        }
        self.report["shared_controller_playtest"]=serde_json::json!({"enabled":true,"position":position,"ticks":controller.ticks,"yaw":controller.player.yaw,"motion_enabled":controller.motion_enabled,"shared_animation":true,"scope":"Shared EM1 controller and Box3D; provisional motion tuning/camera and relocation reset; native EM2 proxy/contact lifecycle, abilities and full GameState lifecycle pending"});
        Ok(())
    }
    fn apply_igc_controls(&mut self)->Result<()> {
        let Some(events)=self.scene_events.as_mut() else{return Ok(())};
        let source=events.playtest_player_source();let mut controller=self.playtest.as_mut();let actors=&mut self.actors;let collision=self.static_collision.as_ref();
        let ground = |position| {
            let world = &collision.context("Grounded teleport requires the admitted collision world")?.collision;
            let (start, end) = super::em2_igc_control::ground_sweep(position)?;
            let delta = std::array::from_fn(|i| end[i] - start[i]);
            let mut hits = world.with_player_queries(|| world.sphere_hits(start, delta, 0.01))?;
            hits.sort_by(|a, b| a.fraction.total_cmp(&b.fraction));
            let hits = hits.into_iter().map(|hit| Ok((hit.position[1], hit.normal[1], world.simulation_filter_word(hit.shape)?)))
                .collect::<Result<Vec<_>>>()?;
            super::em2_igc_control::grounded_position(start, hits)
        };
        let mut relocated=false;
        let count=events.apply_playtest_igc_controls(|write|{
            let controller=controller.as_deref_mut().context("IGC control requires the admitted shared-playtest controller")?;
            match write {
                super::em2_igc_control::PlayerWrite::Motion(enabled)=>controller.motion_enabled=enabled,
                super::em2_igc_control::PlayerWrite::Facing(yaw)=>controller.player.accept_script_facing(yaw),
                super::em2_igc_control::PlayerWrite::FallFromAir=>{
                    controller.player.accept_script_relocation(controller.player.position,controller.player.yaw);
                },
                super::em2_igc_control::PlayerWrite::Pose {position,rotation,ground_snap}=>{
                    let position=if ground_snap { ground(position)? } else { position };
                    // Shared reset adapter, not a claim of native EM2 proxy/
                    // contact-notification parity. Position is preserved and
                    // orientation uses the reference-validated conversion.
                    relocated|=position!=controller.player.position;
                    controller.player.accept_script_relocation(position,rotation[2].atan2(rotation[8]));
                    return Ok(Some(position));
                },
                super::em2_igc_control::PlayerWrite::AnimationClip{resource,node}=>{
                    let actor=actors.iter_mut().find(|a|(a.scene,a.entity)==source).context("IGC clip owner has no animation actor")?;
                    actor.playback.as_mut().context("IGC clip owner has no initialized graph")?.link_pc_clip(&resource,&node)?;
                },
                super::em2_igc_control::PlayerWrite::AnimationEvent(name)=>{
                    let actor=actors.iter_mut().find(|a|(a.scene,a.entity)==source).context("IGC event owner has no animation actor")?;
                    actor.playback.as_mut().context("IGC event owner has no initialized graph")?.queue_pc_event(&name)?;
                },
                super::em2_igc_control::PlayerWrite::AnimationCulling(enabled)=>{
                    let actor=actors.iter_mut().find(|a|(a.scene,a.entity)==source).context("IGC culling owner has no animation actor")?;
                    actor.playback.as_mut().context("IGC culling owner has no initialized animation graph")?.set_animation_culling(enabled);
                },
            }Ok(None)
        })?;
        events.apply_entity_teleports(ground)?;
        if relocated {
            self.follow_camera.reset();
            self.smooth=None;
        }
        if let Some([Some(distance),Some(yaw),Some(pitch),Some(height),_])=events.take_follow_camera_snap() {
            self.follow_camera.snap_framing(distance,height);
            if let Some(controller)=controller.as_mut() {
                controller.camera_yaw=yaw;
                controller.camera_pitch=pitch.clamp(controller.pitch_limits[0],controller.pitch_limits[1]);
            }
            self.smooth=None;
        }
        if count>0 {
            let origin=self.playtest_origin.as_ref().context("IGC control has no original player draw pose")?;
            update_playtest_draw_pose(&mut self.draws,&self.draw_sources,&mut self.playtest_draws,origin,source,&events.playtest_player_matrix())?;
        }Ok(())
    }
}
#[derive(Clone,Copy)]
struct Snap {pose:[f32;16],target:[f32;3],distance:f32,yaw:f32,pitch:f32}
struct Smooth {prev:Snap,cur:Snap}
fn update_playtest_draw_pose(draws:&mut [GpuDrawCommand],sources:&[super::model_body_binding::DrawSource],originals:&mut HashMap<usize,[f32;16]>,origin:&[f32;16],source:(usize,u32),pose:&[f32;16])->Result<()> {
    let delta=super::model_body_binding::delta(origin,pose)?;
    for (index,(draw,identity)) in draws.iter_mut().zip(sources).enumerate() {
        if (identity.scene,identity.entity)==source {
            let original=originals.entry(index).or_insert(draw.trans_mat);
            draw.trans_mat=super::havok_2012_geometry::compose(&delta,original);
        }
    }Ok(())
}
impl Bootstrap {
    fn on_exit(&mut self,gl:Option<&eframe::glow::Context>) {
        if let (Some(gl),Some(backend))=(gl,&self.vp.native_material) {unsafe {backend.lock().unwrap().destroy(gl);}}
    }
    fn poll_stream_preparation(&mut self, context: &egui::Context) {
        let Some(events) = &mut self.scene_events else { return; };
        if let Some((serial, receiver)) = self.stream_preparation.take() {
            let result = match receiver.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => { self.stream_preparation = Some((serial, receiver)); return; }
                Err(mpsc::TryRecvError::Disconnected) => Err(anyhow::anyhow!("EM2 stream preparation worker stopped")),
            };
            if events.accepts_stream_preparation(serial) {
                match result {
                    Ok(mut prepared) => {
                        for (path, catalog, playback) in prepared.banks.drain(..) {
                            if events.admit_stream_bank(&path, catalog) {
                                if let Some(player) = &mut self.audio_player { player.admit_bank(playback); }
                            }
                        }
                        self.stream_ready = Some((serial, prepared));
                    }
                    Err(error) => events.finish_stream_preparation(serial, Err(error)),
                }
            }
        }
        if let Some((serial, ready)) = self.stream_ready.take() {
            if events.accepts_stream_preparation(serial) {
                let outgoing: HashSet<_> = self.scene_slots.iter().filter_map(|(name, index)|
                    (!ready.active_scenes.contains(name)).then_some(*index)).collect();
                if let Some(world) = self.static_collision.as_ref() {
                    if let Some(p2_ctrl) = self.split.p2_controller.as_ref() {
                        if world.support_scene(p2_ctrl.player.position).is_some_and(|scene| outgoing.contains(&scene)) {
                            self.split.relocate_before_area_unload(&world.collision, events.player_position(), None);
                        }
                    }
                }
                if self.static_collision.as_ref().and_then(|world| world.support_scene(events.player_position()))
                    .is_some_and(|scene| outgoing.contains(&scene)) {
                    self.stream_ready = Some((serial, ready));
                    return;
                }
                let result = self.spawn_resources.admit_packs(&ready.admitted_archives)
                    .and_then(|_| self.install_stream_world(ready.scene, &outgoing, &ready.active_scenes))
                    .map(|()| ready.reports);
                let installed = result.is_ok();
                let events = self.scene_events.as_mut().unwrap();
                events.finish_stream_preparation(serial, result);
                if installed { events.mark_stream_published(serial); }
            }
        }
        let events = self.scene_events.as_mut().unwrap();
        let Some(request) = events.begin_stream_preparation() else { return; };
        let serial = request.serial;
        let resident = self.scene_slots.keys().cloned().collect();
        let last_identity = self.last_scene_identity;
        let settings = self.stream_settings.clone();
        let camera_targets = events.stream_camera_targets();
        let root = self.movie_root.clone();
        let language = self.movie_language.clone();
        let context = context.clone();
        let (sender, receiver) = mpsc::channel();
        self.stream_preparation = Some((serial, receiver));
        #[cfg(target_os = "emscripten")]
        {
            let result = prepare_stream_resources(&root, &language, request, resident, last_identity, settings, camera_targets);
            let _ = sender.send(result);
            context.request_repaint();
        }
        #[cfg(not(target_os = "emscripten"))]
        std::thread::spawn(move || {
            let result = prepare_stream_resources(&root, &language, request, resident, last_identity, settings, camera_targets);
            let _ = sender.send(result);
            context.request_repaint();
        });
    }

    fn install_stream_world(&mut self, incoming: Option<PreparedScene>, outgoing: &HashSet<usize>,
        active: &HashSet<String>) -> Result<()> {
        let events = self.scene_events.as_mut().unwrap();
        let collision = self.static_collision.as_mut().context("EM2 stream requires a collision world")?;
        let mut admitted = 0;
        let mut retired: Vec<_> = self.scene_slots.iter().filter_map(|(name, index)|
            outgoing.contains(index).then(|| name.clone())).collect();
        retired.sort();
        let jigsaw_paint = if let Some(scene) = &incoming {
            events.validate_stream_entities(&scene.entities, outgoing)?;
            collision.append_scenes(&scene.sources, &scene.files, self.next_scene, events.player_position())?
        } else { Vec::new() };
        events.retire_stream_owners(outgoing, &mut self.scripts)?;
        events.flush_collision_retirements(|scene, entity| collision.retire_source(scene, entity).map(|_| ()))?;
        for (index, source) in self.draw_sources.iter().enumerate() {
            if outgoing.contains(&source.scene) || events.is_retired_source(source.scene, source.entity) {
                self.hidden_draws.insert(index);
                self.draws[index].release_retired_assets();
            }
        }
        for actor in &mut self.actors {
            if events.is_retired_source(actor.scene, actor.entity) { actor.retire(&mut self.draws, &mut self.hidden_draws); }
        }
        let (scenes, lights) = std::mem::take(&mut self.light_scenes).into_iter().zip(std::mem::take(&mut self.lights))
            .filter(|(scene, _)| !outgoing.contains(scene)).unzip();
        self.light_scenes = scenes;
        self.lights = lights;
        self.scene_slots.retain(|_, index| !outgoing.contains(index));
        let mut mounted = Vec::new();
        if let Some(PreparedScene {names, files, graph, entities, cameras, children, mut actors, draws, last_identity, ..}) = incoming {
            let scene_base = self.next_scene;
            let draw_base = self.draws.len();
            admitted = events.install_stream_entities(entities, &graph, cameras, &files, jigsaw_paint, scene_base, draw_base,
                &mut self.scripts, &mut self.global_state)?;
            self.child_poses.append(children, scene_base, draw_base);
            for actor in &mut actors {
                actor.scene += scene_base;
                for draw in &mut actor.draws { *draw += draw_base; }
                if let Some(character) = &mut actor.playback { character.rebase_draws(draw_base); }
            }
            self.actors.extend(actors);
            self.draws.extend(draws.draws);
            self.draw_sources.extend(draws.draw_sources.into_iter().map(|mut source| { source.scene += scene_base; source }));
            self.projection_centers.extend(draws.projection_centers);
            self.hidden_draws.extend(draws.hidden_draws.into_iter().map(|index| index + draw_base));
            self.lights.extend(draws.lights);
            self.light_scenes.extend(draws.light_scenes.into_iter().map(|index| index + scene_base));
            self.native_renderer.lock().unwrap().admit_materials(draws.native_materials.into_iter().collect());
            super::em2_tex_anim::admit(draws.texture_animation);
            self.next_scene += names.len();
            self.last_scene_identity = last_identity;
            for (offset, name) in names.iter().map(|name| scene_key(name)).enumerate() {
                if active.contains(&name) { self.scene_slots.insert(name.clone(), scene_base + offset); mounted.push(name); }
            }
        }
        if self.collision_debug { self.collision_lines = collision_overlay(Some(collision), self.model_bodies.as_ref()); }
        self.report["stream_world"] = serde_json::json!({"mounted":mounted,"retired":retired,"entities":admitted,
            "draw_slots":self.draws.len(),"collision":collision.report,"player_position":events.player_position()});
        Ok(())
    }

    fn update(&mut self, ui: &mut egui::Ui, movie_player: &mut Option<super::movie::Player>,
        pause: &mut super::launcher::PauseMenu,
        #[cfg(feature = "blotworx-ui-render")]
        pc_hud: &mut Option<super::ui_movie::PcStage>,
    ) {

        let ctx=ui.ctx().clone();
        self.poll_stream_preparation(&ctx);
        if self.world_paused && super::launcher::is_hosted(&ctx)
            && ctx.input(|input| input.key_pressed(egui::Key::F10)) {
            super::launcher::open_em2_levels(&ctx);
            return;
        }
        let pad = super::input::poll();
        if pad.buttons != 0 || pad.left != [0.; 2] || pad.right != [0.; 2] {
            self.gamepad_prompts = true;
        } else if ctx.input(|input| [egui::Key::W, egui::Key::A, egui::Key::S, egui::Key::D, egui::Key::Space]
            .iter().any(|&key| input.key_pressed(key))) {
            self.gamepad_prompts = false;
        }
        let size=ui.available_size();
        if size.x>0.&&size.y>0. {
            if let Some(events)=self.scene_events.as_mut() {
                if let Err(error)=events.publish_camera_renderer(size.x/size.y){self.report["default_camera_error"]=serde_json::json!(format!("{error:#}"));}
            }
        }
        if ctx.input(|input|input.key_pressed(egui::Key::F3)) {
            self.collision_debug=!self.collision_debug;
            self.collision_lines=if self.collision_debug {collision_overlay(self.static_collision.as_ref(),self.model_bodies.as_ref())}else{Vec::new()};
        }
        // Blotworx F10 options menu (the same panel and preferences as the EM1 front end)
        {
            let before=serde_json::to_vec(&self.preferences).unwrap_or_default();
            let (mut open,mut tab)=(self.options_open,self.options_tab);
            let mut playtest_toggle=false;let mut respawn=false;
            let mut collision=self.collision_debug;let mut post=crate::render_support::em2_post::enabled();let mut exact=super::d3d9_draw::exact_sh();
            let playing=self.playtest.is_some();
            let mut split_toggle = false;
            let mut split_horiz = self.split.horizontal;
            let split_active = self.split.active;
            super::options_menu::panel(&ctx,&mut open,&mut tab,|ui,selected|match selected {
                0=>{
                    ui.add(egui::Slider::new(&mut self.preferences.em2_brightness, 0..=100).text("Display brightness"));
                    self.preferences.graphics(ui);
                },
                1=>{let _=self.preferences.display_controls(ui,&ctx);},
                2=>{
                    if ui.button(if playing {"Stop playtest · F6"} else {"Start playtest · F6"}).clicked(){playtest_toggle=true;}
                    if ui.add_enabled(playing,egui::Button::new("Respawn")).clicked(){respawn=true;}
                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui.button(if split_active { "Leave Local Split-Screen (F7)" } else { "Join Local Split-Screen P2 (F7)" }).clicked() {
                            split_toggle = true;
                        }
                        ui.checkbox(&mut split_horiz, "Horizontal Split");
                    });
                },
                3=>{
                    ui.checkbox(&mut collision,"Collision overlay · F3");
                    ui.checkbox(&mut post,"EM2 bloom and colour correction");
                    ui.checkbox(&mut exact,"Game character lighting (runtime light list)");
                },
                4=>{
                    self.multiplayer.draw_lobby_contents(ui, &ctx);
                },
                _=>{},
            });
            self.split.horizontal = split_horiz;
            if split_toggle {
                if self.split.active {
                    self.split.leave();
                    self.split_requested = false;
                } else if let Some(ctrl) = self.playtest.as_ref() {
                    self.split.join(ctrl.player.position, ctrl.player.yaw, self.player_motion.clone(), self.preferences.fov);
                    self.split_requested = true;
                }
            }
            if open&&!self.options_open {self.mouse_captured=false;}
            self.options_open=open;self.options_tab=tab;
            crate::render_support::em2_post::set_enabled(post);super::d3d9_draw::set_exact_sh(exact);
            if collision!=self.collision_debug {
                self.collision_debug=collision;
                self.collision_lines=if collision {collision_overlay(self.static_collision.as_ref(),self.model_bodies.as_ref())}else{Vec::new()};
            }
            if respawn {
                let restarting = self.scene_events.as_mut()
                    .is_some_and(|events| events.request_checkpoint_restore());
                if !restarting {
                    if let Some(controller) = self.playtest.as_mut() {
                        controller.respawn();
                    }
                }
            }
            self.options_f6=playtest_toggle;
            if serde_json::to_vec(&self.preferences).unwrap_or_default()!=before {self.preferences_dirty=true;}
            if self.preferences_dirty && !ctx.input(|i|i.pointer.any_down()) {
                match self.preferences.save(){Ok(())=>self.preferences_dirty=false,Err(error)=>self.report["settings_error"]=serde_json::json!(format!("{error:#}"))}
            }
            // apply the preferences the same way the EM1 front end does (with scene-aware Remix presets)
            let scene_name = self.report["startup_state"].as_str().unwrap_or("");
            self.vp.finish=self.preferences.grade_for_scene(scene_name);
            self.vp.smooth_textures=self.preferences.smooth_textures;
            self.vp.surfaces=self.preferences.surface_for_scene(scene_name);
            self.vp.fov_degrees=self.preferences.fov;
        }
        let paused = self.capture.is_none()
            && pause.update(&ctx, !self.options_open && movie_player.is_none() && !self.multiplayer.is_chat_open());
        let vibration = self.scene_events.as_ref()
            .filter(|_| !paused && movie_player.is_none() && ctx.input(|input| input.focused))
            .map_or([0.; 4], |events| events.rumble_remaining());
        self.rumble.update(vibration);
        if paused != self.world_paused {
            self.world_paused = paused;
            if let Some(audio) = self.audio_player.as_ref() { audio.set_paused(paused); }
            if paused {
                self.mouse_captured = false;
                self.jump_latch = false;
                self.spin_latch = false;
                self.use_latch = false;
                self.look_accum = [0.; 2];
                self.accumulator = 0.;
            }
        }
        self.report["collision"]["overlay"]=serde_json::json!({"enabled":self.collision_debug,"segments":self.collision_lines.len(),"mode":"static geometry (green), model-bound dynamic sources (magenta); excludes radius expansion"});
        if !paused && movie_player.is_none() {
            if let Some(request)=self.scene_events.as_mut().and_then(|events|events.movies.pending.take()) {
                *movie_player=Some(super::movie::Player::with_audio_selection(self.movie_root.clone(),request,self.movie_skip_seconds,
                    super::movie_tracks::Selection::PcLanguage(self.movie_language.clone())));
                if let Some(audio) = &self.audio_player { audio.set_paused(true); }
                self.accumulator=0.;self.last_frame=std::time::Instant::now();
                if let Some(events)=self.scene_events.as_ref(){self.report["scene_events"]["world"]=events.summary();}
            }
        }
        if let Some(movie)=movie_player.as_mut() {
            self.rumble.update([0.; 4]);
            movie.set_subtitles(self.preferences.em2.subtitles);
            let held = if let Some(playback) = &self.playback {
                let replay_tick = (self.previous_ticks + self.ticks) as usize;
                playback.frames.get(replay_tick).is_some_and(|frame| frame.movie_skip_held)
            } else {
                pad.buttons & 0x1000 != 0 || ctx.input(|input| {
                    input.key_down(egui::Key::Space) || input.key_down(egui::Key::Enter) || input.key_down(egui::Key::Escape)
                })
            };
            let button = self.usable_buttons[usize::from(self.gamepad_prompts)].as_ref();
            egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
                if self.capture_requested { movie.show_frozen(ui); }
                else { movie.show_pc(ui, held, button); }
            });
            let completed=movie.completed;
            let ready=movie.error.is_some() || self.capture_movie_frame.is_some_and(|frame|movie.frame.is_some_and(|current|current>=frame))
                || (completed && self.capture_movie_frame.is_some());
            self.report["movie"]=movie.summary();
            if let Some(error)=&movie.error {ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!("Blotworx Engine - movie blocked: {error}")));}
            if completed && !self.capture_requested {
                if let Some(events)=self.scene_events.as_mut() {
                    events.movies.completed+=1;events.movies.last_completed=Some(movie.request.filename.clone());
                    self.report["scene_events"]["world"]=events.summary();
                }
                *movie_player = None;
                if let Some(audio) = &self.audio_player { audio.set_paused(false); }
                ctx.send_viewport_cmd(egui::ViewportCommand::Title("Blotworx Engine - Epic Mickey 2".into()));
                self.playtest_pad = pad.buttons;
                self.dialogue_pad = pad.buttons;
                self.accumulator = 0.;
            }
            self.last_frame=std::time::Instant::now();
            self.finish_capture(&ctx,ready,movie_player.as_ref().and_then(|movie| movie.frame));ctx.request_repaint();return;
        }
        if !paused && (ctx.input(|i|i.key_pressed(egui::Key::F6))||std::mem::take(&mut self.options_f6)) {
            if self.playtest.is_some(){self.playtest=None;}
            else if self.static_collision.is_some() {
                if let Some(events)=self.scene_events.as_ref(){
                    let mut c=super::controller::Controller::new(super::physics::Player::new(events.player_position(),self.player_motion.clone()));
                    let pose=events.playtest_player_matrix();c.player.yaw=pose[8].atan2(pose[10]);c.pitch_limits=self.cursor_cam.settings.pitch_limits();c.camera_yaw=self.vp.yaw;c.camera_pitch=self.vp.pitch;self.playtest=Some(c);
                }
            }
            if self.playtest.is_some(){if let Some(events)=self.scene_events.as_mut(){if let Err(error)=events.enable_playtest_dialogue(&self.movie_root,&self.movie_language){self.report["dialogue_error"]=serde_json::json!(format!("{error:#}"));self.playtest=None;}}}
            self.report["shared_controller_playtest"]=serde_json::json!({"enabled":self.playtest.is_some(),"scope":"Shared EM1 controller and Box3D; temporary EM1 motion tuning, EM2 animation/abilities/script input gates and native camera remain pending"});
        }
        if self.playtest.is_some()&&self.capture.is_none() {
            // EM2 PC mouse camera: the mouse is captured and moves a cursor inside a box in the
            // middle of the screen; movement past the box's edge turns the camera (see
            // em2_cursor_camera). While captured the OS cursor is hidden and held at the centre of
            // the window; Esc releases it, clicking the window captures it again.
            let ui_busy = self.options_open
                || self.multiplayer.wants_keyboard_input()
                || (self.multiplayer.settings.game_mode == super::multiplayer::game_modes::GameMode::Sandbox
                    && self.multiplayer.sandbox.menu_open);
            let (space,use_key,spin,escape,click,motion,dt,half,center)=ctx.input(|i|(
                i.key_pressed(egui::Key::Space),
                i.key_pressed(egui::Key::E),
                i.key_pressed(egui::Key::Q) || i.key_pressed(egui::Key::F),
                i.key_pressed(egui::Key::Escape),
                i.pointer.primary_pressed(),i.pointer.motion().unwrap_or_default(),i.stable_dt,i.viewport_rect().size()*0.5,i.viewport_rect().center()));
            if space && !paused && !ui_busy {self.jump_latch=true;}
            if use_key && !paused && !ui_busy {self.use_latch=true;}
            if spin && !paused && !ui_busy {self.spin_latch=true;}
            if escape || ui_busy {self.mouse_captured=false;} else if click&&!paused&&!self.mouse_captured&&!ui_busy {self.mouse_captured=true;}
            if self.mouse_captured&&ctx.input(|i|i.focused) {ctx.send_viewport_cmd(egui::ViewportCommand::CursorPosition(center));}
            if self.mouse_applied!=Some(self.mouse_captured) {
                self.mouse_applied=Some(self.mouse_captured);
                ctx.send_viewport_cmd(egui::ViewportCommand::CursorGrab(if self.mouse_captured {egui::CursorGrab::Confined} else {egui::CursorGrab::None}));
                ctx.send_viewport_cmd(egui::ViewportCommand::CursorVisible(!self.mouse_captured));
            }
            if self.mouse_captured {
                let cursor_speed = self.preferences.em2.cursor_multiplier();
                let turn=self.cursor_cam.update([motion.x * cursor_speed, motion.y * cursor_speed],[half.x,half.y],dt);
                let sens=self.preferences.sensitivity * self.preferences.em2.camera_multiplier();
                let vertical=if self.preferences.invert_y {-1.} else {1.};
                self.look_accum[0]-=turn[0]*sens;self.look_accum[1]+=turn[1]*sens*vertical;
            }
        }
        if paused || self.options_open {
            self.playtest_pad = pad.buttons;
        }
        let elapsed=self.last_frame.elapsed().as_secs_f32();self.last_frame=std::time::Instant::now();
        let ticks=if paused { 0 } else if self.capture.is_some(){u64::from(!self.capture_requested)}else{self.accumulator+=elapsed.min(0.25);let ticks=(self.accumulator/super::STEP).floor() as u64;self.accumulator-=ticks as f32*super::STEP;ticks};
        let sim_started=std::time::Instant::now();
        self.perf[1]+=1.;self.perf[2]+=elapsed as f64*1000.;
        if ticks>0 {
            for simulation_tick in 0..ticks {
                if let Some(events)=self.scene_events.as_ref() {
                    let profiles=events.pc_render_profiles();
                    let result=profiles.lock().map_err(|_|anyhow::anyhow!("Render-profile state lock poisoned")).and_then(|mut state|state.advance_numeric());
                    if let Err(error)=result {self.report["render_profile_transition_error"]=serde_json::json!(format!("{error:#}"));}
                }
                if let Err(error)=self.advance_playtest(&ctx,simulation_tick==0){
                    log_script_error("Playtest controller error",&format!("{error:#}"));
                    self.report["shared_controller_playtest"]["error"]=serde_json::json!(format!("{error:#}"));self.playtest=None;
                }
                let em2_static = self.multiplayer.is_static_world() && self.ticks > 2;
                if !em2_static {
                    if let Some(events)=self.scene_events.as_mut() {
                        let position=events.player_position();
                        if let Err(error)=events.step((self.ticks+1) as f32*super::STEP,super::STEP,position,&mut self.scripts,&mut self.global_state) {log_script_error("Scene event error",&format!("{error:#}"));self.report["scene_events"]["error"]=serde_json::json!(format!("{error:#}"));}
                        if events.take_cursor_center_request() { self.cursor_cam.center(); }
                        if events.checkpoint_restore_requested() {
                            self.ticks += 1;
                            ctx.request_repaint();
                            return;
                        }
                        let retired=events.flush_collision_retirements(|scene,entity| {
                            self.static_collision.as_mut().context("Collision retirement requires the admitted collision world")?.retire_source(scene,entity)?;Ok(())
                        });
                        match retired {
                            Ok(count) if count>0=>{
                                for (index,(draw,source)) in self.draws.iter_mut().zip(&self.draw_sources).enumerate() {
                                    if events.is_retired_source(source.scene,source.entity){self.hidden_draws.insert(index);draw.release_retired_assets();}
                                }
                                if let Some(collision)=self.static_collision.as_ref(){self.report["collision"]["world"]=collision.report.clone();}
                                if self.collision_debug{self.collision_lines=collision_overlay(self.static_collision.as_ref(),self.model_bodies.as_ref());}
                            }
                            Err(error)=>{log_script_error("Entity retirement error",&format!("{error:#}"));self.report["scene_events"]["retirement_error"]=serde_json::json!(format!("{error:#}"))},
                            _=>{}
                        }
                        if let Err(error) = events.flush_collision_membership(|scene, entity, present| {
                            self.static_collision.as_mut().context("Collision membership requires the admitted collision world")?
                                .set_source_in_world(scene, entity, present)
                        }) {
                            log_script_error("Physics membership error", &format!("{error:#}"));
                            self.report["scene_events"]["collision_membership_error"] = serde_json::json!(format!("{error:#}"));
                        }
                        if let Some(world) = &mut self.static_collision {
                            if let Err(error) = events.flush_script_body_positions(world) {
                                log_script_error("Script body movement error", &format!("{error:#}"));
                                self.report["scene_events"]["script_body_movement_error"] = serde_json::json!(format!("{error:#}"));
                            }
                            if let Err(error) = events.flush_jigsaw_paint(world) {
                                log_script_error("Jigsaw paint error", &format!("{error:#}"));
                                self.report["scene_events"]["jigsaw_error"] = serde_json::json!(format!("{error:#}"));
                            }
                        }
                        if let Some(error)=events.halted(){log_script_error("Script halted",error);}
                        if !self.startup_error_reported {if let Some(error)=events.halted(){ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!("Blotworx Engine - startup blocked: {error}")));self.startup_error_reported=true;}}
                        for error in events.source_errors() { log_script_error("Script source error", &error.to_string()); }
                    }
                    if let Err(error) = self.publish_spawns() {
                        log_script_error("Spawn lifecycle error", &format!("{error:#}"));
                        self.report["scene_events"]["spawn_error"] = serde_json::json!(format!("{error:#}"));
                    }
                    if let Err(error)=self.apply_igc_controls() {log_script_error("IGC control error",&format!("{error:#}"));self.report["scene_events"]["igc_control_error"]=serde_json::json!(format!("{error:#}"));}
                }
                if let Some(events)=self.scene_events.as_mut() {
                    let emitter_materials = events.drain_emitter_materials();
                    if !emitter_materials.is_empty() { self.native_renderer.lock().unwrap().admit_materials(emitter_materials); }
                    if let Some(world) = &self.static_collision {
                        if let Err(error) = events.advance_patrols(super::STEP, &world.collision) {
                            self.report["scene_events"]["patrol_error"] = serde_json::json!(format!("{error:#}"));
                        }
                    }
                    events.apply_patrol_animation(|(scene, entity), previous, speed, maximum| {
                        if let Some(actor) = self.actors.iter_mut().find(|actor| (actor.scene, actor.entity) == (scene, entity)) {
                            if let Some(playback) = &mut actor.playback { playback.apply_patrol_motion(previous, speed, maximum)?; }
                        }
                        Ok(())
                    });
                    events.apply_animation_writes(|scene,entity,id,value| {
                        let actor=self.actors.iter_mut().find(|a|a.scene==scene&&a.entity==entity).context("Player tool owner has no animation actor")?;
                        actor.playback.as_mut().context("Player tool owner has no initialized behavior graph")?.set_pc_bool(id,value)
                    });
                    events.apply_script_animation(|scene, entity, event| {
                        let actor = self.actors.iter_mut().find(|actor| (actor.scene, actor.entity) == (scene, entity))
                            .context("Script animation owner has no actor")?;
                        actor.playback.as_mut().context("Script animation owner has no loaded behavior graph")?.queue_pc_event(event)
                    });
                }
                let ear_camera = self.ear_settings.as_ref().map(|settings| {
                    let camera = self.presented_camera(size).ok().flatten()
                        .map(|frame| frame.ear_camera()).unwrap_or_else(|| {
                            let (sy, cy) = self.vp.yaw.sin_cos();
                            let (sp, cp) = self.vp.pitch.sin_cos();
                            let direction = [cy * cp, sp, sy * cp];
                            super::ears::EarTransform {
                                rotation: [[-sy, -cy * sp, -cy * cp], [0., cp, -sp], [cy, -sy * sp, -sy * cp]],
                                position: std::array::from_fn(|axis| self.vp.camera_target[axis] + direction[axis] * self.vp.distance),
                            }
                        });
                    (settings, camera)
                });
                let mut sounds=Vec::new();
                for actor in &mut self.actors {
                    if self.scene_events.as_ref().is_some_and(|events|events.is_retired_source(actor.scene,actor.entity)) {
                        actor.retire(&mut self.draws,&mut self.hidden_draws);
                    } else {
                        actor.advance(&mut self.draws, ear_camera);
                        // sounds attached to the animation clips (footsteps, jump, land...)
                        if let Some(playback)=actor.playback.as_ref() {
                            for name in playback.sound_triggers() {sounds.push((actor.scene,actor.entity,name));}
                            if let Some(events) = self.scene_events.as_mut().filter(|events| {
                                events.spin_active() && events.playtest_player_source() == (actor.scene, actor.entity)
                            }) {
                                if playback.delivered_event("EVENT_Stop_SpinAttack") { events.stop_spin_animation(); }
                            }
                            if let Some(path)=std::env::var_os("BLOTWORX_SOUND_LOG") {
                                if actor.name==self.report["player"]["entity"].as_str().unwrap_or("") {
                                    let events=playback.delivered_event_names();let triggers=playback.sound_triggers();
                                    if !events.is_empty()||!triggers.is_empty() {
                                        use std::io::Write;
                                        if let Ok(mut f)=std::fs::OpenOptions::new().create(true).append(true).open(path) {let _=writeln!(f,"{} events={:?} sounds={:?}",self.ticks,events,triggers);}
                                    }
                                }
                            }
                        }
                    }
                }
                if let Some(events)=self.scene_events.as_mut() {
                    for (scene,entity,name) in sounds {let _=events.post_actor_sound(scene,entity,&name);}
                }
                if let Some(events)=self.scene_events.as_mut() {
                    if let Err(error) = events.apply_script_draws(&mut self.draws, &self.draw_sources) {
                        log_script_error("Script transform publication", &format!("{error:#}"));
                        self.report["scene_events"]["script_draw_error"] = serde_json::json!(format!("{error:#}"));
                    }
                    if let Err(error)=events.apply_gamebryo_models(&mut self.draws){self.report["gamebryo_model_error"]=serde_json::json!(format!("{error:#}"));}
                    events.apply_material_registers(&mut self.draws, &self.draw_sources);
                    let actors=&self.actors;
                    let writes=self.child_poses.update(|s,id|events.source_live(s,id),|s,id|events.source_pose(s,id),|s,id,name| {
                        actors.iter().find(|a|a.scene==s&&a.entity==id).map(|a|a.playback.as_ref().context("Attachment actor playback unavailable").and_then(|p|p.bone_pose(name))).transpose()
                    },&mut self.draws);
                    for write in &writes {events.publish_child_pose(write);}
                    self.report["child_poses"]=self.child_poses.summary();
                }
                // NiTimeSyncController receives the same raw model-update
                // time as this simulation pass, independently of render frames.
                let model_time=(self.ticks+1) as f32*super::STEP;
                for (draw,source) in self.draws.iter_mut().zip(&self.draw_sources) {
                    if let Some(clock)=draw.shader_time.as_mut() {
                        let live=self.scene_events.as_ref().is_none_or(|events|events.source_live(source.scene,source.entity));
                        if let Err(error)=clock.update(model_time,live) {self.report["shader_time_error"]=serde_json::json!(format!("{error:#}"));}
                    }
                }
                // scrolling clouds/water etc. on the game's shaders (NiTextureTransformController)
                super::em2_tex_anim::advance(model_time);
                self.report["actors"]=serde_json::json!(self.actors.iter().map(AnimatedActor::summary).collect::<Vec<_>>());
                for (name,field) in [(self.report["player"]["entity"].as_str().unwrap_or("").to_owned(),"player"),
                                     (self.report["companion"]["entity"].as_str().unwrap_or("").to_owned(),"companion")] {
                    if let Some(actor)=self.actors.iter().find(|actor|actor.name==name) {
                        self.report[field]["animation"]=actor.playback.as_ref().map(|c|c.summary()).unwrap_or(serde_json::Value::Null);
                        self.report[field]["animation_error"]=serde_json::json!(actor.error);
                    }
                }
                self.ticks+=1;
                // remember this tick's player pose and camera so drawn frames can blend between ticks
                if self.playtest.is_some() {
                    if let Some(events)=self.scene_events.as_ref() {
                        let now=Snap {pose:events.playtest_player_matrix(),target:self.vp.camera_target,distance:self.vp.distance,yaw:self.vp.yaw,pitch:self.vp.pitch};
                        self.smooth=Some(match self.smooth.take() {Some(s)=>Smooth {prev:s.cur,cur:now},None=>Smooth {prev:now,cur:now}});
                    }
                }
                if self.scene_events.as_ref().is_some_and(|events|events.movies.pending.is_some()){break;}
            }
            self.report["global_state"]=self.global_state.summary();
            self.report["scripts"]["scheduler"]=self.scripts.task_snapshot();
            self.report["scripts"]["memory"]=serde_json::json!(self.scripts.memory_summary());
            match self.scripts.queued_world_commands() {
                Ok(count)=>self.report["scripts"]["queued_world_commands"]=serde_json::json!(count),
                Err(error)=>self.report["scripts"]["queue_error"]=serde_json::json!(format!("{error:#}")),
            }
        }
        self.perf[0]+=sim_started.elapsed().as_secs_f64()*1000.;
        // Runtime SH lights for character shading (the 360's per-object light list)
        if let Some(events)=self.scene_events.as_mut() {
            let (records,error)=events.sh_light_records();
            static REPORTED:std::sync::atomic::AtomicBool=std::sync::atomic::AtomicBool::new(false);
            if !REPORTED.swap(true,std::sync::atomic::Ordering::Relaxed) {
                eprintln!("[sh] {} runtime SH lights{}",records.len(),error.map(|e|format!("; error: {e}")).unwrap_or_default());
                if let Some(path)=std::env::var_os("BLOTWORX_LIGHT_DUMP") {events.dump_lights(std::path::Path::new(&path));}
                if let Ok(spec)=std::env::var("BLOTWORX_ENTITY_DUMP") {events.dump_entities(&spec);}
            }
            super::d3d9_draw::set_scene_sh_lights(records);
            super::d3d9_draw::set_scene_direct_lights(events.pc_direct_lights());
            // Active render profile -> EM2 post-processing values (see render_support/em2_post.rs)
            let params=events.pc_render_profiles().lock().ok().and_then(|state|state.current().map(|s|{
                let f=|name:&str,default:f32|match s.get(name){Some(super::render_profile_settings::Value::Float(v))=>*v,_=>default};
                let [brightness, contrast, saturation] = crate::render_support::em2_post::profile_tone(
                    f("Gen3ToneBrightness", 20.), f("Gen3ToneContrast", 15.), f("Gen3ToneSaturation", 5.),
                );
                crate::render_support::em2_post::Params {
                    bloom_threshold:f("Gen3BloomThreshold",0.5),bloom_intensity:f("Gen3BloomIntensity",0.5),
                    blur_width:f("Gen3BloomBlur",2.).abs().min(1.5),
                    brightness, contrast, saturation,
                    color_weight:f("ColorSwapWeight",1.),
                    display_exponent:crate::render_support::em2_post::display_exponent(self.preferences.em2_brightness),
                }
            }));
            crate::render_support::em2_post::set(params);
        }
        // EM2 audio: queued events/states/switches, listener at the camera, emitters at their entities
        if let Some(events)=self.scene_events.as_mut() {
            let pending=events.take_audio();
            if let Some(player)=self.audio_player.as_mut() {
                player.set_user_volume(self.preferences.em2.sfx, self.preferences.em2.music);
                let (t,d,y,p)=(self.vp.camera_target,self.vp.distance,self.vp.yaw,self.vp.pitch);
                let eye=[t[0]+d*y.cos()*p.cos(),t[1]+d*p.sin(),t[2]+d*y.sin()*p.cos()];
                let f=[t[0]-eye[0],t[1]-eye[1],t[2]-eye[2]];
                let len=(f[0]*f[0]+f[2]*f[2]).sqrt().max(1e-6);
                // ConfigFiles.ini [Audio] Microphone_Position_Game=0.7: the listener sits 70% of the way
                // from the camera to the player
                let mickey=events.player_position();
                let ear=std::array::from_fn(|i|eye[i]+(mickey[i]-eye[i])*0.7);
                let listener=super::em2_audio_player::Listener {position:ear,right:[-f[2]/len,0.,f[0]/len]};
                let events=&*events;
                player.update(pending,&listener,|owner|events.entity_position(owner));
                if let Some(path)=std::env::var_os("BLOTWORX_AUDIO_REPORT") {if self.frame%120==0 {let _=std::fs::write(path,serde_json::to_string_pretty(&player.summary()).unwrap_or_default());}}
            }
        }
        self.vp.camera_override=None;
        // NIF hierarchy centers are in model space. Keep them tied to the
        // current rendered placement; never substitute an AABB/entity origin.
        for (draw,center) in self.draws.iter_mut().zip(&self.projection_centers) {
            draw.projection_bound=center.and_then(|center|{
                let point=super::d3d9_predefined::transform(&[center[0],center[1],center[2],1.],&draw.trans_mat);
                point.iter().all(|v|v.is_finite()).then_some([point[0],point[1],point[2]])
            });
        }
        let em2_in_prophunt = self.multiplayer.settings.game_mode == super::multiplayer::game_modes::GameMode::PropHunt;
        if !self.multiplayer.sandbox.noclip && !em2_in_prophunt {
            match self.presented_camera(size).and_then(|frame|frame.map(|frame| {
                Ok(viewport3d::CameraOverride{eye:frame.eye,view:frame.view(),projection:frame.projection()?})
            }).transpose()) {
                Ok(camera)=>self.vp.camera_override=camera,
                Err(error)=>self.report["camera_error"]=serde_json::json!(format!("{error:#}")),
            }
        }
        // In Prop Hunt, pull the orbit camera safely clear of nearby walls/objects via sphere cast
        // so you NEVER clip inside or see through nearby geometry!
        if em2_in_prophunt {
            if let (Some(ctrl), Some(world)) = (self.playtest.as_ref(), self.static_collision.as_ref()) {
                let prop_h = if self.multiplayer.prop_hunt.local_team == super::multiplayer::game_modes::PropHuntTeam::Prop {
                    self.multiplayer.prop_hunt.prop_by_id(self.multiplayer.prop_hunt.local_prop_id)
                        .map_or(0.85, |p| (p.height * 0.62).clamp(0.42, 1.35))
                } else {
                    1.0
                };
                self.vp.camera_target = [ctrl.player.position[0], ctrl.player.position[1] + prop_h, ctrl.player.position[2]];
                let (sy, cy) = self.vp.yaw.sin_cos();
                let (sp, cp) = self.vp.pitch.sin_cos();
                let desired = self.preferences.distance.clamp(2.5, 10.0);
                let delta = [cy * cp * desired, sp * desired, sy * cp * desired];
                let clear = world.collision
                    .with_player_queries(|| world.collision.sphere_hits(self.vp.camera_target, delta, 0.26))
                    .ok()
                    .and_then(|hits| hits.iter().map(|h| h.fraction).filter(|f| f.is_finite() && *f >= 0.02).min_by(|a, b| a.total_cmp(b)))
                    .map_or(desired, |f| (f * desired - 0.28).max(0.55));
                self.vp.distance = clear.clamp(0.55, desired);
            }
        }
        // Uncapped presentation: the simulation stays on the game's 30 Hz step; each drawn frame
        // blends the camera and the player (with attachments) between the last two ticks.
        let mut blend:Option<([f32;16],std::collections::HashSet<usize>)>=None;
        if let (Some(s),None,Some(events))=(self.smooth.as_ref(),self.capture.as_ref(),self.scene_events.as_ref()) {
            if self.playtest.is_some()&&self.vp.camera_override.is_none() {
                let t=(self.accumulator/super::STEP).clamp(0.,1.);
                let mix=|a:f32,b:f32|a+(b-a)*t;
                let mut dyaw=s.cur.yaw-s.prev.yaw;
                while dyaw>std::f32::consts::PI {dyaw-=std::f32::consts::TAU;}
                while dyaw< -std::f32::consts::PI {dyaw+=std::f32::consts::TAU;}
                self.vp.camera_target=std::array::from_fn(|i|mix(s.prev.target[i],s.cur.target[i]));
                self.vp.distance=mix(s.prev.distance,s.cur.distance);
                self.vp.yaw=s.prev.yaw+dyaw*t;self.vp.pitch=mix(s.prev.pitch,s.cur.pitch);
                let pose:[f32;16]=std::array::from_fn(|i|mix(s.prev.pose[i],s.cur.pose[i]));
                if let Ok(d)=super::model_body_binding::delta(&s.cur.pose,&pose) {
                    let source=events.playtest_player_source();
                    let mut set:std::collections::HashSet<usize>=self.draw_sources.iter().enumerate().filter(|(_,d)|(d.scene,d.entity)==source).map(|(i,_)|i).collect();
                    set.extend(self.child_poses.attached_draws(source));
                    blend=Some((d,set));
                }
            }
        }
        self.vp.model_shadow = match self.player_projector(blend.as_ref()) {
            Ok(projector) => projector,
            Err(error) => {
                self.report["player_shadow_error"] = serde_json::json!(format!("{error:#}"));
                None
            }
        };
        let shadow_receivers = self.vp.model_shadow.as_ref().and_then(|frame| frame.world_receivers);
        egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui,|ui| {
            use super::scene_static_collision::JigsawDraw;
            let em2_level_name = self.report["startup_state"].as_str().unwrap_or("YensidsLab.HouseStart").to_owned();
            let em2_lh = super::multiplayer::protocol::level_hash(&em2_level_name);
            let mut em2_world_handles: Vec<super::multiplayer::game_modes::WorldEntityHandle> = Vec::new();
            if matches!(
                self.multiplayer.settings.game_mode,
                super::multiplayer::game_modes::GameMode::PropHunt | super::multiplayer::game_modes::GameMode::Sandbox
            ) {
                let p1_src = self.scene_events.as_ref().map(|e| e.playtest_player_source());
                let mut grouped: HashMap<(usize, u32), Vec<usize>> = HashMap::new();
                for (di, src) in self.draw_sources.iter().enumerate() {
                    if p1_src == Some((src.scene, src.entity)) { continue; }
                    if !self.draw_visibility(di).0 { continue; }
                    grouped.entry((src.scene, src.entity)).or_default().push(di);
                }
                for ((sc, ent), dis) in grouped {
                    let mut wmin = [f32::INFINITY; 3];
                    let mut wmax = [f32::NEG_INFINITY; 3];
                    let mut valid = false;
                    for &di in &dis {
                        let d = &self.draws[di];
                        if d.skybox || d.indices.is_empty() { continue; }
                        let (lo, hi) = viewport3d::transform_aabb(d.aabb_min, d.aabb_max, &d.trans_mat);
                        if !lo[0].is_finite() || !hi[0].is_finite() { continue; }
                        for k in 0..3 { wmin[k] = wmin[k].min(lo[k]); wmax[k] = wmax[k].max(hi[k]); }
                        valid = true;
                    }
                    if !valid { continue; }
                    let max_dim = (wmax[0] - wmin[0]).abs().max((wmax[1] - wmin[1]).abs()).max((wmax[2] - wmin[2]).abs());
                    if !(0.22..=6.5).contains(&max_dim) { continue; }
                    let key = (sc << 20) ^ (ent as usize);
                    let label = self.actors.iter().find(|a| a.scene == sc && a.entity == ent)
                        .map(|a| a.name.clone())
                        .or_else(|| self.scene_events.as_ref().and_then(|e| e.source_description(sc, ent).as_str().map(str::to_owned)))
                        .unwrap_or_else(|| format!("Object {sc}:{ent}"));
                    em2_world_handles.push(super::multiplayer::game_modes::WorldEntityHandle {
                        key,
                        center: [(wmin[0] + wmax[0]) * 0.5, (wmin[1] + wmax[1]) * 0.5, (wmin[2] + wmax[2]) * 0.5],
                        radius: (max_dim * 0.55).clamp(0.45, 2.5),
                        label,
                        draw_indices: dis,
                    });
                }
            }
            if self.multiplayer.settings.game_mode == super::multiplayer::game_modes::GameMode::PropHunt {
                self.multiplayer.prop_hunt.ensure_curated_props(em2_lh, &em2_world_handles, &self.draws, &mut self.multiplayer.characters);
            } else if self.multiplayer.settings.game_mode == super::multiplayer::game_modes::GameMode::Sandbox {
                self.multiplayer.sandbox.ensure_world_props_from_entities(em2_lh, &em2_world_handles, &self.draws);
            }
            // Local split-screen P2 join/leave, FIXED 30Hz step, real P2 brush spraying, solid P1-vs-P2
            // & remote collision, Oswald/P2 avatar sync, and P2 camera wall-collision pull-in BEFORE draw assembly.
            let mut p2_avatar_label = "P2 Oswald";
            let mut p2_needs_mickey_clone = false;
            let mut p2_matrix_opt: Option<[f32; 16]> = None;
            let mut p2_custom_drawn = false;
            if let Some(ctrl) = self.playtest.as_mut() {
                let p1_pos = ctrl.player.position;
                let p1_yaw = ctrl.player.yaw;
                let script_split = self.scene_events.as_ref().is_some_and(|e| e.split_screen_requested);
                if let Some(e) = self.scene_events.as_ref() {
                    if e.split_screen_requested { self.split.horizontal = e.split_horizontal; }
                }
                if (self.split_requested || script_split) && !self.split.active {
                    self.split.join(p1_pos, p1_yaw, self.player_motion.clone(), self.preferences.fov);
                }
                if ui.input(|i| i.key_pressed(egui::Key::F7)) && !self.multiplayer.wants_keyboard_input() {
                    if self.split.active {
                        self.split.leave();
                        self.split_requested = false;
                    } else {
                        self.split.join(p1_pos, p1_yaw, self.player_motion.clone(), self.preferences.fov);
                        self.split_requested = true;
                    }
                }
                let (_, p2_pad) = self.split.poll_controllers(elapsed.min(0.05), p1_pos, p1_yaw, &self.player_motion, self.preferences.fov);
                if self.split.active && !paused && ticks > 0 {
                    if let Some(world) = self.static_collision.as_ref() {
                        let p2_blind = self.multiplayer.settings.game_mode == super::multiplayer::game_modes::GameMode::PropHunt
                            && self.multiplayer.prop_hunt.is_hunter_blindfolded(false);
                        let mut any_both = false;
                        let mut p1_pushed = false;
                        for _ in 0..ticks {
                            if !p2_blind {
                                let both_down = ui.input(|state| {
                                    self.split.step_p2(
                                        &world.collision, state, p2_pad, ctrl.player.position, true, super::STEP,
                                        self.preferences.sensitivity, self.preferences.invert_y,
                                        self.vp.distance.max(4.5), self.preferences.fov,
                                    )
                                });
                                any_both |= both_down;
                            }
                            if self.multiplayer.settings.player_collision
                                && self.split.resolve_player_collision(&mut ctrl.player, &world.collision)
                            {
                                p1_pushed = true;
                            }
                        }
                        if any_both {
                            self.split.p2_health = self.split.p2_max_health;
                            if let Some(ev) = self.scene_events.as_mut() { ev.request_checkpoint_restore(); }
                        }
                        if p1_pushed {
                            if let Some(events) = self.scene_events.as_mut() {
                                let _ = events.publish_playtest_player_pose(ctrl.player.position, ctrl.player.yaw);
                                let source = events.playtest_player_source();
                                if let Some(origin) = self.playtest_origin.as_ref() {
                                    let _ = update_playtest_draw_pose(
                                        &mut self.draws, &self.draw_sources, &mut self.playtest_draws,
                                        origin, source, &events.playtest_player_matrix(),
                                    );
                                }
                            }
                        }
                        // Real P2 Paint & Thinner brush spraying in EM2!
                        if let (Some(ink), Some(events)) = (self.split.p2_spraying_ink, self.scene_events.as_mut()) {
                            if let Some((origin, dir)) = self.split.p2_aim_ray() {
                                let channel = if ink == 0 { super::brush::Ink::Paint } else { super::brush::Ink::Thinner };
                                let p2_pos = self.split.p2_controller.as_ref().map_or(origin, |c| c.player.position);
                                let _ = events.advance_brush(world, p2_pos, Some((channel, super::cursor::Ray { origin, direction: dir })), super::STEP);
                            }
                        }
                    }
                    if let Some(p2_ctrl) = &self.split.p2_controller {
                        let p2_act = self.split.p2_last_actions;
                        if self.multiplayer.settings.game_mode == super::multiplayer::game_modes::GameMode::PropHunt {
                            if p2_act.morph_pressed {
                                self.multiplayer.prop_hunt.cycle_p2_prop(1, &self.multiplayer.settings.prop_hunt);
                            }
                            if p2_act.lock_pressed {
                                self.multiplayer.prop_hunt.p2_prop_locked = !self.multiplayer.prop_hunt.p2_prop_locked;
                                self.multiplayer.prop_hunt.p2_locked_yaw = p2_ctrl.player.yaw;
                            }
                            if p2_act.taunt_pressed {
                                self.multiplayer.prop_hunt.trigger_taunt(p2_ctrl.player.position, "P2");
                            }
                        }
                        self.multiplayer.sync_split_screen_slot(
                            true, p2_ctrl.player.position, p2_ctrl.player.velocity, p2_ctrl.player.yaw, p2_ctrl.player.grounded,
                        );
                    }
                } else if !self.split.active {
                    self.multiplayer.sync_split_screen_slot(false, [0.; 3], [0.; 3], 0., true);
                }
                if self.multiplayer.settings.player_collision {
                    self.multiplayer.resolve_remote_collisions(&mut ctrl.player);
                }
                // Prop Hunt & GMod-Style Sandbox Controls in EM2!
                if !paused && !self.multiplayer.wants_keyboard_input() {
                    match self.multiplayer.settings.game_mode {
                        super::multiplayer::game_modes::GameMode::PropHunt => {
                            let ph_dt = ticks as f32 * super::STEP;
                            if !self.multiplayer.is_client_only() {
                                if self.multiplayer.prop_hunt.phase == super::multiplayer::game_modes::PropHuntPhase::Waiting {
                                    self.multiplayer.start_prop_hunt_round(self.split.active);
                                } else if ticks > 0 {
                                    let prev_phase = self.multiplayer.prop_hunt.phase;
                                    self.multiplayer.prop_hunt.tick(
                                        ph_dt,
                                        &self.multiplayer.settings.prop_hunt,
                                        self.split.active,
                                        ctrl.player.position,
                                    );
                                    if self.multiplayer.prop_hunt.phase != prev_phase {
                                        if self.multiplayer.prop_hunt.phase == super::multiplayer::game_modes::PropHuntPhase::Hiding {
                                            self.multiplayer.prop_hunt.round_number = self.multiplayer.prop_hunt.round_number.saturating_sub(1);
                                            self.multiplayer.start_prop_hunt_round(self.split.active);
                                        } else {
                                            self.multiplayer.prop_hunt.sync_dirty = true;
                                        }
                                    }
                                }
                            } else if ticks > 0 {
                                self.multiplayer.prop_hunt.taunt_cooldown = (self.multiplayer.prop_hunt.taunt_cooldown - ph_dt).max(0.0);
                                self.multiplayer.prop_hunt.timer = (self.multiplayer.prop_hunt.timer - ph_dt).max(0.0);
                            }
                            if self.multiplayer.prop_hunt.is_hunter_blindfolded(true) {
                                ctrl.player.velocity = [0.0; 3];
                            }
                            let (mn, mp, rl, tq) = ui.input(|i| (
                                i.key_pressed(egui::Key::E) || i.key_pressed(egui::Key::CloseBracket),
                                i.key_pressed(egui::Key::OpenBracket),
                                i.key_pressed(egui::Key::R),
                                i.key_pressed(egui::Key::Q),
                            ));
                            if self.multiplayer.prop_hunt.local_team == super::multiplayer::game_modes::PropHuntTeam::Prop {
                                let mut morphed = false;
                                if mn {
                                    let (sy, cy) = ctrl.camera_yaw.sin_cos();
                                    let (sp_a, cp_a) = ctrl.camera_pitch.sin_cos();
                                    let fwd = [-cy * cp_a, -sp_a, -sy * cp_a];
                                    let eye_p = [
                                        ctrl.player.position[0] + cy * cp_a * self.vp.distance,
                                        ctrl.player.position[1] + 0.9 + sp_a * self.vp.distance,
                                        ctrl.player.position[2] + sy * cp_a * self.vp.distance,
                                    ];
                                    if !self.multiplayer.prop_hunt.morph_to_aimed_world_prop(
                                        eye_p, fwd, &em2_world_handles, &self.draws, &self.multiplayer.settings.prop_hunt,
                                    ) {
                                        self.multiplayer.prop_hunt.cycle_local_prop(1, &self.multiplayer.settings.prop_hunt);
                                    }
                                    morphed = true;
                                } else if mp {
                                    self.multiplayer.prop_hunt.cycle_local_prop(-1, &self.multiplayer.settings.prop_hunt);
                                    morphed = true;
                                }
                                if morphed {
                                    let pid = self.multiplayer.prop_hunt.local_prop_id;
                                    let pname = self.multiplayer.prop_hunt.prop_by_id(pid).map(|p| p.name.clone()).unwrap_or_default();
                                    self.multiplayer.dispatch_prop_hunt_action(
                                        super::multiplayer::game_modes::PropHuntClientAction::Morph { prop_id: pid, prop_name: pname },
                                        ctrl.player.position,
                                    );
                                }
                                let cur_pid = self.multiplayer.prop_hunt.local_prop_id;
                                if cur_pid != 0 && cur_pid != self.multiplayer.prop_hunt.applied_hull_prop_id {
                                    if let (Some(prop), Some(sc_col)) = (
                                        self.multiplayer.prop_hunt.prop_by_id(cur_pid),
                                        self.static_collision.as_mut(),
                                    ) {
                                        let hull = prop.collision_hull();
                                        if sc_col.collision.set_player_hull(&hull).is_ok() {
                                            self.multiplayer.prop_hunt.applied_hull_prop_id = cur_pid;
                                        }
                                    }
                                }
                                if rl {
                                    self.multiplayer.prop_hunt.local_prop_locked = !self.multiplayer.prop_hunt.local_prop_locked;
                                    self.multiplayer.prop_hunt.local_locked_yaw = ctrl.player.yaw;
                                    self.multiplayer.dispatch_prop_hunt_action(
                                        super::multiplayer::game_modes::PropHuntClientAction::SetLock {
                                            locked: self.multiplayer.prop_hunt.local_prop_locked,
                                            yaw: self.multiplayer.prop_hunt.local_locked_yaw,
                                        },
                                        ctrl.player.position,
                                    );
                                }
                                if tq {
                                    let uname = self.multiplayer.username.clone();
                                    if self.multiplayer.prop_hunt.trigger_taunt(ctrl.player.position, &uname) {
                                        self.multiplayer.dispatch_prop_hunt_action(
                                            super::multiplayer::game_modes::PropHuntClientAction::Taunt {
                                                pos: ctrl.player.position,
                                                who: uname,
                                            },
                                            ctrl.player.position,
                                        );
                                    }
                                }
                            } else if !self.multiplayer.prop_hunt.is_hunter_blindfolded(true)
                                && self.scene_events.as_ref().is_some_and(|e| e.spin_active())
                                && self.multiplayer.is_online()
                            {
                                self.multiplayer.dispatch_prop_hunt_action(
                                    super::multiplayer::game_modes::PropHuntClientAction::HunterAttack {
                                        pos: ctrl.player.position,
                                        radius: 3.2,
                                    },
                                    ctrl.player.position,
                                );
                            }
                        }
                        super::multiplayer::game_modes::GameMode::Sandbox => {
                            let sb_dt = elapsed.min(0.05);
                            self.multiplayer.sandbox.tick_timers(sb_dt);
                            if self.multiplayer.settings.sandbox.infinite_brush {
                                if let Some(ev) = self.scene_events.as_mut() {
                                    ev.paint_ammo = ev.paint_max;
                                    ev.thinner_ammo = ev.thinner_max;
                                }
                            }
                            if ticks > 0 {
                                if let Some(world) = self.static_collision.as_ref() {
                                    for _ in 0..ticks {
                                        self.multiplayer.sandbox.step_physics(
                                            &world.collision,
                                            super::STEP,
                                            &mut self.multiplayer.characters,
                                        );
                                        if !self.multiplayer.sandbox.noclip {
                                            self.multiplayer.sandbox.resolve_player_vs_objects(&mut ctrl.player);
                                        }
                                    }
                                }
                            }
                            let kb_busy = ui.ctx().egui_wants_keyboard_input() || self.multiplayer.wants_keyboard_input();
                            let (q_down, tab_p, vp, gp, zp, rd, di, do_, lmb, rmb, tk, mxy, ud, sp) = ui.input(|i| {
                                let mx = (i.key_down(egui::Key::D) as i32 - i.key_down(egui::Key::A) as i32) as f32;
                                let my = (i.key_down(egui::Key::W) as i32 - i.key_down(egui::Key::S) as i32) as f32;
                                let u = (i.key_down(egui::Key::Space) as i32 - (i.key_down(egui::Key::C) || i.modifiers.ctrl) as i32) as f32;
                                let tk = if i.key_pressed(egui::Key::Num1) { Some(super::multiplayer::game_modes::SandboxTool::Physgun) }
                                    else if i.key_pressed(egui::Key::Num2) { Some(super::multiplayer::game_modes::SandboxTool::Brush) }
                                    else if i.key_pressed(egui::Key::Num3) { Some(super::multiplayer::game_modes::SandboxTool::Remover) }
                                    else if i.key_pressed(egui::Key::Num4) { Some(super::multiplayer::game_modes::SandboxTool::Duplicator) }
                                    else if i.key_pressed(egui::Key::Num5) { Some(super::multiplayer::game_modes::SandboxTool::Resizer) }
                                    else if i.key_pressed(egui::Key::Num6) { Some(super::multiplayer::game_modes::SandboxTool::NpcAiToggle) }
                                    else { None };
                                (
                                    i.key_down(egui::Key::Q),
                                    i.key_pressed(egui::Key::Tab),
                                    i.key_pressed(egui::Key::V),
                                    i.key_pressed(egui::Key::G),
                                    i.key_pressed(egui::Key::Z),
                                    i.key_down(egui::Key::R),
                                    i.key_down(egui::Key::OpenBracket),
                                    i.key_down(egui::Key::CloseBracket),
                                    i.pointer.primary_clicked(),
                                    i.pointer.secondary_clicked(),
                                    tk,
                                    [mx, my],
                                    u,
                                    i.modifiers.shift,
                                )
                            });
                            if !kb_busy {
                                if tab_p {
                                    self.multiplayer.sandbox.menu_pinned = !self.multiplayer.sandbox.menu_pinned;
                                    self.multiplayer.sandbox.menu_open = self.multiplayer.sandbox.menu_pinned;
                                } else if !self.multiplayer.sandbox.menu_pinned {
                                    self.multiplayer.sandbox.menu_open = q_down;
                                }
                                if let Some(t) = tk { self.multiplayer.sandbox.tool = t; }
                                if vp && self.multiplayer.settings.sandbox.allow_noclip {
                                    self.multiplayer.sandbox.noclip = !self.multiplayer.sandbox.noclip;
                                    ctrl.motion_enabled = !self.multiplayer.sandbox.noclip;
                                }
                                if zp { self.multiplayer.sandbox.undo_last(); }
                            }
                            let (sy, cy) = ctrl.camera_yaw.sin_cos();
                            let (sp_a, cp_a) = ctrl.camera_pitch.sin_cos();
                            let fwd = [-cy * cp_a, -sp_a, -sy * cp_a];
                            if self.multiplayer.sandbox.noclip && !kb_busy {
                                super::multiplayer::game_modes::SandboxRuntime::step_noclip_from_forward(
                                    &mut ctrl.player.position, &mut ctrl.player.velocity,
                                    fwd, mxy, ud, sp, sb_dt,
                                );
                                ctrl.player.previous = ctrl.player.position;
                                if let Some(events) = self.scene_events.as_mut() {
                                    let _ = events.publish_playtest_player_pose(ctrl.player.position, ctrl.player.yaw);
                                    let source = events.playtest_player_source();
                                    if let Some(origin) = self.playtest_origin.as_ref() {
                                        let _ = update_playtest_draw_pose(
                                            &mut self.draws, &self.draw_sources, &mut self.playtest_draws,
                                            origin, source, &events.playtest_player_matrix(),
                                        );
                                    }
                                }
                            }
                            let eye_p = [
                                ctrl.player.position[0] + cy * cp_a * self.vp.distance,
                                ctrl.player.position[1] + 1.1 + sp_a * self.vp.distance,
                                ctrl.player.position[2] + sy * cp_a * self.vp.distance,
                            ];
                            let tool = self.multiplayer.sandbox.tool;
                            let closed = !self.multiplayer.sandbox.menu_open;
                            let sb_cfg = self.multiplayer.settings.sandbox.clone();
                            let owner = self.multiplayer.local_player_id().unwrap_or(0);
                            if closed && !kb_busy {
                                if gp || (lmb && tool == super::multiplayer::game_modes::SandboxTool::Physgun) {
                                    if self.multiplayer.sandbox.grabbed.is_some() { self.multiplayer.sandbox.grabbed = None; }
                                    else if let Some((t, dist)) = self.multiplayer.sandbox.pick_target(eye_p, fwd, 28.0, &em2_world_handles) {
                                        self.multiplayer.sandbox.grabbed = Some(t);
                                        self.multiplayer.sandbox.grab_distance = dist.clamp(2.0, 24.0);
                                    }
                                } else if rmb && self.multiplayer.sandbox.grabbed.is_some() {
                                    self.multiplayer.sandbox.toggle_freeze_grabbed();
                                } else if (lmb || rmb) && matches!(
                                    tool,
                                    super::multiplayer::game_modes::SandboxTool::Remover
                                        | super::multiplayer::game_modes::SandboxTool::Duplicator
                                        | super::multiplayer::game_modes::SandboxTool::Resizer
                                        | super::multiplayer::game_modes::SandboxTool::NpcAiToggle
                                ) {
                                    if let Some((t, _)) = self.multiplayer.sandbox.pick_target(eye_p, fwd, 28.0, &em2_world_handles) {
                                        self.multiplayer.sandbox.apply_tool_on_target(t, rmb, &em2_world_handles, &self.draws, owner, &sb_cfg);
                                    }
                                }
                            }
                            if self.multiplayer.sandbox.grabbed.is_some() {
                                let rot = if rd { 2.4 * sb_dt } else { 0.0 };
                                let dd = ((do_ as i32 - di as i32) as f32) * 8.0 * sb_dt;
                                self.multiplayer.sandbox.update_physgun(eye_p, fwd, rot, dd, sb_dt, &em2_world_handles);
                            }
                            if let Some(sc_col) = self.static_collision.as_mut() {
                                let havok_backed = self.multiplayer.sandbox.sync_world_collisions(|key, offset, rot, present| {
                                    let sc = key >> 20;
                                    let ent = (key & 0xF_FFFF) as u32;
                                    sc_col.set_source_transform(sc, ent, offset, rot, present)
                                });
                                if !self.multiplayer.sandbox.noclip {
                                    self.multiplayer.sandbox.resolve_player_vs_objects_with_fallback(&mut ctrl.player, &havok_backed);
                                }
                            }
                        }
                        super::multiplayer::game_modes::GameMode::CampaignCoop => {}
                    }
                }
                if self.split.active {
                    if let Some(world) = self.static_collision.as_ref() {
                        let max_dist = self.vp.distance.max(4.5);
                        self.split.update_p2_camera_distance(max_dist, |target, dir, max| {
                            let delta = [dir[0] * max, dir[1] * max, dir[2] * max];
                            world.collision.with_player_queries(|| world.collision.sphere_hits(target, delta, 0.12))
                                .ok()
                                .and_then(|hits| hits.iter().map(|h| h.fraction).filter(|f| f.is_finite() && *f >= 0.0).min_by(|a, b| a.total_cmp(b)))
                                .map_or(max, |f| (f * max - 0.2).max(0.65))
                        });
                    }
                    if let (Some(p2_ctrl), Some(events)) = (self.split.p2_controller.as_ref(), self.scene_events.as_ref()) {
                        let p2_mat = events.playtest_matrix_for(p2_ctrl.player.position, p2_ctrl.player.yaw);
                        p2_matrix_opt = Some(p2_mat);
                        let p2_uses_custom = self.multiplayer.settings.custom_characters_enabled
                            && !self.multiplayer.p2_custom_character.is_empty();
                        let p2_uses_prop = self.multiplayer.settings.game_mode == super::multiplayer::game_modes::GameMode::PropHunt
                            && self.multiplayer.prop_hunt.p2_team == super::multiplayer::game_modes::PropHuntTeam::Prop;
                        if p2_uses_custom || p2_uses_prop {
                            p2_custom_drawn = true;
                            p2_avatar_label = if p2_uses_prop { "P2 Prop" } else { "P2 Custom" };
                        } else {
                            // Prefer driving Oswald directly when Oswald is actively visible in this level;
                            // otherwise spawn a distinct blue-pants P2 Mickey so P2 is always visible.
                            let visible_oswald_idx = self.actors.iter().position(|a| {
                                a.name.to_ascii_lowercase().contains("oswald")
                                    && a.draws.iter().any(|&d| self.draw_visibility(d).0)
                            });
                            if let Some(oswald_idx) = visible_oswald_idx {
                                let oswald = &mut self.actors[oswald_idx];
                                let oswald_src = (oswald.scene, oswald.entity);
                                if !paused {
                                    if let Some(pb) = oswald.playback.as_mut() {
                                        let _ = pb.apply_playtest_motion(&p2_ctrl.player);
                                    }
                                }
                                let origin = *self.split.em2_oswald_origin.get_or_insert_with(|| {
                                    self.draws[oswald.draws[0]].trans_mat
                                });
                                let _ = update_playtest_draw_pose(
                                    &mut self.draws, &self.draw_sources, &mut self.split.em2_oswald_draws,
                                    &origin, oswald_src, &p2_mat,
                                );
                            } else {
                                p2_needs_mickey_clone = true;
                                p2_avatar_label = "P2 Mickey";
                            }
                        }
                    }
                    self.split.sync_camera_from(&self.vp);
                }
            }
            let mut visible = Vec::with_capacity(self.draws.len());
            let mut orig_to_vis: HashMap<usize, usize> = HashMap::with_capacity(self.draws.len());
            for (index, draw) in self.draws.iter().enumerate() {
                let (is_vis, paint) = self.draw_visibility(index);
                if !is_vis { continue; }
                let mut draw = draw.clone();
                if paint == Some(JigsawDraw::Sketched) {
                    draw.material = self.sketch_material.clone();
                    draw.tex_bytes = None;
                }
                if let Some((d, set)) = &blend {
                    if set.contains(&index) {
                        draw.trans_mat = super::havok_2012_geometry::compose(d, &draw.trans_mat);
                    }
                }
                if let Some(shadow) = shadow_receivers {
                    if !draw.skybox && draw.material.as_ref().and_then(|material| material.shader.as_deref())
                        .is_some_and(|shader| shader.starts_with("Gen3_StaticEnv") || shader.starts_with("Gen3_StatEnv")) {
                        let (low, high) = viewport3d::transform_aabb(draw.aabb_min, draw.aabb_max, &draw.trans_mat);
                        draw.projected_shadow = low[1] <= shadow.maximum_y && [0, 2].into_iter().enumerate().all(|(axis_i, axis)| {
                            low[axis] <= shadow.horizontal_max[axis_i] && high[axis] >= shadow.horizontal_min[axis_i]
                        });
                    }
                }
                orig_to_vis.insert(index, visible.len());
                visible.push(draw);
            }
            let mut p2_clone_map: HashMap<usize, usize> = HashMap::new();
            if p2_needs_mickey_clone {
                if let (Some(events), Some(p2_mat)) = (self.scene_events.as_ref(), p2_matrix_opt) {
                    let p1_src = events.playtest_player_source();
                    let p1_mat = events.playtest_player_matrix();
                    if let Ok(p2_delta) = super::model_body_binding::delta(&p1_mat, &p2_mat) {
                        let mut p1_indices: Vec<usize> = self.draw_sources.iter().enumerate()
                            .filter(|(_, s)| (s.scene, s.entity) == p1_src)
                            .map(|(i, _)| i)
                            .collect();
                        for idx in self.child_poses.attached_draws(p1_src) {
                            if !p1_indices.contains(&idx) { p1_indices.push(idx); }
                        }
                        for orig_idx in p1_indices {
                            let Some(&vis_idx) = orig_to_vis.get(&orig_idx) else { continue; };
                            let mut cloned = visible[vis_idx].clone();
                            cloned.trans_mat = super::havok_2012_geometry::compose(&p2_delta, &cloned.trans_mat);
                            self.multiplayer.recolor_draw_pants(&mut cloned, 1);
                            let dst_idx = visible.len();
                            p2_clone_map.insert(orig_idx, dst_idx);
                            visible.push(cloned);
                        }
                    }
                }
            }
            if let Some(events) = &self.scene_events {
                let view = self.vp.camera_override.as_ref().map(|camera| camera.view).unwrap_or_else(|| {
                    let (sy, cy) = self.vp.yaw.sin_cos();
                    let (sp, cp) = self.vp.pitch.sin_cos();
                    let offset = [cy * cp, sp, sy * cp];
                    let eye = std::array::from_fn(|axis| self.vp.camera_target[axis] + offset[axis] * self.vp.distance);
                    viewport3d::look_at_matrix(eye, self.vp.camera_target, [0., 1., 0.])
                });
                if let Err(error) = events.append_scene_emitters(&view, &mut visible) {
                    self.report["scene_emitter_render_error"] = serde_json::json!(format!("{error:#}"));
                }
            }
            // Render EM2 P1 custom character / Prop Hunt disguise, P2 custom character / Prop Hunt prop,
            // ALL online remote players, and Sandbox spawned objects!
            if let (Some(ctrl), Some(events)) = (self.playtest.as_ref(), self.scene_events.as_ref()) {
                let p1_src = events.playtest_player_source();
                let p1_vis_indices: Vec<usize> = self.draw_sources.iter().enumerate()
                    .filter(|(_, s)| (s.scene, s.entity) == p1_src)
                    .filter_map(|(i, _)| orig_to_vis.get(&i).copied())
                    .collect();
                let p1_template_draws: Vec<GpuDrawCommand> = p1_vis_indices.iter()
                    .filter_map(|&vi| visible.get(vi).cloned())
                    .collect();
                let p1_speed = (ctrl.player.velocity[0].powi(2) + ctrl.player.velocity[2].powi(2)).sqrt();
                let anim_t = self.ticks as f32 * super::STEP;
                let p1_mat = events.playtest_player_matrix();
                // Apply Sandbox edits to existing level NPCs/props in EM2!
                if self.multiplayer.settings.game_mode == super::multiplayer::game_modes::GameMode::Sandbox
                    && !self.multiplayer.sandbox.world_edits.is_empty()
                {
                    let mapped_handles: Vec<super::multiplayer::game_modes::WorldEntityHandle> = em2_world_handles
                        .iter()
                        .map(|h| super::multiplayer::game_modes::WorldEntityHandle {
                            key: h.key,
                            center: h.center,
                            radius: h.radius,
                            label: h.label.clone(),
                            draw_indices: h.draw_indices.iter().filter_map(|di| orig_to_vis.get(di).copied()).collect(),
                        })
                        .collect();
                    self.multiplayer.sandbox.apply_world_edits_to_draws(&mapped_handles, &mut visible);
                }
                let p1_brush_vis_indices: Vec<usize> = self
                    .child_poses
                    .attached_draws(p1_src)
                    .into_iter()
                    .filter_map(|i| orig_to_vis.get(&i).copied())
                    .collect();
                match self.multiplayer.apply_em2_multiplayer_draws(
                    &p1_vis_indices,
                    &p1_brush_vis_indices,
                    ctrl.player.position,
                    ctrl.player.yaw,
                    p1_speed,
                    ctrl.player.grounded,
                    events.spin_active(),
                    anim_t,
                    p1_mat,
                    &p1_template_draws,
                    &mut visible,
                ) {
                    super::multiplayer::P1SwapOutcome::DisguisedProp => {
                        self.vp.model_shadow = None;
                        if self.split.active {
                            self.split.p2_camera.model_shadow = None;
                        }
                    }
                    super::multiplayer::P1SwapOutcome::CustomCharacter { range } => {
                        super::multiplayer::Multiplayer::apply_shadow_override(
                            &mut self.vp.model_shadow,
                            &visible,
                            range,
                        );
                        if self.split.active {
                            self.split.p2_camera.model_shadow = self.vp.model_shadow.clone();
                        }
                    }
                    super::multiplayer::P1SwapOutcome::None => {}
                }
                if p2_custom_drawn {
                    if let Some(p2_ctrl) = self.split.p2_controller.as_ref() {
                        let p2_speed = (p2_ctrl.player.velocity[0].powi(2) + p2_ctrl.player.velocity[2].powi(2)).sqrt();
                        if self.multiplayer.settings.game_mode == super::multiplayer::game_modes::GameMode::PropHunt
                            && self.multiplayer.prop_hunt.p2_team == super::multiplayer::game_modes::PropHuntTeam::Prop
                        {
                            if let Some(prop) = self.multiplayer.prop_hunt.prop_by_id(self.multiplayer.prop_hunt.p2_prop_id) {
                                let pyaw = if self.multiplayer.prop_hunt.p2_prop_locked {
                                    self.multiplayer.prop_hunt.p2_locked_yaw
                                } else {
                                    p2_ctrl.player.yaw
                                };
                                prop.append_at(p2_ctrl.player.position, pyaw, 1.0, false, &mut visible);
                            }
                        } else if !self.multiplayer.p2_custom_character.is_empty() {
                            let cid = self.multiplayer.p2_custom_character.clone();
                            let _ = self.multiplayer.characters.append_character_draws_with_pose(
                                2,
                                &cid,
                                p2_ctrl.player.position,
                                p2_ctrl.player.yaw,
                                p2_speed,
                                p2_ctrl.player.grounded,
                                self.split.p2_spin_timer > 0.0,
                                self.split.p2_anim_time,
                                1.0,
                                None,
                                None,
                                &mut visible,
                            );
                        }
                    }
                }
            }
            let merged_fullscreen = movie_player.is_some()
                || (!self.multiplayer.is_static_world()
                    && self.scene_events.as_ref().is_some_and(|e| e.playtest_input_restricted() || e.playtest_dialogue_blocks_input()));
            let full_rect = ui.available_rect_before_wrap();
            let (p1_rect, p2_rect) = self.split.viewport_rects(full_rect, merged_fullscreen);
            let mut p2_draws_opt = p2_rect.map(|_| visible.clone());
            // Re-skin Mickey's dynamic ears per-camera so P1 and P2 ears billboard authentically
            // in BOTH Player 1's and Player 2's viewports.
            if let (Some(ear_settings), Some(events)) = (self.ear_settings.as_ref(), self.scene_events.as_ref()) {
                let p1_src = events.playtest_player_source();
                if let Some(player_pb) = self.actors.iter()
                    .find(|a| (a.scene, a.entity) == p1_src)
                    .and_then(|a| a.playback.as_ref())
                {
                    if !p2_clone_map.is_empty() {
                        let p1_ear_cam = self.presented_camera(size).ok().flatten()
                            .map(|f| f.ear_camera())
                            .unwrap_or_else(|| {
                                let (sy, cy) = self.vp.yaw.sin_cos();
                                let (sp, cp) = self.vp.pitch.sin_cos();
                                let dir = [cy * cp, sp, sy * cp];
                                super::ears::EarTransform {
                                    rotation: [[-sy, -cy * sp, -cy * cp], [0., cp, -sp], [cy, -sy * sp, -sy * cp]],
                                    position: std::array::from_fn(|a| self.vp.camera_target[a] + dir[a] * self.vp.distance),
                                }
                            });
                        let _ = player_pb.reskin_ears_for_camera(
                            &mut visible, &p2_clone_map, &mut self.split.p1_view_p2_ears,
                            ear_settings, p1_ear_cam, p2_matrix_opt,
                        );
                    }
                    if let Some(p2_draws) = p2_draws_opt.as_mut() {
                        let (p2_ear_cam, ..) = self.split.p2_ear_camera();
                        let _ = player_pb.reskin_ears_for_camera(
                            p2_draws, &orig_to_vis, &mut self.split.p2_view_p1_ears,
                            ear_settings, p2_ear_cam, None,
                        );
                        if !p2_clone_map.is_empty() {
                            let _ = player_pb.reskin_ears_for_camera(
                                p2_draws, &p2_clone_map, &mut self.split.p2_view_p2_ears,
                                ear_settings, p2_ear_cam, p2_matrix_opt,
                            );
                        }
                    }
                }
            }
            let (rect, _, view_projection, eye) = if p2_rect.is_some() {
                ui.scope_builder(egui::UiBuilder::new().max_rect(p1_rect), |ui| {
                    viewport3d::render_viewport(
                        ui, &mut self.vp, visible, self.collision_lines.clone(), self.lights.clone(),
                        self.playtest.is_none() && !paused)
                }).inner
            } else {
                viewport3d::render_viewport(
                    ui, &mut self.vp, visible, self.collision_lines.clone(), self.lights.clone(),
                    self.playtest.is_none() && !paused)
            };
            if let (Some(p2_r), Some(p2_draws)) = (p2_rect, p2_draws_opt) {
                ui.scope_builder(egui::UiBuilder::new().max_rect(p2_r), |ui| {
                    viewport3d::render_viewport(
                        ui, &mut self.split.p2_camera, p2_draws, self.collision_lines.clone(), self.lights.clone(), false);
                });
                self.split.draw_p2_hud(ui, full_rect, p2_r, p2_avatar_label);
            }
            // Shared 16-player Online Multiplayer tick & overlays for EM2
            if self.capture.is_none() {
                let level_name = self.report["startup_state"].as_str().unwrap_or("YensidsLab.HouseStart").to_owned();
                let (p_pos, p_vel, p_yaw, p_grounded) = self.playtest.as_ref().map_or(
                    (self.vp.camera_target, [0.; 3], 0., true),
                    |c| (c.player.position, c.player.velocity, c.player.yaw, c.player.grounded),
                );
                let (sy, cy) = self.vp.yaw.sin_cos();
                let em2_spinning = self.scene_events.as_ref().is_some_and(|e| e.spin_active());
                let em2_anim_t = self.ticks as f32 * super::STEP;
                self.multiplayer.tick(
                    ui.ctx(), &level_name, p_pos, p_vel, p_yaw, p_grounded, em2_spinning, None, 0, em2_anim_t, eye, [-sy, 0., cy],
                );
                self.multiplayer.draw_overlays(ui, rect, &view_projection, p_pos);
                match self.multiplayer.settings.game_mode {
                    super::multiplayer::game_modes::GameMode::PropHunt => {
                        self.multiplayer.prop_hunt.draw_hud(ui, rect, true);
                        if let Some(p2_r) = p2_rect {
                            self.multiplayer.prop_hunt.draw_hud(ui, p2_r, false);
                        }
                    }
                    super::multiplayer::game_modes::GameMode::Sandbox => {
                        let (sy, cy) = self.vp.yaw.sin_cos();
                        let (sp_a, cp_a) = self.vp.pitch.sin_cos();
                        let aim_fwd = [-cy * cp_a, -sp_a, -sy * cp_a];
                        let aim_eye = [
                            p_pos[0] + cy * cp_a * self.vp.distance,
                            p_pos[1] + 1.1 + sp_a * self.vp.distance,
                            p_pos[2] + sy * cp_a * self.vp.distance,
                        ];
                        let fallback_spawn = [p_pos[0] + aim_fwd[0] * 3.0, p_pos[1] + 0.1, p_pos[2] + aim_fwd[2] * 3.0];
                        let spawn_pos = self.static_collision.as_ref().map_or(fallback_spawn, |w| {
                            super::multiplayer::game_modes::SandboxRuntime::aim_spawn_position(
                                &w.collision, aim_eye, aim_fwd, fallback_spawn, 18.0,
                            )
                        });
                        let owner = self.multiplayer.local_player_id().unwrap_or(0);
                        let mut cfg = self.multiplayer.settings.sandbox.clone();
                        let egui_ctx = ui.ctx().clone();
                        self.multiplayer.sandbox.draw_ui(
                            &egui_ctx, ui, rect, spawn_pos, p_yaw, owner, &mut cfg, &mut self.multiplayer.characters,
                        );
                        if cfg != self.multiplayer.settings.sandbox {
                            self.multiplayer.settings.sandbox = cfg;
                            self.multiplayer.broadcast_lobby_settings();
                        }
                    }
                    super::multiplayer::game_modes::GameMode::CampaignCoop => {}
                }
            }
            if let Some(events) = &self.scene_events { events.hud.draw_letterbox(ui, rect); }
            if !paused && !self.options_open && self.preferences.hud {
                let device = usize::from(self.gamepad_prompts);
                if let (Some(events), Some(controller), Some(button)) =
                    (&self.scene_events, &self.playtest, &self.usable_buttons[device])
                {
                    if let Some(point) = events.playtest_use_prompt(controller.player.position) {
                        let label = (!self.gamepad_prompts).then_some("Space");
                        super::usable_prompt::draw_at_labeled(ui, rect, &view_projection, button, point, label);
                    }
                }
            }
            if let Some(events)=self.scene_events.as_mut() {
                if !paused && !self.capture_requested {
                    let delta=if self.capture.is_some(){super::STEP}else{elapsed};
                    events.advance_presentation(delta,delta);
                }
                #[allow(unused_mut)]
                let mut authored_dialogue = false;
                // Cursor3D model targeting is still pending. Use the original
                // UIhud reticle at the shared mouse/gamepad cursor position.
                let cursor_visible = self.playtest.is_some() && (self.mouse_captured || self.gamepad_prompts) && self.preferences.hud
                    && !paused && !self.options_open && events.hud.cursor_visible && !events.hud.cursor_only
                    && !events.playtest_input_restricted();
                #[allow(unused_mut)]
                let mut hud_cursor = false;
                #[cfg(feature = "blotworx-ui-render")]
                if let Some(hud) = pc_hud.as_mut() {
                    let [x, y] = self.cursor_cam.cursor;
                    let position = cursor_visible.then(|| rect.center() + egui::vec2(x * rect.width(), -y * rect.height()) * 0.5);
                    match hud.set_brush_cursor(ui, position) {
                        Ok(()) => hud_cursor = true,
                        Err(error) => log::warn!("EM2 HUD cursor: {error:#}"),
                    }
                }
                if hud_cursor {
                    // The HUD movie's own p1cursor is the brush cursor.
                } else if let Some(reticle) = self.aim_reticle.as_ref().filter(|_| cursor_visible) {
                    let [x, y] = self.cursor_cam.cursor;
                    let pos = rect.center() + egui::vec2(x * rect.width(), -y * rect.height()) * 0.5;
                    let scale = (rect.width() / 1280.).min(rect.height() / 720.);
                    ui.painter().with_clip_rect(rect).image(reticle.id(),
                        egui::Rect::from_center_size(pos, reticle.size_vec2() * scale),
                        egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)), egui::Color32::WHITE);
                } else if cursor_visible {
                    let [x, y] = self.cursor_cam.cursor;
                    let pos = rect.center() + egui::vec2(x * rect.width(), -y * rect.height()) * 0.5;
                    super::native_ui::draw_brush_reticle(ui, rect, pos, true);
                }
                #[allow(unused_mut)]
                let mut native_hud_active = true;
                #[cfg(feature = "blotworx-ui-render")]
                if let Some(hud) = pc_hud.as_mut() {
                    native_hud_active = false;
                    let mut properties = Vec::with_capacity(11);
                    properties.extend([
                        ("ShowGameHud", (self.preferences.hud && events.hud.hud_visible && !paused).into()),
                        ("UseCursorOnly", events.hud.cursor_only.into()),
                        ("HideCursor", (!events.hud.cursor_visible).into()),
                        ("UseMinimal2DHud", f64::from(events.hud.hud2d).into()),
                        ("CutSceneActive", events.playtest_input_restricted().into()),
                        ("ShowSubtitles", self.preferences.em2.subtitles.into()),
                        ("OswaldIsActive", events.hud_has_oswald().into()),
                    ]);
                    let (etickets, scrap, pins) = events.hud_currencies();
                    let paint_max = events.paint_max.max(1.0);
                    let thinner_max = events.thinner_max.max(1.0);
                    let paint_pct = ((events.paint_ammo / paint_max) * 100.0).clamp(0.0, 100.0);
                    let thinner_pct = ((events.thinner_ammo / thinner_max) * 100.0).clamp(0.0, 100.0);
                    let paint_segs = (paint_max / 10.0).round().clamp(1.0, 10.0);
                    let thinner_segs = (thinner_max / 10.0).round().clamp(1.0, 10.0);
                    properties.extend([
                        ("OswaldIsPlayerControlled", self.split.active.into()),
                        ("MickeyPaintMax", f64::from(paint_max).into()),
                        ("MickeyPaintSegment", f64::from(paint_segs).into()),
                        ("MickeyPaintPercent", f64::from(paint_pct).into()),
                        ("MickeyThinnerMax", f64::from(thinner_max).into()),
                        ("MickeyThinnerSegment", f64::from(thinner_segs).into()),
                        ("MickeyThinnerPercent", f64::from(thinner_pct).into()),
                        ("TicketCount", f64::from(etickets).into()),
                        ("ETicketCount", f64::from(etickets).into()),
                        ("ScrapCount", f64::from(scrap).into()),
                        ("ScrapMetalCount", f64::from(scrap).into()),
                        ("PinsCount", f64::from(pins).into()),
                        ("PinCount", f64::from(pins).into()),
                        ("GoldPinCount", 0.0f64.into()),
                        ("SilverPinCount", 0.0f64.into()),
                        ("BronzePinCount", 0.0f64.into()),
                        ("ClothCount", 0.0f64.into()),
                    ]);
                    // EM2 UIGamePropertyHelpers exposes max HP and a 1-based
                    // current life frame, which the shipped Life clip subtracts 1 from.
                    for (slot, max_name, current_name) in [(0, "MickeyLifeSegment", "MickeyCurrentLifeSegment"),
                        (1, "OswaldLifeSegment", "OswaldCurrentLifeSegment")] {
                        if let Some((max, current)) = events.hud_health(slot) {
                            properties.extend([(max_name, max.into()), (current_name, (current + 1.).into())]);
                        }
                    }
                    let shown = hud.sync_dialogue(events.active_dialogue_line());
                    let result = shown.and_then(|shown| {
                        authored_dialogue = shown;
                        hud.present(ui, shown && !paused && self.playback.is_none(), &properties)
                    });
                    if self.capture.is_some() {
                        if let Ok(snapshot) = hud.dialogue_diagnostics() {
                            self.report["authored_dialogue_movie"] = snapshot;
                        }
                        self.report["authored_hud"] = hud.property_diagnostics();
                        self.report["hud_cursor_path"] = serde_json::json!(hud.brush_cursor_path());
                        self.report["aim_reticle_visible"] = serde_json::json!(cursor_visible && self.aim_reticle.is_some());
                    }
                    match result {
                        Ok(Some(super::ui_movie::PcAction::DialogueClosed)) => {
                            if let Err(error) = events.answer_playtest_dialogue(0, &mut self.global_state, &mut self.scripts) {
                                self.report["dialogue_error"] = serde_json::json!(format!("{error:#}"));
                            }
                        }
                        Err(error) => {
                            log::warn!("EM2 HUD presentation: {error:#}");
                            *pc_hud = None;
                            authored_dialogue = false;
                        }
                        _ => {}
                    }
                    self.report["authored_dialogue"] = serde_json::json!(authored_dialogue);
                }
                if native_hud_active && self.preferences.hud && events.hud.hud_visible && !paused {
                    let (etickets, scrap, pins) = events.hud_currencies();
                    let (max_hp, cur_hp) = events
                        .hud_health(0)
                        .map(|(max, cur)| (max as f32, cur as f32))
                        .unwrap_or((5.0, 5.0));
                    let oswald_hp = events
                        .hud_has_oswald()
                        .then(|| events.hud_health(1).map(|(max, cur)| (cur as f32, max as f32)))
                        .flatten();
                    let snap = super::native_ui::HudSnapshot {
                        is_em2: true,
                        visible: !events.playtest_input_restricted(),
                        show_ammo: !events.hud.hud2d,
                        health: cur_hp,
                        max_health: max_hp.max(1.0),
                        oswald_health: oswald_hp,
                        paint: events.paint_ammo,
                        paint_max: events.paint_max.max(1.0),
                        thinner: events.thinner_ammo,
                        thinner_max: events.thinner_max.max(1.0),
                        e_tickets: etickets,
                        scrap_metal: Some(scrap),
                        pins: (pins > 0).then_some(pins),
                        countdown: None,
                    };
                    super::native_ui::draw_gameplay_hud(ui, rect, &snap);
                }
                events.hud.draw(ui);
                let buttons=super::input::poll().buttons;let edges=buttons&!self.dialogue_pad;self.dialogue_pad=buttons;
                if !paused && !authored_dialogue {
                    events.draw_playtest_dialogue(ui,edges,&mut self.global_state,&mut self.scripts);
                }
            }
        });
        let map_title = self.scene_events.as_ref().map_or("UI_NoMap", |events| events.map_title_key());
        pause.show(ui, &self.movie_root, map_title,
            || self.scene_events.as_ref().map_or_else(Default::default, |events| events.pause_map()),
            &mut self.preferences);
        // Authored modules and their queued commands remain owned by the
        // common script runtime until world initialization can dispatch them.
        // Scene events retain unsupported commands and stop at their first missing service.
        let _=(&self.scripts,&self.static_collision);
        // A valid queued movie owns the next presentation even when another
        // scene callback is unsupported. Do not capture/freeze before its first frame.
        let waiting_movie=self.scene_events.as_ref().is_some_and(|events|events.movies.pending.is_some());
        let ready=!waiting_movie && ((self.capture_movie_frame.is_none() && self.previous_ticks + self.ticks>=self.capture_tick.max(1))
            || (self.playtest.is_none() && self.scene_events.as_ref().is_some_and(|events|events.halted().is_some())));
        self.finish_capture(&ctx,ready,movie_player.as_ref().and_then(|movie| movie.frame));ctx.request_repaint();
    }
}
impl Bootstrap {
    fn draw_visibility(&self, index: usize) -> (bool, Option<super::scene_static_collision::JigsawDraw>) {
        use super::scene_static_collision::JigsawDraw;
        let Some(events) = &self.scene_events else { return (!self.hidden_draws.contains(&index), None); };
        let source = &self.draw_sources[index];
        let paint = events.jigsaw_draw(source.scene, source.entity, source.mesh);
        (!events.hidden_source(source.scene, source.entity) && paint != Some(JigsawDraw::Hidden), paint)
    }

    fn finish_capture(&mut self,ctx:&egui::Context,ready:bool,movie_frame:Option<u32>) {
        self.frame+=1;
        if self.capture.is_some() && !self.capture_requested && ready {
            if let Some(events) = &self.scene_events {
                self.report["scene_events"]["world"] = events.summary();
            }
            if self.playtest.is_some(){
                let mut bounds=Vec::new();
                for (index,(draw,source)) in self.draws.iter().zip(&self.draw_sources).enumerate(){
                    let mut lo=[f32::INFINITY;3];let mut hi=[f32::NEG_INFINITY;3];
                    for mask in 0..8 {let p=std::array::from_fn::<_,3,_>(|i|if mask&(1<<i)==0{draw.aabb_min[i]}else{draw.aabb_max[i]});
                        for axis in 0..3 {let v=draw.trans_mat[axis]*p[0]+draw.trans_mat[4+axis]*p[1]+draw.trans_mat[8+axis]*p[2]+draw.trans_mat[12+axis];lo[axis]=lo[axis].min(v);hi[axis]=hi[axis].max(v);}
                    }
                    let span=(0..3).map(|i|(hi[i]-lo[i]).powi(2)).sum::<f32>().sqrt();
                    let distance=(0..3).map(|i|((hi[i]+lo[i])*0.5-self.vp.camera_target[i]).powi(2)).sum::<f32>().sqrt();
                    bounds.push((span/(distance+0.1),serde_json::json!({"draw":index,"scene":source.scene,"entity":source.entity,"node":source.path,"source":self.scene_events.as_ref().map(|e|e.source_description(source.scene,source.entity)),"local_min":draw.aabb_min,"local_max":draw.aabb_max,"world_min":lo,"world_max":hi,"matrix":draw.trans_mat})));
                }
                bounds.sort_by(|a,b|b.0.total_cmp(&a.0));
                self.report["capture_draw_bounds"]=serde_json::json!(bounds.into_iter().take(24).map(|(_,v)|v).collect::<Vec<_>>());
            }
            self.report["capture"]=serde_json::json!({"animation_tick":self.previous_ticks + self.ticks,"scene_tick":self.ticks,"fixed_delta":super::STEP,
                "movie_frame":movie_frame,"requested_movie_frame":self.capture_movie_frame,
                "actors_frozen_during_readback":true});
            self.capture_requested=true;ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
        }
        for event in ctx.input(|i|i.events.clone()) {
            if let egui::Event::Screenshot {image,..}=event {
                if let Some(path)=self.capture.take() {
                    self.report["player_shadow"] = serde_json::json!(&*self.vp.model_shadow_report.lock().unwrap());
                    {
                        let w=self.vp.render_work.lock().unwrap();let n=self.perf[1].max(1.);let rf=(w.frames as f64).max(1.);
                        self.report["perf"]=serde_json::json!({"frames":self.perf[1],"frame_ms_avg":self.perf[2]/n,"sim_ms_avg":self.perf[0]/n,
                            "submission_ms_avg":w.submission_total_ms/rf,"submission_ms_max":w.submission_max_ms,"gpu_ms_avg":if w.gpu_samples>0 {w.gpu_total_ms/w.gpu_samples as f64}else{-1.},
                            "native_draws":w.platform_native_draws,"fixed_function_draws":w.submitted_fixed_draws,"native_errors":w.platform_native_errors.values().sum::<usize>(),
                            "shadow_pass_frames":w.shadow_pass_frames,"shadow_casters_per_frame":w.shadow_caster_draws as f64/rf,"rejected_main_draws":w.rejected_main_draws});
                    }
                    if self.vp.pixel_probe.is_some() {
                        let mut work=serde_json::to_value(&*self.vp.render_work.lock().unwrap()).unwrap_or_default();
                        let visible:Vec<_>=self.draw_sources.iter().enumerate().filter(|(index,_)|self.draw_visibility(*index).0).collect();
                        if let Some(history)=work["pixel_history"].as_array_mut() {for entry in history {
                            if let Some((index,source))=entry["draw"].as_u64().and_then(|i|visible.get(i as usize)) {
                                entry["source_draw"]=serde_json::json!(index);
                                entry["source"]=serde_json::json!({"scene":source.scene,"entity":source.entity,"node":source.path});
                            }
                        }}
                        self.report["scene_render_work"]=work;
                    }
                    let result=(||->Result<()> {
                        // The game window is opaque. Framebuffer alpha carries
                        // material data, not screenshot coverage; exporting it
                        // makes solid meshes transparent in image viewers.
                        let rgb:Vec<u8>=image.pixels.iter().flat_map(|p|[p.r(),p.g(),p.b()]).collect();
                        image::save_buffer(&path,&rgb,image.size[0] as u32,image.size[1] as u32,image::ColorType::Rgb8)?;
                        std::fs::write(path.with_extension("runtime.json"),serde_json::to_vec_pretty(&self.report)?)?;Ok(())
                    })();
                    let _=self.tx.send(result);ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
        ctx.request_repaint();
    }
}

/// Script/scene errors go to the log (file + console), each distinct message once.
fn log_script_error(kind:&str,message:&str) {
    static SEEN:std::sync::Mutex<Option<HashSet<String>>>=std::sync::Mutex::new(None);
    let key=format!("{kind}: {message}");
    if let Ok(mut seen)=SEEN.lock() {if seen.get_or_insert_with(Default::default).insert(key.clone()) {log::error!("{key}");}}
}
