use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub start_ms: u64,
    pub end_ms: u64,
    pub lang: String,
    pub source: String,
    pub translation: String,
    /// Audio bounds on the capture clock, for SRT. Older entries lack these.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub srt_audio_ms: Option<[u64; 2]>,
    /// Who said it, when speakers are told apart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<u32>,
}

#[derive(Debug, Deserialize)]
pub struct ReviewEdit {
    pub index: usize,
    #[serde(default)]
    pub source: Option<String>,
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
    render_srt(entries, with_source, false)
}

/// Only the deferred recording view may use the silence before the next cue.
pub fn deferred_srt(entries: &[Entry], with_source: bool) -> String {
    render_srt(entries, with_source, true)
}

fn timing_issue(previous: Option<[u64; 2]>, start: u64, end: u64) -> Option<&'static str> {
    if end <= start { return Some("non-positive duration"); }
    if let Some([a, b]) = previous {
        if start < a { return Some("start moves backwards"); }
        if start < b { return Some("overlap"); }
    }
    (end - start > 15_000).then_some("duration over 15 seconds")
}

fn render_srt(entries: &[Entry], with_source: bool, deferred: bool) -> String {
    const MAX_TRAILING_MS: u64 = 120;
    const SHORT_HOLD_MS: u64 = 400;
    const GAP_MS: u64 = 80;
    let audio_bounds = |entry: &Entry| entry.srt_audio_ms.filter(|&[start, end]| start < end);
    let mut previous = None;
    entries
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let who = e.speaker.map_or(String::new(), |n| format!("[{}] ", speaker_label(n)));
            let body = if with_source { format!("{who}{}\n{who}{}", e.source, e.translation) } else { format!("{who}{}", e.translation) };
            let [start, mut end] = audio_bounds(e)
                .map_or([e.start_ms, e.end_ms], |[start, end]| {
                    // Preserve a little display time past the audio, without
                    // extending a tail into the next cue or truncating overlapping speech.
                    let after = end.saturating_add(MAX_TRAILING_MS);
                    let limit = entries.get(i + 1).map_or(after, |next| {
                        let next_start = audio_bounds(next).map_or(next.start_ms, |[start, _]| start);
                        after.min(next_start.max(end))
                    });
                    [start, e.end_ms.clamp(end, limit)]
                });
            // Apply the extra allowance to the rendered end, including any existing tail.
            if deferred && end.saturating_sub(start) < 1000 {
                if let Some(next) = entries.get(i + 1) {
                    let next_start = audio_bounds(next).map_or(next.start_ms, |[a, _]| a);
                    let limit = next_start.saturating_sub(GAP_MS).min(start.saturating_add(1000));
                    end = end.max(end.saturating_add(SHORT_HOLD_MS).min(limit));
                }
            }
            // Inspect actual display bounds. Overlapping speech can be intentional.
            // Use a stable target/message for deduplication on incremental rewrites.
            if let Some(issue) = timing_issue(previous, start, end) {
                log::warn!(target: "srt", "cue {}: {issue} ({start}..{end} ms)", i + 1);
            }
            previous = Some([start, end]);
            format!("{}\n{} --> {}\n{}\n", i + 1, ts(start), ts(end), body)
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
        if let Some(text) = edit.and_then(|edit| edit.source.as_deref()) {
            let source = text.split_whitespace().collect::<Vec<_>>().join(" ");
            if source.is_empty() { return Err("E_REVIEW_INVALID"); }
            entry.source = source;
        }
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
    fn timing_warnings_do_not_retime_cues() {
        let prev = Some([100, 300]);
        assert_eq!(timing_issue(prev, 300, 15_300), None);
        assert_eq!(timing_issue(prev, 300, 15_301), Some("duration over 15 seconds"));
        assert_eq!(timing_issue(prev, 299, 400), Some("overlap"));
        assert_eq!(timing_issue(prev, 99, 400), Some("start moves backwards"));
        for end in [299, 300] {
            assert_eq!(timing_issue(prev, 300, end), Some("non-positive duration"));
        }
        let e = Entry { start_ms: 100, end_ms: 300, lang: "ja".into(), source: "a".into(),
            translation: "b".into(), speaker: None, srt_audio_ms: None };
        let rows = [e.clone(), e];
        for view in [to_srt(&rows, false), deferred_srt(&rows, true)] {
            assert_eq!(view.matches("00:00:00,100 --> 00:00:00,300").count(), 2);
        }
    }

    #[test]
    fn srt_format() {
        let e = [Entry { start_ms: 3_723_004, end_ms: 3_725_000, lang: "en".into(), source: "Hi".into(), translation: "やあ".into(), srt_audio_ms: None, speaker: None }];
        assert_eq!(to_srt(&e, true), "1\n01:02:03,004 --> 01:02:05,000\nHi\nやあ\n");
        let e = [Entry { speaker: Some(1), ..e[0].clone() }];
        assert_eq!(to_srt(&e, false), "1\n01:02:03,004 --> 01:02:05,000\n[B] やあ\n");
    }

    #[test]
    fn srt_uses_capture_time_in_regular_and_reviewed_exports() {
        let mut entry: Entry = serde_json::from_str(r#"{
            "start_ms": 850, "end_ms": 2350, "lang": "ja", "source": "原文", "translation": "譯文"
        }"#).unwrap();
        assert!(to_srt(&[entry.clone()], false).contains("00:00:00,850 --> 00:00:02,350"));
        entry.srt_audio_ms = Some([400, 1800]);
        let srt = to_srt(&[entry.clone()], false);
        assert!(srt.contains("00:00:00,400 --> 00:00:01,920"));
        let edit = ReviewEdit { index: 0, source: None, translation: Some("新譯文".into()), excluded: false };
        assert_eq!(reviewed_srt(&[entry.clone()], &[edit], false).unwrap(), srt.replace("譯文", "新譯文"));
        let both = ReviewEdit { index: 0, source: Some("新原文".into()), translation: Some("新譯文".into()), excluded: false };
        let original = to_srt(&[entry.clone()], true);
        let reviewed = reviewed_srt(&[entry.clone()], &[both], true).unwrap();
        assert_eq!(reviewed, original.replace("原文", "新原文").replace("譯文", "新譯文"));
        assert_eq!(to_srt(&[entry.clone()], true), original);
        assert_eq!((entry.start_ms, entry.end_ms), (850, 2350));
        entry.end_ms = 1600;
        assert!(to_srt(&[entry], false).contains("00:00:00,400 --> 00:00:01,800"));
    }

    #[test]
    fn srt_trailing_hold_stops_at_the_next_cue_without_cutting_audio() {
        let entry = Entry {
            start_ms: 600, end_ms: 2500, lang: "ja".into(), source: "原文".into(),
            translation: "譯文".into(), srt_audio_ms: Some([400, 1800]), speaker: None,
        };
        for next_start in [1780, 1800, 1850] {
            let next = Entry { srt_audio_ms: Some([next_start, 2400]), ..entry.clone() };
            let srt = to_srt(&[entry.clone(), next], false);
            assert!(srt.contains(&format!("00:00:00,400 --> {}", ts(next_start.max(1800)))));
        }
    }

    #[test]
    fn deferred_hold_respects_existing_tail_gap_and_last_cue() {
        let row = Entry { start_ms: 0, end_ms: 800, lang: "ja".into(), source: "はい".into(),
            translation: "好的".into(), srt_audio_ms: Some([100, 500]), speaker: None };
        for (next, expected) in [(480,500), (580,580), (670,620), (900,820), (2000,1020)] {
            let rows = [row.clone(), Entry { srt_audio_ms: Some([next,next+200]), end_ms: next+200, ..row.clone() }];
            for both in [false, true] {
                let original = to_srt(&rows, both);
                let old = ts(next.clamp(500, 620));
                assert_eq!(deferred_srt(&rows, both), original.replacen(&old, &ts(expected), 1));
            }
        }
        let rows = [Entry { srt_audio_ms: None, ..row.clone() },
                    Entry { start_ms: 1500, end_ms: 1800, srt_audio_ms: None, ..row }];
        assert_eq!(deferred_srt(&rows, false), to_srt(&rows, false).replace(&ts(800), &ts(1000)));
    }

    #[test]
    fn reviewed_srt_preserves_timing_source_and_speaker_and_renumbers() {
        let entry = Entry { start_ms: 100, end_ms: 650, lang: "ja".into(), source: "はい。".into(), translation: "是。".into(), srt_audio_ms: None, speaker: Some(1) };
        let entries = [
            entry.clone(),
            Entry { start_ms: 800, end_ms: 945, ..entry.clone() },
            Entry { start_ms: 1000, end_ms: 1200, speaker: None, ..entry },
        ];
        let edits = [
            ReviewEdit { index: 0, source: None, translation: Some(" 好。 \r\n\r\n 謝謝。 ".into()), excluded: false },
            ReviewEdit { index: 1, source: None, translation: None, excluded: true },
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
        let entries = [Entry { start_ms: 0, end_ms: 100, lang: "ja".into(), source: "はい。".into(), translation: "是。".into(), srt_audio_ms: None, speaker: None }];
        let omit = || ReviewEdit { index: 0, source: None, translation: None, excluded: true };
        assert_eq!(reviewed_srt(&entries, &[omit()], false), Err("E_REVIEW_EMPTY"));
        assert_eq!(reviewed_srt(&entries, &[omit(), omit()], false), Err("E_REVIEW_INVALID"));
        let stale = ReviewEdit { index: 1, ..omit() };
        assert_eq!(reviewed_srt(&entries, &[stale], false), Err("E_REVIEW_INVALID"));
        let blank = ReviewEdit { index: 0, source: None, translation: Some("  ".into()), excluded: false };
        assert_eq!(reviewed_srt(&entries, &[blank], false), Err("E_REVIEW_INVALID"));
    }
}
