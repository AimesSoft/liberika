import test from "node:test";
import assert from "node:assert/strict";
import { rankAudioTracks, rankSubtitleTracks } from "../track_selection.js";

test("language order precedes script, region, and default bonuses", () => {
  for (const [type, rank] of [["audio", rankAudioTracks], ["subtitle", rankSubtitleTracks]]) {
    const tracks = [
      { id: 1, type, language: "zh-Hans", default: true },
      { id: 2, type, language: "jpn" },
      { id: 3, type, language: "pt-BR" },
    ];
    const ranked = rank(tracks, ["ja", "pt-BR", "zh-Hans"]);
    assert.deepEqual(ranked.map((t) => t.id), [2, 3, 1]);
  }
});

test("full dialogue in a fallback language beats forced subtitles", () => {
  const tracks = [
    { id: 1, type: "subtitle", language: "ja", forced: true, default: true },
    { id: 2, type: "subtitle", language: "en" },
  ];
  assert.equal(rankSubtitleTracks(tracks, ["ja", "en"])[0].id, 2);
});

test("sidecar language suffixes do not get the neutral filename bonus", () => {
  const tracks = [
    { id: 1, type: "subtitle", language: "zh-Hans", codec: "ass", default: true },
    { id: 2, type: "subtitle", external: true, name: "movie.en.srt" },
    { id: 3, type: "subtitle", external: true, name: "movie.JA.ass" },
    { id: 4, type: "subtitle", external: true, name: "movie.pt-BR.srt" },
  ];
  for (const [pref, id] of [["zh-Hans", 1], ["en", 2], ["ja", 3], ["pt-BR", 4]]) {
    assert.equal(rankSubtitleTracks(tracks, [pref])[0].id, id);
  }
  tracks[1].language = "fr";
  assert.equal(rankSubtitleTracks(tracks, ["en", "zh-Hans"])[0].id, 1);
});

test("matching sidecar beats neutral then embedded", () => {
  const tracks = [
    { id: 2, type: "subtitle", external: true, name: "movie.srt" },
    { id: 1, type: "subtitle", language: "eng", codec: "ass", default: true },
    { id: 3, type: "subtitle", external: true, name: "movie.en.srt" },
  ];
  assert.deepEqual(rankSubtitleTracks(tracks, ["en"]).map((t) => t.id), [3, 2, 1]);
});

test("a role suffix preserves the preceding language, while standalone hi means Hindi", () => {
  const tracks = [
    { id: 1, type: "subtitle", external: true, name: "movie.en.HI.srt" },
    { id: 2, type: "subtitle", language: "zh-Hans", codec: "ass", default: true },
    { id: 3, type: "subtitle", external: true, name: "movie.hi.srt" },
  ];
  assert.equal(rankSubtitleTracks(tracks, ["en", "zh-Hans"])[0].id, 1);
  assert.equal(rankSubtitleTracks(tracks, ["zh-Hans", "en"])[0].id, 2);
  assert.equal(rankSubtitleTracks(tracks, ["hi", "en"])[0].id, 3);
  tracks[0].name = "movie.sv.hi.srt";
  assert.equal(rankSubtitleTracks(tracks, ["sv", "hi"])[0].id, 1);
});

test("rankAudioTracks prefers Japanese over English default for non-English dual-audio anime", () => {
  const tracks = [
    { id: 1, type: "audio", language: "eng", name: "English", default: true },
    { id: 2, type: "audio", language: "jpn", name: "Japanese", default: false },
    { id: 3, type: "audio", language: "jpn", name: "Japanese Commentary", default: false },
    { id: 4, type: "audio", language: "jpn", name: "Audio Description", default: false },
  ];
  assert.equal(rankAudioTracks(tracks, ["ja", "zh-Hans", "zh"])[0].id, 2);
  assert.equal(rankAudioTracks(tracks, ["zh-Hans", "zh", "ja"])[0].id, 2);
  assert.equal(rankAudioTracks(tracks, ["en", "ja"])[0].id, 1);

  // Commentary and AD must lose even to a non-preferred normal dialogue track.
  const onlyCommentaryJa = [tracks[0], tracks[2], tracks[3]];
  assert.equal(rankAudioTracks(onlyCommentaryJa, ["ja", "zh-Hans"])[0].id, 1);
});

test("rankSubtitleTracks respects language, script, role, and external sidecars", () => {
  const tracks = [
    { id: 3, type: "subtitle", language: "eng", name: "Signs & Songs", codec: "ass", default: true },
    { id: 4, type: "subtitle", language: "eng", name: "Dialogue", codec: "ass", default: false },
    { id: 5, type: "subtitle", language: "chi", name: "简体中文", codec: "ass", default: false },
    { id: 6, type: "subtitle", language: "chi", name: "繁體中文", codec: "ass", default: false },
  ];
  assert.equal(rankSubtitleTracks(tracks, ["zh-Hans", "zh"])[0].id, 5);
  assert.equal(rankSubtitleTracks(tracks, ["zh-Hant", "zh"])[0].id, 6);
  assert.equal(rankSubtitleTracks(tracks, ["en"])[0].id, 4);

  const withSidecar = [
    tracks[0],
    tracks[1],
    {
      id: 1000001,
      type: "subtitle",
      external: true,
      name: "[Anime Time] Fullmetal Alchemist [Eng Sub] - 001.ass",
      codec: "ass",
    },
  ];
  assert.equal(rankSubtitleTracks(withSidecar, ["zh-Hans", "zh"])[0].id, 1000001);

  // Explicitly preferred external subtitle beats higher-scoring embedded and sidecar tracks.
  const withPreferredManual = [
    ...tracks,
    {
      id: 1000002,
      type: "subtitle",
      external: true,
      name: "ep01.sc.ass",
      codec: "ass",
    },
    {
      id: 1000003,
      type: "subtitle",
      external: true,
      preferred: true,
      name: "custom_manual.srt",
      language: "eng",
      codec: "srt",
    },
  ];
  assert.equal(rankSubtitleTracks(withPreferredManual, ["zh-Hans", "zh"])[0].id, 1000003);
});
