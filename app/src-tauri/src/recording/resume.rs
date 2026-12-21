//! Replaying a saved response through Session reconstructs the same translation history.
use super::{io_error, Translated, File, Path, Write};
use openlysub_core::{pfml, session::{has_words, Session, SessionConfig, Translator}};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader};

const PROGRESS: &str = "translation-progress.jsonl";
const INVALID: &str = "E_SRT_INVALID";

fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Serialize, Deserialize)]
struct Saved {
    request: String,
    text: String,
    checksum: String,
}

fn checksum(job: &str, index: usize, request: &str, text: &str) -> String {
    digest(&serde_json::to_vec(&(job, index, request, text)).unwrap())
}

fn load(path: &Path, job: &str) -> Result<Vec<Saved>, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(io_error(e)),
    };
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    reader.read_until(b'\n', &mut line).map_err(io_error)?;
    if !line.ends_with(b"\n") { return Ok(Vec::new()); }
    let previous: String = serde_json::from_slice(&line).map_err(|_| INVALID)?;
    // A different source, model or configuration requests a fresh translation.
    if previous != job { return Ok(Vec::new()); }
    let mut rows = Vec::new();
    loop {
        line.clear();
        reader.read_until(b'\n', &mut line).map_err(io_error)?;
        if !line.ends_with(b"\n") { break; }
        let row: Saved = serde_json::from_slice(&line).map_err(|_| INVALID)?;
        if row.checksum != checksum(job, rows.len(), &row.request, &row.text) {
            return Err(INVALID.into());
        }
        rows.push(row);
    }
    Ok(rows)
}

struct Checkpoint<'a> {
    model: &'a mut dyn Translator,
    file: File,
    job: String,
    cached: std::vec::IntoIter<Saved>,
    index: usize,
}

impl Translator for Checkpoint<'_> {
    fn translate(&mut self, req: &pfml::TranslateRequest, emit: &mut dyn FnMut(&str)) -> Result<String, String> {
        let request = digest(pfml::build(req).as_bytes());
        let row = if let Some(row) = self.cached.next() {
            if row.request != request { return Err(INVALID.into()); }
            row
        } else {
            let text = self.model.translate(req, emit)?.trim().to_owned();
            if !has_words(&text) { return Err("E_SRT_PARTIAL".into()); }
            let checksum = checksum(&self.job, self.index, &request, &text);
            Saved { request, text, checksum }
        };
        // The new destination also needs the prefix if recovery itself is interrupted.
        writeln!(self.file, "{}", serde_json::to_string(&row).unwrap())
            .and_then(|_| self.file.sync_data()).map_err(io_error)?;
        self.index += 1;
        Ok(row.text)
    }
}

impl super::Recording {
    pub fn translate(&self, original: Option<&Path>, cfg: SessionConfig, model_key: impl Serialize,
                     model: &mut dyn Translator, progress: impl FnMut(usize, usize)) -> Result<Translated, String> {
        let job = digest(&serde_json::to_vec(&("deferred-v1", model_key, &cfg, &self.entries))
            .map_err(|_| INVALID)?);
        let cached = match original {
            Some(path) => load(&path.with_file_name(PROGRESS), &job)?,
            None => Vec::new(),
        };
        let mut file = File::create_new(self.dir.join(PROGRESS)).map_err(io_error)?;
        writeln!(file, "{}", serde_json::to_string(&job).unwrap()).map_err(io_error)?;
        file.sync_data().map_err(io_error)?;
        let mut mt = Checkpoint { model, job, file, cached: cached.into_iter(), index: 0 };
        let display_anchors = cfg.target_lang.starts_with("zh-").then(|| super::layout::anchors(&self.entries));
        let rows = Session::translate_recording(cfg, &self.entries, &mut mt, progress)?;
        if mt.cached.len() != 0 { return Err(INVALID.into()); }
        Ok(Translated { rows, display_anchors })
    }

    pub(super) fn clear_progress(&self) {
        if let Err(e) = std::fs::remove_file(self.dir.join(PROGRESS)) {
            log::warn!("Could not remove completed SRT progress: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{recover, Options, Recording, Entry};
    use std::fs;

    const LONG: &str = "一二三四五六七八九，二三四五六七八九十。";

    #[derive(Default)]
    struct Model { calls: usize, interrupt: bool }

    impl Translator for Model {
        fn translate(&mut self, req: &pfml::TranslateRequest, _: &mut dyn FnMut(&str)) -> Result<String, String> {
            self.calls += 1;
            if req.text == "次。" {
                if self.interrupt { return Err("interrupted".into()); }
                assert_eq!(req.history.last().unwrap().1, LONG);
                return Ok("下一句。".into());
            }
            Ok(LONG.into())
        }
    }

    #[test]
    fn resume_rebuilds_history_and_preserves_bilingual_and_recovered_layout() {
        let directory = std::env::temp_dir().join(format!("openlysub-resume-{}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let opts = |name: &str| Options { directory: directory.clone(), name: name.into(), offset_ms: 0,
            translated: true, bilingual: true, deferred: true };
        let cfg = SessionConfig { target_lang: "zh-hant".into(), use_context: true, ..Default::default() };
        let mut source = Recording::create(opts("raw")).unwrap();
        for (s, a, b) in [("最初", 0, 1700), ("の文。", 1900, 4000), ("次。", 5000, 6200)] {
            source.append(Entry { source: s.into(), lang: "ja".into(), speaker: None, start_ms: a,
                end_ms: b, srt_audio_ms: Some([a,b]), translation: String::new() }).unwrap();
        }
        let mut model = Model { interrupt: true, ..Default::default() };
        let result = source.translate(None, cfg.clone(), "model", &mut model, |_,_| {});
        assert!(matches!(result, Err(e) if e == "interrupted"));
        let progress = source.dir.join(PROGRESS);
        let path = source.dir.join("source.jsonl");
        drop(source);
        fs::OpenOptions::new().append(true).open(&progress).unwrap().write_all(&[123, 0xe6]).unwrap();
        let original = fs::read(&progress).unwrap();
        let mut resumed = Model::default();
        let count = recover(&path, opts("done"), |buf| {
            buf.translate(Some(&path), cfg.clone(), "model", &mut resumed, |_,_| {})
        }).unwrap();
        assert_eq!((count, resumed.calls), (2,1));
        assert_eq!(fs::read(&progress).unwrap(), original);
        let dir = directory.join("done");
        assert!(!dir.join(PROGRESS).exists());
        let srt = fs::read_to_string(dir.join("done.srt")).unwrap();
        assert!(srt.contains("00:00:01,800"));
        assert_eq!(srt.matches(" --> ").count(), 3);
        let bilingual = fs::read_to_string(dir.join("done.bilingual.srt")).unwrap();
        assert!(bilingual.contains(LONG));
        assert_eq!(bilingual.matches(" --> ").count(), 2);
        recover(&dir.join("captions.jsonl"), opts("copy"), |_| panic!("no model")).unwrap();
        assert_eq!(fs::read_to_string(directory.join("copy/copy.srt")).unwrap(), srt);
        let mut fresh = Model::default();
        recover(&path, opts("fresh"), |buf| {
            buf.translate(Some(&path), cfg.clone(), "changed", &mut fresh, |_,_| {})
        }).unwrap();
        assert_eq!(fresh.calls, 2);
        let mut damaged = original;
        let i = damaged.iter().position(|b| *b == b'\n').unwrap();
        damaged[i+1] = b'?';
        fs::write(&progress, damaged).unwrap();
        assert_eq!(recover(&path, opts("bad"), |buf| {
            buf.translate(Some(&path), cfg, "model", &mut fresh, |_,_| {})
        }).unwrap_err(), INVALID);
        assert!(!directory.join("bad/bad.srt").exists());
        fs::remove_dir_all(directory).unwrap();
    }
}
