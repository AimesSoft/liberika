// Unified sample-continuous Web Audio output engine:
// - Primary path (Secure Context with AudioWorklet): zero-copy stereo ring
//   buffer in AudioWorkletProcessor with anti-click ramps and exact frame clock.
// - Fallback path (Non-Secure Context, e.g. LAN HTTP where ctx.audioWorklet is
//   undefined): continuous-state polyphase sinc resampling to ctx.sampleRate
//   + coalesced sample-exact butt-joined AudioBufferSourceNode chain at
//   playbackRate = 1 (completely bypassing per-packet browser resampler resets
//   and 1 ms container PTS quantization seams).

import { ContinuousResampler, normalizeChannels } from "./audio_resampler.js";

const WORKLET_PROCESSOR_NAME = "liberika-audio-processor";
const BUFFER_CHUNK_FRAMES = 4096; // 32 Web Audio render quanta (~85.3 ms at 48 kHz)
const BUFFER_LOW_LEAD_SECONDS = 0.12;
const CONTAINER_GAP_THRESHOLD = 0.25;
const MAX_SILENCE_GAP_SECONDS = 4;

const loadedContexts = new WeakMap();

function crossOrigin(url) {
  const { protocol, origin } = new URL(url);
  return /^https?:$/.test(protocol) && origin !== globalThis.location?.origin;
}

function resolveWorkletURL(workerURL) {
  // Keep this static `new URL("./audio_worklet.js", import.meta.url)` literal
  // intact so Vite / Rollup / Webpack bundle the worklet module automatically.
  if (!workerURL && !crossOrigin(import.meta.url)) {
    return new URL("./audio_worklet.js", import.meta.url);
  }
  const base = workerURL
    ? new URL(workerURL, globalThis.document?.baseURI ?? import.meta.url)
    : import.meta.url;
  return new URL("./audio_worklet.js", base);
}

async function loadWorkletModule(context, workletURL) {
  const existing = loadedContexts.get(context);
  if (existing) return existing;
  const promise = (async () => {
    try {
      await context.audioWorklet.addModule(workletURL.href);
      return true;
    } catch (directError) {
      if (
        crossOrigin(workletURL) &&
        typeof Blob === "function" &&
        typeof URL.createObjectURL === "function"
      ) {
        const shim = URL.createObjectURL(
          new Blob([`import ${JSON.stringify(workletURL.href)};`], {
            type: "text/javascript",
          }),
        );
        try {
          await context.audioWorklet.addModule(shim);
          return true;
        } finally {
          URL.revokeObjectURL(shim);
        }
      }
      throw directError;
    }
  })().catch(() => {
    loadedContexts.delete(context);
    return false;
  });
  loadedContexts.set(context, promise);
  return promise;
}

function applyFadeIn(left, right, fadeFrames) {
  const n = Math.min(left.length, fadeFrames);
  if (n <= 0) return;
  const inv = 1 / n;
  for (let i = 0; i < n; i++) {
    const g = i * inv;
    left[i] *= g;
    right[i] *= g;
  }
}

function applyFadeOut(left, right, fadeFrames) {
  const n = Math.min(left.length, fadeFrames);
  if (n <= 0) return;
  const start = left.length - n;
  const inv = 1 / n;
  for (let i = 0; i < n; i++) {
    const g = 1 - (i + 1) * inv;
    left[start + i] *= g;
    right[start + i] *= g;
  }
}

export class AudioOutput {
  constructor({
    context,
    destination,
    workerURL,
    onLog = () => {},
  }) {
    this.context = context;
    this.destination = destination;
    this.onLog = onLog;
    this.resampler = new ContinuousResampler();

    this.generation = 0;
    this.mediaAnchor = 0;
    this.audioAnchor = 0;
    this.audioBufferedUntil = 0;
    this.rate = 1;
    this.playing = false;
    this.disposed = false;

    this.hasAudio = false;
    this.streamMediaTime = null;
    this.inHole = false;
    this.eof = false;
    this.outputSampleRate = context.sampleRate || 48000;

    // Worklet state (primary path in secure contexts).
    this.workletNode = null;
    this.workletClock = null;
    this.workletPending = [];
    this.workletReady = false;

    // BufferSource state (continuous-stream fallback for non-secure contexts).
    this.sources = new Set();
    this.baseContextTime = null;
    this.scheduledFrames = 0;
    this.pendingL = [];
    this.pendingR = [];
    this.pendingFrames = 0;
    this.needsFadeIn = true;
    this.flushTimer = null;

    const canWorklet = Boolean(
      context?.audioWorklet &&
        typeof context.audioWorklet.addModule === "function" &&
        typeof globalThis.AudioWorkletNode === "function",
    );

    if (canWorklet) {
      this.backend = "worklet-pending";
      this.ready = this._initWorklet(workerURL);
    } else {
      this.backend = "buffer";
      this.ready = Promise.resolve("buffer");
    }
  }

  get mode() {
    return this.backend === "worklet" ? "worklet" : "buffer";
  }

  async _initWorklet(workerURL) {
    try {
      const url = resolveWorkletURL(workerURL);
      const ok = await loadWorkletModule(this.context, url);
      if (this.disposed) return "buffer";
      if (!ok) {
        this._fallbackToBuffer("AudioWorklet module load failed");
        return "buffer";
      }
      const rate = this.context.sampleRate || this.outputSampleRate;
      const node = new globalThis.AudioWorkletNode(
        this.context,
        WORKLET_PROCESSOR_NAME,
        {
          numberOfInputs: 0,
          numberOfOutputs: 1,
          outputChannelCount: [2],
          processorOptions: { sampleRate: rate },
        },
      );
      if (this.disposed) {
        node.port.postMessage({ type: "close" });
        node.disconnect();
        return "buffer";
      }
      node.connect(this.destination);
      node.port.onmessage = (event) => this._onWorkletMessage(event.data);
      node.onprocessorerror = () => {
        if (!this.disposed) this._fallbackToBuffer("AudioWorklet processor error");
      };
      this.workletNode = node;
      this.workletReady = true;
      this.backend = "worklet";
      this.outputSampleRate = rate;

      node.port.postMessage({
        type: "reset",
        generation: this.generation,
        primeFrames: Math.round(rate * 0.04),
      });
      node.port.postMessage({ type: "playing", playing: this.playing });

      const queued = this.workletPending.splice(0);
      for (const item of queued) {
        if (item.generation !== this.generation) continue;
        if (item.kind === "pcm") {
          this._postWorkletPcm(item.left, item.right);
        } else if (item.kind === "silence") {
          node.port.postMessage({
            type: "silence",
            generation: this.generation,
            frames: item.frames,
          });
        } else if (item.kind === "eof") {
          node.port.postMessage({ type: "eof", generation: this.generation });
        }
      }
      return "worklet";
    } catch (error) {
      if (!this.disposed) {
        this._fallbackToBuffer(`AudioWorklet unavailable: ${error}`);
      }
      return "buffer";
    }
  }

  _fallbackToBuffer(reason) {
    if (this.workletNode) {
      try {
        this.workletNode.port.postMessage({ type: "close" });
      } catch {}
      try {
        this.workletNode.disconnect();
      } catch {}
      this.workletNode = null;
    }
    this.workletReady = false;
    this.workletClock = null;
    this.backend = "buffer";
    this.onLog(`Audio falling back to continuous BufferSource sink (${reason})`);

    const queued = this.workletPending.splice(0);
    for (const item of queued) {
      if (item.generation !== this.generation) continue;
      if (item.kind === "pcm") {
        this._bufferPush(item.left, item.right);
      } else if (item.kind === "silence") {
        this._bufferInsertGap(item.frames);
      } else if (item.kind === "eof") {
        this._bufferFlush(true);
      }
    }
  }

  _onWorkletMessage(msg) {
    if (!msg || msg.type !== "clock") return;
    if (msg.generation !== this.generation) return;
    this.workletClock = msg;
  }

  _postWorkletPcm(left, right) {
    if (!this.workletNode || !left.length) return;
    // Ensure transferable buffers have exact bounds and are distinct buffers.
    const lBuf =
      left.byteOffset === 0 && left.buffer.byteLength === left.length * 4
        ? left
        : left.slice();
    const rBuf =
      right.byteOffset === 0 &&
      right.buffer.byteLength === right.length * 4 &&
      right.buffer !== lBuf.buffer
        ? right
        : right.slice();
    this.workletNode.port.postMessage(
      {
        type: "push",
        generation: this.generation,
        left: lBuf,
        right: rBuf,
      },
      [lBuf.buffer, rBuf.buffer],
    );
  }

  setPlaying(playing) {
    const next = Boolean(playing);
    this.playing = next;
    if (this.workletNode) {
      this.workletNode.port.postMessage({ type: "playing", playing: next });
    }
  }

  reset(seconds, rate, generation) {
    this._clearFlushTimer();
    for (const source of this.sources) {
      try {
        source.stop();
      } catch {}
      try {
        source.disconnect();
      } catch {}
    }
    this.sources.clear();

    this.generation = generation;
    this.rate = rate || 1;
    this.mediaAnchor = seconds;
    // Startup cushion scales mildly with playback rate so decoder/stretcher
    // warm-up latency never starves initial blocks at up to 4x speed.
    this.audioAnchor =
      (this.context.currentTime || 0) +
      0.1 +
      0.05 * Math.max(0, Math.min(this.rate, 4) - 1);
    this.audioBufferedUntil = seconds;
    this.hasAudio = false;
    this.streamMediaTime = null;
    this.inHole = false;
    this.eof = false;
    this.resampler.reset();

    this.baseContextTime = null;
    this.scheduledFrames = 0;
    this.pendingL.length = 0;
    this.pendingR.length = 0;
    this.pendingFrames = 0;
    this.needsFadeIn = true;

    this.workletClock = null;
    this.workletPending.length = 0;
    if (this.workletNode) {
      const targetRate = this.context.sampleRate || this.outputSampleRate;
      this.workletNode.port.postMessage({
        type: "reset",
        generation: this.generation,
        primeFrames: Math.round(targetRate * 0.04),
      });
    }
  }

  push({ timestamp, sampleRate, planes, mediaDuration, mediaEnd }) {
    if (this.disposed) return;
    const stretched = Number.isFinite(mediaDuration);
    if (stretched) {
      this.audioBufferedUntil = Math.max(
        this.audioBufferedUntil,
        Number.isFinite(mediaEnd) ? mediaEnd : timestamp + mediaDuration,
      );
    }
    if (!planes?.length || !planes[0]?.length) return;

    if (this.inHole) {
      // Silence already covers part of the hole. Line the samples up with it
      // exactly: pad what is left, or drop what arrived too late to be heard.
      const total = planes[0].length;
      const seconds = stretched ? mediaDuration : total / sampleRate;
      const skip = Math.ceil(((this.streamMediaTime - timestamp) / seconds) * total - 1e-6);
      if (skip >= total) return;
      if (skip > 0) {
        planes = planes.map((plane) => plane.subarray(skip));
        timestamp += (skip / total) * seconds;
        if (stretched) mediaDuration -= (skip / total) * seconds;
      }
      this.fillHole(timestamp);
      this.inHole = false;
    }

    const inputFrames = planes[0].length;
    const targetRate = this.context.sampleRate || sampleRate || 48000;
    this.outputSampleRate = targetRate;
    const effectiveRate = stretched ? 1 : this.rate;
    const effectiveSrcRate = sampleRate * effectiveRate;
    const chunkMediaDuration = stretched
      ? mediaDuration
      : inputFrames / sampleRate;

    if (!this.hasAudio) {
      this.hasAudio = true;
      this.streamMediaTime = timestamp;
      this._initStreamOrigin(timestamp);
    } else if (!stretched && this.streamMediaTime != null) {
      const gap = timestamp - this.streamMediaTime;
      if (gap >= CONTAINER_GAP_THRESHOLD) {
        // Real container silence gap (not 1 ms MKV timestamp jitter): flush
        // previous continuous audio with a smooth fade-out, advance by the
        // exact gap duration, and fade back in cleanly.
        this._handleContainerGap(gap);
        this.streamMediaTime = timestamp;
      } else if (gap <= -CONTAINER_GAP_THRESHOLD) {
        // Duplicate/stale overlapping packet; drop rather than overlaying.
        return;
      }
    }

    const stereo = normalizeChannels(planes);
    this.resampler.configure(effectiveSrcRate, targetRate);
    const [outL, outR] = this.resampler.process(stereo);
    this.streamMediaTime = (this.streamMediaTime ?? timestamp) + chunkMediaDuration;

    if (!stretched) {
      this.audioBufferedUntil = Math.max(
        this.audioBufferedUntil,
        this.streamMediaTime,
      );
    }

    if (outL.length > 0) {
      this._emitPcm(outL, outR);
    }
  }

  // The track has no audio before `until`. Queue silence up to there so the
  // clock, which counts samples, keeps following the video.
  fillHole(until) {
    if (this.disposed || this.eof) return;
    if (!this.hasAudio) {
      this.hasAudio = true;
      this.streamMediaTime = this.mediaAnchor;
      this._initStreamOrigin(this.mediaAnchor);
    }
    const gap = until - this.streamMediaTime;
    if (gap <= 0) return;
    this.inHole = true;
    this._handleContainerGap(gap);
    this.streamMediaTime = until;
    this.audioBufferedUntil = Math.max(this.audioBufferedUntil, until);
  }

  _initStreamOrigin(timestamp) {
    const leadMedia = timestamp - this.mediaAnchor;
    if (this.backend === "buffer") {
      let start = this.audioAnchor + leadMedia / this.rate;
      const now = this.context.currentTime || 0;
      if (start < now) {
        const shift = now + 0.02 - start;
        this.audioAnchor += shift;
        start += shift;
      }
      this.baseContextTime = start;
      this.scheduledFrames = 0;
      this.needsFadeIn = true;
    } else if (leadMedia >= 0.05) {
      // Leading silence before first audio packet on sparse tracks.
      const gapSec = Math.min(leadMedia / this.rate, MAX_SILENCE_GAP_SECONDS);
      const silenceFrames = Math.round(gapSec * this.outputSampleRate);
      if (silenceFrames > 0) this._emitSilence(silenceFrames);
    }
  }

  _handleContainerGap(mediaGapSeconds) {
    const [tailL, tailR] = this.resampler.flush();
    const fadeFrames = Math.max(16, Math.round(this.outputSampleRate * 0.003));
    if (tailL.length > 0) {
      applyFadeOut(tailL, tailR, fadeFrames);
      this._emitPcm(tailL, tailR);
    }
    const wallGap = Math.min(
      mediaGapSeconds / this.rate,
      MAX_SILENCE_GAP_SECONDS,
    );
    const silenceFrames = Math.round(wallGap * this.outputSampleRate);
    if (silenceFrames > 0) {
      this._emitSilence(silenceFrames);
    }
    this.needsFadeIn = true;
  }

  _emitPcm(left, right) {
    if (this.backend === "worklet") {
      this._postWorkletPcm(left, right);
    } else if (this.backend === "worklet-pending") {
      this.workletPending.push({
        kind: "pcm",
        generation: this.generation,
        left,
        right,
      });
    } else {
      this._bufferPush(left, right);
    }
  }

  _emitSilence(frames) {
    if (this.backend === "worklet") {
      this.workletNode?.port.postMessage({
        type: "silence",
        generation: this.generation,
        frames,
      });
    } else if (this.backend === "worklet-pending") {
      this.workletPending.push({
        kind: "silence",
        generation: this.generation,
        frames,
      });
    } else {
      this._bufferInsertGap(frames);
    }
  }

  markEof() {
    if (this.disposed || this.eof) return;
    this.eof = true;
    const [tailL, tailR] = this.resampler.flush();
    if (tailL.length > 0) {
      this._emitPcm(tailL, tailR);
    }
    if (this.backend === "worklet") {
      this.workletNode?.port.postMessage({
        type: "eof",
        generation: this.generation,
      });
    } else if (this.backend === "worklet-pending") {
      this.workletPending.push({
        kind: "eof",
        generation: this.generation,
      });
    } else {
      this._bufferFlush(true);
    }
  }

  // --- Continuous BufferSource fallback (Non-Secure HTTP / no AudioWorklet) ---

  _bufferPush(left, right) {
    this.pendingL.push(left);
    this.pendingR.push(right);
    this.pendingFrames += left.length;
    this._bufferFlush(false);
  }

  _bufferInsertGap(frames) {
    this._bufferFlush(true, true);
    if (this.baseContextTime == null) {
      this.baseContextTime = Math.max(
        this.context.currentTime || 0,
        this.audioAnchor,
      );
      this.scheduledFrames = 0;
    }
    this.scheduledFrames += frames;
    this.needsFadeIn = true;
  }

  _bufferLead() {
    if (this.baseContextTime == null || this.scheduledFrames <= 0) return 0;
    const queuedDuration = this.scheduledFrames / this.outputSampleRate;
    const end = this.baseContextTime + queuedDuration;
    const untilEnd = end - (this.context.currentTime || 0);
    if (untilEnd <= 0) return 0;
    return Math.min(queuedDuration, untilEnd);
  }

  _clearFlushTimer() {
    if (this.flushTimer != null) {
      clearTimeout(this.flushTimer);
      this.flushTimer = null;
    }
  }

  _scheduleFlushTimer() {
    this._clearFlushTimer();
    if (this.pendingFrames <= 0 || this.disposed) return;
    const lead = this._bufferLead();
    const delayMs = Math.max(10, Math.round((lead - 0.06) * 1000));
    this.flushTimer = setTimeout(() => {
      this.flushTimer = null;
      if (!this.disposed && this.backend === "buffer" && this.pendingFrames > 0) {
        this._bufferFlush(true);
      }
    }, delayMs);
    this.flushTimer.unref?.();
  }

  _takePending(count) {
    const left = new Float32Array(count);
    const right = new Float32Array(count);
    let offset = 0;
    while (offset < count && this.pendingL.length > 0) {
      const chunkL = this.pendingL[0];
      const chunkR = this.pendingR[0];
      const need = count - offset;
      if (chunkL.length <= need) {
        left.set(chunkL, offset);
        right.set(chunkR, offset);
        offset += chunkL.length;
        this.pendingL.shift();
        this.pendingR.shift();
      } else {
        left.set(chunkL.subarray(0, need), offset);
        right.set(chunkR.subarray(0, need), offset);
        this.pendingL[0] = chunkL.subarray(need);
        this.pendingR[0] = chunkR.subarray(need);
        offset += need;
      }
    }
    this.pendingFrames -= count;
    return [left, right];
  }

  _bufferFlush(force, fadeOutTail = false) {
    this._clearFlushTimer();
    if (this.pendingFrames <= 0) return;

    // Emit full 4096-frame (32 render quantum) blocks in steady state.
    while (this.pendingFrames >= BUFFER_CHUNK_FRAMES) {
      const [l, r] = this._takePending(BUFFER_CHUNK_FRAMES);
      this._scheduleBufferBlock(
        l,
        r,
        fadeOutTail && this.pendingFrames === 0,
      );
    }

    // Flush immediately on EOF, forced flush, or when queued audio lead is low
    // (startup / post-underrun) so latency stays tight and playback never stalls.
    if (
      this.pendingFrames > 0 &&
      (force || this._bufferLead() < BUFFER_LOW_LEAD_SECONDS)
    ) {
      const [l, r] = this._takePending(this.pendingFrames);
      this._scheduleBufferBlock(l, r, fadeOutTail);
    } else if (this.pendingFrames > 0) {
      this._scheduleFlushTimer();
    }
  }

  _scheduleBufferBlock(left, right, fadeOutTail = false) {
    const frames = left.length;
    if (frames === 0) return;
    const rate = this.outputSampleRate;
    const now = this.context.currentTime || 0;

    if (this.baseContextTime == null) {
      this.baseContextTime = Math.max(now, this.audioAnchor);
      this.scheduledFrames = 0;
    }

    let start = this.baseContextTime + this.scheduledFrames / rate;
    if (start < now) {
      // Underrun recovery: restart immediately at `now` with a short fade-in
      // and shift both baseContextTime and audioAnchor together so the media
      // clock stays locked to heard audio instead of drifting ahead.
      const shift = now - start;
      this.baseContextTime += shift;
      this.audioAnchor += shift;
      start = now;
      this.needsFadeIn = true;
    }

    const fadeFrames = Math.max(16, Math.round(rate * 0.003));
    if (this.needsFadeIn) {
      applyFadeIn(left, right, fadeFrames);
      this.needsFadeIn = false;
    }
    if (fadeOutTail) {
      applyFadeOut(left, right, fadeFrames);
    }

    const buffer = this.context.createBuffer(2, frames, rate);
    buffer.copyToChannel(left, 0);
    buffer.copyToChannel(right, 1);

    const source = this.context.createBufferSource();
    source.buffer = buffer;
    source.playbackRate.value = 1;
    source.connect(this.destination);

    this.sources.add(source);
    source.onended = () => {
      this.sources.delete(source);
      try {
        source.disconnect();
      } catch {}
    };
    source.start(start);
    this.scheduledFrames += frames;
  }

  // --- Playback clock (synchronized across Worklet, BufferSource, and video-only) ---

  getCurrentTime({ hasInfo = false, hasAudioTrack, videoBufferedUntil, duration }) {
    let clock = this.context.currentTime || 0;
    const stamp = this.context.getOutputTimestamp?.();
    if (stamp?.contextTime > 0 && stamp.performanceTime > 0) {
      clock = Math.min(
        clock,
        stamp.contextTime +
          Math.max(0, performance.now() - stamp.performanceTime) / 1000,
      );
    }

    let time;
    if (this.backend === "worklet" && hasAudioTrack) {
      const wc = this.workletClock;
      if (!wc) {
        if (!this.hasAudio && clock > this.audioAnchor + 0.5) {
          time = Math.max(
            this.mediaAnchor,
            this.mediaAnchor + (clock - this.audioAnchor) * this.rate,
          );
        } else {
          time = this.mediaAnchor;
        }
      } else {
        const playedSec = wc.playedFrames / this.outputSampleRate;
        if (wc.eofDrained) {
          time =
            this.mediaAnchor +
            (playedSec + Math.max(0, clock - wc.contextTime)) * this.rate;
        } else if (wc.active) {
          const delta = Math.max(-0.15, Math.min(0.05, clock - wc.contextTime));
          time =
            this.mediaAnchor + Math.max(0, playedSec + delta) * this.rate;
        } else {
          time = this.mediaAnchor + playedSec * this.rate;
        }
      }
    } else {
      time = Math.max(
        this.mediaAnchor,
        this.mediaAnchor + (clock - this.audioAnchor) * this.rate,
      );
    }

    if (hasInfo) {
      time = Math.min(
        time,
        Math.max(
          this.audioBufferedUntil,
          videoBufferedUntil || this.mediaAnchor,
        ),
      );
    }
    if (duration > 0) time = Math.min(time, duration);
    return Math.max(this.mediaAnchor, time);
  }

  // Media time the device will have consumed by its next callback. This runs
  // ahead of the audible position in getCurrentTime by the output latency.
  get consumedUntil() {
    const now = this.context.currentTime || 0;
    let seconds = Math.min(0.2, this.context.baseLatency || 0);
    if (this.backend === "buffer") {
      seconds += Math.max(0, now - this.audioAnchor);
    } else if (this.workletClock) {
      const { playedFrames, active, contextTime } = this.workletClock;
      seconds += playedFrames / this.outputSampleRate;
      if (active) seconds += Math.max(0, Math.min(0.05, now - contextTime));
    }
    return this.mediaAnchor + seconds * this.rate;
  }

  destroy() {
    if (this.disposed) return;
    this.disposed = true;
    this._clearFlushTimer();
    for (const source of this.sources) {
      try {
        source.stop();
      } catch {}
      try {
        source.disconnect();
      } catch {}
    }
    this.sources.clear();
    if (this.workletNode) {
      try {
        this.workletNode.port.postMessage({ type: "close" });
      } catch {}
      try {
        this.workletNode.disconnect();
      } catch {}
      this.workletNode.port.onmessage = null;
      this.workletNode = null;
    }
    this.workletPending.length = 0;
    this.pendingL.length = 0;
    this.pendingR.length = 0;
    this.pendingFrames = 0;
    this.resampler.reset();
  }
}
