import test from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { videoConfig, videoPacketGate } from "../codecs.js";
import { openMedia } from "./media.mjs";

test("MPEG-TS seeks return an Annex B random access picture with the original PTS", async () => {
  const bytes = await readFile(new URL("../../../crates/erika/testdata/transport/bframes.mpegts", import.meta.url));
  const { media, call } = await openMedia("bframes.ts", bytes);
  try {
    const info = JSON.parse(media.UTF8ToString(media._erika_info()));
    assert.equal(info.container.format, "mpegts");
    const video = info.tracks.find((t) => t.type === "video");
    video.extra = media.HEAPU8.slice(video.extraPtr, video.extraPtr + video.extraSize);
    const config = videoConfig(video);
    assert.match(config.codec, /^avc1\./);
    assert.equal(config.description, undefined);
    for (const target of [0, 5, 12, 8, 7, 15, 0]) {
      assert.equal(await call("erika_seek", ["number", "number"], [target, video.id]), 0);
      assert.equal(await call("erika_read"), 1);
      assert.equal(media._erika_packet_stream(), video.id);
      assert.equal(media._erika_packet_key(), 1);
      assert.equal(Math.round(media._erika_packet_time()), target < 8 ? 0 : 8e6);
      const start = media._erika_packet_data();
      const data = media.HEAPU8.slice(start, start + media._erika_packet_size());
      assert.equal(videoPacketGate(video)({ type: "key", data }), true);
    }
  } finally {
    media._erika_close();
  }
});
