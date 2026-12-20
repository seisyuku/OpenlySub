//! Opt-in SRT pass. Keep capture-clock bounds and join only adjacent fragments.
use super::*;

fn bounds(entry: &Entry) -> [u64; 2] {
    entry.srt_audio_ms.unwrap_or([entry.start_ms, entry.end_ms])
}

fn can_join(left: &Entry, right: &Entry, pieces: usize) -> bool {
    let [start, end] = bounds(left);
    let [next, until] = bounds(right);
    if pieces >= 3 || left.lang != right.lang || left.speaker != right.speaker
        || next < start || until <= end || next.saturating_sub(end) > 850
        || until - start > 9000 || left.source.chars().count() + right.source.chars().count() > 64
    {
        return false;
    }
    let text = left.source.trim_end();
    if !ends_sentence(text) { return true; }
    // ASR sometimes adds a full stop after a Japanese conditional or conjunction.
    left.lang == "ja" && text.strip_suffix('。').is_some_and(|stem| {
        (stem.starts_with("もし") && stem.ends_with('時')) || ["なら", "たら", "れば", "けれど", "なので", "のに", "からこそ", "としても"]
            .iter().any(|suffix| stem.ends_with(suffix))
    })
}

fn group(entries: &[Entry]) -> Vec<Entry> {
    let mut groups: Vec<Entry> = Vec::new();
    let mut pieces = 0;
    for entry in entries {
        if let Some(last) = groups.last_mut().filter(|last| can_join(last, entry, pieces)) {
            if last.source.ends_with('。') { last.source.pop(); }
            if !matches!(last.lang.as_str(), "ja" | "zh") { last.source.push(' '); }
            last.source.push_str(entry.source.trim());
            last.srt_audio_ms = Some([bounds(last)[0], bounds(entry)[1]]);
            last.end_ms = entry.end_ms;
            pieces += 1;
        } else {
            groups.push(entry.clone());
            pieces = 1;
        }
    }
    groups
}

impl Session {
    pub fn defer_translation(&mut self) {
        self.defer_translation = true;
    }

    pub fn translate_recording(cfg: SessionConfig, raw: &[Entry], mt: &mut dyn Translator,
                               mut progress: impl FnMut(usize, usize)) -> Result<Vec<Entry>, String> {
        let mut session = Session::new(cfg);
        let topic = session.cfg.topic.clone();
        let mut groups = group(raw);
        let total = groups.len();
        progress(0, total);
        for i in 0..total {
            session.cfg.topic.clone_from(&topic);
            if session.cfg.use_context {
                if let Some(next) = groups.get(i + 1).filter(|next| {
                    next.lang == groups[i].lang && bounds(next)[0].saturating_sub(bounds(&groups[i])[1]) <= 3000
                }) {
                    let following: String = next.source.chars().take(96).collect();
                    session.cfg.topic.push_str(&format!("\nFollowing dialogue (context only): {following}"));
                }
            }
            let entry = &mut groups[i];
            entry.source = punctuate(&entry.source, &entry.lang);
            entry.translation = session.translate(&entry.source, &entry.lang, mt, &mut |_| {})?;
            if !has_words(&entry.translation) { return Err("E_SRT_PARTIAL".into()); }
            session.history.push((entry.source.clone(), entry.translation.clone()));
            if session.history.len() > HISTORY { session.history.remove(0); }
            progress(i + 1, total);
        }
        Ok(groups)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(source: &str, start: u64) -> Entry {
        Entry { source: source.into(), lang: "ja".into(), speaker: None, translation: String::new(),
            start_ms: start, end_ms: start + 500, srt_audio_ms: Some([start, start + 500]) }
    }
    #[test]
    fn grouping_preserves_boundaries_and_uses_both_sides() {
        struct Check(usize);
        impl Translator for Check {
            fn translate(&mut self, request: &TranslateRequest, _: &mut dyn FnMut(&str)) -> Result<String, String> {
                if self.0 == 0 {
                    assert_eq!(request.text, "もしあの時君が来なかったら僕は死んでいた。");
                    assert!(request.context.unwrap().contains("本当に"));
                } else {
                    assert_eq!(request.history[0].1, "翻譯");
                }
                self.0 += 1;
                Ok("翻譯".into())
            }
        }
        let raw = [row("もしあの時。",0), row("君が来なかったら。",700), row("僕は死んでいた。",1400), row("本当に？",2100)];
        let mut mt = Check(0);
        let result = Session::translate_recording(SessionConfig { use_context: true, ..Default::default() },
            &raw, &mut mt, |_,_| {}).unwrap();
        assert_eq!(mt.0, 2);
        assert_eq!(bounds(&result[0]), [0, 1900]);
        assert!(raw[1].translation.is_empty());
        assert!(!can_join(&raw[0], &raw[3], 1));
        assert!(!can_join(&raw[0], &Entry { speaker: Some(2), ..raw[1].clone() }, 1));
        assert!(!can_join(&raw[0], &Entry { lang: "en".into(), ..raw[1].clone() }, 1));
    }
}
