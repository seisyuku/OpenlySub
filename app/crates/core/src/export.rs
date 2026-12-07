use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub start_ms: u64,
    pub end_ms: u64,
    pub lang: String,
    pub source: String,
    pub translation: String,
    /// Who said it, when speakers are told apart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<u32>,
}

#[derive(Debug, Deserialize)]
pub struct ReviewEdit {
    pub index: usize,
    pub translation: Option<String>,
    pub excluded: bool,
}

/// "A", "B", … for speaker 0, 1, …
pub fn speaker_label(n: u32) -> String {
    let (letter, round) = ((b'A' + (n % 26) as u8) as char, n / 26);
    if round == 0 { letter.to_string() } else { format!("{letter}{round}") }
}

fn ts(ms: u64) -> String {
    format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

pub fn to_srt(entries: &[Entry], with_source: bool) -> String {
    entries
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let who = e.speaker.map_or(String::new(), |n| format!("[{}] ", speaker_label(n)));
            let body = if with_source { format!("{who}{}\n{who}{}", e.source, e.translation) } else { format!("{who}{}", e.translation) };
            format!("{}\n{} --> {}\n{}\n", i + 1, ts(e.start_ms), ts(e.end_ms), body)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn reviewed_srt(entries: &[Entry], edits: &[ReviewEdit], with_source: bool) -> Result<String, &'static str> {
    let mut edits_by_index = vec![None; entries.len()];
    for edit in edits {
        let slot = edits_by_index.get_mut(edit.index).ok_or("E_REVIEW_INVALID")?;
        if slot.replace(edit).is_some() {
            return Err("E_REVIEW_INVALID");
        }
    }
    let mut reviewed = Vec::with_capacity(entries.len());
    for (entry, edit) in entries.iter().zip(edits_by_index) {
        if edit.is_some_and(|edit| edit.excluded) {
            continue;
        }
        let mut entry = entry.clone();
        if let Some(text) = edit.and_then(|edit| edit.translation.as_deref()) {
            // An empty line terminates an SRT cue. Normalize a pasted multiline edit.
            let text = text.lines().map(str::trim).filter(|line| !line.is_empty()).collect::<Vec<_>>().join(" ");
            if text.is_empty() {
                return Err("E_REVIEW_INVALID");
            }
            entry.translation = text;
        }
        reviewed.push(entry);
    }
    if reviewed.is_empty() {
        return Err("E_REVIEW_EMPTY");
    }
    Ok(to_srt(&reviewed, with_source))
}

pub fn to_txt(entries: &[Entry]) -> String {
    entries.iter().map(|e| format!("[{}] {}\n    {}\n", &ts(e.start_ms)[..8], e.source, e.translation)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn srt_format() {
        let e = [Entry { start_ms: 3_723_004, end_ms: 3_725_000, lang: "en".into(), source: "Hi".into(), translation: "やあ".into(), speaker: None }];
        assert_eq!(to_srt(&e, true), "1\n01:02:03,004 --> 01:02:05,000\nHi\nやあ\n");
        let e = [Entry { speaker: Some(1), ..e[0].clone() }];
        assert_eq!(to_srt(&e, false), "1\n01:02:03,004 --> 01:02:05,000\n[B] やあ\n");
    }

    #[test]
    fn reviewed_srt_preserves_timing_source_and_speaker_and_renumbers() {
        let entry = Entry { start_ms: 100, end_ms: 650, lang: "ja".into(), source: "はい。".into(), translation: "是。".into(), speaker: Some(1) };
        let entries = [
            entry.clone(),
            Entry { start_ms: 800, end_ms: 945, ..entry.clone() },
            Entry { start_ms: 1000, end_ms: 1200, speaker: None, ..entry },
        ];
        let edits = [
            ReviewEdit { index: 0, translation: Some(" 好。 \r\n\r\n 謝謝。 ".into()), excluded: false },
            ReviewEdit { index: 1, translation: None, excluded: true },
        ];
        assert_eq!(
            reviewed_srt(&entries, &edits, true).unwrap(),
            "1\n00:00:00,100 --> 00:00:00,650\n[B] はい。\n[B] 好。 謝謝。\n\n2\n00:00:01,000 --> 00:00:01,200\nはい。\n是。\n"
        );
        assert_eq!(
            reviewed_srt(&entries, &edits, false).unwrap(),
            "1\n00:00:00,100 --> 00:00:00,650\n[B] 好。 謝謝。\n\n2\n00:00:01,000 --> 00:00:01,200\n是。\n"
        );
        assert_eq!(entries[0].translation, "是。");
        assert_eq!(reviewed_srt(&entries, &[], true).unwrap(), to_srt(&entries, true));
    }

    #[test]
    fn reviewed_srt_rejects_empty_and_stale_edit_indexes() {
        let entries = [Entry { start_ms: 0, end_ms: 100, lang: "ja".into(), source: "はい。".into(), translation: "是。".into(), speaker: None }];
        let omit = || ReviewEdit { index: 0, translation: None, excluded: true };
        assert_eq!(reviewed_srt(&entries, &[omit()], false), Err("E_REVIEW_EMPTY"));
        assert_eq!(reviewed_srt(&entries, &[omit(), omit()], false), Err("E_REVIEW_INVALID"));
        let stale = ReviewEdit { index: 1, ..omit() };
        assert_eq!(reviewed_srt(&entries, &[stale], false), Err("E_REVIEW_INVALID"));
        let blank = ReviewEdit { index: 0, translation: Some("  ".into()), excluded: false };
        assert_eq!(reviewed_srt(&entries, &[blank], false), Err("E_REVIEW_INVALID"));
    }
}
