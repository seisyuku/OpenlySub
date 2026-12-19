//! Optional local comparison. Never print real dialogue or paths to the test log.
use super::*;
use openlysub_core::endpoint::RATE;
use openlysub_core::gap_audio::GapAudio;

#[test]
#[ignore = "requires local PCM fixtures, Vulkan and models"]
fn offline_playback() {
    let root = PathBuf::from(std::env::var_os("OPENLYSUB_SMOKE_ROOT").unwrap());
    let reg = Registry::parse(include_str!("../../models.json")).unwrap();
    let path = |id: &str| root.join(&reg.get(id).unwrap().file);
    let vad_path = path("silero-vad-v6.2.0");
    let defaults = Settings::default();
    assert!(!defaults.diarize && !defaults.session.recover_short_turns);
    assert_eq!([defaults.vad.silence_ms, ANIME.silence_ms, FAST.silence_ms], [350, 350, 300]);
    let mut mt = engine::Plamo::load(&path("plamo-3-translate-8b-q4_k_m"), 999, 8).unwrap();
    for (name, id, preset, recover) in [
        ("short", speech_asr::WHISPER, defaults.vad, false),
        ("animation", speech_asr::WHISPER, ANIME, true),
        ("long", speech_asr::HAAS_F16, FAST, false),
    ] {
        let mut asr = Recognition::load(id, &path(id), &vad_path, true, 8).unwrap();
        let mut vad = engine::Silero::load(vad_path.to_str().unwrap()).unwrap();
        let cfg = preset.endpoint();
        let mut ep = Endpointer::new(cfg);
        let mut gaps = GapAudio::new(cfg.max_ms, cfg.threshold);
        let mut s = Session::new(SessionConfig {
            source_lang: Some("ja".into()), target_lang: "zh-hant".into(),
            recover_short_turns: recover, ..Default::default()
        });
        s.retain_review_audio();
        let data = std::fs::read(root.join(format!("{name}.pcm"))).unwrap();
        let mut pcm: Vec<_> = data.chunks_exact(2)
            .map(|x| i16::from_le_bytes([x[0], x[1]]) as f32 / 32768.).collect();
        pcm.resize(pcm.len() + RATE, 0.);
        let started = Instant::now();
        let mut events = Vec::new();
        let mut finals = Vec::new();
        let mut pos = 0;
        let mut seen = 0;
        for chunk in pcm.chunks(160) {
            pos += chunk.len();
            gaps.push(chunk);
            ep.commit(s.committed());
            ep.push_with_scores(chunk, &mut vad, &mut events, |scores| gaps.push_scores(scores)).unwrap();
            for ev in events.drain(..) {
                s.tick(pos - seen);
                seen = pos;
                let mut emit = |c: Caption| {
                    if c.stage == openlysub_core::session::Stage::Final {
                        assert!(c.speaker.is_none());
                        finals.push((c.id, pos, started.elapsed().as_millis()));
                    }
                };
                if recover {
                    if let Some(gap) = gaps.between(&ev) {
                        s.recover_gap(&gap, &mut asr, &mut mt, &mut emit).unwrap();
                    }
                }
                s.handle(ev, &mut asr, &mut mt, &mut emit).unwrap();
            }
        }
        assert!(!finals.is_empty());
        assert_eq!(finals.len(), s.entries.len());
        let spans = s.take_review_audio();
        assert_eq!(spans.len(), finals.len());
        let srt = export::to_srt(&s.entries, true);
        assert_eq!(srt, export::reviewed_srt(&s.entries, &[], true).unwrap());
        // Output stays in the caller's private fixture directory.
        std::fs::write(root.join(format!("{name}.srt")), srt).unwrap();
        println!("PLAY {name} {}", serde_json::json!({"finals":finals,"ranges":spans}));
    }
}
