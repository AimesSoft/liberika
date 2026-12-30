import test from "node:test";
import assert from "node:assert/strict";
import { AudioSession, Player } from "../index.js";
import { ContinuousResampler, normalizeChannels } from "../audio_resampler.js";
import { LiberikaAudioProcessor } from "../audio_worklet.js";
import { AudioOutput } from "../audio_output.js";

// Safari can keep resume() pending until it is called again in trusted input.
class Context extends EventTarget {
  state = "suspended";
  currentTime = 0;
  allowed = false;
  resumes = [];
  resume() {
    const promise = new Promise(resolve => this.resumes.push(resolve));
    if (this.allowed) {
      this.state = "running";
      this.dispatchEvent(new Event("statechange"));
      for (const resolve of this.resumes.splice(0)) resolve();
    }
    return promise;
  }
  async suspend() {
    if (this.state === "suspended") return;
    this.state = "suspended";
    this.dispatchEvent(new Event("statechange"));
  }
  async close() {
    this.state = "closed";
    for (const resolve of this.resumes.splice(0)) resolve();
  }
  createGain() { return { gain: {}, connect() {} }; }
}
class Gestures {
  handlers = new Map();
  addEventListener(type, fn) { this.handlers.set(type, fn); }
  removeEventListener(type) { this.handlers.delete(type); }
  input(type = "pointerdown", isTrusted = true) { this.handlers.get(type)?.({ isTrusted }); }
}
const flush = () => new Promise(resolve => setImmediate(resolve));

test("audio is primed synchronously by trusted input and stays paused", async () => {
  const context = new Context(), gestures = new Gestures();
  const audio = new AudioSession({ context, gestures });
  gestures.input("click", false);
  assert.equal(context.resumes.length, 0);
  context.allowed = true;
  gestures.input();
  assert.equal(audio.unlocked, true, "resume must run before the input handler returns");
  await flush();
  assert.equal(context.state, "suspended");
  assert.equal(audio.playing, false);
  audio.play();
  assert.equal(audio.playing, true);
  await audio.pause();
  gestures.input();
  assert.equal(context.state, "suspended", "unrelated input must not unpause media");
  await audio.destroy();
  assert.equal(gestures.handlers.size, 0);
});

test("pending browser activation does not block seek, pause or close", async t => {
  const previousWorker = globalThis.Worker, previousCancel = globalThis.cancelAnimationFrame;
  globalThis.Worker = class {
    postMessage(data) {
      queueMicrotask(() => this.onmessage({ data: { type: "reply", requestId: data.requestId } }));
    }
    terminate() {}
  };
  globalThis.cancelAnimationFrame = () => {};
  t.after(() => { globalThis.Worker = previousWorker; globalThis.cancelAnimationFrame = previousCancel; });
  const context = new Context(), gestures = new Gestures();
  const audio = new AudioSession({ context, gestures });
  const player = new Player({}, 1, audio);
  player.info = { duration: 1000 };
  const commands = player.play().then(() => player.seek(600));
  assert.equal(await Promise.race([commands.then(() => "ready"), new Promise(resolve => setTimeout(() => resolve("blocked"), 100))]), "ready");
  assert.equal(player.currentTime, 600);
  assert.equal(player.playing, false);
  assert.equal(audio.wanted, true);
  context.allowed = true;
  gestures.input();
  await flush();
  assert.equal(player.playing, true);
  await player.pause();
  assert.equal(player.playing, false);
  context.allowed = false;
  await player.play();
  await player.close();
  context.allowed = true;
  gestures.input();
  await flush();
  assert.equal(audio.wanted, false);
  assert.equal(player.playing, false, "a late resume must not restart a closed source");
  await player.destroy();
  assert.equal(context.state, "closed");
  assert.equal(gestures.handlers.size, 0);
});

test("web Player aligns mute/volume, subtitle delay and clearDanmaku", async t => {
  const previousWorker = globalThis.Worker, previousCancel = globalThis.cancelAnimationFrame;
  const posted = [];
  globalThis.Worker = class {
    postMessage(data) {
      posted.push(data);
      queueMicrotask(() => this.onmessage({ data: { type: "reply", requestId: data.requestId } }));
    }
    terminate() {}
  };
  globalThis.cancelAnimationFrame = () => {};
  t.after(() => { globalThis.Worker = previousWorker; globalThis.cancelAnimationFrame = previousCancel; });
  const context = new Context(), gestures = new Gestures();
  const audio = new AudioSession({ context, gestures });
  const player = new Player({}, 0.6, audio);

  await player.setRate(1.5);
  assert.equal(player.rate, 1.5);
  assert.deepEqual(posted, [], "setting the rate before open needs no seek");
  player.info = { duration: 20 };
  const generation = player.generation;
  await player.setRate(1.5);
  assert.deepEqual(posted, [], "reapplying the same rate preserves both decoders");
  assert.equal(player.generation, generation);
  await player.setRate(1);
  assert.deepEqual(posted.splice(0).map((x) => x.type), ["setRate", "seek"]);
  await assert.rejects(() => player.setRate(0));

  assert.deepEqual(player.getVolume(), { volume: 0.6, muted: false });
  assert.equal(player.gain.gain.value, 0.6);
  player.setMuted(true);
  assert.deepEqual(player.getVolume(), { volume: 0.6, muted: true });
  assert.equal(player.gain.gain.value, 0);
  player.setVolume(0.35);
  assert.deepEqual(player.getVolume(), { volume: 0.35, muted: true });
  assert.equal(player.gain.gain.value, 0);
  player.setMuted(false);
  assert.deepEqual(player.getVolume(), { volume: 0.35, muted: false });
  assert.equal(player.gain.gain.value, 0.35);

  await player.setSubtitleDelay(-1.25);
  assert.equal(player.getSubtitleDelay(), -1.25);
  assert.equal(posted.at(-1).type, "subtitleOptions");
  assert.equal(posted.at(-1).delay, -1.25);
  await player.setSubtitleDelay(9999);
  assert.equal(player.getSubtitleDelay(), 600);
  assert.throws(() => player.setSubtitleDelay(NaN));
  await player.configureSubtitles({ scale: 1.5, delay: 0.5 });
  assert.equal(player.getSubtitleDelay(), 0.5);
  await player.setSubtitleLayout("output");
  assert.equal(posted.at(-1).type, "subtitleOptions");
  assert.equal(posted.at(-1).layout, "output");
  assert.throws(() => player.configureSubtitles({ layout: "unknown", delay: 3 }));
  assert.equal(player.getSubtitleDelay(), 0.5);

  await player.clearDanmaku();
  assert.equal(posted.at(-1).type, "clearDanmaku");

  await player.destroy();
});

test("stretched blocks butt-join instead of overlapping or gapping", async t => {
  const previousWorker = globalThis.Worker, previousCancel = globalThis.cancelAnimationFrame;
  globalThis.Worker = class {
    postMessage(data) {
      queueMicrotask(() => this.onmessage({ data: { type: "reply", requestId: data.requestId } }));
    }
    terminate() {}
  };
  globalThis.cancelAnimationFrame = () => {};
  t.after(() => { globalThis.Worker = previousWorker; globalThis.cancelAnimationFrame = previousCancel; });
  const context = new Context(), gestures = new Gestures();
  const started = [];
  context.sampleRate = 48000;
  context.createBuffer = (channels, frames, sampleRate) => ({
    channels,
    length: frames,
    sampleRate,
    duration: frames / sampleRate,
    copyToChannel() {},
  });
  context.createBufferSource = () => {
    const source = {
      buffer: null,
      playbackRate: { value: 0 },
      connect() {},
      disconnect() {},
      stop() {},
      start(when) {
        started.push({
          when,
          frames: source.buffer.length,
          duration: source.buffer.duration,
          sampleRate: source.buffer.sampleRate,
          rate: source.playbackRate.value,
        });
      },
    };
    return source;
  };
  const audio = new AudioSession({ context, gestures });
  const player = new Player({}, 1, audio);
  player.rate = 2;
  player.resetClock(0);

  // Bursty SoundTouch emission pattern at tempo 2 (frames per block);
  // content timestamps are contiguous by construction.
  const pattern = [624, 912, 912, 2736, 1824, 912, 624, 1824];
  let outFrames = 0;
  for (let i = 0; i < 40; i++) {
    const frames = pattern[i % pattern.length];
    // Small timestamp jitter (worker accounting drift): per-block formula
    // scheduling would seam by this much; chaining must absorb it.
    const jitter = i === 0 ? 0 : i % 2 ? 0.005 : -0.005;
    const timestamp = (outFrames * 2) / 48000 + jitter;
    player.scheduleAudio({
      timestamp,
      sampleRate: 48000,
      planes: [new Float32Array(frames), new Float32Array(frames)],
      mediaDuration: (frames * 2) / 48000,
      mediaEnd: timestamp + (frames * 2) / 48000,
    });
    outFrames += frames;
  }
  player.audioOutput.markEof();

  assert.ok(started.length > 0 && started.length < 40, "steady-state blocks coalesce");
  const totalScheduledFrames = started.reduce((acc, b) => acc + b.frames, 0);
  assert.equal(totalScheduledFrames, outFrames, "every stretched frame is scheduled without drop");
  for (const block of started) {
    assert.equal(block.rate, 1, "stretched blocks play at rate 1");
    assert.equal(block.sampleRate, 48000);
  }
  for (let i = 1; i < started.length; i++) {
    const seam = started[i].when - (started[i - 1].when + started[i - 1].duration);
    assert.ok(Math.abs(seam) < 1e-9, `boundary ${i} seam ${seam}s (overlap or gap)`);
  }
  assert.ok(Math.abs(player.audioBufferedUntil - (outFrames * 2) / 48000) < 0.01);
  await player.destroy();
});

test("chained underrun shifts audio anchor instead of drifting", async t => {
  const previousWorker = globalThis.Worker, previousCancel = globalThis.cancelAnimationFrame;
  globalThis.Worker = class {
    postMessage(data) {
      queueMicrotask(() => this.onmessage({ data: { type: "reply", requestId: data.requestId } }));
    }
    terminate() {}
  };
  globalThis.cancelAnimationFrame = () => {};
  t.after(() => { globalThis.Worker = previousWorker; globalThis.cancelAnimationFrame = previousCancel; });
  const context = new Context(), gestures = new Gestures();
  const started = [];
  context.createBuffer = (channels, frames, sampleRate) => ({
    duration: frames / sampleRate,
    copyToChannel() {},
  });
  context.createBufferSource = () => {
    const source = {
      buffer: null,
      playbackRate: { value: 0 },
      connect() {},
      disconnect() {},
      stop() {},
      start(when) { started.push({ when, duration: source.buffer.duration, rate: source.playbackRate.value }); },
    };
    return source;
  };
  const audio = new AudioSession({ context, gestures });
  const player = new Player({}, 1, audio);
  player.rate = 2;
  player.resetClock(0);
  const block = (outFramesBefore) => ({
    timestamp: (outFramesBefore * 2) / 48000,
    sampleRate: 48000,
    planes: [new Float32Array(624), new Float32Array(624)],
    mediaDuration: (624 * 2) / 48000,
    mediaEnd: ((outFramesBefore + 624) * 2) / 48000,
  });

  player.scheduleAudio(block(0));
  // Underrun: the context jumps past the chain end before block 2 arrives.
  context.currentTime = player.audioAnchor + 0.2;
  const anchorBefore = player.audioAnchor;
  player.scheduleAudio(block(624));
  assert.equal(started[1].when, context.currentTime);
  assert.ok(player.audioAnchor > anchorBefore, "anchor shifted with the underrun restart");
  // Media clock stays aligned with the audio content (no drift ahead).
  assert.ok(Math.abs(player.currentTime - 0.026) < 0.04, `currentTime ${player.currentTime}`);
  // A second underrun still restarts immediately rather than scheduling
  // early on top of the still-playing buffer.
  context.currentTime += 0.15;
  player.scheduleAudio(block(1248));
  assert.equal(started[2].when, context.currentTime);
  await player.destroy();
});

test("video-only time follows frame availability between diagnostics, ignoring stale ticks", () => {
  const context = { currentTime: 0, sampleRate: 48000 };
  const player = Object.assign(Object.create(Player.prototype), {
    context, audioOutput: new AudioOutput({ context, gain: null }), sources: new Set(), rate: 4, generation: 12,
    playing: true, info: { duration: 60, audioTrack: null },
  });
  player.resetClock(10);
  player.stats = { videoBufferedUntil: 10.1 };
  player.context.currentTime = player.audioAnchor + 0.125;
  assert.equal(player.currentTime, 10.1);
  player.tickInFlight = true;
  player.message({ type: "ticked", generation: 11, videoBufferedUntil: 50 });
  assert.equal(player.tickInFlight, false);
  assert.equal(player.currentTime, 10.1);
  player.message({ type: "ticked", generation: 12, videoBufferedUntil: 10.25 });
  assert.equal(player.currentTime, 10.25);
  player.message({ type: "ticked", generation: 12, videoBufferedUntil: 10.9 });
  assert.equal(player.currentTime, 10.5);
  player.resetClock(0);
  player.generation++;
  player.context.currentTime = player.audioAnchor + 0.5;
  assert.equal(player.currentTime, 0);
});

test("video-only playback interpolates the same output clock between device updates", () => {
  const context = {
    currentTime: 3.8,
    sampleRate: 48000,
    getOutputTimestamp: () => ({ contextTime: 3.5, performanceTime: performance.now() }),
  };
  const audioOutput = new AudioOutput({ context, gain: null });
  audioOutput.reset(1, 1, 1);
  audioOutput.audioAnchor = 3;
  audioOutput.audioBufferedUntil = 1;
  const player = Object.assign(Object.create(Player.prototype), {
    playing: true, info: { duration: 60, audioTrack: null },
    mediaAnchor: 1, videoBufferedUntil: 2, stats: {}, rate: 1,
    context, audioOutput,
  });
  assert.ok(Math.abs(player.currentTime - 1.5) < 0.02);
  player.context.getOutputTimestamp = () => ({ contextTime: 0, performanceTime: 0 });
  assert.ok(Math.abs(player.currentTime - 1.8) < 0.001);
});

test("1x playback absorbs 1 ms MKV timestamp jitter with zero overlaps, gaps, or waveform clicks", async t => {
  const previousWorker = globalThis.Worker, previousCancel = globalThis.cancelAnimationFrame;
  globalThis.Worker = class {
    postMessage(data) {
      queueMicrotask(() => this.onmessage({ data: { type: "reply", requestId: data.requestId } }));
    }
    terminate() {}
  };
  globalThis.cancelAnimationFrame = () => {};
  t.after(() => { globalThis.Worker = previousWorker; globalThis.cancelAnimationFrame = previousCancel; });

  // Non-secure context simulation: no context.audioWorklet (e.g. http://192.168.x.x:1180).
  const context = new Context(), gestures = new Gestures();
  context.sampleRate = 48000;
  const started = [];
  context.createBuffer = (channels, frames, sampleRate) => {
    const data = Array.from({ length: channels }, () => new Float32Array(frames));
    return {
      channels,
      length: frames,
      sampleRate,
      duration: frames / sampleRate,
      data,
      copyToChannel(src, ch) { data[ch].set(src); },
    };
  };
  context.createBufferSource = () => {
    const source = {
      buffer: null,
      playbackRate: { value: 0 },
      connect() {},
      disconnect() {},
      stop() {},
      start(when) {
        started.push({
          when,
          frames: source.buffer.length,
          duration: source.buffer.duration,
          sampleRate: source.buffer.sampleRate,
          rate: source.playbackRate.value,
          left: source.buffer.data[0],
        });
      },
    };
    return source;
  };
  const audio = new AudioSession({ context, gestures });
  const player = new Player({}, 1, audio);
  assert.equal(player.audioBackend, "buffer");
  player.resetClock(0);

  // 48 kHz AAC 1024-sample frames (21.333... ms) quantized to 1 ms MKV PTS:
  // 0, 21, 43, 64, 85, 107, 128 ms...
  const SR = 48000, FRAME = 1024, FREQ = 440, NUM = 50;
  for (let i = 0; i < NUM; i++) {
    const mkvPts = Math.round(((i * FRAME) / SR) * 1000) / 1000;
    const pcm = new Float32Array(FRAME);
    for (let s = 0; s < FRAME; s++) {
      pcm[s] = 0.8 * Math.sin((2 * Math.PI * FREQ * (i * FRAME + s)) / SR);
    }
    player.scheduleAudio({
      timestamp: mkvPts,
      sampleRate: SR,
      planes: [pcm, pcm.slice()],
    });
  }
  player.audioOutput.markEof();

  assert.equal(started.reduce((sum, b) => sum + b.frames, 0), NUM * FRAME);
  for (let i = 1; i < started.length; i++) {
    const seam = started[i].when - (started[i - 1].when + started[i - 1].duration);
    assert.ok(Math.abs(seam) < 1e-9, `1x boundary ${i} seam ${seam}s`);
    assert.equal(started[i].sampleRate, 48000);
    assert.equal(started[i].rate, 1);
  }

  // Reconstruct continuous timeline and verify zero click/step discontinuities.
  const full = new Float32Array(NUM * FRAME);
  let offset = 0;
  for (const b of started) {
    full.set(b.left, offset);
    offset += b.frames;
  }
  const expectedStep = (2 * Math.PI * FREQ * 0.8) / SR;
  let maxDelta = 0;
  for (let i = 200; i < full.length; i++) {
    maxDelta = Math.max(maxDelta, Math.abs(full[i] - full[i - 1]));
  }
  assert.ok(
    maxDelta <= expectedStep * 1.05,
    `unexpected discontinuity in 1x stream: maxDelta=${maxDelta}, expected<=${expectedStep}`,
  );
  await player.destroy();
});

test("ContinuousResampler is chunk-invariant across 44.1->48 kHz and anti-aliases 96->48 kHz", () => {
  // 1) Chunk invariance: 44.1 kHz -> 48 kHz single-shot vs 1024-sample chunks.
  const srcRate = 44100, dstRate = 48000, total = 20480, freq = 1000;
  const fullL = new Float32Array(total);
  const fullR = new Float32Array(total);
  for (let i = 0; i < total; i++) {
    fullL[i] = Math.sin((2 * Math.PI * freq * i) / srcRate);
    fullR[i] = Math.cos((2 * Math.PI * (freq * 1.5) * i) / srcRate);
  }

  const single = new ContinuousResampler();
  single.configure(srcRate, dstRate);
  const [s1L, s1R] = single.process([fullL, fullR]);
  const [f1L, f1R] = single.flush();
  const refL = new Float32Array(s1L.length + f1L.length);
  const refR = new Float32Array(s1R.length + f1R.length);
  refL.set(s1L, 0); refL.set(f1L, s1L.length);
  refR.set(s1R, 0); refR.set(f1R, s1R.length);

  const chunked = new ContinuousResampler();
  chunked.configure(srcRate, dstRate);
  const chunksL = [], chunksR = [];
  const sizes = [1024, 513, 1024, 17, 1024, 2048, 333];
  for (let pos = 0, idx = 0; pos < total; idx++) {
    const n = Math.min(sizes[idx % sizes.length], total - pos);
    const [oL, oR] = chunked.process([
      fullL.subarray(pos, pos + n),
      fullR.subarray(pos, pos + n),
    ]);
    if (oL.length) { chunksL.push(oL); chunksR.push(oR); }
    pos += n;
  }
  const [cfL, cfR] = chunked.flush();
  if (cfL.length) { chunksL.push(cfL); chunksR.push(cfR); }
  const outL = new Float32Array(chunksL.reduce((a, c) => a + c.length, 0));
  const outR = new Float32Array(chunksR.reduce((a, c) => a + c.length, 0));
  for (let i = 0, off = 0; i < chunksL.length; i++) {
    outL.set(chunksL[i], off);
    outR.set(chunksR[i], off);
    off += chunksL[i].length;
  }

  assert.equal(outL.length, refL.length, "chunked output length matches single-shot");
  let maxDiff = 0;
  for (let i = 0; i < refL.length; i++) {
    maxDiff = Math.max(maxDiff, Math.abs(outL[i] - refL[i]), Math.abs(outR[i] - refR[i]));
  }
  assert.ok(maxDiff < 1e-6, `chunk boundary drift detected: maxDiff=${maxDiff}`);

  // Verify output ratio and smooth sine wave without clicks.
  const expectedOut = Math.round((total * dstRate) / srcRate);
  assert.ok(Math.abs(outL.length - expectedOut) <= 2, `len=${outL.length} expected~${expectedOut}`);
  let crossings = 0;
  const startIdx = 200, endIdx = outL.length - 200;
  for (let i = startIdx + 1; i < endIdx; i++) {
    if ((outL[i] >= 0) !== (outL[i - 1] >= 0)) crossings++;
  }
  const measuredFreq = crossings / 2 / ((endIdx - startIdx) / dstRate);
  assert.ok(Math.abs(measuredFreq - freq) < 5, `measured freq ${measuredFreq} Hz`);

  // 2) Anti-aliasing downsampling: 96 kHz -> 48 kHz rejects 35 kHz tone (> 50 dB) while keeping 1 kHz.
  const hiRate = 96000, hiLen = 19200;
  const passIn = new Float32Array(hiLen);
  const stopIn = new Float32Array(hiLen);
  for (let i = 0; i < hiLen; i++) {
    passIn[i] = Math.sin((2 * Math.PI * 1000 * i) / hiRate);
    stopIn[i] = Math.sin((2 * Math.PI * 35000 * i) / hiRate);
  }
  const down = new ContinuousResampler();
  down.configure(hiRate, 48000);
  const [passOut, stopOut] = down.process([passIn, stopIn]);
  let passPeak = 0, stopPeak = 0;
  for (let i = 100; i < passOut.length - 100; i++) {
    passPeak = Math.max(passPeak, Math.abs(passOut[i]));
    stopPeak = Math.max(stopPeak, Math.abs(stopOut[i]));
  }
  assert.ok(passPeak > 0.95, `1 kHz passband attenuated: ${passPeak}`);
  assert.ok(stopPeak < 0.005, `35 kHz ultrasonic component aliased: ${stopPeak}`);
});

test("normalizeChannels downmixes mono/5.1/7.1 cleanly and sanitizes non-finite samples", () => {
  const mono = normalizeChannels([new Float32Array([0.5, NaN, Infinity, -2])]);
  assert.equal(mono.length, 2);
  assert.deepEqual(Array.from(mono[0]), [0.5, 0, 0, -1]);
  assert.deepEqual(Array.from(mono[1]), [0.5, 0, 0, -1]);

  const fiveOne = normalizeChannels([
    new Float32Array([1]),    // FL
    new Float32Array([0.2]),  // FR
    new Float32Array([0.8]),  // FC
    new Float32Array([1]),    // LFE
    new Float32Array([0.6]),  // BL
    new Float32Array([0.4]),  // BR
  ]);
  assert.equal(fiveOne.length, 2);
  assert.ok(fiveOne[0][0] > 0.5 && fiveOne[0][0] <= 1);
  assert.ok(fiveOne[1][0] > 0.3 && fiveOne[1][0] <= 1);

  const sevenOne = normalizeChannels(
    Array.from({ length: 8 }, () => new Float32Array([0.9])),
  );
  assert.equal(sevenOne.length, 2);
  assert.ok(Math.abs(sevenOne[0][0]) <= 1 && Math.abs(sevenOne[1][0]) <= 1);
});

test("non-secure context fallback resamples 44.1 kHz MKV stream continuously to 48 kHz", async () => {
  const context = new Context();
  context.sampleRate = 48000;
  const started = [];
  context.createBuffer = (channels, frames, sampleRate) => {
    const data = Array.from({ length: channels }, () => new Float32Array(frames));
    return {
      channels,
      length: frames,
      sampleRate,
      duration: frames / sampleRate,
      data,
      copyToChannel(src, ch) { data[ch].set(src); },
    };
  };
  context.createBufferSource = () => {
    const source = {
      buffer: null,
      playbackRate: { value: 0 },
      connect() {},
      disconnect() {},
      stop() {},
      start(when) {
        started.push({
          when,
          frames: source.buffer.length,
          duration: source.buffer.duration,
          sampleRate: source.buffer.sampleRate,
          rate: source.playbackRate.value,
          left: source.buffer.data[0],
        });
      },
    };
    return source;
  };
  const output = new AudioOutput({
    context,
    destination: { connect() {} },
  });
  assert.equal(output.mode, "buffer");
  output.reset(0, 1, 1);

  const SR = 44100, FRAME = 1024, FREQ = 440, NUM = 40;
  for (let i = 0; i < NUM; i++) {
    const mkvPts = Math.round(((i * FRAME) / SR) * 1000) / 1000;
    const pcm = new Float32Array(FRAME);
    for (let s = 0; s < FRAME; s++) {
      pcm[s] = 0.7 * Math.sin((2 * Math.PI * FREQ * (i * FRAME + s)) / SR);
    }
    output.push({ timestamp: mkvPts, sampleRate: SR, planes: [pcm, pcm.slice()] });
  }
  output.markEof();

  assert.ok(started.length > 0);
  for (const b of started) {
    assert.equal(b.sampleRate, 48000, "every AudioBuffer matches AudioContext.sampleRate");
    assert.equal(b.rate, 1, "browser resampler is never engaged");
  }
  for (let i = 1; i < started.length; i++) {
    const seam = started[i].when - (started[i - 1].when + started[i - 1].duration);
    assert.ok(Math.abs(seam) < 1e-9, `cross-rate seam ${seam}s`);
  }

  const totalFrames = started.reduce((a, b) => a + b.frames, 0);
  const full = new Float32Array(totalFrames);
  let off = 0;
  for (const b of started) { full.set(b.left, off); off += b.frames; }
  const expectedStep = (2 * Math.PI * FREQ * 0.7) / 48000;
  let maxDelta = 0;
  for (let i = 300; i < full.length - 100; i++) {
    maxDelta = Math.max(maxDelta, Math.abs(full[i] - full[i - 1]));
  }
  assert.ok(maxDelta < expectedStep * 1.15, `cross-rate click detected: ${maxDelta} > ${expectedStep}`);
  output.destroy();
});

test("LiberikaAudioProcessor handles priming, smooth fade-in/out on underrun, wrap-around, and clock telemetry", () => {
  const prevTime = globalThis.currentTime;
  globalThis.currentTime = 0;
  try {
    const messages = [];
    const proc = new LiberikaAudioProcessor({ processorOptions: { sampleRate: 48000 } });
    proc.port.postMessage = (msg) => messages.push(msg);

    proc.handleMessage({ type: "reset", generation: 1, primeFrames: 256 });
    proc.handleMessage({ type: "playing", playing: false });

    // Push 384 samples while paused (priming): must output pure silence and NOT consume.
    const tone = new Float32Array(384).fill(0.8);
    proc.handleMessage({ type: "push", generation: 1, left: tone, right: tone });
    const outL = new Float32Array(128);
    const outR = new Float32Array(128);
    assert.equal(proc.process([], [[outL, outR]]), true);
    assert.equal(outL.every((v) => v === 0), true, "paused worklet must stay silent");
    assert.equal(proc.playedFrames, 0);

    // Start playing: first quantum fades in smoothly from 0 (no step jump to 0.8).
    proc.handleMessage({ type: "playing", playing: true });
    proc.process([], [[outL, outR]]);
    assert.equal(outL[0], 0, "fade-in starts at 0");
    assert.ok(outL[127] > 0.3 && outL[127] < 0.8, `smooth fade-in midpoint ${outL[127]}`);
    assert.equal(proc.playedFrames, 128);

    // Drain remaining 256 samples (reach steady 0.8 amplitude).
    globalThis.currentTime = 128 / 48000;
    proc.process([], [[outL, outR]]);
    globalThis.currentTime = 256 / 48000;
    proc.process([], [[outL, outR]]);
    assert.ok(Math.abs(outL[127] - 0.8) < 1e-5);
    assert.equal(proc.playedFrames, 384);

    // Underrun quantum: must smoothly decay from 0.8 instead of hard-stepping to 0!
    globalThis.currentTime = 384 / 48000;
    proc.process([], [[outL, outR]]);
    assert.ok(outL[0] > 0.7 && outL[0] < 0.8, `smooth underrun decay start ${outL[0]}`);
    assert.ok(outL[127] < outL[0], `decaying toward zero: ${outL[127]}`);
    assert.equal(proc.underruns, 1);
    assert.equal(proc.playedFrames, 384, "playedFrames pauses during underrun");

    // Recovery hysteresis: pushing small chunk stays in underrun until rebufferFrames reached.
    proc.handleMessage({ type: "push", generation: 1, left: new Float32Array(256).fill(0.5), right: new Float32Array(256).fill(0.5) });
    assert.equal(proc.inUnderrun, true);
    proc.handleMessage({ type: "push", generation: 1, left: new Float32Array(4096).fill(0.5), right: new Float32Array(4096).fill(0.5) });
    assert.equal(proc.inUnderrun, false);

    // Recovery quantum fades back in smoothly from 0.
    globalThis.currentTime = 512 / 48000;
    proc.process([], [[outL, outR]]);
    assert.equal(outL[0], 0, "post-underrun recovery fades in from 0");
    assert.ok(outL[127] > 0.2 && outL[127] < 0.5);

    // Stale generation push is ignored.
    const availBefore = proc.available;
    proc.handleMessage({ type: "push", generation: 999, left: tone, right: tone });
    assert.equal(proc.available, availBefore);

    // Clock telemetry was emitted.
    const latest = messages.at(-1);
    assert.equal(latest.type, "clock");
    assert.equal(latest.generation, 1);
    assert.equal(latest.playedFrames, 512);

    // Close stops processor cleanly.
    proc.handleMessage({ type: "close" });
    assert.equal(proc.process([], [[outL, outR]]), false);
  } finally {
    globalThis.currentTime = prevTime;
  }
});

test("AudioOutput uses AudioWorklet in secure contexts, advances clock accurately, and falls back if addModule fails", async t => {
  const prevNode = globalThis.AudioWorkletNode;
  const createdNodes = [];
  class MockWorkletNode {
    constructor(context, name, options) {
      this.context = context;
      this.name = name;
      this.options = options;
      this.posted = [];
      this.port = {
        onmessage: null,
        postMessage: (msg) => this.posted.push(msg),
      };
      createdNodes.push(this);
    }
    connect() {}
    disconnect() {}
    emitClock(msg) {
      this.port.onmessage?.({ data: { type: "clock", ...msg } });
    }
  }
  globalThis.AudioWorkletNode = MockWorkletNode;
  t.after(() => { globalThis.AudioWorkletNode = prevNode; });

  // 1) Secure context success path: AudioWorklet active, clock interpolates with output timestamp.
  const ctx = new Context();
  ctx.sampleRate = 48000;
  ctx.audioWorklet = { addModule: async () => {} };
  const output = new AudioOutput({ context: ctx, destination: { connect() {} } });
  const mode = await output.ready;
  assert.equal(mode, "worklet");
  assert.equal(output.mode, "worklet");
  assert.equal(createdNodes.length, 1);

  output.reset(10, 2, 3);
  output.setPlaying(true);
  output.push({
    timestamp: 10,
    sampleRate: 44100,
    planes: [new Float32Array(2048).fill(0.25), new Float32Array(2048).fill(0.25)],
  });
  const node = createdNodes[0];
  const pushMsg = node.posted.find((m) => m.type === "push");
  assert.ok(pushMsg, "resampled PCM transferred to worklet");
  assert.equal(pushMsg.generation, 3);

  // Stale generation telemetry ignored.
  node.emitClock({ generation: 2, playedFrames: 999999, availableFrames: 0, contextTime: 5, active: true, eofDrained: false });
  assert.equal(output.getCurrentTime({ hasInfo: true, hasAudioTrack: true, duration: 100 }), 10);

  // Current generation telemetry advances media clock at rate 2x.
  output.audioBufferedUntil = 20;
  ctx.currentTime = 1.02;
  node.emitClock({ generation: 3, playedFrames: 24000, availableFrames: 4000, contextTime: 1.0, active: true, eofDrained: false });
  // 24000 / 48000 = 0.5s wall + 0.02s interp = 0.52s wall * 2x rate = 1.04s media -> 11.04s
  const tActive = output.getCurrentTime({ hasInfo: true, hasAudioTrack: true, duration: 100 });
  assert.ok(Math.abs(tActive - 11.04) < 1e-6, `worklet clock ${tActive}`);

  // During underrun (active: false), clock holds steady instead of drifting ahead.
  ctx.currentTime = 2.0;
  node.emitClock({ generation: 3, playedFrames: 24000, availableFrames: 0, contextTime: 1.0, active: false, eofDrained: false });
  assert.equal(output.getCurrentTime({ hasInfo: true, hasAudioTrack: true, duration: 100 }), 11.0);

  // After EOF drain, clock smoothly continues for any video tail.
  node.emitClock({ generation: 3, playedFrames: 24000, availableFrames: 0, contextTime: 1.0, active: false, eofDrained: true });
  const tTail = output.getCurrentTime({ hasInfo: true, hasAudioTrack: true, videoBufferedUntil: 20, duration: 100 });
  assert.ok(Math.abs(tTail - 13.0) < 1e-6, `eof tail clock ${tTail}`);

  output.destroy();
  assert.equal(node.posted.at(-1).type, "close");

  // 2) addModule rejection gracefully falls back to BufferSource and drains pending PCM.
  const ctxFail = new Context();
  ctxFail.sampleRate = 48000;
  ctxFail.audioWorklet = { addModule: async () => { throw new Error("CSP blocked"); } };
  const started = [];
  ctxFail.createBuffer = (channels, frames, sampleRate) => ({
    length: frames,
    sampleRate,
    duration: frames / sampleRate,
    copyToChannel() {},
  });
  ctxFail.createBufferSource = () => {
    const src = {
      buffer: null,
      playbackRate: { value: 0 },
      connect() {},
      disconnect() {},
      stop() {},
      start(when) { started.push({ when, frames: src.buffer.length }); },
    };
    return src;
  };
  const fallbackOut = new AudioOutput({ context: ctxFail, destination: { connect() {} } });
  fallbackOut.reset(0, 1, 1);
  // Push while addModule is still pending.
  fallbackOut.push({
    timestamp: 0,
    sampleRate: 48000,
    planes: [new Float32Array(1024).fill(0.1), new Float32Array(1024).fill(0.1)],
  });
  const fallbackMode = await fallbackOut.ready;
  assert.equal(fallbackMode, "buffer");
  assert.equal(fallbackOut.mode, "buffer");
  assert.equal(started.length, 1);
  assert.equal(started[0].frames, 1024);
  fallbackOut.destroy();
});

test("container gaps >= 0.25s insert clean faded silence without overlapping subsequent audio", () => {
  const context = new Context();
  context.sampleRate = 48000;
  const started = [];
  context.createBuffer = (channels, frames, sampleRate) => ({
    length: frames,
    sampleRate,
    duration: frames / sampleRate,
    copyToChannel() {},
  });
  context.createBufferSource = () => {
    const src = {
      buffer: null,
      playbackRate: { value: 0 },
      connect() {},
      disconnect() {},
      stop() {},
      start(when) {
        started.push({ when, duration: src.buffer.duration, frames: src.buffer.length });
      },
    };
    return src;
  };
  const output = new AudioOutput({ context, destination: { connect() {} } });
  output.reset(0, 1, 1);
  // First 21.33 ms chunk at t = 0
  output.push({
    timestamp: 0,
    sampleRate: 48000,
    planes: [new Float32Array(1024).fill(0.5), new Float32Array(1024).fill(0.5)],
  });
  // Second chunk after a 0.5 s real container gap (e.g. sparse audio track)
  output.push({
    timestamp: 0.521333,
    sampleRate: 48000,
    planes: [new Float32Array(1024).fill(0.5), new Float32Array(1024).fill(0.5)],
  });
  output.markEof();

  assert.equal(started.length, 2);
  const gap = started[1].when - (started[0].when + started[0].duration);
  assert.ok(Math.abs(gap - 0.5) < 0.002, `expected ~0.5s container gap, got ${gap}s`);
  output.destroy();
});

test("LiberikaAudioProcessor ring buffer wraps around and grows dynamically without dropping samples", () => {
  const proc = new LiberikaAudioProcessor({ processorOptions: { sampleRate: 8000 } });
  proc.handleMessage({ type: "reset", generation: 1, primeFrames: 128 });
  proc.handleMessage({ type: "playing", playing: true });

  // Advance read/write pointers past half capacity to force wrap-around.
  const initialCap = proc.capacity;
  const half = Math.floor(initialCap * 0.6);
  const rampA = new Float32Array(half);
  for (let i = 0; i < half; i++) rampA[i] = i / half;
  proc.handleMessage({ type: "push", generation: 1, left: rampA, right: rampA });
  const outL = new Float32Array(128), outR = new Float32Array(128);
  for (let i = 0; i < Math.floor(half / 128); i++) proc.process([], [[outL, outR]]);
  assert.ok(proc.readIndex > 0);

  // Now push more than initialCap to trigger both wrap-around and dynamic growth.
  const bigLen = initialCap + 2048;
  const big = new Float32Array(bigLen);
  for (let i = 0; i < bigLen; i++) big[i] = (i % 1000) / 1000;
  const prevAvail = proc.available;
  proc.handleMessage({ type: "push", generation: 1, left: big, right: big });
  assert.ok(proc.capacity >= prevAvail + bigLen, "ring buffer grew dynamically");
  assert.equal(proc.available, prevAvail + bigLen, "zero samples dropped on growth");
});

test("ContinuousResampler handles 24->48 kHz upsampling and 48->44.1 kHz downsampling smoothly", () => {
  for (const [srcRate, dstRate] of [[24000, 48000], [48000, 44100]]) {
    const r = new ContinuousResampler();
    r.configure(srcRate, dstRate);
    const total = srcRate; // 1 second of 440 Hz tone
    const input = new Float32Array(total);
    for (let i = 0; i < total; i++) input[i] = 0.6 * Math.sin((2 * Math.PI * 440 * i) / srcRate);
    const pieces = [];
    for (let p = 0; p < total; p += 1024) {
      const slice = input.subarray(p, Math.min(total, p + 1024));
      const [oL] = r.process([slice, slice]);
      if (oL.length) pieces.push(oL);
    }
    const [tail] = r.flush();
    if (tail.length) pieces.push(tail);
    const out = new Float32Array(pieces.reduce((a, b) => a + b.length, 0));
    let off = 0;
    for (const c of pieces) { out.set(c, off); off += c.length; }
    assert.ok(Math.abs(out.length - dstRate) <= 3, `${srcRate}->${dstRate} length ${out.length}`);
    const maxAllowedStep = ((2 * Math.PI * 440 * 0.6) / dstRate) * 1.1;
    let maxDelta = 0;
    for (let i = 100; i < out.length - 100; i++) {
      maxDelta = Math.max(maxDelta, Math.abs(out[i] - out[i - 1]));
    }
    assert.ok(maxDelta < maxAllowedStep, `${srcRate}->${dstRate} maxDelta=${maxDelta}`);
  }
});

// Runs the real worklet processor behind AudioOutput, one quantum at a time.
async function workletOutput(t) {
  const previousNode = globalThis.AudioWorkletNode, previousTime = globalThis.currentTime;
  const context = new Context();
  context.sampleRate = 48000;
  context.audioWorklet = { addModule: async () => {} };
  let processor;
  globalThis.AudioWorkletNode = class {
    constructor(_context, _name, options) {
      processor = new LiberikaAudioProcessor(options);
      this.port = { onmessage: null, postMessage: (message) => processor.handleMessage(message) };
      processor.port.postMessage = (data) => this.port.onmessage?.({ data });
    }
    connect() {}
    disconnect() {}
  };
  const output = new AudioOutput({ context, destination: {} });
  t.after(() => {
    output.destroy();
    globalThis.AudioWorkletNode = previousNode;
    globalThis.currentTime = previousTime;
  });
  assert.equal(await output.ready, "worklet");
  const time = () => output.getCurrentTime({ hasInfo: true, hasAudioTrack: true, videoBufferedUntil: 100, duration: 100 });
  const render = (seconds) => {
    const left = new Float32Array(Math.round(seconds * 375) * 128);
    for (let i = 0; i < left.length; i += 128) {
      globalThis.currentTime = context.currentTime;
      processor.process([], [[left.subarray(i, i + 128), new Float32Array(128)]]);
      context.currentTime += 128 / 48000;
    }
    return left;
  };
  return { output, render, time };
}
const tone = (timestamp, frames = 4800, value = 0.5) =>
  ({ timestamp, sampleRate: 48000, planes: [new Float32Array(frames).fill(value)] });

test("the worklet clock crosses a hole and later audio starts at its own timestamp", async t => {
  const { output, render, time } = await workletOutput(t);
  output.reset(0, 1, 1);
  output.setPlaying(true);
  output.push(tone(0));
  render(0.2);
  assert.ok(Math.abs(time() - 0.1) < 0.02, `stalls without data: ${time()}`);
  output.fillHole(0.5);
  output.fillHole(0.4); // stale
  output.push(tone(0.35)); // too late to be heard at all
  output.push(tone(0.75));
  const before = time(), samples = render(0.75);
  assert.ok(Math.abs(time() - 0.85) < 0.02, `clock after the hole: ${time()}`);
  const first = samples.findIndex((v) => v > 0.4) / 48000 + before;
  assert.ok(Math.abs(first - 0.75) < 0.006, `audio resumed at ${first}`);
});

test("audio overlapping the silence is trimmed instead of delayed", async t => {
  for (const [rate, extra] of [[1, {}], [2, { mediaDuration: 0.2, mediaEnd: 0.6 }]]) {
    const { output } = await workletOutput(t);
    output.reset(0, rate, 1);
    output.fillHole(0.5);
    output.push({ ...tone(0.4, 4800), ...extra });
    const heard = extra.mediaDuration ? 0.6 : 0.5;
    assert.ok(Math.abs(output.streamMediaTime - heard) < 1e-3, `rate ${rate}: ${output.streamMediaTime}`);
  }
});

test("a track without audio at the start position does not hold the clock", async t => {
  const { output, render, time } = await workletOutput(t);
  output.reset(20, 2, 1);
  output.setPlaying(true);
  output.fillHole(21);
  render(0.25);
  assert.ok(Math.abs(time() - 20.5) < 0.02, `clock ${time()}`);
  assert.ok(Math.abs(output.consumedUntil - 20.5) < 0.03, `device position ${output.consumedUntil}`);

  // A seek past the last audio packet reaches EOF with nothing to play.
  output.reset(30, 1, 2);
  render(0.05);
  assert.equal(time(), 30);
  output.markEof();
  render(0.5);
  assert.ok(Math.abs(time() - 30.5) < 0.02, `clock after EOF ${time()}`);
});
