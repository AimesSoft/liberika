import test from "node:test";
import assert from "node:assert/strict";
import { avcDescription } from "../annexb.js";
import { audioConfig, videoConfig, videoPacketGate, supportedVideo } from "../codecs.js";

// H.264 and HEVC parameter sets from the synthetic MPEG-TS fixtures. Both
// start code lengths occur. HEVC profile_tier_level has escape bytes.
const avc = Uint8Array.from(Buffer.from(
  "0000016742c00cda05067e7c0440000003004000000c03c50aa80000000168ce0fc8", "hex",
));
const hevc = Uint8Array.from(Buffer.from(
  "00000140010c01ffff01600000030090000003000003003c9594090000000142010101600000030090000003000003003ca00a080c1f3e595952930bc05a7080000003008000000404000000014401c073c189", "hex",
));

test("WebCodecs uses implicit Annex B and ADTS formats, retaining configuration records", () => {
  for (const [codec, extra, expected] of [
    ["h264", avc, "avc1.42c00c"],
    ["hevc", hevc, "hvc1.1.6.L60.90"],
  ]) {
    const config = videoConfig({ codec, extra, width: 320, height: 180 });
    assert.equal(config.codec, expected);
    assert.equal("description" in config, false);
    assert.throws(() => videoConfig({ codec, extra: extra.slice(0, 7) }));
    assert.throws(() => videoConfig({ codec, extra: new Uint8Array(16) }));
  }
  const record = new Uint8Array([1, 1, 0x60, 0, 0, 0, 0x90, 0, 0, 0, 0, 0, 60]);
  const config = videoConfig({ codec: "hevc", extra: record });
  assert.equal(config.codec, "hvc1.1.6.L60.90");
  assert.equal(config.description, record);
  const audio = audioConfig({ codec: "aac", extra: new Uint8Array(), sampleRate: 48000, channels: 1 });
  assert.equal(audio.codec, "mp4a.40.2");
  assert.equal("description" in audio, false);
});

test("AAC uses the ADTS profile or the explicit AudioSpecificConfig object type", () => {
  const config = (profile, extra = []) =>
    audioConfig({ codec: "aac", sampleRate: 48000, channels: 2, profile, extra: Uint8Array.from(extra) });
  for (const [profile, codec] of [[1, "mp4a.40.2"], [4, "mp4a.40.5"], [28, "mp4a.40.29"],
    [128, "mp4a.67"], [131, "mp4a.40.5"]]) {
    assert.equal(config(profile).codec, codec);
    assert.equal("description" in config(profile), false);
  }
  assert.equal(config(4, [0x12, 0x10]).codec, "mp4a.40.2");
  assert.equal(config(1, [0xf9, 0x40]).codec, "mp4a.40.42");
  assert.throws(() => config(1, [0xf8]), /Truncated/);
});

test("H.264 waits for an IDR and supplies missing parameter sets once per access unit", () => {
  const gate = videoPacketGate({ codec: "h264", extra: avc });
  const packet = (bytes) => ({ type: "key", data: new Uint8Array(bytes) });
  assert.equal(gate(packet([0, 0, 1, 0x41, 0x80])), false);
  const idr = [0, 0, 1, 0x65, 0x88, 0x80];
  const aud = [0, 0, 0, 1, 9, 0xf0];
  const missing = packet([...aud, ...idr]);
  assert.equal(gate(missing), true);
  assert.deepEqual([...missing.data], [...aud, ...avc, ...idr]);
  const full = packet([...avc, ...idr]);
  const original = full.data;
  assert.equal(gate(full), true);
  assert.equal(full.data, original, "no second copy when SPS and PPS are present");
  assert.equal(gate({ type: "delta", data: new Uint8Array([0, 0, 1, 0x41, 1]) }), true);
});

test("Annex B HEVC gates leading RASL only after random access", () => {
  const gate = videoPacketGate({ codec: "hevc", extra: hevc });
  const packet = (nal, type = "delta") => ({
    type, data: new Uint8Array([0, 0, 0, 1, nal << 1, 1, 0x80]),
  });
  assert.equal(gate(packet(1)), false);
  const cra = packet(21, "key");
  const access = cra.data;
  assert.equal(gate(cra), true);
  assert.deepEqual([...cra.data], [...hevc, ...access]);
  assert.equal(gate(packet(8)), false);
  assert.equal(gate(packet(6)), true);
  assert.equal(gate(packet(9)), false);
  assert.equal(gate(packet(1)), true);
  assert.equal(gate(packet(21, "key")), true);
  assert.equal(gate(packet(8)), true);
});

test("Annex B AVC prefers a configuration record with mixed-length start codes", async () => {
  const track = { codec: "h264", extra: avc, width: 320, height: 180 };
  const decoder = { isConfigSupported: async (config) => ({ supported: true, config }) };
  const selected = await supportedVideo(track, decoder);
  const sps = avc.slice(3, -8), pps = avc.slice(-4);
  assert.deepEqual([...selected.description], [
    1, 0x42, 0xc0, 12, 255, 225, 0, sps.length, ...sps, 1, 0, pps.length, ...pps,
  ]);
  const gate = videoPacketGate(track, selected);
  const unit = (data, type = "key") => ({ data: Uint8Array.from(data), type });
  assert.equal(gate(unit([0, 0, 1, 0x41, 0x80])), false);
  const source = Uint8Array.of(0, 0, 1, 9, 0xf0, 0, 0, 0, 1, 0x65, 0x88, 0x80);
  const key = { type: "key", data: source };
  const original = source.slice();
  assert.ok(gate(key));
  assert.deepEqual(source, original);
  assert.deepEqual([...key.data], [0, 0, 0, 2, 9, 0xf0, 0, 0, 0, 3, 0x65, 0x88, 0x80]);
  const region = key.data.buffer;
  const delta = unit([0, 0, 1, 0x41, 0x80]);
  assert.ok(gate(delta));
  assert.equal(delta.type, "delta");
  assert.equal(delta.data.buffer, region);
  assert.deepEqual([...delta.data], [0, 0, 0, 2, 0x41, 0x80]);
  const refreshed = unit([...avc, 0, 0, 1, 0x65, 0x80]);
  assert.ok(gate(refreshed));
  assert.equal(refreshed.data[4], 0x67);
  assert.equal(refreshed.data[8 + sps.length], 0x68);
  assert.equal(gate(unit([1, 2, 3], "delta")), false);
  // A fresh decoder again requires random access.
  assert.equal(videoPacketGate(track, selected)(unit([0, 0, 1, 0x41, 0x80], "delta")), false);
});

test("AVC configuration preserves SPS chroma format, bit depth and optional extension sets", () => {
  const high = (profile, bits) => Uint8Array.from([
    0, 0, 1, 0x67, profile, 0, 31, ...bits, 0, 0, 1, 0x68, 0xe0,
    0, 0, 1, 0x6d, 0x80,
  ]);
  // Unsigned Exp-Golomb fields: SPS id=0, chroma=1, luma/chroma depth=8.
  assert.deepEqual([...avcDescription(high(100, [0xac])).slice(-8)],
    [253, 248, 248, 1, 0, 2, 0x6d, 0x80]);
  // SPS id=0, chroma=2, luma/chroma depth=10.
  assert.deepEqual([...avcDescription(high(122, [0xb6, 0xc0])).slice(-8)],
    [254, 250, 250, 1, 0, 2, 0x6d, 0x80]);
  assert.equal(avcDescription(high(100, [])), null);
  assert.equal(avcDescription(avc.slice(0, -4)), null);
  const duplicates = new Uint8Array(avc.length * 32);
  for (let i = 0; i < 32; i++) duplicates.set(avc, i * avc.length);
  assert.equal(avcDescription(duplicates), null);
});

test("AVC negotiation can retain implicit Annex B when descriptions are unsupported", async () => {
  const track = { codec: "h264", extra: avc, width: 320, height: 180 };
  const attempts = [];
  const config = await supportedVideo(track, {
    async isConfigSupported(config) {
      attempts.push([!!config.description, config.hardwareAcceleration]);
      return { supported: !config.description, config };
    },
  }, false);
  assert.deepEqual(attempts, [[true, "prefer-software"], [false, "prefer-software"]]);
  const packet = { type: "key", data: Uint8Array.of(0, 0, 1, 0x65, 0x90) };
  assert.ok(videoPacketGate(track, config)(packet));
  assert.deepEqual([...packet.data], [...avc, 0, 0, 1, 0x65, 0x90]);
});
