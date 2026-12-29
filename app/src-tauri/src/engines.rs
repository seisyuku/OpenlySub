//! Model loading, cache identity and CPU fallback.
use super::*;

/// The model files and device settings the loaded engines were requested with. Kept next to them
/// so a settings change reloads the models, and stored as *requested* even when a GPU load fell
/// back to the CPU: recomputing it from what actually loaded would retry a broken or missing GPU
/// on every launch.
#[derive(PartialEq, Eq)]
pub(super) struct EngineConfig {
    pub(super) files: Vec<(String, String, u64, std::time::SystemTime)>,
    pub(super) ids: Selection,
    pub(super) models_dir: PathBuf,
    pub(super) asr_gpu: bool,
    pub(super) gpu_layers: u32,
}

impl EngineConfig {
    pub(super) fn translation_key(&self) -> impl serde::Serialize + '_ {
        // ensure_engines records ASR, translator and VAD in that order.
        (&self.ids.translator, &self.files[1])
    }
}

pub(super) struct Engines {
    effective: (bool, u32),
    pub(super) cfg: EngineConfig,
    pub(super) asr: Recognition,
    pub(super) vad_path: PathBuf,
    pub(super) mt: engine::Plamo,
}

pub(super) enum Recognition {
    Whisper(engine::Whisper),
    Speech(speech_asr::Speech),
}

impl Recognition {
    pub(super) fn load(id: &str, model: &std::path::Path, vad: &std::path::Path, gpu: bool, threads: usize) -> Result<Self, String> {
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

pub(super) fn ensure_engines(app: &AppHandle, st: &App, s: &Settings) -> Result<(), String> {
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

pub(super) fn with_cpu_retry<T>(gpu: bool, layers: u32, load: impl Fn(bool, u32) -> Result<T, String>) -> Result<T, String> {
    match load(gpu, layers) {
        Ok(engines) => Ok(engines),
        Err(gpu_err) if gpu || layers > 0 => {
            log::error!("loading the models with the GPU failed ({gpu_err}); retrying on the CPU");
            load(false, 0).map_err(|cpu_err| format!("GPU load failed ({gpu_err}), and the CPU retry failed too ({cpu_err})"))
        }
        Err(err) => Err(err),
    }
}
