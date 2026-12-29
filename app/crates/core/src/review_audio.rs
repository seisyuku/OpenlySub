use crate::endpoint::RATE;
use std::collections::BTreeMap;
use std::ops::Range;

const CONTEXT_SAMPLES: usize = 5 * RATE;

#[derive(Default)]
pub struct ReviewRecording {
    samples: Vec<i16>,
    sentences: BTreeMap<usize, Range<usize>>,
}

impl ReviewRecording {
    pub fn append(&mut self, pcm: &[f32]) {
        self.samples.extend(pcm.iter().map(|s| (s.clamp(-1.0, 1.0) * i16::MAX as f32).round() as i16));
    }

    pub fn add_spans(&mut self, spans: impl IntoIterator<Item = (usize, Range<usize>)>) {
        // Capture appends PCM before handing the corresponding event to ASR.
        self.sentences.extend(spans.into_iter().filter(|(_, span)| {
            span.start < span.end && span.end <= self.samples.len()
        }));
    }

    pub fn playable(&self) -> Vec<usize> {
        self.sentences.keys().copied().collect()
    }

    pub fn wav(&self, index: usize) -> Option<Vec<u8>> {
        self.encode_wav(self.sentences.get(&index)?.clone())
    }

    /// Include up to five seconds of the original recording on each side of the cue.
    pub fn wav_with_context(&self, index: usize) -> Option<Vec<u8>> {
        let cue = self.sentences.get(&index)?;
        let start = cue.start.saturating_sub(CONTEXT_SAMPLES);
        let end = cue.end.saturating_add(CONTEXT_SAMPLES).min(self.samples.len());
        self.encode_wav(start..end)
    }

    /// Return a bounded window and cue offsets in its own sample clock.
    pub fn review_clip(&self, index: usize) -> Option<(Vec<f32>, Range<usize>)> {
        let cue = self.sentences.get(&index)?;
        let start = cue.start.saturating_sub(CONTEXT_SAMPLES);
        let end = cue.end.saturating_add(CONTEXT_SAMPLES).min(self.samples.len());
        let pcm = self.samples[start..end].iter().map(|&v| v as f32 / 32768.).collect();
        Some((pcm, cue.start-start..cue.end-start))
    }

    fn encode_wav(&self, range: Range<usize>) -> Option<Vec<u8>> {
        let pcm = &self.samples[range];
        let bytes = u32::try_from(pcm.len().checked_mul(2)?).ok()?;
        let riff_len = bytes.checked_add(36)?;
        let mut wav = Vec::with_capacity(44 + bytes as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&riff_len.to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&(RATE as u32).to_le_bytes());
        wav.extend_from_slice(&(2 * RATE as u32).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&bytes.to_le_bytes());
        for sample in pcm {
            wav.extend_from_slice(&sample.to_le_bytes());
        }
        Some(wav)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(wav: &[u8]) -> impl Iterator<Item = i16> + '_ {
        wav[44..].chunks_exact(2).map(|frame| i16::from_le_bytes([frame[0], frame[1]]))
    }

    #[test]
    fn single_cue_plays_its_exact_samples_even_with_speech_on_both_sides() {
        let mut rec = ReviewRecording::default();
        rec.append(&[0.125, 0.25, -0.25, 0.5, -0.5]);
        rec.add_spans([(0, 0..1), (1, 1..3), (2, 3..5)]);

        let wav = rec.wav(1).unwrap();
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(&wav[24..28], &(RATE as u32).to_le_bytes());
        assert_eq!(&wav[40..44], &4u32.to_le_bytes());
        assert!(samples(&wav).eq([8192, -8192]));

        let context = rec.wav_with_context(1).unwrap();
        assert!(samples(&context).eq([4096, 8192, -8192, 16384, -16384]));
    }

    #[test]
    fn context_is_bounded_and_clipped_at_recording_edges() {
        let mut rec = ReviewRecording::default();
        rec.append(&vec![0.125; 14 * RATE]);
        rec.add_spans([(0, 0..RATE), (1, 6 * RATE..7 * RATE), (2, 13 * RATE..14 * RATE)]);

        for (index, seconds) in [(0, 6), (1, 11), (2, 6)] {
            assert_eq!(samples(&rec.wav_with_context(index).unwrap()).count(), seconds * RATE);
        }
    }

    #[test]
    fn missing_and_invalid_spans_are_unplayable_in_both_modes() {
        let mut rec = ReviewRecording::default();
        rec.append(&[0.125; 4]);
        rec.add_spans([(0, 0..1), (2, 2..5), (3, 3..3)]);

        assert_eq!(rec.playable(), [0]);
        for index in [1, 2, 3] {
            assert!(rec.wav(index).is_none());
            assert!(rec.wav_with_context(index).is_none());
        }
    }
}
