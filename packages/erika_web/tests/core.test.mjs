import test from "node:test";
import assert from "node:assert/strict";
import { access, readFile } from "node:fs/promises";
import {
  initSync,
  WebDanmaku,
  WebSrPlanner,
  fallbackFont,
} from "../../../target/web/erika_core.js";
import { supportedVideo, videoConfig, audioConfig, videoPacketGate } from "../codecs.js";
import { toASS } from "../index.js";
const wasmBytes = await readFile(
  new URL("../../../target/web/erika_core_bg.wasm", import.meta.url),
);
const wasm = initSync({ module: wasmBytes });

test("HEVC random access skips only undecodable leading RASL pictures", () => {
  for (const lengthSize of [1, 2, 4]) {
    const extra = new Uint8Array(23); extra[21] = lengthSize - 1;
    const gate = videoPacketGate({ codec: "hevc", extra });
    const packet = (nal, type = "delta") => {
      const data = new Uint8Array(lengthSize + 2);
      data[lengthSize - 1] = 2;
      data[lengthSize] = nal << 1; data[lengthSize + 1] = 1;
      return { type, data };
    };
    assert.equal(gate(packet(1)), false, "wait for the first random access point");
    assert.equal(gate(packet(21, "key")), true, "CRA is decodable");
    assert.equal(gate(packet(39)), true, "keep prefix SEI");
    assert.equal(gate(packet(9)), false);
    assert.equal(gate(packet(8)), false);
    assert.equal(gate(packet(6)), true, "RADL is decodable");
    assert.equal(gate(packet(1)), true);
    assert.equal(gate(packet(21, "key")), true);
    assert.equal(gate(packet(9)), true, "later GOPs have their references");
  }
  const avc = videoPacketGate({ codec: "h264", extra: new Uint8Array() });
  assert.equal(avc({type:"delta"}), false);
  assert.equal(avc({type:"key"}), true);
  assert.equal(avc({type:"delta"}), true);
});

test("the complete fallback font is packaged once and safely shared with libass", async () => {
  const font = await readFile(
    new URL("../../../crates/erika/assets/subfont.ttf", import.meta.url),
  );
  const offset = wasmBytes.indexOf(font);
  assert.ok(offset >= 0, "Rust WASM must retain the complete fallback font");
  assert.equal(wasmBytes.indexOf(font, offset + 1), -1);
  const shared = fallbackFont();
  assert.ok(shared instanceof Uint8Array);
  assert.deepEqual(Buffer.from(shared), font);
  shared.fill(0);
  assert.deepEqual(Buffer.from(fallbackFont()), font, "JS must not mutate Rust's font");
  await assert.rejects(
    access(new URL("../../../target/web/subfont.ttf", import.meta.url)),
    { code: "ENOENT" },
  );
});

test("browser danmaku preserves atlas on paint changes and previews size immediately", () => {
  const d = new WebDanmaku();
  try {
    assert.equal(
      d.load(
        JSON.stringify([
          { time: 0, text: "白色 White", type: "top", color: "#ffffff" },
        ]),
      ),
      1,
    );
    const first = d.frame(0.5, 1280, 720, 1, 0);
    assert.ok(first.glyphs.length > 0);
    assert.ok(first.fill.length > 0);
    d.configure(JSON.stringify({ opacity: 0.4 }), 5);
    const opacity = d.frame(0.5, 1280, 720, 1, 6);
    assert.equal(opacity.fill, undefined);
    assert.deepEqual(opacity.glyphs, first.glyphs);
    assert.ok(Math.abs(opacity.groups[5] - 0.4) < 1e-6);
    d.configure(JSON.stringify({ fontSize: 60 }), 10);
    const preview = d.frame(0.5, 1280, 720, 1, 11);
    assert.equal(preview.fill, undefined);
    assert.ok(preview.glyphs[2] > first.glyphs[2]);
    const final = d.frame(0.5, 1280, 720, 1, 150);
    assert.ok(final.glyphs.length > 0);
    assert.ok(final.fill.length > 0);
  } finally {
    d.free();
  }
});
test("renderer geometry reuses JS storage while frame snapshots remain independent", () => {
  const d = new WebDanmaku();
  const snapshot = t => d.frame(t, 1280, 720, 1, t * 1000);
  const upload = t => d.frameForRenderer(t, 1280, 720, 1, t * 1000);
  try {
    d.load('[{"time":0,"text":"弹幕 B"}]');
    const first = snapshot(1);
    const original = first.glyphs.slice();
    const live = upload(1);
    assert.deepEqual(live.glyphs, original);
    assert.deepEqual(live.fill, first.fill, "each consumer gets its first complete atlas");
    assert.notEqual(live.glyphs.buffer, first.glyphs.buffer);
    assert.ok(live.glyphs.length);
    wasm.memory.grow(1);
    assert.deepEqual(live.glyphs, original, "Wasm growth keeps JS upload views live");
    const moved = upload(1.5);
    for (const key of ["glyphs", "pictures", "groups"]) {
      assert.equal(live[key].buffer, moved[key].buffer);
    }
    assert.equal(moved.fill, undefined);
    assert.ok(moved.glyphs[0] < original[0]);
    assert.deepEqual(first.glyphs, original);
    assert.deepEqual(moved.glyphs, snapshot(1.5).glyphs);
    assert.equal(snapshot(1.5).fill, undefined);

    d.send("A much longer comment testing a change of capacity", 1.51, 0xff8822);
    const larger = upload(1.8);
    assert.ok(larger.glyphs.length > original.length);
    assert.notEqual(larger.glyphs.buffer, live.glyphs.buffer);
    assert.deepEqual(larger.groups, snapshot(1.8).groups);
    d.configure('{"enabled":false}', 1900);
    const hidden = upload(2);
    assert.equal(hidden.glyphs.length, 0);
    assert.equal(hidden.groups.length, 0);
    d.configure('{"enabled":true}', 2100);
    const restored = upload(2.2);
    assert.equal(restored.glyphs.buffer, larger.glyphs.buffer);
    assert.deepEqual(restored.glyphs, snapshot(2.2).glyphs);
    assert.deepEqual(first.glyphs, original);
    d.clear();
    assert.equal(upload(2.3).glyphs.length, 0);
    assert.deepEqual(first.glyphs, original);
  } finally {
    d.free();
  }
});

test("re-enabling danmaku rebuilds a hidden window at the same media time", () => {
  const d = new WebDanmaku();
  try {
    d.load('[{"time":0,"text":"Still here"}]');
    d.configure('{"enabled":false}', 0);
    assert.equal(d.frame(1, 1280, 720, 1, 1).glyphs.length, 0);
    d.configure('{"enabled":true}', 2);
    const first = d.frame(1, 1280, 720, 1, 3);
    assert.ok(first.glyphs.length > 0);
    const repeated = d.frame(1, 1280, 720, 1, 4);
    assert.deepEqual(repeated.glyphs, first.glyphs);
    assert.equal(repeated.fill, undefined);
    const moved = d.frame(1.2, 1280, 720, 1, 5);
    assert.ok(moved.glyphs[0] < first.glyphs[0]);
    d.configure('{"opacity":0.25}', 6);
    const changed = d.frame(1.2, 1280, 720, 1, 7);
    assert.equal(changed.groups[5], 0.25);
    assert.deepEqual(changed.glyphs, moved.glyphs);
  } finally {
    d.free();
  }
});

test("tracks with duplicate and maximum source IDs keep independent paint groups", () => {
  const d = new WebDanmaku();
  try {
    const id = "18446744073709551615";
    assert.equal(d.load(JSON.stringify([
      { id, time: 0, text: "First", type: "top" },
      { id, time: 0, text: "Second", type: "top" },
    ])), 2);
    assert.equal(d.frame(1, 1280, 720, 1, 0).groups.length, 2 * 16);
    assert.equal(d.append(JSON.stringify([{ id, time: 0, text: "Third", type: "top" }])), 1);
    d.send("Fourth", 0.5);
    const frame = d.frame(1, 1280, 720, 1, 1);
    // The live comment contributes two groups for its border and text.
    assert.equal(frame.groups.length, 5 * 16);
    assert.throws(() => d.append("{"));
    assert.deepEqual(d.frame(1, 1280, 720, 1, 2).groups, frame.groups);
  } finally {
    d.free();
  }
});

test("out-of-range live timestamps leave the WASM player usable", () => {
  const d = new WebDanmaku();
  try {
    for (const t of [NaN, Infinity, 1e100]) {
      d.send("Skip me", t);
    }
    assert.throws(() => d.frame(1e100, 1280, 720, 1, 0));
    d.send("Still here", 0.1);
    assert.equal(d.frame(1, 1280, 720, 1, 1).groups.length, 2 * 16);
  } finally {
    d.free();
  }
});

test("seek into an active long mode 7 animation preserves its position and alpha", () => {
  const d = new WebDanmaku();
  try {
    const xml = '<i><d p="0,7,25,16777215,1291190667,0,x,1">[10,15,"0-1",60,"Active",450,100]</d></i>';
    assert.equal(d.load(xml), 1);
    d.configure('{"duration":1,"speed":4}', 1);
    const half = d.frame(30, 1280, 720, 1, 2);
    assert.ok(half.glyphs.length > 0);
    assert.equal(half.groups[5], 0.5);
    const later = d.frame(45, 1280, 720, 1, 3);
    assert.ok(later.glyphs[0] > half.glyphs[0]);
    assert.equal(later.groups[5], 0.75);
    assert.equal(d.frame(60, 1280, 720, 1, 4).glyphs.length, 0);
  } finally {
    d.free();
  }
});

test("black comments use white outline, saturated red keeps black outline", () => {
  const d = new WebDanmaku();
  try {
    d.load(
      JSON.stringify([
        { time: 0, text: "黑", type: "top", color: "#000000" },
        { time: 0, text: "红", type: "bottom", color: "#ff0000" },
      ]),
    );
    const p = d.frame(1, 1280, 720, 1, 0);
    assert.equal(p.groups.length, 32);
    for (let i = 0; i < 32; i += 16) {
      const black = p.groups[i + 2] === 0;
      assert.equal(p.groups[i + 6], black ? 1 : 0);
    }
  } finally {
    d.free();
  }
});
test("seek resets placement and unsupported inputs fail explicitly", () => {
  const d = new WebDanmaku();
  try {
    assert.throws(() => d.load("{"));
    d.load('[{"time":50,"text":"later"}]');
    assert.equal(d.frame(0, 1280, 720, 1, 0).glyphs.length, 0);
    d.reset();
    assert.ok(d.frame(51, 1280, 720, 1, 1).glyphs.length > 0);
    assert.throws(() => d.frame(NaN, 1280, 720, 1, 0));
  } finally {
    d.free();
  }
});
test("capability selection falls back to browser-managed decode, never assumes hardware", async () => {
  const calls = [];
  const decoder = {
    isConfigSupported: async (c) => {
      calls.push(c.hardwareAcceleration);
      return {
        supported: c.hardwareAcceleration === "no-preference",
        config: c,
      };
    },
  };
  const result = await supportedVideo(
    {
      codec: "h264",
      extra: new Uint8Array([1, 100, 0, 40]),
      width: 1920,
      height: 1080,
    },
    decoder,
  );
  assert.deepEqual(calls, ["prefer-hardware", "no-preference"]);
  assert.equal(result.codec, "avc1.640028");
  assert.equal(result.hardwareAcceleration, "no-preference");
  await assert.rejects(
    () => supportedVideo({ codec: "mpeg4", extra: new Uint8Array() }, decoder),
    /unavailable/,
  );
});
test("audio codec configuration and external subtitle conversion", () => {
  assert.equal(
    audioConfig({
      codec: "aac",
      extra: new Uint8Array([0x12, 0x10]),
      sampleRate: 44100,
      channels: 2,
    }).codec,
    "mp4a.40.2",
  );
  const ass = toASS("1\n00:00:01,100 --> 00:00:03,200\n你好\n第二行\n");
  assert.match(ass, /0:00:01.10,0:00:03.20/);
  assert.match(ass, /你好\\N第二行/);
  assert.equal(toASS(ass), ass);
  assert.throws(() => toASS("invalid"));
});

test('appending comments preserves mounted tracks and invalid input is atomic', () => {
  const d = new WebDanmaku();
  try {
    d.load('[{"time":0,"text":"first","type":"top"}]');
    assert.equal(d.append('[{"time":0,"text":"second","type":"bottom"}]'), 1);
    assert.equal(d.frame(1, 1280, 720, 1, 0).groups.length, 32);
    assert.throws(() => d.append('{'));
    assert.equal(d.frame(1, 1280, 720, 1, 1).groups.length, 32);
    d.send('own comment', 0, 0xfe0502);
    // The viewer's comment adds its red text and its white border.
    const own = d.frame(1, 1280, 720, 1, 2).groups;
    assert.equal(own.length, 64);
    const paints = [];
    for (let i = 0; i < own.length; i += 16) paints.push(Array.from(own.subarray(i + 2, i + 5)));
    assert.ok(paints.some(([r, g, b]) => r === 1 && g === 1 && b === 1));
    assert.ok(paints.some(([r, g, b]) => Math.abs(r - 0xfe / 255) < 1e-6 && Math.abs(g - 5 / 255) < 1e-6 && Math.abs(b - 2 / 255) < 1e-6));
    d.load('[]');
    assert.equal(d.frame(1, 1280, 720, 1, 3).groups.length, 0);
  } finally { d.free(); }
});

test('disabling hardware decode asks only for software decoding', async () => {
  const calls = [];
  const decoder = { isConfigSupported: async config => {
    calls.push(config.hardwareAcceleration);
    return { supported: true, config };
  }};
  await supportedVideo({codec:'vp8',extra:new Uint8Array(),width:640,height:360},decoder,false);
  assert.deepEqual(calls,['prefer-software']);
});

test('WebSrPlanner compiles portable WebGPU WGSL for FSR1, ArtCNN, Anime4K and custom shaders', () => {
  const modes = Array.from(WebSrPlanner.availableModes());
  assert.ok(modes.includes('fsr1'));
  assert.ok(modes.includes('artcnn_c4f16'));
  assert.ok(modes.includes('anime4k_m'));
  assert.ok(modes.includes('custom'));

  const planner = new WebSrPlanner(JSON.stringify({
    shaderF16: true,
    maxComputeWorkgroupStorageSize: 16384,
    maxUniformBufferBindingSize: 65536,
    maxStorageBufferBindingSize: 128 * 1024 * 1024,
    maxBufferSize: 256 * 1024 * 1024,
    maxComputeWorkgroupSizeX: 256,
    maxComputeWorkgroupSizeY: 256,
    maxComputeInvocationsPerWorkgroup: 256,
    maxTextureDimension2D: 8192,
    minUniformBufferOffsetAlignment: 256,
    maxStorageBuffersPerShaderStage: 8,
  }));
  try {
    assert.equal(planner.compile('off'), null);
    for (const mode of ['fsr1', 'anime4k_s', 'artcnn_c4f16']) {
      const compiled = planner.compile(mode);
      assert.equal(compiled.mode, mode);
      assert.equal(compiled.half, true);
      assert.equal(compiled.packed, mode !== 'fsr1');
      assert.ok(compiled.kernels.length >= 1);
      for (const k of compiled.kernels) {
        assert.match(k.source, /enable f16;/);
        assert.doesNotMatch(k.source, /wgpu_cooperative_matrix/);
        assert.ok(k.weights instanceof Float32Array);
      }
      const frame = planner.planFrame(640, 360, 1280, 720, 0.2126, 0.7152, 0.0722, true);
      assert.ok(frame.paramsBytes instanceof Uint8Array);
      assert.ok(frame.dispatches instanceof Uint32Array);
      assert.equal(frame.dispatches.length % 5, 0);
      assert.equal(frame.paramsStride % 256, 0);
      assert.equal(frame.paramsBytes.length, (frame.dispatches.length / 5) * frame.paramsStride);
      assert.equal(frame.virtualWidth, 1280);
      assert.equal(frame.virtualHeight, 720);
    }
    assert.throws(() => planner.compile('custom'));
    assert.throws(() => planner.compile('platform_video'));
    assert.throws(() => planner.compile('not_a_mode'));
  } finally {
    planner.free();
  }
});

test('WebSrPlanner loads custom .esr networks and clears them cleanly', async () => {
  const esrBytes = await readFile(
    new URL('../../../crates/erika/assets/anime4k/anime4k_upscale_s.esr', import.meta.url),
  );
  const planner = new WebSrPlanner('{}');
  try {
    const info = planner.loadCustomModel('custom_anime4k_s.esr', new Uint8Array(esrBytes));
    assert.ok(info.layers > 0);
    assert.ok(info.parameters > 0);
    assert.ok(info.macsPerPixel > 0);
    const compiled = planner.compile('custom');
    assert.equal(compiled.mode, 'custom');
    assert.equal(compiled.packed, true);
    assert.equal(compiled.half, false);
    const frame = planner.planFrame(320, 180, 640, 360, 0.2126, 0.7152, 0.0722, true);
    assert.equal(frame.virtualWidth, 640);
    assert.equal(frame.virtualHeight, 360);
    planner.clearCustomModel();
    assert.throws(() => planner.compile('custom'));
  } finally {
    planner.free();
  }
});

test('WebSrPlanner rejects adversarial mpv shaders and corrupt .esr without trapping WASM', () => {
  const planner = new WebSrPlanner(JSON.stringify({
    maxBufferSize: 4294967296, // 4 GiB — must not truncate to 0 on 32-bit wasm32
    maxUniformBufferBindingSize: 4294967296,
  }));
  const danmaku = new WebDanmaku();
  const enc = new TextEncoder();
  try {
    const adversarialShaders = [
      '//!HOOK LUMA\n//!SAVE F1\nvec4 hook() {\nvec4 res = vec4(1,0,0,0) * float(LUMA_texOff(vec2(100000, 0)));\nreturn res;\n}\n',
      '//!HOOK LUMA\n//!SAVE F1\nvec4 hook() {\nvec4 res = vec4(1,0,0,0) * float(LUMA_texOff(vec2(-2147483648, 0)));\nreturn res;\n}\n',
      '//!HOOK LUMA\n//!SAVE F1\nvec4 hook() {\nvec4 res = vec4(1,0,0,0) * float(LUMA_texOff(vec2(-1e30, 0)));\nreturn res;\n}\n',
      '//!HOOK MAIN\n//!SAVE F1\n#define g_0 (中_texOff(vec2(0,0)))\nvec4 hook() { return vec4(0.0); }\n',
      '//!HOOK LUMA\n//!SAVE F1\nvec4 hook() {\nvec4 res = vec4(NaN,0,0,0) * float(LUMA_texOff(vec2(0, 0)));\nreturn res;\n}\n',
    ];
    for (const shader of adversarialShaders) {
      assert.throws(() => planner.loadCustomModel('bad.glsl', enc.encode(shader)));
    }
    // Corrupt ESRM header claiming 65535 tensors.
    const badEsr = new Uint8Array([
      0x45, 0x53, 0x52, 0x4d, // "ESRM"
      1, 0, 0, 0,             // version 1
      0, 0, 0, 0, 0,          // f32, empty name, Zero, Raw
      0xff, 0xff,             // tensor_count = 65535
    ]);
    assert.throws(() => planner.loadCustomModel('bad.esr', badEsr));

    // Both WebSrPlanner (including planId/planFrameFor with 4 GiB limits) and WebDanmaku remain intact!
    assert.equal(WebSrPlanner.normalizeMode('32'), 'fsr1');
    const fsr = planner.compile('fsr1');
    const a4k = planner.compile('anime4k_s');
    assert.notEqual(fsr.planId, a4k.planId);
    const fsrFrame = planner.planFrameFor(fsr.planId, 320, 180, 640, 360, 0.2126, 0.7152, 0.0722, true);
    assert.equal(fsrFrame.packed, false);
    const a4kFrame = planner.planFrameFor(a4k.planId, 320, 180, 640, 360, 0.2126, 0.7152, 0.0722, true);
    assert.equal(a4kFrame.packed, true);
    planner.releasePlan(fsr.planId);
    assert.throws(() => planner.planFrameFor(fsr.planId, 320, 180, 640, 360, 0.2126, 0.7152, 0.0722, true));

    assert.equal(danmaku.load('[{"time":0,"text":"still alive"}]'), 1);
    assert.ok(danmaku.frame(0.5, 1280, 720, 1, 0).glyphs.length > 0);
  } finally {
    planner.free();
    danmaku.free();
  }
});

test("web track selection picks Japanese audio for dual-audio anime and ranks subtitles", async () => {
  const { rankAudioTracks, rankSubtitleTracks } = await import("../track_selection.js");
  const audioTracks = [
    { id: 1, type: "audio", language: "eng", name: "English", default: true },
    { id: 2, type: "audio", language: "jpn", name: "Japanese", default: false },
    { id: 3, type: "audio", language: "jpn", name: "Japanese Commentary", default: false },
  ];
  assert.equal(rankAudioTracks(audioTracks, ["ja", "zh-Hans", "zh"])[0].id, 2);
  assert.equal(rankAudioTracks(audioTracks, ["zh-Hans", "zh", "ja"])[0].id, 2);
  assert.equal(rankAudioTracks(audioTracks, ["en", "ja"])[0].id, 1);

  const subTracks = [
    { id: 3, type: "subtitle", language: "eng", name: "Signs & Songs", codec: "ass", default: true },
    { id: 4, type: "subtitle", language: "eng", name: "Dialogue", codec: "ass", default: false },
    { id: 5, type: "subtitle", language: "chi", name: "简体中文", codec: "ass", default: false },
    { id: 6, type: "subtitle", language: "chi", name: "繁體中文", codec: "ass", default: false },
  ];
  assert.equal(rankSubtitleTracks(subTracks, ["zh-Hans", "zh"])[0].id, 5);
  assert.equal(rankSubtitleTracks(subTracks, ["zh-Hant", "zh"])[0].id, 6);
  assert.equal(rankSubtitleTracks(subTracks, ["en"])[0].id, 4);
});
