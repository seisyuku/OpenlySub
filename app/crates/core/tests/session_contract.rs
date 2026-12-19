//! Fixed capture clock and rendezvous points. No wall-clock sleeps or model files.
use openlysub_core::{
    endpoint::{EndpointConfig, Endpointer, Energy, RATE},
    export, pfml::TranslateRequest, review_audio::ReviewRecording,
    session::{Asr, Caption, Session, SessionConfig, Stage, Transcript, Translator},
};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

struct Gate(Sender<&'static str>, Receiver<()>);
impl Gate {
    fn enter(&self, name: &'static str) {
        self.0.send(name).unwrap();
        self.1.recv_timeout(Duration::from_secs(5)).unwrap();
    }
}

impl Asr for Gate {
    fn transcribe(&mut self, pcm: &[f32], lang: Option<&str>, _: &str) -> Result<Transcript, String> {
        self.enter("asr");
        assert_eq!(lang, Some("ja"));
        assert!(!pcm.is_empty());
        Ok(Transcript { text: "まだです。".into(), lang: "ja".into(), word_starts: vec![], word_ends: vec![] })
    }
}

impl Translator for Gate {
    fn translate(&mut self, req: &TranslateRequest, piece: &mut dyn FnMut(&str)) -> Result<String, String> {
        self.enter(if req.history.is_empty() { "mt-first" } else { "mt-context" });
        assert_eq!(req.target_lang, "zh-hant");
        if !req.history.is_empty() {
            assert_eq!(req.history, &[("まだです。".to_string(), "還沒。".to_string())]);
        }
        piece("還沒。");
        Ok("還沒。".into())
    }
}

fn replay() -> String {
    let (tx, rx) = mpsc::channel();
    let gate = || {
        let (go, wait) = mpsc::channel();
        (Gate(tx.clone(), wait), go)
    };
    let (mut asr, allow_asr) = gate();
    let (mut mt, allow_mt) = gate();
    let job = std::thread::spawn(move || {
        let mut s = Session::new(SessionConfig {
            source_lang: Some("ja".into()), target_lang: "zh-hant".into(), ..Default::default()
        });
        s.retain_review_audio();
        let mut audio = ReviewRecording::default();
        let mut ep = Endpointer::new(EndpointConfig::default());
        let mut captions = Vec::new();
        for v in [0.5, 0., 0.5, 0.] {
            let pcm = vec![v; if v == 0. { 24 * 512 } else { 16 * 512 }];
            audio.append(&pcm);
            s.tick(pcm.len());
            let mut events = Vec::new();
            ep.push(&pcm, &mut Energy(0.2), &mut events).unwrap();
            for e in events {
                s.handle(e, &mut asr, &mut mt, &mut |c: Caption| captions.push(c)).unwrap();
            }
        }
        let finals: Vec<_> = captions.iter().filter(|c| c.stage == Stage::Final).map(|c| c.id).collect();
        assert_eq!(finals, [0, 1]);
        let spans = s.take_review_audio();
        assert_eq!(spans, [(0, 0..8192), (1, 20480 - RATE / 5..28672)]);
        audio.add_spans(spans);
        assert_eq!(audio.playable().len(), 2);
        let srt = export::to_srt(&s.entries, true);
        assert_eq!(srt, export::reviewed_srt(&s.entries, &[], true).unwrap());
        serde_json::to_string(&(captions, s.entries, srt)).unwrap()
    });
    for expected in ["asr", "mt-first", "asr", "mt-context"] {
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), expected);
        (if expected == "asr" { &allow_asr } else { &allow_mt }).send(()).unwrap();
    }
    job.join().unwrap()
}

#[test]
fn two_turn_capture_contract() {
    let trace = replay();
    assert_eq!(trace, replay());
    println!("TRACE {trace}");
}
