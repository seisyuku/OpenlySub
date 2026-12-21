//! Presentation only. Keep the full translation in the journal and bilingual view.
use super::Entry;

pub(super) fn anchors(raw: &[Entry]) -> Vec<u64> {
    let mut points: Vec<_> = raw.windows(2).filter_map(|pair| {
        let [_, end] = pair[0].srt_audio_ms?;
        let [start, _] = pair[1].srt_audio_ms?;
        (end <= start).then(|| end.midpoint(start))
    }).collect();
    points.sort_unstable();
    points
}

pub(super) fn split(rows: &[Entry], points: &[u64], offset: i64) -> Vec<Entry> {
    let points: Vec<_> = points.iter().map(|p| p.saturating_add_signed(offset)).collect();
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        if !split_one(row, &points, &mut out) { out.push(row.clone()); }
    }
    out
}

fn split_one(row: &Entry, points: &[u64], out: &mut Vec<Entry>) -> bool {
    let Some([a, b]) = row.srt_audio_ms else { return false };
    // Chinese input routes to the alternate target.
    if row.lang.split('-').next() == Some("zh") || b.saturating_sub(a) < 2000 { return false; }
    let text: Vec<_> = row.translation.chars().collect();
    let n = text.len();
    // Bound the candidate search even when importing a hand-edited journal.
    if !(19..=256).contains(&n) { return false; }
    let cuts: Vec<_> = (4..=n-4).filter(|&i| "，。！？；：…、,!?".contains(text[i-1])).collect();
    let time = |i: usize| {
        if i == n { return b; }
        let t = a + (((b-a) as u128 * i as u128 + n as u128/2) / n as u128) as u64;
        let k = points.partition_point(|&p| p < t);
        points[k.saturating_sub(1)..points.len().min(k+1)].iter().copied()
            .filter(|&p| p > a && p < b && p.abs_diff(t) <= 400)
            .min_by_key(|p| p.abs_diff(t)).unwrap_or(t)
    };
    let mut best = None;
    let mut score_best = usize::MAX;
    for (index, &first) in cuts.iter().enumerate() {
        for second in std::iter::once(n).chain(cuts[index+1..].iter().copied()) {
            let ends = [first, second, n];
            let count = if second == n { 2 } else { 3 };
            let mut last = (0, a);
            let mut score = 12 * (count-1);
            let (mut min, mut max) = (n, 0);
            let valid = ends[..count].iter().all(|&i| {
                let t = time(i);
                let len = i - last.0;
                let ms = t.saturating_sub(last.1);
                last = (i, t);
                min = min.min(len);
                max = max.max(len);
                score += 40 * len.saturating_sub(18).pow(2);
                len >= 4 && ms >= 1000 && (len as f64 * 1000. / ms as f64)
                    <= (n as f64 * 1000. / (b-a) as f64).max(10.)
            });
            if valid && score + max - min < score_best {
                score_best = score + max - min;
                best = Some((ends, count));
            }
        }
    }
    let Some((ends, count)) = best else { return false };
    let (mut pos, mut start) = (0, a);
    for &i in &ends[..count] {
        let end = time(i);
        let mut part = row.clone();
        part.translation = text[pos..i].iter().collect();
        part.srt_audio_ms = Some([start, end]);
        // Retain the existing trailing hold only on the last cue.
        if i != n { part.end_ms = end; }
        out.push(part);
        (pos, start) = (i, end);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_preserves_translation_timing_and_speaker() {
        let row = Entry {
            source: "原文".into(), translation: "一二三四五六七八九，二三四五六七八九十。".into(),
            lang: "ja".into(), speaker: Some(2), start_ms: 0, end_ms: 4250,
            srt_audio_ms: Some([100, 4100]),
        };
        let parts = split(std::slice::from_ref(&row), &[1900], 100);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].srt_audio_ms, Some([100, 2000]));
        assert_eq!(parts[0].end_ms, 2000);
        assert_eq!(parts[1].srt_audio_ms, Some([2000, 4100]));
        assert_eq!(parts[1].end_ms, 4250);
        assert!(parts.iter().all(|p| p.speaker == Some(2)));
        assert_eq!(format!("{}{}", parts[0].translation, parts[1].translation), row.translation);
        assert_eq!(split(std::slice::from_ref(&row), &[], 0)[0].srt_audio_ms, Some([100, 2100]));
        let three = Entry { translation: row.translation.repeat(2), srt_audio_ms: Some([0, 8000]), ..row.clone() };
        let parts = split(&[three], &[], 0);
        assert_eq!(parts.len(), 3);
        for unsplit in [
            Entry { srt_audio_ms: Some([0, 1999]), ..row.clone() },
            Entry { translation: "文".repeat(30), ..row.clone() },
            Entry { lang: "zh".into(), ..row },
        ] {
            assert_eq!(split(&[unsplit], &[], 0).len(), 1);
        }
    }
}
