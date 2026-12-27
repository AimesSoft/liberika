//! Language- and role-aware automatic audio track selection.
//!
//! Ranks candidate audio tracks by:
//! 1. Preferred language match (BCP-47 / ISO-639-1 / ISO-639-2 + script/region
//!    refinement from structured metadata and word-boundary tokenized titles).
//! 2. Track role (main dialogue > dub > audio description / commentary),
//!    combining FFmpeg stream dispositions (`is_comment`, `is_hearing_impaired`,
//!    `is_dub`) with title cues.
//! 3. Container `default` disposition and original stream order as stable
//!    tie-breakers.

use crate::core::{TrackInfo, TrackKind};
use crate::subtitle_selection::{
    ParsedLanguage, RegionVariant, Script, ascii_hyphen_tokens, ascii_word_tokens, contains_any,
    detect_other_title_languages, has_any_token, has_token, match_language_score,
    parse_language_tag, region_applies_to_lang,
};

#[derive(Debug, Default)]
struct AudioTrackSignals {
    primary_langs: Vec<ParsedLanguage>,
    secondary_langs: Vec<ParsedLanguage>,
    is_commentary: bool,
    is_audio_description: bool,
    is_dub: bool,
}

/// Returns audio track IDs ranked from best to worst for `preferred_languages`.
pub fn ranked_audio_tracks(tracks: &[TrackInfo], preferred_languages: &[String]) -> Vec<i64> {
    let prefs: Vec<ParsedLanguage> = preferred_languages
        .iter()
        .filter_map(|tag| parse_language_tag(tag))
        .collect();

    let mut scored: Vec<(i32, usize, i64)> = tracks
        .iter()
        .enumerate()
        .filter(|(_, track)| track.kind == TrackKind::Audio)
        .map(|(order, track)| (score_audio_track(track, &prefs), order, track.id))
        .collect();

    // Higher score first; preserve container track order on ties.
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, _, id)| id).collect()
}

/// Picks the single best audio track ID for `preferred_languages`, or `None`
/// when `tracks` contains no audio tracks.
pub fn select_preferred_audio_track(
    tracks: &[TrackInfo],
    preferred_languages: &[String],
) -> Option<i64> {
    ranked_audio_tracks(tracks, preferred_languages)
        .into_iter()
        .next()
}

fn score_audio_track(track: &TrackInfo, prefs: &[ParsedLanguage]) -> i32 {
    let signals = analyze_audio_track(track);
    let mut score = 0i32;

    if !prefs.is_empty() {
        let mut best_lang_score = 0i32;
        for (rank, pref) in prefs.iter().enumerate() {
            let rank_decay = (rank.min(10) as i32) * 500;
            for cand in &signals.primary_langs {
                let s = match_language_score(pref, cand, false, rank_decay);
                if s > best_lang_score {
                    best_lang_score = s;
                }
            }
            for cand in &signals.secondary_langs {
                let s = match_language_score(pref, cand, true, rank_decay);
                if s > best_lang_score {
                    best_lang_score = s;
                }
            }
        }
        score += best_lang_score;
    }

    // Commentary and audio-description tracks must never beat normal dialogue
    // tracks even when they happen to share the preferred language.
    if signals.is_commentary {
        score -= 15_000;
    }
    if signals.is_audio_description {
        score -= 14_000;
    }
    if signals.is_dub {
        score -= 300;
    }

    // Container default flag breaks ties cleanly among normal dialogue tracks.
    if track.is_default && !signals.is_commentary && !signals.is_audio_description {
        score += 250;
    }

    score
}

fn analyze_audio_track(track: &TrackInfo) -> AudioTrackSignals {
    let mut signals = AudioTrackSignals {
        is_commentary: track.is_comment,
        is_audio_description: track.is_hearing_impaired,
        is_dub: track.is_dub,
        ..AudioTrackSignals::default()
    };

    let meta_lang = track.language.as_deref().and_then(parse_language_tag);
    let title = track.title.as_deref().unwrap_or("");
    let title_lower = title.to_lowercase();
    let tokens = ascii_word_tokens(&title_lower);
    let hyphen_tokens = ascii_hyphen_tokens(&title_lower);

    let has_simp_cjk = contains_any(
        &title_lower,
        &["国语", "國語", "国配", "普通话", "普通話", "大陆", "简体"],
    );
    let has_trad_cjk = contains_any(
        &title_lower,
        &[
            "粤语", "粵語", "港配", "台配", "台灣", "台湾", "香港", "繁體",
        ],
    );
    let has_generic_zh_cjk = contains_any(
        &title_lower,
        &["中文", "汉语", "漢語", "华语", "華語", "中配"],
    );

    let meta_is_zh_or_none = meta_lang.as_ref().is_none_or(|lang| lang.primary == "zh");
    let has_simp_ascii = has_any_token(&tokens, &["mandarin", "cmn", "chs", "hans"])
        || has_any_token(&hyphen_tokens, &["zh-hans", "zh-cn", "zh-sg"])
        || (meta_is_zh_or_none && has_any_token(&tokens, &["cn"]));
    let has_trad_ascii = has_any_token(&tokens, &["cantonese", "yue", "cht", "hant"])
        || has_any_token(&hyphen_tokens, &["zh-hant", "zh-tw", "zh-hk", "zh-mo"])
        || (meta_is_zh_or_none && has_any_token(&tokens, &["tw", "hk"]));
    let has_generic_zh_ascii = has_any_token(&tokens, &["chinese", "chi", "zho", "zh"]);

    let title_zh_script = match (
        has_simp_cjk || has_simp_ascii,
        has_trad_cjk || has_trad_ascii,
    ) {
        (true, false) => Some(Script::Hans),
        (false, true) => Some(Script::Hant),
        _ => None,
    };
    let title_mentions_zh = title_zh_script.is_some() || has_generic_zh_cjk || has_generic_zh_ascii;

    let title_region = if (has_token(&tokens, "latin") && has_token(&tokens, "american"))
        || has_any_token(&tokens, &["latam", "latinamerican"])
        || contains_any(&title_lower, &["拉丁美洲", "拉美"])
    {
        Some(RegionVariant::LatAm)
    } else if has_any_token(&tokens, &["brazilian", "brazil"])
        || contains_any(&title_lower, &["巴西"])
    {
        Some(RegionVariant::Brazil)
    } else if has_any_token(&tokens, &["european", "castilian", "spain", "portugal"])
        || contains_any(&title_lower, &["欧洲", "歐洲"])
    {
        Some(RegionVariant::Europe)
    } else {
        None
    };

    if let Some(mut lang) = meta_lang {
        if lang.primary == "zh" && lang.script.is_none() {
            lang.script = title_zh_script;
        }
        if lang.region.is_none() && region_applies_to_lang(title_region, &lang.primary) {
            lang.region = title_region;
        }
        signals.primary_langs.push(lang);
    }

    if title_mentions_zh && !signals.primary_langs.iter().any(|l| l.primary == "zh") {
        signals.primary_langs.push(ParsedLanguage {
            primary: "zh".into(),
            script: title_zh_script,
            region: None,
        });
    }

    // Also recognize anime Japanese/English audio cues like `日配` / `英配`.
    if contains_any(&title_lower, &["日配", "日语", "日語", "日本語", "日音"])
        && !signals.primary_langs.iter().any(|l| l.primary == "ja")
    {
        signals.primary_langs.push(ParsedLanguage {
            primary: "ja".into(),
            script: None,
            region: None,
        });
    }
    if contains_any(&title_lower, &["英配", "英语", "英語", "英音"])
        && !signals.primary_langs.iter().any(|l| l.primary == "en")
    {
        signals.primary_langs.push(ParsedLanguage {
            primary: "en".into(),
            script: None,
            region: None,
        });
    }

    for lang in detect_other_title_languages(&title_lower, &tokens, title_region) {
        if signals
            .primary_langs
            .iter()
            .any(|l| l.primary == lang.primary)
        {
            continue;
        }
        if signals.primary_langs.is_empty() {
            signals.primary_langs.push(lang);
        } else {
            signals.secondary_langs.push(lang);
        }
    }

    if has_any_token(&tokens, &["commentary", "comments", "comment"])
        || contains_any(
            &title_lower,
            &[
                "评论",
                "評論",
                "解说",
                "解說",
                "副音轨",
                "副音軌",
                "コメンタリー",
            ],
        )
    {
        signals.is_commentary = true;
    }

    if (has_token(&tokens, "audio") && has_any_token(&tokens, &["description", "descriptive"]))
        || (has_token(&tokens, "visually") && has_token(&tokens, "impaired"))
        || has_any_token(&tokens, &["ad", "sdh", "descriptive"])
        || contains_any(
            &title_lower,
            &["口述影像", "无障碍", "無障礙", "音声ガイド", "視覚障害"],
        )
    {
        signals.is_audio_description = true;
    }

    if has_any_token(&tokens, &["dub", "dubbed"])
        || contains_any(
            &title_lower,
            &["配音", "吹替", "国配", "台配", "港配", "英配"],
        )
    {
        signals.is_dub = true;
    }

    signals
}

#[cfg(test)]
mod tests {
    use super::*;

    fn audio(
        id: i64,
        language: Option<&str>,
        title: Option<&str>,
        is_default: bool,
        is_comment: bool,
        is_hearing_impaired: bool,
        is_dub: bool,
    ) -> TrackInfo {
        let mut info = TrackInfo::embedded(id, TrackKind::Audio);
        info.language = language.map(str::to_string);
        info.title = title.map(str::to_string);
        info.codec = Some("aac".into());
        info.is_default = is_default;
        info.is_comment = is_comment;
        info.is_hearing_impaired = is_hearing_impaired;
        info.is_dub = is_dub;
        info
    }

    #[test]
    fn dual_audio_anime_prefers_japanese_over_english_default_for_non_english_prefs() {
        let tracks = vec![
            audio(1, Some("eng"), Some("English"), true, false, false, false),
            audio(2, Some("jpn"), Some("Japanese"), false, false, false, false),
        ];
        // Cataloged Japanese anime under Chinese UI: `["ja", "zh-Hans", "zh"]`.
        assert_eq!(
            select_preferred_audio_track(&tracks, &["ja".into(), "zh-Hans".into(), "zh".into()]),
            Some(2)
        );
        // Uncataloged dual-audio anime under Chinese UI: `["zh-Hans", "zh", "ja"]`.
        assert_eq!(
            select_preferred_audio_track(&tracks, &["zh-Hans".into(), "zh".into(), "ja".into()]),
            Some(2)
        );
        // English UI prefers English track.
        assert_eq!(
            select_preferred_audio_track(&tracks, &["en".into(), "ja".into()]),
            Some(1)
        );
    }

    #[test]
    fn commentary_and_audio_description_never_beat_main_dialogue() {
        let tracks = vec![
            audio(
                1,
                Some("jpn"),
                Some("Japanese Commentary"),
                true,
                true,
                false,
                false,
            ),
            audio(
                2,
                Some("jpn"),
                Some("Audio Description"),
                false,
                false,
                true,
                false,
            ),
            audio(3, Some("eng"), Some("English"), false, false, false, false),
        ];
        assert_eq!(
            select_preferred_audio_track(&tracks, &["ja".into(), "zh-Hans".into()]),
            Some(3)
        );
    }

    #[test]
    fn prefers_original_over_dub_within_same_language() {
        let tracks = vec![
            audio(1, Some("zh"), Some("台配"), false, false, false, true),
            audio(2, Some("zh"), Some("国语原声"), false, false, false, false),
        ];
        assert_eq!(
            select_preferred_audio_track(&tracks, &["zh-Hans".into(), "zh".into()]),
            Some(2)
        );
    }

    #[test]
    fn falls_back_to_container_default_when_no_preferred_language_matches() {
        let tracks = vec![
            audio(1, Some("fre"), Some("French"), false, false, false, false),
            audio(2, Some("kor"), Some("Korean"), true, false, false, false),
        ];
        assert_eq!(
            select_preferred_audio_track(&tracks, &["zh-Hans".into(), "ja".into()]),
            Some(2)
        );
    }
}
