// Language- and role-aware automatic audio and subtitle track selection for
// liberika web (`packages/erika_web`), mirroring Native `audio_selection.rs`
// and `subtitle_selection.rs`.

const ISO_MAP = {
  zh: "zh", chi: "zh", zho: "zh", cmn: "zh",
  en: "en", eng: "en",
  ja: "ja", jpn: "ja", jap: "ja",
  ko: "ko", kor: "ko",
  fr: "fr", fre: "fr", fra: "fr",
  de: "de", ger: "de", deu: "de",
  es: "es", spa: "es",
  pt: "pt", por: "pt",
  ru: "ru", rus: "ru",
  it: "it", ita: "it",
  ar: "ar", ara: "ar",
  nl: "nl", dut: "nl", nld: "nl",
  pl: "pl", pol: "pl",
  tr: "tr", tur: "tr",
  vi: "vi", vie: "vi",
  th: "th", tha: "th",
  id: "id", ind: "id",
  ms: "ms", may: "ms", msa: "ms",
  he: "he", heb: "he", iw: "he",
  uk: "uk", ukr: "uk",
  sv: "sv", swe: "sv",
  no: "no", nor: "no", nob: "no", nno: "no",
  da: "da", dan: "da",
  fi: "fi", fin: "fi",
  cs: "cs", cze: "cs", ces: "cs",
  hu: "hu", hun: "hu",
  ro: "ro", rum: "ro", ron: "ro",
  el: "el", gre: "el", ell: "el",
  ca: "ca", cat: "ca",
  hr: "hr", hrv: "hr",
  eu: "eu", baq: "eu", eus: "eu",
  gl: "gl", glg: "gl",
  tl: "tl", fil: "tl", tgl: "tl",
  hi: "hi", hin: "hi",
  sk: "sk", slo: "sk", slk: "sk",
  sl: "sl", slv: "sl",
  bg: "bg", bul: "bg",
  sr: "sr", srp: "sr",
  lt: "lt", lit: "lt",
  lv: "lv", lav: "lv",
  et: "et", est: "et",
  fa: "fa", per: "fa", fas: "fa",
  ur: "ur", urd: "ur",
  bn: "bn", ben: "bn",
  ta: "ta", tam: "ta",
  te: "te", tel: "te",
  ml: "ml", mal: "ml",
  kn: "kn", kan: "kn",
  mr: "mr", mar: "mr",
  pa: "pa", pan: "pa",
  gu: "gu", guj: "gu",
  is: "is", ice: "is", isl: "is",
  cy: "cy", wel: "cy", cym: "cy",
  ga: "ga", gle: "ga",
  af: "af", afr: "af",
  sw: "sw", swa: "sw",
};

const HANS_TAGS = new Set(["hans", "chs", "cn", "sg", "sc"]);
const HANT_TAGS = new Set(["hant", "cht", "tw", "hk", "mo", "tc"]);
const LATAM_TAGS = new Set([
  "419", "mx", "ar", "co", "cl", "pe", "ve", "ec", "uy", "py", "bo",
  "cr", "pa", "gt", "hn", "sv", "ni", "do", "cu", "pr", "latam",
]);

export function parseLanguageTag(raw) {
  if (!raw || typeof raw !== "string") return null;
  const cleaned = raw.trim().split(/[.@]/)[0].trim();
  if (!cleaned) return null;
  const parts = cleaned.split(/[-_]/).filter(Boolean).map((p) => p.toLowerCase());
  if (!parts.length) return null;
  const first = parts[0];
  if (first === "chs" || first === "sc") return { primary: "zh", script: "Hans", region: null };
  if (first === "cht" || first === "tc") return { primary: "zh", script: "Hant", region: null };
  if (["und", "unk", "mul", "zxx", "c", "posix"].includes(first)) return null;
  const primary = ISO_MAP[first];
  if (!primary) return null;
  let script = null;
  let region = null;
  for (const sub of parts.slice(1)) {
    if (primary === "zh" && HANS_TAGS.has(sub)) script = "Hans";
    else if (primary === "zh" && HANT_TAGS.has(sub)) script = "Hant";
    else if (primary === "es" && LATAM_TAGS.has(sub)) region = "LatAm";
    else if (primary === "es" && sub === "es") region = "Europe";
    else if (primary === "pt" && sub === "br") region = "Brazil";
    else if (primary === "pt" && sub === "pt") region = "Europe";
  }
  return { primary, script, region };
}

// Keep preference order separate from the quality of a match within a language.
function languageMatch(prefs, sig) {
  for (const [index, pref] of prefs.entries()) {
    let best = 0;
    for (const cand of sig.primaryLangs) {
      best = Math.max(best, matchLanguageScore(pref, cand, false));
    }
    for (const cand of sig.secondaryLangs) {
      best = Math.max(best, matchLanguageScore(pref, cand, true));
    }
    if (best > 0) return { priority: prefs.length - index, score: best };
  }
  return { priority: 0, score: 0 };
}

function matchLanguageScore(pref, cand, isSecondary) {
  if (pref.primary !== cand.primary) return 0;
  let score = isSecondary ? 8500 : 10000;
  if (pref.script && cand.script) {
    if (pref.script === cand.script) score += 2000;
  } else if (pref.script && !cand.script) {
    score += 400;
  } else if (!pref.script && cand.script === "Hans" && pref.primary === "zh") {
    score += 200;
  }
  if (pref.region && cand.region) {
    if (pref.region === cand.region) score += 1500;
  } else if (pref.region && !cand.region) {
    score += 200;
  }
  return score;
}

function asciiWordTokens(lower) {
  return lower.split(/[^a-z0-9]+/).filter(Boolean);
}

function asciiHyphenTokens(lower) {
  return lower
    .split(/[^a-z0-9_-]+/)
    .filter((p) => p.includes("-") || p.includes("_"));
}

function hasAnyToken(tokens, needles) {
  return tokens.some((t) => needles.includes(t));
}

function containsAny(text, needles) {
  return needles.some((n) => text.includes(n));
}

function detectOtherTitleLanguages(titleLower, tokens) {
  const out = [];
  const push = (primary) => {
    if (!out.some((l) => l.primary === primary)) {
      out.push({ primary, script: null, region: null });
    }
  };
  if (hasAnyToken(tokens, ["english", "eng"]) || containsAny(titleLower, ["英文", "英语", "英語", "英配", "英音"])) {
    push("en");
  }
  if (
    hasAnyToken(tokens, ["japanese", "jpn", "jp", "scjp", "jpsc", "tcjp", "jptc", "chsjp", "chsjpn", "chtjp", "chtjpn", "jpchs", "jpcht"]) ||
    containsAny(titleLower, ["日本語", "日文", "日语", "日語", "日配", "日音", "简日", "繁日", "中日"])
  ) {
    push("ja");
  }
  if (hasAnyToken(tokens, ["korean", "kor"]) || containsAny(titleLower, ["한국어", "韩语", "韓語", "韩文", "韓文"])) {
    push("ko");
  }
  if (hasAnyToken(tokens, ["french", "fre", "fra", "francais"]) || containsAny(titleLower, ["français", "法语", "法語", "法文"])) {
    push("fr");
  }
  if (hasAnyToken(tokens, ["german", "ger", "deu", "deutsch"]) || containsAny(titleLower, ["德语", "德語", "德文"])) {
    push("de");
  }
  if (hasAnyToken(tokens, ["spanish", "spa", "espanol", "castilian"]) || containsAny(titleLower, ["español", "西班牙语", "西班牙語"])) {
    push("es");
  }
  if (hasAnyToken(tokens, ["portuguese", "por", "portugues"]) || containsAny(titleLower, ["português", "葡萄牙语", "葡萄牙語"])) {
    push("pt");
  }
  if (hasAnyToken(tokens, ["russian", "rus"]) || containsAny(titleLower, ["русский", "俄语", "俄語", "俄文"])) {
    push("ru");
  }
  return out;
}

function stripSubtitleExt(name) {
  const idx = name.lastIndexOf(".");
  if (idx > 0) {
    const ext = name.slice(idx + 1).toLowerCase();
    if (["ass", "ssa", "srt", "vtt", "sup", "sub", "idx"].includes(ext)) {
      return name.slice(0, idx);
    }
  }
  return name;
}

function analyzeAudioTrack(track) {
  const metaLang = parseLanguageTag(track.language);
  const titleLower = String(track.name || track.title || "").toLowerCase();
  const tokens = asciiWordTokens(titleLower);
  const hyphenTokens = asciiHyphenTokens(titleLower);

  const hasSimpCjk = containsAny(titleLower, ["国语", "國語", "国配", "普通话", "普通話", "大陆", "简体"]);
  const hasTradCjk = containsAny(titleLower, ["粤语", "粵語", "港配", "台配", "台灣", "台湾", "香港", "繁體"]);
  const hasGenericZhCjk = containsAny(titleLower, ["中文", "汉语", "漢語", "华语", "華語", "中配"]);

  const metaIsZhOrNone = !metaLang || metaLang.primary === "zh";
  const hasSimpAscii =
    hasAnyToken(tokens, ["mandarin", "cmn", "chs", "hans"]) ||
    hasAnyToken(hyphenTokens, ["zh-hans", "zh-cn", "zh-sg"]) ||
    (metaIsZhOrNone && hasAnyToken(tokens, ["cn"]));
  const hasTradAscii =
    hasAnyToken(tokens, ["cantonese", "yue", "cht", "hant"]) ||
    hasAnyToken(hyphenTokens, ["zh-hant", "zh-tw", "zh-hk", "zh-mo"]) ||
    (metaIsZhOrNone && hasAnyToken(tokens, ["tw", "hk"]));
  const hasGenericZhAscii = hasAnyToken(tokens, ["chinese", "chi", "zho", "zh"]);

  const simp = hasSimpCjk || hasSimpAscii;
  const trad = hasTradCjk || hasTradAscii;
  const zhScript = simp && !trad ? "Hans" : !simp && trad ? "Hant" : null;
  const titleMentionsZh = Boolean(zhScript) || hasGenericZhCjk || hasGenericZhAscii;

  const primaryLangs = [];
  const secondaryLangs = [];
  if (metaLang) {
    primaryLangs.push({
      ...metaLang,
      script: metaLang.primary === "zh" && !metaLang.script ? zhScript : metaLang.script,
    });
  }
  if (titleMentionsZh && !primaryLangs.some((l) => l.primary === "zh")) {
    primaryLangs.push({ primary: "zh", script: zhScript, region: null });
  }
  for (const lang of detectOtherTitleLanguages(titleLower, tokens)) {
    if (primaryLangs.some((l) => l.primary === lang.primary)) continue;
    if (!primaryLangs.length) primaryLangs.push(lang);
    else secondaryLangs.push(lang);
  }

  const isCommentary =
    Boolean(track.comment || track.is_comment) ||
    hasAnyToken(tokens, ["commentary", "comments", "comment"]) ||
    containsAny(titleLower, ["评论", "評論", "解说", "解說", "副音轨", "副音軌", "コメンタリー"]);
  const isAudioDescription =
    Boolean(track.hearingImpaired || track.is_hearing_impaired) ||
    (tokens.includes("audio") && hasAnyToken(tokens, ["description", "descriptive"])) ||
    (tokens.includes("visually") && tokens.includes("impaired")) ||
    hasAnyToken(tokens, ["ad", "sdh", "descriptive"]) ||
    containsAny(titleLower, ["口述影像", "无障碍", "無障礙", "音声ガイド", "視覚障害"]);
  const isDub =
    Boolean(track.dub || track.is_dub) ||
    hasAnyToken(tokens, ["dub", "dubbed"]) ||
    containsAny(titleLower, ["配音", "吹替", "国配", "台配", "港配", "英配"]);

  return { primaryLangs, secondaryLangs, isCommentary, isAudioDescription, isDub };
}

export function rankAudioTracks(tracks, preferredLanguages = []) {
  const prefs = (preferredLanguages || []).map(parseLanguageTag).filter(Boolean);
  const scored = (tracks || [])
    .map((track, order) => ({ track, order }))
    .filter(({ track }) => track && track.type === "audio")
    .map(({ track, order }) => {
      const sig = analyzeAudioTrack(track);
      let { priority, score } = languageMatch(prefs, sig);
      const dialogue = !sig.isCommentary && !sig.isAudioDescription;
      if (sig.isCommentary) score -= 15000;
      if (sig.isAudioDescription) score -= 14000;
      if (sig.isDub) score -= 300;
      if ((track.default || track.is_default) && dialogue) {
        score += 250;
      }
      return { track, order, dialogue, priority, score };
    });
  scored.sort((a, b) =>
    b.dialogue - a.dialogue || b.priority - a.priority || b.score - a.score || a.order - b.order
  );
  return scored.map((entry) => entry.track);
}

function analyzeSubtitleTrack(track) {
  let metaLang = parseLanguageTag(track.language);
  const rawTitle = String(track.name || track.title || "");
  let titleScope = rawTitle;
  if (track.external) {
    if (metaLang) {
      titleScope = "";
    } else {
      const stem = stripSubtitleExt(rawTitle);
      const dot = stem.lastIndexOf(".");
      if (dot > 0) {
        titleScope = stem.slice(dot + 1);
        // A role following a language tag (movie.en.hi.srt) differs
        // from a standalone Hindi language tag (movie.hi.srt).
        const suffix = titleScope.toLowerCase();
        const previous = stem.lastIndexOf(".", dot - 1);
        if (previous > 0 && ["hi", "sdh", "cc", "forced"].includes(suffix)) {
          metaLang = parseLanguageTag(stem.slice(previous + 1, dot));
        }
        if (!metaLang) {
          metaLang = parseLanguageTag(titleScope);
          if (suffix === "hi") titleScope = "";
        }
      } else if (!rawTitle.includes("[") && !rawTitle.includes("(") && rawTitle.length <= 32) {
        titleScope = stem;
      } else {
        titleScope = "";
      }
    }
  }
  const titleLower = titleScope.toLowerCase();
  const tokens = asciiWordTokens(titleLower);
  const hyphenTokens = asciiHyphenTokens(titleLower);

  const hasSimpCjk = containsAny(titleLower, ["简体", "简中", "简日", "简英", "简双", "中简", "大陆"]);
  const hasTradCjk = containsAny(titleLower, ["繁體", "繁体", "繁中", "繁日", "繁英", "繁双", "中繁", "正體", "正体", "台灣", "台湾", "香港", "粵語", "粤语"]);
  const hasGenericZhCjk = containsAny(titleLower, ["中文", "汉语", "漢語", "华语", "華語", "中字", "中英", "中日", "双语", "雙語"]);
  const metaIsZhOrNone = !metaLang || metaLang.primary === "zh";
  const hasSimpAscii =
    hasAnyToken(tokens, ["simplified", "simp", "chs", "sc", "gb", "gbk", "hans", "scjp", "jpsc", "chsjp", "chsjpn", "jpchs", "jpnchs"]) ||
    hasAnyToken(hyphenTokens, ["zh-hans", "zh-cn", "zh-sg", "zh-chs", "chi-hans", "zho-hans"]) ||
    (metaIsZhOrNone && hasAnyToken(tokens, ["cn"]));
  const hasTradAscii =
    hasAnyToken(tokens, ["traditional", "trad", "cht", "tc", "big5", "hant", "tcjp", "jptc", "chtjp", "chtjpn", "jpcht", "jpncht", "cantonese"]) ||
    hasAnyToken(hyphenTokens, ["zh-hant", "zh-tw", "zh-hk", "zh-mo", "zh-cht", "chi-hant", "zho-hant"]) ||
    (metaIsZhOrNone && hasAnyToken(tokens, ["tw", "hk"]));
  const hasGenericZhAscii = hasAnyToken(tokens, ["chinese", "chi", "zho", "zh", "cmn", "mandarin"]);

  const simp = hasSimpCjk || hasSimpAscii;
  const trad = hasTradCjk || hasTradAscii;
  const zhScript = simp && !trad ? "Hans" : !simp && trad ? "Hant" : null;
  const titleMentionsZh = Boolean(zhScript) || hasGenericZhCjk || hasGenericZhAscii;

  const primaryLangs = [];
  const secondaryLangs = [];
  if (metaLang) {
    primaryLangs.push({
      ...metaLang,
      script: metaLang.primary === "zh" && !metaLang.script ? zhScript : metaLang.script,
    });
  }
  if (titleMentionsZh && !primaryLangs.some((l) => l.primary === "zh")) {
    primaryLangs.push({ primary: "zh", script: zhScript, region: null });
  }
  for (const lang of detectOtherTitleLanguages(titleLower, tokens)) {
    if (primaryLangs.some((l) => l.primary === lang.primary)) continue;
    if (!primaryLangs.length) primaryLangs.push(lang);
    else secondaryLangs.push(lang);
  }

  const explicitFull =
    hasAnyToken(tokens, ["full", "dialogue", "dialog"]) ||
    containsAny(titleLower, ["完整", "全字幕", "全对话", "全對話"]);
  const isForcedOrSigns =
    Boolean(track.forced || track.is_forced) ||
    (!explicitFull &&
      (hasAnyToken(tokens, ["forced", "signs", "sign", "songs", "song", "lyrics", "lyric", "karaoke", "oped", "titles", "screen"]) ||
        containsAny(titleLower, ["屏幕字", "屏幕", "特效字", "歌词", "歌詞", "强制", "強制", "仅特效", "僅特效"])));
  const isCommentary =
    Boolean(track.comment || track.is_comment) ||
    hasAnyToken(tokens, ["commentary", "comments", "comment"]) ||
    containsAny(titleLower, ["评论", "評論", "解说", "解說"]);
  const isSdh =
    Boolean(track.hearingImpaired || track.is_hearing_impaired) ||
    hasAnyToken(tokens, ["sdh", "cc", "hi", "deaf"]) ||
    titleLower.includes("hard of hearing") ||
    containsAny(titleLower, ["听障", "聽障", "闭路", "閉路"]);
  const isDubtitle =
    Boolean(track.dub || track.is_dub) ||
    hasAnyToken(tokens, ["dubtitle", "dubtitles", "dub", "mtl"]) ||
    containsAny(titleLower, ["机翻", "機翻"]);

  return { primaryLangs, secondaryLangs, isForcedOrSigns, isCommentary, isSdh, isDubtitle };
}

function subtitleCodecScore(codec) {
  const lower = String(codec || "").trim().toLowerCase();
  if (lower === "ass" || lower === "ssa") return 120;
  if (["subrip", "srt", "webvtt", "mov_text", "text", "utf8", "ttml", "sami"].includes(lower)) return 80;
  if (["hdmv_pgs_subtitle", "pgssub", "dvd_subtitle", "vobsub", "dvb_subtitle", "xsub"].includes(lower)) return 10;
  return 40;
}

export function rankSubtitleTracks(tracks, preferredLanguages = []) {
  const prefs = (preferredLanguages || []).map(parseLanguageTag).filter(Boolean);
  const scored = (tracks || [])
    .map((track, order) => ({ track, order }))
    .filter(({ track }) => track && track.type === "subtitle")
    .map(({ track, order }) => {
      const sig = analyzeSubtitleTrack(track);
      let { priority, score } = languageMatch(prefs, sig);
      const dialogue = !sig.isForcedOrSigns && !sig.isCommentary;
      if (track.external) {
        if (!sig.primaryLangs.length && dialogue) {
          priority = prefs.length;
          // Neutral sidecars sit between embedded and matching external tracks.
          score += prefs[0]?.script || prefs[0]?.region ? 12500 : 11000;
        } else {
          score += 1500;
        }
      }
      if (sig.isForcedOrSigns) score -= 5000;
      if (sig.isCommentary) score -= 4500;
      if (sig.isSdh) score -= 600;
      if (sig.isDubtitle) score -= 500;
      if ((track.default || track.is_default) && dialogue) {
        score += 150;
      }
      score += subtitleCodecScore(track.codec);
      const dialogueMatch = priority > 0 && dialogue;
      return { track, order, dialogueMatch, priority, score };
    });
  scored.sort((a, b) =>
    Boolean(b.track.preferred) - Boolean(a.track.preferred) ||
    b.dialogueMatch - a.dialogueMatch ||
    b.priority - a.priority ||
    b.score - a.score ||
    a.order - b.order
  );
  return scored.map((entry) => entry.track);
}
