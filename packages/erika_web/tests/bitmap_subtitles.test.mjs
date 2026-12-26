// Decode the same Matroska packets as the native seek and capture tests.
import test from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { openMedia } from "./media.mjs";
import { clearSubtitleImages, updateSubtitleImages } from "../subtitle_images.js";

const source = await readFile(new URL("../../../crates/erika/testdata/subtitle-seek/bitmap.mkv", import.meta.url));

function renderer() {
  return {
    width: 640, height: 360, canvas: { width: 640, height: 640 },
    subtitleImages: [], uploaded: 0, live: 0,
    createSubtitleImage() { ++this.live; },
    releaseSubtitleImage() { --this.live; },
    uploadSubtitlePixels(image, bytes, stride) {
      assert.equal(stride, image.width * 4);
      assert.equal(bytes.length, stride * image.height);
      assert.ok(image.rgba);
      ++this.uploaded;
      image.opaque = [...bytes.slice(0, 4)];
      image.green = [...bytes.slice(60 * 4, 60 * 4 + 4)];
    },
  };
}

for (const indexed of [false, true]) {
  test("bitmap displays via " + (indexed ? "seek index" : "ordinary reads"), async () => {
    const { media, call } = await openMedia("bitmap.mkv", source);
    const gpu = renderer();
    const tracks = JSON.parse(media.UTF8ToString(media._erika_info())).tracks.filter((t) => t.subtitleSupported);
    const draw = (t, force = false) => {
      const head = media._erika_subtitle_render(t, 1280, 720, 1);
      assert.equal(head, 0);
      const change = force ? 2 : media._erika_subtitle_changed();
      if (change) updateSubtitleImages(gpu, media, head, 2, change);
      assert.equal(gpu.live, gpu.subtitleImages.length);
      return gpu.subtitleImages[0];
    };
    try {
      assert.deepEqual(tracks.map((t) => t.codec), ["hdmv_pgs_subtitle", "dvd_subtitle", "dvb_subtitle"]);
      for (const {id, codec} of tracks) {
        assert.equal(media._erika_subtitle_select(id), 0);
        assert.equal(await call("erika_seek", ["number", "number"], [indexed ? 22 : 0, 0]), 0);
        const operation = indexed ? "erika_scan" : "erika_read";
        let result;
        do {
          result = await call(operation);
          assert.ok(result >= 0);
        } while (result);
        gpu.outputSubtitles = false;
        const red = draw(22);
        assert.ok(red, codec);
        assert.deepEqual([...red.rect], [48, 264, 160, 48]);
        assert.deepEqual([red.width, red.height], [80, 24]);
        assert.ok(red.opaque[0] >= 250 && red.opaque[2] < 5 && red.opaque[3] === 255);
        const [r, g, b, a] = red.green;
        assert.ok(r < 5 && b < 5 && a >= 120 && a <= 144 && Math.abs(g - a) <= 1);
        const uploads = gpu.uploaded;
        assert.equal(draw(23), red);
        assert.equal(gpu.uploaded, uploads, "static bitmap must not upload twice");
        const end = Number(media._erika_subtitle_next_change(23));
        if (codec === "dvb_subtitle") assert.equal(end, 30000);
        else assert.ok(end > 38900 && end <= 39000);
        gpu.outputSubtitles = true;
        assert.deepEqual([...draw(23, true).rect], [48, 404, 160, 48]);
        assert.equal(draw(40), undefined);
        assert.equal(gpu.live, 0);
        const blue = draw(44);
        assert.deepEqual([...blue.rect], [360, 248, 160, 48]);
        assert.ok(blue.opaque[2] >= 250 && blue.opaque[0] < 5);
        assert.equal(draw(50), undefined);
        const reused = draw(64);
        assert.deepEqual(reused.opaque, red.opaque);
        assert.deepEqual(reused.green, red.green);
        assert.equal(draw(68), undefined);
        assert.deepEqual(draw(15).opaque, red.opaque);
        assert.equal(media._erika_subtitle_select(-1), 0);
        assert.equal(draw(15), undefined);
        assert.equal(gpu.live, 0);
      }
    } finally {
      clearSubtitleImages(gpu);
      media._erika_close();
    }
  });
}

test("indexed seeks decode from the nearest preceding keyframe once cue backfill is available", async () => {
  const { media, call } = await openMedia("bitmap.mkv", source);
  const firstVideo = async (seconds) => {
    assert.equal(await call("erika_seek", ["number", "number"], [seconds, 0]), 0);
    while (await call("erika_read") > 0) {
      if (media._erika_packet_stream() !== 0) continue;
      assert.equal(media._erika_packet_key(), 1);
      return media._erika_packet_time() / 1e6;
    }
    assert.fail("missing video packet");
  };
  try {
    assert.equal(await firstVideo(22.625), 22);
    assert.equal(await firstVideo(18), 18);
    assert.equal(await firstVideo(21.999), 20);
    const sub = JSON.parse(media.UTF8ToString(media._erika_info())).tracks.find((t) => t.subtitleSupported);
    assert.equal(media._erika_subtitle_select(sub.id), 0);
    assert.ok(await firstVideo(22.625) <= 17.625, "allow read-back without a cue index");
    while (await call("erika_scan") > 0) {}
    assert.equal(await firstVideo(22.625), 22);
    assert.equal(await firstVideo(21.999), 20);
    assert.equal(await firstVideo(0), 0);
  } finally {
    media._erika_close();
  }
});
