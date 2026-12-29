//! One captioning session: endpointer events in, caption updates out. Engines are injected.
use crate::endpoint::{Event, RATE};
use crate::export::Entry;
use crate::gap_audio::{normalized, Gap};
use crate::pfml::{Form, TranslateRequest};
use std::ops::Range;
use crate::speaker::{Clusterer, Embedder, Segmenter};
use serde::{Deserialize, Serialize};

pub type WordTimes = Vec<(usize, usize)>;

#[derive(Clone)]
pub struct Transcript {
    pub text: String,
    pub lang: String,
    /// Where words end: (byte offset in `text`, sample offset in the audio). May be empty.
    pub word_ends: WordTimes,
    /// (Byte offset before a word or unspaced token, sample of its onset in the input PCM).
    pub word_starts: WordTimes,
}

/// Byte offsets where words end: before a space or the end and, as Japanese and Chinese have no spaces,
/// before every kana or CJK ideograph.
/// shortcut: kana and CJK ideographs only; add ranges if Thai, Lao, Khmer or Burmese captions repeat words.
fn word_ends(text: &str) -> impl Iterator<Item = usize> + '_ {
    let unspaced = |c: char| matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}');
    text.char_indices().filter_map(move |(i, c)| {
        let e = i + c.len_utf8();
        let next = text[e..].chars().next();
        (!c.is_whitespace() && next.is_none_or(|n| n.is_whitespace() || unspaced(n))).then_some(e)
    })
}

/// Byte offset in `text` where what follows `overlap` begins: `overlap` is committed text whose audio is
/// heard again after the cut, so a transcript starts with (roughly) those words. 0 when no word prefix of
/// `text` is close to it.
fn strip_overlap(overlap: &str, text: &str) -> usize {
    let n = word_ends(overlap).count() + 4;
    match std::iter::once(0).chain(word_ends(text)).take(n + 1).map(|e| (crate::metrics::cer(overlap, &text[..e]), e)).min_by(|a, b| a.0.total_cmp(&b.0)) {
        Some((d, e)) if d <= 0.4 => e,
        _ => 0,
    }
}

pub trait Asr: Send {
    /// `lang = None` auto-detects. `prompt` biases spelling (glossary terms, previous sentence); may be empty.
    fn transcribe(&mut self, pcm: &[f32], lang: Option<&str>, prompt: &str) -> Result<Transcript, String>;
}

pub trait Translator: Send {
    fn completed(&self) -> bool { false }
    fn translate(&mut self, req: &TranslateRequest, on_piece: &mut dyn FnMut(&str)) -> Result<String, String>;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionConfig {
    pub source_lang: Option<String>,
    #[serde(deserialize_with = "target_code")]
    pub target_lang: String,
    /// Used when the speech is already in `target_lang` (e.g. en speech while target is en → ja).
    #[serde(deserialize_with = "target_code")]
    pub alt_target_lang: String,
    pub form: Option<Form>,
    pub use_context: bool,
    /// Confirm potential missed Japanese dialogue between Whisper utterances.
    pub recover_short_turns: bool,
    /// Review only. Preserve the ASR transcript and timing, change only the MT input.
    pub senshi_correction: bool,
    pub review_noise_filter: bool,
    pub review_progressive: bool,
    pub review_f1: bool,
    pub glossary: Vec<(String, String)>,
    /// Free-text hint for the translator, e.g. "Stanford commencement speech".
    pub topic: String,
}

/// Settings saved before the Chinese target split hold "zh", which PLaMo does not know; they become Traditional.
fn target_code<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let code = String::deserialize(d)?;
    Ok(if code == "zh" { "zh-hant".into() } else { code })
}

mod senshi;

impl Default for SessionConfig {
    fn default() -> Self {
        Self { source_lang: None, target_lang: "en".into(), alt_target_lang: "ja".into(), form: None, use_context: true, recover_short_turns: false, senshi_correction: false, review_noise_filter: true, review_progressive: true, review_f1: false, glossary: vec![], topic: String::new() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    Partial,
    Streaming,
    Final,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Caption {
    pub id: u64,
    pub stage: Stage,
    pub lang: String,
    pub source: String,
    pub translation: String,
    /// Who said it (0, 1, …) when speakers are told apart; on a draft, the speaker so far.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<u32>,
    /// The speaker's color slot (0..`speaker::COLORS`): the first free one when they appeared, so two current
    /// speakers never share one; the overlay maps it to a color.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<u8>,
}

/// The audio of text being committed.
struct Audio<'a> {
    /// Absolute sample of the first PCM value on the capture timeline.
    start: usize,
    pcm: &'a [f32],
    /// Samples at the front that belong to text committed before (heard again after an early commit).
    skip: usize,
    /// (byte offset in the text, sample offset in `pcm`) where words end.
    word_ends: &'a [(usize, usize)],
}

/// Byte offsets in `text` where each of `sentences` (made from it by `split_sentences`, which only trims and
/// rejoins spaces) ends, counting the characters that are not spaces.
fn sentence_ends(text: &str, sentences: &[String]) -> Vec<usize> {
    let mut want = 0;
    let mut chars = text.char_indices().filter(|(_, c)| !c.is_whitespace()).map(|(i, c)| i + c.len_utf8()).enumerate();
    sentences
        .iter()
        .map(|s| {
            want += s.chars().filter(|c| !c.is_whitespace()).count();
            chars.by_ref().find(|&(n, _)| n + 1 >= want).map_or(text.len(), |(_, e)| e)
        })
        .collect()
}

/// Whisper's well-known outputs on silence/music.
const HALLUCINATIONS: &[&str] = &[
    "thank you for watching",
    "thanks for watching",
    "please subscribe",
    "subtitles by",
    "ご視聴ありがとうございました",
    "チャンネル登録",
    "字幕",
    "시청해 주셔서 감사합니다",
];

pub fn is_hallucination(text: &str) -> bool {
    let t = text.trim().trim_matches(|c: char| c.is_ascii_punctuation() || c == '。' || c == '♪').to_lowercase();
    t.chars().filter(|c| c.is_alphanumeric()).count() < 2 || HALLUCINATIONS.iter().any(|h| t.contains(h))
}

const HISTORY: usize = 3;
/// shortcut: char cap approximating whisper's ~224-token prompt limit; count tokens if long prompts get cut.
const MAX_PROMPT_CHARS: usize = 150;
/// A sentence shorter than this stays with the next one instead of becoming its own caption.
const MIN_SENTENCE_CHARS: usize = 10;

/// False for text made only of punctuation and spaces, such as "…" or "".
pub fn has_words(text: &str) -> bool {
    text.chars().any(char::is_alphanumeric)
}

pub fn ends_sentence(text: &str) -> bool {
    text.trim_end().trim_end_matches(['"', '\'', '」', '』', ')', '）', '”', '’']).ends_with(['.', '?', '!', '。', '？', '！', '…'])
}

/// Ends `text` with a full stop unless it already ends a sentence.
/// The caption becomes Whisper's prompt for the next utterance, and Whisper copies the prompt's style:
/// a prompt without punctuation makes it stop punctuating (measured on Korean speech).
pub fn punctuate(text: &str, lang: &str) -> String {
    match (ends_sentence(text), lang) {
        (true, _) => text.to_string(),
        (false, "ja" | "zh") => format!("{text}。"),
        _ => format!("{text}."),
    }
}

/// Splits after sentence-ending punctuation (followed by a space, or full-width), so a long utterance is
/// shown and translated one sentence at a time. Sentences under `MIN_SENTENCE_CHARS` join the next one.
pub fn split_sentences(text: &str) -> Vec<String> {
    let closers = ['"', '\'', '」', '』', ')', '）', '”', '’'];
    let chars: Vec<char> = text.chars().collect();
    let (mut out, mut cur) = (Vec::new(), String::new());
    for (i, &c) in chars.iter().enumerate() {
        cur.push(c);
        let next = chars.get(i + 1).copied();
        let boundary = match c {
            '。' | '？' | '！' => !next.is_some_and(|n| closers.contains(&n) || matches!(n, '。' | '？' | '！')),
            '.' | '?' | '!' | '…' => next.is_some_and(char::is_whitespace),
            // A quote is part of the sentence when the text goes on right after it (「いいね！」と言った).
            c if closers.contains(&c) => cur.trim_end_matches(closers).ends_with(['.', '?', '!', '。', '？', '！', '…']) && next.is_some_and(char::is_whitespace),
            _ => false,
        };
        if boundary && cur.trim().chars().count() >= MIN_SENTENCE_CHARS {
            out.push(cur.trim().to_string());
            cur.clear();
        }
    }
    match (cur.trim(), out.last_mut()) {
        ("", _) => {}
        // A short tail would be a caption of its own; keep it with the sentence before it.
        (t, Some(last)) if t.chars().count() < MIN_SENTENCE_CHARS => {
            let sep = if last.ends_with(['。', '？', '！']) { "" } else { " " };
            last.push_str(sep);
            last.push_str(t);
        }
        (t, _) => out.push(t.to_string()),
    }
    out
}

/// Byte offsets just past sentence-ending punctuation (and a closing quote) that is followed by a space or the end.
fn sentence_bounds(text: &str) -> Vec<usize> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let closers = ['"', '\'', '」', '』', ')', '）', '”', '’'];
    let mut out = vec![];
    for (i, &(_, c)) in chars.iter().enumerate() {
        let full = matches!(c, '。' | '？' | '！');
        if !full && !matches!(c, '.' | '?' | '!' | '…') {
            continue;
        }
        let mut j = i + 1;
        while chars.get(j).is_some_and(|(_, c)| closers.contains(c)) {
            j += 1;
        }
        let end = chars.get(j).map_or(text.len(), |&(a, _)| a);
        let next = chars.get(j).map(|&(_, c)| c);
        if (full || next.is_none_or(char::is_whitespace)) && out.last() != Some(&end) {
            out.push(end);
        }
    }
    out
}

/// The longest run of whole sentences at the start of `now` that `prev` (the partial before) also had,
/// with words still following it: (byte offset where it ends, sample offset of its last word).
fn stable_head(prev: &str, now: &str, word_ends: &[(usize, usize)]) -> Option<(usize, usize)> {
    let prev_bounds = sentence_bounds(prev);
    sentence_bounds(now).into_iter().rev().find_map(|b| {
        let head = &now[..b];
        if !has_words(&now[b..]) || head.trim().chars().count() < MIN_SENTENCE_CHARS {
            return None;
        }
        if !prev_bounds.iter().any(|&pb| crate::metrics::cer(head, &prev[..pb]) <= 0.1) {
            return None;
        }
        word_ends.iter().find(|&&(o, _)| o >= b).map(|&(_, t)| (b, t))
    })
}

#[derive(Default)]
struct Utterance {
    // (absolute start, duration in samples, normalized draft) for this open utterance only.
    turn_drafts: Vec<(usize, usize, String)>,
    last_asr: Option<(usize, Transcript)>,
    prev: Option<String>,
    // Early commits leave context in the current PCM window.
    overlap: Option<String>,
    draft: CaptionDraft,
}

impl Utterance {
    // Only the immediately preceding partial of the same audio window is eligible.
    fn protect_final(&mut self, start: usize, final_event: bool, transcript: Transcript) -> Transcript {
        if !final_event {
            self.last_asr = Some((start, transcript.clone()));
            return transcript;
        }
        let Some((previous_start, previous)) = self.last_asr.take() else { return transcript };
        if previous_start != start || previous.lang != transcript.lang {
            return transcript;
        }
        let mut chars = transcript.text.chars().filter(|c| c.is_alphanumeric());
        let Some(first) = chars.next() else { return transcript };
        if !chars.clone().all(|c| c == first) || chars.count() < 3 {
            return transcript;
        }
        let letters = previous.text.chars().filter(|c| c.is_alphanumeric());
        if letters.clone().count() >= 10 && letters.collect::<std::collections::HashSet<_>>().len() >= 6 {
            previous
        } else {
            transcript
        }
    }
}

#[test]
fn review_f1_same_window_only() {
    let transcript = |text: &str| Transcript { text:text.into(), lang:"ja".into(), word_starts:vec![], word_ends:vec![] };
    let good = "料理の準備をするから、そこで休んでてくれ";
    for (draft, end, final_text, expected) in [
        (good, 0, "あ、あ、あ、あ。", good),
        (good, 1, "あ、あ、あ、あ。", "あ、あ、あ、あ。"),
        (good, 0, "あああ", "あああ"),
        (good, 0, "ああああ、危ない", "ああああ、危ない"),
        ("ハハハハハハハハハハ", 0, "ああああ", "ああああ"),
    ] {
        let mut u=Utterance::default();
        u.protect_final(0,false,transcript(draft));
        assert_eq!(u.protect_final(end,true,transcript(final_text)).text,expected);
        assert_eq!(u.protect_final(0,true,transcript("ああああ")).text,"ああああ");
    }
}

#[derive(Default)]
struct CaptionDraft {
    zh_hant: Option<String>,
}

impl CaptionDraft {
    fn accept(&mut self, traditional: bool, text: &str) -> bool {
        if traditional && self.zh_hant.as_ref().is_some_and(|old| !text.starts_with(old)) {
            return false;
        }
        self.zh_hant = traditional.then(|| text.to_owned());
        true
    }
}

#[derive(Default)]
struct CommitCursor {
    // Absolute sample boundary, independent of the current utterance.
    committed: usize,
    // Only a successful forced split can carry timed text to the next window.
    split_tail: Option<(usize, String)>,
}

mod deferred;

/// One producer/consumer pair per session. A marker travels with each queued
/// final (including split events) and is released on dequeue or send failure.
#[derive(Clone, Default)]
pub struct FinalQueue(std::sync::Arc<std::sync::atomic::AtomicUsize>);

pub struct FinalMarker(FinalQueue);

impl FinalQueue {
    #[must_use]
    pub fn track(&self, event: &Event) -> Option<FinalMarker> {
        event.is_final().then(|| {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            FinalMarker(self.clone())
        })
    }

    fn waiting(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::SeqCst) != 0
    }
}

impl Drop for FinalMarker {
    fn drop(&mut self) {
        let FinalQueue(count) = &self.0;
        count.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

pub struct Session {
    pub finals: FinalQueue,
    pub stream_drafts: bool,
    last_translation: std::cell::RefCell<Option<(String,String)>>,
    pub protect_turns: bool,
    defer_translation: bool,
    commit: Option<Commit>,
    pub cfg: SessionConfig,
    pub entries: Vec<Entry>,
    review_audio: Option<Vec<(usize, Range<usize>)>>,
    history: Vec<(String, String)>,
    next_id: u64,
    utterance: Utterance,
    cursor: CommitCursor,
    pos_ms: u64,
    /// Commit sentences before the endpointer's final (see `handle`). On by default.
    pub early_commit: bool,
    /// How many times sentences were committed before the final.
    pub early_commits: usize,
    /// Separate confirmed speakers inside a jointly transcribed utterance at finalization.
    pub speaker_commit: bool,
    /// How many times that happened.
    pub speaker_commits: usize,
    /// Tells speakers apart when set.
    pub embedder: Option<Box<dyn Embedder>>,
    /// Finds changes of speaker inside a draft (with `speaker_commit` and an embedder).
    pub segmenter: Option<Box<dyn Segmenter>>,
    /// Seconds spent in the segmenter.
    pub segment_s: f64,
    pub speakers: Clusterer,
    /// Seconds spent embedding.
    pub embed_s: f64,
}

type Commit = Box<dyn FnMut(&Entry, Option<Range<usize>>) + Send>;

impl Session {
    /// Publish an entry and its exact PCM range before notifying caption subscribers.
    pub fn on_commit(&mut self, commit: impl FnMut(&Entry, Option<Range<usize>>) + Send + 'static) {
        self.commit = Some(Box::new(commit));
    }

    pub fn new(cfg: SessionConfig) -> Self {
        Self { last_translation: Default::default(), protect_turns: false, stream_drafts: false, finals: FinalQueue::default(), cfg, defer_translation: false, commit: None, entries: vec![], review_audio: None, history: vec![], next_id: 0, utterance: Utterance::default(), cursor: CommitCursor::default(), pos_ms: 0, early_commit: true, early_commits: 0, speaker_commit: false, speaker_commits: 0, embedder: None, segmenter: None, segment_s: 0.0, speakers: Clusterer::default(), embed_s: 0.0 }
    }

    pub fn retain_review_audio(&mut self) {
        self.review_audio = Some(Vec::new());
    }

    pub fn take_review_audio(&mut self) -> Vec<(usize, Range<usize>)> {
        self.review_audio.as_mut().map(std::mem::take).unwrap_or_default()
    }

    /// Advance the wall clock used for history timestamps (call with every captured chunk).
    pub fn tick(&mut self, samples: usize) {
        self.pos_ms += (samples * 1000 / RATE) as u64;
    }

    /// Glossary source terms, then the previous sentence; the front is cut first when too long.
    pub fn asr_prompt(&self) -> String {
        self.asr_prompt_with_previous(true)
    }

    fn asr_prompt_with_previous(&self, include_previous: bool) -> String {
        let terms: Vec<&str> = self.cfg.glossary.iter().map(|(s, _)| s.as_str()).collect();
        let prev = match self.history.last() {
            // A standalone Japanese acknowledgement can bias Whisper to drop the next question.
            Some((src, _)) if include_previous && self.cfg.use_context
                && src.trim_end_matches(['。', '！', '？', '.', '!', '?', '…', ' ']) != "はい" =>
            {
                src.as_str()
            }
            _ => "",
        };
        // Whisper mimics the prompt's style, so the term list ends with a period to keep punctuation on.
        let p = match (terms.is_empty(), prev.is_empty()) {
            (true, _) => prev.to_string(),
            (false, true) => format!("{}.", terms.join(", ")),
            (false, false) => format!("{}. {prev}", terms.join(", ")),
        };
        let n = p.chars().count();
        p.chars().skip(n.saturating_sub(MAX_PROMPT_CHARS)).collect()
    }

    /// The caller supplies the gap before the next utterance's first event, so any
    /// recovered phrase is translated in order and can provide context to that utterance.
    pub fn recover_gap(&mut self, gap: &Gap, asr: &mut dyn Asr, mt: &mut dyn Translator, emit: &mut dyn FnMut(Caption)) -> Result<(), String> {
        if !self.cfg.recover_short_turns || self.cfg.source_lang.as_deref() != Some("ja")
            || self.utterance.prev.is_some() || self.utterance.draft.zh_hant.is_some()
        {
            return Ok(());
        }
        // The preceding speech is already in the retained PCM. Repeating it in
        // the prompt can steer Whisper away from a short response in the gap.
        let prompt = self.asr_prompt_with_previous(false);
        // Vary both ends of the PCM window while keeping the entire gap in view.
        let trim_right = (gap.pcm.len() + gap.start - gap.range.end).min(gap.offset * 2) / 2;
        let first = asr.transcribe(&gap.pcm[..gap.pcm.len() - trim_right], Some("ja"), &prompt)?;
        let Some(a) = gap.text(&first, 0) else { return Ok(()) };
        let key = normalized(a.text);
        // For a longer gap with substantial text, keep the left context and
        // try adding right context first. Try the shifted start if that view
        // misses or disagrees. Shorter gaps keep their existing probe order.
        let full = if gap.range.len() >= RATE * 3 / 2 && key.chars().count() >= 7 {
            Some(asr.transcribe(&gap.pcm, Some("ja"), &prompt))
        } else {
            None
        };
        let full_text = full.as_ref().and_then(|t| t.as_ref().ok()).and_then(|t| gap.text(t, 0));
        let confirmed_early = full_text.as_ref().is_some_and(|c| c.near(&a) && normalized(c.text) == key);
        let shifted;
        let final_decode;
        let accepted = if confirmed_early {
            a
        } else {
            shifted = asr.transcribe(&gap.pcm[gap.offset..], Some("ja"), &prompt)?;
            let Some(b) = gap.text(&shifted, gap.offset) else { return Ok(()) };
            let second_key = normalized(b.text);
            if key == second_key && a.near(&b) {
                a
            } else {
                // One complete reading needs a second vote, including its onset
                // and approximate time. Reuse the wider decode if we tried it.
                let lengths = (key.chars().count(), second_key.chars().count());
                if lengths.0.max(lengths.1) < 7 || lengths.0.abs_diff(lengths.1) > 2 {
                    return Ok(());
                }
                let c = match &full {
                    Some(Ok(t)) => gap.text(t, 0),
                    Some(Err(err)) => return Err(err.clone()),
                    None => {
                        final_decode = asr.transcribe(&gap.pcm, Some("ja"), &prompt)?;
                        gap.text(&final_decode, 0)
                    }
                };
                let Some(c) = c else { return Ok(()) };
                let confirmed_key = normalized(c.text);
                if confirmed_key == key && c.near(&a) {
                    a
                } else if confirmed_key == second_key && c.near(&b) {
                    b
                } else {
                    return Ok(());
                }
            }
        };
        let accepted_key = normalized(accepted.text);
        if self.history.iter().any(|(text, _)| normalized(text).contains(&accepted_key)) {
            return Ok(());
        }
        let from = accepted.samples.start;
        let to = accepted.samples.end;
        let audio = Audio { start: from, pcm: &gap.pcm[from - gap.start..to - gap.start], skip: 0, word_ends: &[] };
        self.finalize(accepted.text.to_owned(), "ja".into(), (from * 1000 / RATE) as u64, (to * 1000 / RATE) as u64, audio, mt, emit)?;
        log::info!("Recovered short dialogue between endpoint events");
        Ok(())
    }

    /// A final (the endpointer heard a pause) is committed right away, even without sentence-ending punctuation.
    /// Holding it for the rest of the sentence made captions pile up to 150+ chars and 20+ s whenever Whisper
    /// left out punctuation, which it usually does for Korean.
    ///
    /// Speakers rarely pause between sentences (on a 5 min English talk, 79 of 98 sentence ends inside an
    /// utterance had under 100 ms of silence), so waiting for the final held 4-7 sentences back and then showed
    /// them at once. Instead, a sentence two partials in a row agree on is committed right away and the audio
    /// before it is dropped (`committed()`). Whisper's word times are rough, and cutting right at the last word
    /// lost or garbled the words around the cut, so the cut is a second early and the committed words heard
    /// again are removed from later transcripts by matching the text.
    pub fn handle(&mut self, ev: Event, asr: &mut dyn Asr, mt: &mut dyn Translator, emit: &mut dyn FnMut(Caption)) -> Result<(), String> {
        // All terminal paths (including filtered, consumed and failed ones) retire
        // the draft. History and the committed sample boundary belong to the session.
        let terminal = ev.is_final();
        if self.defer_translation && !terminal { return Ok(()); }
        let split = matches!(ev, Event::Split { .. });
        let result = self.process_event(ev, None, asr, mt, emit);
        if terminal {
            self.utterance = Utterance::default();
            if !split || result.is_err() {
                self.cursor.split_tail = None;
            }
        }
        result
    }

    fn process_event(&mut self, ev: Event, decoded: Option<Transcript>, asr: &mut dyn Asr, mt: &mut dyn Translator, emit: &mut dyn FnMut(Caption)) -> Result<(), String> {
        let carried = if ev.is_final() { self.cursor.split_tail.take() } else { None };
        let (mut pcm, mut start, fin, split_overlap) = match ev {
            Event::Partial { pcm, start } => (pcm, start, false, 0),
            Event::Final { pcm, start } => (pcm, start, true, 0),
            Event::Split { pcm, start, overlap } => (pcm, start, true, overlap),
        };
        if start < self.cursor.committed {
            let skip = self.cursor.committed - start;
            if skip >= pcm.len() {
                return Ok(());
            }
            pcm.drain(..skip);
            start = self.cursor.committed;
        }
        let t = match decoded {
            Some(t) => t,
            None => asr.transcribe(&pcm, self.cfg.source_lang.as_deref(), &self.asr_prompt())?,
        };
        let t = if self.cfg.review_f1 && self.cfg.source_lang.as_deref() == Some("ja") && split_overlap == 0 {
            self.utterance.protect_final(start, fin, t)
        } else {
            self.utterance.last_asr = None;
            t
        };
        let repeated = carried.as_ref().or(self.cursor.split_tail.as_ref()).map_or(0, |(end, tail)| {
            let carried = end.saturating_sub(start);
            if carried > 0 && t.text.starts_with(tail)
                && t.word_ends.iter().any(|&(o, at)| o == tail.len() && at <= carried)
            {
                tail.len()
            } else {
                0
            }
        });
        if is_hallucination(&t.text) {
            return Ok(());
        }
        let (mut text, mut word_ends, mut word_starts) = (t.text, t.word_ends, t.word_starts);
        // Audio before this belongs to words already emitted in a prior caption.
        let mut skip = 0;
        if repeated > 0 || self.utterance.overlap.is_some() {
            let remaining = &text[repeated..];
            let cut_overlap = self.utterance.overlap.as_ref().map_or(0, |ov| strip_overlap(ov, remaining));
            let rest = remaining[cut_overlap..].trim_start().to_string();
            let cut = text.len() - rest.len();
            skip = word_ends.iter().filter(|&&(o, _)| o <= cut && cut > 0).map(|&(_, t)| t).max().unwrap_or(0);
            word_ends.retain_mut(|(o, _)| {
                if *o <= cut { return false; }
                *o -= cut;
                true
            });
            word_starts.retain_mut(|(o, _)| {
                if *o < cut { return false; }
                *o -= cut;
                true
            });
            text = rest;
        }
        if !has_words(&text) {
            return Ok(());
        }
        // History timestamps follow the wall clock (`tick`); the event's audio ends about now.
        let pos_ms = self.pos_ms;
        let ago = move |samples: usize| pos_ms.saturating_sub((samples * 1000 / RATE) as u64);
        let start_ms = ago(pcm.len());
        let detect_speakers = split_overlap == 0 && self.speaker_commit && self.embedder.is_some() && !word_starts.is_empty();
        if self.protect_turns && detect_speakers && skip == 0 && !self.defer_translation {
            if let Some((at, head, tail)) = self.confirm_turn(start, &pcm, asr)
                .or_else(|| self.recover_answer(start, &pcm, &text, &word_starts, asr)) {
                let boundary = ago(pcm.len() - at);
                let audio = Audio { start, pcm: &pcm[..at], skip: 0, word_ends: &head.word_ends };
                self.finalize(head.text, head.lang, start_ms, boundary, audio, mt, emit)?;
                self.utterance = Utterance::default();
                self.cursor.committed = start + at;
                self.speaker_commits += 1;
                if fin {
                    let audio = Audio { start: start + at, pcm: &pcm[at..], skip: 0, word_ends: &tail.word_ends };
                    return self.finalize(tail.text, tail.lang, boundary, pos_ms, audio, mt, emit);
                }
                // Start a fresh row with the already checked tail. The new draft history is empty.
                let rest = Event::Partial { start: start + at, pcm: pcm[at..].to_vec() };
                return self.process_event(rest, Some(tail), asr, mt, emit);
            }
            if fin {
                if let Some(verified) = self.confirm_brief_reply(start, &pcm, &text, asr) {
                    text = verified.text;
                    word_starts = verified.word_starts;
                    word_ends = verified.word_ends;
                }
            }
            if !fin {
                self.utterance.turn_drafts.push((start, pcm.len(), Self::turn_text(&text)));
            }
        }
        if fin {
            // Keep both voices in one Whisper decode. Use the embeddings as independent
            // confirmation before allocating the words to speakers.
            if detect_speakers {
                if let Some((change, b)) = self.speaker_cut(&pcm, skip, &text, &word_starts, text.len()) {
                    let (head, tail) = text.split_at(b);
                    let head_words: WordTimes = word_ends.iter().copied().filter(|&(o, _)| o <= b).collect();
                    let tail_words: WordTimes = word_ends.iter().copied().filter(|&(o, _)| o > b)
                        .map(|(o, sample)| (o - b, sample.saturating_sub(change))).collect();
                    let boundary_ms = ago(pcm.len() - change);
                    let head_audio = Audio { start, pcm: &pcm[..change], skip, word_ends: &head_words };
                    let tail_audio = Audio { start: start + change, pcm: &pcm[change..], skip: 0, word_ends: &tail_words };
                    self.finalize(head.trim_end().to_owned(), t.lang.clone(), start_ms, boundary_ms, head_audio, mt, emit)?;
                    self.finalize(tail.to_owned(), t.lang, boundary_ms, self.pos_ms, tail_audio, mt, emit)?;
                    self.speaker_commits += 1;
                    log::info!("speaker change finalized within one transcript");
                    return Ok(());
                }
            }
            let split_tail = if split_overlap > 0 {
                let boundary = pcm.len().saturating_sub(split_overlap);
                word_ends.iter().rev().find(|&&(o, at)| at <= boundary && o < text.len())
                    .map(|&(o, _)| (start + pcm.len(), text[o..].trim().to_owned()))
                    .filter(|(_, tail)| !tail.is_empty())
            } else { None };
            let audio = Audio { start, pcm: &pcm, skip, word_ends: &word_ends };
            self.finalize(text, t.lang, start_ms, self.pos_ms, audio, mt, emit)?;
            self.cursor.split_tail = split_tail;
            return Ok(());
        }
        // Where the draft's own audio starts in `pcm`.
        let mut draft_from = skip;
        let prev = self.utterance.prev.take().filter(|_| self.early_commit);
        let stable = prev.and_then(|prev| stable_head(&prev, &text, &word_ends)).filter(|&(_, end)| end > 0 && end <= pcm.len());
        // Keep an early sentence commit unless a confirmed change would put some of
        // that sentence's words on the next speaker's row. A change at the sentence
        // boundary or in the still-open tail can use the already buffered audio.
        let stable = stable.filter(|&(b, _)| {
            !detect_speakers || self.speaker_cut(&pcm, skip, &text, &word_starts, b).is_none()
        });
        if let Some((b, end)) = stable {
            let (head, tail) = (text[..b].trim().to_string(), text[b..].trim().to_string());
            let head_words: WordTimes = word_ends.iter().copied().filter(|&(o, _)| o <= b).collect();
            let audio = Audio { start, pcm: &pcm[..end], skip, word_ends: &head_words };
            self.finalize(head.clone(), t.lang.clone(), start_ms, ago(pcm.len() - end), audio, mt, emit)?;
            let cut = end.saturating_sub(RATE);
            if cut > 0 {
                // The committed words after the cut are heard again.
                let from = word_ends.iter().rfind(|&&(o, t)| t <= cut && o <= b).map_or(0, |&(o, _)| o);
                self.utterance.overlap = Some(text[from..b].trim().to_string());
                self.cursor.committed = start + cut;
            } else {
                // Within a second of the last cut: keep the audio; all of it is heard again.
                self.utterance.overlap = Some(match self.utterance.overlap.take() {
                    Some(o) => format!("{o} {head}"),
                    None => head,
                });
            }
            self.early_commits += 1;
            draft_from = end;
            text = tail;
        }
        self.utterance.prev = Some(text.clone());
        // Not final yet: show a draft translation under the same id. The source is sent together with it,
        // because a caption without a translation would blank the previous draft in the overlay.
        // A draft of an unfinished fragment can come back empty or as just "…"; showing it would replace a readable one.
        if !has_words(&text) {
            return Ok(());
        }
        // A final may have arrived during ASR. Preserve early commits and
        // recognition history above, skipping only this speculative MT call.
        if self.finals.waiting() { return Ok(()); }
        // Only suppress the unstable second draft. Keep its ASR history.
        if self.protect_turns && self.utterance.turn_drafts.len()==2 &&
            self.entries.last().is_some_and(|e|e.source.ends_with(['?','？']) && (start/16) as u64<=e.end_ms+1800) {
            let (o,n,first)=&self.utterance.turn_drafts[0];
            let now=Self::turn_text(&text);
            if *o==start && *n<=RATE && (2..=4).contains(&first.chars().count()) &&
                now.chars().count()<=4 && !now.starts_with(first) && !ends_sentence(&text) &&
                word_starts.iter().any(|&(_,t)|t>=RATE) && pcm.len()<2*RATE {
                return Ok(());
            }
        }
        // Stream speculative text only for the opt-in progressive live mode.
        let preview = self.stream_drafts && self.cfg.review_progressive;
        let mut buffer = String::new();
        let translation = self.translate(&text, &t.lang, mt, &mut |piece| {
            if preview {
                buffer.push_str(piece);
                if has_words(&buffer) {
                    emit(Caption { id: self.next_id, stage: Stage::Streaming, lang: t.lang.clone(),
                        source: text.clone(), translation: buffer.clone(), speaker: None, color: None });
                }
            }
        })?;
        if has_words(&translation) {
            let zh_hant = self.target_lang(&t.lang) == "zh-hant";
            if !self.utterance.draft.accept(zh_hant && !self.cfg.review_progressive, &translation) {
                return Ok(());
            }
            let speaker = self.draft_speaker(&pcm[draft_from.min(pcm.len())..]);
            let color = speaker.and_then(|s| self.speakers.color(s));
            emit(Caption { id: self.next_id, stage: Stage::Partial, lang: t.lang, source: text, translation, speaker, color });
        }
        Ok(())
    }

    fn turn_text(text: &str) -> String {
        text.chars().filter(|c| c.is_alphanumeric()).collect()
    }

    // Only a stand-alone cough that conflicts with a brief answer immediately after a question.
    fn confirm_brief_reply(&self, start: usize, pcm: &[f32], current: &str, asr: &mut dyn Asr) -> Option<Transcript> {
        if !(RATE * 4 / 5..=RATE * 3 / 2).contains(&pcm.len())
            || !matches!(Self::turn_text(current).as_str(), "コホン" | "ゴホン" | "ゴホッ" | "コホッ") {
            return None;
        }
        let previous = self.entries.last()?;
        let gap = (start / 16) as u64;
        let end = previous.srt_audio_ms?[1];
        if !previous.source.trim_end().ends_with(['?', '？']) || gap < end || gap - end > 1200 {
            return None;
        }
        let [(origin, draft_len, draft)] = self.utterance.turn_drafts.as_slice() else { return None };
        if *origin != start || !(RATE / 2..=RATE * 3 / 4).contains(draft_len)
            || !matches!(draft.as_str(), "ああ" | "はい" | "ええ" | "うん") {
            return None;
        }
        // Two different end frames must independently reproduce the actual draft.
        let mut confirmed = None;
        let prompt = self.asr_prompt();
        for n in [draft_len.checked_sub(512)?, *draft_len + 512] {
            let test = asr.transcribe(pcm.get(..n)?, self.cfg.source_lang.as_deref(), &prompt).ok()?;
            if Self::turn_text(&test.text) != *draft || !ends_sentence(&test.text)
                || test.word_starts.is_empty() || is_hallucination(&test.text) {
                return None;
            }
            confirmed = Some(test);
        }
        confirmed
    }

    fn recover_answer(&mut self, start:usize, pcm:&[f32], text:&str, words:&WordTimes, asr:&mut dyn Asr) -> Option<(usize,Transcript,Transcript)> {
        if pcm.len()<RATE*2 {return None;}
        let prev=self.entries.last()?;
        if !prev.source.trim_end().ends_with(['?','？']) || (start/16) as u64 > prev.end_ms + 1800 {return None;}
        let (origin,end,short)=self.utterance.turn_drafts.first()?;
        if *origin!=start || *end>RATE || !(2..=4).contains(&short.chars().count()){return None;}
        // Require confirmation at a punctuation boundary in a later decode.
        let split=text.find(['、','。','！','？',',','!','?'])?;
        if Self::turn_text(&text[..split]) != *short {return None;}
        let rest=Self::turn_text(&text[split..]);
        if rest.chars().count()<4{return None;}
        let next=words.iter().find(|&&(o,_)| o>split)?.1;
        if next<*end+RATE/5 || next>RATE*3/2 || next+RATE/2>pcm.len(){return None;}
        let at=(next-RATE/5)/16*16;
        let lang=self.cfg.source_lang.as_deref();
        let prompt=self.asr_prompt();
        let head=asr.transcribe(&pcm[..*end],lang,&prompt).ok()?;
        if Self::turn_text(&head.text)!=*short || !head.text.ends_with(['。','!','?','！','？']) || is_hallucination(&head.text){return None;}
        let tail=asr.transcribe(&pcm[at..],lang,&prompt).ok()?;
        let key=Self::turn_text(&tail.text);
        if key.starts_with(short) || is_hallucination(&tail.text) ||
            !key.chars().take(3).eq(rest.chars().take(3)) {return None;}
        Some((at,head,tail))
    }

    // A failed or ambiguous recheck leaves the normal transcript and commit cursor untouched.
    fn confirm_turn(&mut self, start: usize, pcm: &[f32], asr: &mut dyn Asr) -> Option<(usize, Transcript, Transcript)> {
        if pcm.len() < 2 * RATE || self.utterance.turn_drafts.is_empty() {
            return None;
        }
        let (frames, step) = self.segmenter.as_mut()?.segment(pcm).ok()?;
        let (change, _) = crate::speaker::voice_turn(&frames, step, RATE * 3 / 5, RATE * 2 / 5)?;
        // Use a common millisecond boundary for both SRT ranges.
        let ms = RATE / 1000;
        let at = (((start + change + ms / 2) / ms) * ms).checked_sub(start)?;
        if at < RATE || at + RATE > pcm.len() || !self.different_speakers(pcm, 0, at) {
            return None;
        }
        let lang = self.cfg.source_lang.as_deref();
        let prompt = self.asr_prompt();
        let head = asr.transcribe(&pcm[..at], lang, &prompt).ok()?;
        let key = Self::turn_text(&head.text);
        let count = key.chars().count();
        if count < 2 || is_hallucination(&head.text) {
            return None;
        }
        let matches = self.utterance.turn_drafts.iter().any(|(origin, end, old)| {
            *origin == start && end.abs_diff(at) <= RATE &&
                (old == &key || (count >= 5 && crate::metrics::cer(old, &key) <= 0.2))
        });
        if !matches {
            return None;
        }
        let tail = asr.transcribe(&pcm[at..], lang, &prompt).ok()?;
        if !has_words(&tail.text) || is_hallucination(&tail.text) || Self::turn_text(&tail.text).starts_with(&key) {
            return None;
        }
        Some((at, head, tail))
    }

    /// A candidate change in the part which is still open, in original PCM samples.
    fn detect_turn(&mut self, pcm: &[f32], from: usize) -> Option<(usize, usize)> {
        const MIN_VOICE: usize = RATE * 3 / 4;
        let from = from.max(pcm.len().saturating_sub(10 * RATE));
        let segmenter = self.segmenter.as_mut()?;
        if pcm.len().saturating_sub(from) < 2 * MIN_VOICE {
            return None;
        }
        let t0 = std::time::Instant::now();
        let result = segmenter.segment(&pcm[from..]);
        self.segment_s += t0.elapsed().as_secs_f64();
        let (frames, step) = result.map_err(|e| log::warn!("speaker segmentation: {e}")).ok()?;
        crate::speaker::voice_turn(&frames, step, MIN_VOICE, MIN_VOICE)
            .map(|(change, talked)| (from + change, talked))
    }

    /// Text is allocated only after Whisper hears both turns. Put the first aligned word
    /// near the change on the next row. Every recognized character stays on one of the rows.
    fn speaker_cut(
        &mut self, pcm: &[f32], from: usize, text: &str, starts: &[(usize, usize)], before: usize,
    ) -> Option<(usize, usize)> {
        const MARGIN: usize = RATE / 25;
        let (change, talked) = self.detect_turn(pcm, from)?;
        let earliest = change.saturating_sub(MARGIN);
        let first = starts.iter().find(|&&(o, at)| text.is_char_boundary(o) && o < text.len() && at >= earliest);
        let &(cut, at) = first?;
        if cut >= before || !has_words(&text[cut..before]) || at > change + RATE / 3
            || !starts.iter().any(|&(o, at)| o < cut && at + RATE / 3 < change)
        {
            return None;
        }
        let head = text[..cut].trim();
        let chars = head.chars().filter(|c| c.is_alphanumeric()).count();
        let words = head.split_whitespace().count();
        let seconds = talked as f32 / RATE as f32;
        let covers_head = if words > 1 { words as f32 >= seconds } else { chars as f32 >= 2.5 * seconds };
        if chars < 3 || !covers_head {
            return None;
        }
        self.different_speakers(pcm, from, change).then_some((change, cut))
    }

    fn different_speakers(&mut self, pcm: &[f32], from: usize, change: usize) -> bool {
        const MAX: usize = 4 * RATE;
        let min = (self.speakers.cfg.min_embed_s * RATE as f32) as usize;
        if change.saturating_sub(from) < min || pcm.len().saturating_sub(change) < min {
            return false;
        }
        let Some(embedder) = self.embedder.as_mut() else { return false };
        let head = &pcm[from.max(change.saturating_sub(MAX))..change];
        let tail = &pcm[change..pcm.len().min(change + MAX)];
        let t0 = std::time::Instant::now();
        let (h, t) = (embedder.embed(head), embedder.embed(tail));
        self.embed_s += t0.elapsed().as_secs_f64();
        match (h, t) {
            (Ok(h), Ok(t)) => crate::speaker::voice_similarity(&h, &t)
                .is_some_and(|similarity| similarity < self.speakers.cfg.assign),
            _ => false,
        }
    }

    /// Who is speaking in a draft, from its most recent audio (the draft follows the current speaker, and its last
    /// seconds are cheap to embed); nothing is learned from it. Too little audio keeps the last speaker.
    fn draft_speaker(&mut self, pcm: &[f32]) -> Option<u32> {
        const RECENT: usize = 6 * RATE;
        let embedder = self.embedder.as_mut()?;
        let pcm = &pcm[pcm.len().saturating_sub(RECENT)..];
        let dur = pcm.len() as f32 / RATE as f32;
        if dur < self.speakers.cfg.min_embed_s {
            return self.speakers.last();
        }
        let t0 = std::time::Instant::now();
        let emb = embedder.embed(pcm).ok();
        self.embed_s += t0.elapsed().as_secs_f64();
        self.speakers.peek(emb.as_deref(), dur)
    }

    /// The speaker of `audio.pcm[from..to]`; None without an embedder. A failed embedding is treated as too short.
    fn label(&mut self, audio: &Audio, from: usize, to: usize) -> Option<u32> {
        let embedder = self.embedder.as_mut()?;
        let pcm = &audio.pcm[from..to];
        let dur = pcm.len() as f32 / RATE as f32;
        let emb = if dur >= self.speakers.cfg.min_embed_s {
            let t0 = std::time::Instant::now();
            let e = embedder.embed(pcm).map_err(|e| log::warn!("speaker embedding: {e}")).ok();
            self.embed_s += t0.elapsed().as_secs_f64();
            e
        } else {
            None
        };
        self.speakers.assign(emb.as_deref(), dur).0
    }

    /// Stream position (samples) up to which audio is committed; the endpointer can drop it.
    pub fn committed(&self) -> usize {
        self.cursor.committed
    }

    fn target_lang(&self, lang: &str) -> &str {
        // Whisper reports "zh" while PLaMo's target codes are "zh-hans" / "zh-hant", so compare the base language.
        if lang.split('-').next() == self.cfg.target_lang.split('-').next() {
            &self.cfg.alt_target_lang
        } else {
            &self.cfg.target_lang
        }
    }

    fn translate(&self, text: &str, lang: &str, mt: &mut dyn Translator, on_piece: &mut dyn FnMut(&str)) -> Result<String, String> {
        let target = self.target_lang(lang);
        let corrected = if self.cfg.senshi_correction && lang == "ja" && target == "zh-hant" {
            self.cfg.glossary.iter().find(|(s,t)| s == "センシ" && !t.trim().is_empty()).map(|(_,name)| {
                let recent = self.cfg.use_context && self.history.iter().rev().take(3)
                    .any(|(s,t)| s.contains("センシ") || t.contains(name.as_str()));
                senshi::correct(text, recent)
            })
        } else { None };
        let text = corrected.as_deref().unwrap_or(text);
        // Only matching entries, so a long glossary neither bloats the prompt nor leaks unrelated terms.
        let glossary: Vec<_> = self.cfg.glossary.iter().filter(|(s, _)| text.contains(s.as_str())).cloned().collect();
        let req = TranslateRequest {
            text,
            // PLaMo has no plain "zh" code, and Whisper cannot tell Simplified from Traditional; let PLaMo detect it.
            source_lang: (lang != "zh").then_some(lang),
            target_lang: target,
            form: if target == "ja" { self.cfg.form } else { None },
            context: Some(&self.cfg.topic),
            history: if self.cfg.use_context { &self.history } else { &[] },
            glossary: &glossary,
        };
        let key = (self.protect_turns && !self.defer_translation).then(|| crate::pfml::build(&req));
        if let Some(ref key) = key {
            if let Some((_, value)) = self.last_translation.borrow().as_ref().filter(|(old,_)| old == key) {
                on_piece(value);
                return Ok(value.clone());
            }
        }
        let value = mt.translate(&req, on_piece)?.trim().to_owned();
        if let Some(key) = key {
            if mt.completed() && !value.is_empty() {
                self.last_translation.replace(Some((key,value.clone())));
            }
        }
        Ok(value)
    }

    /// One caption per sentence: the first replaces the draft (same id), the rest follow with new ids.
    /// History timestamps are spread over the utterance by sentence length.
    /// Each sentence's audio, from the word times (or by length without them), labels its speaker.
    #[allow(clippy::too_many_arguments)]
    fn finalize(&mut self, text: String, lang: String, start_ms: u64, end_ms: u64, audio: Audio, mt: &mut dyn Translator, emit: &mut dyn FnMut(Caption)) -> Result<(), String> {
        // Preserve actual ASR punctuation until the offline grouping pass.
        let sentences = if self.defer_translation {
            split_sentences(&text)
        } else {
            split_sentences(&punctuate(&text, &lang))
        };
        let total: usize = sentences.iter().map(|s| s.chars().count()).sum::<usize>().max(1);
        let span = end_ms.saturating_sub(start_ms);
        let ends = sentence_ends(&text, &sentences);
        let n = audio.pcm.len();
        let mut seg_start = audio.skip.min(n);
        let mut done = 0;
        for (k, source) in sentences.into_iter().enumerate() {
            let seg_end = match ends.get(k) {
                _ if k + 1 == ends.len() => n,
                Some(&b) => audio.word_ends.iter().find(|&&(o, _)| o >= b).map_or(b * n / text.len().max(1), |&(_, t)| t),
                None => n,
            }
            .clamp(seg_start, n);
            let speaker = self.label(&audio, seg_start, seg_end);
            let from = start_ms + span * done as u64 / total as u64;
            done += source.chars().count();
            let to = start_ms + span * done as u64 / total as u64;
            let color = speaker.and_then(|s| self.speakers.color(s));
            let mut cap = Caption { id: self.next_id, stage: Stage::Streaming, lang: lang.clone(), source, translation: String::new(), speaker, color };
            if !self.defer_translation {
                let hold_draft = self.utterance.draft.zh_hant.is_some() && self.target_lang(&lang) == "zh-hant";
                let mut acc = String::new();
                cap.translation = self.translate(&cap.source, &cap.lang, mt, &mut |piece| {
                    if !hold_draft {
                        acc.push_str(piece);
                        emit(Caption { translation: acc.clone(), ..cap.clone() });
                    }
                })?;
            }
            cap.stage = Stage::Final;
            self.next_id += 1;
            self.utterance.draft.zh_hant = None;
            let range = (seg_start < seg_end).then(|| audio.start + seg_start..audio.start + seg_end);
            if let (Some(spans), Some(span)) = (&mut self.review_audio, &range) {
                spans.push((self.entries.len(), span.clone()));
            }
            let srt_audio_ms = if seg_start < seg_end {
                let start = (audio.start + seg_start) * 1000 / RATE;
                let end = ((audio.start + seg_end) * 1000).div_ceil(RATE);
                Some([start as u64, end as u64])
            } else {
                None
            };
            seg_start = seg_end;
            self.entries.push(Entry { start_ms: from, end_ms: to, lang: cap.lang.clone(), source: cap.source.clone(), translation: cap.translation.clone(), srt_audio_ms, speaker });
            if let Some(commit) = &mut self.commit {
                commit(self.entries.last().unwrap(), range);
            }
            if self.defer_translation {
                cap.source = punctuate(&cap.source, &cap.lang);
            } else {
                emit(cap.clone());
            }
            self.history.push((cap.source, cap.translation));
            if self.history.len() > HISTORY {
                self.history.remove(0);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gap_recovery_preserves_final_entries_and_passes_translation_context() {
        struct TimedAsr {
            variants: std::collections::VecDeque<Transcript>,
            prompts: Vec<String>,
        }
        impl Asr for TimedAsr {
            fn transcribe(&mut self, _: &[f32], _: Option<&str>, prompt: &str) -> Result<Transcript, String> {
                self.prompts.push(prompt.to_owned());
                self.variants.pop_front().ok_or_else(|| "unexpected decode".into())
            }
        }
        let untimed = |text: &str| Transcript { text: text.into(), lang: "ja".into(), word_ends: vec![], word_starts: vec![] };
        let timed = |text: &str, offset: usize| Transcript {
            word_starts: text.char_indices().map(|(byte, _)| (byte, RATE * 2 / 3 + byte * 240 - offset)).collect(),
            ..untimed(text)
        };
        for (long, alternate, confirmation, agrees) in [
            (false, "手を回してください", None, true),
            (false, "足を伸ばして", None, false),
            (false, "足を回してください", Some("手を回してください"), true),
            (false, "手を回してくださ", Some("手を回してください"), true),
            (false, "足を回してください", Some("肩を回してください"), false),
            (true, "手を回してください", None, true),
            (true, "足を回してください", Some("手を回してください"), true),
            (true, "足を回してください", Some("肩を回してください"), false),
        ] {
            let next_start = if long { RATE * 3 } else { RATE * 2 };
            let mut audio = crate::gap_audio::GapAudio::new(15_000, 0.5);
            audio.push(&vec![0.1; RATE * 4]);
            audio.between(&Event::Final { pcm: vec![0.1; RATE], start: 0 });
            let gap = audio.between(&Event::Final { pcm: vec![0.1; RATE], start: next_start }).unwrap();
            let mut s = Session::new(SessionConfig {
                source_lang: Some("ja".into()), target_lang: "zh-hant".into(),
                recover_short_turns: true, ..Default::default()
            });
            s.retain_review_audio();
            let phrase = "手を回してください";
            let mut variants = std::collections::VecDeque::from([
                untimed("最初の台詞です。"), timed(phrase, 0),
                timed(alternate, if long { 0 } else { gap.offset }),
            ]);
            if let Some(text) = confirmation {
                variants.push_back(timed(text, if long { gap.offset } else { 0 }));
            }
            variants.push_back(untimed("次の台詞です。"));
            let mut a = TimedAsr {
                variants,
                prompts: vec![],
            };
            let mut mt = FakeMt(vec![]);
            let mut caps = vec![];
            s.tick(RATE);
            s.handle(Event::Final { pcm: vec![0.1; RATE], start: 0 }, &mut a, &mut mt, &mut |c| caps.push(c)).unwrap();
            let original = s.entries[0].source.clone();
            s.tick(next_start);
            s.recover_gap(&gap, &mut a, &mut mt, &mut |c| caps.push(c)).unwrap();
            s.handle(Event::Final { pcm: vec![0.1; RATE], start: next_start }, &mut a, &mut mt, &mut |c| caps.push(c)).unwrap();
            assert!(a.variants.is_empty());
            assert_eq!(s.entries[0].source, original);
            assert_eq!(s.entries.len(), if agrees { 3 } else { 2 });
            assert!(a.prompts[1..a.prompts.len() - 1].iter().all(String::is_empty));
            if agrees {
                assert_eq!(s.entries[1].source, "手を回してください。");
                assert!(mt.0[1].contains("h1 ") && mt.0[2].contains("h2 "));
                assert!(a.prompts.last().unwrap().contains(phrase));
                assert!(s.take_review_audio()[1].1.start >= RATE);
            } else {
                assert!(mt.0[1].contains("h1 "));
            }
            assert_eq!(caps.iter().filter(|c| c.stage == Stage::Final).count(), s.entries.len());
        }
    }

    /// Returns scripted texts and records the prompts it was given.
    struct FakeAsr(Vec<&'static str>, Vec<String>);
    impl Asr for FakeAsr {
        fn transcribe(&mut self, _: &[f32], _: Option<&str>, prompt: &str) -> Result<Transcript, String> {
            self.1.push(prompt.to_string());
            let text = self.0.remove(0).to_string();
            let kana = text.chars().any(|c| ('\u{3040}'..='\u{30ff}').contains(&c));
            let lang = if text.is_ascii() { "en" } else if kana { "ja" } else { "zh" }.to_string();
            // One word per second; Japanese has no spaces, so there four characters per second.
            let word_ends = if kana {
                text.char_indices().enumerate().map(|(n, (i, c))| (i + c.len_utf8(), (n + 1) * SEC / 4)).collect()
            } else {
                text.match_indices(' ').map(|(i, _)| i).chain(std::iter::once(text.len())).enumerate().map(|(n, o)| (o, (n + 1) * SEC)).collect()
            };
            let starts: Vec<_> = if kana {
                text.char_indices().map(|(o, _)| o).collect()
            } else {
                std::iter::once(0).chain(text.match_indices(' ').map(|(i, _)| i + 1)).collect()
            };
            let word_starts = starts.into_iter().enumerate().map(|(n, o)| (o, n * if kana { SEC / 4 } else { SEC })).collect();
            Ok(Transcript { text, lang, word_ends, word_starts })
        }
    }
    fn asr(texts: Vec<&'static str>) -> FakeAsr {
        FakeAsr(texts, vec![])
    }
    /// Records "src>dst h<history> <text> [glossary] {context}" per call.
    struct FakeMt(Vec<String>);
    impl Translator for FakeMt {
        fn translate(&mut self, r: &TranslateRequest, on: &mut dyn FnMut(&str)) -> Result<String, String> {
            let g: Vec<_> = r.glossary.iter().map(|(s, _)| s.as_str()).collect();
            self.0.push(format!("{}>{} h{} {} {:?} {:?}", r.source_lang.unwrap_or("auto"), r.target_lang, r.history.len(), r.text, g, r.context.unwrap_or("")));
            on("訳");
            on("文");
            Ok("訳文".into())
        }
    }
    const SEC: usize = 16000;
    fn fin(s: &mut Session, a: &mut FakeAsr, mt: &mut FakeMt, caps: &mut Vec<Caption>) {
        s.handle(Event::Final { pcm: vec![0.0; SEC], start: 0 }, a, mt, &mut |c| caps.push(c)).unwrap();
    }

    #[test]
    fn deferred_capture_never_calls_translation_or_emits_captions() {
        let mut s = Session::new(SessionConfig::default());
        s.defer_translation();
        let (mut a, mut mt, mut caps) = (asr(vec!["もしあの時"]), FakeMt(vec![]), vec![]);
        s.handle(Event::Partial { pcm: vec![0.0; SEC], start: 0 }, &mut a, &mut mt, &mut |_| panic!()).unwrap();
        fin(&mut s, &mut a, &mut mt, &mut caps);
        assert!(mt.0.is_empty() && caps.is_empty());
        assert_eq!(s.entries[0].source, "もしあの時");
        assert!(s.entries[0].translation.is_empty());
    }

    #[test]
    fn final_streams_then_records_history_and_routes_language() {
        let cfg = SessionConfig::default();
        assert_eq!((cfg.target_lang.as_str(), cfg.alt_target_lang.as_str()), ("en", "ja"), "English is the default target, Japanese the fallback when the speech is already English");
        let mut s = Session::new(cfg);
        let (mut a, mut mt, mut caps) = (asr(vec!["Hello there.", "Thank you for watching!", "こんにちは。"]), FakeMt(vec![]), vec![]);
        for _ in 0..3 {
            fin(&mut s, &mut a, &mut mt, &mut caps);
        }
        let stages: Vec<_> = caps.iter().map(|c| c.stage).collect();
        assert_eq!(stages, [Stage::Streaming, Stage::Streaming, Stage::Final, Stage::Streaming, Stage::Streaming, Stage::Final]);
        assert_eq!(caps[1].translation, "訳文");
        assert!(mt.0[0].starts_with("en>ja h0") && mt.0[1].starts_with("ja>en h1"), "hallucination dropped; English speech is already the target so it goes to the alternate language, Japanese speech to the target, with context: {:?}", mt.0);
        assert_eq!(s.entries.len(), 2);
    }

    #[test]
    fn chinese_speech_matches_a_script_specific_chinese_target() {
        let cfg = SessionConfig { target_lang: "zh-hant".into(), alt_target_lang: "ja".into(), ..Default::default() };
        let mut s = Session::new(cfg);
        let (mut a, mut mt, mut caps) = (asr(vec!["Hello there.", "今天天氣很好。"]), FakeMt(vec![]), vec![]);
        fin(&mut s, &mut a, &mut mt, &mut caps);
        fin(&mut s, &mut a, &mut mt, &mut caps);
        assert!(mt.0[0].starts_with("en>zh-hant ") && mt.0[1].starts_with("auto>ja "), "zh speech goes to the alt target, PLaMo detects the script: {:?}", mt.0);
    }

    #[test]
    fn waiting_finals_skip_only_draft_translation_in_their_session() {
        let mut s = Session::new(SessionConfig::default());
        let other = Session::new(SessionConfig::default());
        let partial = || Event::Partial { pcm: vec![0.0; SEC], start: 0 };
        let end = || Event::Final { pcm: vec![0.0; SEC], start: 0 };
        assert!(s.finals.track(&partial()).is_none());
        let first = s.finals.track(&end()).unwrap();
        let second = s.finals.track(&end()).unwrap();
        assert!(!other.finals.waiting());
        let mut caps = vec![];
        s.handle(partial(), &mut asr(vec!["Hello"]), &mut ScriptMt(vec![]), &mut |c| caps.push(c)).unwrap();
        assert!(caps.is_empty() && s.entries.is_empty());
        drop(first);
        assert!(s.finals.waiting());
        s.handle(end(), &mut asr(vec!["Hello"]), &mut FakeMt(vec![]), &mut |c| caps.push(c)).unwrap();
        assert_eq!(s.entries.len(), 1);
        drop(second);
        assert!(!s.finals.waiting());
        s.handle(Event::Partial { pcm: vec![0.0; SEC], start: SEC }, &mut asr(vec!["Goodbye"]), &mut FakeMt(vec![]), &mut |c| caps.push(c)).unwrap();
        assert!(caps.last().unwrap().stage == Stage::Partial);
    }

    #[test]
    fn streaming_drafts_respect_progressive_choice_and_never_commit() {
        for enabled in [false,true] {
            let mut s = Session::new(SessionConfig {review_progressive: enabled, ..Default::default()});
            s.stream_drafts = true;
            let mut caps = vec![];
            s.handle(Event::Partial { pcm: vec![0.0; SEC], start: 0 }, &mut asr(vec!["Hello"]), &mut FakeMt(vec![]), &mut |c| caps.push(c)).unwrap();
            assert_eq!(caps.iter().any(|c| c.stage==Stage::Streaming), enabled);
            assert_eq!(caps.last().unwrap().stage, Stage::Partial);
            assert!(s.entries.is_empty());
        }
    }

    #[test]
    fn partial_emits_one_translated_draft_without_recording() {
        let mut s = Session::new(SessionConfig::default());
        let mut caps = vec![];
        s.handle(Event::Partial { pcm: vec![0.0; SEC], start: 0 }, &mut asr(vec!["Hello"]), &mut FakeMt(vec![]), &mut |c| caps.push(c)).unwrap();
        assert_eq!(caps.len(), 1, "no caption with an empty translation, which would blank the previous draft");
        assert!(caps[0].source == "Hello" && caps[0].translation == "訳文" && caps[0].stage == Stage::Partial);
        assert!(s.entries.is_empty());
    }

    /// Returns scripted translations in one piece.
    struct ScriptMt(Vec<&'static str>);
    impl Translator for ScriptMt {
        fn translate(&mut self, _: &TranslateRequest, on: &mut dyn FnMut(&str)) -> Result<String, String> {
            let out = self.0.remove(0);
            on(out);
            Ok(out.into())
        }
    }

    #[test]
    fn failure_after_first_sentence_keeps_one_commit_and_context() {
        struct FailSecond;
        impl Translator for FailSecond {
            fn translate(&mut self, r: &TranslateRequest, _: &mut dyn FnMut(&str)) -> Result<String, String> {
                if r.history.is_empty() { Ok("第一句".into()) } else { Err("mt".into()) }
            }
        }
        let mut s = Session::new(SessionConfig::default());
        let mut a = asr(vec!["A longer first sentence. Another long sentence.", "Next sentence"]);
        let mut caps = vec![];
        let result = s.handle(Event::Final { start: 0, pcm: vec![0.; 8 * SEC] },
            &mut a, &mut FailSecond, &mut |c| caps.push(c));
        assert_eq!(result, Err("mt".into()));
        assert_eq!(s.entries.len(), 1);
        let mut mt = FakeMt(vec![]);
        fin(&mut s, &mut a, &mut mt, &mut caps);
        assert!(mt.0[0].contains(" h1 "));
        assert_eq!(caps.iter().filter(|c| c.stage == Stage::Final).map(|c| c.id).collect::<Vec<_>>(), [0, 1]);
    }

    #[test]
    fn terminal_asr_failure_retires_only_the_utterance() {
        struct Failed;
        impl Asr for Failed {
            fn transcribe(&mut self, _: &[f32], _: Option<&str>, _: &str) -> Result<Transcript, String> {
                Err("asr".into())
            }
        }
        let mut s = Session::new(SessionConfig::default());
        s.utterance.prev = Some("prev".into());
        s.utterance.draft.zh_hant = Some("草稿".into());
        s.cursor.committed = SEC;
        s.cursor.split_tail = Some((SEC, "tail".into()));
        assert!(s.handle(Event::Final { start: SEC, pcm: vec![0.; SEC] },
            &mut Failed, &mut FakeMt(vec![]), &mut |_| {}).is_err());
        assert!(s.utterance.prev.is_none() && s.utterance.draft.zh_hant.is_none());
        assert!(s.cursor.split_tail.is_none());
        assert_eq!(s.committed(), SEC);
    }

    #[test]
    fn discarded_final_releases_the_next_draft() {
        for ignored in ["", "あ", "Thank you for watching!"] {
            let mut s = Session::new(SessionConfig { target_lang: "zh-hant".into(), ..Default::default() });
            let mut a = asr(vec!["最初です", ignored, "次です"]);
            let mut mt = ScriptMt(vec!["之前", "下一句"]);
            let mut shown = vec![];
            for ev in [
                Event::Partial { start: 0, pcm: vec![0.; SEC] },
                Event::Final { start: 0, pcm: vec![0.; SEC] },
                Event::Partial { start: SEC, pcm: vec![0.; SEC] },
            ] {
                s.handle(ev, &mut a, &mut mt, &mut |c| shown.push(c.translation)).unwrap();
            }
            assert_eq!(shown, ["之前", "下一句"]);
            assert!(s.entries.is_empty());
        }
    }

    #[test]
    fn traditional_chinese_draft_grows_until_the_final_can_replace_it() {
        for progressive in [false, true] {
            traditional_chinese_draft_grows_until_the_final_can_replace_it_with_mode(progressive);
        }
    }

    fn traditional_chinese_draft_grows_until_the_final_can_replace_it_with_mode(progressive: bool) {
        let cfg = SessionConfig { review_progressive: progressive, target_lang: "en".into(), alt_target_lang: "zh-hant".into(), ..Default::default() };
        let mut s = Session::new(cfg);
        let mut a = asr(vec!["At the", "At the station", "At the train station", "Near the station.", "Next line."]);
        let mut mt = ScriptMt(vec!["在車站", "在車站東口", "靠近車站", "在車站附近。", "下一句。"]);
        let mut caps = vec![];
        for _ in 0..3 {
            s.handle(Event::Partial { pcm: vec![0.0; SEC], start: 0 }, &mut a, &mut mt, &mut |c| caps.push(c)).unwrap();
        }
        for _ in 0..2 {
            s.handle(Event::Final { pcm: vec![0.0; SEC], start: 0 }, &mut a, &mut mt, &mut |c| caps.push(c)).unwrap();
        }
        let shown: Vec<_> = caps.iter().map(|c| (c.id, c.stage, c.translation.as_str())).collect();
        let mut expected = vec![
            (0, Stage::Partial, "在車站"),
            (0, Stage::Partial, "在車站東口"),
        ];
        if progressive {
            expected.extend([(0, Stage::Partial, "靠近車站"), (0, Stage::Streaming, "在車站附近。")]);
        }
        expected.extend([
            (0, Stage::Final, "在車站附近。"),
            (1, Stage::Streaming, "下一句。"),
            (1, Stage::Final, "下一句。"),
        ]);
        assert_eq!(shown, expected);
        assert_eq!(s.entries[0].translation, "在車站附近。");
    }

    #[test]
    fn partial_without_words_in_the_translation_is_not_shown() {
        let mut s = Session::new(SessionConfig::default());
        let (mut a, mut mt, mut caps) = (asr(vec!["So when", "So when you", "So when you blink"]), ScriptMt(vec!["それで", "…", ""]), vec![]);
        for _ in 0..3 {
            s.handle(Event::Partial { pcm: vec![0.0; SEC], start: 0 }, &mut a, &mut mt, &mut |c| caps.push(c)).unwrap();
        }
        let shown: Vec<_> = caps.iter().map(|c| c.translation.as_str()).collect();
        assert_eq!(shown, ["それで"], "a draft of only \"…\" or nothing would replace the readable one");
    }

    #[test]
    fn final_without_punctuation_is_committed_with_a_full_stop_that_reaches_the_next_prompt() {
        let mut s = Session::new(SessionConfig::default());
        let (mut a, mut mt, mut caps) = (asr(vec!["So when you blink", "you should already be behind them", "この設定を変えるのが早すぎます"]), FakeMt(vec![]), vec![]);
        for _ in 0..3 {
            fin(&mut s, &mut a, &mut mt, &mut caps);
        }
        let sources: Vec<_> = s.entries.iter().map(|e| e.source.as_str()).collect();
        assert_eq!(sources, ["So when you blink.", "you should already be behind them.", "この設定を変えるのが早すぎます。"]);
        assert_eq!(a.1[1], "So when you blink.", "Whisper sees a punctuated prompt and keeps punctuating");
        assert!(caps.iter().all(|c| c.stage != Stage::Partial), "a final is not shown as a held draft");
    }

    fn part(s: &mut Session, a: &mut FakeAsr, caps: &mut Vec<Caption>) {
        s.handle(Event::Partial { pcm: vec![0.0; 4 * SEC], start: 0 }, a, &mut FakeMt(vec![]), &mut |c| caps.push(c)).unwrap();
    }

    #[test]
    fn sentence_two_partials_agree_on_is_committed_and_its_audio_cut_a_second_early() {
        let mut s = Session::new(SessionConfig::default());
        let mut caps = vec![];
        // FakeAsr: one word per second. The sentence ends at 4 s, so the cut is at 3 s and "friend." is heard again.
        let mut a = asr(vec!["Hello there my friend. How", "Hello there, my friend. How are you", "friend. How are you doing today?"]);
        part(&mut s, &mut a, &mut caps);
        assert!(s.entries.is_empty(), "one partial alone commits nothing");
        part(&mut s, &mut a, &mut caps);
        assert_eq!(s.entries.iter().map(|e| e.source.as_str()).collect::<Vec<_>>(), ["Hello there, my friend."]);
        assert_eq!((s.committed(), s.utterance.overlap.as_deref(), s.early_commits), (3 * SEC, Some("friend."), 1));
        let last = caps.last().unwrap();
        assert!(last.stage == Stage::Partial && last.source == "How are you" && last.id == 1, "the rest is a new draft");
        s.handle(Event::Final { pcm: vec![0.0; 6 * SEC], start: 0 }, &mut a, &mut FakeMt(vec![]), &mut |c| caps.push(c)).unwrap();
        let sources: Vec<_> = s.entries.iter().map(|e| e.source.as_str()).collect();
        assert_eq!(sources, ["Hello there, my friend.", "How are you doing today?"], "the repeated word is dropped");
        assert_eq!(s.handle(Event::Final { pcm: vec![0.0; 2 * SEC], start: 0 }, &mut a, &mut FakeMt(vec![]), &mut |_| {}), Ok(()), "audio that is all committed is skipped");
    }

    #[test]
    fn japanese_sentence_is_cut_at_its_own_end_and_the_repeated_characters_are_dropped() {
        let mut s = Session::new(SessionConfig::default());
        let mut caps = vec![];
        // The sentence ends at 2.75 s (11 characters), so the cut is at 1.75 s and "います。" is heard again.
        let mut a = asr(vec!["ありがとうございます。まず", "ありがとうございます。まず、来月の", "います。まず、来月の納品です。"]);
        part(&mut s, &mut a, &mut caps);
        part(&mut s, &mut a, &mut caps);
        assert_eq!((s.committed(), s.utterance.overlap.as_deref()), (7 * SEC / 4, Some("います。")), "not at the end of the partial's audio (#78)");
        s.handle(Event::Final { pcm: vec![0.0; 6 * SEC], start: 0 }, &mut a, &mut FakeMt(vec![]), &mut |c| caps.push(c)).unwrap();
        let sources: Vec<_> = s.entries.iter().map(|e| e.source.as_str()).collect();
        assert_eq!(sources, ["ありがとうございます。", "まず、来月の納品です。"]);
    }

    #[test]
    fn early_commits_can_be_turned_off() {
        let mut s = Session::new(SessionConfig::default());
        s.early_commit = false;
        let mut caps = vec![];
        let mut a = asr(vec!["Hello there my friend. How", "Hello there, my friend. How are you"]);
        part(&mut s, &mut a, &mut caps);
        part(&mut s, &mut a, &mut caps);
        assert!(s.entries.is_empty() && s.committed() == 0);
    }

    #[test]
    fn overlap_matching_is_fuzzy_but_not_blind() {
        assert_eq!(strip_overlap("friend.", "Fred, how are you"), 5, "close enough");
        assert_eq!(strip_overlap("my friend.", "How are you"), 0, "not heard again");
        assert_eq!(sentence_bounds("Hi. U.S. then 3.5? Yes!"), vec![3, 8, 18, 23]);
    }

    #[test]
    fn long_utterance_becomes_one_caption_per_sentence() {
        let mut s = Session::new(SessionConfig::default());
        let (mut a, mut mt, mut caps) = (asr(vec!["The tank is already in there. Get ready to go in here. Same way? Then go around with the tank"]), FakeMt(vec![]), vec![]);
        s.tick(10 * SEC);
        fin(&mut s, &mut a, &mut mt, &mut caps);
        let sources: Vec<_> = s.entries.iter().map(|e| e.source.as_str()).collect();
        assert_eq!(sources, ["The tank is already in there.", "Get ready to go in here.", "Same way? Then go around with the tank."], "a short sentence joins the next one");
        let finals: Vec<_> = caps.iter().filter(|c| c.stage == Stage::Final).map(|c| c.id).collect();
        assert_eq!(finals, [0, 1, 2], "the first sentence replaces the draft, the rest get their own captions");
        assert_eq!(mt.0.len(), 3, "each sentence is translated on its own");
        assert!(mt.0[1].contains(" h1 ") && mt.0[2].contains(" h2 "), "earlier sentences are context: {:?}", mt.0);
        let spans: Vec<_> = s.entries.iter().map(|e| (e.start_ms, e.end_ms)).collect();
        assert_eq!((spans[0].0, spans[2].1), (9000, 10000), "the utterance's span is shared out");
        assert!(spans.windows(2).all(|w| w[0].1 == w[1].0 && w[0].0 < w[0].1), "{spans:?}");
    }

    #[test]
    fn sentence_splitting() {
        let cases: [(&str, &[&str]); 7] = [
            ("오늘 날씨가 정말 좋아서 산책하고 싶어. 그럼 같이 공원에 가 볼까?", &["오늘 날씨가 정말 좋아서 산책하고 싶어.", "그럼 같이 공원에 가 볼까?"]),
            ("今日はいい天気ですね。明日は雨が降るそうですよ。", &["今日はいい天気ですね。", "明日は雨が降るそうですよ。"]),
            ("彼は「本当にいいね！」と言ってくれました。", &["彼は「本当にいいね！」と言ってくれました。"]),
            ("He said \"we should go now.\" Then he left the room.", &["He said \"we should go now.\"", "Then he left the room."]),
            ("It costs 1.5 dollars per item today.", &["It costs 1.5 dollars per item today."]),
            ("그게.. 다시 설명해 줄게.", &["그게.. 다시 설명해 줄게."]),
            ("I think we should go now. Okay.", &["I think we should go now. Okay."]),
        ];
        for (text, want) in cases {
            assert_eq!(split_sentences(text), want, "{text}");
        }
    }

    #[test]
    fn glossary_and_previous_sentence_go_to_asr_topic_and_matching_terms_to_mt() {
        let cfg = SessionConfig {
            glossary: vec![("dots".into(), "点".into()), ("calligraphy".into(), "カリグラフィー".into())],
            topic: "Stanford commencement speech".into(),
            ..Default::default()
        };
        let mut s = Session::new(cfg);
        let (mut a, mut mt, mut caps) = (asr(vec!["The dots connect later.", "Trust the process."]), FakeMt(vec![]), vec![]);
        fin(&mut s, &mut a, &mut mt, &mut caps);
        fin(&mut s, &mut a, &mut mt, &mut caps);
        assert_eq!(a.1, ["dots, calligraphy.", "dots, calligraphy. The dots connect later."]);
        assert_eq!(mt.0[0], r#"en>ja h0 The dots connect later. ["dots"] "Stanford commencement speech""#);
        assert!(mt.0[1].contains("[]"), "no matching terms: {}", mt.0[1]);
    }

    #[test]
    fn review_progressive_compatibility() {
        let mut cfg:SessionConfig=serde_json::from_str("{}").unwrap();
        assert!(cfg.use_context && cfg.review_noise_filter && cfg.review_progressive);
        let old:SessionConfig=serde_json::from_str(r#"{"use_context":false,"review_noise_filter":false,"review_progressive":false}"#).unwrap();
        assert!(!old.use_context && !old.review_noise_filter && !old.review_progressive);
        let mut draft=CaptionDraft::default();
        assert!(draft.accept(true,"嗯"));
        assert!(!draft.accept(true,"沒機會"));
        cfg.review_progressive=true;
        assert!(draft.accept(!cfg.review_progressive,"沒機會"));
        cfg.review_noise_filter=true;
        let copy:SessionConfig=serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
        assert!(copy.review_progressive && copy.review_noise_filter);
    }

    #[test]
    fn review_senshi_translation_gates() {
        let mut s = Session::new(SessionConfig { target_lang:"zh-hant".into(), ..Default::default() });
        let mut mt = FakeMt(vec![]);
        let mut run = |s: &Session, lang: &str| {
            s.translate("戦士!", lang, &mut mt, &mut |_|{}).unwrap();
            mt.0.pop().unwrap()
        };
        assert!(!s.cfg.senshi_correction);
        s.cfg.senshi_correction = true;
        assert!(run(&s,"ja").contains("戦士!"));
        s.cfg.glossary = vec![("センシ".into(),"森西".into())];
        assert!(run(&s,"ja").contains(r#"センシ! ["センシ"]"#));
        assert!(run(&s,"en").contains("戦士!"));
        s.cfg.senshi_correction = false;
        assert!(run(&s,"ja").contains("戦士!"));
        s.cfg.senshi_correction = true;
        s.cfg.target_lang = "en".into();
        assert!(run(&s,"ja").contains("戦士!"));
    }

    #[test]
    fn config_edited_between_utterances_applies_to_the_next_one() {
        let mut s = Session::new(SessionConfig::default());
        let (mut a, mut mt, mut caps) = (asr(vec!["Hello there.", "The dots connect."]), FakeMt(vec![]), vec![]);
        fin(&mut s, &mut a, &mut mt, &mut caps);
        // The settings UI saves while a session runs and the session is not rebuilt, so the next
        // utterance must use the new values and the entries recorded so far must be kept.
        s.cfg = SessionConfig {
            target_lang: "en".into(),
            alt_target_lang: "ko".into(),
            use_context: false,
            glossary: vec![("dots".into(), "点".into())],
            topic: "a lecture".into(),
            ..Default::default()
        };
        fin(&mut s, &mut a, &mut mt, &mut caps);
        assert_eq!(mt.0[0], r#"en>ja h0 Hello there. [] """#, "the first utterance uses the old settings");
        assert_eq!(mt.0[1], r#"en>ko h0 The dots connect. ["dots"] "a lecture""#, "the new alternate language, context flag, glossary and topic apply right away");
        assert_eq!(s.entries.len(), 2, "the entries recorded before the change are kept");
    }

    #[test]
    fn japanese_acknowledgement_is_only_excluded_from_whisper_history() {
        let cfg = SessionConfig {
            target_lang: "zh-hant".into(),
            glossary: vec![("ルナ".into(), "露娜".into())],
            ..Default::default()
        };
        let mut s = Session::new(cfg);
        let (mut a, mut mt, mut caps) = (asr(vec!["はい。", "ルナはどうして？", "また会おう。"]), FakeMt(vec![]), vec![]);
        fin(&mut s, &mut a, &mut mt, &mut caps);
        fin(&mut s, &mut a, &mut mt, &mut caps);
        fin(&mut s, &mut a, &mut mt, &mut caps);

        assert_eq!(a.1, ["ルナ.", "ルナ.", "ルナ. ルナはどうして？"]);
        assert_eq!(s.entries[0].source, "はい。");
        assert_eq!(mt.0[1], r#"ja>zh-hant h1 ルナはどうして？ ["ルナ"] """#);
    }

    #[test]
    fn asr_prompt_keeps_the_tail_and_respects_use_context() {
        let mut s = Session::new(SessionConfig { glossary: vec![("x".repeat(200), "y".into())], ..Default::default() });
        let (mut a, mut mt, mut caps) = (asr(vec!["Done."]), FakeMt(vec![]), vec![]);
        fin(&mut s, &mut a, &mut mt, &mut caps);
        let p = s.asr_prompt();
        assert!(p.chars().count() == MAX_PROMPT_CHARS && p.ends_with(". Done."), "{p}");
        s.cfg.use_context = false;
        assert!(!s.asr_prompt().contains("Done."));
    }

    #[test]
    fn sentence_end_detection() {
        for t in ["Hi.", "本当？", "いいね！」", "そうです。 ", "Really?\""] {
            assert!(ends_sentence(t), "{t}");
        }
        for t in ["So when", "그래서", "1,000"] {
            assert!(!ends_sentence(t), "{t}");
        }
        for (t, lang, want) in [("그래서", "ko", "그래서."), ("Hi!", "en", "Hi!"), ("そうです", "ja", "そうです。"), ("本当？", "ja", "本当？")] {
            assert_eq!(punctuate(t, lang), want);
        }
        for (t, words) in [("…", false), ("...", false), ("", false), (" 。", false), ("でも…", true), ("그래서", true), ("1", true)] {
            assert_eq!(has_words(t), words, "{t:?}");
        }
    }

    #[test]
    fn old_settings_without_new_fields_still_load() {
        let c: SessionConfig = serde_json::from_str(r#"{"source_lang":null,"target_lang":"ja","alt_target_lang":"en","form":null,"use_context":true,"glossary":[["a","b"]]}"#).unwrap();
        assert!(c.topic.is_empty() && c.glossary.len() == 1);
    }

    #[test]
    fn old_plain_chinese_targets_load_as_traditional() {
        let c: SessionConfig = serde_json::from_str(r#"{"source_lang":"zh","target_lang":"zh","alt_target_lang":"zh"}"#).unwrap();
        assert_eq!((c.source_lang.as_deref(), c.target_lang.as_str(), c.alt_target_lang.as_str()), (Some("zh"), "zh-hant", "zh-hant"), "Whisper's source code stays \"zh\"");
        let c: SessionConfig = serde_json::from_str(r#"{"target_lang":"zh-hans","alt_target_lang":"en"}"#).unwrap();
        assert_eq!((c.target_lang.as_str(), c.alt_target_lang.as_str()), ("zh-hans", "en"));
    }

    /// The voice is the audio's level: 0.1 is one speaker, 0.2 another (orthogonal embeddings).
    struct LevelVoice;
    impl Embedder for LevelVoice {
        fn embed(&mut self, pcm: &[f32]) -> Result<Vec<f32>, String> {
            let mean = pcm.iter().sum::<f32>() / pcm.len() as f32;
            Ok(if mean < 0.15 { vec![1.0, 0.0] } else { vec![0.0, 1.0] })
        }
    }

    fn voices(parts: &[(f32, usize)]) -> Vec<f32> {
        parts.iter().flat_map(|&(level, secs)| std::iter::repeat_n(level, secs * SEC)).collect()
    }

    #[test]
    fn each_sentence_of_a_final_gets_the_speaker_of_its_own_audio() {
        let mut s = Session::new(SessionConfig::default());
        s.embedder = Some(Box::new(LevelVoice));
        let mut caps = vec![];
        // One word per second: the first sentence is 0-4 s, the second 4-8 s.
        let mut a = asr(vec!["Hello there my friend. Yes I agree with that.", "And a third one here."]);
        let pcm = voices(&[(0.1, 4), (0.2, 5)]);
        s.handle(Event::Final { pcm, start: 0 }, &mut a, &mut FakeMt(vec![]), &mut |c| caps.push(c)).unwrap();
        let who: Vec<_> = s.entries.iter().map(|e| e.speaker).collect();
        assert_eq!(who, [Some(0), Some(1)]);
        assert!(caps.iter().filter(|c| c.stage == Stage::Final).map(|c| c.speaker).eq([Some(0), Some(1)]));
        // A later utterance by the first voice gets the first id back.
        s.handle(Event::Final { pcm: voices(&[(0.1, 5)]), start: 9 * SEC }, &mut a, &mut FakeMt(vec![]), &mut |c| caps.push(c)).unwrap();
        assert_eq!(s.entries[2].speaker, Some(0));
    }

    #[test]
    fn without_an_embedder_there_are_no_speakers() {
        let mut s = Session::new(SessionConfig::default());
        let mut caps = vec![];
        s.handle(Event::Final { pcm: voices(&[(0.1, 4)]), start: 0 }, &mut asr(vec!["Hello there my friend."]), &mut FakeMt(vec![]), &mut |c| caps.push(c)).unwrap();
        assert!(caps.iter().all(|c| c.speaker.is_none() && c.color.is_none()));
        assert!(!serde_json::to_string(&caps[0]).unwrap().contains("speaker"), "the overlay payload is unchanged");
    }

    #[test]
    fn an_early_commit_is_labelled_from_its_own_audio_without_the_part_heard_again() {
        let mut s = Session::new(SessionConfig::default());
        s.embedder = Some(Box::new(LevelVoice));
        let mut caps = vec![];
        let mut a = asr(vec!["Hello there my friend. How", "Hello there, my friend. How are you", "friend. How are you doing today?"]);
        let pcm = voices(&[(0.1, 4), (0.2, 2)]);
        for _ in 0..2 {
            s.handle(Event::Partial { pcm: pcm.clone(), start: 0 }, &mut a, &mut FakeMt(vec![]), &mut |c| caps.push(c)).unwrap();
        }
        assert_eq!(s.entries[0].speaker, Some(0), "the head is the audio up to its last word");
        // The final starts at the cut (3 s); "friend." (to 1 s in) was the first speaker's and is left out.
        s.handle(Event::Final { pcm: voices(&[(0.1, 1), (0.2, 5)]), start: 3 * SEC }, &mut a, &mut FakeMt(vec![]), &mut |c| caps.push(c)).unwrap();
        assert_eq!(s.entries[1].speaker, Some(1));
    }

    #[test]
    fn sentence_ends_map_back_to_the_text() {
        let text = "Hello there.  Hi!  This is it";
        let ends = sentence_ends(text, &split_sentences(text));
        assert_eq!(ends.iter().map(|&e| &text[..e]).collect::<Vec<_>>(), ["Hello there.", "Hello there.  Hi!  This is it"], "a short sentence joins the next");
        let ja = "ありがとうございます。まず、来月の納品です。";
        assert_eq!(sentence_ends(ja, &split_sentences(ja)), [33, ja.len()]);
    }

    #[test]
    fn a_draft_follows_the_current_voice_without_learning_from_it() {
        let mut s = Session::new(SessionConfig::default());
        s.embedder = Some(Box::new(LevelVoice));
        let mut caps = vec![];
        let mut a = asr(vec!["Hello there my friend.", "So what do you", "So what do you think"]);
        s.handle(Event::Final { pcm: voices(&[(0.1, 4)]), start: 0 }, &mut a, &mut FakeMt(vec![]), &mut |c| caps.push(c)).unwrap();
        // A new voice talks: its draft gets a new id right away, before anything is committed.
        s.handle(Event::Partial { pcm: voices(&[(0.2, 4)]), start: 4 * SEC }, &mut a, &mut FakeMt(vec![]), &mut |c| caps.push(c)).unwrap();
        let last = caps.last().unwrap();
        assert_eq!((last.stage, last.speaker), (Stage::Partial, Some(1)));
        assert_eq!(s.speakers.speakers(), 1, "a draft does not create the speaker");
        // Under a second of draft audio keeps the last speaker.
        s.handle(Event::Partial { pcm: voices(&[(0.2, 4)])[..SEC / 2].to_vec(), start: 4 * SEC }, &mut a, &mut FakeMt(vec![]), &mut |c| caps.push(c)).unwrap();
        assert_eq!(caps.last().unwrap().speaker, Some(0));
    }

    /// Segmentation from the audio's level, like `LevelVoice`: 0.1 is local voice 0, 0.2 voice 1; 0.1 s frames.
    struct LevelSegmenter;
    impl Segmenter for LevelSegmenter {
        fn segment(&mut self, pcm: &[f32]) -> Result<(Vec<u8>, usize), String> {
            Ok((pcm.chunks(SEC / 10).map(|c| if c[0] == 0.0 { 0 } else if c[0] < 0.15 { 1 } else { 2 }).collect(), SEC / 10))
        }
    }

    #[test]
    fn a_confirmed_change_finalizes_joint_text_with_context_and_contiguous_audio() {
        for progressive in [false, true] {
            a_confirmed_change_finalizes_joint_text_with_context_and_contiguous_audio_with_mode(progressive);
        }
    }

    fn a_confirmed_change_finalizes_joint_text_with_context_and_contiguous_audio_with_mode(progressive: bool) {
        let mut s = Session::new(SessionConfig { review_progressive: progressive, target_lang: "zh-hant".into(), ..SessionConfig::default() });
        s.embedder = Some(Box::new(LevelVoice));
        s.segmenter = Some(Box::new(LevelSegmenter));
        s.speaker_commit = true;
        s.retain_review_audio();
        let mut a = asr(vec!["so I was going to say", "so I was going to say that we could maybe"]);
        let mut mt = FakeMt(vec![]);
        let mut caps = vec![];
        s.tick(7 * SEC);
        s.handle(Event::Partial { pcm: voices(&[(0.1, 5), (0.2, 2)]), start: 0 }, &mut a, &mut mt, &mut |c| caps.push(c)).unwrap();
        assert_eq!((s.speaker_commits, s.committed(), s.entries.len()), (0, 0, 0));
        s.tick(SEC);
        s.handle(Event::Final { pcm: voices(&[(0.1, 5), (0.2, 3)]), start: 0 }, &mut a, &mut mt, &mut |c| caps.push(c)).unwrap();
        let rows: Vec<_> = s.entries.iter().map(|e| (e.source.as_str(), e.speaker)).collect();
        assert_eq!(rows, [("so I was going to.", Some(0)), ("say that we could maybe.", Some(1))]);
        assert_eq!(s.take_review_audio(), [(0, 0..5 * SEC), (1, 5 * SEC..8 * SEC)]);
        assert_eq!(s.speaker_commits, 1);
        assert!(mt.0.last().unwrap().starts_with("en>zh-hant h1 say"));
        assert_eq!(caps.iter().any(|c| c.id == 0 && c.stage == Stage::Streaming), progressive);
    }

    #[test]
    fn a_short_utterance_can_confirm_a_change_on_the_final_alone() {
        let mut s = Session::new(SessionConfig::default());
        s.embedder = Some(Box::new(LevelVoice));
        s.segmenter = Some(Box::new(LevelSegmenter));
        s.speaker_commit = true;
        let mut a = asr(vec!["so I was going to say that we could maybe"]);
        s.handle(Event::Final { pcm: voices(&[(0.1, 5), (0.2, 3)]), start: 0 }, &mut a, &mut FakeMt(vec![]), &mut |_| {}).unwrap();
        assert_eq!(s.speaker_commits, 1);
        assert_eq!(s.entries[1].source, "say that we could maybe.");
    }

    /// Scripted texts with word end times in seconds.
    struct TimedAsr(Vec<(&'static str, Vec<f32>)>);
    impl Asr for TimedAsr {
        fn transcribe(&mut self, _: &[f32], _: Option<&str>, _: &str) -> Result<Transcript, String> {
            let (text, times) = self.0.remove(0);
            let ends: Vec<usize> = text.match_indices(' ').map(|(i, _)| i).chain(std::iter::once(text.len())).collect();
            let starts = std::iter::once(0).chain(text.match_indices(' ').map(|(i, _)| i + 1));
            let word_starts = starts.zip(&times).map(|(o, &t)| (o, (t * SEC as f32) as usize)).collect();
            let word_ends = ends.into_iter().zip(times).map(|(o, t)| (o, (t * SEC as f32) as usize)).collect();
            Ok(Transcript { text: text.into(), lang: "en".into(), word_ends, word_starts })
        }
    }

    #[test]
    fn carried_vad_audio_is_not_translated_or_used_for_the_next_speaker() {
        let mut session = Session::new(SessionConfig::default());
        session.embedder = Some(Box::new(LevelVoice));
        let mut asr = TimedAsr(vec![
            ("Please wait over here.", vec![0.5, 1.0, 2.5, 5.0]),
            ("over here. I will go.", vec![0.5, 3.0, 3.25, 4.0, 5.0]),
        ]);
        let mut mt = FakeMt(vec![]);
        session.handle(
            Event::Split { pcm: voices(&[(0.1, 5)]), start: 0, overlap: 3 * SEC },
            &mut asr, &mut mt, &mut |_| {},
        ).unwrap();
        session.handle(
            Event::Final { pcm: voices(&[(0.1, 3), (0.2, 2)]), start: 2 * SEC },
            &mut asr, &mut mt, &mut |_| {},
        ).unwrap();
        let entries: Vec<_> = session.entries.iter().map(|e| (e.source.as_str(), e.speaker)).collect();
        assert_eq!(entries, [("Please wait over here.", Some(0)), ("I will go.", Some(1))]);
    }

    #[test]
    fn no_cut_when_whisper_left_the_previous_voice_out() {
        let mut s = Session::new(SessionConfig::default());
        s.embedder = Some(Box::new(LevelVoice));
        s.segmenter = Some(Box::new(LevelSegmenter));
        s.speaker_commit = true;
        // The first voice talks 6 s, but the partials only have the second voice's words, the first two put
        // (wrongly) inside the first voice's turn. Cutting after them would drop the first voice's audio.
        let text = "There's not a lot of shops that are just walkable";
        let times = vec![3.6, 3.6, 6.3, 6.4, 6.5, 7.0, 7.2, 7.3, 7.4, 8.0];
        let mut a = TimedAsr(vec![("Hello there.", vec![0.5, 1.0]), (text, times.clone()), (text, times)]);
        s.handle(Event::Final { pcm: voices(&[(0.1, 3)]), start: 0 }, &mut a, &mut FakeMt(vec![]), &mut |_| {}).unwrap();
        s.handle(Event::Partial { pcm: voices(&[(0.1, 6), (0.2, 3)]), start: 3 * SEC }, &mut a, &mut FakeMt(vec![]), &mut |_| {}).unwrap();
        s.handle(Event::Final { pcm: voices(&[(0.1, 6), (0.2, 3)]), start: 3 * SEC }, &mut a, &mut FakeMt(vec![]), &mut |_| {}).unwrap();
        assert_eq!((s.speaker_commits, s.committed()), (0, 0), "nothing committed, the first voice's audio is kept");
    }

    /// Hears a second voice from 5 s into every call, whatever the audio.
    struct SplitAt5;
    impl Segmenter for SplitAt5 {
        fn segment(&mut self, pcm: &[f32]) -> Result<(Vec<u8>, usize), String> {
            Ok(((0..pcm.len() / (SEC / 10)).map(|i| if i < 50 { 1 } else { 2 }).collect(), SEC / 10))
        }
    }

    #[test]
    fn only_a_confirmed_change_inside_the_stable_sentence_defers_it() {
        let inside = "so I was going to stay here. We could maybe go.";
        let between = "so I was going to. We could maybe go.";
        for (text, tail_level, should_defer) in [(inside, 0.1, false), (between, 0.2, false), (inside, 0.2, true)] {
            let mut s = Session::new(SessionConfig::default());
            s.embedder = Some(Box::new(LevelVoice));
            s.segmenter = Some(Box::new(SplitAt5));
            s.speaker_commit = true;
            let mut a = asr(vec![text, text, text]);
            let mut mt = FakeMt(vec![]);
            for seconds in [3, 4] {
                let pcm = voices(&[(0.1, 5), (tail_level, seconds)]);
                s.handle(Event::Partial { pcm, start: 0 }, &mut a, &mut mt, &mut |_| {}).unwrap();
            }
            assert_eq!(s.early_commits, usize::from(!should_defer), "{text} / {tail_level}");
            if should_defer {
                assert_eq!(s.committed(), 0, "keep both speakers' audio for final recognition");
                let pcm = voices(&[(0.1, 5), (tail_level, 4)]);
                s.handle(Event::Final { pcm, start: 0 }, &mut a, &mut mt, &mut |_| {}).unwrap();
                assert_eq!(s.speaker_commits, 1);
                assert_eq!(s.entries[0].source, "so I was going to.");
                assert!(s.entries[1].source.starts_with("stay here."));
            }
        }
    }

    #[test]
    fn a_change_the_embedder_does_not_hear_is_not_cut() {
        let mut s = Session::new(SessionConfig::default());
        s.embedder = Some(Box::new(LevelVoice));
        s.segmenter = Some(Box::new(SplitAt5));
        s.speaker_commit = true;
        let mut a = asr(vec!["Hello there.", "so I was going to say that we could maybe", "so I was going to say that we could maybe now", "so I was going to say that we could maybe now"]);
        s.handle(Event::Final { pcm: voices(&[(0.1, 3)]), start: 0 }, &mut a, &mut FakeMt(vec![]), &mut |_| {}).unwrap();
        // One voice throughout, but the segmenter hears a change at 5 s: the embedder vetoes the cut.
        for secs in [7, 8] {
            s.handle(Event::Partial { pcm: voices(&[(0.1, secs)]), start: 3 * SEC }, &mut a, &mut FakeMt(vec![]), &mut |_| {}).unwrap();
        }
        s.handle(Event::Final { pcm: voices(&[(0.1, 9)]), start: 3 * SEC }, &mut a, &mut FakeMt(vec![]), &mut |_| {}).unwrap();
        assert_eq!((s.speaker_commits, s.committed()), (0, 0));
    }

    #[test]
    fn the_segmenter_ignores_a_short_reply() {
        let mut s = Session::new(SessionConfig::default());
        s.embedder = Some(Box::new(LevelVoice));
        s.segmenter = Some(Box::new(LevelSegmenter));
        s.speaker_commit = true;
        let mut a = asr(vec!["Hello there.", "so I was going to say that we could maybe", "so I was going to say that we could maybe"]);
        s.handle(Event::Final { pcm: voices(&[(0.1, 3)]), start: 0 }, &mut a, &mut FakeMt(vec![]), &mut |_| {}).unwrap();
        let short_reply = || [voices(&[(0.1, 8)]), vec![0.2; SEC / 2], voices(&[(0.1, 1)])].concat();
        s.handle(Event::Partial { pcm: short_reply(), start: 3 * SEC }, &mut a, &mut FakeMt(vec![]), &mut |_| {}).unwrap();
        s.handle(Event::Final { pcm: short_reply(), start: 3 * SEC }, &mut a, &mut FakeMt(vec![]), &mut |_| {}).unwrap();
        assert_eq!((s.speaker_commits, s.entries.len()), (0, 2));
    }
}
