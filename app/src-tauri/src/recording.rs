//! Text-only recording. The append-only journal is authoritative. SRT files are replaceable views.
use super::{export::{self, Entry}, write_export};
use serde::{Deserialize, Serialize};
use std::{fs::{self, File}, io::{BufRead, BufReader, Write}, path::{Path, PathBuf}};

#[derive(Clone, Deserialize, Serialize)]
pub struct Options {
    directory: PathBuf,
    name: String,
    offset_ms: i64,
    translated: bool,
    bilingual: bool,
    #[serde(default)]
    pub deferred: bool,
}

impl Options {
    fn validate(&self) -> Result<(), String> {
        if !self.directory.is_absolute() || self.name.trim().is_empty()
            || self.name.ends_with([' ', '.']) || self.name.chars().any(|c| c.is_control() || r#"\/:"<>|?*"#.contains(c))
            || !self.translated && !self.bilingual || self.offset_ms.unsigned_abs() > 86_400_000 {
            return Err("E_SRT_OPTIONS".into());
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct Header {
    version: u32,
    offset_ms: i64,
}

pub struct Recording {
    dir: PathBuf,
    options: Options,
    journal: File,
    entries: Vec<Entry>,
}

fn io_error(e: std::io::Error) -> String { format!("E_SRT_WRITE|{e}") }

impl Recording {
    pub fn create(options: Options) -> Result<Self, String> {
        options.validate()?;
        let dir = options.directory.join(&options.name);
        fs::create_dir(&dir).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists { "E_SRT_EXISTS".into() } else { io_error(e) }
        })?;
        Self::open(dir, options)
    }

    fn open(dir: PathBuf, options: Options) -> Result<Self, String> {
        let journal = dir.join(if options.deferred { "source.jsonl" } else { "captions.jsonl" });
        let result = (|| {
            let mut file = File::create_new(&journal)?;
            let header = Header { version: if options.deferred { 2 } else { 1 }, offset_ms: options.offset_ms };
            writeln!(file, "{}", serde_json::to_string(&header)?)?;
            file.sync_data()?;
            Ok::<_, std::io::Error>(file)
        })();
        let journal = result.map_err(|e| {
            let _ = fs::remove_dir(&dir);
            io_error(e)
        })?;
        Ok(Self { dir, options, journal, entries: Vec::new() })
    }

    pub fn append(&mut self, entry: Entry) -> Result<(), String> {
        let line = serde_json::to_string(&entry).map_err(|e| e.to_string())?;
        writeln!(self.journal, "{line}").and_then(|_| self.journal.sync_data()).map_err(io_error)?;
        self.entries.push(entry);
        Ok(())
    }

    pub fn publish(&self) -> Result<usize, String> {
        let entries = shifted(&self.entries, self.options.offset_ms);
        for (enabled, source, suffix) in [
            (self.options.translated, false, ".srt"),
            (self.options.bilingual, true, ".bilingual.srt"),
        ] {
            if enabled {
                let path = self.dir.join(format!("{}{suffix}", self.options.name));
                write_export(&path, &export::to_srt(&entries, source)).map_err(io_error)?;
            }
        }
        Ok(entries.len())
    }

    pub fn buffer(mut self, rx: std::sync::mpsc::Receiver<Entry>) -> Result<Self, String> {
        for entry in rx { self.append(entry)?; }
        Ok(self)
    }

    pub fn sources(&self) -> &[Entry] { &self.entries }

    pub fn save_translation(mut self, entries: &[Entry]) -> Result<usize, String> {
        self.options.deferred = false;
        let mut output = Self::open(self.dir, self.options)?;
        for entry in entries { output.append(entry.clone())?; }
        output.publish()
    }

    pub fn run(mut self, rx: std::sync::mpsc::Receiver<Entry>, warn: impl Fn(String)) -> Result<usize, String> {
        let mut result = Ok(0);
        while let Ok(first) = rx.recv() {
            self.append(first)?;
            for entry in rx.try_iter() { self.append(entry)?; }
            // A player may temporarily lock an SRT. Keep journaling and retry
            // on the next commit, even when publishing the view fails.
            let next = self.publish();
            if result.is_ok() {
                if let Err(error) = &next { warn(error.clone()); }
            }
            result = next;
        }
        if result.is_err() { self.publish() } else { result }
    }
}

fn shifted(entries: &[Entry], offset: i64) -> Vec<Entry> {
    let shift = |t: u64| t.saturating_add_signed(offset);
    entries.iter().filter_map(|e| {
        let mut entry = e.clone();
        entry.start_ms = shift(e.start_ms);
        entry.end_ms = shift(e.end_ms);
        entry.srt_audio_ms = e.srt_audio_ms.map(|[a,b]| [shift(a), shift(b)]);
        let [start,end] = entry.srt_audio_ms.unwrap_or([entry.start_ms, entry.end_ms]);
        (end > start).then_some(entry)
    }).collect()
}

/// Read only newline-terminated commits. A torn final write is never a subtitle.
pub fn recover(path: &Path, mut options: Options,
               translate: impl FnOnce(&[Entry]) -> Result<Vec<Entry>, String>) -> Result<usize, String> {
    options.validate()?;
    let mut reader = BufReader::new(File::open(path).map_err(io_error)?);
    let mut line = String::new();
    reader.read_line(&mut line).map_err(io_error)?;
    let header: Header = serde_json::from_str(&line).map_err(|_| "E_SRT_INVALID")?;
    if !matches!(header.version, 1 | 2) { return Err("E_SRT_INVALID".into()); }
    options.offset_ms = header.offset_ms.checked_add(options.offset_ms).ok_or("E_SRT_OPTIONS")?;
    let mut entries = Vec::new();
    let mut buf = Vec::new();
    loop {
        buf.clear();
        reader.read_until(b'\n', &mut buf).map_err(io_error)?;
        if !buf.ends_with(b"\n") { break; }
        let entry: Entry = serde_json::from_slice(&buf).map_err(|_| "E_SRT_INVALID")?;
        entries.push(entry);
    }
    if entries.is_empty() { return Err("E_SRT_EMPTY".into()); }
    if header.version == 2 { entries = translate(&entries)?; }
    options.deferred = false;
    let mut output = Recording::create(options)?;
    for entry in entries { output.append(entry)?; }
    output.publish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blocked_srt_does_not_stop_the_journal() {
        let directory = std::env::temp_dir().join(format!("openlysub-blocked-{}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let opts = Options { directory: directory.clone(), name: "clip".into(), offset_ms: 0, translated: true, bilingual: false, deferred: false };
        let recording = Recording::create(opts).unwrap();
        fs::create_dir(recording.dir.join("clip.srt")).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let row = Entry { source: "one".into(), translation: "一".into(), lang: "en".into(), speaker: None,
            start_ms: 0, end_ms: 900, srt_audio_ms: None };
        tx.send(row.clone()).unwrap();
        let retry = std::cell::RefCell::new(Some(tx));
        let result = recording.run(rx, |_| { retry.borrow_mut().take().unwrap().send(row.clone()).unwrap(); });
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(directory.join("clip/captions.jsonl")).unwrap().lines().count(), 3);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn recovery_preserves_source_and_discards_torn_last_line() {
        let directory = std::env::temp_dir().join(format!("openlysub-srt-{}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let mut opts = Options { directory: directory.clone(), name: "test".into(), offset_ms: 500, translated: true, bilingual: true, deferred: false };
        let mut writer = Recording::create(opts.clone()).unwrap();
        assert!(Recording::create(opts.clone()).is_err());
        let row = Entry { source: "はい".into(), translation: "好的".into(), lang: "ja".into(), speaker: None,
            start_ms: 120, end_ms: 900, srt_audio_ms: Some([100, 800]) };
        assert!(shifted(&[row.clone()], -800).is_empty());
        writer.append(row).unwrap();
        assert_eq!(writer.publish().unwrap(), 1);
        let translated = fs::read_to_string(writer.dir.join("test.srt")).unwrap();
        assert!(translated.contains("00:00:00,600") && !translated.contains("はい"));
        writer.journal.write_all(&[123, 34, 0xe6]).unwrap();
        let path = writer.dir.join("captions.jsonl");
        drop(writer);
        opts.name = "recovered".into();
        opts.offset_ms = -700;
        assert_eq!(recover(&path, opts, |_| panic!("already translated")).unwrap(), 1);
        let both = fs::read_to_string(directory.join("recovered/recovered.bilingual.srt")).unwrap();
        assert!(both.contains("00:00:00,000 --> 00:00:00,700") && both.contains("はい\n好的"));
        fs::remove_dir_all(directory).unwrap();
    }
}
