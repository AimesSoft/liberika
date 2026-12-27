import test from "node:test";
import assert from "node:assert/strict";
import { rankAudioTracks, rankSubtitleTracks } from "../track_selection.js";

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
