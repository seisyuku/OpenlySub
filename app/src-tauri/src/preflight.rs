//! Checks before replacing cached engines. No downloads or device probes.
use super::{download, firered, speech_asr, EngineConfig, HardwareCache, Kind, Registry, Selection};
use std::path::Path;

fn haas(id: &str) -> bool {
    matches!(id, speech_asr::HAAS | speech_asr::HAAS_F16)
}

pub fn source(asr: &str, language: Option<&str>) -> Result<(), String> {
    if haas(asr) && !matches!(language, None | Some("ja")) {
        return Err("E_HAAS_SOURCE".into());
    }
    Ok(())
}

pub fn engines(reg: &Registry, mut ids: Selection) -> Result<Selection, String> {
    if !speech_asr::SUPPORTED_ASR.contains(&ids.asr.as_str()) {
        return Err(format!("unsupported ASR {}", ids.asr));
    }
    for (id, kind) in [(&ids.asr, Kind::Asr), (&ids.translator, Kind::Translator), (&ids.vad, Kind::Vad)] {
        if !reg.get(id).is_some_and(|m| m.kind == kind) {
            return Err(format!("unknown or incompatible {kind:?} model {id}"));
        }
    }
    // FireRed is a per-session choice. Whisper and the fallback need Silero.
    if ids.vad == firered::ID {
        if !reg.get(firered::SILERO).is_some_and(|m| m.kind == Kind::Vad) {
            return Err("FireRed requires Silero for fallback".into());
        }
        ids.vad = firered::SILERO.into();
    }
    Ok(ids)
}

pub fn check_vad(path: &Path, model: &openlysub_core::registry::ModelDef) -> Result<(), String> {
    // FireRed checks its own pinned bytes on open. Bound the work for custom registries.
    if model.size <= 8 * 1024 * 1024 && model.sha256.len() == 64
        && !download::verified(path, model.size, &model.sha256.to_ascii_lowercase())? {
        return Err(format!("E_VAD_CHECKSUM|{}", model.id));
    }
    Ok(())
}

pub fn advise(cfg: &EngineConfig, cache: Option<&HardwareCache>) {
    #[cfg(windows)]
    if let Ok(exe) = std::env::current_exe() {
        // Local package layout only. Developers may resolve DLLs through PATH.
        let check = |name: &str| {
            if !exe.with_file_name(name).metadata().is_ok_and(|m| m.is_file() && m.len() > 0) {
                log::warn!("Missing or empty local runtime component: {name}");
            }
        };
        check("llama.dll");
        if cfg!(feature = "vulkan") && (cfg.asr_gpu || cfg.gpu_layers > 0) {
            check("ggml-vulkan.dll");
        }
        if haas(&cfg.ids.asr) {
            check("speech-runtime/speech.exe");
            check("speech-runtime/speech.dll");
        }
    }
    if !cfg.asr_gpu && cfg.gpu_layers == 0 { return; }
    let Some(cache) = cache else { return };
    let Some(gpu) = &cache.hardware.gpu else {
        log::warn!("GPU requested but none detected in last hardware check");
        return;
    };
    // Weight bytes are a rough lower estimate. Never override a device choice.
    let asr = if cfg.asr_gpu { cfg.files[0].2 } else { 0 };
    let mt = if cfg.gpu_layers > 0 { cfg.files[1].2 } else { 0 };
    if !gpu.unified && asr.saturating_add(mt) > gpu.vram_mb.saturating_mul(1024 * 1024) {
        log::warn!("Selected model files exceed cached VRAM capacity ({} MiB)", gpu.vram_mb);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preflight_matrix_preserves_outer_choice() {
        let mut reg = Registry::parse(include_str!("../../models.json")).unwrap();
        let mut ids = reg.defaults(super::super::Tier::Mid).unwrap();
        for asr in speech_asr::SUPPORTED_ASR {
            ids.asr = asr.into();
            for vad in [firered::ID, firered::SILERO] {
                ids.vad = vad.into();
                assert_eq!(engines(&reg, ids.clone()).unwrap().vad, firered::SILERO);
                assert_eq!(ids.vad, vad);
            }
            assert!(source(asr, None).is_ok() && source(asr, Some("ja")).is_ok());
            assert_eq!(source(asr, Some("en")).is_err(), haas(asr));
        }
        let invalid = |x| assert!(engines(&reg, x).is_err());
        invalid(Selection { asr: "unknown".into(), ..ids.clone() });
        invalid(Selection { vad: ids.translator.clone(), ..ids.clone() });
        invalid(Selection { translator: ids.asr.clone(), ..ids.clone() });
        ids.vad = firered::ID.into();
        reg.models.retain(|m| m.id != firered::SILERO);
        assert!(engines(&reg, ids).is_err());
    }
}
