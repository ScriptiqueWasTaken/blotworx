//! Loose BIKi movie handoff. Codec processes never execute game code.
//! Native request ordering/defaults: REL1f8c44, 1f878c, 1f8800.
//! Aspect policy, optional flag meanings and global MovieState events still
//! require reference validation; this is functional playback, not full parity.
#[path = "movie_ending.rs"]
mod ending;

use anyhow::{ensure, Context, Result};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Child, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError},
        Arc, Mutex,
    },
    time::Instant,
};

#[derive(Clone, Copy, Debug, serde::Serialize)]
pub(super) enum FrontendSkip {
    Unskippable,
    AcceptAfter(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
enum SoundtrackReel {
    Credits,
    Teaser,
}

impl SoundtrackReel {
    fn filename(self) -> &'static str {
        match self {
            Self::Credits => "Movies/fmv_credits.bik",
            Self::Teaser => "Movies/fmv_teaser.bik",
        }
    }

    fn event(self) -> &'static str {
        match self {
            Self::Credits => "Play_music_credits",
            Self::Teaser => "Play_fmv_teaser",
        }
    }
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct Request {
    pub serial: u64,
    pub filename: String,
    pub flags: [bool; 2],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) frontend_skip: Option<FrontendSkip>,
    #[serde(skip_serializing_if = "Option::is_none")]
    soundtrack_reel: Option<SoundtrackReel>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    ending: Vec<String>,
}

/// REL398cc registers credits as state 13. EndGame returns 13 at baaa4
/// and b8684/b89d4 play the teaser before returning to StartScreen when
/// the preceding state was outside Extras.
#[derive(Default, serde::Serialize)]
enum EndingTail {
    #[default]
    Idle,
    Credits,
    Teaser,
    Title,
}
#[derive(Default)]
pub struct Requests {
    pub pending: Option<Request>,
    ending: Vec<String>,
    ending_total: usize,
    ending_tail: EndingTail,
    startup: Option<std::collections::VecDeque<(String, FrontendSkip)>>,
    title_ready: bool,
    pub submitted: u64,
    pub completed: u64,
    pub last_completed: Option<String>,
}
impl Requests {
    pub fn lua(
        &mut self,
        lua: &mlua::Lua,
        args: mlua::MultiValue,
    ) -> mlua::Result<mlua::MultiValue> {
        // The original pops at most the final four values, ignoring the entity.
        if args.len() < 2 {
            return Err(mlua::Error::external(
                "PlayMovieInternal requires entity and filename",
            ));
        }
        let start = args.len().saturating_sub(4);
        let Some(filename) = lua.coerce_string(args[start + 1].clone())? else {
            return Ok(vec![mlua::Value::Boolean(false)].into());
        };
        let filename = filename.to_str()?.to_owned();
        if filename.is_empty() {
            return Ok(vec![mlua::Value::Boolean(false)].into());
        }
        let truth = |index: usize| {
            args.get(start + index).map_or(true, |value| {
                !matches!(value, mlua::Value::Nil | mlua::Value::Boolean(false))
            })
        };
        self.submitted = self
            .submitted
            .checked_add(1)
            .ok_or_else(|| mlua::Error::external("Movie request counter overflow"))?;
        self.pending = Some(Request {
            serial: self.submitted,
            filename,
            flags: [truth(2), truth(3)],
            frontend_skip: None,
            soundtrack_reel: None,
            ending: Vec::new(),
        });
        Ok(vec![mlua::Value::Boolean(true)].into())
    }
    pub(super) fn start_ending(&mut self, paths: Vec<String>) {
        self.ending_total = paths.len();
        self.ending = paths;
        self.ending_tail = EndingTail::Credits;
    }

    /// Retail RELc4ba8..c4ca0 reads consecutive name/value pairs. StartScreen
    /// is the terminal frontend command, while .bik entries feed playback.
    pub(super) fn start_frontend(&mut self, sequence: &str) -> Result<()> {
        if sequence == "Credits:0" {
            self.start_ending(Vec::new());
            return Ok(());
        }
        let movies = if sequence == "StartScreen:0" {
            ""
        } else {
            sequence.strip_suffix(":StartScreen:0")
                .context("Frontend sequence has no supported title-screen command")?
        };
        let mut tokens = movies.split_terminator(':');
        let mut clips = std::collections::VecDeque::new();
        while let Some(filename) = tokens.next() {
            ensure!(filename.to_ascii_lowercase().ends_with(".bik"),
                "Unsupported frontend sequence entry {filename:?}");
            let control = tokens.next().context("Missing frontend movie control word")?.parse::<i32>()?;
            let skip = match control {
                -1 => FrontendSkip::Unskippable,
                0.. => FrontendSkip::AcceptAfter(control as u32),
                _ => anyhow::bail!("Unsupported frontend movie control word {control}"),
            };
            clips.push_back((filename.to_owned(), skip));
        }
        self.startup = Some(clips);
        self.title_ready = false;
        Ok(())
    }

    pub(super) fn take_title(&mut self) -> bool {
        std::mem::take(&mut self.title_ready)
    }

    pub(super) fn take_next(&mut self) -> Option<Request> {
        if let Some(pending) = self.pending.take() {
            return Some(pending);
        }
        if let Some(startup) = &mut self.startup {
            if let Some((filename, skip)) = startup.pop_front() {
                self.submitted += 1;
                return Some(Request { serial: self.submitted, filename, flags: [true, true], frontend_skip: Some(skip), soundtrack_reel: None, ending: Vec::new() });
            }
            self.startup = None;
            self.title_ready = true;
        }
        let ending = std::mem::take(&mut self.ending);
        let (filename, soundtrack_reel) = if let Some(filename) = ending.first() {
            (filename.clone(), None)
        } else {
            match std::mem::take(&mut self.ending_tail) {
                EndingTail::Idle => return None,
                EndingTail::Credits => {
                    self.ending_tail = EndingTail::Teaser;
                    let reel = SoundtrackReel::Credits;
                    (reel.filename().into(), Some(reel))
                }
                EndingTail::Teaser => {
                    self.ending_tail = EndingTail::Title;
                    let reel = SoundtrackReel::Teaser;
                    (reel.filename().into(), Some(reel))
                }
                EndingTail::Title => {
                    self.title_ready = true;
                    return None;
                }
            }
        };
        self.submitted += 1;
        Some(Request { serial: self.submitted, filename, flags: [true, true], frontend_skip: None, soundtrack_reel, ending })
    }

    pub fn summary(&self) -> serde_json::Value {
        serde_json::json!({"pending":self.pending,"submitted":self.submitted,"completed":self.completed,"last_completed":self.last_completed,"ending_total":self.ending_total,"ending_remaining":self.ending,"ending_tail":self.ending_tail,"startup_remaining":self.startup,"title_ready":self.title_ready})
    }
}
#[derive(Clone, Debug, serde::Serialize)]
pub struct Header {
    pub frames: u32,
    pub width: u32,
    pub height: u32,
    pub fps: [u32; 2],
    pub audio_tracks: u32,
    pub audio: Option<(u32, u16)>,
    pub audio_streams: Vec<super::movie_tracks::Track>,
}
impl Header {
    pub fn read(path: &Path) -> Result<Self> {
        let mut file = File::open(path)?;
        let length = file.metadata()?.len();
        let mut bytes = [0u8; 44];
        file.read_exact(&mut bytes)?;
        ensure!(
            &bytes[..4] == b"BIKi",
            "Unsupported Bink variant {:?}",
            &bytes[..4]
        );
        let word =
            |offset: usize| u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
        ensure!(
            u64::from(word(4)) + 8 == length,
            "Bink declared size differs from file length"
        );
        let (frames, width, height) = (word(8), word(20), word(24));
        let fps = [word(28), word(32)];
        let tracks = word(40);
        ensure!(
            frames > 0 && width > 0 && height > 0 && fps[0] > 0 && fps[1] > 0,
            "Invalid Bink dimensions/frame rate"
        );
        ensure!(word(16) == frames, "Bink repeated frame count mismatch");
        let table = 44u64
            .checked_add(u64::from(tracks) * 12)
            .context("Bink table overflow")?;
        ensure!(
            table + (u64::from(frames) + 1) * 4 <= length,
            "Truncated Bink track/frame table"
        );
        let mut audio_streams=Vec::new();
        file.seek(SeekFrom::Start(44+u64::from(tracks)*4))?;
        let mut formats=Vec::new();
        for _ in 0..tracks {
            let mut b=[0;4];file.read_exact(&mut b)?;let packed=u32::from_le_bytes(b);
            let rate=packed&0xffff;ensure!(rate>0,"Invalid Bink audio rate");
            formats.push((rate,if packed&0x2000_0000!=0 {2}else{1}));
        }
        for (rate,channels) in formats {
            let mut b=[0;4];file.read_exact(&mut b)?;
            audio_streams.push(super::movie_tracks::Track {id:u32::from_le_bytes(b),rate,channels});
        }
        let audio=audio_streams.first().map(|track|(track.rate,track.channels));
        file.seek(SeekFrom::Start(table))?;
        let mut previous = 0;
        for index in 0..=frames {
            let mut b = [0; 4];
            file.read_exact(&mut b)?;
            let offset = u64::from(u32::from_le_bytes(b) & !1);
            ensure!(
                offset >= table + (u64::from(frames) + 1) * 4
                    && offset >= previous
                    && offset <= length,
                "Invalid Bink frame offset {index}"
            );
            previous = offset;
        }
        let size = u64::from(width) * u64::from(height) * 4;
        ensure!(
            usize::try_from(size).is_ok(),
            "Movie frame exceeds address space"
        );
        Ok(Self {
            frames,
            width,
            height,
            fps,
            audio_tracks: tracks,
            audio,
            audio_streams,
        })
    }
    fn duration(&self) -> f64 {
        f64::from(self.frames) * f64::from(self.fps[1]) / f64::from(self.fps[0])
    }
}
pub fn resolve(root: &Path, name: &str) -> Result<PathBuf> {
    let relative = name.replace('\\', "/");
    let relative = match relative.split_once('/') {
        Some((prefix, file)) if prefix.eq_ignore_ascii_case("Movies") => file,
        _ => relative.as_str(),
    };
    let mut path = root.join("Movies");
    for part in relative.split('/') {
        ensure!(
            !part.is_empty() && part != "." && part != ".." && !part.contains(':'),
            "Invalid movie path {name:?}"
        );
        let exact = path.join(part);
        path = if exact.exists() {
            exact
        } else {
            let mut matches = std::fs::read_dir(&path)?
                .filter_map(|entry| entry.ok())
                .filter(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .eq_ignore_ascii_case(part)
                });
            let found = matches
                .next()
                .with_context(|| format!("Movie path component {part:?} not found"))?
                .path();
            ensure!(
                matches.next().is_none(),
                "Ambiguous movie path component {part:?}"
            );
            found
        };
    }
    let base = root.join("Movies").canonicalize()?;
    let path = path.canonicalize()?;
    ensure!(
        path.starts_with(base) && path.is_file(),
        "Movie path escapes Movies directory"
    );
    Ok(path)
}
struct Cancellation {
    stop: AtomicBool,
    children: Mutex<Vec<Arc<Mutex<Child>>>>,
}
impl Cancellation {
    fn cancel(&self) {
        self.stop.store(true, Ordering::Release);
        if let Ok(children) = self.children.lock() {
            for child in children.iter() {
                if let Ok(mut child) = child.lock() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
        }
    }
}
enum Video {
    Frame(u32, Vec<u8>),
    End,
    Error(String),
}
enum Audio {
    Samples(Vec<i16>),
    End,
    Error(String),
}
#[derive(Clone, Debug)]
pub(super) struct ResolvedSubtitle {
    pub start_frame: u32,
    pub end_frame: u32,
    pub text: String,
}

pub(super) fn load_subtitles(root: &Path, filename: &str) -> Vec<ResolvedSubtitle> {
    let stem = Path::new(filename)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    if stem.is_empty() {
        return Vec::new();
    }
    let sub_name = format!("{}.sub", stem.to_ascii_lowercase());
    let Ok(mut store) = super::resource_store::Store::new(
        root,
        &["subtitles.pak".to_owned(), "English_NTSC.pak".to_owned()],
    ) else {
        return Vec::new();
    };
    let sub_path = [
        format!("Subtitles/{stem}.sub"),
        format!("subtitles/{stem}.sub"),
        format!("{stem}.sub"),
    ]
    .into_iter()
    .find_map(|candidate| store.read(&candidate).ok())
    .or_else(|| {
        // Fallback: scan packfile entries for case-insensitive basename match.
        let pak_path = root.join("packfiles").join("subtitles.pak");
        let pak_bytes = std::fs::read(&pak_path).ok()?;
        let stored = crate::pack_io::read(pak_bytes).ok()?;
        stored
            .pak
            .files
            .into_iter()
            .find(|vf| {
                vf.path
                    .replace('\\', "/")
                    .rsplit('/')
                    .next()
                    .is_some_and(|base| base.to_ascii_lowercase() == sub_name)
            })
    });
    let Some(sub_file) = sub_path else {
        return Vec::new();
    };
    let Ok(parsed) = crate::subtitles::SubtitleFile::load(
        &sub_file.data,
        epic_mickey_lib_rs::file_manipulator::EndianType::BIG,
    ) else {
        return Vec::new();
    };
    if parsed.cues.is_empty() {
        return Vec::new();
    }
    let dct = store
        .read("Localize/ENGLISH_NTSC_RVL.dct")
        .ok()
        .map(|f| epic_mickey_lib_rs::dct::DCT::from_binary(f.data));
    parsed
        .cues
        .into_iter()
        .filter_map(|cue| {
            let text = dct
                .as_ref()
                .and_then(|locale| {
                    let hash = epic_mickey_lib_rs::dct::epic_mickey_hash(
                        cue.identifier.as_bytes(),
                        locale.hash_seed,
                    );
                    locale
                        .dialog_entries
                        .iter()
                        .find(|entry| entry.hashed_key == hash)
                        .map(|entry| entry.text.clone())
                })
                .unwrap_or(cue.identifier);
            let trimmed = text.trim().to_owned();
            if trimmed.is_empty() {
                None
            } else {
                Some(ResolvedSubtitle {
                    start_frame: cue.start_frame,
                    end_frame: cue.end_frame,
                    text: trimmed,
                })
            }
        })
        .collect()
}

struct Ready {
    header: Header,
    audio_plan:Option<super::movie_tracks::Plan>,
    reel_audio: Option<super::audio_codec::Info>,
    ending: Option<ending::Sequence>,
    video: Receiver<Video>,
    audio: Option<Receiver<Audio>>,
    subtitles: Vec<ResolvedSubtitle>,
}
impl Ready {
    fn duration(&self) -> f64 {
        self.ending.as_ref().map_or_else(|| self.header.duration(), |ending| ending.duration)
    }

    fn frame_time(&self, frame: u32) -> f64 {
        self.ending.as_ref().map_or_else(|| ending::frame_seconds(&self.header, frame), |ending| ending.frame_time(frame))
    }
}

fn child(
    exe: &Path,
    path: &Path,
    audio_plan: Option<&super::movie_tracks::Plan>,
    cancel: &Arc<Cancellation>,
) -> Result<(
    Arc<Mutex<Child>>,
    std::process::ChildStdout,
    Arc<Mutex<String>>,
)> {
    let mut command = super::movie_codec::command(exe);
    command
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-threads",
            "1",
            "-i",
        ])
        .arg(path);
    if let Some(plan) = audio_plan {
        let (rate,channels)=(plan.rate,plan.channels);
        let map=if let Some(filter)=plan.filter() {command.args(["-filter_complex",&filter]);"[bwx_movie_audio]".to_owned()}
            else {format!("0:a:{}",plan.streams[0])};
        command.args([
            "-map",
            &map,
            "-vn",
            "-f",
            "s16le",
            "-acodec",
            "pcm_s16le",
            "-ar",
            &rate.to_string(),
            "-ac",
            &channels.to_string(),
        ]);
    } else {
        command.args([
            "-map",
            "0:v:0",
            "-an",
            "-fps_mode",
            "passthrough",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
        ]);
    }
    let mut child = command
        .arg("pipe:1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child.stdout.take().context("Movie codec stdout missing")?;
    let mut stderr = child.stderr.take().context("Movie codec stderr missing")?;
    let diagnostic = Arc::new(Mutex::new(String::new()));
    let output = diagnostic.clone();
    std::thread::spawn(move || {
        let mut bytes = [0; 4096];
        while let Ok(count) = stderr.read(&mut bytes) {
            if count == 0 {
                break;
            }
            if let Ok(mut text) = output.lock() {
                if text.len() < 16384 {
                    text.push_str(&String::from_utf8_lossy(&bytes[..count]));
                    if text.len() >= 16384 {
                        text.push_str("\n[codec diagnostics truncated]");
                    }
                }
            }
        }
    });
    let child = Arc::new(Mutex::new(child));
    cancel
        .children
        .lock()
        .map_err(|_| anyhow::anyhow!("Movie process registry poisoned"))?
        .push(child.clone());
    if cancel.stop.load(Ordering::Acquire) {
        cancel.cancel();
        anyhow::bail!("Movie canceled");
    }
    Ok((child, stdout, diagnostic))
}
fn finish(child: &Arc<Mutex<Child>>, diagnostic: &Arc<Mutex<String>>) -> Result<()> {
    let status = child
        .lock()
        .map_err(|_| anyhow::anyhow!("Movie process lock poisoned"))?
        .wait()?;
    ensure!(
        status.success(),
        "Movie decoder exited {status}: {}",
        diagnostic
            .lock()
            .map(|text| text.clone())
            .unwrap_or_default()
    );
    Ok(())
}
fn decode_video_clip(
    exe: &Path,
    path: &Path,
    header: &Header,
    first_frame: u32,
    cancel: &Arc<Cancellation>,
    tx: &SyncSender<Video>,
) -> Result<bool> {
    let (child, mut stdout, diagnostic) = child(exe, path, None, cancel)?;
    let size = usize::try_from(u64::from(header.width) * u64::from(header.height) * 4)?;
    for local_frame in 0..header.frames {
        if cancel.stop.load(Ordering::Acquire) {
            return Ok(false);
        }
        let mut rgba = vec![0; size];
        stdout.read_exact(&mut rgba)
            .with_context(|| format!("Decode {} frame {local_frame}", path.display()))?;
        if tx.send(Video::Frame(first_frame + local_frame, rgba)).is_err() {
            return Ok(false);
        }
    }
    ensure!(stdout.read(&mut [0])? == 0, "Movie decoder produced unexpected extra frames");
    finish(&child, &diagnostic)?;
    Ok(true)
}

fn video_worker(
    exe: PathBuf,
    path: PathBuf,
    header: Header,
    cancel: Arc<Cancellation>,
    tx: SyncSender<Video>,
) {
    let terminal = match decode_video_clip(&exe, &path, &header, 0, &cancel, &tx) {
        Ok(true) => Video::End,
        Ok(false) => return,
        Err(error) => Video::Error(format!("{error:#}")),
    };
    let _ = tx.send(terminal);
}
fn audio_worker(
    exe: PathBuf,
    path: PathBuf,
    cancel: Arc<Cancellation>,
    tx: SyncSender<Audio>,
    plan: super::movie_tracks::Plan,
) {
    let result = (|| -> Result<()> {
        let (child, mut stdout, diagnostic) = child(&exe, &path, Some(&plan), &cancel)?;
        let align = usize::from(plan.channels) * 2;
        loop {
            if cancel.stop.load(Ordering::Acquire) {
                return Ok(());
            }
            let mut bytes = vec![0; 1024 * align];
            let mut count = 0;
            while count < bytes.len() {
                let read = stdout.read(&mut bytes[count..])?;
                if read == 0 {
                    break;
                }
                count += read;
            }
            ensure!(
                count % align == 0,
                "Decoded movie audio is not frame aligned"
            );
            if count == 0 {
                break;
            }
            let samples = bytes[..count]
                .chunks_exact(2)
                .map(|b| i16::from_le_bytes([b[0], b[1]]))
                .collect();
            if tx.send(Audio::Samples(samples)).is_err() {
                return Ok(());
            }
        }
        finish(&child, &diagnostic)?;
        let _ = tx.send(Audio::End);
        Ok(())
    })();
    if let Err(error) = result {
        let _ = tx.send(Audio::Error(format!("{error:#}")));
    }
}
/// Credits and the teaser have separate authored Wwise cues (RELb8cb0
/// and b8dcc). The streamed cue owns the presentation clock.
fn reel_audio(root: &Path, header: &Header, reel: SoundtrackReel) -> Result<ending::Soundtrack> {
    let decoder = ending::soundtrack(root, reel.event())?;
    let frames = header.duration() * f64::from(decoder.info().rate);
    ensure!(
        (decoder.info().frames as f64 - frames).abs() <= 1.,
        "Audio and picture durations disagree for {}", reel.filename(),
    );
    Ok(decoder)
}

fn stream_reel_audio(mut decoder: ending::Soundtrack, tx: SyncSender<Audio>) {
    loop {
        let message = match decoder.read_chunk() {
            Ok(Some(samples)) => Audio::Samples(samples),
            Ok(None) => Audio::End,
            Err(error) => Audio::Error(format!("{error:#}")),
        };
        let done = !matches!(message, Audio::Samples(_));
        if tx.send(message).is_err() || done {
            break;
        }
    }
}

pub struct Player {
    pub request: Request,
    ready: Receiver<Result<Ready, String>>,
    streams: Option<Ready>,
    cancel: Arc<Cancellation>,
    audio: Option<super::movie_audio::Stream>,
    audio_end: bool,
    video_end: bool,
    next: Option<(u32, Vec<u8>)>,
    texture: Option<egui::TextureHandle>,
    pub frame: Option<u32>,
    started: Option<Instant>,
    pub error: Option<String>,
    pub completed: bool,
    seconds: f64,
    skip: Option<super::movie_skip::Hold>,
    skip_clock: Instant,
    skipped: bool,
    loop_frames: Option<Vec<egui::ColorImage>>,
    native_skip_prompt: bool,
    show_subtitles: bool,
    #[cfg(target_os = "emscripten")]
    web_video_id: i32,
    #[cfg(target_os = "emscripten")]
    web_video_buf: Vec<u8>,
    #[cfg(target_os = "emscripten")]
    web_video_root: PathBuf,
    #[cfg(target_os = "emscripten")]
    web_video_looping: bool,
    #[cfg(target_os = "emscripten")]
    web_video_started: bool,
}
impl Player {
    pub fn new(root: PathBuf, request: Request, skip_seconds: Option<f32>) -> Self {
        let audio = if request.frontend_skip.is_some() {
            super::movie_tracks::Selection::WiiTrackZero
        } else {
            super::movie_tracks::Selection::SingleTrack
        };
        Self::with_audio_selection(root,request,skip_seconds,audio)
    }
    pub fn with_audio_selection(root:PathBuf,request:Request,skip_seconds:Option<f32>,selection:super::movie_tracks::Selection)->Self {
        let cancel = Arc::new(Cancellation {
            stop: AtomicBool::new(false),
            children: Mutex::new(Vec::new()),
        });
        let worker_cancel = cancel.clone();
        let (tx, ready) = mpsc::channel();
        #[cfg(target_os = "emscripten")]
        {
            let _ = (worker_cancel, tx);
            let skip_empty = request.filename.trim().is_empty() && request.ending.is_empty();
            return Self {
                request,
                ready,
                streams: None,
                cancel,
                audio: None,
                audio_end: true,
                video_end: skip_empty,
                next: None,
                texture: None,
                frame: None,
                started: None,
                error: None,
                completed: skip_empty,
                seconds: 0.,
                skip: skip_seconds.map(super::movie_skip::Hold::new),
                skip_clock: Instant::now(),
                skipped: false,
                loop_frames: None,
                native_skip_prompt: false,
                show_subtitles: true,
                web_video_id: 0,
                web_video_buf: Vec::new(),
                web_video_root: root,
                web_video_looping: false,
                web_video_started: false,
            };
        }
        #[cfg(not(target_os = "emscripten"))]
        {
        let worker_request = request.clone();
        std::thread::spawn(move || {
            let result = (|| -> Result<Ready> {
                ensure!(
                    worker_request.flags == [true, true],
                    "Non-default native movie options are not reconstructed: {:?}",
                    worker_request.flags
                );
                if !worker_request.ending.is_empty() {
                    return ending::prepare(&root, &worker_request.ending, worker_cancel);
                }
                let path = resolve(&root, &worker_request.filename)?;
                let header = Header::read(&path)?;
                let decoder = worker_request.soundtrack_reel
                    .map(|reel| reel_audio(&root, &header, reel)).transpose()?;
                let reel_audio = decoder.as_ref().map(|decoder| decoder.info().clone());
                let audio_plan = if reel_audio.is_none() {
                    super::movie_tracks::Plan::select(&header.audio_streams, &selection)?
                } else {
                    None
                };
                let exe = super::movie_codec::provision()?;
                let (video_tx, video) = mpsc::sync_channel(2);
                let audio = if let Some(decoder) = decoder {
                    let (tx, audio) = mpsc::sync_channel(8);
                    std::thread::spawn(move || stream_reel_audio(decoder, tx));
                    Some(audio)
                } else if let Some(plan) = audio_plan.clone() {
                    let (audio_tx, audio) = mpsc::sync_channel(8);
                    let (exe, path, cancel) = (
                        exe.clone(),
                        path.clone(),
                        worker_cancel.clone(),
                    );
                    std::thread::spawn(move || audio_worker(exe, path, cancel, audio_tx,plan));
                    Some(audio)
                } else {
                    None
                };
                let subtitles = load_subtitles(&root, &worker_request.filename);
                let h = header.clone();
                std::thread::spawn(move || video_worker(exe, path, h, worker_cancel, video_tx));
                Ok(Ready {
                    header,
                    audio_plan,
                    reel_audio,
                    ending: None,
                    video,
                    audio,
                    subtitles,
                })
            })();
            let _ = tx.send(result.map_err(|error| format!("{error:#}")));
        });
        Self {
            request,
            ready,
            streams: None,
            cancel,
            audio: None,
            audio_end: false,
            video_end: false,
            next: None,
            texture: None,
            frame: None,
            started: None,
            error: None,
            completed: false,
            seconds: 0.,
            skip: skip_seconds.map(super::movie_skip::Hold::new),
            skip_clock: Instant::now(),
            skipped: false,
            loop_frames: None,
            native_skip_prompt: false,
            show_subtitles: true,
        }
        }
    }

    pub(super) fn set_subtitles(&mut self, enabled: bool) {
        self.show_subtitles = enabled;
    }
    fn update(&mut self, ctx: &egui::Context) -> Result<()> {
        #[cfg(target_os = "emscripten")]
        {
            if self.completed {
                return Ok(());
            }
            if !self.web_video_started {
                self.web_video_started = true;
                let fname = if !self.request.filename.trim().is_empty() {
                    self.request.filename.clone()
                } else if let Some(first) = self.request.ending.first() {
                    first.clone()
                } else {
                    self.completed = true;
                    return Ok(());
                };
                let game = if self.web_video_root.to_string_lossy().to_ascii_lowercase().contains("em2") {
                    "em2"
                } else {
                    "em1"
                };
                let encoded: String = fname
                    .bytes()
                    .map(|b| {
                        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/') {
                            (b as char).to_string()
                        } else {
                            format!("%{b:02X}")
                        }
                    })
                    .collect();
                let url = format!("/api/bik?game={game}&file={encoded}");
                let muted = self.web_video_looping || self.loop_frames.is_some();
                self.web_video_id = crate::web_app::video_open(&url, self.web_video_looping, muted);
                if self.web_video_id <= 0 {
                    self.completed = true;
                    return Ok(());
                }
            }
            let poll = crate::web_app::video_poll(self.web_video_id);
            if poll.error {
                crate::web_app::video_close(self.web_video_id);
                self.web_video_id = 0;
                self.completed = true;
                return Ok(());
            }
            self.seconds = poll.time;
            if poll.has_frame && poll.width > 0 && poll.height > 0 {
                let need = (poll.width as usize) * (poll.height as usize) * 4;
                if self.web_video_buf.len() < need {
                    self.web_video_buf.resize(need, 0);
                }
                let copied = crate::web_app::video_copy_rgba(self.web_video_id, &mut self.web_video_buf[..need]);
                if copied == need {
                    let image = egui::ColorImage::from_rgba_unmultiplied(
                        [poll.width as usize, poll.height as usize],
                        &self.web_video_buf[..need],
                    );
                    if let Some(texture) = &mut self.texture {
                        texture.set(image, egui::TextureOptions::LINEAR);
                    } else {
                        self.texture = Some(ctx.load_texture("Bink cinematic", image, egui::TextureOptions::LINEAR));
                    }
                    self.frame = Some(self.frame.map_or(0, |f| f.saturating_add(1)));
                }
            }
            if poll.ended && !self.web_video_looping {
                crate::web_app::video_close(self.web_video_id);
                self.web_video_id = 0;
                self.video_end = true;
                self.completed = true;
            }
            return Ok(());
        }
        #[cfg(not(target_os = "emscripten"))]
        {
        if self.streams.is_none() {
            match self.ready.try_recv() {
                Ok(Ok(ready)) => {
                    ensure!(self.loop_frames.is_none() || ready.audio.is_none(), "UI movie loops must be silent");
                    let external = ready.reel_audio.as_ref().or_else(|| ready.ending.as_ref().map(|ending| &ending.soundtrack));
                    let format = external.map(|info| (info.rate, info.channels))
                        .or_else(|| ready.audio_plan.as_ref().map(|plan| (plan.rate, plan.channels)));
                    self.audio = format.map(|(rate, channels)| super::movie_audio::Stream::open(rate, channels)).transpose()?;
                    self.audio_end = ready.audio.is_none();
                    self.streams = Some(ready);
                }
                Ok(Err(error)) => anyhow::bail!(error),
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) => anyhow::bail!("Movie setup worker disconnected"),
            }
        }
        let ready = self.streams.as_ref().unwrap();
        if let Some(audio) = &mut self.audio {
            audio.poll()?;
            while !self.audio_end && audio.queued_frames()? < u64::from(audio.rate) / 4 {
                match ready.audio.as_ref().unwrap().try_recv() {
                    Ok(Audio::Samples(samples)) => audio.queue(samples)?,
                    Ok(Audio::End) => self.audio_end = true,
                    Ok(Audio::Error(error)) => anyhow::bail!(error),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        anyhow::bail!("Movie audio worker disconnected before completion")
                    }
                }
            }
        }
        if self.next.is_none() && !self.video_end {
            match ready.video.try_recv() {
                Ok(Video::Frame(index, bytes)) => self.next = Some((index, bytes)),
                Ok(Video::End) => self.video_end = true,
                Ok(Video::Error(error)) => anyhow::bail!(error),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    anyhow::bail!("Movie video worker disconnected before completion")
                }
            }
        }
        if self.started.is_none()
            && self.next.is_some()
            && self
                .audio
                .as_ref()
                .is_none_or(|audio| audio.submitted >= u64::from(audio.rate) / 8 || self.audio_end)
        {
            if let Some(audio) = &mut self.audio {
                audio.play()?;
            }
            self.started = Some(Instant::now());
        }
        if let Some(started) = self.started {
            self.seconds = if let Some(audio) = &self.audio {
                let time = audio.position()? as f64 / f64::from(audio.rate);
                // Some Bink tracks end before the last video frame. Continue from
                // the last sample using wall time only after the device drains.
                if self.audio_end && audio.empty() {
                    let anchor = self.started.get_or_insert(started);
                    let elapsed = anchor.elapsed().as_secs_f64();
                    time.max(elapsed)
                } else {
                    time
                }
            } else {
                started.elapsed().as_secs_f64()
            };
            loop {
                if self.next.as_ref().is_none_or(|(index, _)| ready.frame_time(*index) > self.seconds) {
                    break;
                }
                let (index, bytes) = self.next.take().unwrap();
                let image = egui::ColorImage::from_rgba_unmultiplied(
                    [ready.header.width as usize, ready.header.height as usize],
                    &bytes,
                );
                if let Some(frames) = &mut self.loop_frames {
                    frames.push(image.clone());
                }
                if let Some(texture) = &mut self.texture {
                    texture.set(image, egui::TextureOptions::LINEAR);
                } else {
                    self.texture = Some(ctx.load_texture(
                        "Bink cinematic",
                        image,
                        egui::TextureOptions::LINEAR,
                    ));
                }
                self.frame = Some(index);
                match ready.video.try_recv() {
                    Ok(Video::Frame(index, bytes)) => self.next = Some((index, bytes)),
                    Ok(Video::End) => self.video_end = true,
                    Ok(Video::Error(error)) => anyhow::bail!(error),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        anyhow::bail!("Movie video worker disconnected before completion")
                    }
                }
            }
            self.completed = self.video_end
                && self.seconds >= ready.duration()
                && self
                    .audio
                    .as_ref()
                    .is_none_or(|audio| self.audio_end && audio.empty());
        }
        Ok(())
        }
    }
    #[cfg(feature = "blotworx-ui-render")]
    pub(super) fn extras_credits(root: PathBuf) -> Self {
        let reel = SoundtrackReel::Credits;
        Self::new(root, Request {
            serial: 0,
            filename: reel.filename().into(),
            flags: [true, true],
            frontend_skip: None,
            soundtrack_reel: Some(reel),
            ending: Vec::new(),
        }, None)
    }

    #[cfg(feature = "blotworx-ui-render")]
    pub(super) fn quick_exit(&mut self) {
        if !self.completed && self.error.is_none() {
            self.skipped = true;
            self.completed = true;
            self.cancel.cancel();
            self.audio = None;
            #[cfg(target_os = "emscripten")]
            if self.web_video_id > 0 {
                crate::web_app::video_close(self.web_video_id);
                self.web_video_id = 0;
            }
        }
    }

    pub(super) fn title_background(root: PathBuf, filename: String, looping: bool) -> Self {
        let request = Request { serial: 0, filename, flags: [true, true], frontend_skip: None, soundtrack_reel: None, ending: Vec::new() };
        let mut player = Self::new(root, request, None);
        player.loop_frames = looping.then(Vec::new);
        #[cfg(target_os = "emscripten")]
        {
            player.web_video_looping = looping;
        }
        player
    }

    pub(super) fn last_texture(&self) -> Option<egui::TextureHandle> {
        self.texture.clone()
    }

    pub(super) fn show_title_background(&mut self, ui: &mut egui::Ui) {
        if let (Some(frames), true, Some(ready), Some(started)) =
            (&self.loop_frames, self.completed, &self.streams, self.started)
        {
            if let Some(texture) = &mut self.texture {
                let elapsed = started.elapsed().as_secs_f64();
                let index = (elapsed * f64::from(ready.header.fps[0]) / f64::from(ready.header.fps[1])) as usize
                    % frames.len();
                if self.frame != Some(index as u32) {
                    texture.set(frames[index].clone(), egui::TextureOptions::LINEAR);
                    self.frame = Some(index as u32);
                }
            }
        }
        self.show_frame(ui, false, true, false);
    }

    pub fn show(&mut self, ui: &mut egui::Ui, skip_held: bool) {self.show_frame(ui,skip_held,true,false);}

    #[cfg(target_os = "android")]
    pub(super) fn continue_after_error(&mut self) {
        self.skipped = true;
        self.completed = true;
    }

    /// Startup logos accept one press, including while the video is opening.
    pub(super) fn show_frontend(&mut self, ui: &mut egui::Ui, accept: bool) {
        if accept && !self.completed && self.request.frontend_skip.is_some() {
            self.skipped = true;
            self.completed = true;
            self.cancel.cancel();
            self.audio = None;
            #[cfg(target_os = "emscripten")]
            if self.web_video_id > 0 {
                crate::web_app::video_close(self.web_video_id);
                self.web_video_id = 0;
            }
        }
        self.show_frame(ui, false, true, false);
    }
    #[cfg(feature="blotworx-ui-render")]
    pub(super) fn set_native_skip_prompt(&mut self, enabled:bool) { self.native_skip_prompt=enabled; }
    #[cfg(feature="blotworx-ui-render")]
    pub(super) fn skip_hud(&self, held:bool) -> super::ui_movie::MovieHud {
        super::ui_movie::MovieHud {
            seconds:self.skip_clock.elapsed().as_secs_f64(),
            skip_duration:self.skip.as_ref()
                .filter(|_|held && !self.completed && self.frame.is_some())
                .map(|skip|skip.seconds),
        }
    }
    #[cfg(feature = "blotworx-ui-render")]
    pub(super) fn draw_skip_progress(&self, ui: &egui::Ui, rect: egui::Rect) {
        let Some(hold) = self.skip.as_ref().filter(|hold| {
            self.frame.is_some() && !self.completed && hold.elapsed > 0. && hold.seconds > 0.
        }) else {
            return;
        };
        let progress = (hold.elapsed / hold.seconds).clamp(0., 1.);
        // The Flash button uses the 640x480 safe area within the movie HUD.
        // Match the original ring measured against that button's center.
        let scale = (rect.height() / 480.).min(rect.width() / 640.);
        let safe_left = rect.center().x - 320. * scale;
        let center = egui::pos2(safe_left + 32.5 * scale, rect.top() + 62.5 * scale);
        let radius = 17.5 * scale;
        let point_count = ((64. * progress).ceil() as u32).max(1);
        let arc = (0..=point_count).map(|point| {
            let turns = progress * point as f32 / point_count as f32;
            let angle = -std::f32::consts::FRAC_PI_2 - turns * std::f32::consts::TAU;
            center + egui::Vec2::angled(angle) * radius
        }).collect();
        ui.painter().with_clip_rect(rect).add(egui::Shape::line(
            arc, egui::Stroke::new(4.6 * scale, egui::Color32::from_rgb(157, 9, 5)),
        ));
    }

    pub(super) fn show_pc(&mut self, ui: &mut egui::Ui, held: bool, button: Option<&egui::TextureHandle>) {
        self.show_frame(ui, held, true, true);
        if self.completed { return; }
        let Some(hold) = &self.skip else { return; };
        let rect = ui.max_rect();
        let size = (rect.height() * 0.045).clamp(23., 42.);
        let center = rect.left_top() + egui::vec2(size * 1.15, size * 1.15);
        let painter = ui.painter().with_clip_rect(rect);
        if let Some(button) = button {
            let dimension = button.size_vec2();
            painter.image(button.id(), egui::Rect::from_center_size(center, dimension * (size / dimension.y)),
                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)), egui::Color32::WHITE);
        } else {
            painter.text(center, egui::Align2::CENTER_CENTER, "Space",
                egui::FontId::proportional(size * 0.37), egui::Color32::WHITE);
        }
        let font = egui::FontId::proportional(size * 0.48);
        let label_at = center + egui::vec2(size * 0.8, 0.);
        for (offset, color) in [(egui::vec2(1., 1.), egui::Color32::BLACK), (egui::Vec2::ZERO, egui::Color32::WHITE)] {
            painter.text(label_at + offset, egui::Align2::LEFT_CENTER, "Hold to skip", font.clone(), color);
        }
        if hold.elapsed > 0. && hold.seconds > 0. {
            let portion = (hold.elapsed / hold.seconds).clamp(0., 1.);
            let radius = size * 0.63;
            let points = (0..=48).map(|index| {
                let angle = std::f32::consts::TAU * portion * index as f32 / 48. - std::f32::consts::FRAC_PI_2;
                center + egui::Vec2::angled(angle) * radius
            }).collect();
            painter.add(egui::Shape::line(points, egui::Stroke::new(3., egui::Color32::from_rgb(205, 40, 34))));
        }
    }

    pub fn show_frozen(&mut self,ui:&mut egui::Ui) {self.show_frame(ui,false,false,false);}
    fn show_frame(&mut self, ui: &mut egui::Ui, skip_held: bool, advance: bool, allow_early_skip: bool) {
        if advance && !self.completed && (allow_early_skip || (self.error.is_none() && self.frame.is_some())) {
            if self.skip.as_mut().is_some_and(|skip|skip.update(skip_held,self.skip_clock.elapsed().as_secs_f64())) {
                self.skipped=true;self.completed=true;
                self.cancel.cancel();self.audio=None;
                #[cfg(target_os = "emscripten")]
                if self.web_video_id > 0 {
                    crate::web_app::video_close(self.web_video_id);
                    self.web_video_id = 0;
                }
            }
        }
        if advance && self.error.is_none() && !self.completed {
            if let Err(error) = self.update(ui.ctx()) {
                self.error = Some(format!("{error:#}"));
                self.cancel.cancel();
                self.audio = None;
            }
        }
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 0., egui::Color32::BLACK);
        if let Some(texture) = &self.texture {
            // Retail Wii Epic Mickey 1 Bink videos are anamorphic widescreen (16:9).
            let target_aspect = 16.0_f32 / 9.0;
            let (w, h) = if rect.width() / rect.height().max(1.0) > target_aspect {
                (rect.height() * target_aspect, rect.height())
            } else {
                (rect.width(), rect.width() / target_aspect)
            };
            let target = egui::Rect::from_center_size(rect.center(), egui::vec2(w, h));
            ui.painter().image(
                texture.id(),
                target,
                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
                egui::Color32::WHITE,
            );
            // Render active retail movie subtitle cue in the lower 16:9 safe area.
            if let (true, Some(frame), Some(ready)) = (self.show_subtitles, self.frame, self.streams.as_ref()) {
                if let Some(cue) = ready
                    .subtitles
                    .iter()
                    .find(|c| c.start_frame <= frame && frame <= c.end_frame)
                {
                    let font_size = (target.height() * 0.036).clamp(15.0, 34.0);
                    let font = egui::FontId::proportional(font_size);
                    let wrap_w = target.width() * 0.80;
                    let galley = ui.painter().layout(
                        cue.text.clone(),
                        font.clone(),
                        egui::Color32::WHITE,
                        wrap_w,
                    );
                    let text_size = galley.size();
                    let pad = egui::vec2(font_size * 0.65, font_size * 0.35);
                    let box_center = egui::pos2(
                        target.center().x,
                        target.bottom() - target.height() * 0.085 - text_size.y * 0.5,
                    );
                    let bg_rect = egui::Rect::from_center_size(box_center, text_size + pad * 2.0);
                    ui.painter().rect_filled(
                        bg_rect,
                        6.0,
                        egui::Color32::from_black_alpha(185),
                    );
                    let text_pos = bg_rect.min + pad;
                    let shadow = ui.painter().layout(
                        cue.text.clone(),
                        font,
                        egui::Color32::BLACK,
                        wrap_w,
                    );
                    ui.painter().galley(text_pos + egui::vec2(1.5, 1.5), shadow, egui::Color32::BLACK);
                    ui.painter().galley(text_pos, galley, egui::Color32::WHITE);
                }
            }
        }
        ui.ctx().request_repaint();
    }
    pub fn summary(&self) -> serde_json::Value {
        let ending = self.streams.as_ref().and_then(|ready| ready.ending.as_ref());
        let ending_position = ending.zip(self.frame).map(|(ending, frame)| {
            let clip = ending.clip(frame);
            serde_json::json!({"clip": clip.name, "frame": frame - clip.first_frame,
                "clip_start_seconds": clip.start, "frame_seconds": ending.frame_time(frame)})
        });
        let reel_audio = self.streams.as_ref().and_then(|ready| ready.reel_audio.as_ref());
        serde_json::json!({"request":self.request,"header":self.streams.as_ref().map(|ready|&ready.header),"ending_soundtrack":ending.map(|ending| &ending.soundtrack),"ending_position":ending_position,"audio_plan":self.streams.as_ref().and_then(|ready|ready.audio_plan.as_ref()),"credits_audio":reel_audio.filter(|_| self.request.soundtrack_reel == Some(SoundtrackReel::Credits)),"teaser_audio":reel_audio.filter(|_| self.request.soundtrack_reel == Some(SoundtrackReel::Teaser)),"frame":self.frame,"seconds":self.seconds,"completed":self.completed,"skipped":self.skipped,"skip_hold_seconds":self.skip.as_ref().map(|skip|skip.seconds),"skip_prompt_native_presentation":self.native_skip_prompt,"error":self.error,"clock":if self.audio.is_some(){"audio device samples"}else{"monotonic"},"reference_parity_verified":false})
    }
}
impl Drop for Player {
    fn drop(&mut self) {
        self.cancel.cancel();
        #[cfg(target_os = "emscripten")]
        if self.web_video_id > 0 {
            crate::web_app::video_close(self.web_video_id);
            self.web_video_id = 0;
        }
    }
}

#[cfg(debug_assertions)]
pub fn validate_original_headers() -> Result<()> {
    let root = PathBuf::from(
        std::env::var("BLOTWORX_TEST_DATA").context("BLOTWORX_TEST_DATA is required")?,
    );
    let mut rows = Vec::new();
    for entry in std::fs::read_dir(root.join("Movies"))? {
        let path = entry?.path();
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("bik"))
        {
            let header = Header::read(&path).with_context(|| path.display().to_string())?;
            rows.push(serde_json::json!({"file":path.file_name().unwrap().to_string_lossy(),"header":header}));
        }
    }
    rows.sort_by_key(|row| row["file"].as_str().unwrap().to_owned());
    ensure!(!rows.is_empty(), "No original movies found");
    let lua = mlua::Lua::new();
    let mut requests = Requests::default();
    requests.lua(
        &lua,
        vec![
            mlua::Value::Nil,
            mlua::Value::String(lua.create_string("first.bik")?),
        ]
        .into(),
    )?;
    ensure!(
        requests.pending.as_ref().unwrap().flags == [true, true],
        "Movie defaults differ"
    );
    requests.lua(
        &lua,
        vec![
            mlua::Value::Integer(123),
            mlua::Value::Nil,
            mlua::Value::String(lua.create_string("last.bik")?),
            mlua::Value::Boolean(false),
            mlua::Value::Boolean(true),
        ]
        .into(),
    )?;
    ensure!(requests.pending.as_ref().is_some_and(|request|request.filename=="last.bik"&&request.flags==[false,true]),"Movie final-four/last-request semantics differ");
    ensure!(
        resolve(&root, "../main.dol").is_err(),
        "Movie traversal accepted"
    );
    std::fs::write(
        "target/movie-header-validation.json",
        serde_json::to_vec_pretty(
            &serde_json::json!({"original_movies":rows,"wrapper_source":"REL1f8c44/1f878c","functional_playback_verified":false}),
        )?,
    )?;
    eprintln!(
        "Movie original headers: {} parsed; request ordering/defaults/path checks PASS",
        rows.len()
    );
    Ok(())
}
