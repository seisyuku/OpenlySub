//! Text-only recording. The append-only journal is authoritative. SRT files are replaceable views.
mod layout;
mod resume;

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
    pub fn preflight(&self) -> Result<(), String> {
        self.validate()?;
        if self.directory.join(&self.name).try_exists().map_err(io_error)? {
            return Err("E_SRT_EXISTS".into());
        }
        Ok(())
    }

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
    #[serde(flatten)]
    layout: Layout,
}

// Only completed deferred recordings opt into the display rules. Legacy and
// ordinary journals must keep their original timing even during recovery.
#[derive(Default, Clone, Serialize, Deserialize)]
struct Layout {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    short_hold: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    display_anchors: Option<Vec<u64>>,
}

pub struct Translated {
    pub rows: Vec<Entry>,
    display_anchors: Option<Vec<u64>>,
}

pub struct Recording {
    dir: PathBuf,
    options: Options,
    journal: File,
    entries: Vec<Entry>,
    layout: Layout,
}

fn io_error(e: std::io::Error) -> String { format!("E_SRT_WRITE|{e}") }

impl Recording {
    pub fn create(options: Options) -> Result<Self, String> {
        Self::create_with_layout(options, Layout::default())
    }

    fn create_with_layout(options: Options, layout: Layout) -> Result<Self, String> {
        options.validate()?;
        let dir = options.directory.join(&options.name);
        fs::create_dir(&dir).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists { "E_SRT_EXISTS".into() } else { io_error(e) }
        })?;
        Self::open(dir, options, layout)
    }

    fn open(dir: PathBuf, options: Options, layout: Layout) -> Result<Self, String> {
        let journal = dir.join(if options.deferred { "source.jsonl" } else { "captions.jsonl" });
        let result = (|| {
            let mut file = File::create_new(&journal)?;
            let header = Header { version: if options.deferred { 2 } else { 1 }, offset_ms: options.offset_ms, layout: layout.clone() };
            writeln!(file, "{}", serde_json::to_string(&header)?)?;
            file.sync_data()?;
            Ok::<_, std::io::Error>(file)
        })();
        let journal = result.map_err(|e| {
            let _ = fs::remove_dir(&dir);
            io_error(e)
        })?;
        Ok(Self { dir, options, journal, entries: Vec::new(), layout })
    }

    pub fn append(&mut self, entry: Entry) -> Result<(), String> {
        // shifted() drops invalid source intervals as well as cues clipped by an
        // intentional negative offset. Only flag the former, before applying it.
        let [a, b] = entry.srt_audio_ms.unwrap_or([entry.start_ms, entry.end_ms]);
        if b <= a {
            log::warn!("Invalid recording interval at entry {} ({a}..{b} ms)", self.entries.len() + 1);
        }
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
                let display = self.layout.display_anchors.as_deref().filter(|_| !source)
                    .map(|points| layout::split(&entries, points, self.options.offset_ms));
                let rows = display.as_deref().unwrap_or(&entries);
                let body = if self.layout.short_hold {
                    export::deferred_srt(rows, source)
                } else {
                    export::to_srt(rows, source)
                };
                write_export(&path, &body).map_err(io_error)?;
            }
        }
        Ok(entries.len())
    }

    pub fn buffer(mut self, rx: std::sync::mpsc::Receiver<Entry>) -> Result<Self, String> {
        for entry in rx { self.append(entry)?; }
        Ok(self)
    }

    pub fn save_translation(mut self, translated: Translated) -> Result<usize, String> {
        self.options.deferred = false;
        let mut output = Self::open(self.dir, self.options, Layout {
            short_hold: true,
            display_anchors: translated.display_anchors,
        })?;
        for entry in translated.rows { output.append(entry)?; }
        let count = output.publish()?;
        output.clear_progress();
        Ok(count)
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
               translate: impl FnOnce(&Recording) -> Result<Translated, String>) -> Result<usize, String> {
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
    if header.version == 2 {
        // Keep the original recovery source read-only, including its progress file.
        options.deferred = true;
        let mut buffer = Recording::create(options)?;
        for entry in entries { buffer.append(entry)?; }
        let translated = translate(&buffer)?;
        return buffer.save_translation(translated);
    }
    options.deferred = false;
    let mut output = Recording::create_with_layout(options, header.layout)?;
    for entry in entries { output.append(entry)?; }
    output.publish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_deferred_views_extend_short_cues_in_both_formats_and_recovery() {
        let directory = std::env::temp_dir().join(format!("openlysub-hold-{}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let opts = |name: &str, deferred| Options { directory: directory.clone(), name: name.into(),
            offset_ms: 0, translated: true, bilingual: true, deferred };
        let rows: Vec<_> = [0, 1200].into_iter().map(|a| Entry { start_ms: a, end_ms: a+300,
            lang: "ja".into(), source: "はい".into(), translation: "Yes".into(),
            srt_audio_ms: Some([a,a+300]), speaker: None }).collect();
        for (name, deferred) in [("normal",false),("delayed",true)] {
            let mut writer = Recording::create(opts(name,deferred)).unwrap();
            if deferred {
                File::create_new(writer.dir.join("translation-progress.jsonl")).unwrap();
                writer.save_translation(Translated { rows: rows.clone(), display_anchors: None }).unwrap();
            } else {
                for row in &rows { writer.append(row.clone()).unwrap(); }
                writer.publish().unwrap();
            }
            let path = directory.join(name).join("captions.jsonl");
            let copy = format!("{name}-copy");
            recover(&path, opts(&copy,!deferred), |_| panic!("already translated")).unwrap();
            for suffix in [".srt",".bilingual.srt"] {
                let read = |n: &str| fs::read_to_string(directory.join(n).join(format!("{n}{suffix}"))).unwrap();
                let body = read(name);
                assert_eq!(body, read(&copy));
                assert!(body.contains(if deferred { "--> 00:00:00,700" } else { "--> 00:00:00,300" }));
                assert!(body.contains("--> 00:00:01,500"));
            }
        }
        fs::remove_dir_all(directory).unwrap();
    }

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
