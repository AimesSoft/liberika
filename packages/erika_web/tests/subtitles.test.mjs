// Exercise the same demux, indexing, decoder and libass path as the worker.
import test from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { openMedia } from "./media.mjs";
import { clearSubtitleImages, updateSubtitleImages } from "../subtitle_images.js";
const font = await readFile(new URL("../../../crates/erika/assets/subfont.ttf", import.meta.url));

async function open(name, text) {
  const source = new TextEncoder().encode(text);
  const { media, call } = await openMedia(name, source);
  const ptr = media._malloc(font.length);
  try {
    media.HEAPU8.set(font, ptr);
    assert.equal(media.ccall("erika_add_font", "number", ["string", "number", "number"],
      ["fallback.ttf", ptr, font.length]), 0);
  } finally {
    media._free(ptr);
  }
  const images = (time) => {
    const rows = [];
    for (let p = media._erika_subtitle_render(time, 640, 360, 1); p; p = media._erika_image_next(p)) {
      rows.push([media._erika_image_x(p), media._erika_image_y(p), media._erika_image_width(p),
        media._erika_image_height(p), media._erika_image_color(p)]);
    }
    return rows;
  };
  const readAll = async () => {
    for (let n = 0; n < 16; n++) {
      const result = await call("erika_read");
      if (!result) return;
      assert.ok(result > 0, media.UTF8ToString(media._erika_error()));
    }
    assert.fail("demux did not reach EOF");
  };
  return { media, call, images, readAll };
}

for (const [codec, name, text] of [
  ["subrip", "test.srt", "1\n00:00:00,000 --> 00:00:08,250\nA, <i>line</i>\n中文\n\n2\n00:00:04,000 --> 00:00:06,000\nSecond\n\n"],
  ["webvtt", "test.vtt", "WEBVTT\n\n00:00:00.000 --> 00:00:08.250\nA, <i>line</i>\n中文\n\n00:00:04.000 --> 00:00:06.000\nSecond\n\n"],
]) {
  test("embedded " + codec + " supports overlap, replay and selection without duplicate images", async () => {
    const { media, call, images, readAll } = await open(name, text);
    try {
      const info = JSON.parse(media.UTF8ToString(media._erika_info()));
      const track = info.tracks.find((t) => t.type === "subtitle");
      assert.equal(track.codec, codec);
      assert.equal(media._erika_subtitle_select(track.id), 0);
      assert.equal(track.subtitleSupported, true);
      await readAll();
      const first = images(1);
      assert.ok(first.length > 0);
      const both = images(5);
      assert.ok(both.length > first.length);
      assert.equal(Number(media._erika_subtitle_next_change(5)), 6000);
      assert.deepEqual(images(6), first);
      assert.deepEqual(images(8.25), []);
      assert.ok(media._erika_subtitle_select(999) < 0);
      assert.deepEqual(images(5), both, "a rejected selection must keep the current track");
      assert.equal(media._erika_subtitle_select(-1), 0);
      assert.deepEqual(images(5), []);
      assert.equal(media._erika_subtitle_select(track.id), 0);
      for (let i = 0; i < 3; i++) {
        assert.equal(await call("erika_seek", ["number", "number"], [0, -1]), 0);
        while (await call("erika_scan") > 0) {}
        assert.deepEqual(images(5), both, "index alone restores both cues");
        await readAll();
        assert.deepEqual(images(5), both, "normal playback must not duplicate indexed cues");
        assert.deepEqual(images(1), first);
      }
    } finally {
      media._erika_close();
    }
  });
}

const script = await readFile(new URL("../../../crates/erika/testdata/web/long-cues.ass", import.meta.url), "utf8");
function loadAss(media, rows) {
  const source = new TextEncoder().encode(script.slice(0, script.indexOf("Dialogue: ")) +
    rows.map((text) => "Dialogue: 0,0:00:00.00,0:00:05.00,Top,,0,0,0,," + text + "\n").join(""));
  const p = media._malloc(source.length + 1);
  try {
    media.HEAPU8.set(source, p);
    media.HEAPU8[p + source.length] = 0;
    assert.equal(media._erika_subtitle_load(p, source.length), 0);
  } finally {
    media._free(p);
  }
}

test("the Web wrapper distinguishes tint-only ASS animation from new masks", async () => {
  const { media, images } = await open("test.srt", "1\n00:00:00,000 --> 00:00:02,000\nHi\n\n");
  const load = (text) => loadAss(media, ["{\\t(0,4000,\\alpha&HDF&)}" + text]);
  try {
    load("字幕");
    const first = images(1);
    assert.ok(first.length);
    assert.equal(media._erika_subtitle_changed(), 2);
    const faded = images(2);
    assert.notDeepEqual(faded, first);
    assert.deepEqual(faded.map((img) => img.slice(0, 4)), first.map((img) => img.slice(0, 4)));
    assert.equal(media._erika_subtitle_changed(), 1);
    assert.deepEqual(images(2), faded);
    assert.equal(media._erika_subtitle_changed(), 0);
    assert.deepEqual(images(5), []);
    assert.equal(media._erika_subtitle_changed(), 2);
    assert.deepEqual(images(1), first);
    assert.equal(media._erika_subtitle_changed(), 2);
    load("replacement");
    assert.notDeepEqual(images(1), first);
    assert.equal(media._erika_subtitle_changed(), 2);
  } finally {
    media._erika_close();
  }
});

test("motion cache keeps exact mask bytes through subpixel cycles, resizing and track replacement", async () => {
  const { media } = await open("test.srt", "1\n00:00:00,000 --> 00:00:02,000\nHi\n\n");
  const slots = new Set();
  const renderer = {
    subtitleImages: [],
    createSubtitleImage(image) { slots.add(image); },
    releaseSubtitleImage(image) { assert.ok(slots.delete(image)); },
    uploadSubtitlePixels(image, bytes, stride) {
      image.bitmap = [];
      for (let y = 0; y < image.height; y++)
        image.bitmap.push(bytes.slice(y * stride, y * stride + image.width));
    },
  };
  function compare(t, scale) {
    const head = media._erika_subtitle_render(t, 640, 360, scale);
    const change = media._erika_subtitle_changed();
    if (change) updateSubtitleImages(renderer, media, head, 1, change);
    let count = 0;
    for (let p = head; p; p = media._erika_image_next(p)) {
      const w = media._erika_image_width(p), h = media._erika_image_height(p);
      if (!w || !h) continue;
      const image = renderer.subtitleImages[count++];
      const ptr = media._erika_image_data(p), stride = media._erika_image_stride(p);
      assert.ok(slots.has(image));
      assert.deepEqual([...image.rect], [media._erika_image_x(p), media._erika_image_y(p), w, h]);
      assert.equal(image.tint, media._erika_image_color(p) >>> 0);
      for (let y = 0; y < h; y++)
        assert.deepEqual(image.bitmap[y], media.HEAPU8.subarray(ptr + y * stride, ptr + y * stride + w));
    }
    assert.equal(renderer.subtitleImages.length, count);
    return media._erika_subtitle_mask_key();
  }
  try {
    for (const text of ["Motion 字幕", "Second track"]) {
      loadAss(media, ["{\\move(225,25,415,25,0,4000)}" + text]);
      assert.equal(compare(0.1, 1), 0);
      const keys = new Set();
      for (let i = 1; i < 90; ++i) keys.add(compare(0.1 + i / 60, 1));
      assert.ok(keys.size > 1, "repeated masks must be recognized");
      assert.equal(compare(2, 1.25), 0);
    }
    loadAss(media, Array.from({length: 40}, () => "{\\pos(120,25)}A"));
    for (const t of [0.1, 0.2]) assert.equal(compare(t, 1), 0);
    assert.ok(renderer.subtitleImages.length > 64);
    compare(5, 1);
    assert.equal(slots.size, 0);
  } finally {
    clearSubtitleImages(renderer);
    media._erika_close();
  }
});
