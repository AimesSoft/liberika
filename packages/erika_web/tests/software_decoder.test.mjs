import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { test } from "node:test";
import { decoderSelector, SoftwareDecoder } from "../software_decoder.js";
import { videoPacketGate } from "../codecs.js";

globalThis.self ??= globalThis;
const { default: createSoftware } = await import("../../../target/web/software.js");
const wasmBinary = await readFile(new URL("../../../target/web/software.wasm", import.meta.url));
const lib = await createSoftware({ wasmBinary });
const pcm = {
  type: "audio", codec: "pcm_s16le", channels: 2, sampleRate: 48000,
  extra: new Uint8Array(),
};

test("use WebCodecs first and load one decoder module on unsupported configurations", async (t) => {
  let loads = 0;
  const select = decoderSelector(async () => { loads++; return lib; });
  const h264 = {
    type: "video", codec: "h264", width: 320, height: 180,
    extra: Uint8Array.of(1, 66, 0, 30),
  };
  const { VideoFrame, VideoDecoder, AudioDecoder } = globalThis;
  t.after(() => Object.assign(globalThis, { VideoFrame, VideoDecoder, AudioDecoder }));
  const native = { isConfigSupported: async (config) => ({ supported: true, config }) };
  Object.assign(globalThis, { VideoFrame: class {}, VideoDecoder: native, AudioDecoder: native });
  assert.equal((await select(h264)).codec, "avc1.42001e");
  assert.equal((await select({ ...pcm, codec: "mp3" })).codec, "mp3");
  assert.equal(loads, 0);
  globalThis.VideoDecoder = { isConfigSupported: async () => ({ supported: false }) };
  assert.equal((await select(h264)).software, lib);
  assert.equal((await select(pcm)).software, lib);
  assert.equal(loads, 1);
  await assert.rejects(select({ ...pcm, codec: "unknown" }), /No FFmpeg WASM decoder/);
  await assert.rejects(select({ ...pcm, codec: "mpeg4" }), /No FFmpeg WASM decoder/);
});

test("a later open retries a failed WASM download", async () => {
  let attempts = 0;
  const select = decoderSelector(async () => {
    if (!attempts++) throw new Error("offline");
    return lib;
  });
  await assert.rejects(select(pcm), /offline/);
  assert.equal((await select(pcm)).software, lib);
});

test("software video keeps Annex B packets intact after random access", () => {
  const extra = Uint8Array.of(0, 0, 0, 1, 0x67, 0x42, 0, 0x1e);
  const gate = videoPacketGate({ codec: "h264", extra }, { software: lib });
  const key = { type: "key", data: Uint8Array.of(0, 0, 1, 0x65, 0x88) };
  assert.equal(gate({ ...key, type: "delta" }), false);
  assert.equal(gate(key), true);
  assert.deepEqual([...key.data], [0, 0, 1, 0x65, 0x88]);
});

test("FFmpeg unpacks stereo PCM and advances missing timestamps by decoded sample count", () => {
  const frames = [];
  const decoder = new SoftwareDecoder(lib, pcm, (frame) =>
    frames.push({ time: frame.timestamp, planes: frame.planes.map((p) => [...p]) }));
  try {
    const data = new Uint8Array(Int16Array.of(-32768, 16384, 8192, 0).buffer);
    decoder.decode({ data, pts: 12000, dts: 12000, duration: 42 });
    decoder.decode({ data: new Uint8Array() });
    decoder.decode({ data, pts: NaN, dts: NaN, duration: 42 });
    decoder.flush();
    assert.deepEqual(frames.map((f) => f.time), [12000, 12042]);
    assert.deepEqual(frames[0].planes, [[-1, 0.25], [0.5, 0]]);
  } finally {
    decoder.close();
  }
});

test("rounded Matroska timestamps stay sample-contiguous until a real gap", () => {
  const times = [];
  const decoder = new SoftwareDecoder(lib, pcm, (frame) => times.push(frame.timestamp));
  try {
    const data = new Uint8Array(512 * 4);
    for (const pts of [0, 11000, 21000, 32000, 100000, 111000])
      decoder.decode({ data, pts, dts: pts, duration: 10000 });
    decoder.flush();
    assert.deepEqual(times, [0, 10667, 21333, 32000, 100000, 110667]);
  } finally {
    decoder.close();
  }
});

test("a partial packet can recover, but a wholly invalid stream still fails", async () => {
  const quiet = await createSoftware({ wasmBinary, printErr() {} });
  for (const recover of [true, false]) {
    let samples = 0;
    const decoder = new SoftwareDecoder(quiet, pcm, (frame) => { samples += frame.numberOfFrames; });
    try {
      decoder.decode({ data: Uint8Array.of(4), pts: 0, dts: 0, duration: 0 });
      if (recover) {
        decoder.decode({ data: new Uint8Array(8), pts: 0, dts: 0, duration: 42 });
        decoder.flush();
        assert.equal(samples, 2);
      } else {
        assert.throws(() => decoder.flush(), /Invalid data/);
      }
    } finally {
      decoder.close();
    }
  }
});

test("a damaged DivX 3 picture header is skippable, with a bounded error budget", async () => {
  const quiet = await createSoftware({ wasmBinary, printErr() {} });
  const track = { type: "video", codec: "msmpeg4v3", width: 320, height: 180, extra: new Uint8Array() };
  const decoder = new SoftwareDecoder(quiet, track, () => assert.fail("unexpected video output"));
  const packet = { data: new Uint8Array(32).fill(0xff), pts: 0, dts: 0, duration: 42000, type: "key" };
  try {
    for (let i = 0; i < 8; i++) decoder.decode(packet);
    assert.throws(() => decoder.decode(packet), /FFmpeg WASM/);
  } finally {
    decoder.close();
  }
});
