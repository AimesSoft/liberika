import test from "node:test";
import assert from "node:assert/strict";
import { AudioSession, Player } from "../index.js";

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

  assert.equal(started.length, 40);
  for (const block of started) assert.equal(block.rate, 1, "stretched blocks play at rate 1");
  for (let i = 1; i < started.length; i++) {
    const seam = started[i].when - (started[i - 1].when + started[i - 1].duration);
    assert.ok(Math.abs(seam) < 0.001, `boundary ${i} seam ${seam}s (overlap or gap)`);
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
  const player = Object.assign(Object.create(Player.prototype), {
    context: { currentTime: 0 }, sources: new Set(), rate: 4, generation: 12,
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
  const player = Object.assign(Object.create(Player.prototype), {
    playing: true, info: { duration: 60, audioTrack: null },
    mediaAnchor: 1, audioAnchor: 3, videoBufferedUntil: 2,
    audioBufferedUntil: 1, stats: {}, rate: 1,
    context: { currentTime: 3.8, getOutputTimestamp: () => ({
      contextTime: 3.5, performanceTime: performance.now(),
    }) },
  });
  assert.ok(Math.abs(player.currentTime - 1.5) < 0.02);
  player.context.getOutputTimestamp = () => ({ contextTime: 0, performanceTime: 0 });
  assert.ok(Math.abs(player.currentTime - 1.8) < 0.001);
});
