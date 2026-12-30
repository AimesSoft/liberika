// Self-contained AudioWorkletProcessor for sample-continuous stereo streaming.
// Keeps zero external imports so it loads cleanly via module URL, Vite asset
// bundling, or a cross-origin blob shim.

const BaseProcessor =
  typeof globalThis.AudioWorkletProcessor === "function"
    ? globalThis.AudioWorkletProcessor
    : class {
        constructor() {
          this.port = {
            onmessage: null,
            postMessage() {},
          };
        }
      };

const TELEMETRY_INTERVAL_QUANTA = 4;
const INITIAL_SECONDS = 4;
const MAX_SECONDS = 16;

export class LiberikaAudioProcessor extends BaseProcessor {
  constructor(options = {}) {
    super(options);
    const rate =
      options?.processorOptions?.sampleRate ||
      globalThis.sampleRate ||
      48000;
    this.rate = rate;
    this.capacity = Math.max(8192, Math.ceil(rate * INITIAL_SECONDS));
    this.maxCapacity = Math.max(this.capacity, Math.ceil(rate * MAX_SECONDS));
    this.bufL = new Float32Array(this.capacity);
    this.bufR = new Float32Array(this.capacity);
    this.readIndex = 0;
    this.writeIndex = 0;
    this.available = 0;

    this.generation = 0;
    this.playing = false;
    this.primed = false;
    this.inUnderrun = false;
    this.eof = false;
    this.closed = false;

    this.primeFrames = Math.max(256, Math.round(rate * 0.04));
    this.rebufferFrames = Math.max(512, Math.round(rate * 0.06));
    this.fadeSamples = Math.max(32, Math.round(rate * 0.004));
    this.decayFactor = Math.exp(-5 / this.fadeSamples);
    this.fadeInPos = 0;
    this.lastL = 0;
    this.lastR = 0;

    this.playedFrames = 0;
    this.underruns = 0;
    this.quantumCount = 0;
    this.lastReportedPlayed = -1;
    this.lastReportedActive = null;
    this.lastReportedDrained = null;
    this.lastReportedGen = -1;

    this.port.onmessage = (event) => this.handleMessage(event.data);
  }

  ensureCapacity(extraFrames) {
    const needed = this.available + extraFrames;
    if (needed <= this.capacity) return true;
    if (needed <= this.maxCapacity) {
      let nextCap = this.capacity * 2;
      while (nextCap < needed && nextCap < this.maxCapacity) nextCap *= 2;
      nextCap = Math.min(nextCap, this.maxCapacity);
      const nextL = new Float32Array(nextCap);
      const nextR = new Float32Array(nextCap);
      if (this.available > 0) {
        const first = Math.min(this.available, this.capacity - this.readIndex);
        nextL.set(this.bufL.subarray(this.readIndex, this.readIndex + first), 0);
        nextR.set(this.bufR.subarray(this.readIndex, this.readIndex + first), 0);
        const rem = this.available - first;
        if (rem > 0) {
          nextL.set(this.bufL.subarray(0, rem), first);
          nextR.set(this.bufR.subarray(0, rem), first);
        }
      }
      this.bufL = nextL;
      this.bufR = nextR;
      this.capacity = nextCap;
      this.readIndex = 0;
      this.writeIndex = this.available;
      return true;
    }
    // Extreme overflow safeguard: keep the newest audio without crashing.
    const drop = Math.min(this.available, needed - this.capacity);
    if (drop > 0) {
      this.readIndex = (this.readIndex + drop) % this.capacity;
      this.available -= drop;
    }
    return this.available + extraFrames <= this.capacity;
  }

  writeStereo(left, right) {
    const len = Math.min(left.length, right.length);
    if (len <= 0) return;
    if (!this.ensureCapacity(len)) {
      const keep = Math.min(len, this.capacity);
      const start = len - keep;
      left = left.subarray(start);
      right = right.subarray(start);
    }
    const count = left.length;
    const first = Math.min(count, this.capacity - this.writeIndex);
    this.bufL.set(left.subarray(0, first), this.writeIndex);
    this.bufR.set(right.subarray(0, first), this.writeIndex);
    const rem = count - first;
    if (rem > 0) {
      this.bufL.set(left.subarray(first), 0);
      this.bufR.set(right.subarray(first), 0);
    }
    this.writeIndex = (this.writeIndex + count) % this.capacity;
    this.available += count;
    this.updatePriming();
  }

  writeSilence(frames) {
    let remaining = Math.min(frames | 0, this.maxCapacity);
    if (remaining <= 0) return;
    this.ensureCapacity(remaining);
    remaining = Math.min(remaining, this.capacity - this.available);
    const first = Math.min(remaining, this.capacity - this.writeIndex);
    this.bufL.fill(0, this.writeIndex, this.writeIndex + first);
    this.bufR.fill(0, this.writeIndex, this.writeIndex + first);
    const rem = remaining - first;
    if (rem > 0) {
      this.bufL.fill(0, 0, rem);
      this.bufR.fill(0, 0, rem);
    }
    this.writeIndex = (this.writeIndex + remaining) % this.capacity;
    this.available += remaining;
    this.updatePriming();
  }

  updatePriming() {
    if (!this.primed) {
      if (this.available >= this.primeFrames || (this.eof && this.available > 0)) {
        this.primed = true;
        this.fadeInPos = 0;
      }
    } else if (this.inUnderrun) {
      if (
        this.available >= this.rebufferFrames ||
        (this.eof && this.available > 0)
      ) {
        this.inUnderrun = false;
        this.fadeInPos = 0;
      }
    }
  }

  handleMessage(msg) {
    if (!msg || typeof msg !== "object") return;
    switch (msg.type) {
      case "reset": {
        this.generation = msg.generation ?? this.generation + 1;
        this.readIndex = 0;
        this.writeIndex = 0;
        this.available = 0;
        this.primed = false;
        this.inUnderrun = false;
        this.eof = false;
        this.playedFrames = 0;
        this.underruns = 0;
        this.fadeInPos = 0;
        if (Number.isFinite(msg.primeFrames) && msg.primeFrames >= 0) {
          this.primeFrames = Math.round(msg.primeFrames);
        }
        this.lastReportedGen = -1;
        break;
      }
      case "playing": {
        const next = Boolean(msg.playing);
        if (next && !this.playing) this.fadeInPos = 0;
        this.playing = next;
        break;
      }
      case "push": {
        if (msg.generation !== this.generation) return;
        const left =
          msg.left instanceof Float32Array
            ? msg.left
            : new Float32Array(msg.left);
        const right =
          msg.right instanceof Float32Array
            ? msg.right
            : new Float32Array(msg.right);
        this.writeStereo(left, right);
        break;
      }
      case "silence": {
        if (msg.generation !== this.generation) return;
        this.writeSilence(msg.frames);
        break;
      }
      case "eof": {
        if (msg.generation !== this.generation) return;
        this.eof = true;
        this.updatePriming();
        break;
      }
      case "close": {
        this.closed = true;
        this.playing = false;
        this.available = 0;
        break;
      }
      default:
        break;
    }
  }

  decayTail(outL, outR, start, length) {
    let l = this.lastL;
    let r = this.lastR;
    const decay = this.decayFactor;
    if (Math.abs(l) <= 1e-6 && Math.abs(r) <= 1e-6) {
      this.lastL = 0;
      this.lastR = 0;
      if (outL) outL.fill(0, start, length);
      if (outR && outR !== outL) outR.fill(0, start, length);
      return;
    }
    for (let i = start; i < length; i++) {
      l *= decay;
      r *= decay;
      if (Math.abs(l) <= 1e-6) l = 0;
      if (Math.abs(r) <= 1e-6) r = 0;
      if (outR && outR !== outL) {
        if (outL) outL[i] = l;
        outR[i] = r;
      } else if (outL) {
        outL[i] = 0.5 * (l + r);
      }
    }
    this.lastL = l;
    this.lastR = r;
  }

  process(_inputs, outputs) {
    if (this.closed) return false;
    const output = outputs[0];
    if (!output || output.length === 0) return true;
    const outL = output[0];
    const outR = output.length > 1 ? output[1] : null;
    const frames = outL.length;
    const quantumStart =
      typeof globalThis.currentTime === "number" ? globalThis.currentTime : 0;

    let rendered = 0;
    let active = false;

    if (!this.playing || !this.primed || this.inUnderrun) {
      this.decayTail(outL, outR, 0, frames);
    } else if (this.available === 0) {
      this.decayTail(outL, outR, 0, frames);
      if (!this.eof) {
        this.inUnderrun = true;
        this.underruns++;
        this.fadeInPos = 0;
      }
    } else {
      const n = Math.min(frames, this.available);
      const cap = this.capacity;
      const bufL = this.bufL;
      const bufR = this.bufR;
      const fadeSamples = this.fadeSamples;
      const invFade = 1 / fadeSamples;
      let rIdx = this.readIndex;
      let fadePos = this.fadeInPos;
      let lastL = this.lastL;
      let lastR = this.lastR;

      for (let i = 0; i < n; i++) {
        let l = bufL[rIdx];
        let r = bufR[rIdx];
        rIdx++;
        if (rIdx === cap) rIdx = 0;
        if (fadePos < fadeSamples) {
          const g = fadePos * invFade;
          l *= g;
          r *= g;
          fadePos++;
        }
        lastL = l;
        lastR = r;
        if (outR) {
          outL[i] = l;
          outR[i] = r;
        } else {
          outL[i] = 0.5 * (l + r);
        }
      }

      this.readIndex = rIdx;
      this.available -= n;
      this.playedFrames += n;
      this.fadeInPos = fadePos;
      this.lastL = lastL;
      this.lastR = lastR;
      rendered = n;

      if (n < frames) {
        this.decayTail(outL, outR, n, frames);
        if (!this.eof) {
          this.inUnderrun = true;
          this.underruns++;
          this.fadeInPos = 0;
        }
      } else {
        active = true;
      }
    }

    // A seek past the last audio packet reaches EOF without any samples.
    const eofDrained = this.eof && this.available === 0;
    this.quantumCount++;
    const stateChanged =
      this.lastReportedGen !== this.generation ||
      this.lastReportedActive !== active ||
      this.lastReportedDrained !== eofDrained;
    if (
      stateChanged ||
      (this.quantumCount >= TELEMETRY_INTERVAL_QUANTA &&
        this.lastReportedPlayed !== this.playedFrames)
    ) {
      this.quantumCount = 0;
      this.lastReportedGen = this.generation;
      this.lastReportedPlayed = this.playedFrames;
      this.lastReportedActive = active;
      this.lastReportedDrained = eofDrained;
      this.port.postMessage({
        type: "clock",
        generation: this.generation,
        playedFrames: this.playedFrames,
        availableFrames: this.available,
        contextTime: quantumStart + rendered / this.rate,
        underruns: this.underruns,
        active,
        eofDrained,
      });
    }

    return true;
  }
}

if (
  typeof globalThis.registerProcessor === "function" &&
  !globalThis.__liberikaAudioRegistered
) {
  globalThis.__liberikaAudioRegistered = true;
  globalThis.registerProcessor(
    "liberika-audio-processor",
    LiberikaAudioProcessor,
  );
}
