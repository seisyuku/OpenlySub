//! Produce a suggestion only. Edits belong to the review workspace.
use super::*;
use openlysub_core::session::{has_words, Transcript};
use std::ops::Range;

#[derive(Serialize)]
pub(super) struct Suggestion {
    source: String,
    translation: String,
}

fn selected(t: &Transcript, span: Range<usize>) -> Option<&str> {
    let words = &t.word_starts;
    if words.windows(2).any(|w| w[0].0 > w[1].0 || w[0].1 > w[1].1) { return None; }
    let &(start, _) = words.iter().find(|(_, at)| span.contains(at))?;
    let end = words.iter().find(|(_, at)| *at >= span.end).map_or(t.text.len(), |w| w.0);
    t.text.get(start..end).map(str::trim).filter(|s| has_words(s))
}

fn suggest(asr: &mut dyn Asr, mt: &mut dyn Translator, cfg: SessionConfig,
           mut entry: Entry, pcm: &[f32], span: Range<usize>) -> Result<Suggestion, String> {
    let lang = Some(entry.lang.as_str());
    let t = asr.transcribe(pcm, lang, "")?;
    // Without usable timing never offer the entire context as one subtitle.
    let source = match selected(&t, span.clone()) {
        Some(text) => text.to_owned(),
        None if span == (0..pcm.len()) => t.text.trim().to_owned(),
        None => asr.transcribe(&pcm[span], lang, "")?.text.trim().to_owned(),
    };
    if !has_words(&source) { return Err("E_REVIEW_EMPTY".into()); }
    entry.source = source;
    let result = Session::translate_recording(cfg, &[entry], mt, |_, _| {})?
        .pop().ok_or("E_REVIEW_EMPTY")?;
    Ok(Suggestion { source: result.source, translation: result.translation })
}

#[tauri::command]
pub(super) async fn recheck_caption(app: AppHandle, session_id: u64, revision: usize, index: usize)
    -> Result<Suggestion, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if !terms_accepted(&app) { return Err("terms not accepted".into()); }
        let st = app.state::<App>();
        let _lease = Maintenance::begin(&st.running)?;
        let (entry, (pcm, span)) = {
            let h = st.history.lock().unwrap();
            let row = h.review(session_id, Some(revision))?.get(index).ok_or("E_REVIEW_INVALID")?;
            let audio = h.recording.as_ref().and_then(|r| r.review_clip(index)).ok_or("E_REVIEW_AUDIO_MISSING")?;
            (row.clone(), audio)
        };
        let settings = st.settings.lock().unwrap().clone();
        ensure_engines(&app, &st, &settings)?;
        let result = {
            let mut lock = st.engines.lock().unwrap();
            let engine = lock.as_mut().ok_or("models not loaded")?;
            suggest(&mut engine.asr, &mut engine.mt, settings.session, entry, &pcm, span)?
        };
        let h = st.history.lock().unwrap();
        h.review(session_id, Some(revision))?;
        if h.recording.is_none() { return Err("E_REVIEW_AUDIO_MISSING".into()); }
        Ok(result)
    }).await.map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn isolate_selected_words() {
        let mut t = Transcript { text: "前中後".into(), lang: "ja".into(), word_starts: vec![(0,0),(3,10),(6,20)], word_ends: vec![] };
        assert_eq!(selected(&t, 10..20), Some("中"));
        assert_eq!(selected(&t, 11..20), None);
        t.word_starts[1].0 = 4;
        assert_eq!(selected(&t, 10..20), None);
    }

    #[test]
    #[ignore = "local replay fixtures and GPU models"]
    fn qa_review_recognition() {
        let root = PathBuf::from(std::env::var_os("OPENLYSUB_SMOKE_ROOT").unwrap());
        let reg = Registry::parse(include_str!("../../models.json")).unwrap();
        let path = |id: &str| root.join(&reg.get(id).unwrap().file);
        let mut mt = engine::Plamo::load(&path("plamo-3-translate-8b-q4_k_m"),999,8).unwrap();
        let cfg = SessionConfig {source_lang: Some("ja".into()),target_lang:"zh-hant".into(),senshi_correction:true,
            glossary:serde_json::from_slice(&std::fs::read("terms.json").unwrap()).unwrap(),..Default::default()};
        for id in speech_asr::SUPPORTED_ASR {
            let mut asr = Recognition::load(id,&path(id),&path("silero-vad-v6.2.0"),true,8).unwrap();
            for line in std::fs::read_to_string("normal.jsonl").unwrap().lines() {
                let r:serde_json::Value = serde_json::from_str(line).unwrap();
                let Some(name @ ("noise"|"long"|"meal")) = r["done"].as_str() else {continue};
                let entries: Vec<Entry> = serde_json::from_value(r["entries"].clone()).unwrap();
                let bytes = std::fs::read(format!("pcm/{name}.pcm")).unwrap();
                let pcm:Vec<_>=bytes.chunks_exact(2).map(|b|i16::from_le_bytes([b[0],b[1]]) as f32/32768.).collect();
                let mut rec = ReviewRecording::default();
                rec.append(&pcm);
                let (i,e)=entries.iter().enumerate().max_by_key(|(_,e)|e.end_ms-e.start_ms).unwrap();
                let [a,b]=e.srt_audio_ms.unwrap_or([e.start_ms,e.end_ms]);
                rec.add_spans([(i,a as usize*16..(b as usize*16).min(pcm.len()))]);
                let original=rec.wav(i).unwrap();
                let (clip,span)=rec.review_clip(i).unwrap();
                let v=suggest(&mut asr,&mut mt,cfg.clone(),e.clone(),&clip,span).unwrap();
                assert!(has_words(&v.source)&&has_words(&v.translation));
                assert_eq!(rec.wav(i).unwrap(),original);
                println!("CHECK {id} {name} {} {} {}",e.source.chars().count(),v.source.chars().count(),v.translation.chars().count());
            }
        }
    }
}
