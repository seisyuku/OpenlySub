// Review-only A2+A3 rules for the Dungeon Meshi glossary.
pub(super) fn correct(text: &str, recent: bool) -> String {
    let guard = ["職業","装備","募集","戦死","先史","先師","代表","優勝","試合","チーム","大会","兵士","戦場","騎士","魔法使い","人の戦士","戦士たち","この戦士","あの戦士","戦士が三人"];
    if guard.iter().any(|g| text.contains(g)) {
        return text.to_owned();
    }
    let mut corrected = text.replace("アセンシィ","センシ");
    for word in ["戦士","せんし","選手"] {
        if !corrected.contains(word) { continue; }
        let mut out = String::new();
        let mut at = 0;
        for (i,_) in corrected.match_indices(word) {
            let left = &corrected[..i];
            let right = &corrected[i+word.len()..];
            let cue = ["さん","くん","君","ちゃん","!","！","?","？","を助","を救","の言動","の言葉"]
                .iter().any(|x| right.starts_with(x)) ||
                ["料理","ドワーフ","グリフィン","名は","助けに来た","なあ","おい"]
                .iter().any(|x| left.contains(x));
            out.push_str(&corrected[at..i]);
            out.push_str(if cue || recent { "センシ" } else { word });
            at = i+word.len();
        }
        out.push_str(&corrected[at..]);
        corrected = out;
    }
    corrected
}

#[test]
fn review_senshi_context_and_guards() {
    assert_eq!(correct("戦士!助けに来たよ戦士!",false),"センシ!助けに来たよセンシ!");
    assert_eq!(correct("選手さんは",false),"センシさんは");
    assert_eq!(correct("戦士はすごい",false),"戦士はすごい");
    assert_eq!(correct("戦士はすごい",true),"センシはすごい");
    assert_eq!(correct("アセンシィ",false),"センシ");
    for text in ["職業は戦士","日本代表の選手","戦死した","この戦士は強い"] {
        assert_eq!(correct(text,true),text);
    }
}
