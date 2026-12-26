#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod capture;
mod download;
mod engine;
mod firered;
mod hw;
mod lifecycle;
use lifecycle::{Lifecycle, Maintenance, Phase, Ticket};
mod preflight;
mod profile;
mod recording;
mod settings_commit;
#[cfg(windows)]
mod single_instance;
mod speech_asr;
mod review_audio;
mod update;
mod visibility;
use visibility::{Intent, Visibility};

use capture::Source;
use openlysub_core::cache::HardwareCache;
use openlysub_core::device::Device;
use openlysub_core::endpoint::{EndpointConfig, Endpointer, Event};
use openlysub_core::browser_source;
use openlysub_core::export::{self, Entry};
use openlysub_core::logfile::{self, LogFile};
use openlysub_core::registry::{Kind, Registry, Selection};
use openlysub_core::review_audio::ReviewRecording;
use openlysub_core::session::{Asr, Caption, Session, SessionConfig, Translator};
use openlysub_core::tier::{self, Hardware, Tier};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tauri::menu::{CheckMenuItem, Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};

/// Whether this build can use a GPU at all: the official builds enable one of these backends.
/// A build without one still launches, and `snapshot` publishes this so the settings UI can hide
/// the GPU choices instead of offering a switch that the build cannot honour.
const GPU_BUILD: bool = cfg!(any(feature = "vulkan", feature = "cuda", feature = "metal"));

const VAD_SILENCE_OPTIONS: &[u16] = &[160, 180, 200, 220, 240, 260, 280, 300, 320, 350, 400, 450, 500, 600];
const VAD_THRESHOLD_OPTIONS: &[u8] = &[75, 70, 65, 60, 55, 50, 45, 40, 35];
const VAD_MIN_SPEECH_OPTIONS: &[u16] = &[0, 64, 96, 120, 150, 175, 200];
const VAD_PAD_OPTIONS: &[Option<u16>] = &[None, Some(0), Some(60), Some(100), Some(120), Some(150), Some(180), Some(200)];
const VAD_MAX_OPTIONS: &[u8] = &[6, 8, 10, 12, 15];
const VAD_BATCH_OPTIONS: &[u8] = &[1, 2, 4];

const ANIME: VadSettings = VadSettings {
    silence_ms: 350, threshold_percent: 50, min_speech_ms: 0,
    pad_ms: None, max_speech_s: 15, batch_frames: 4, preset_id: Some(VadPreset::Anime),
};
const FAST: VadSettings = VadSettings {
    silence_ms: 300, threshold_percent: 55, min_speech_ms: 120,
    pad_ms: Some(150), max_speech_s: 10, batch_frames: 2, preset_id: Some(VadPreset::Fast),
};
const VAD_PRESETS: &[(&str, VadSettings)] = &[
    ("anime", ANIME),
    ("fast", FAST),
    ("action", VadSettings { preset_id: Some(VadPreset::Action), silence_ms: 350, threshold_percent: 70, pad_ms: Some(180), ..FAST }),
];

// FireRed has different speech boundaries. Keep the pause that protects
// short replies; reduce the dispatch interval for fast dialogue instead.
const FIRE_ANIME: VadSettings = VadSettings { min_speech_ms: 96, ..ANIME };
const FIRE_PRESETS: &[(&str, VadSettings)] = &[
    ("anime", FIRE_ANIME),
    ("fast", VadSettings { preset_id: Some(VadPreset::Fast), batch_frames: 1, ..FIRE_ANIME }),
    ("action", VadSettings { preset_id: Some(VadPreset::Action), silence_ms: 350, threshold_percent: 65,
        min_speech_ms: 150, pad_ms: Some(180), ..FAST }),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum VadPreset {
    Anime,
    Fast,
    Action,
    // Older settings can still contain this ID. Normalization clears it and keeps the values.
    Quiet,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct VadSettings {
    silence_ms: u16,
    threshold_percent: u8,
    min_speech_ms: u16,
    /// None preserves the original asymmetric padding (200 ms before, zero after).
    pad_ms: Option<u16>,
    max_speech_s: u8,
    batch_frames: u8,
    /// Distinguishes named presets that happen to use exactly the same parameters.
    preset_id: Option<VadPreset>,
}

impl Default for VadSettings {
    fn default() -> Self {
        let endpoint = EndpointConfig::default();
        Self {
            silence_ms: endpoint.silence_ms as u16,
            threshold_percent: (endpoint.threshold * 100.0).round() as u8,
            min_speech_ms: endpoint.min_speech_ms as u16,
            pad_ms: None,
            max_speech_s: (endpoint.max_ms / 1000) as u8,
            batch_frames: endpoint.batch_frames as u8,
            preset_id: None,
        }
    }
}

impl VadSettings {
    fn migrate_preset(&mut self, recover_short_turns: bool) {
        let default = Self::default();
        let previous = [
            (Self { silence_ms: 600, ..default }, !recover_short_turns, default),
            (Self { silence_ms: 220, ..ANIME }, recover_short_turns, ANIME),
            (Self { silence_ms: 220, ..FAST }, true, FAST),
        ];
        for (old, matches_recovery, current) in previous {
            if matches_recovery && *self == old {
                *self = current;
                return;
            }
        }

        // The older named presets only migrate when their full parameters match.
        for (_, preset) in VAD_PRESETS.iter().filter(|(id, _)| *id != "anime") {
            let previous = VadSettings { silence_ms: 350, min_speech_ms: 150, ..*preset };
            if *self == previous {
                *self = *preset;
                break;
            }
        }
    }

    fn normalize(&mut self) {
        let defaults = Self::default();
        fn allowed<T: Copy + PartialEq>(value: T, options: &[T], default: T) -> T {
            if options.contains(&value) { value } else { default }
        }
        self.silence_ms = allowed(self.silence_ms, VAD_SILENCE_OPTIONS, defaults.silence_ms);
        self.threshold_percent = allowed(self.threshold_percent, VAD_THRESHOLD_OPTIONS, defaults.threshold_percent);
        if self.min_speech_ms == 160 {
            self.min_speech_ms = 150;
        }
        self.min_speech_ms = allowed(self.min_speech_ms, VAD_MIN_SPEECH_OPTIONS, defaults.min_speech_ms);
        self.pad_ms = allowed(self.pad_ms, VAD_PAD_OPTIONS, defaults.pad_ms);
        self.max_speech_s = allowed(self.max_speech_s, VAD_MAX_OPTIONS, defaults.max_speech_s);
        self.batch_frames = allowed(self.batch_frames, VAD_BATCH_OPTIONS, defaults.batch_frames);
        if self.preset_id.is_some() && !VAD_PRESETS.iter().chain(FIRE_PRESETS).any(|(_, preset)| *preset == *self) {
            self.preset_id = None;
        }
    }

    fn endpoint(self) -> EndpointConfig {
        let mut endpoint = EndpointConfig {
            silence_ms: usize::from(self.silence_ms),
            threshold: f32::from(self.threshold_percent) / 100.0,
            min_speech_ms: usize::from(self.min_speech_ms),
            max_ms: usize::from(self.max_speech_s) * 1000,
            batch_frames: usize::from(self.batch_frames),
            ..EndpointConfig::default()
        };
        if let Some(pad_ms) = self.pad_ms.map(usize::from) {
            endpoint.pre_roll_ms = pad_ms;
            endpoint.post_roll_ms = pad_ms;
            endpoint.max_overlap_ms = pad_ms;
        }
        endpoint
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    models_dir: Option<PathBuf>,
    tier: Option<Tier>,
    selection: Option<Selection>,
    source: Source,
    session: SessionConfig,
    vad: VadSettings,
    /// Where each model runs. Auto uses the GPU when this build has the backend and the hardware
    /// probe found one. VAD has no setting: whisper.cpp forces the GPU VAD off upstream.
    asr_device: Device,
    translator_device: Device,
    /// Written by builds before the per-model choice, parsed only so `migrate` can carry a CPU
    /// choice over; never serialized, so the keys disappear from settings.json on the next save.
    #[serde(default, skip_serializing)]
    whisper_gpu: Option<bool>,
    #[serde(default, skip_serializing)]
    gpu_layers: Option<u32>,
    hotkey: String,
    /// Empty until the UI picks one from the OS languages on first launch.
    ui_lang: String,
    /// Opaque to Rust: owned by the overlay/settings UI.
    overlay: serde_json::Value,
    /// Serve the overlay to a streaming app's browser source at http://127.0.0.1:<browser_source_port>/.
    browser_source: bool,
    browser_source_port: u16,
    /// Download the installer of a newer release in the background. It is only run when the user asks.
    auto_update: bool,
    /// Tell speakers apart and color their captions (builds with the `diarize` feature, speaker model in the
    /// models folder). Read when translation starts.
    diarize: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            models_dir: None,
            tier: None,
            selection: None,
            source: Source::System { device: None },
            session: SessionConfig::default(),
            vad: VadSettings::default(),
            asr_device: Device::Auto,
            translator_device: Device::Auto,
            whisper_gpu: None,
            gpu_layers: None,
            hotkey: "Ctrl+Shift+T".into(),
            ui_lang: String::new(),
            overlay: serde_json::json!({}),
            browser_source: false,
            browser_source_port: 17777,
            auto_update: true,
            diarize: false,
        }
    }
}

impl Settings {
    /// Folds the removed `whisper_gpu` / `gpu_layers` settings into the per-model choice and drops
    /// them, so users upgrading from an older file keep the CPU choice they made. Idempotent: the
    /// new fields are left alone when the old ones are absent, and this runs again on every launch
    /// until the next settings save rewrites the file without them (a write here could fail or
    /// race the UI rewriting settings.json, so it is not done at startup).
    fn migrate(&mut self) {
        self.vad.migrate_preset(self.session.recover_short_turns);
        if self.selection.as_ref().is_some_and(|s| s.vad == firered::ID) {
            if let Some((id, _)) = VAD_PRESETS.iter().find(|(_, preset)| *preset == self.vad) {
                if let Some((_, updated)) = FIRE_PRESETS.iter().find(|(name, _)| name == id) {
                    self.vad = *updated;
                }
            }
        }
        let (whisper_gpu, gpu_layers) = (self.whisper_gpu, self.gpu_layers);
        openlysub_core::device::apply_legacy(&mut self.asr_device, &mut self.translator_device, whisper_gpu, gpu_layers);
        self.whisper_gpu = None;
        self.gpu_layers = None;
    }
}

/// The model files and device settings the loaded engines were requested with. Kept next to them
/// so a settings change reloads the models, and stored as *requested* even when a GPU load fell
/// back to the CPU: recomputing it from what actually loaded would retry a broken or missing GPU
/// on every launch.
#[derive(PartialEq, Eq)]
struct EngineConfig {
    files: Vec<(String, String, u64, std::time::SystemTime)>,
    ids: Selection,
    models_dir: PathBuf,
    asr_gpu: bool,
    gpu_layers: u32,
}

impl EngineConfig {
    fn translation_key(&self) -> impl serde::Serialize + '_ {
        // ensure_engines records ASR, translator and VAD in that order.
        (&self.ids.translator, &self.files[1])
    }
}

struct Engines {
    effective: (bool, u32),
    cfg: EngineConfig,
    asr: Recognition,
    vad_path: PathBuf,
    mt: engine::Plamo,
}

enum Recognition {
    Whisper(engine::Whisper),
    Speech(speech_asr::Speech),
}

impl Recognition {
    fn load(id: &str, model: &std::path::Path, vad: &std::path::Path, gpu: bool, threads: usize) -> Result<Self, String> {
        match id {
            speech_asr::HAAS | speech_asr::HAAS_F16 => Ok(Self::Speech(speech_asr::Speech::load(model, gpu, threads)?)),
            _ => Ok(Self::Whisper(engine::Whisper::load(model, vad, gpu, threads)?)),
        }
    }
}

impl Asr for Recognition {
    fn transcribe(&mut self, pcm: &[f32], lang: Option<&str>, prompt: &str) -> Result<openlysub_core::session::Transcript, String> {
        match self {
            Self::Whisper(model) => model.transcribe(pcm, lang, prompt),
            Self::Speech(model) => model.transcribe(pcm, lang, prompt),
        }
    }
}

#[derive(Default)]
struct App {
    /// Shared with the session thread, which copies `session` from it before every utterance so
    /// that edits made on the Translate page apply without stopping and starting again.
    settings: Arc<Mutex<Settings>>,
    settings_write: Mutex<()>,
    settings_read_error: Mutex<Option<String>>,
    settings_revision: AtomicU64,
    engines: Arc<Mutex<Option<Engines>>>,
    running: Mutex<Lifecycle>,
    model_files: Mutex<()>,
    history: Arc<Mutex<Archive>>,
    review_audio_next: AtomicBool,
    overlay: Mutex<Visibility>,
    /// Tray item whose check state mirrors `overlay_visible`.
    overlay_item: Mutex<Option<CheckMenuItem<tauri::Wry>>>,
    tray_labels: Mutex<Option<[MenuItem<tauri::Wry>; 3]>>,
    /// Bumped on every start; lets a stale session skip hiding a newer one.
    session_seq: Arc<AtomicU64>,
    /// Where tauri.conf.json put the overlay at launch (desktop units), before a saved position was applied.
    overlay_default_position: Mutex<Option<(f64, f64)>>,
    /// Set once the saved position and size were applied at launch. The window reports moves and resizes while it
    /// is being created, and saving those would replace the saved spot before it is read.
    overlay_geometry_restored: AtomicBool,
    source_hub: Arc<browser_source::Hub>,
    source_server: Mutex<Option<browser_source::Server>>,
    /// Why the browser source server did not start at launch, until the settings window has shown it.
    startup_error: Mutex<Option<String>>,
    /// The newer release the last check found, for `download_update` and `install_update`.
    update: Mutex<Option<update::UpdateInfo>>,
}

/// What the browser source loads: the overlay page itself, which works outside Tauri too.
const SOURCE_FILES: &[browser_source::File] = &[
    ("/", "text/html; charset=utf-8", include_str!("../../ui/overlay.html")),
    ("/i18n.js", "text/javascript; charset=utf-8", include_str!("../../ui/i18n.js")),
    ("/overlay-config.js", "text/javascript; charset=utf-8", include_str!("../../ui/overlay-config.js")),
    ("/overlay.js", "text/javascript; charset=utf-8", include_str!("../../ui/overlay.js")),
];

fn config_dir(app: &AppHandle) -> PathBuf {
    app.path().app_config_dir().expect("config dir")
}

fn models_dir(app: &AppHandle, s: &Settings) -> PathBuf {
    s.models_dir.clone().unwrap_or_else(|| {
        let data = app.path().app_data_dir().expect("data dir");
        let local = app.path().local_data_dir().unwrap_or_else(|_| {
            data.parent().unwrap_or(&data).to_path_buf()
        });
        profile::default_models_dir(&data, &local)
    })
}

/// Keep custom translation and VAD definitions while exposing the ASR models of this build.
fn registry(app: &AppHandle) -> Result<Registry, String> {
    let mut bundled = Registry::parse(include_str!("../../models.json"))?;
    if let Ok(custom) = std::fs::read_to_string(config_dir(app).join("models.json")) {
        let custom = Registry::parse(&custom)?;
        let fire = bundled.get(firered::ID).unwrap().clone();
        bundled.models.retain(|model| matches!(model.kind,Kind::Asr|Kind::Sound));
        bundled.models.extend(custom.models.into_iter().filter(|model| !matches!(model.kind,Kind::Asr|Kind::Sound) && model.id != firered::ID && model.id != review_audio::ID && !model.file.eq_ignore_ascii_case("yamnet.tflite")));
        if bundled.get(firered::SILERO).is_some_and(|m| m.kind == Kind::Vad) { bundled.models.push(fire); }
    }
    Ok(bundled)
}

/// Bump when the terms text changes; users are asked to accept again.
const TERMS_VERSION: &str = "4";

/// Kept outside settings.json so a settings reset or schema change never re-asks for consent.
fn terms_accepted(app: &AppHandle) -> bool {
    std::fs::read_to_string(config_dir(app).join("terms-accepted")).is_ok_and(|v| v.trim() == TERMS_VERSION)
}

#[tauri::command]
fn accept_terms(app: AppHandle) -> Result<(), String> {
    let dir = config_dir(&app);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("terms-accepted"), TERMS_VERSION).map_err(|e| e.to_string())
}

#[derive(Serialize)]
struct Snapshot {
    armed_id: Option<u64>,
    recording: bool,
    deferred: bool,
    settings_revision: u64,
    settings: Settings,
    vad_defaults: VadSettings,
    vad_silence_options: &'static [u16],
    vad_threshold_options: &'static [u8],
    vad_min_speech_options: &'static [u16],
    vad_pad_options: &'static [Option<u16>],
    vad_max_options: &'static [u8],
    vad_batch_options: &'static [u8],
    vad_presets: &'static [(&'static str, VadSettings)],
    fire_presets: &'static [(&'static str, VadSettings)],
    terms_accepted: bool,
    updates_enabled: bool,
    registry: Registry,
    downloaded: Vec<String>,
    running: bool,
    phase: Phase,
    session_id: u64,
    review_audio_next: bool,
    overlay_visible: bool,
    models_dir: PathBuf,
    /// `std::env::consts::OS`; the UI needs it because macOS system audio is captured as a
    /// whole and has no device to choose.
    platform: &'static str,
    devices: capture::Devices,
    /// Last "Check this PC" result from disk, so the model setup screen can show it again after a restart.
    hardware: Option<HardwareCache>,
    /// False in a build without a GPU backend; the settings UI then offers Auto / CPU only.
    gpu_build: bool,
    /// Whether this build can tell speakers apart (its models are in `registry`, kinds speaker and segmentation).
    diarize_build: bool,
}

#[tauri::command]
fn snapshot(app: AppHandle, st: State<App>) -> Result<Snapshot, String> {
    let (settings, settings_revision) = {
        let current = st.settings.lock().unwrap();
        (current.clone(), st.settings_revision.load(Ordering::Relaxed))
    };
    let registry = registry(&app)?;
    let dir = models_dir(&app, &settings);
    let downloaded = registry.models.iter().filter(|m| download::present(&dir.join(&m.file), m.size) && (m.kind != Kind::Sound || download::verified(&dir.join(&m.file),m.size,&m.sha256).unwrap_or(false))).map(|m| m.id.clone()).collect();
    let (phase, recording, deferred, armed_id) = {
        let state = st.running.lock().unwrap();
        (state.phase(), state.recording(), state.deferred(), state.armed_id())
    };
    Ok(Snapshot {
        armed_id,
        recording,
        deferred,
        settings_revision,
        running: matches!(phase, Phase::Starting | Phase::Running | Phase::Stopping),
        phase,
        session_id: st.session_seq.load(Ordering::SeqCst),
        review_audio_next: st.review_audio_next.load(Ordering::Relaxed),
        overlay_visible: st.overlay.lock().unwrap().visible,
        terms_accepted: terms_accepted(&app),
        updates_enabled: update::release_repository().is_some(),
        settings,
        vad_defaults: VadSettings::default(),
        vad_silence_options: VAD_SILENCE_OPTIONS,
        vad_threshold_options: VAD_THRESHOLD_OPTIONS,
        vad_min_speech_options: VAD_MIN_SPEECH_OPTIONS,
        vad_pad_options: VAD_PAD_OPTIONS,
        vad_max_options: VAD_MAX_OPTIONS,
        vad_batch_options: VAD_BATCH_OPTIONS,
        vad_presets: VAD_PRESETS,
        fire_presets: FIRE_PRESETS,
        registry,
        downloaded,
        platform: std::env::consts::OS,
        devices: capture::devices(),
        hardware: hw::cached(&config_dir(&app)),
        gpu_build: GPU_BUILD,
        diarize_build: cfg!(feature = "diarize"),
        models_dir: dir,
    })
}

/// Apps the "app audio" source can capture. Async so the macOS permission prompt it may raise
/// does not block the main thread.
#[tauri::command]
async fn audio_apps() -> Result<Vec<(String, String)>, String> {
    capture::apps()
}

/// Check GitHub for a newer release; `None` when up to date or the release is unusable.
#[tauri::command]
async fn check_update(app: AppHandle) -> Result<Option<update::UpdateInfo>, String> {
    if update::release_repository().is_none() {
        return Ok(None);
    }
    let current = app.package_info().version.to_string();
    let info = tauri::async_runtime::spawn_blocking(move || update::fetch(&current)).await.map_err(|e| e.to_string())??;
    if info.is_none() {
        // Up to date: the installer that got us here is no longer needed.
        let _ = std::fs::remove_dir_all(updates_dir(&app)?);
    }
    *app.state::<App>().update.lock().unwrap() = info.clone();
    Ok(info)
}

/// Where downloaded installers are kept until they are run.
fn updates_dir(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app.path().app_cache_dir().map_err(|e| e.to_string())?.join("updates"))
}

/// Downloads the installer of the release `check_update` found, verified with the SHA-256 GitHub publishes for it.
#[tauri::command]
async fn download_update(app: AppHandle) -> Result<(), String> {
    let info = app.state::<App>().update.lock().unwrap().clone();
    let (Some(a), Some(file)) = (info.as_ref().and_then(|i| i.installer.clone()), info.as_ref().and_then(|i| i.installer_file())) else {
        return Err("no installer for this platform".into());
    };
    let dir = updates_dir(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        // Installers of older releases; this one's `.part` is kept so the download resumes.
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            if !e.file_name().to_string_lossy().starts_with(&file) {
                let _ = std::fs::remove_file(e.path());
            }
        }
        let mut last = 0;
        let path = dir.join(&file);
        if download::present(&path, a.size) && !download::verified(&path, a.size, &a.sha256)? {
            return Err("Cached installer checksum mismatch".to_string());
        }
        download::fetch_file(&a.url, &file, a.size, &a.sha256, &dir, &mut |done, total| {
            if done - last > (1 << 20) || done == total {
                last = done;
                let _ = app.emit("update-download", serde_json::json!({ "done": done, "total": total }));
            }
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Starts the downloaded installer and quits, so the installer can replace the app's files.
#[tauri::command]
fn install_update(app: AppHandle, st: State<App>) -> Result<(), String> {
    let info = st.update.lock().unwrap().clone().ok_or("no update downloaded")?;
    let file = info.installer_file().ok_or("no update downloaded")?;
    let asset = info.installer.ok_or("no update downloaded")?;
    let path = updates_dir(&app)?.join(file);
    if !download::verified(&path, asset.size, &asset.sha256)? {
        return Err("Installer checksum mismatch".into());
    }
    update::launch(&path)?;
    app.exit(0);
    Ok(())
}

fn tray_text(lang: &str) -> [&'static str; 4] {
    match lang {
        "zh-hant" => ["開始或停止翻譯", "疊加字幕", "開啟 OpenlySub", "結束 OpenlySub"],
        "zh-hans" => ["开始或停止翻译", "悬浮字幕", "打开 OpenlySub", "退出 OpenlySub"],
        "ja" => ["翻訳を開始・停止", "オーバーレイ", "OpenlySub を開く", "OpenlySub を終了"],
        _ => ["Start or stop translation", "Overlay", "Open OpenlySub", "Quit OpenlySub"],
    }
}

#[tauri::command]
fn save_settings(app: AppHandle, st: State<App>, settings: Settings, expected_revision: u64) -> Result<u64, String> {
    let gs = app.global_shortcut();
    let lang = settings.ui_lang.clone();
    let language_changed = st.settings.lock().unwrap().ui_lang != lang;
    let rev = settings_commit::commit(&st, settings, expected_revision, &config_dir(&app),
        |key| gs.is_registered(key),
        |key| gs.register(key).map_err(|e| { log::warn!("shortcut registration failed: {e}"); "E_KEY_UNAVAILABLE".to_string() }),
        |key| gs.unregister(key).map_err(|e| e.to_string()),
        |s| app.emit("settings", s).map_err(|e| e.to_string()))?;
    if language_changed {
        let [toggle, overlay, show, quit] = tray_text(&lang);
        let items = st.tray_labels.lock().unwrap().clone();
        let check = st.overlay_item.lock().unwrap().clone();
        if let Some(items) = items {
            for (item, label) in items.iter().zip([toggle, show, quit]) { let _ = item.set_text(label); }
        }
        if let Some(item) = check { let _ = item.set_text(overlay); }
    }
    Ok(rev)
}

#[derive(Serialize)]
struct Detected {
    hardware: Hardware,
    tier: Tier,
    selection: Selection,
}

/// Detects the hardware and caches it, so the setup screen can show the result on later launches.
#[tauri::command]
fn detect(app: AppHandle) -> Result<Detected, String> {
    let hardware = hw::detect(&config_dir(&app));
    let tier = tier::select_tier(&hardware);
    let selection = registry(&app)?.defaults(tier).ok_or("no models for tier")?;
    Ok(Detected { hardware, tier, selection })
}

#[tauri::command]
async fn download(app: AppHandle, ids: Vec<String>, operation: Option<String>, directory: Option<PathBuf>) -> Result<(), String> {
    let s = app.state::<App>().settings.lock().unwrap().clone();
    let reg = registry(&app)?;
    let dir = models_dir(&app, &s);
    tauri::async_runtime::spawn_blocking(move || {
        let st = app.state::<App>();
        let _files = st.model_files.try_lock().map_err(|_| "E_SESSION_BUSY")?;
        if directory.as_ref().is_some_and(|expected| expected != &dir) { return Err("E_SESSION_BUSY".into()); }
        for id in ids {
            let m = reg.get(&id).ok_or(format!("unknown model {id}"))?;
            let mut last = 0;
            download::fetch(m, &dir, &mut |done, total| {
                if done - last > (1 << 22) || done == total {
                    last = done;
                    let _ = app.emit("download", serde_json::json!({ "id": id, "operation": operation, "done": done, "total": total }));
                }
            })?;
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn delete_model(app: AppHandle, st: State<App>, id: String) -> Result<(), String> {
    let s = st.settings.lock().unwrap().clone();
    let _lease = Maintenance::begin(&st.running)?;
    let _files = st.model_files.try_lock().map_err(|_| "E_SESSION_BUSY")?;
    let m = registry(&app)?.get(&id).cloned().ok_or("unknown model")?;
    let mut eng = st.engines.lock().unwrap();
    let dir = models_dir(&app, &s);
    let old = if eng.as_ref().is_some_and(|e| e.cfg.models_dir == dir && e.cfg.files.iter().any(|f| f.0 == m.file)) {
        eng.take()
    } else { None };
    drop(eng);
    drop(old);
    std::fs::remove_file(dir.join(m.file)).map_err(|e| e.to_string())
}

fn ensure_engines(app: &AppHandle, st: &App, s: &Settings) -> Result<(), String> {
    let _files = st.model_files.try_lock().map_err(|_| "E_SESSION_BUSY")?;
    let reg = registry(app)?;
    let sel = preflight::engines(&reg, s.selection.clone().ok_or("no models selected")?)?;
    // Before the first probe, try the GPU as usual and retain CPU retry.
    let cache = hw::cached(&config_dir(app));
    let gpu = GPU_BUILD && cache.as_ref().map_or(true, |c| c.hardware.gpu.is_some());
    let dir = models_dir(app, s);
    let mut files = Vec::new();
    for id in [&sel.asr, &sel.translator, &sel.vad] {
        let m = reg.get(id).ok_or_else(|| format!("unknown model {id}"))?;
        let meta = dir.join(&m.file).metadata().map_err(|_| format!("model {id} not downloaded"))?;
        if !meta.is_file() || meta.len() != m.size { return Err(format!("model {id} not downloaded")); }
        if m.kind == Kind::Vad { preflight::check_vad(&dir.join(&m.file), m)?; }
        files.push((m.file.clone(), m.sha256.clone(), meta.len(), meta.modified().map_err(|e| e.to_string())?));
    }
    let cfg = EngineConfig {
        files,
        ids: sel,
        models_dir: dir,
        asr_gpu: s.asr_device.uses_gpu(gpu),
        // llama.cpp takes a layer count rather than a flag: all layers on the GPU, or none.
        gpu_layers: if s.translator_device.uses_gpu(gpu) { 999 } else { 0 },
    };
    let mut eng = st.engines.lock().unwrap();
    // Compare the requested config: after a CPU fallback the loaded engines are on the CPU but a
    // machine whose GPU driver is broken must not retry the GPU load on every launch.
    if let Some(cached) = eng.as_ref().filter(|e| e.cfg == cfg) {
        log::debug!("cached ASR GPU / translator layers: {:?}", cached.effective);
        return Ok(());
    }
    preflight::advise(&cfg, cache.as_ref());
    let old = eng.take();
    drop(eng);
    drop(old);
    log::info!("loading models {:?}, asr_gpu {}, gpu_layers {}", cfg.ids, cfg.asr_gpu, cfg.gpu_layers);
    let (asr, vad_path, mt, effective) = load_engines(&reg, &cfg)?;
    log::info!("models loaded");
    *st.engines.lock().unwrap() = Some(Engines { cfg, asr, vad_path, mt, effective });
    Ok(())
}

/// Loads both models, retrying everything on the CPU when a GPU load fails: a machine with no
/// usable GPU (no driver, basic display adapter, a VM) must still get subtitles, and a load error
/// would otherwise leave the app unable to start translating at all. Both are retried rather than
/// the one that failed: the first engine may already hold a GPU context on the backend that just
/// failed, and a half-GPU/half-CPU pair is harder to reason about than the documented CPU setup.
fn load_engines(reg: &Registry, cfg: &EngineConfig) -> Result<(Recognition, PathBuf, engine::Plamo, (bool, u32)), String> {
    let path = |id: &str, kind: Kind| reg.get(id).filter(|m| m.kind == kind)
        .filter(|m| download::present(&cfg.models_dir.join(&m.file), m.size)).map(|m| cfg.models_dir.join(&m.file)).ok_or(format!("model {id} not downloaded"));
    let (asr, vad, mt) = (path(&cfg.ids.asr, Kind::Asr)?, path(&cfg.ids.vad, Kind::Vad)?, path(&cfg.ids.translator, Kind::Translator)?);
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let load = |asr_gpu: bool, gpu_layers: u32| {
        let asr = Recognition::load(&cfg.ids.asr, &asr, &vad, asr_gpu, threads)?;
        let mt = engine::Plamo::load(&mt, gpu_layers, threads)?;
        Ok::<_, String>((asr, vad.clone(), mt, (asr_gpu, gpu_layers)))
    };
    with_cpu_retry(cfg.asr_gpu, cfg.gpu_layers, load)
}

fn with_cpu_retry<T>(gpu: bool, layers: u32, load: impl Fn(bool, u32) -> Result<T, String>) -> Result<T, String> {
    match load(gpu, layers) {
        Ok(engines) => Ok(engines),
        Err(gpu_err) if gpu || layers > 0 => {
            log::error!("loading the models with the GPU failed ({gpu_err}); retrying on the CPU");
            load(false, 0).map_err(|cpu_err| format!("GPU load failed ({gpu_err}), and the CPU retry failed too ({cpu_err})"))
        }
        Err(err) => Err(err),
    }
}

#[derive(Serialize)]
struct Bench {
    rtf: f32,
    downgraded_to: Option<Detected>,
}

/// Time ASR + translation on a fixed clip; suggest one tier lower if too slow.
#[tauri::command]
async fn benchmark(app: AppHandle) -> Result<Bench, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let st = app.state::<App>();
        let _lease = Maintenance::begin(&st.running)?;
        let settings = st.settings.lock().unwrap().clone();
        ensure_engines(&app, &st, &settings)?;
        // Read the tier before locking the engines. The session thread takes the settings lock and
        // then the engines lock, so keeping that order here avoids an inversion if a session starts
        // while the benchmark runs.
        let cur = st.settings.lock().unwrap().tier.unwrap_or(Tier::Mid);
        let mut eng = st.engines.lock().unwrap();
        let e = eng.as_mut().ok_or("models not loaded")?;
        let secs = 5.0;
        let clip: Vec<f32> = (0..(16_000.0 * secs) as usize).map(|i| (i as f32 * 0.05).sin() * 0.2).collect();
        let t0 = Instant::now();
        match &mut e.asr {
            Recognition::Whisper(model) => model.bench(&clip)?,
            Recognition::Speech(model) => { model.transcribe(&clip, Some("ja"), "")?; }
        }
        let req = openlysub_core::pfml::TranslateRequest {
            text: "The meeting has been moved to next Monday, so please update your calendar.",
            source_lang: Some("en"),
            target_lang: "ja",
            ..Default::default()
        };
        e.mt.translate(&req, &mut |_| {})?;
        let took = t0.elapsed().as_secs_f32();
        let downgraded_to = match (tier::too_slow(took, secs), cur.lower()) {
            (true, Some(t)) => Some(Detected { hardware: hw::cached_or_detect(&config_dir(&app)), tier: t, selection: registry(&app)?.defaults(t).unwrap() }),
            _ => None,
        };
        Ok(Bench { rtf: took / secs, downgraded_to })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn start(app: AppHandle, st: State<App>) -> Result<(), String> {
    begin_session(app, st, None)
}

#[tauri::command]
fn start_srt(app: AppHandle, st: State<App>, options: recording::Options) -> Result<(), String> {
    begin_session(app, st, Some(options))
}

#[tauri::command]
fn cue_srt(st: State<App>, id: u64) -> Result<(), String> {
    st.running.lock().unwrap().cue(id)
}

#[tauri::command]
fn cancel_arm(app: AppHandle, st: State<App>, id: u64) -> Result<(), String> {
    let mut control = st.running.lock().unwrap();
    if control.armed_id() != Some(id) || !control.stop() { return Err("E_SESSION_BUSY".into()); }
    drop(control);
    let _ = app.emit("session-phase", Phase::Stopping);
    Ok(())
}

#[tauri::command]
fn save_calibrated(path: PathBuf, body: String) -> Result<(), String> {
    use std::io::Write;
    if !path.is_absolute() || !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("srt"))
        || body.len() > 32 * 1024 * 1024 || !body.contains(" --> ") {
        return Err("E_SRT_INVALID".into());
    }
    let mut file = std::fs::File::create_new(&path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists { "E_COPY_EXISTS".to_string() }
        else { format!("E_SRT_WRITE|{e}") }
    })?;
    file.write_all(body.as_bytes()).and_then(|_| file.sync_all()).map_err(|e| format!("E_SRT_WRITE|{e}"))
}

#[test]
fn calibrated_copy_never_replaces_existing_subtitles() {
    let path = std::env::temp_dir().join(format!("openlysub-sync-{}-{}.srt",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    let body = "1\r\n00:00:01,000 --> 00:00:02,500\r\n字幕\r\n日本語\r\n";
    assert!(save_calibrated(path.with_extension("txt"), body.into()).is_err());
    save_calibrated(path.clone(), body.into()).unwrap();
    assert_eq!(save_calibrated(path.clone(), body.replace("字幕","不可覆寫")).unwrap_err(), "E_COPY_EXISTS");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), body);
    std::fs::remove_file(path).unwrap();
}

#[tauri::command]
fn complete_srt(app: AppHandle, st: State<App>, session_id: u64) -> Result<(), String> {
    st.running.lock().unwrap().complete_recording(session_id)?;
    let _ = app.emit("session-phase", Phase::Stopping);
    Ok(())
}

#[tauri::command]
async fn recover_srt(app: AppHandle, path: PathBuf, options: recording::Options) -> Result<usize, String> {
    tauri::async_runtime::spawn_blocking(move || recording::recover(&path, options, |buffer| {
        if !terms_accepted(&app) { return Err("terms not accepted".into()); }
        let state = app.state::<App>();
        let _lease = Maintenance::begin(&state.running)?;
        let settings = state.settings.lock().unwrap().clone();
        ensure_engines(&app, &state, &settings)?;
        let mut engines = state.engines.lock().unwrap();
        let engine = engines.as_mut().ok_or("models not loaded")?;
        buffer.translate(Some(&path), settings.session, engine.cfg.translation_key(), &mut engine.mt, |_, _| {})
    }))
        .await.map_err(|e| e.to_string())?
}

fn begin_session(app: AppHandle, st: State<App>, options: Option<recording::Options>) -> Result<(), String> {
    if !terms_accepted(&app) { return Err("terms not accepted".into()); }
    let ticket = {
        let mut state = st.running.lock().unwrap();
        if let Some(opts) = &options {
            state.reserve_session(true, opts.deferred)?.ok_or("E_SESSION_BUSY")?
        } else {
            let Some(ticket) = state.reserve()? else { return Ok(()) };
            ticket
        }
    };
    let settings = st.settings.lock().unwrap().clone();
    let owner = app.clone();
    let task = ticket.clone();
    let _ = app.emit("session-phase", Phase::Starting);
    let spawned = std::thread::Builder::new().name("session-owner".into()).spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_session(&owner, &task, settings, options)
        })).unwrap_or_else(|_| Err("session worker panicked".into()));
        finish_session(&owner, &task, result);
    });
    if let Err(err) = spawned {
        finish_session(&app, &ticket, Err(err.to_string()));
        return Err(err.to_string());
    }
    Ok(())
}

fn finish_session(app: &AppHandle, ticket: &Ticket, result: Result<(), String>) {
    let st = app.state::<App>();
    let displayed = st.session_seq.load(Ordering::SeqCst) == ticket.id;
    let phase = {
        let mut control = st.running.lock().unwrap();
        if !control.finish(ticket, result.is_err()) { return; }
        if displayed { st.overlay.lock().unwrap().stopped(ticket.id, Instant::now()); }
        control.phase()
    };
    if let Err(err) = result { report(app, err); }
    let _ = app.emit("session-phase", phase);
    let _ = app.emit("running", false);
    if displayed {
        let hide_app = app.clone();
        let id = ticket.id;
        std::thread::spawn(move || {
            std::thread::sleep(visibility::GRACE);
            hide_overlay_if_session(&hide_app, id);
        });
    }
}

fn run_session(app: &AppHandle, ticket: &Ticket, s: Settings, options: Option<recording::Options>) -> Result<(), String> {
    let st = app.state::<App>();
    if ticket.cancelled() { return Ok(()); }
    if let Some(ids) = &s.selection {
        preflight::source(&ids.asr, s.session.source_lang.as_deref())?;
    }
    ensure_engines(app, &st, &s)?;
    if ticket.cancelled() { return Ok(()); }
    let (kind, device) = match &s.source {
        Source::System { device } => ("system audio", device),
        Source::Mic { device } => ("microphone", device),
        Source::App { device } => ("one app", device),
    };
    log::info!("start: {kind}, {} device", if device.is_some() { "chosen" } else { "default" });
    let (audio_tx, audio_rx) = mpsc::channel::<Vec<f32>>();
    let (ev_tx, ev_rx) = mpsc::channel::<(Event, usize, Option<openlysub_core::gap_audio::Gap>)>();

    let (vad_path, selection) = {
        let engines = st.engines.lock().unwrap();
        let engine = engines.as_ref().ok_or("models not loaded")?;
        (engine.vad_path.clone(), engine.cfg.ids.clone())
    };
    let mut endpoint = s.vad.endpoint();
    let fire = s.selection.as_ref().is_some_and(|sel| sel.vad == firered::ID);
    let mut vad = firered::session_vad(&vad_path, fire, &mut endpoint, || {
        let _ = app.emit("vad-fallback", ());
    })?;
    if ticket.cancelled() { return Ok(()); }
    if let Some(opts) = &options { opts.preflight()?; }
    let cap = capture::start(&s.source, capture::AudioTx {
        channel: audio_tx, gate: ticket.recording.then(|| ticket.origin.clone()),
    })?;
    let capture_started = if ticket.recording {
        if !st.running.lock().unwrap().arm(ticket) { return Ok(()); }
        let _ = app.emit("session-phase", Phase::Starting);
        loop {
            if ticket.cancelled() { return Ok(()); }
            if let Some(origin) = ticket.origin.get() { break *origin; }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    } else { Instant::now() };
    let recording = options.map(recording::Recording::create).transpose()?;
    let can_recover = matches!(selection.asr.as_str(), speech_asr::WHISPER | speech_asr::WHISPER_Q8);
    log::info!(
        "VAD: silence_ms={}, start_threshold={:.2}, continue_threshold={:.2}, min_speech_ms={}, pre_roll_ms={}, post_roll_ms={}, max_ms={}, batch_frames={}, forced_overlap_ms={}",
        endpoint.silence_ms, endpoint.threshold, endpoint.threshold - 0.15, endpoint.min_speech_ms,
        endpoint.pre_roll_ms, endpoint.post_roll_ms, endpoint.max_ms, endpoint.batch_frames, endpoint.max_overlap_ms
    );

    // Stream position the session has committed up to, so the endpointer drops that audio.
    let committed = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let committed_ep = committed.clone();
    let mut control = st.running.lock().unwrap();
    if !control.ready(ticket) { return Ok(()); }
    let retain_audio = st.review_audio_next.swap(false, Ordering::SeqCst);
    let session_id = ticket.id;
    st.session_seq.store(session_id, Ordering::SeqCst);
    *st.history.lock().unwrap() = Archive::new(session_id, retain_audio);
    drop(control);
    let _ = app.emit("session-reset", session_id);
    st.source_hub.reset_session(session_id);
    let intent = if ticket.deferred { Intent::Manual(Some(false)) } else { Intent::Start };
    if let Err(e) = set_visibility(app, intent) { report(app, e); }
    let _ = app.emit("running", true);
    let capture_review = retain_audio.then(|| st.history.clone());
    let producer = move || -> Result<(), String> {
        let mut capture = Some(cap);
        let mut ep = Endpointer::new(endpoint);
        let mut gap_audio = can_recover.then(|| openlysub_core::gap_audio::GapAudio::new(endpoint.max_ms, endpoint.threshold));
        let mut out = Vec::new();
        let mut pos = 0;
        let clock = capture_started;
        while !ticket.cancelled() {
            if ticket.draining() { drop(capture.take()); }
            let chunk = match audio_rx.recv_timeout(std::time::Duration::from_millis(50)) {
                Ok(chunk) => chunk,
                // Process loopback may suspend packets in silence. Preserve elapsed time
                // only for a continuous recording, and only while the queue is empty.
                Err(mpsc::RecvTimeoutError::Timeout) if ticket.recording => {
                    let rate = openlysub_core::endpoint::RATE;
                    let elapsed = (clock.elapsed().as_secs_f64() * rate as f64) as usize;
                    let missing = elapsed.saturating_sub(pos);
                    if missing < rate / 4 { continue; }
                    vec![0.; missing.min(rate)]
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) if capture.is_none() => {
                    ep.commit(committed_ep.load(Ordering::SeqCst));
                    ep.finish(&mut *vad, &mut out, |scores| {
                        if let Some(audio) = &mut gap_audio { audio.push_scores(scores); }
                    })?;
                    for event in out {
                        let gap = gap_audio.as_mut().and_then(|audio| audio.between(&event));
                        if ev_tx.send((event, pos, gap)).is_err() { break; }
                    }
                    return Ok(());
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err("audio capture disconnected".into()),
            };
            if let Some(audio) = &mut gap_audio {
                audio.push(&chunk);
            }
            if let Some(shared) = &capture_review {
                let mut audio = shared.lock().unwrap();
                if audio.session_id == session_id {
                    if let Some(recording) = &mut audio.recording {
                        recording.append(&chunk);
                    }
                }
            }
            pos += chunk.len();
            ep.commit(committed_ep.load(Ordering::SeqCst));
            ep.push_with_scores(&chunk, &mut *vad, &mut out, |scores| {
                if let Some(audio) = &mut gap_audio {
                    audio.push_scores(scores);
                }
            })?;
            for e in out.drain(..) {
                let gap = gap_audio.as_mut().and_then(|audio| audio.between(&e));
                if ev_tx.send((e, pos, gap)).is_err() {
                    return Ok(());
                }
            }
        }
        Ok(())
    };
    // The lifecycle reservation excludes deletion and benchmarking until both workers finish.
    let mut engines = st.engines.lock().unwrap().take().ok_or("models not loaded")?;
    let history = st.history.clone();

    let live_settings = st.settings.clone();
    let emit_app = app.clone();
    let source_hub = st.source_hub.clone();
    let deferred = ticket.deferred;
    let (sink, writer) = if let Some(recording) = recording {
        let (tx, rx) = mpsc::channel();
        let app = app.clone();
        let handle = std::thread::Builder::new().name("srt-writer".into()).spawn(move || {
            let result = if deferred {
                recording.buffer(rx).map(|buffer| (Some(buffer), 0))
            } else {
                recording.run(rx, |e| report(&app, e)).map(|count| (None, count))
            };
            if let Err(e) = &result { report(&app, e.clone()); }
            result
        }).map_err(|e| e.to_string())?;
        (Some(tx), Some(handle))
    } else { (None, None) };
    let mut incomplete = false;
    let consumer = || {
        let mut session = Session::new(s.session.clone());
        if deferred { session.defer_translation(); }
        session.on_commit(move |entry, span| {
            if !deferred { history.lock().unwrap().commit(session_id, entry, span); }
            if let Some(tx) = &sink { let _ = tx.send(entry.clone()); }
        });
        #[cfg(feature = "diarize")]
        if s.diarize {
            load_speaker_models(&emit_app, &s, &mut session);
        }
        let mut seen = 0;

        let sound_dir = models_dir(&emit_app, &s);
        let sound_available = sound_dir.join("yamnet.tflite").is_file();
        let mut gate = review_audio::Filter::new(sound_dir);
        let mut revision = 0u64;
        let mut emit = |caption: Caption| {
            revision += 1;
            let event = CaptionEvent { session_id, caption_id: caption.id, revision, caption };
            let _ = emit_app.emit("caption", &event);
            source_hub.send("caption", &serde_json::to_string(&event).unwrap());
        };
        loop {
            if ticket.cancelled() {
                return;
            }
            let first = match ev_rx.recv_timeout(std::time::Duration::from_millis(200)) {
                Ok(event) => event,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            };
            // Translation preferences stay live. Engine selection is fixed for this session.
            if !deferred { session.cfg = live_settings.lock().unwrap_or_else(|e| e.into_inner()).session.clone(); }
            gate.enable(!deferred && sound_available && session.cfg.review_noise_filter);
            // Under load, skip stale partials: keep every final and only the newest partial.
            let batch: Vec<_> = std::iter::once(first).chain(ev_rx.try_iter()).collect();
            let n = batch.len();
            let recover = session.cfg.recover_short_turns && session.cfg.source_lang.as_deref() == Some("ja");
            for (i, (ev, pos, gap)) in batch.into_iter().enumerate() {
                let handle = ev.is_final() || i == n - 1;
                if !handle && !(recover && gap.is_some()) {
                    continue;
                }
                session.tick(pos - seen);
                seen = pos;
                if ticket.cancelled() { break; }
                let (asr, mt): (&mut dyn Asr, &mut dyn Translator) = (&mut engines.asr, &mut engines.mt);
                if let Some(gap) = gap.filter(|_| recover) {
                    if let Err(err) = session.recover_gap(&gap, asr, mt, &mut emit) {
                        log::warn!("Short dialogue recovery failed: {err}");
                    }
                }
                if handle && !ticket.cancelled() {
                    let mut filtered=review_audio::Filtered(asr,&mut gate);
                    let result=session.handle(ev, &mut filtered, mt, &mut emit);
                    if std::mem::take(&mut gate.warning) {
                        report(&emit_app, "E_SOUND_FILTER".to_owned());
                    }
                    if let Err(err) = result {
                        incomplete = true;
                        report(&emit_app, err);
                    }
                }
                committed.store(session.committed(), Ordering::SeqCst);
            }
        }
    };
    let result = run_workers(ticket, producer, consumer);
    let output = (|| {
        if let Some(handle) = writer {
            let (buffer, mut count) = handle.join().map_err(|_| "SRT writer panicked")??;
            if result.is_ok() && ticket.draining() {
                if let Some(buffer) = buffer {
                    let translated = buffer.translate(None, s.session, engines.cfg.translation_key(), &mut engines.mt, |done, total| {
                        let _ = app.emit("srt-progress", (session_id, done, total));
                    })?;
                    let mut archive = st.history.lock().unwrap();
                    for entry in &translated.rows {
                        let span = entry.srt_audio_ms.map(|[a,b]| a as usize * 16..b as usize * 16);
                        archive.commit(session_id, entry, span);
                    }
                    drop(archive);
                    count = buffer.save_translation(translated)?;
                }
                if incomplete { return Err("E_SRT_PARTIAL".into()); }
                if count == 0 { return Err("E_SRT_EMPTY".into()); }
                let _ = app.emit("srt-finished", count);
            }
        }
        result
    })();
    *st.engines.lock().unwrap() = Some(engines);
    output
}

/// Even when inference unwinds, release the producer before the scope joins it.
fn run_workers(
    ticket: &Ticket,
    producer: impl FnOnce() -> Result<(), String> + Send,
    consumer: impl FnOnce(),
) -> Result<(), String> {
    struct Cancel<'a>(&'a Ticket);
    impl Drop for Cancel<'_> {
        fn drop(&mut self) { self.0.cancel(); }
    }
    std::thread::scope(|scope| {
        let thread = scope.spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(producer))
                .unwrap_or_else(|_| Err("VAD worker panicked".into()));
            if !ticket.draining() || result.is_err() { ticket.cancel(); }
            result
        });
        let cancel = Cancel(ticket);
        consumer();
        drop(cancel);
        thread.join().map_err(|_| "VAD worker panicked".to_string())?
    })
}

/// Speaker colors (`diarize` builds, the setting on): the speaker embedding model labels each sentence's
/// speaker, and the segmentation model finds where to divide jointly recognized text at finalization.
/// Both ship with the app (resources, `speaker-models/`); a copy in the models folder is used when the
/// resources lack one (a development build without `scripts/stage-speaker-models.py`). With either missing or
/// failing to load, captions have no speaker, as with the setting off.
#[cfg(feature = "diarize")]
fn load_speaker_models(app: &AppHandle, s: &Settings, session: &mut Session) {
    use openlysub_core::registry::Kind;
    let (reg, dir) = match registry(app) {
        Ok(r) => (r, models_dir(app, s)),
        Err(e) => return log::error!("speaker labels off: {e}"),
    };
    let bundled = app.path().resource_dir().map(|d| d.join("speaker-models")).ok();
    let path = |k: Kind| {
        let m = reg.models.iter().find(|m| m.kind == k)?;
        bundled.iter().chain([&dir]).map(|d| d.join(&m.file)).find(|p| download::present(p, m.size))
    };
    let (Some(voice), Some(seg)) = (path(Kind::Speaker), path(Kind::Segmentation)) else {
        return log::error!("speaker labels off: the speaker models are missing");
    };
    match (engine::Voice::load(&voice, 2), engine::Segmentation::load(&seg, 2)) {
        (Ok(v), Ok(g)) => {
            session.embedder = Some(Box::new(v));
            session.segmenter = Some(Box::new(g));
            session.speaker_commit = true;
            log::info!("speaker labels on");
        }
        (Err(e), _) | (_, Err(e)) => log::error!("speaker labels off: {e}"),
    }
}

#[tauri::command]
fn stop(app: AppHandle, st: State<App>) -> Result<(), String> {
    let mut state = st.running.lock().unwrap();
    if state.deferred() { return Err("E_SRT_ACTIVE".into()); }
    if state.stop() {
        drop(state);
        let _ = app.emit("session-phase", Phase::Stopping);
    }
    Ok(())
}

fn toggle(app: &AppHandle) {
    let st = app.state::<App>();
    let running = {
        let mut state = st.running.lock().unwrap();
        if state.recording() {
            // Repeated key events cannot stop or discard an active recording.
            if let Some(id) = state.armed_id() { let _ = state.cue(id); }
            return;
        }
        state.active()
    };
    let r = if running { stop(app.clone(), st) } else { start(app.clone(), st) };
    if let Err(e) = r {
        report(app, e);
    }
}

/// Shows an error that no command returns (a hotkey press, a session thread) as a toast, and logs it.
fn report(app: &AppHandle, err: String) {
    log::error!("{err}");
    let _ = app.emit("error", err);
}

/// An error the settings or overlay page hit: a failed command, with its name, or a script error.
/// The pages can only show a toast, which is gone before anyone can copy it.
#[tauri::command]
fn ui_error(msg: String) {
    log::error!(target: "openlysub::ui", "{msg}");
}

fn log_dir(app: &AppHandle) -> Result<PathBuf, String> {
    app.path().app_log_dir().map_err(|e| e.to_string())
}

#[tauri::command]
fn read_log(app: AppHandle) -> Result<String, String> {
    Ok(logfile::read(&log_dir(&app)?))
}

#[tauri::command]
fn save_log(app: AppHandle, path: PathBuf) -> Result<(), String> {
    std::fs::write(path, logfile::read(&log_dir(&app)?)).map_err(|e| e.to_string())
}

/// The single entry point for overlay visibility: window, tray check state, overlay
/// webview and the settings UI all stay in sync.
fn set_visibility(app: &AppHandle, intent: Intent) -> Result<(), String> {
    let st = app.state::<App>();
    if matches!(intent, Intent::Manual(None | Some(true)) | Intent::Preview(true, _))
        && st.running.lock().unwrap().deferred() { return Err("E_SRT_ACTIVE".into()); }
    let show = {
        let mut state = st.overlay.lock().unwrap();
        state.transition(intent, |visible| {
            let w = app.get_webview_window("overlay").ok_or("overlay window not found")?;
            if visible { w.show() } else { w.hide() }.map_err(|e| e.to_string())
        })?;
        state.visible
    };
    if !show {
        let _ = app.emit_to("overlay", "overlay-hidden", st.session_seq.load(Ordering::SeqCst));
    }
    let _ = app.emit("overlay-visible", show);
    let item = st.overlay_item.lock().unwrap().clone();
    if let Some(item) = item { let _ = item.set_checked(show); }
    Ok(())
}

fn toggle_overlay(app: &AppHandle) {
    let st = app.state::<App>();
    if st.running.lock().unwrap().deferred() {
        // The native check item toggles before the menu callback runs.
        let item = st.overlay_item.lock().unwrap().clone();
        if let Some(item) = item { let _ = item.set_checked(false); }
        report(app, "E_SRT_ACTIVE".into());
        return;
    }
    if let Err(e) = set_visibility(app, Intent::Manual(None)) { report(app, e); }
}

/// Brings the settings window to the front, for the tray menu and for a click on the Dock icon.
fn show_settings(app: &AppHandle) {
    let Some(w) = app.get_webview_window("main") else { return };
    // On macOS `set_focus` does nothing for a minimized window, so restore the window first.
    let _ = w.unminimize();
    let _ = w.show();
    let _ = w.set_focus();
}

/// Hides the overlay only if `session_id` is still the current session, so a stop that
/// overlaps a quick restart does not hide the new session's overlay.
fn hide_overlay_if_session(app: &AppHandle, session_id: u64) {
    if app.state::<App>().session_seq.load(Ordering::SeqCst) == session_id {
        if let Err(e) = set_visibility(app, Intent::Expire(session_id, Instant::now())) {
            report(app, e);
        }
    }
}

#[derive(Clone, Serialize)]
struct CaptionEvent {
    session_id: u64,
    caption_id: u64,
    revision: u64,
    #[serde(flatten)]
    caption: Caption,
}

#[derive(Default)]
struct Archive {
    session_id: u64,
    entries: Vec<Entry>,
    recording: Option<ReviewRecording>,
    review_revision: Option<usize>,
}

#[derive(Serialize)]
struct HistorySnapshot {
    session_id: u64,
    revision: usize,
    entries: Vec<Entry>,
    playable: Vec<usize>,
}

impl Archive {
    fn new(session_id: u64, retain: bool) -> Self {
        Self { session_id, recording: retain.then(ReviewRecording::default), ..Self::default() }
    }

    fn commit(&mut self, id: u64, entry: &Entry, span: Option<std::ops::Range<usize>>) {
        if id != self.session_id { return; }
        if let (Some(recording), Some(range)) = (&mut self.recording, span) {
            recording.add_spans([(self.entries.len(), range)]);
        }
        self.entries.push(entry.clone());
    }

    // The log is append-only within a generation. Its length is its revision.
    fn snapshot(&self, review: bool) -> HistorySnapshot {
        let playable = if review { self.recording.as_ref().map(ReviewRecording::playable) } else { None };
        HistorySnapshot {
            session_id: self.session_id, revision: self.entries.len(),
            entries: self.entries.clone(), playable: playable.unwrap_or_default(),
        }
    }

    fn check(&self, id: u64, revision: Option<usize>) -> Result<(), String> {
        if self.session_id != id || revision.is_some_and(|v| v != self.entries.len()) {
            return Err("E_REVIEW_STALE".into());
        }
        Ok(())
    }

    fn review(&self, id: u64, revision: Option<usize>) -> Result<&[Entry], String> {
        self.check(id, revision)?;
        if self.review_revision != Some(self.entries.len()) {
            return Err("E_REVIEW_STALE".into());
        }
        Ok(&self.entries)
    }
}

#[tauri::command]
fn history(st: State<App>) -> Vec<Entry> {
    st.history.lock().unwrap().entries.clone()
}

#[tauri::command]
fn history_snapshot(st: State<App>) -> HistorySnapshot {
    st.history.lock().unwrap().snapshot(false)
}

#[tauri::command]
fn set_review_audio_next(st: State<App>, enabled: bool) -> Result<(), String> {
    let running = st.running.lock().unwrap();
    if running.active() { return Err("E_REVIEW_RUNNING".into()); }
    st.review_audio_next.store(enabled, Ordering::SeqCst);
    Ok(())
}

#[tauri::command]
fn begin_history_review(st: State<App>) -> Result<HistorySnapshot, String> {
    let running = st.running.lock().unwrap();
    if running.active() { return Err("E_REVIEW_RUNNING".into()); }
    let mut history = st.history.lock().unwrap();
    if history.entries.is_empty() { return Err("E_REVIEW_EMPTY".into()); }
    history.review_revision = Some(history.entries.len());
    Ok(history.snapshot(true))
}

#[tauri::command]
fn history_review_audio(
    st: State<App>, session_id: u64, index: usize, with_context: Option<bool>,
) -> Result<tauri::ipc::Response, String> {
    let history = st.history.lock().unwrap();
    history.review(session_id, None)?;
    let recording = history.recording.as_ref().ok_or("E_REVIEW_AUDIO_MISSING")?;
    let wav = if with_context.unwrap_or_default() {
        recording.wav_with_context(index)
    } else {
        recording.wav(index)
    };
    Ok(tauri::ipc::Response::new(wav.ok_or("E_REVIEW_AUDIO_MISSING")?))
}

#[tauri::command]
fn clear_history_review_audio(st: State<App>, session_id: u64) -> Result<(), String> {
    let mut history = st.history.lock().unwrap();
    history.review(session_id, None)?;
    history.recording = None;
    Ok(())
}

#[tauri::command]
fn export_history_review(
    st: State<App>, path: PathBuf, session_id: u64, revision: Option<usize>,
    edits: Vec<export::ReviewEdit>, with_source: bool,
) -> Result<(), String> {
    let entries = st.history.lock().unwrap().review(session_id, revision)?.to_vec();
    let body = export::reviewed_srt(&entries, &edits, with_source)?;
    write_export(&path, &body).map_err(|error| error.to_string())
}

fn write_export(path: &std::path::Path, body: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};

    if path.file_name().is_none() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let pending = path.with_file_name(format!(".openlysub-{}-{stamp}.tmp", std::process::id()));
    let mut file = std::fs::File::create_new(&pending)?;
    let result = file.write_all(body.as_bytes()).and_then(|()| file.sync_all());
    drop(file);
    let result = result.and_then(|()| std::fs::rename(&pending, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&pending);
    }
    result
}

#[tauri::command]
fn export_history(st: State<App>, path: PathBuf, format: String, with_source: bool, session_id: Option<u64>) -> Result<(), String> {
    if st.running.lock().unwrap().deferred() { return Err("E_SRT_ACTIVE".into()); }
    let h = {
        let history = st.history.lock().unwrap();
        if let Some(id) = session_id { history.check(id, None)?; }
        history.entries.clone()
    };
    let body = match format.as_str() {
        "srt" => export::to_srt(&h, with_source),
        _ => export::to_txt(&h),
    };
    write_export(&path, &body).map_err(|e| e.to_string())
}

/// Upstream OverlaySubs terms, inherited verbatim by OpenlySub.
#[tauri::command]
fn terms_text(lang: String) -> String {
    if lang == "ja" {
        include_str!("../../licenses/overlaysubs-terms.ja.txt").to_string()
    } else {
        include_str!("../../licenses/overlaysubs-terms.en.txt").to_string()
    }
}

/// Open an https URL in the user's default browser.
/// Handed out once, so the settings window shows it as a single toast.
#[tauri::command]
fn startup_error(st: State<App>) -> Option<String> {
    st.startup_error.lock().unwrap().take()
}

#[tauri::command]
fn open_url(url: String) -> Result<(), String> {
    if !url.starts_with("https://") {
        return Err("only https URLs can be opened".into());
    }
    #[cfg(target_os = "windows")]
    let status = {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("cmd")
            .args(["/C", "start", "", url.as_str()])
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .status()
    };
    #[cfg(target_os = "macos")]
    let status = std::process::Command::new("open").arg(&url).status();
    #[cfg(all(unix, not(target_os = "macos")))]
    let status = std::process::Command::new("xdg-open").arg(&url).status();
    status.map(|_| ()).map_err(|e| e.to_string())
}

#[tauri::command]
fn set_click_through(app: AppHandle, on: bool) -> Result<(), String> {
    let w = app.get_webview_window("overlay").ok_or("no overlay")?;
    w.set_ignore_cursor_events(on).map_err(|e| e.to_string())
}

/// Where the overlay was last moved, in desktop units (see `DESKTOP_IN_POINTS`), and the size it was last resized to,
/// in logical pixels: `{"x": .., "y": .., "width": .., "height": ..}`. Kept out of settings.json, which the settings
/// window rewrites whole.
const OVERLAY_POSITION: &str = "overlay-position.json";

/// The smallest saved size that is applied (logical pixels). A smaller one would leave nothing to grab or read.
const OVERLAY_MIN_SIZE: (f64, f64) = (120.0, 40.0);

/// The unit of the global desktop coordinates, which all overlay placement uses. macOS lays the desktop out in points,
/// so a physical value is divided by the scale of the display it is on. Windows (and X11) lay it out in physical
/// pixels across displays with different scales, and there tao converts a logical position with the scale of the
/// display the window is on now, so a logical position would land on the wrong display.
const DESKTOP_IN_POINTS: bool = cfg!(target_os = "macos");

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum SavedPosition {
    Desktop {
        x: f64,
        y: f64,
        /// Logical size. Missing in files written before the size was saved.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        width: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        height: Option<f64>,
    },
    /// Physical pixels `[x, y]`, written by #42 before this format.
    Physical(i32, i32),
}

/// A display's bounds or work area, or the overlay's bounds, in desktop units: x, y, width, height.
type Rect = (f64, f64, f64, f64);

/// A connected display: its whole bounds and its work area (without the menu bar and Dock or taskbar).
struct Display {
    bounds: Rect,
    work_area: Rect,
    /// Turns the overlay's logical size into desktop units on this display: its scale where the desktop is in
    /// physical pixels (the window is rescaled when it moves there), 1 where the desktop is in points.
    size_scale: f64,
}

/// Physical pixels to desktop units, for a value on a display (or window) with `scale`.
fn to_desktop(v: f64, scale: f64, in_points: bool) -> f64 {
    if in_points { v / scale } else { v }
}

fn desktop_position((x, y): (f64, f64)) -> tauri::Position {
    if DESKTOP_IN_POINTS {
        tauri::LogicalPosition::new(x, y).into()
    } else {
        tauri::PhysicalPosition::new(x.round() as i32, y.round() as i32).into()
    }
}

/// Saves where the overlay is and how large it is, after a move (`moved` is the new position) or a resize.
fn save_overlay_geometry(w: &tauri::Window, moved: Option<tauri::PhysicalPosition<i32>>) {
    if !w.state::<App>().overlay_geometry_restored.load(Ordering::SeqCst) {
        return;
    }
    let Ok(scale) = w.scale_factor() else { return };
    let Some(p) = moved.or_else(|| w.outer_position().ok()) else { return };
    let at = |v: i32| to_desktop(v as f64, scale, DESKTOP_IN_POINTS);
    // The logical size stays the same when the overlay moves to a display with another scale.
    // A window without a usable size is minimized or collapsed; where it is then is not worth keeping either.
    let Some((width, height)) = w.inner_size().ok().map(|s| s.to_logical::<f64>(scale)).and_then(|s| usable_size(Some(s.width), Some(s.height))) else { return };
    let json = serde_json::to_string(&SavedPosition::Desktop { x: at(p.x), y: at(p.y), width: Some(width), height: Some(height) }).unwrap();
    let dir = config_dir(w.app_handle());
    if let Err(e) = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(dir.join(OVERLAY_POSITION), json)) {
        log::warn!("{OVERLAY_POSITION}: {e}");
    }
}

/// Back to where the overlay started at launch, kept fully on a display; centered on the primary display when that
/// spot is on no display any more (the display it was on was unplugged, say). The move is saved like a drag.
/// `center()` is not used: it put the overlay higher than the launch position (measured on macOS).
#[tauri::command]
fn reset_overlay_position(app: AppHandle, st: State<App>) -> Result<(), String> {
    let w = app.get_webview_window("overlay").ok_or("no overlay")?;
    let size = overlay_size(&w).ok_or("no overlay size")?;
    let launch = *st.overlay_default_position.lock().unwrap();
    let p = launch
        .and_then(|p| fit_on_screen(p, size, &displays(&w)))
        .or_else(|| w.primary_monitor().ok().flatten().map(|m| centered(size, &display(&m))))
        .ok_or("no display for the overlay")?;
    w.set_position(desktop_position(p)).map_err(|e| e.to_string())
}

/// A saved size that can be applied: both sides present, finite and not too small to use.
fn usable_size(width: Option<f64>, height: Option<f64>) -> Option<(f64, f64)> {
    let (w, h) = (width?, height?);
    (w.is_finite() && h.is_finite() && w >= OVERLAY_MIN_SIZE.0 && h >= OVERLAY_MIN_SIZE.1).then_some((w, h))
}

/// Applies the saved size and position, and lets later moves and resizes be saved.
fn restore_overlay_geometry(app: &AppHandle) {
    restore_saved_overlay_geometry(app);
    app.state::<App>().overlay_geometry_restored.store(true, Ordering::SeqCst);
}

/// Applies the saved size, then the saved position moved so the whole overlay is on a display. Left at the launch
/// position when the saved spot overlaps no display (an external display was unplugged, say), since the overlay would
/// then sit out of sight.
fn restore_saved_overlay_geometry(app: &AppHandle) {
    let Some(w) = app.get_webview_window("overlay") else { return };
    if let (Ok(p), Ok(scale)) = (w.outer_position(), w.scale_factor()) {
        let at = |v: i32| to_desktop(v as f64, scale, DESKTOP_IN_POINTS);
        *app.state::<App>().overlay_default_position.lock().unwrap() = Some((at(p.x), at(p.y)));
    }
    let Ok(j) = std::fs::read_to_string(config_dir(app).join(OVERLAY_POSITION)) else { return };
    let (saved, size) = match serde_json::from_str::<SavedPosition>(&j) {
        Ok(SavedPosition::Desktop { x, y, width, height }) => {
            // Before the position, which is fitted to a display with the size the overlay will have.
            let size = usable_size(width, height);
            if let Some((width, height)) = size {
                let _ = w.set_size(tauri::LogicalSize::new(width, height));
            }
            ((x, y), size)
        }
        Ok(SavedPosition::Physical(x, y)) => (legacy_to_desktop(&w, x, y), None),
        Err(_) => return,
    };
    // The saved size itself, not read back: on macOS `outer_size()` still gives the size from before `set_size`
    // here, so the position would be fitted with the launch size (#77).
    let Some(size) = size.or_else(|| overlay_size(&w)) else { return };
    if let Some(p) = fit_on_screen(saved, size, &displays(&w)) {
        let _ = w.set_position(desktop_position(p));
    }
}

/// On macOS, converts with the scale of the display that holds the point (falling back to the overlay's own).
/// Elsewhere physical pixels already are desktop units.
fn legacy_to_desktop(w: &tauri::WebviewWindow, x: i32, y: i32) -> (f64, f64) {
    let scale = w
        .available_monitors()
        .unwrap_or_default()
        .iter()
        .find(|m| {
            let (o, s) = (m.position(), m.size());
            x >= o.x && y >= o.y && x < o.x + s.width as i32 && y < o.y + s.height as i32
        })
        .map(|m| m.scale_factor())
        .or_else(|| w.scale_factor().ok())
        .unwrap_or(1.0);
    (to_desktop(x as f64, scale, DESKTOP_IN_POINTS), to_desktop(y as f64, scale, DESKTOP_IN_POINTS))
}

/// The logical size, which stays the same on every display (the physical size changes with the display's scale).
fn overlay_size(w: &tauri::WebviewWindow) -> Option<(f64, f64)> {
    let s = w.outer_size().ok()?.to_logical::<f64>(w.scale_factor().ok()?);
    Some((s.width, s.height))
}

fn displays(w: &tauri::WebviewWindow) -> Vec<Display> {
    w.available_monitors().unwrap_or_default().iter().map(display).collect()
}

fn display(m: &tauri::Monitor) -> Display {
    let (a, wa) = (m.position(), m.work_area());
    let px = |p: &tauri::PhysicalPosition<i32>, s: &tauri::PhysicalSize<u32>| (p.x as f64, p.y as f64, s.width as f64, s.height as f64);
    display_in_desktop(px(a, m.size()), px(&wa.position, &wa.size), m.scale_factor(), DESKTOP_IN_POINTS)
}

/// A display from its physical bounds and work area.
fn display_in_desktop(bounds: Rect, work_area: Rect, scale: f64, in_points: bool) -> Display {
    let r = |(x, y, w, h): Rect| (to_desktop(x, scale, in_points), to_desktop(y, scale, in_points), to_desktop(w, scale, in_points), to_desktop(h, scale, in_points));
    Display { bounds: r(bounds), work_area: r(work_area), size_scale: if in_points { 1.0 } else { scale } }
}

/// Where the overlay at `(x, y)` with logical `size` goes so all of it shows. It stays put when it is fully inside the
/// work area of the display that holds its top-left corner, measured with its size on that display. Otherwise it moves
/// into the work area of the display it overlaps most (its top-left corner when it is larger than the area), measured
/// with its size there. Overlaps are compared with one rectangle in desktop units: the overlay at the scale of the
/// display that holds its top-left corner (the logical size when no display does). Sizes scaled per display would make
/// a larger-scale neighbour look like it holds more of the overlay, and the bare logical size is too small where the
/// desktop is in physical pixels. A spot over the Dock or menu bar still counts as on that display. None when it
/// overlaps no display.
fn fit_on_screen((x, y): (f64, f64), size: (f64, f64), displays: &[Display]) -> Option<(f64, f64)> {
    let on = |d: &Display| (size.0 * d.size_scale, size.1 * d.size_scale);
    let inside = |a: Rect, (w, h): (f64, f64)| x >= a.0 && y >= a.1 && x + w <= a.0 + a.2 && y + h <= a.1 + a.3;
    let holds_corner = |a: Rect| x >= a.0 && y >= a.1 && x < a.0 + a.2 && y < a.1 + a.3;
    let corner = displays.iter().find(|d| holds_corner(d.bounds));
    if corner.is_some_and(|d| inside(d.work_area, on(d))) {
        return Some((x, y));
    }
    let (w, h) = corner.map_or(size, on);
    let overlap = |a: &Rect| ((x + w).min(a.0 + a.2) - x.max(a.0)).max(0.0) * ((y + h).min(a.1 + a.3) - y.max(a.1)).max(0.0);
    let d = displays.iter().filter(|d| overlap(&d.bounds) > 0.0).max_by(|a, b| overlap(&a.bounds).total_cmp(&overlap(&b.bounds)))?;
    let ((w, h), a) = (on(d), d.work_area);
    Some((x.min(a.0 + a.2 - w).max(a.0), y.min(a.1 + a.3 - h).max(a.1)))
}

/// The overlay with logical `size` centered in the work area of `d`.
fn centered(size: (f64, f64), d: &Display) -> (f64, f64) {
    let (w, h, a) = (size.0 * d.size_scale, size.1 * d.size_scale, d.work_area);
    (a.0 + (a.2 - w) / 2.0, a.1 + (a.3 - h) / 2.0)
}

/// Show or hide the overlay window from the settings UI.
#[tauri::command]
fn show_overlay(app: AppHandle, show: bool) -> Result<(), String> {
    set_visibility(&app, Intent::Manual(Some(show)))
}

#[tauri::command]
fn set_overlay_preview(app: AppHandle, st: State<App>, on: bool) -> Result<(), String> {
    let running = st.running.lock().unwrap().active();
    set_visibility(&app, Intent::Preview(on, running))?;
    app.emit_to("overlay", "overlay-preview", on).map_err(|e| e.to_string())?;
    st.source_hub.send("overlay-preview", if on { "true" } else { "false" });
    Ok(())
}

/// Opens the log file and routes everything to it: the app's messages, other crates', whisper.cpp's and
/// llama.cpp's (see `engine`), and panics, which a GUI build would otherwise lose with its stderr.
fn start_log(app: &AppHandle) {
    match log_dir(app).and_then(|dir| LogFile::open(&dir).map_err(|e| format!("{}: {e}", dir.display()))) {
        Ok(file) => {
            let _ = log::set_boxed_logger(Box::new(file));
            log::set_max_level(log::LevelFilter::Info);
        }
        Err(e) => eprintln!("no log file: {e}"),
    }
    std::panic::set_hook(Box::new(|p| log::error!("panic: {p}")));
    let os = sysinfo::System::long_os_version().unwrap_or_default();
    log::info!("OpenlySub {} on {os} ({}), GPU build: {GPU_BUILD}", app.package_info().version, std::env::consts::ARCH);
    log::info!("last hardware check: {:?}", hw::cached(&config_dir(app)).map(|c| c.hardware));
}

fn main() {
    #[cfg(windows)]
    let Some(_instance) = single_instance::start() else {
        return;
    };

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, _, ev| {
                    if ev.state() == ShortcutState::Pressed {
                        toggle(app);
                    }
                })
                .build(),
        )
        .manage(App::default())
        .setup(|app| {
            let h = app.handle().clone();
            let imported = profile::import_config(&config_dir(&h));
            start_log(&h);
            if let Err(error) = imported {
                log::error!("could not import previous settings: {error}");
            }
            let path = config_dir(&h).join("settings.json");
            let mut errors = Vec::new();
            let s = settings_commit::load(&path).unwrap_or_else(|e| {
                let message = format!("Cannot read settings.json, saving disabled until restart: {e}");
                errors.push(message.clone());
                *app.state::<App>().settings_read_error.lock().unwrap() = Some(message);
                Settings::default()
            });
            if let Err(e) = h.global_shortcut().register(s.hotkey.as_str()) {
                errors.push(format!("hotkey {}: {e}", s.hotkey));
            }
            let state = app.state::<App>();
            match settings_commit::prepare(&state, &s) {
                Ok(server) => settings_commit::publish(&state, &s, server),
                Err(e) => errors.push(e),
            }
            if !errors.is_empty() {
                let message = errors.join("\n");
                log::error!("{message}");
                *state.startup_error.lock().unwrap() = Some(message);
            }
            *app.state::<App>().settings.lock().unwrap() = s;
            // The windows are created here and not by Tauri (`"create": false` in tauri.conf.json), which would do
            // it before this hook. On Windows, creating a webview runs the event loop, so the settings window
            // could load while the overlay was still being created, read the default settings that were in place
            // until the line above, and save them over settings.json (#64).
            for config in &app.config().app.windows {
                tauri::WebviewWindowBuilder::from_config(app, config)?.build()?;
            }
            restore_overlay_geometry(&h);

            let [start_label, overlay_label, show_label, quit_label] = tray_text(&state.settings.lock().unwrap().ui_lang);
            let toggle_i = MenuItem::with_id(app, "toggle", start_label, true, None::<&str>)?;
            let overlay_i = CheckMenuItem::with_id(app, "overlay", overlay_label, true, false, None::<&str>)?;
            *app.state::<App>().overlay_item.lock().unwrap() = Some(overlay_i.clone());
            let show_i = MenuItem::with_id(app, "show", show_label, true, None::<&str>)?;
            let quit_i = MenuItem::with_id(app, "quit", quit_label, true, None::<&str>)?;
            *state.tray_labels.lock().unwrap() = Some([toggle_i.clone(), show_i.clone(), quit_i.clone()]);
            TrayIconBuilder::new()
                .icon(app.default_window_icon().unwrap().clone())
                .tooltip("OpenlySub — Built with PLaMo")
                .menu(&Menu::with_items(app, &[&toggle_i, &overlay_i, &show_i, &quit_i])?)
                .on_menu_event(|app, e| match e.id.as_ref() {
                    "toggle" => toggle(app),
                    "overlay" => toggle_overlay(app),
                    "show" => show_settings(app),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .build(app)?;
            Ok(())
        })
        .on_window_event(|w, e| {
            // Closing settings quits the app so the overlay does not linger.
            match e {
                tauri::WindowEvent::CloseRequested { api, .. } if w.label() == "main" => {
                    let app = w.app_handle();
                    // Preventing process exit alone would lose the export button.
                    if app.state::<App>().running.lock().unwrap().deferred() {
                        api.prevent_close();
                        report(app, "E_SRT_ACTIVE".into());
                        show_settings(app);
                    } else {
                        app.exit(0);
                    }
                }
                tauri::WindowEvent::Moved(p) if w.label() == "overlay" => save_overlay_geometry(w, Some(*p)),
                tauri::WindowEvent::Resized(_) if w.label() == "overlay" => save_overlay_geometry(w, None),
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![
            snapshot, save_settings, detect, download, delete_model, benchmark, start, start_srt, cue_srt, cancel_arm, save_calibrated, complete_srt, recover_srt, stop, history, history_snapshot, export_history, begin_history_review, export_history_review, set_review_audio_next, history_review_audio, clear_history_review_audio, terms_text, accept_terms, set_click_through, reset_overlay_position, open_url, show_overlay, set_overlay_preview, check_update, download_update, install_update, startup_error, audio_apps, ui_error, read_log, save_log
        ])
        .build(tauri::generate_context!())
        .expect("error while building openlysub")
        .run(|app, event| match event {
            // Free the models before the process exits. ggml's Metal backend aborts in its exit-time cleanup
            // (ggml_metal_rsets_free) while a loaded model still holds GPU buffers, so every quit crashed.
            tauri::RunEvent::ExitRequested { api, .. } => {
                let st = app.state::<App>();
                let mut state = st.running.lock().unwrap();
                if state.busy() {
                    api.prevent_exit();
                    if state.deferred() {
                        drop(state);
                        report(app, "E_SRT_ACTIVE".into());
                        show_settings(app);
                        return;
                    }
                    if !state.exiting {
                        state.exiting = true;
                        state.stop();
                        let handle = app.clone();
                        std::thread::spawn(move || {
                            while handle.state::<App>().running.lock().unwrap().busy() {
                                std::thread::sleep(std::time::Duration::from_millis(25));
                            }
                            handle.exit(0);
                        });
                    }
                }
            }
            tauri::RunEvent::Exit => {
                app.state::<App>().engines.lock().unwrap().take();
            }
            // A click on the Dock icon. The overlay is on every Space and counts as a visible window, so macOS
            // neither switches to the Space of the settings window nor restores it from the Dock by itself.
            #[cfg(target_os = "macos")]
            tauri::RunEvent::Reopen { .. } => show_settings(app),
            _ => {}
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires Windows runtime, models, and a Japanese PCM16 fixture"]
    fn four_asr_models_can_all_produce_a_final_translated_caption() {
        use openlysub_core::session::Stage;
        let dir = PathBuf::from(std::env::var_os("OPENLYSUB_SMOKE_ROOT").unwrap());
        let registry = Registry::parse(include_str!("../../models.json")).unwrap();
        let path = |id| dir.join(&registry.get(id).unwrap().file);
        let vad = path("silero-vad-v6.2.0");
        let audio = std::fs::read(dir.join("smoke-ja.pcm")).unwrap();
        assert_eq!(audio.len() % 2, 0);
        let pcm: Vec<f32> = audio.chunks_exact(2).map(|sample| {
            i16::from_le_bytes([sample[0], sample[1]]) as f32 / 32768.0
        }).collect();
        let mut translator = engine::Plamo::load(&path("plamo-3-translate-0.8b-q4_k_m"), 0, 4).unwrap();
        for id in speech_asr::SUPPORTED_ASR {
            let mut asr = Recognition::load(id, &path(id), &vad, false, 4).expect(id);
            let mut session = Session::new(SessionConfig {
                source_lang: Some("ja".into()), target_lang: "zh-hant".into(), ..Default::default()
            });
            session.tick(pcm.len());
            let mut emitted_final = false;
            session.handle(Event::Final { pcm: pcm.clone(), start: 0 }, &mut asr, &mut translator, &mut |caption| {
                if caption.stage == Stage::Final && !caption.source.is_empty() && !caption.translation.is_empty() {
                    emitted_final = true;
                }
            }).expect(id);
            assert!(emitted_final, "{id} did not produce a final translated caption");
            println!("{id}: loaded, stopped, and emitted a final caption");
        }
    }

    /// A display whose work area is all of it.
    const fn whole(r: Rect) -> Display {
        Display { bounds: r, work_area: r, size_scale: 1.0 }
    }
    const HD: Display = whole((0.0, 0.0, 1920.0, 1080.0));
    const OVERLAY: (f64, f64) = (1100.0, 220.0);

    fn fit(x: f64, y: f64, displays: &[Display]) -> Option<(f64, f64)> {
        fit_on_screen((x, y), OVERLAY, displays)
    }

    #[test]
    fn overlay_inside_a_display_stays_put() {
        assert_eq!(fit(400.0, 600.0, &[HD]), Some((400.0, 600.0)));
    }

    #[test]
    fn overlay_past_an_edge_is_pulled_fully_on_screen() {
        assert_eq!(fit(400.0, 1070.0, &[HD]), Some((400.0, 860.0)), "top-left on screen but the subtitles below the bottom edge");
        assert_eq!(fit(1800.0, 300.0, &[HD]), Some((820.0, 300.0)), "right edge");
        assert_eq!(fit(-500.0, -100.0, &[HD]), Some((0.0, 0.0)), "left and top edges");
    }

    #[test]
    fn overlay_goes_to_the_display_it_overlaps_most() {
        let displays = [HD, whole((1920.0, 0.0, 1440.0, 900.0))];
        assert_eq!(fit(1800.0, 100.0, &displays), Some((1920.0, 100.0)));
        assert_eq!(fit(1000.0, 100.0, &displays), Some((820.0, 100.0)));
    }

    #[test]
    fn overlay_over_the_dock_is_pulled_into_the_work_area() {
        // 1728x1117 MacBook display: menu bar above y = 33, Dock below y = 1036.
        let mac = Display { bounds: (0.0, 0.0, 1728.0, 1117.0), work_area: (0.0, 33.0, 1728.0, 1003.0), size_scale: 1.0 };
        assert_eq!(fit_on_screen((200.0, 1100.0), (1100.0, 221.0), &[mac]), Some((200.0, 815.0)));
    }

    /// 1x primary display and a 2x display to its right, as tao reports them (physical pixels).
    fn mixed_scale(in_points: bool) -> [Display; 2] {
        [
            display_in_desktop((0.0, 0.0, 1920.0, 1080.0), (0.0, 0.0, 1920.0, 1040.0), 1.0, in_points),
            display_in_desktop((1920.0, 0.0, 3840.0, 2160.0), (1920.0, 0.0, 3840.0, 2120.0), 2.0, in_points),
        ]
    }

    #[test]
    fn mixed_scale_displays_in_physical_desktop_units_do_not_overlap() {
        // Windows: a spot saved on the 2x display stays there, wherever the overlay starts.
        let d = mixed_scale(false);
        assert_eq!((d[1].bounds.0, d[1].bounds.2), (1920.0, 3840.0));
        assert_eq!(fit_on_screen((2400.0, 200.0), OVERLAY, &d), Some((2400.0, 200.0)));
        // Divided by each display's own scale, the 2x display would start at 960 and overlap the 1x one.
        assert_eq!(mixed_scale(true)[1].bounds.0, 960.0);
    }

    /// A 200% primary display and a 100% display to its right, in physical pixels.
    fn primary_200_secondary_100() -> [Display; 2] {
        [
            display_in_desktop((0.0, 0.0, 3840.0, 2160.0), (0.0, 0.0, 3840.0, 2080.0), 2.0, false),
            display_in_desktop((3840.0, 0.0, 1920.0, 1080.0), (3840.0, 0.0, 1920.0, 1040.0), 1.0, false),
        ]
    }

    #[test]
    fn overlay_fully_on_a_display_stays_next_to_a_larger_scale_one() {
        // At 2200x440, the 2x neighbour would cover more of the overlay than the 1x display that really holds it.
        assert_eq!(fit_on_screen((800.0, 200.0), OVERLAY, &mixed_scale(false)), Some((800.0, 200.0)));
    }

    #[test]
    fn overlay_across_two_2x_displays_goes_to_the_one_that_holds_more_of_it() {
        // Side by side at 200%: at (3100, 200) the overlay is 2200 pixels wide, 740 on the left display and 1460 on
        // the right one. With the bare logical width (1100) the right display would seem to hold only 360.
        let d = [
            display_in_desktop((0.0, 0.0, 3840.0, 2160.0), (0.0, 0.0, 3840.0, 2080.0), 2.0, false),
            display_in_desktop((3840.0, 0.0, 3840.0, 2160.0), (3840.0, 0.0, 3840.0, 2080.0), 2.0, false),
        ];
        assert_eq!(fit_on_screen((3100.0, 200.0), OVERLAY, &d), Some((3840.0, 200.0)));
    }

    #[test]
    fn overlay_is_measured_at_the_scale_of_the_display_it_goes_to() {
        let d = primary_200_secondary_100();
        // Saved on the 100% display, restored while the overlay starts on the 200% one (2200x440 there).
        // At 100% it is 1100x220, so the spot is valid and must not move.
        assert_eq!(fit_on_screen((4500.0, 700.0), OVERLAY, &d), Some((4500.0, 700.0)));
        // The other way round: on the 200% display the overlay is 2200x440, so it is pulled up to fit.
        assert_eq!(fit_on_screen((1000.0, 1800.0), OVERLAY, &d), Some((1000.0, 1640.0)));
    }

    #[test]
    fn reset_centers_with_the_size_on_the_primary_display() {
        let d = primary_200_secondary_100();
        assert_eq!(centered(OVERLAY, &d[0]), (820.0, 820.0));
        assert_eq!(centered(OVERLAY, &d[1]), (4250.0, 410.0));
    }

    #[test]
    fn macos_displays_are_in_points() {
        let mac = display_in_desktop((0.0, 0.0, 3456.0, 2234.0), (0.0, 66.0, 3456.0, 2006.0), 2.0, true);
        assert_eq!((mac.bounds, mac.work_area), ((0.0, 0.0, 1728.0, 1117.0), (0.0, 33.0, 1728.0, 1003.0)));
    }

    #[test]
    fn overlay_on_no_display_is_not_placed() {
        assert_eq!(fit(-50000.0, -50000.0, &[HD]), None);
        assert_eq!(fit(2500.0, 100.0, &[HD]), None, "the display it was on was unplugged");
    }

    #[test]
    fn overlay_larger_than_the_work_area_keeps_its_top_left_on_screen() {
        assert_eq!(fit(100.0, 100.0, &[whole((0.0, 0.0, 800.0, 600.0))]), Some((0.0, 100.0)));
    }

    #[test]
    fn centered_on_a_work_area() {
        assert_eq!(centered(OVERLAY, &whole((0.0, 25.0, 1920.0, 1055.0))), (410.0, 442.5));
    }

    #[test]
    fn saved_position_reads_desktop_and_earlier_physical_files() {
        assert!(matches!(serde_json::from_str::<SavedPosition>(r#"{"x":200.5,"y":600}"#), Ok(SavedPosition::Desktop { x, y, width: None, height: None }) if x == 200.5 && y == 600.0));
        assert!(matches!(
            serde_json::from_str::<SavedPosition>(r#"{"x":200.5,"y":600,"width":900,"height":300.5}"#),
            Ok(SavedPosition::Desktop { width: Some(w), height: Some(h), .. }) if w == 900.0 && h == 300.5
        ));
        // A position saved without a size is written as before, so an older version still reads the file.
        assert_eq!(serde_json::to_string(&SavedPosition::Desktop { x: 1.0, y: 2.0, width: None, height: None }).unwrap(), r#"{"x":1.0,"y":2.0}"#);
        assert!(matches!(serde_json::from_str::<SavedPosition>("[400, 1200]"), Ok(SavedPosition::Physical(400, 1200))));
        assert!(serde_json::from_str::<SavedPosition>("garbage").is_err());
    }

    #[test]
    fn only_a_usable_saved_size_is_applied() {
        assert_eq!(usable_size(Some(900.0), Some(300.0)), Some((900.0, 300.0)));
        assert_eq!(usable_size(Some(900.0), None), None);
        // A minimized or collapsed window must not come back as a sliver.
        assert_eq!(usable_size(Some(0.0), Some(0.0)), None);
        assert_eq!(usable_size(Some(900.0), Some(10.0)), None);
        assert_eq!(usable_size(Some(f64::NAN), Some(300.0)), None);
    }

    #[test]
    fn legacy_settings_carry_a_cpu_choice_over_and_leave_the_rest_auto() {
        // An older settings.json where the user turned the ASR GPU off and set the translator to
        // 0 layers; both meant "run this model on the CPU" and must survive the upgrade.
        let mut cpu: Settings = serde_json::from_str(r#"{"whisper_gpu": false, "gpu_layers": 0}"#).unwrap();
        cpu.migrate();
        assert_eq!((cpu.asr_device, cpu.translator_device), (Device::Cpu, Device::Cpu));
        assert!(cpu.whisper_gpu.is_none() && cpu.gpu_layers.is_none(), "the legacy fields are cleared after migrating");

        // A file that kept the old defaults (GPU on, every layer) behaved exactly like Auto.
        let mut defaults: Settings = serde_json::from_str(r#"{"whisper_gpu": true, "gpu_layers": 999}"#).unwrap();
        defaults.migrate();
        assert_eq!((defaults.asr_device, defaults.translator_device), (Device::Auto, Device::Auto));

        // A file from this build has neither legacy key; migrating must not touch its choices.
        let mut fresh: Settings = serde_json::from_str(r#"{"asr_device": "gpu", "translator_device": "cpu"}"#).unwrap();
        fresh.migrate();
        assert_eq!((fresh.asr_device, fresh.translator_device), (Device::Gpu, Device::Cpu));
    }

    #[test]
    fn vad_settings_keep_the_current_defaults_and_restore_a_saved_combination() {
        let defaults: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(defaults.vad, VadSettings { silence_ms: 350, threshold_percent: 50, ..VadSettings::default() });
        assert!(!defaults.session.recover_short_turns);
        let mut settings: Settings = serde_json::from_str(r#"{"vad":{"silence_ms":450,"threshold_percent":45}}"#).unwrap();
        settings.vad.normalize();
        let loaded: Settings = serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        let endpoint = loaded.vad.endpoint();
        assert_eq!(endpoint.silence_ms, 450);
        assert_eq!(endpoint.threshold, 0.45);
        assert_eq!(endpoint.pre_roll_ms, EndpointConfig::default().pre_roll_ms);
        assert_eq!(endpoint.max_ms, EndpointConfig::default().max_ms);
        assert_eq!(endpoint.partial_every_ms, EndpointConfig::default().partial_every_ms);

        let mut invalid: Settings = serde_json::from_str(r#"{"vad":{"silence_ms":42,"threshold_percent":40}}"#).unwrap();
        invalid.vad.normalize();
        assert_eq!(invalid.vad, VadSettings { silence_ms: 350, threshold_percent: 40, ..VadSettings::default() });
    }

    #[test]
    fn vad_presets_apply_supported_endpoint_settings() {
        for (_, preset) in VAD_PRESETS {
            let mut normalized = *preset;
            normalized.normalize();
            assert_eq!(*preset, normalized);
        }
        assert_eq!(ANIME, VadSettings { preset_id: Some(VadPreset::Anime), ..VadSettings::default() });
        let fast = FAST.endpoint();
        assert_eq!((fast.silence_ms, fast.threshold, fast.min_speech_ms, fast.max_ms), (300, 0.55, 120, 10_000));
        assert_eq!((fast.pre_roll_ms, fast.post_roll_ms, fast.batch_frames), (150, 150, 2));
        let action = VAD_PRESETS[2].1.endpoint();
        assert_eq!((action.silence_ms, action.threshold, action.pre_roll_ms, action.post_roll_ms), (350, 0.70, 180, 180));
    }

    #[test]
    fn fire_scenes_upgrade_only_exact_named_values() {
        let reg = Registry::parse(include_str!("../../models.json")).unwrap();
        let mut selection = reg.defaults(Tier::High).unwrap();
        selection.vad = firered::ID.into();
        for (id, old) in VAD_PRESETS {
            let mut s = Settings { selection: Some(selection.clone()), vad: *old, ..Settings::default() };
            let expected = FIRE_PRESETS.iter().find(|(name, _)| name == id).unwrap().1;
            for _ in 0..2 {
                s.migrate();
                s.vad.normalize();
                assert_eq!(s.vad, expected);
                assert_eq!(s.selection.as_ref(), Some(&selection));
            }
            for custom in [VadSettings { preset_id: None, ..*old }, VadSettings { silence_ms: 450, ..*old }] {
                s.vad = custom;
                s.migrate();
                s.vad.normalize();
                assert_eq!(s.vad, VadSettings { preset_id: None, ..custom });
            }
        }
        let endpoints: Vec<_> = FIRE_PRESETS.iter().map(|(_, p)| {
            let e = p.endpoint();
            (e.silence_ms, e.min_speech_ms, e.batch_frames)
        }).collect();
        assert_eq!(endpoints, [(350, 96, 4), (350, 96, 1), (350, 150, 2)]);
        let action = FIRE_PRESETS[2].1.endpoint();
        assert_eq!((action.threshold, action.pre_roll_ms, action.post_roll_ms, action.max_ms), (0.65, 180, 180, 10_000));
    }

    #[test]
    fn previous_vad_presets_upgrade_without_changing_custom_values_or_recovery() {
        let default = VadSettings::default();
        let previous_default = VadSettings { silence_ms: 600, ..default };
        let previous_anime = VadSettings { silence_ms: 220, ..ANIME };
        let previous_fast = VadSettings { silence_ms: 220, ..FAST };
        let custom = VadSettings { threshold_percent: 45, preset_id: None, ..previous_default };
        for (vad, recover, expected) in [
            (previous_default, false, default),
            (previous_anime, true, ANIME),
            (previous_fast, false, FAST),
            (previous_fast, true, FAST),
            (previous_default, true, previous_default),
            (previous_anime, false, VadSettings { preset_id: None, ..previous_anime }),
            (custom, false, custom),
        ] {
            let mut saved = Settings { vad, ..Settings::default() };
            saved.session.recover_short_turns = recover;
            for _ in 0..2 {
                saved.migrate();
                saved.vad.normalize();
                assert_eq!(saved.vad, expected);
                assert_eq!(saved.session.recover_short_turns, recover);
            }
        }
    }

    #[test]
    fn legacy_anime_presets_keep_their_values_as_custom_settings() {
        for min_speech_ms in [120, 150] {
            let mut saved = Settings {
                vad: VadSettings { silence_ms: 350, min_speech_ms, preset_id: Some(VadPreset::Anime), ..FAST },
                ..Settings::default()
            };
            let previous = saved.vad;
            saved.migrate();
            saved.vad.normalize();
            assert_eq!(saved.vad, VadSettings { preset_id: None, ..previous });
            assert!(!saved.session.recover_short_turns);
        }
    }

    #[test]
    fn removed_quiet_preset_loads_as_custom() {
        let mut settings: Settings = serde_json::from_str(
            r#"{"vad":{"preset_id":"quiet","silence_ms":350,"threshold_percent":55,"min_speech_ms":120,"pad_ms":200,"max_speech_s":10,"batch_frames":2}}"#
        ).unwrap();
        settings.migrate();
        settings.vad.normalize();
        assert_eq!(settings.vad, VadSettings { silence_ms: 350, preset_id: None, pad_ms: Some(200), ..FAST });
    }

    #[test]
    fn migration_replaces_removed_minimum_and_preserves_the_named_preset() {
        let mut legacy: VadSettings = serde_json::from_str(r#"{"min_speech_ms":160}"#).unwrap();
        legacy.normalize();
        assert_eq!(legacy.min_speech_ms, 150);

        let fast = VAD_PRESETS[1].1;
        let mut previous: Settings = serde_json::from_str(
            r#"{"vad":{"preset_id":"fast","silence_ms":350,"threshold_percent":55,"min_speech_ms":150,"pad_ms":150,"max_speech_s":10,"batch_frames":2}}"#
        ).unwrap();
        let mut custom = previous.clone();
        custom.vad.preset_id = None;
        custom.migrate();
        assert_eq!((custom.vad.silence_ms, custom.vad.min_speech_ms), (350, 150));
        previous.migrate();
        previous.vad.normalize();
        assert_eq!(previous.vad, fast);

        let mut saved: VadSettings = serde_json::from_str(&serde_json::to_string(&fast).unwrap()).unwrap();
        saved.normalize();
        assert_eq!(saved.preset_id, Some(VadPreset::Fast));
        saved.min_speech_ms = 175;
        saved.threshold_percent = 75;
        saved.normalize();
        assert_eq!((saved.min_speech_ms, saved.threshold_percent, saved.preset_id), (175, 75, None));
    }

    #[test]
    fn saved_settings_write_the_device_choices_and_drop_the_legacy_keys() {
        // The legacy fields only ever parse: a save must not bring them back, or the UI would keep
        // showing (and migrating) settings that no longer exist.
        let mut s = Settings { asr_device: Device::Gpu, translator_device: Device::Cpu, ..Settings::default() };
        s.whisper_gpu = Some(false);
        s.gpu_layers = Some(0);
        let j = serde_json::to_value(&s).unwrap();
        assert_eq!(j["asr_device"], "gpu");
        assert_eq!(j["translator_device"], "cpu");
        assert!(j.get("whisper_gpu").is_none() && j.get("gpu_layers").is_none());

        // Untouched settings are Auto for both, which is today's behaviour: GPU when one was found.
        let defaults = serde_json::to_value(Settings::default()).unwrap();
        assert_eq!(defaults["asr_device"], "auto");
        assert_eq!(defaults["translator_device"], "auto");
    }
}

#[cfg(test)]
mod playback_contract;
