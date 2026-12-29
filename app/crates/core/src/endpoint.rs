//! Endpointer that cuts 16 kHz mono audio into utterances from per-frame speech probabilities.
//! The app feeds it Silero VAD; `Energy` is a plain RMS gate for tests.

pub const RATE: usize = 16_000;
/// Silero's window at 16 kHz (32 ms).
pub const FRAME: usize = 512;
pub trait Vad: Send {
    /// One speech probability per `FRAME` samples; `pcm.len()` is a multiple of `FRAME`.
    fn probs(&mut self, pcm: &[f32]) -> Result<Vec<f32>, String>;
}

/// RMS gate: 1.0 at or above the threshold, else 0.0.
pub struct Energy(pub f32);

impl Vad for Energy {
    fn probs(&mut self, pcm: &[f32]) -> Result<Vec<f32>, String> {
        Ok(pcm.chunks(FRAME).map(|f| if (f.iter().map(|s| s * s).sum::<f32>() / f.len() as f32).sqrt() >= self.0 { 1.0 } else { 0.0 }).collect())
    }
}

#[derive(Debug, Clone, Copy)]
pub struct EndpointConfig {
    /// Speech probability that starts an utterance; it continues while above `threshold - 0.15` (Silero's hysteresis).
    pub threshold: f32,
    pub silence_ms: usize,
    pub partial_every_ms: usize,
    pub max_ms: usize,
    /// Audio kept from before speech onset, so the first syllable is not clipped.
    pub pre_roll_ms: usize,
    pub post_roll_ms: usize,
    pub min_speech_ms: usize,
    /// Minimum number of pending frames before asking the VAD for new probabilities.
    pub batch_frames: usize,
    /// Audio carried into the next segment on a forced cut through speech.
    pub max_overlap_ms: usize,
}

impl Default for EndpointConfig {
    fn default() -> Self {
        Self {
            threshold: 0.5, silence_ms: 350, partial_every_ms: 1000, max_ms: 15_000,
            pre_roll_ms: 200, post_roll_ms: 0, min_speech_ms: 0, batch_frames: 4, max_overlap_ms: 0,
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Event {
    /// Utterance still running; audio so far. `start` is the stream position (in samples) of `pcm[0]`.
    Partial { pcm: Vec<f32>, start: usize },
    /// Utterance finished.
    Final { pcm: Vec<f32>, start: usize },
    /// A forced split whose tail is also passed to the next segment.
    Split { pcm: Vec<f32>, start: usize, overlap: usize },
}

impl Event {
    pub fn start(&self) -> usize {
        match self {
            Self::Partial { start, .. } | Self::Final { start, .. } | Self::Split { start, .. } => *start,
        }
    }

    pub fn pcm(&self) -> &[f32] {
        match self {
            Event::Partial { pcm, .. } | Event::Final { pcm, .. } | Event::Split { pcm, .. } => pcm,
        }
    }
    pub fn is_final(&self) -> bool {
        !matches!(self, Event::Partial { .. })
    }
}

pub struct Endpointer {
    cfg: EndpointConfig,
    pending: Vec<f32>,
    pre: Vec<f32>,
    buf: Vec<f32>,
    silent: usize,
    voiced: usize,
    adaptive: bool,
    first_partial_ms: usize,
    sent_partial: bool,
    since_partial: usize,
    /// Stream position of the next sample pushed into `buf`, and of `buf[0]`.
    pos: usize,
    start: usize,
}

impl Endpointer {
    pub fn new(cfg: EndpointConfig) -> Self {
        Self { adaptive: false, first_partial_ms: cfg.partial_every_ms, sent_partial: false, cfg, pending: Vec::new(), pre: Vec::new(), buf: Vec::new(), silent: 0, voiced: 0, since_partial: 0, pos: 0, start: 0 }
    }

    /// Opt in only for the live Japanese Haas/FireRed speed preset.
    pub fn adaptive_turns(mut self, enabled: bool) -> Self {
        self.adaptive = enabled;
        self
    }

    /// Advance only the first draft after a speech boundary.
    pub fn with_early_draft(mut self, enabled: bool) -> Self {
        if enabled { self.first_partial_ms = self.cfg.partial_every_ms.min(600); }
        self
    }

    /// The session committed everything before stream position `pos`: drop that audio from the running
    /// utterance, so later partials and `max_ms` only count what is still open.
    pub fn commit(&mut self, pos: usize) {
        if self.buf.is_empty() || pos <= self.start {
            return;
        }
        let n = (pos - self.start).min(self.buf.len());
        self.buf.drain(..n);
        self.start += n;
        self.silent = self.silent.min(self.buf.len());
        if self.buf.is_empty() {
            self.voiced = 0;
        }
    }

    pub fn push(&mut self, pcm: &[f32], vad: &mut dyn Vad, out: &mut Vec<Event>) -> Result<(), String> {
        self.push_with_scores(pcm, vad, out, |_| {})
    }

    /// Drain a recording at EOF. Pad only the VAD input, never the exported audio.
    pub fn finish(mut self, vad: &mut dyn Vad, out: &mut Vec<Event>, observe: impl FnMut(&[f32])) -> Result<(), String> {
        if !self.pending.is_empty() {
            let actual = self.pending.len();
            self.pending.resize(actual.next_multiple_of(FRAME), 0.);
            let mut pcm = std::mem::take(&mut self.pending);
            let scores = vad.probs(&pcm)?;
            pcm.truncate(actual);
            self.consume(&pcm, scores, out, observe, true)?;
        }
        if self.voiced > 0 && self.voiced * 1000 / RATE >= self.cfg.min_speech_ms {
            let keep = self.buf.len() - self.silent + self.silent.min(self.cfg.post_roll_ms * RATE / 1000);
            self.buf.truncate(keep);
            out.push(Event::Final { pcm: self.buf, start: self.start });
        }
        Ok(())
    }

    /// Report the scores for processed frames in stream order, including discarded audio.
    pub fn push_with_scores(&mut self, pcm: &[f32], vad: &mut dyn Vad, out: &mut Vec<Event>, observe: impl FnMut(&[f32])) -> Result<(), String> {
        self.pending.extend_from_slice(pcm);
        if self.pending.len() < self.cfg.batch_frames.max(1) * FRAME {
            return Ok(());
        }
        let n = self.pending.len() / FRAME * FRAME;
        let pcm: Vec<f32> = self.pending.drain(..n).collect();
        let probs = vad.probs(&pcm)?;
        self.consume(&pcm, probs, out, observe, false)
    }

    fn consume(&mut self, pcm: &[f32], probs: Vec<f32>, out: &mut Vec<Event>,
               mut observe: impl FnMut(&[f32]), finishing: bool) -> Result<(), String> {
        let ms = |n: usize| n * 1000 / RATE;
        if probs.len() != pcm.len().div_ceil(FRAME) {
            return Err("VAD returned an unexpected number of frame scores".into());
        }
        observe(&probs);
        for (frame, p) in pcm.chunks(FRAME).zip(probs) {
            self.pos += frame.len();
            let speaking = p >= if self.buf.is_empty() { self.cfg.threshold } else { self.cfg.threshold - 0.15 };
            if self.buf.is_empty() && !speaking {
                self.pre.extend_from_slice(frame);
                let excess = self.pre.len().saturating_sub(self.cfg.pre_roll_ms * RATE / 1000);
                self.pre.drain(..excess);
                continue;
            }
            if self.buf.is_empty() {
                self.buf = std::mem::take(&mut self.pre);
                self.start = self.pos - frame.len() - self.buf.len();
            }
            self.buf.extend_from_slice(frame);
            self.silent = if speaking { 0 } else { self.silent + frame.len() };
            if speaking { self.voiced += frame.len(); }
            self.since_partial += frame.len();
            let eligible = self.voiced > 0 && ms(self.voiced) >= self.cfg.min_speech_ms;
            let quick = self.adaptive && self.sent_partial && eligible
                && (1280..=3200).contains(&ms(self.voiced)) && self.cfg.silence_ms == 350;
            let quiet = ms(self.silent) >= if quick { 192 } else { self.cfg.silence_ms };
            if quiet || ms(self.buf.len()) >= self.cfg.max_ms {
                let mut pcm = std::mem::take(&mut self.buf);
                let overlap = if !quiet && self.silent == 0 && eligible {
                    (self.cfg.max_overlap_ms * RATE / 1000).min(pcm.len().saturating_sub(FRAME))
                } else { 0 };
                if eligible {
                    let padding = (self.cfg.post_roll_ms * RATE / 1000).min(self.silent);
                    if quick && quiet && padding == 0 {
                        // Carry only the trimmed silence, never previously captioned speech.
                        self.pre = pcm[pcm.len()-self.silent..].to_vec();
                    }
                    pcm.truncate((pcm.len() - self.silent + padding).max(1));
                    if overlap > 0 {
                        self.buf.extend_from_slice(&pcm[pcm.len() - overlap..]);
                        out.push(Event::Split { pcm, start: self.start, overlap });
                        self.start = self.pos - overlap;
                    } else {
                        out.push(Event::Final { pcm, start: self.start });
                    }
                }
                self.silent = 0;
                self.voiced = 0;
                self.since_partial = 0;
                self.sent_partial = false;
            } else if !finishing && eligible && ms(self.since_partial) >=
                (if self.sent_partial { self.cfg.partial_every_ms } else { self.first_partial_ms }) {
                self.sent_partial = true;
                out.push(Event::Partial { pcm: self.buf.clone(), start: self.start });
                self.since_partial = 0;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_pre() -> EndpointConfig {
        EndpointConfig { pre_roll_ms: 0, ..EndpointConfig::default() }
    }

    /// Replays fixed probabilities, one per frame.
    struct Script(Vec<f32>);
    impl Vad for Script {
        fn probs(&mut self, pcm: &[f32]) -> Result<Vec<f32>, String> {
            Ok(self.0.drain(..pcm.len() / FRAME).collect())
        }
    }

    fn finals(ev: &[Event]) -> Vec<usize> {
        ev.iter().filter_map(|x| if let Event::Final { pcm, .. } = x { Some(pcm.len()) } else { None }).collect()
    }

    #[test]
    fn early_first_draft_resets_only_after_a_boundary() {
        for (early, first) in [(true,19), (false,32)] {
            let mut ep = Endpointer::new(no_pre()).with_early_draft(early);
            let mut out = vec![];
            for _ in 0..2 {
                ep.push(&vec![0.5; FRAME * 60], &mut Energy(0.01), &mut out).unwrap();
                ep.push(&vec![0.; FRAME * 20], &mut Energy(0.01), &mut out).unwrap();
            }
            let sizes: Vec<_> = out.iter().filter(|e| !e.is_final()).map(|e| e.pcm().len()/FRAME).collect();
            let expected = vec![first, first + 32, first, first + 32];
            assert_eq!(sizes,expected);
        }
    }

    #[test]
    fn speech_then_silence_yields_partials_then_one_final() {
        let mut e = Endpointer::new(no_pre());
        let mut ev = Vec::new();
        let vad = &mut Energy(0.01);
        e.push(&vec![0.0; 32 * FRAME], vad, &mut ev).unwrap();
        assert!(ev.is_empty(), "leading silence is ignored");
        e.push(&vec![0.1; 64 * FRAME], vad, &mut ev).unwrap();
        e.push(&vec![0.0; 32 * FRAME], vad, &mut ev).unwrap();
        assert_eq!(ev.iter().filter(|x| matches!(x, Event::Partial { .. })).count(), 2);
        assert_eq!(finals(&ev), vec![64 * FRAME], "trailing silence trimmed");
    }

    #[test]
    fn long_speech_is_force_cut() {
        let mut e = Endpointer::new(EndpointConfig::default());
        let mut ev = Vec::new();
        e.push(&vec![0.1; RATE * 31], &mut Energy(0.01), &mut ev).unwrap();
        assert_eq!(finals(&ev).len(), 2);
    }

    #[test]
    fn pre_roll_keeps_audio_before_onset() {
        let mut e = Endpointer::new(EndpointConfig::default());
        let mut ev = Vec::new();
        let vad = &mut Energy(0.01);
        e.push(&vec![0.0; 32 * FRAME], vad, &mut ev).unwrap();
        e.push(&vec![0.1; 32 * FRAME], vad, &mut ev).unwrap();
        e.push(&vec![0.0; 32 * FRAME], vad, &mut ev).unwrap();
        let pre = 200 * RATE / 1000;
        assert_eq!(finals(&ev), vec![pre + 32 * FRAME]);
    }

    #[test]
    fn hysteresis_bridges_dips_and_vad_ends_utterance_despite_loud_audio() {
        // 0.4 starts nothing but continues speech; 0.2 is silence. Audio is loud throughout, as with game sound.
        let mut probs = vec![0.4; 8];
        probs.extend([0.9; 8]);
        probs.extend([0.4; 8]);
        probs.extend([0.9; 8]);
        probs.extend([0.2; 24]);
        let mut e = Endpointer::new(no_pre());
        let mut ev = Vec::new();
        e.push(&vec![0.3; 56 * FRAME], &mut Script(probs), &mut ev).unwrap();
        assert_eq!(finals(&ev), vec![24 * FRAME]);
    }

    #[test]
    fn commit_drops_the_audio_before_it_from_the_running_utterance() {
        let mut e = Endpointer::new(no_pre());
        let mut ev = Vec::new();
        let vad = &mut Energy(0.01);
        e.push(&vec![0.0; 32 * FRAME], vad, &mut ev).unwrap();
        e.push(&vec![0.1; 100 * FRAME], vad, &mut ev).unwrap();
        let Some(Event::Partial { start, .. }) = ev.last() else { panic!() };
        assert_eq!(*start, 32 * FRAME, "positions count from the start of the stream");
        e.commit(90 * FRAME);
        e.commit(10 * FRAME); // already gone: ignored
        e.push(&vec![0.1; 20 * FRAME], vad, &mut ev).unwrap();
        e.push(&vec![0.0; 32 * FRAME], vad, &mut ev).unwrap();
        let Some(Event::Final { pcm, start }) = ev.pop() else { panic!() };
        assert_eq!((start, pcm.len()), (90 * FRAME, 62 * FRAME), "the final starts at the commit");
        e.commit(1_000 * FRAME); // no utterance running: ignored
    }

    #[test]
    fn small_chunks_are_batched() {
        let mut e = Endpointer::new(no_pre());
        let mut ev = Vec::new();
        let vad = &mut Energy(0.01);
        for _ in 0..(64 * FRAME / 160) {
            e.push(&[0.1; 160], vad, &mut ev).unwrap();
        }
        e.push(&vec![0.0; 32 * FRAME], vad, &mut ev).unwrap();
        assert_eq!(finals(&ev), vec![64 * FRAME]);
    }

    #[test]
    fn minimum_counts_voiced_frames_and_post_roll_uses_captured_silence() {
        let cfg = EndpointConfig {
            silence_ms: 64, min_speech_ms: 120, pre_roll_ms: 32, post_roll_ms: 32,
            batch_frames: 1, ..EndpointConfig::default()
        };
        let mut e = Endpointer::new(cfg);
        let mut events = Vec::new();
        let mut vad = Script(vec![0.9, 0.9, 0.9, 0.0, 0.0, 0.0, 0.9, 0.4, 0.9, 0.9, 0.0, 0.0]);
        let audio: Vec<_> = (0..12).flat_map(|i| std::iter::repeat_n(i as f32, FRAME)).collect();
        e.push(&audio, &mut vad, &mut events).unwrap();
        let [Event::Final { start, pcm }] = events.as_slice() else { panic!("{events:?}") };
        assert_eq!(*start, 5 * FRAME);
        assert_eq!(pcm.as_slice(), &audio[5 * FRAME..11 * FRAME]);
    }

    #[test]
    fn quick_batches_yield_a_final_without_waiting_for_four_frames() {
        let cfg = EndpointConfig { silence_ms: 32, batch_frames: 1, ..no_pre() };
        let mut e = Endpointer::new(cfg);
        let mut events = Vec::new();
        let mut vad = Script(vec![0.9, 0.0]);
        e.push(&[0.0; FRAME - 1], &mut vad, &mut events).unwrap();
        e.push(&[0.0; FRAME + 1], &mut vad, &mut events).unwrap();
        assert_eq!(finals(&events), vec![FRAME]);
    }

    #[test]
    fn maximum_uses_captured_silence_when_present_and_bridges_continuous_speech() {
        let cfg = EndpointConfig {
            max_ms: 4 * 32, max_overlap_ms: 32, post_roll_ms: 16, batch_frames: 1,
            ..no_pre()
        };
        let mut e = Endpointer::new(cfg);
        let mut events = Vec::new();
        let mut vad = Script(vec![0.9, 0.9, 0.9, 0.0, 0.9, 0.9, 0.9, 0.9, 0.9, 0.9, 0.9]);
        let audio: Vec<_> = (0..11).flat_map(|i| std::iter::repeat_n(i as f32, FRAME)).collect();
        e.push(&audio, &mut vad, &mut events).unwrap();
        let [
            Event::Final { pcm: first, start: 0 },
            Event::Split { pcm: second, start: second_start, overlap: FRAME },
            Event::Split { pcm: third, start: third_start, overlap: FRAME }
        ] = events.as_slice() else { panic!("expected natural boundary and two forced splits") };
        assert_eq!(first.as_slice(), &audio[..3 * FRAME + FRAME / 2]);
        assert_eq!((*second_start, *third_start), (4 * FRAME, 7 * FRAME));
        assert_eq!(second.as_slice(), &audio[4 * FRAME..8 * FRAME]);
        assert_eq!(third.as_slice(), &audio[7 * FRAME..11 * FRAME]);
    }

    #[test]
    fn fixed_scores_preserve_every_event_and_sample_across_blocks() {
        // 32 ms frames. The first burst is too short, the next two straddle
        // the minimum. Loud background with low scores is still silence.
        let mut scores = Vec::new();
        for voiced in [2, 3, 4, 25] {
            scores.extend(vec![0.8; voiced]);
            scores.extend([0.1; 4]);
        }
        scores.extend([0.1; 2]);
        let pcm: Vec<_> = (0..scores.len() * FRAME + 13).map(|i| (i % 83) as f32 / 83.0).collect();
        let mut reference = None;
        for batch_frames in [1, 2, 4] {
            for size in [1, 160, 511, 512, 1500, pcm.len()] {
                let mut ep = Endpointer::new(EndpointConfig {
                    silence_ms: 96, min_speech_ms: 96, post_roll_ms: 32,
                    partial_every_ms: 128, max_ms: 256, max_overlap_ms: 64,
                    batch_frames, ..no_pre()
                });
                let mut vad = Script(scores.clone());
                let mut observed = Vec::new();
                let mut events = Vec::new();
                // Align only the last batch. No artificial flush at stream end.
                for block in pcm[..48 * FRAME].chunks(size).chain([&pcm[48 * FRAME..]]) {
                    ep.push_with_scores(block, &mut vad, &mut events, |p| observed.extend_from_slice(p)).unwrap();
                }
                assert_eq!(observed, scores);
                assert_eq!(ep.pending.len(), 13);
                let timeline: Vec<_> = events.iter().map(|ev| {
                    let start = ev.start();
                    let end = start + ev.pcm().len();
                    assert_eq!(ev.pcm(), &pcm[start..end]);
                    let kind = match ev {
                        Event::Final { .. } => "F",
                        Event::Partial { .. } => "P",
                        Event::Split { overlap, .. } => { assert_eq!(*overlap, 2 * FRAME); "S" }
                    };
                    (kind, start, end)
                }).collect();
                assert_eq!(timeline[0], ("P", 6 * FRAME, 10 * FRAME));
                assert_eq!(timeline[1], ("F", 6 * FRAME, 10 * FRAME));
                assert_eq!(timeline.iter().filter(|e| e.0 == "S").count(), 3);
                if let Some(expected) = &reference {
                    assert_eq!(&timeline, expected);
                } else {
                    println!("FIXED scores={scores:?} events={timeline:?}");
                    reference = Some(timeline);
                }
            }
        }
    }

    #[test]
    fn invalid_score_counts_cannot_advance_the_timeline() {
        struct Wrong(usize);
        impl Vad for Wrong {
            fn probs(&mut self, _: &[f32]) -> Result<Vec<f32>, String> { Ok(vec![1.0; self.0]) }
        }
        for count in [3, 5] {
            let mut ep = Endpointer::new(no_pre());
            let mut events = Vec::new();
            assert!(ep.push_with_scores(&[0.1; FRAME * 4], &mut Wrong(count), &mut events,
                |_| panic!("invalid batch published")).is_err());
            assert!(events.is_empty());
            assert_eq!(ep.pos, 0);
        }
    }

    #[test]
    fn finishing_drains_pending_speech_without_inventing_audio() {
        for samples in [FRAME + 117, FRAME * 8, FRAME * 11 + 17] {
            let mut ep = Endpointer::new(no_pre());
            let mut events = Vec::new();
            let mut vad = Energy(0.01);
            ep.push(&vec![0.2; samples], &mut vad, &mut events).unwrap();
            ep.finish(&mut vad, &mut events, |_| {}).unwrap();
            assert_eq!(finals(&events), vec![samples]);
        }
        for level in [0., 0.2] {
            let mut ep = Endpointer::new(EndpointConfig { min_speech_ms: 96, ..no_pre() });
            let mut events = Vec::new();
            ep.push(&[level; FRAME * 2 + 10], &mut Energy(0.01), &mut events).unwrap();
            ep.finish(&mut Energy(0.01), &mut events, |_| {}).unwrap();
            assert!(events.is_empty());
        }
    }
}
