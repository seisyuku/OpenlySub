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
    // Optional extended run keeps a single VAD, session, history and engine pair.
    // Feed blocks directly, so input duration is independent of processing time.
    let soak = std::env::var_os("OPENLYSUB_SOAK").is_some();
    let cases = [
        ("short", speech_asr::WHISPER, defaults.vad, false),
        ("animation", speech_asr::WHISPER, ANIME, true),
        ("long", speech_asr::HAAS_F16, FAST, false),
    ];
    for (name, id, preset, recover) in cases {
        if soak && name != "long" { continue; }
        let mut asr = Recognition::load(id, &path(id), &vad_path, true, 8).unwrap();
        let variants: &[(bool, bool)] = if name == "animation" && cfg!(feature = "diarize") {
            &[(true, false), (false, false), (false, true), (true, true)]
        } else {
            &[(recover, false)]
        };
        for &(recover, speakers) in variants {
            let mut vad = engine::Silero::load(vad_path.to_str().unwrap()).unwrap();
            let cfg = preset.endpoint();
            let mut ep = Endpointer::new(cfg);
            let mut gaps = GapAudio::new(cfg.max_ms, cfg.threshold);
            let mut s = Session::new(SessionConfig {
                source_lang: Some("ja".into()), target_lang: "zh-hant".into(),
                recover_short_turns: recover, ..Default::default()
            });
            #[cfg(feature = "diarize")]
            if speakers {
                let bundled = std::env::current_exe().unwrap().parent().unwrap().join("speaker-models");
                let model = |kind| bundled.join(&reg.models.iter().find(|m| m.kind == kind).unwrap().file);
                s.embedder = Some(Box::new(engine::Voice::load(&model(Kind::Speaker), 2).unwrap()));
                s.segmenter = Some(Box::new(engine::Segmentation::load(&model(Kind::Segmentation), 2).unwrap()));
                s.speaker_commit = true;
            }
            s.retain_review_audio();
            let archive = Arc::new(Mutex::new(Archive::new(1, true)));
            let writer = archive.clone();
            s.on_commit(move |entry, span| writer.lock().unwrap().commit(1, entry, span));
            let data = std::fs::read(root.join(format!("{name}.pcm"))).unwrap();
            let mut pcm: Vec<_> = data.chunks_exact(2)
                .map(|x| i16::from_le_bytes([x[0], x[1]]) as f32 / 32768.).collect();
            if soak {
                assert!(!pcm.is_empty());
                pcm = pcm.repeat((RATE * 1800).div_ceil(pcm.len()));
            }
            pcm.resize(pcm.len() + RATE, 0.);
            let started = Instant::now();
            let mut events = Vec::new();
            let mut finals = Vec::new();
            let mut labelled = 0;
            let mut score_count = 0;
            let mut candidates = 0;
            let mut pos = 0;
            let mut seen = 0;
            let mut minute = 1;
            for chunk in pcm.chunks(160) {
                archive.lock().unwrap().recording.as_mut().unwrap().append(chunk);
                pos += chunk.len();
                if soak && pos >= minute * 60 * RATE {
                    println!("SOAK {minute} samples={pos} finals={} elapsed_ms={}", finals.len(), started.elapsed().as_millis());
                    minute += 1;
                }
                gaps.push(chunk);
                ep.commit(s.committed());
                ep.push_with_scores(chunk, &mut vad, &mut events, |scores| {
                    score_count += scores.len();
                    gaps.push_scores(scores);
                }).unwrap();
                for ev in events.drain(..) {
                    s.tick(pos - seen);
                    seen = pos;
                    let mut emit = |c: Caption| {
                        if c.stage == openlysub_core::session::Stage::Final {
                            if c.speaker.is_some() {
                                assert!(speakers);
                                labelled += 1;
                            }
                            let snapshot = archive.lock().unwrap().snapshot(true);
                            assert_eq!(snapshot.revision, c.id as usize + 1);
                            assert_eq!(snapshot.playable.last(), Some(&(c.id as usize)));
                            assert_eq!(snapshot.entries.last().unwrap().translation, c.translation);
                            finals.push((c.id, pos, started.elapsed().as_millis()));
                        }
                    };
                    if recover {
                        if let Some(gap) = gaps.between(&ev) {
                            candidates += 1;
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
            let archived = archive.lock().unwrap().snapshot(true);
            assert_eq!(srt, export::to_srt(&archived.entries, true));
            assert_eq!(srt, export::reviewed_srt(&s.entries, &[], true).unwrap());
            let scored = score_count * openlysub_core::endpoint::FRAME;
            assert!(scored <= pos && pos - scored < cfg.batch_frames.max(1) * openlysub_core::endpoint::FRAME);
            println!("GROUP {name} recovery={recover} speakers={speakers} labels={labelled} scores={score_count} gaps={candidates} finals={} elapsed_ms={}", finals.len(), started.elapsed().as_millis());
            if speakers || (name == "animation" && !recover) { continue; }
            if soak {
                assert!(minute > 30);
                assert!(finals.windows(2).all(|w| w[1].0 == w[0].0 + 1 && w[1].1 >= w[0].1));
                continue;
            }
            // Output stays in the caller's private fixture directory.
            std::fs::write(root.join(format!("{name}.srt")), srt).unwrap();
            println!("PLAY {name} {}", serde_json::json!({"finals":finals,"ranges":spans}));
        }
    }
}

#[test]
fn stop_during_inference_joins_producer_before_completion() {
    let mut control = Lifecycle::default();
    let task = control.reserve().unwrap().unwrap();
    assert!(control.ready(&task));
    let (active, wait) = mpsc::channel();
    let (release, block) = mpsc::channel();
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| run_workers(&task, || {
            while !task.cancelled() { std::thread::yield_now(); }
            done.store(true, Ordering::Release);
            Ok(())
        }, move || {
            active.send(()).unwrap();
            block.recv_timeout(std::time::Duration::from_secs(3)).unwrap();
        }));
        wait.recv_timeout(std::time::Duration::from_secs(3)).unwrap();
        assert!(control.stop());
        assert!(control.active() && control.reserve().is_err());
        release.send(()).unwrap();
        worker.join().unwrap().unwrap();
        assert!(done.load(Ordering::Acquire));
        assert!(control.finish(&task, false));
    });
}

#[test]
fn producer_failure_and_panic_release_the_session() {
    for panic in [false, true] {
        let mut control = Lifecycle::default();
        let task = control.reserve().unwrap().unwrap();
        assert!(control.ready(&task));
        let (tx, rx) = mpsc::channel::<()>();
        let result = run_workers(&task, move || {
            drop(tx);
            if panic { panic!("simulated VAD panic"); }
            Err("capture disconnected".into())
        }, || assert!(rx.recv().is_err()));
        assert!(result.is_err() && task.cancelled());
        assert!(control.finish(&task, true));
        assert!(control.reserve().unwrap().is_some());
    }
}

#[test]
fn cancelled_batch_keeps_the_first_commit_and_rejects_stale_edits() {
    let entry = Entry { start_ms: 0, end_ms: 40, source: "test".into(), translation: "測試".into(),
        speaker: None, lang: "en".into(), srt_audio_ms: Some([0, 40]) };
    let mut archive = Archive::new(7, true);
    archive.recording.as_mut().unwrap().append(&[0.; 640]);
    let mut state = Lifecycle::default();
    let ticket = state.reserve().unwrap().unwrap();
    assert!(state.ready(&ticket));
    for _ in 0..2 {
        if ticket.cancelled() { break; }
        archive.commit(7, &entry, Some(0..640));
        assert!(state.stop());
    }
    assert!(state.finish(&ticket, false));
    archive.commit(6, &entry, None);
    archive.review_revision = Some(1);
    assert_eq!(archive.snapshot(true).playable, [0]);
    assert!(archive.review(7, Some(0)).is_err());
    assert!(archive.review(6, Some(1)).is_err());
    let rows = archive.review(7, Some(1)).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(export::to_srt(rows, true), export::reviewed_srt(rows, &[], true).unwrap());
    archive.recording = None;
    assert_eq!(archive.snapshot(true).playable.len(), 0);
    assert_eq!(archive.review(7, Some(1)).unwrap().len(), 1);
    assert!(Archive::new(8, false).review(7, Some(1)).is_err());
}

#[test]
fn caption_envelope_preserves_original_fields() {
    let c = Caption { id: 2, stage: openlysub_core::session::Stage::Final, lang: "ja".into(),
        source: "test".into(), translation: "測試".into(), speaker: None, color: None };
    let event = CaptionEvent { session_id: 5, caption_id: c.id, revision: 7, caption: c };
    let json = serde_json::to_value(event).unwrap();
    assert_eq!(json["id"], json["caption_id"]);
    assert_eq!(json["session_id"], 5);
    assert_eq!(json["revision"], 7);
    assert_eq!(json["stage"], "final");
    assert_eq!(serde_json::from_value::<Caption>(json).unwrap().id, 2);
}

#[test]
fn failed_replace_cleans_pending_file_and_preserves_destination() {
    let dir = std::env::temp_dir().join(format!("openlysub-export-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("output.srt");
    write_export(&path, "old").unwrap();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let _locked = std::fs::OpenOptions::new().read(true).share_mode(1).open(&path).unwrap();
        assert!(write_export(&path, "partial").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
    }
    write_export(&path, "complete").unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "complete");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn gpu_retry_is_explicit_and_cpu_is_not_retried() {
    use std::cell::Cell;
    let attempts = Cell::new(0);
    let result = with_cpu_retry(true, 999, |gpu, layers| {
        attempts.set(attempts.get() + 1);
        if gpu { Err("injected GPU load failure".into()) } else { Ok((gpu, layers)) }
    });
    assert_eq!(result.unwrap(), (false, 0));
    assert_eq!(attempts.get(), 2);
    let _ = with_cpu_retry(false, 0, |_, _| {
        attempts.set(attempts.get() + 1);
        Err::<(), _>("CPU".into())
    });
    assert_eq!(attempts.get(), 3);
}

#[test]
#[ignore = "requires a local GPU, Vulkan and four ASR models"]
fn gpu_devices() {
    struct DeviceLog;
    impl log::Log for DeviceLog {
        fn enabled(&self, _: &log::Metadata) -> bool { true }
        fn log(&self, r: &log::Record) {
            let s = r.args().to_string();
            if s.contains("device") || s.contains("loaded on") || s.contains("Vulkan") {
                println!("{s}");
            }
        }
        fn flush(&self) {}
    }
    log::set_logger(&DeviceLog).unwrap();
    log::set_max_level(log::LevelFilter::Info);
    let root = PathBuf::from(std::env::var_os("OPENLYSUB_SMOKE_ROOT").unwrap());
    let reg = Registry::parse(include_str!("../../models.json")).unwrap();
    let path = |id: &str| root.join(&reg.get(id).unwrap().file);
    let data = std::fs::read(root.join("short.pcm")).unwrap();
    let pcm: Vec<_> = data.chunks_exact(2).map(|x| i16::from_le_bytes([x[0],x[1]]) as f32 / 32768.).collect();
    for id in speech_asr::SUPPORTED_ASR {
        let mut asr = Recognition::load(id, &path(id), &path("silero-vad-v6.2.0"), true, 8).unwrap();
        let start = Instant::now();
        assert!(!asr.transcribe(&pcm, Some("ja"), "").unwrap().text.is_empty());
        println!("GPU {id} decode_ms={}", start.elapsed().as_millis());
        if let Recognition::Speech(worker) = &mut asr {
            worker.simulate_exit();
            assert!(worker.transcribe(&pcm, Some("ja"), "").is_err());
            assert!(!worker.transcribe(&pcm, Some("ja"), "").unwrap().text.is_empty());
            println!("worker recovered {id}");
        }
    }
}

#[test]
#[ignore]
fn review_live_replay(){
 use std::{fs,time::Duration,io::Write,sync::atomic::{AtomicUsize,Ordering}};
 use openlysub_core::{session::Transcript};
 use serde_json::json;

 use openlysub_core::{session::Translator,pfml::TranslateRequest};
 struct Meter<'a,T:?Sized>(&'a mut T, Instant, Vec<(u128,u128)>);
 impl Asr for Meter<'_,dyn Asr+'_>{
 fn transcribe(&mut self,x:&[f32],l:Option<&str>,p:&str)->Result<Transcript,String>{
 let t=self.1.elapsed().as_micros();
 let r=self.0.transcribe(x,l,p);
 self.2.push((t,self.1.elapsed().as_micros())); r
 }}
 impl Translator for Meter<'_,dyn Translator+'_>{
 fn completed(&self)->bool{self.0.completed()}
 fn translate(&mut self,x:&TranslateRequest,p:&mut dyn FnMut(&str))->Result<String,String>{
 let t=self.1.elapsed().as_micros();
 let r=self.0.translate(x,p);
 self.2.push((t,self.1.elapsed().as_micros())); r
 }}
 struct Empty;
 impl Asr for Empty{fn transcribe(&mut self,_:&[f32],_:Option<&str>,_:&str)->Result<Transcript,String>{Ok(Transcript{text:String::new(),lang:"ja".into(),word_ends:vec![],word_starts:vec![]})}}
 let mode=std::env::var("MODE").unwrap();
 let live=std::env::var("LIVE").unwrap()=="1";
 let mut out=fs::OpenOptions::new().write(true).create_new(true).open(format!("{mode}.jsonl")).unwrap();
 let root=PathBuf::from(std::env::var_os("OPENLYSUB_SMOKE_ROOT").expect("model directory"));
 let reg=Registry::parse(include_str!("../../models.json")).unwrap();
 let path=|id:&str|root.join(&reg.get(id).unwrap().file);
 let sil=path(firered::SILERO);
 let hybrid=std::env::var_os("REPLAY_HYBRID").is_some();
 let speed=std::env::var_os("REPLAY_SPEED").is_some();
 let id=if speed { speech_asr::HAAS } else if hybrid { "whisper-large-v3-turbo" } else { speech_asr::HAAS };
 let mut asr=Recognition::load(id,&path(id),&sil,true,8).unwrap();
 let mut mt=engine::Plamo::load(&path("plamo-3-translate-8b-q4_k_m"),999,8).unwrap();
 let bundled=std::env::current_exe().unwrap().parent().unwrap().join("speaker-models");
 let model=|k|bundled.join(&reg.models.iter().find(|m|m.kind==k).unwrap().file);
 let fixtures=std::env::var_os("REPLAY_FIXTURES").map(PathBuf::from).unwrap_or_else(||root.clone());
 let list=fs::read_to_string(std::env::var("LIST").unwrap()).unwrap();
 for name in list.split_whitespace(){
 let pcm:Vec<f32>=fs::read(fixtures.join("pcm").join(format!("{name}.pcm"))).unwrap().chunks_exact(2).map(|b|i16::from_le_bytes([b[0],b[1]])as f32/32768.).collect();
 let mut ec=FIRE_ANIME.endpoint();
 let mut vad=firered::session_vad(&sil,true,&mut ec,||panic!()).unwrap();
 let opt=|key:&str,val:usize|std::env::var(key).ok().map_or(val,|x|x.parse().unwrap());
 ec.batch_frames=opt("BATCH",ec.batch_frames);
 ec.silence_ms=opt("QUIET",ec.silence_ms);
 ec.partial_every_ms=opt("PART",ec.partial_every_ms);
 eprintln!("LAB {} {} {}",ec.batch_frames,ec.silence_ms,ec.partial_every_ms);
 let mut ep=Endpointer::new(ec).with_early_draft(speed).adaptive_turns(speed);
 let mut s=Session::new(SessionConfig{source_lang:Some("ja".into()),target_lang:"zh-hant".into(),senshi_correction:true,review_noise_filter:true,review_progressive:true,review_f1:hybrid,glossary:serde_json::from_slice(&fs::read(fixtures.join("terms.json")).unwrap()).unwrap(),..Default::default()});
 s.stream_drafts=speed;
 s.protect_turns = speed;
 s.embedder=Some(Box::new(engine::Voice::load(&model(Kind::Speaker),2).unwrap()));
 s.segmenter=Some(Box::new(engine::Segmentation::load(&model(Kind::Segmentation),2).unwrap()));
 s.speaker_commit=true;
 let mut gate=review_audio::Filter::new(std::env::var_os("YAM_TEST_DIR").map(PathBuf::from).unwrap_or_else(||root.clone())); gate.enable(s.cfg.review_noise_filter); let mut seen=0;
 let committed=AtomicUsize::new(0);
 let clock=Instant::now();
 writeln!(out,"{}",json!({"begin":name,"len":pcm.len()})).unwrap();
 std::thread::scope(|scope|{
 let (tx,rx)=std::sync::mpsc::channel();
 let queued=s.finals.clone();
 let cm=&committed;
 let audio=&pcm;
 scope.spawn(move||{
 let mut pos=0;let mut events=vec![];let mut scores=vec![];
 for chunk in audio.chunks(160).chain(std::iter::once(&[][..])){
 pos+=chunk.len();
 if live {std::thread::sleep(Duration::from_secs_f64(pos as f64/16000.).saturating_sub(clock.elapsed()));}
 ep.commit(cm.load(Ordering::SeqCst));
 let mut add=|p:&[f32]|scores.extend_from_slice(p);
 if chunk.is_empty(){ep.finish(&mut *vad,&mut events,&mut add).unwrap();for ev in events.drain(..){tx.send((queued.track(&ev),pos,ev,clock.elapsed().as_micros())).unwrap();}break;}
 ep.push_with_scores(chunk,&mut *vad,&mut events,&mut add).unwrap();
 for ev in events.drain(..){tx.send((queued.track(&ev),pos,ev,clock.elapsed().as_micros())).unwrap();}
 }});
 while let Ok(first)=rx.recv(){
 let batch:Vec<_>=std::iter::once(first).chain(rx.try_iter()).collect();let n=batch.len();
 for (i,(marker,pos,ev,ready)) in batch.into_iter().enumerate(){
 drop(marker);
 if !ev.is_final()&&i+1<n{continue;}
 s.tick(pos-seen);seen=pos;
 let b=ev.start()+ev.pcm().len();let a=ev.start().max(s.committed()).min(b);
 let fin=ev.is_final();
 let t=Instant::now();
 let measures:Vec<(usize,usize,bool)>=vec![];
 if b>a && b-a<=32000 {


 }
 let ok=measures.iter().all(|m|m.2);
 let us=t.elapsed().as_micros();
 let mut caps=vec![];let mut empty=Empty;
 let ar:&mut dyn Asr=if ok{&mut asr}else{&mut empty};
 let start=clock.elapsed().as_micros();
 let mut filtered=review_audio::Filtered(ar,&mut gate); let mut recog=Meter(&mut filtered as &mut dyn Asr,clock,vec![]);
 let mut trans=Meter(&mut mt as &mut dyn Translator,clock,vec![]);
 s.handle(ev,&mut recog,&mut trans,&mut |c|caps.push((clock.elapsed().as_millis(),c))).unwrap();
 committed.store(s.committed(),Ordering::SeqCst);
 writeln!(out,"{}",json!({"n":name,"a":a,"b":b,"pos":pos,"fin":fin,"ready":ready,"start":start,"asr":recog.2,"mt":trans.2,"end":clock.elapsed().as_micros(),"ok":ok,"us":us,"caps":caps})).unwrap();
 }}});
 assert!(!gate.warning); assert!(gate.worker_ready_for_test()); writeln!(out,"{}",json!({"done":name,"removed":gate.removed,"entries":s.entries,"elapsed":clock.elapsed().as_millis()})).unwrap();
 }
}
