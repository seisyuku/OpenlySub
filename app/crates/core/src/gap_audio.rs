//! Bounded audio retention for a second look at speech between endpoint events.
use crate::endpoint::{Event, FRAME, RATE};
use crate::session::{is_hallucination, Transcript};
use std::collections::VecDeque;
use std::ops::Range;

const MIN_GAP: usize = RATE / 2;
const MAX_GAP: usize = RATE * 5 / 2;
const PAD: usize = RATE / 2;
const MIN_OFFSET: usize = RATE / 4;
const MIN_MATCH: usize = 5;

pub struct GapAudio {
    samples: VecDeque<f32>,
    pos: usize,
    limit: usize,
    previous_end: Option<usize>,
    scores: VecDeque<f32>,
    scored_frames: usize,
    quiet_score: f32,
}

pub struct Gap {
    pub(crate) range: Range<usize>,
    pub(crate) start: usize,
    pub(crate) pcm: Vec<f32>,
    pub(crate) offset: usize,
}

impl GapAudio {
    pub fn new(max_utterance_ms: usize, speech_threshold: f32) -> Self {
        let limit = max_utterance_ms.min(60_000) * RATE / 1000 + MAX_GAP + 2 * PAD + RATE;
        Self {
            samples: VecDeque::new(), pos: 0, limit, previous_end: None,
            scores: VecDeque::new(), scored_frames: 0, quiet_score: speech_threshold.min(0.5) / 2.0,
        }
    }

    pub fn push(&mut self, pcm: &[f32]) {
        let pcm_tail = &pcm[pcm.len().saturating_sub(self.limit)..];
        let excess = (self.samples.len() + pcm_tail.len()).saturating_sub(self.limit);
        self.samples.drain(..excess);
        self.samples.extend(pcm_tail);
        self.pos += pcm.len();
    }

    /// Reuse the endpointer's existing Silero scores. PCM and scores can arrive
    /// in different batch sizes, so keep their stream positions independently.
    pub fn push_scores(&mut self, scores: &[f32]) {
        let limit = self.limit.div_ceil(FRAME);
        let tail = &scores[scores.len().saturating_sub(limit)..];
        let excess = (self.scores.len() + tail.len()).saturating_sub(limit);
        self.scores.drain(..excess);
        self.scores.extend(tail);
        self.scored_frames += scores.len();
    }

    /// Check only at the first event after the previous final, including when that event is a draft.
    pub fn between(&mut self, event: &Event) -> Option<Gap> {
        let right = event.start();
        let previous = self.previous_end.take();
        if event.is_final() {
            self.previous_end = Some(right + event.pcm().len());
        }
        let left = previous?;
        if !(MIN_GAP..=MAX_GAP).contains(&right.saturating_sub(left)) {
            return None;
        }
        let first_frame = left.div_ceil(FRAME);
        let end_frame = right / FRAME;
        let retained_frame = self.scored_frames - self.scores.len();
        if first_frame >= retained_frame && first_frame < end_frame && end_frame <= self.scored_frames
            && self.scores.range(first_frame - retained_frame..end_frame - retained_frame)
                .all(|&score| score.is_finite() && score < self.quiet_score)
        {
            return None;
        }
        let retained_start = self.pos - self.samples.len();
        let start = left.saturating_sub(PAD).max(retained_start);
        let end = (right + PAD + MIN_OFFSET).min(self.pos);
        if start + MIN_OFFSET > left || end < right + RATE / 8 {
            return None;
        }
        let audible_samples = self.samples.range(left - retained_start..right - retained_start)
            .filter(|x| x.abs() >= 0.008).count();
        if audible_samples < FRAME {
            return None;
        }
        let pcm = self.samples.range(start - retained_start..end - retained_start).copied().collect();
        Some(Gap { range: left..right, start, pcm, offset: MIN_OFFSET })
    }
}

pub(crate) struct GapText<'a> {
    pub text: &'a str,
    pub samples: Range<usize>,
}

impl GapText<'_> {
    pub(crate) fn near(&self, other: &Self) -> bool {
        self.samples.start.abs_diff(other.samples.start) <= RATE * 380 / 1000
            && self.samples.end.abs_diff(other.samples.end) <= RATE * 450 / 1000
    }
}

pub(crate) fn normalized(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric()).collect()
}

impl Gap {
    /// Take the contiguous text whose token onsets lie inside the gap. Each decode also
    /// hears the neighboring audio. Context tokens outside the gap stay with their original captions.
    pub(crate) fn text<'a>(&self, transcript: &'a Transcript, window_offset: usize) -> Option<GapText<'a>> {
        if transcript.lang != "ja" || is_hallucination(&transcript.text) {
            return None;
        }
        let origin = self.start + window_offset;
        let mut words = transcript.word_starts.iter().copied().peekable();
        let mut first = None;
        let mut last = None;
        let mut previous = None;
        while let Some((byte, time)) = words.next() {
            let end = words.peek().map_or(transcript.text.len(), |w| w.0);
            if byte >= end || end > transcript.text.len() || time >= self.pcm.len() - window_offset
                || previous.is_some_and(|at| time < at)
            {
                return None;
            }
            previous = Some(time);
            let absolute = origin + time;
            if self.range.contains(&absolute) {
                first.get_or_insert((byte, absolute));
                last = Some((end, absolute));
            }
        }
        let (from, start) = first?;
        let (to, last) = last?;
        let text = transcript.text.get(from..to)?.trim();
        let count = normalized(text).chars().count();
        let has_japanese = text.chars().any(|c| matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}'));
        if !(MIN_MATCH..=48).contains(&count) || last - start < RATE / 8 || !has_japanese {
            return None;
        }
        Some(GapText { text, samples: start..(last + RATE / 8).min(self.range.end) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gap_is_available_once_with_audio_on_both_sides() {
        let mut audio = GapAudio::new(15_000, 0.5);
        audio.push(&vec![0.06; RATE * 4]);
        let first = Event::Final { pcm: vec![0.06; RATE], start: 0 };
        let next = Event::Partial { pcm: vec![0.06; RATE], start: RATE * 2 };
        assert!(audio.between(&first).is_none());
        let gap = audio.between(&next).unwrap();
        assert_eq!(gap.range, RATE..RATE * 2);
        assert_eq!(gap.start, RATE / 2);
        assert!(gap.pcm.len() > RATE * 2);
        assert!(audio.between(&next).is_none());
    }

    #[test]
    fn silence_and_unavailable_history_do_not_require_asr() {
        let mut audio = GapAudio::new(1000, 0.5);
        let first = Event::Final { pcm: vec![0.0; RATE], start: 0 };
        let next = Event::Partial { pcm: vec![0.0; RATE], start: RATE * 2 };
        audio.push(&vec![0.0; RATE * 4]);
        audio.between(&first);
        assert!(audio.between(&next).is_none());
        audio.push(&vec![0.1; RATE * 8]);
        assert_eq!(audio.samples.len(), audio.limit);
        audio.between(&first);
        assert!(audio.between(&next).is_none());
    }

    #[test]
    fn only_complete_low_vad_scores_screen_an_audible_gap() {
        let first = Event::Final { pcm: vec![0.06; RATE], start: 0 };
        let next = Event::Partial { pcm: vec![0.06; RATE], start: 2 * RATE };
        for (limit, score, complete, clears) in [
            (0.5, 0.24, true, false),
            (0.5, 0.25, true, true),
            (0.35, 0.24, true, true),
            (0.5, 0.01, false, true),
            (0.5, f32::NAN, true, true),
        ] {
            let mut audio = GapAudio::new(15_000, limit);
            audio.push(&vec![0.06; 4 * RATE]);
            let scored = if complete { 4 * RATE / FRAME } else { RATE / FRAME };
            audio.push_scores(&vec![score; scored]);
            audio.between(&first);
            assert_eq!(audio.between(&next).is_some(), clears);
        }
    }

    #[test]
    fn gap_limits_are_inclusive_and_even_rejected_candidates_expire() {
        for length in [MIN_GAP - 1, MIN_GAP, MIN_GAP + 1, MAX_GAP - 1, MAX_GAP, MAX_GAP + 1] {
            let mut audio = GapAudio::new(1000, 0.5);
            audio.push(&vec![0.1; RATE * 5]);
            audio.between(&Event::Final { start: 0, pcm: vec![0.1; RATE] });
            let draft = Event::Partial { start: RATE + length, pcm: vec![0.1; FRAME] };
            assert_eq!(audio.between(&draft).is_some(), (MIN_GAP..=MAX_GAP).contains(&length));
            assert!(audio.between(&Event::Partial { start: RATE * 2, pcm: vec![] }).is_none());
        }
    }
}
