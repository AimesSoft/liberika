//! Language- and role-aware subtitle track selection.
//!
//! Ranks candidate subtitle tracks by:
//! 1. Preferred user language match (BCP-47 / ISO-639-1 / ISO-639-2 + script &
//!    region refinement from structured tags and word-boundary tokenized titles).
//! 2. Track completeness / role (full dialogue > SDH/CC/Dubtitle > Commentary >
//!    Forced / Signs & Songs), combining FFmpeg stream dispositions with title
//!    signals.
//! 3. Subtitle codec quality (ASS/SSA > plain text SRT/WebVTT > bitmap PGS/DVD).
//! 4. Container `default` disposition and original stream order as stable
//!    tie-breakers.

use crate::core::{TrackInfo, TrackKind, TrackSource};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Script {
    Hans,
    Hant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RegionVariant {
    LatAm,
    Brazil,
    Europe,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedLanguage {
    pub(crate) primary: String,
    pub(crate) script: Option<Script>,
    pub(crate) region: Option<RegionVariant>,
}

#[derive(Debug, Default)]
struct TrackSignals {
    /// Primary language(s) this track targets (ordered by confidence).
    primary_langs: Vec<ParsedLanguage>,
    /// Secondary language(s) mentioned alongside a primary language (e.g. `ja`
    /// in a `简日双语` / `SC&JP` Chinese fansub track).
    secondary_langs: Vec<ParsedLanguage>,
    is_forced_or_signs: bool,
    is_commentary: bool,
    is_sdh: bool,
    is_dubtitle: bool,
}

/// Ranks subtitle tracks in preference order, using script and region to
/// refine matches within a language. If a sidecar has no language metadata,
/// its filename can supply the tag (e.g. `movie.en.srt` or `movie.pt-BR.ass`).
pub fn ranked_subtitle_tracks(tracks: &[TrackInfo], preferred_languages: &[String]) -> Vec<i64> {
    let prefs: Vec<ParsedLanguage> = preferred_languages
        .iter()
        .filter_map(|tag| parse_language_tag(tag))
        .collect();

    let mut scored: Vec<_> = tracks
        .iter()
        .enumerate()
        .filter(|(_, track)| track.kind == TrackKind::Subtitle)
        .map(|(order, track)| (score_subtitle_track(track, &prefs), order, track.id))
        .collect();

    // Higher score first; preserve container track order on ties.
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, _, id)| id).collect()
}

/// Picks the single best subtitle track ID for `preferred_languages`, or `None`
/// when `tracks` contains no subtitle tracks.
pub fn select_preferred_subtitle_track(
    tracks: &[TrackInfo],
    preferred_languages: &[String],
) -> Option<i64> {
    ranked_subtitle_tracks(tracks, preferred_languages)
        .into_iter()
        .next()
}

/// Promotes explicitly preferred track IDs (e.g. a user's previously attached
/// external subtitle for the current file) ahead of language-ranked candidates
/// while keeping fallback order intact.
pub fn prioritize_preferred_tracks(ranked: Vec<i64>, preferred_ids: &[i64]) -> Vec<i64> {
    if preferred_ids.is_empty() {
        return ranked;
    }
    let mut out = Vec::with_capacity(ranked.len());
    for &id in preferred_ids {
        if ranked.contains(&id) && !out.contains(&id) {
            out.push(id);
        }
    }
    for id in ranked {
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

fn score_subtitle_track(track: &TrackInfo, prefs: &[ParsedLanguage]) -> (bool, usize, i32) {
    let signals = analyze_track(track);
    let (mut priority, mut score) =
        language_match(prefs, &signals.primary_langs, &signals.secondary_langs);

    let dialogue = !signals.is_forced_or_signs && !signals.is_commentary;
    if track.source == TrackSource::External {
        if signals.primary_langs.is_empty() && dialogue {
            // A neutral exact-stem sidecar (e.g. `ep01.ass` with no explicit
            // language suffix) was intentionally placed beside the video, so
            // it beats embedded tracks while yielding to an external sidecar
            // that explicitly matches the user's top language (e.g. `ep01.sc.ass`).
            priority = prefs.len();
            // Keep this between the embedded and sidecar match scores,
            // accounting for the extra points a script or region can earn.
            let variant = prefs
                .first()
                .is_some_and(|p| p.script.is_some() || p.region.is_some());
            score += if variant { 12_500 } else { 11_000 };
        } else {
            // External sidecars with an explicit language tag beat embedded
            // tracks of the same language tier without overriding a much
            // better-matching embedded language.
            score += 1_500;
        }
    }

    // Role / completeness penalties: full dialogue always beats forced/signs,
    // commentary, SDH, and dubtitles within the same language tier.
    if signals.is_forced_or_signs {
        score -= 5_000;
    }
    if signals.is_commentary {
        score -= 4_500;
    }
    if signals.is_sdh {
        score -= 600;
    }
    if signals.is_dubtitle {
        score -= 500;
    }

    // Container default flag is a clean positive signal when not forced/commentary.
    if track.is_default && dialogue {
        score += 150;
    }

    // Format / renderability tie-breaker within the same language & role.
    score += codec_quality_score(track.codec.as_deref());

    // Keep full dialogue in a requested language ahead of signs and commentary.
    let dialogue_match = priority > 0 && dialogue;
    (dialogue_match, priority, score)
}

/// Compare preference order separately from quality. A more specific script or
/// region can break a tie within a language, never promote a later preference.
pub(crate) fn language_match(
    prefs: &[ParsedLanguage],
    primary: &[ParsedLanguage],
    secondary: &[ParsedLanguage],
) -> (usize, i32) {
    for (index, pref) in prefs.iter().enumerate() {
        let mut best = 0;
        for candidate in primary {
            best = best.max(match_language_score(pref, candidate, false));
        }
        for candidate in secondary {
            best = best.max(match_language_score(pref, candidate, true));
        }
        if best > 0 {
            return (prefs.len() - index, best);
        }
    }
    (0, 0)
}

fn match_language_score(pref: &ParsedLanguage, cand: &ParsedLanguage, is_secondary: bool) -> i32 {
    if pref.primary != cand.primary {
        return 0;
    }
    let mut score = if is_secondary { 8_500 } else { 10_000 };

    // Script matching (critical for zh-Hans vs zh-Hant).
    match (pref.script, cand.script) {
        (Some(p), Some(c)) if p == c => score += 2_000,
        (Some(_), None) => score += 400, // Generic zh slightly beats opposite script
        (Some(_), Some(_)) => {}         // Opposite script: still matches primary zh as fallback
        (None, Some(Script::Hans)) if pref.primary == "zh" => score += 200,
        _ => {}
    }

    // Regional variant matching (e.g. es-419 Latin American vs es-ES European,
    // pt-BR Brazilian vs pt-PT European).
    match (pref.region, cand.region) {
        (Some(p), Some(c)) if p == c => score += 1_500,
        (Some(_), None) => score += 200,
        _ => {}
    }

    score
}

fn codec_quality_score(codec: Option<&str>) -> i32 {
    let Some(raw) = codec else {
        return 40;
    };
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "ass" | "ssa" => 120,
        "subrip" | "srt" | "webvtt" | "mov_text" | "text" | "utf8" | "ttml" | "sami" => 80,
        "hdmv_pgs_subtitle" | "pgssub" | "dvd_subtitle" | "vobsub" | "dvb_subtitle" | "xsub" => 10,
        _ => 40,
    }
}

fn analyze_track(track: &TrackInfo) -> TrackSignals {
    let mut signals = TrackSignals {
        is_forced_or_signs: track.is_forced,
        is_commentary: track.is_comment,
        is_sdh: track.is_hearing_impaired,
        is_dubtitle: track.is_dub,
        ..TrackSignals::default()
    };

    let mut meta_lang = track.language.as_deref().and_then(parse_language_tag);
    // For external sidecars, avoid mistaking release-name tags inside the
    // video stem (such as `[Eng Sub]` or `[Dual Audio]`) for the subtitle's
    // own language. Trust explicit `track.language` when provided, and
    // otherwise inspect only the trailing dot-separated suffix before the
    // subtitle extension (e.g. `ep01.sc.ass` -> `sc`).
    let external_title_scope: Option<&str> = if track.source == TrackSource::External {
        if meta_lang.is_some() {
            Some("")
        } else {
            let raw = track.title.as_deref().unwrap_or("");
            let stem = strip_subtitle_extension(raw);
            if let Some((base, suffix)) = stem.rsplit_once('.') {
                // In movie.en.hi.srt, "hi" marks hearing-impaired subtitles.
                // In movie.hi.srt it is the language tag for Hindi.
                let role = matches!(
                    suffix.to_ascii_lowercase().as_str(),
                    "hi" | "sdh" | "cc" | "forced"
                );
                if role
                    && let Some((_, tag)) = base.rsplit_once('.')
                    && let Some(lang) = parse_language_tag(tag)
                {
                    meta_lang = Some(lang);
                    Some(suffix)
                } else {
                    meta_lang = parse_language_tag(suffix);
                    Some(if suffix.eq_ignore_ascii_case("hi") {
                        ""
                    } else {
                        suffix
                    })
                }
            } else if !raw.contains('[') && !raw.contains('(') && raw.len() <= 32 {
                Some(stem)
            } else {
                Some("")
            }
        }
    } else {
        None
    };
    let title = external_title_scope.unwrap_or_else(|| track.title.as_deref().unwrap_or(""));
    let title_lower = title.to_lowercase();
    let tokens = ascii_word_tokens(&title_lower);
    let hyphen_tokens = ascii_hyphen_tokens(&title_lower);

    // 1. Detect Chinese script & language cues from title.
    let has_simp_cjk = contains_any(
        &title_lower,
        &[
            "简体",
            "简中",
            "简日",
            "简英",
            "简双",
            "中简",
            "国语简",
            "大陆",
            "双语简",
            "雙語簡",
        ],
    );
    let has_trad_cjk = contains_any(
        &title_lower,
        &[
            "繁體", "繁体", "繁中", "繁日", "繁英", "繁双", "繁雙", "中繁", "正體", "正体", "台灣",
            "台湾", "香港", "粵語", "粤语",
        ],
    );
    let has_generic_zh_cjk = contains_any(
        &title_lower,
        &[
            "中文", "汉语", "漢語", "华语", "華語", "中字", "中英", "中日", "双语", "雙語",
        ],
    );

    let meta_is_zh_or_none = meta_lang.as_ref().is_none_or(|lang| lang.primary == "zh");

    let has_simp_ascii = has_any_token(
        &tokens,
        &[
            "simplified",
            "simp",
            "chs",
            "sc",
            "gb",
            "gbk",
            "hans",
            "scjp",
            "jpsc",
            "chsjp",
            "chsjpn",
            "jpchs",
            "jpnchs",
        ],
    ) || has_any_token(
        &hyphen_tokens,
        &[
            "zh-hans", "zh-cn", "zh-sg", "zh-chs", "chi-hans", "zho-hans",
        ],
    ) || (meta_is_zh_or_none && has_any_token(&tokens, &["cn"]));

    let has_trad_ascii = has_any_token(
        &tokens,
        &[
            "traditional",
            "trad",
            "cht",
            "tc",
            "big5",
            "hant",
            "tcjp",
            "jptc",
            "chtjp",
            "chtjpn",
            "jpcht",
            "jpncht",
            "cantonese",
        ],
    ) || has_any_token(
        &hyphen_tokens,
        &[
            "zh-hant", "zh-tw", "zh-hk", "zh-mo", "zh-cht", "chi-hant", "zho-hant",
        ],
    ) || (meta_is_zh_or_none && has_any_token(&tokens, &["tw", "hk"]));

    let has_generic_zh_ascii =
        has_any_token(&tokens, &["chinese", "chi", "zho", "zh", "cmn", "mandarin"]);

    let title_zh_script = match (
        has_simp_cjk || has_simp_ascii,
        has_trad_cjk || has_trad_ascii,
    ) {
        (true, false) => Some(Script::Hans),
        (false, true) => Some(Script::Hant),
        _ => None,
    };
    let title_mentions_zh = title_zh_script.is_some() || has_generic_zh_cjk || has_generic_zh_ascii;

    // 2. Detect regional refinements from title (for Spanish & Portuguese).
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

    // 3. Build primary & secondary language candidates.
    if let Some(mut lang) = meta_lang.clone() {
        if lang.primary == "zh" && lang.script.is_none() {
            lang.script = title_zh_script;
        }
        if lang.region.is_none() && region_applies_to_lang(title_region, &lang.primary) {
            lang.region = title_region;
        }
        signals.primary_langs.push(lang);
    }

    if title_mentions_zh {
        let already_zh = signals.primary_langs.iter().any(|l| l.primary == "zh");
        if !already_zh {
            let parsed = ParsedLanguage {
                primary: "zh".into(),
                script: title_zh_script,
                region: None,
            };
            // If metadata says `und`/missing (no primary yet), or if a Chinese
            // fansub left `language=jpn`/`eng` on a `简体中文`/`SC&JP` track,
            // treat Chinese as primary!
            signals.primary_langs.push(parsed);
        }
    }

    // Detect other languages from title (useful when `track.language` is missing
    // or `"und"`, or to record secondary language of bilingual tracks).
    let title_other_langs = detect_other_title_languages(&title_lower, &tokens, title_region);
    for lang in title_other_langs {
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

    // 4. Role / completeness signals from title.
    let explicit_full = has_any_token(&tokens, &["full", "dialogue", "dialog"])
        || contains_any(&title_lower, &["完整", "全字幕", "全对话", "全對話"]);

    if !explicit_full {
        let forced_or_signs_title = has_any_token(
            &tokens,
            &[
                "forced", "signs", "sign", "songs", "song", "lyrics", "lyric", "karaoke", "oped",
                "titles", "screen",
            ],
        ) || contains_any(
            &title_lower,
            &[
                "屏幕字",
                "屏幕",
                "特效字",
                "歌词",
                "歌詞",
                "强制",
                "強制",
                "仅特效",
                "僅特效",
            ],
        );
        if forced_or_signs_title {
            signals.is_forced_or_signs = true;
        }
    }

    let commentary_title = has_any_token(&tokens, &["commentary", "comments", "comment"])
        || contains_any(
            &title_lower,
            &["评论", "評論", "解说", "解說", "副音轨", "副音軌"],
        );
    if commentary_title {
        signals.is_commentary = true;
    }

    let sdh_title = has_any_token(&tokens, &["sdh", "cc", "hi", "deaf"])
        || title_lower.contains("hard of hearing")
        || contains_any(&title_lower, &["听障", "聽障", "闭路", "閉路"]);
    if sdh_title {
        signals.is_sdh = true;
    }

    let dubtitle_title = has_any_token(&tokens, &["dubtitle", "dubtitles", "dub", "mtl"])
        || contains_any(&title_lower, &["机翻", "機翻"]);
    if dubtitle_title {
        signals.is_dubtitle = true;
    }

    signals
}

pub(crate) fn region_applies_to_lang(region: Option<RegionVariant>, primary: &str) -> bool {
    matches!(
        (region, primary),
        (Some(RegionVariant::LatAm | RegionVariant::Europe), "es")
            | (Some(RegionVariant::Brazil | RegionVariant::Europe), "pt")
    )
}

pub(crate) fn detect_other_title_languages(
    title_lower: &str,
    tokens: &[&str],
    title_region: Option<RegionVariant>,
) -> Vec<ParsedLanguage> {
    let mut out = Vec::new();
    let mut push = |primary: &str| {
        if !out.iter().any(|l: &ParsedLanguage| l.primary == primary) {
            out.push(ParsedLanguage {
                primary: primary.into(),
                script: None,
                region: if region_applies_to_lang(title_region, primary) {
                    title_region
                } else {
                    None
                },
            });
        }
    };

    if has_any_token(tokens, &["english", "eng"])
        || contains_any(title_lower, &["英文", "英语", "英語"])
    {
        push("en");
    }
    if has_any_token(
        tokens,
        &[
            "japanese", "jpn", "jp", "scjp", "jpsc", "tcjp", "jptc", "chsjp", "chsjpn", "chtjp",
            "chtjpn", "jpchs", "jpcht",
        ],
    ) || contains_any(
        title_lower,
        &["日本語", "日文", "日语", "日語", "简日", "繁日", "中日"],
    ) {
        push("ja");
    }
    if has_any_token(tokens, &["korean", "kor"])
        || contains_any(title_lower, &["한국어", "韩语", "韓語", "韩文", "韓文"])
    {
        push("ko");
    }
    if has_any_token(tokens, &["french", "fre", "fra", "francais"])
        || contains_any(title_lower, &["français", "法语", "法語", "法文"])
    {
        push("fr");
    }
    if has_any_token(tokens, &["german", "ger", "deu", "deutsch"])
        || contains_any(title_lower, &["德语", "德語", "德文"])
    {
        push("de");
    }
    if has_any_token(tokens, &["spanish", "spa", "espanol", "castilian"])
        || contains_any(title_lower, &["español", "西班牙语", "西班牙語"])
    {
        push("es");
    }
    if has_any_token(tokens, &["portuguese", "por", "portugues"])
        || contains_any(title_lower, &["português", "葡萄牙语", "葡萄牙語"])
    {
        push("pt");
    }
    if has_any_token(tokens, &["russian", "rus"])
        || contains_any(title_lower, &["русский", "俄语", "俄語", "俄文"])
    {
        push("ru");
    }
    if has_any_token(tokens, &["italian", "ita", "italiano"]) {
        push("it");
    }
    if has_any_token(tokens, &["arabic", "ara"]) {
        push("ar");
    }
    if has_any_token(tokens, &["dutch", "dut", "nld", "nederlands"]) {
        push("nl");
    }
    if has_any_token(tokens, &["thai", "tha"]) {
        push("th");
    }
    if has_any_token(tokens, &["vietnamese", "vie"]) {
        push("vi");
    }
    if has_any_token(tokens, &["indonesian", "ind"]) {
        push("id");
    }
    out
}

pub(crate) fn parse_language_tag(raw: &str) -> Option<ParsedLanguage> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Strip POSIX encoding/modifier suffixes such as `.UTF-8` or `@euro`.
    let cleaned = trimmed.split(['.', '@']).next().unwrap_or("").trim();
    if cleaned.is_empty() {
        return None;
    }

    let parts: Vec<String> = cleaned
        .split(['-', '_'])
        .filter(|part| !part.is_empty())
        .map(|part| part.to_ascii_lowercase())
        .collect();
    let first = parts.first()?.as_str();

    // Handle direct anime/fansub shorthand tags first.
    match first {
        "chs" | "sc" => {
            return Some(ParsedLanguage {
                primary: "zh".into(),
                script: Some(Script::Hans),
                region: None,
            });
        }
        "cht" | "tc" => {
            return Some(ParsedLanguage {
                primary: "zh".into(),
                script: Some(Script::Hant),
                region: None,
            });
        }
        "und" | "unk" | "mul" | "zxx" | "c" | "posix" => return None,
        _ => {}
    }

    let primary = normalize_iso_language(first)?;
    let mut script = None;
    let mut region = None;

    for subtag in parts.iter().skip(1) {
        match subtag.as_str() {
            "hans" | "chs" | "cn" | "sg" | "sc" if primary == "zh" => {
                script = Some(Script::Hans);
            }
            "hant" | "cht" | "tw" | "hk" | "mo" | "tc" if primary == "zh" => {
                script = Some(Script::Hant);
            }
            "419" | "mx" | "ar" | "co" | "cl" | "pe" | "ve" | "ec" | "uy" | "py" | "bo" | "cr"
            | "pa" | "gt" | "hn" | "sv" | "ni" | "do" | "cu" | "pr" | "latam"
                if primary == "es" =>
            {
                region = Some(RegionVariant::LatAm);
            }
            "es" if primary == "es" => {
                region = Some(RegionVariant::Europe);
            }
            "br" if primary == "pt" => {
                region = Some(RegionVariant::Brazil);
            }
            "pt" if primary == "pt" => {
                region = Some(RegionVariant::Europe);
            }
            _ => {}
        }
    }

    Some(ParsedLanguage {
        primary: primary.to_string(),
        script,
        region,
    })
}

fn normalize_iso_language(code: &str) -> Option<&'static str> {
    match code {
        "zh" | "chi" | "zho" | "cmn" => Some("zh"),
        "en" | "eng" => Some("en"),
        "ja" | "jpn" | "jap" => Some("ja"),
        "ko" | "kor" => Some("ko"),
        "fr" | "fre" | "fra" => Some("fr"),
        "de" | "ger" | "deu" => Some("de"),
        "es" | "spa" => Some("es"),
        "pt" | "por" => Some("pt"),
        "ru" | "rus" => Some("ru"),
        "it" | "ita" => Some("it"),
        "ar" | "ara" => Some("ar"),
        "nl" | "dut" | "nld" => Some("nl"),
        "pl" | "pol" => Some("pl"),
        "tr" | "tur" => Some("tr"),
        "vi" | "vie" => Some("vi"),
        "th" | "tha" => Some("th"),
        "id" | "ind" => Some("id"),
        "ms" | "may" | "msa" => Some("ms"),
        "he" | "heb" | "iw" => Some("he"),
        "uk" | "ukr" => Some("uk"),
        "sv" | "swe" => Some("sv"),
        "no" | "nor" | "nob" | "nno" => Some("no"),
        "da" | "dan" => Some("da"),
        "fi" | "fin" => Some("fi"),
        "cs" | "cze" | "ces" => Some("cs"),
        "hu" | "hun" => Some("hu"),
        "ro" | "rum" | "ron" => Some("ro"),
        "el" | "gre" | "ell" => Some("el"),
        "ca" | "cat" => Some("ca"),
        "hr" | "hrv" => Some("hr"),
        "eu" | "baq" | "eus" => Some("eu"),
        "gl" | "glg" => Some("gl"),
        "tl" | "fil" | "tgl" => Some("tl"),
        "hi" | "hin" => Some("hi"),
        "sk" | "slo" | "slk" => Some("sk"),
        "sl" | "slv" => Some("sl"),
        "bg" | "bul" => Some("bg"),
        "sr" | "srp" => Some("sr"),
        "lt" | "lit" => Some("lt"),
        "lv" | "lav" => Some("lv"),
        "et" | "est" => Some("et"),
        "fa" | "per" | "fas" => Some("fa"),
        "ur" | "urd" => Some("ur"),
        "bn" | "ben" => Some("bn"),
        "ta" | "tam" => Some("ta"),
        "te" | "tel" => Some("te"),
        "ml" | "mal" => Some("ml"),
        "kn" | "kan" => Some("kn"),
        "mr" | "mar" => Some("mr"),
        "pa" | "pan" => Some("pa"),
        "gu" | "guj" => Some("gu"),
        "is" | "ice" | "isl" => Some("is"),
        "cy" | "wel" | "cym" => Some("cy"),
        "ga" | "gle" => Some("ga"),
        "af" | "afr" => Some("af"),
        "sw" | "swa" => Some("sw"),
        _ => None,
    }
}

fn strip_subtitle_extension(name: &str) -> &str {
    if let Some((stem, ext)) = name.rsplit_once('.') {
        if matches!(
            ext.to_ascii_lowercase().as_str(),
            "ass" | "ssa" | "srt" | "vtt" | "sup" | "sub" | "idx"
        ) {
            return stem;
        }
    }
    name
}

pub(crate) fn ascii_word_tokens(lower: &str) -> Vec<&str> {
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect()
}

pub(crate) fn ascii_hyphen_tokens(lower: &str) -> Vec<&str> {
    lower
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .filter(|part| part.contains('-') || part.contains('_'))
        .collect()
}

pub(crate) fn has_token(tokens: &[&str], needle: &str) -> bool {
    tokens.iter().any(|t| *t == needle)
}

pub(crate) fn has_any_token(tokens: &[&str], needles: &[&str]) -> bool {
    tokens
        .iter()
        .any(|t| needles.iter().any(|needle| t == needle))
}

pub(crate) fn contains_any(text: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| text.contains(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sub(
        id: i64,
        language: Option<&str>,
        title: Option<&str>,
        codec: Option<&str>,
        is_default: bool,
        is_forced: bool,
        is_hearing_impaired: bool,
    ) -> TrackInfo {
        let mut t = TrackInfo::embedded(id, TrackKind::Subtitle);
        t.language = language.map(str::to_string);
        t.title = title.map(str::to_string);
        t.codec = codec.map(str::to_string);
        t.is_default = is_default;
        t.is_forced = is_forced;
        t.is_hearing_impaired = is_hearing_impaired;
        t
    }

    fn ranma_s03e12_tracks() -> Vec<TrackInfo> {
        vec![
            TrackInfo::embedded(0, TrackKind::Video),
            TrackInfo::embedded(1, TrackKind::Audio),
            TrackInfo::embedded(2, TrackKind::Audio),
            sub(
                3,
                Some("eng"),
                Some("Forced"),
                Some("subrip"),
                false,
                true,
                false,
            ),
            sub(4, Some("eng"), None, Some("subrip"), true, false, false),
            sub(
                5,
                Some("eng"),
                Some("Dubtitle"),
                Some("subrip"),
                false,
                false,
                false,
            ),
            sub(6, Some("jpn"), None, Some("subrip"), false, false, false),
            sub(
                7,
                Some("jpn"),
                Some("SDH"),
                Some("subrip"),
                false,
                false,
                true,
            ),
            sub(
                14,
                Some("spa"),
                Some("Latin American"),
                Some("subrip"),
                false,
                false,
                false,
            ),
            sub(
                15,
                Some("spa"),
                Some("European"),
                Some("subrip"),
                false,
                false,
                false,
            ),
            sub(29, Some("dut"), None, Some("subrip"), false, false, false),
            sub(
                31,
                Some("por"),
                Some("Brazilian"),
                Some("subrip"),
                false,
                false,
                false,
            ),
            sub(
                32,
                Some("por"),
                Some("European"),
                Some("subrip"),
                false,
                false,
                false,
            ),
            sub(
                39,
                Some("chi"),
                Some("Simplified"),
                Some("subrip"),
                false,
                false,
                false,
            ),
            sub(
                40,
                Some("chi"),
                Some("Traditional"),
                Some("subrip"),
                false,
                false,
                false,
            ),
        ]
    }

    #[test]
    fn ranma_s03e12_picks_matching_track_for_every_user_locale() {
        let tracks = ranma_s03e12_tracks();

        // Simplified Chinese user -> Simplified · SUBRIP (id=39)
        assert_eq!(
            select_preferred_subtitle_track(&tracks, &["zh-CN".into(), "zh-Hans".into()]),
            Some(39)
        );
        // Traditional Chinese user -> Traditional · SUBRIP (id=40)
        assert_eq!(
            select_preferred_subtitle_track(&tracks, &["zh-TW".into()]),
            Some(40)
        );
        // English user -> full ENG (id=4), NOT Forced (id=3) or Dubtitle (id=5)
        assert_eq!(
            select_preferred_subtitle_track(&tracks, &["en-US".into()]),
            Some(4)
        );
        // Japanese user -> clean JPN (id=6), NOT SDH (id=7)
        assert_eq!(
            select_preferred_subtitle_track(&tracks, &["ja-JP".into()]),
            Some(6)
        );
        // Latin American Spanish user -> id=14; European Spanish -> id=15
        assert_eq!(
            select_preferred_subtitle_track(&tracks, &["es-MX".into()]),
            Some(14)
        );
        assert_eq!(
            select_preferred_subtitle_track(&tracks, &["es-ES".into()]),
            Some(15)
        );
        // Brazilian Portuguese -> id=31; European Portuguese -> id=32
        assert_eq!(
            select_preferred_subtitle_track(&tracks, &["pt-BR".into()]),
            Some(31)
        );
        assert_eq!(
            select_preferred_subtitle_track(&tracks, &["pt-PT".into()]),
            Some(32)
        );
        // No preferred language / unmatched language -> avoids Forced (id=3), picks default full (id=4)
        assert_eq!(select_preferred_subtitle_track(&tracks, &[]), Some(4));
        assert_eq!(
            select_preferred_subtitle_track(&tracks, &["fr-FR".into()]),
            Some(4)
        );
    }

    #[test]
    fn word_boundary_tokenization_prevents_sc_tc_false_positives() {
        let tracks = vec![
            sub(
                1,
                Some("dut"),
                Some("Dutch"),
                Some("subrip"),
                false,
                false,
                false,
            ),
            sub(
                2,
                Some("eng"),
                Some("Scottish Description"),
                Some("subrip"),
                false,
                false,
                false,
            ),
            sub(
                3,
                Some("chi"),
                Some("中文"),
                Some("ass"),
                false,
                false,
                false,
            ),
        ];
        // Neither "Dutch" (contains "tc") nor "Scottish Description" (contains "sc")
        // may steal the match from actual Chinese track 3.
        assert_eq!(
            select_preferred_subtitle_track(&tracks, &["zh-Hans".into()]),
            Some(3)
        );
        assert_eq!(
            select_preferred_subtitle_track(&tracks, &["zh-Hant".into()]),
            Some(3)
        );
    }

    #[test]
    fn anime_fansub_bilingual_and_codec_tiebreakers() {
        let tracks = vec![
            sub(
                1,
                Some("chi"),
                Some("简体特效字 Signs & Songs"),
                Some("ass"),
                true,
                false,
                false,
            ),
            sub(
                2,
                Some("chi"),
                Some("简日双语"),
                Some("ass"),
                false,
                false,
                false,
            ),
            sub(
                3,
                Some("chi"),
                Some("简体"),
                Some("subrip"),
                false,
                false,
                false,
            ),
            sub(
                4,
                Some("chi"),
                Some("繁日双语"),
                Some("ass"),
                false,
                false,
                false,
            ),
            sub(
                5,
                Some("jpn"),
                Some("日本語"),
                Some("subrip"),
                false,
                false,
                false,
            ),
        ];
        // Simplified Chinese user: skips Signs & Songs (id=1), prefers ASS (id=2) over SRT (id=3).
        assert_eq!(
            select_preferred_subtitle_track(&tracks, &["zh-Hans".into()]),
            Some(2)
        );
        // Traditional Chinese user: picks 繁日双语 ASS (id=4).
        assert_eq!(
            select_preferred_subtitle_track(&tracks, &["zh-Hant".into()]),
            Some(4)
        );
        // Japanese user: picks pure JPN (id=5) over Chinese-primary bilingual (id=2).
        assert_eq!(
            select_preferred_subtitle_track(&tracks, &["ja".into()]),
            Some(5)
        );
    }

    #[test]
    fn simplified_user_falls_back_to_traditional_when_only_forced_simplified_exists() {
        let tracks = vec![
            sub(
                1,
                Some("chi"),
                Some("Simplified Forced"),
                Some("ass"),
                false,
                true,
                false,
            ),
            sub(
                2,
                Some("chi"),
                Some("Traditional"),
                Some("ass"),
                false,
                false,
                false,
            ),
        ];
        assert_eq!(
            select_preferred_subtitle_track(&tracks, &["zh-Hans".into()]),
            Some(2)
        );
    }

    #[test]
    fn untagged_tracks_with_fansub_titles_still_match() {
        let tracks = vec![
            sub(
                1,
                Some("und"),
                Some("TC&JP"),
                Some("ass"),
                false,
                false,
                false,
            ),
            sub(
                2,
                Some("und"),
                Some("JP&SC"),
                Some("ass"),
                false,
                false,
                false,
            ),
        ];
        assert_eq!(
            select_preferred_subtitle_track(&tracks, &["zh-CN".into()]),
            Some(2)
        );
        assert_eq!(
            select_preferred_subtitle_track(&tracks, &["zh-HK".into()]),
            Some(1)
        );
    }

    #[test]
    fn full_with_signs_title_is_not_penalized_as_forced() {
        let tracks = vec![
            sub(
                1,
                Some("eng"),
                Some("Signs & Songs"),
                Some("ass"),
                false,
                false,
                false,
            ),
            sub(
                2,
                Some("eng"),
                Some("Full Subtitles (with Signs)"),
                Some("ass"),
                false,
                false,
                false,
            ),
        ];
        assert_eq!(
            select_preferred_subtitle_track(&tracks, &["en".into()]),
            Some(2)
        );
    }

    #[test]
    fn language_order_precedes_script_region_and_default_bonuses() {
        let tracks = [
            sub(1, Some("zh-Hans"), None, Some("ass"), true, false, false),
            sub(2, Some("jpn"), None, Some("srt"), false, false, false),
            sub(3, Some("pt-BR"), None, Some("ass"), false, false, false),
        ];
        let prefs = ["ja".into(), "pt-BR".into(), "zh-Hans".into()];
        assert_eq!(ranked_subtitle_tracks(&tracks, &prefs), [2, 3, 1]);
    }

    #[test]
    fn full_dialogue_in_a_fallback_language_beats_forced_subtitles() {
        let tracks = [
            sub(1, Some("ja"), None, Some("ass"), true, true, false),
            sub(2, Some("en"), None, Some("srt"), false, false, false),
        ];
        assert_eq!(
            ranked_subtitle_tracks(&tracks, &["ja".into(), "en".into()]),
            [2, 1]
        );
    }

    #[test]
    fn sidecar_language_suffix_is_not_a_neutral_filename() {
        let mut tracks = vec![sub(
            1,
            Some("zh-Hans"),
            None,
            Some("ass"),
            true,
            false,
            false,
        )];
        for (id, title) in [
            (2, "movie.en.srt"),
            (3, "movie.JA.ass"),
            (4, "movie.pt-BR.srt"),
        ] {
            let mut track = TrackInfo::external(id, TrackKind::Subtitle);
            track.title = Some(title.into());
            tracks.push(track);
        }
        for (pref, id) in [("zh-Hans", 1), ("en", 2), ("ja", 3), ("pt-BR", 4)] {
            assert_eq!(
                select_preferred_subtitle_track(&tracks, &[pref.into()]),
                Some(id)
            );
        }
        // Explicit metadata takes precedence over the filename.
        tracks[1].language = Some("fr".into());
        assert_eq!(
            select_preferred_subtitle_track(&tracks, &["en".into(), "zh-Hans".into()]),
            Some(1)
        );
    }

    #[test]
    fn matching_sidecar_beats_neutral_then_embedded() {
        let mut neutral = TrackInfo::external(2, TrackKind::Subtitle);
        neutral.title = Some("movie.srt".into());
        let mut tagged = TrackInfo::external(3, TrackKind::Subtitle);
        tagged.title = Some("movie.en.srt".into());
        let embedded = sub(1, Some("eng"), None, Some("ass"), true, false, false);
        assert_eq!(
            ranked_subtitle_tracks(&[neutral, embedded, tagged], &["en".into()]),
            [3, 2, 1]
        );
    }

    #[test]
    fn sidecar_role_suffix_preserves_language() {
        let mut track = TrackInfo::external(1, TrackKind::Subtitle);
        track.title = Some("movie.en.HI.srt".into());
        let chinese = sub(2, Some("zh-Hans"), None, Some("ass"), true, false, false);
        assert_eq!(
            ranked_subtitle_tracks(&[track.clone(), chinese], &["en".into(), "zh-Hans".into()]),
            [1, 2]
        );
        assert!(analyze_track(&track).is_sdh);
        track.title = Some("movie.hi.srt".into());
        let hindi = analyze_track(&track);
        assert_eq!(hindi.primary_langs[0].primary, "hi");
        assert!(!hindi.is_sdh);
    }

    #[test]
    fn external_sidecar_beats_embedded_pgs_and_ignores_release_eng_tag_in_stem() {
        let mut ext_neutral = TrackInfo::external(1_000_001, TrackKind::Subtitle);
        ext_neutral.title = Some("[Anime Time] Fullmetal Alchemist [Eng Sub] - 001.ass".into());
        ext_neutral.codec = Some("ass".into());

        let mut ext_sc = TrackInfo::external(1_000_002, TrackKind::Subtitle);
        ext_sc.title = Some("[Anime Time] Fullmetal Alchemist - 001.sc.ass".into());
        ext_sc.codec = Some("ass".into());

        let mut ext_tc = TrackInfo::external(1_000_003, TrackKind::Subtitle);
        ext_tc.title = Some("[Anime Time] Fullmetal Alchemist - 001.tc.ass".into());
        ext_tc.codec = Some("ass".into());

        let embedded_en_signs = sub(
            3,
            Some("eng"),
            Some("Signs & Songs"),
            Some("hdmv_pgs_subtitle"),
            true,
            true,
            false,
        );
        let embedded_en_full = sub(
            4,
            Some("eng"),
            Some("Dialogue"),
            Some("hdmv_pgs_subtitle"),
            false,
            false,
            false,
        );

        // Neutral exact-stem `.ass` beats embedded English PGS even if the
        // release filename contains `[Eng Sub]`.
        assert_eq!(
            select_preferred_subtitle_track(
                &[
                    embedded_en_signs.clone(),
                    embedded_en_full.clone(),
                    ext_neutral.clone()
                ],
                &["zh-Hans".into(), "zh".into()]
            ),
            Some(1_000_001)
        );
        // Explicit `.sc.ass` beats neutral `.ass` and `.tc.ass` for zh-Hans.
        assert_eq!(
            select_preferred_subtitle_track(
                &[
                    embedded_en_full.clone(),
                    ext_neutral.clone(),
                    ext_tc.clone(),
                    ext_sc.clone()
                ],
                &["zh-Hans".into(), "zh".into()]
            ),
            Some(1_000_002)
        );
        // Explicit `.tc.ass` beats `.sc.ass` for zh-Hant.
        assert_eq!(
            select_preferred_subtitle_track(
                &[embedded_en_full, ext_neutral, ext_sc, ext_tc],
                &["zh-Hant".into(), "zh".into()]
            ),
            Some(1_000_003)
        );
    }

    #[test]
    fn prioritize_preferred_tracks_promotes_manual_choice_and_preserves_fallback() {
        let ranked = vec![5, 1_000_002, 1_000_001, 4];
        let prioritized = prioritize_preferred_tracks(ranked, &[1_000_001, 9_999_999, 1_000_001]);
        assert_eq!(prioritized, vec![1_000_001, 5, 1_000_002, 4]);
    }
}
