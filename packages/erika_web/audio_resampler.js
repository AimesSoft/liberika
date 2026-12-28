// Continuous-state stereo channel normalization and polyphase windowed-sinc
// resampler. Shared by both the AudioWorklet primary path and the
// AudioBufferSourceNode fallback path so neither ever resets a browser
// resampler at packet boundaries.

const PHASES = 128;
const MAX_HALF_TAPS = 32;
const MIN_HALF_TAPS = 8;
const SQRT1_2 = Math.SQRT1_2;
const kernelCache = new Map();

function sanitizeSample(value) {
  if (!Number.isFinite(value)) return 0;
  if (value > 1) return 1;
  if (value < -1) return -1;
  return value;
}

/**
 * Normalizes arbitrary planar channel layouts (mono, stereo, 3.0, quad, 5.0,
 * 5.1, 7.1, etc.) to clipping-safe stereo planar Float32Arrays.
 * Always returns newly owned buffers when downmixing/upmixing or sanitizing
 * non-finite values; for clean stereo input it returns freshly owned copies
 * when `clone` is true or reuses the input planes otherwise.
 */
export function normalizeChannels(planes, { clone = false } = {}) {
  const chCount = planes?.length || 0;
  if (chCount === 0) return [new Float32Array(0), new Float32Array(0)];
  const frames = planes[0].length;
  if (frames === 0) return [new Float32Array(0), new Float32Array(0)];

  if (chCount === 1) {
    const src = planes[0];
    const left = new Float32Array(frames);
    const right = new Float32Array(frames);
    for (let i = 0; i < frames; i++) {
      const s = sanitizeSample(src[i]);
      left[i] = s;
      right[i] = s;
    }
    return [left, right];
  }

  if (chCount === 2) {
    const srcL = planes[0];
    const srcR = planes[1];
    let dirty = clone;
    if (!dirty) {
      for (let i = 0; i < frames; i++) {
        if (!Number.isFinite(srcL[i]) || !Number.isFinite(srcR[i])) {
          dirty = true;
          break;
        }
      }
    }
    if (!dirty) return [srcL, srcR];
    const left = new Float32Array(frames);
    const right = new Float32Array(frames);
    for (let i = 0; i < frames; i++) {
      left[i] = Number.isFinite(srcL[i]) ? srcL[i] : 0;
      right[i] = Number.isFinite(srcR[i]) ? srcR[i] : 0;
    }
    return [left, right];
  }

  const left = new Float32Array(frames);
  const right = new Float32Array(frames);

  if (chCount === 3) {
    // FL, FR, FC
    const [fl, fr, fc] = planes;
    const norm = 1 / (1 + SQRT1_2);
    for (let i = 0; i < frames; i++) {
      const c = fc[i] * SQRT1_2;
      left[i] = sanitizeSample((fl[i] + c) * norm);
      right[i] = sanitizeSample((fr[i] + c) * norm);
    }
    return [left, right];
  }

  if (chCount === 4) {
    // FL, FR, BL, BR
    const [fl, fr, bl, br] = planes;
    const norm = 1 / (1 + SQRT1_2);
    for (let i = 0; i < frames; i++) {
      left[i] = sanitizeSample((fl[i] + bl[i] * SQRT1_2) * norm);
      right[i] = sanitizeSample((fr[i] + br[i] * SQRT1_2) * norm);
    }
    return [left, right];
  }

  if (chCount === 5) {
    // FL, FR, FC, BL, BR
    const [fl, fr, fc, bl, br] = planes;
    const norm = 0.5;
    for (let i = 0; i < frames; i++) {
      const c = fc[i] * SQRT1_2;
      left[i] = sanitizeSample((fl[i] + c + bl[i] * SQRT1_2) * norm);
      right[i] = sanitizeSample((fr[i] + c + br[i] * SQRT1_2) * norm);
    }
    return [left, right];
  }

  if (chCount === 6) {
    // 5.1: FL, FR, FC, LFE, BL/SL, BR/SR (ITU-R BS.775 omits LFE in stereo fold)
    const [fl, fr, fc, , bl, br] = planes;
    const norm = 0.5;
    for (let i = 0; i < frames; i++) {
      const c = fc[i] * SQRT1_2;
      left[i] = sanitizeSample((fl[i] + c + bl[i] * SQRT1_2) * norm);
      right[i] = sanitizeSample((fr[i] + c + br[i] * SQRT1_2) * norm);
    }
    return [left, right];
  }

  if (chCount === 7 || chCount === 8) {
    // 6.1 / 7.1: FL, FR, FC, LFE, BL, BR, SL, [SR]
    const fl = planes[0];
    const fr = planes[1];
    const fc = planes[2];
    const bl = planes[4];
    const br = planes[5];
    const sl = planes[6];
    const sr = planes[7] ?? planes[6];
    const norm = 0.45;
    for (let i = 0; i < frames; i++) {
      const c = fc[i] * SQRT1_2;
      left[i] = sanitizeSample(
        (fl[i] + c + (bl[i] + sl[i]) * SQRT1_2) * norm,
      );
      right[i] = sanitizeSample(
        (fr[i] + c + (br[i] + sr[i]) * SQRT1_2) * norm,
      );
    }
    return [left, right];
  }

  // Generic N-channel fold.
  const leftCount = Math.ceil(chCount / 2);
  const rightCount = Math.floor(chCount / 2) || 1;
  for (let i = 0; i < frames; i++) {
    let l = 0;
    let r = 0;
    for (let ch = 0; ch < chCount; ch++) {
      if ((ch & 1) === 0) l += planes[ch][i];
      else r += planes[ch][i];
    }
    left[i] = sanitizeSample(l / leftCount);
    right[i] = sanitizeSample(r / rightCount);
  }
  return [left, right];
}

function getKernel(srcRate, dstRate) {
  const step = srcRate / dstRate;
  const downsampling = step > 1;
  const cutoff = downsampling ? 0.92 / step : 0.96;
  const halfTaps = Math.min(
    MAX_HALF_TAPS,
    Math.max(MIN_HALF_TAPS, Math.ceil(MIN_HALF_TAPS * (downsampling ? step : 1))),
  );
  const key = `${halfTaps}:${Math.round(cutoff * 1e6)}`;
  const cached = kernelCache.get(key);
  if (cached) return cached;

  const taps = halfTaps * 2;
  const table = new Float32Array((PHASES + 1) * taps);
  const twoPi = 2 * Math.PI;
  const fourPi = 4 * Math.PI;
  const invSpan = 1 / (2 * halfTaps);

  for (let p = 0; p <= PHASES; p++) {
    const frac = p / PHASES;
    const base = p * taps;
    let sum = 0;
    for (let k = 0; k < taps; k++) {
      const x = k - (halfTaps - 1) - frac;
      const u = (x + halfTaps) * invSpan;
      let weight = 0;
      if (u > 0 && u < 1) {
        const sinc =
          Math.abs(x) < 1e-9
            ? cutoff
            : Math.sin(Math.PI * cutoff * x) / (Math.PI * x);
        const win =
          0.42 - 0.5 * Math.cos(twoPi * u) + 0.08 * Math.cos(fourPi * u);
        weight = sinc * win;
      }
      table[base + k] = weight;
      sum += weight;
    }
    if (sum !== 0) {
      const invSum = 1 / sum;
      for (let k = 0; k < taps; k++) table[base + k] *= invSum;
    }
  }

  const kernel = { halfTaps, taps, table };
  if (kernelCache.size > 32) kernelCache.clear();
  kernelCache.set(key, kernel);
  return kernel;
}

/**
 * Stateful stereo polyphase Blackman-windowed sinc resampler.
 * Preserves filter history and double-precision fractional sample position
 * across arbitrarily sized input chunks. Exact 1:1 rates bypass filtering.
 */
export class ContinuousResampler {
  constructor() {
    this.srcRate = 0;
    this.dstRate = 0;
    this.step = 1;
    this.passthrough = true;
    this.kernel = null;
    this.tailL = new Float32Array(0);
    this.tailR = new Float32Array(0);
    this.tailLen = 0;
    this.pos = 0;
    this.hasProcessed = false;
    this.workL = new Float32Array(0);
    this.workR = new Float32Array(0);
  }

  configure(srcRate, dstRate) {
    if (!(srcRate > 0) || !(dstRate > 0))
      throw new Error(`Invalid sample rates: ${srcRate} -> ${dstRate}`);
    if (
      Math.abs(this.srcRate - srcRate) < 1e-6 &&
      Math.abs(this.dstRate - dstRate) < 1e-6
    ) {
      return;
    }
    this.srcRate = srcRate;
    this.dstRate = dstRate;
    this.step = srcRate / dstRate;
    this.passthrough = Math.abs(srcRate - dstRate) < 1e-6;
    if (this.passthrough) {
      this.kernel = null;
      this.tailLen = 0;
      this.pos = 0;
      this.hasProcessed = false;
      return;
    }
    this.kernel = getKernel(srcRate, dstRate);
    this.resetState();
  }

  resetState() {
    this.hasProcessed = false;
    if (this.passthrough || !this.kernel) {
      this.tailLen = 0;
      this.pos = 0;
      return;
    }
    const { halfTaps, taps } = this.kernel;
    if (this.tailL.length < taps) {
      this.tailL = new Float32Array(taps);
      this.tailR = new Float32Array(taps);
    }
    this.tailL.fill(0);
    this.tailR.fill(0);
    this.tailLen = halfTaps - 1;
    this.pos = halfTaps - 1;
  }

  reset() {
    this.srcRate = 0;
    this.dstRate = 0;
    this.step = 1;
    this.passthrough = true;
    this.kernel = null;
    this.tailLen = 0;
    this.pos = 0;
    this.hasProcessed = false;
  }

  process(stereo) {
    const inL = stereo[0];
    const inR = stereo[1];
    const inputLen = inL.length;
    if (inputLen === 0) return [new Float32Array(0), new Float32Array(0)];

    if (this.passthrough) {
      this.hasProcessed = true;
      const outL =
        inL.byteOffset === 0 && inL.buffer.byteLength === inputLen * 4
          ? inL
          : inL.slice();
      const outR =
        inR.byteOffset === 0 && inR.buffer.byteLength === inputLen * 4
          ? inR
          : inR.slice();
      return [outL, outR];
    }

    const { halfTaps, taps, table } = this.kernel;
    const totalLen = this.tailLen + inputLen;
    if (this.workL.length < totalLen) {
      const cap = Math.max(totalLen, this.workL.length * 2 || 2048);
      this.workL = new Float32Array(cap);
      this.workR = new Float32Array(cap);
    }
    if (this.tailLen > 0) {
      this.workL.set(this.tailL.subarray(0, this.tailLen), 0);
      this.workR.set(this.tailR.subarray(0, this.tailLen), 0);
    }
    this.workL.set(inL, this.tailLen);
    this.workR.set(inR, this.tailLen);

    const limit = totalLen - halfTaps;
    const estimated =
      limit > this.pos ? Math.ceil((limit - this.pos) / this.step) + 2 : 0;
    if (estimated <= 0) {
      if (this.tailL.length < totalLen) {
        this.tailL = new Float32Array(totalLen);
        this.tailR = new Float32Array(totalLen);
      }
      this.tailL.set(this.workL.subarray(0, totalLen), 0);
      this.tailR.set(this.workR.subarray(0, totalLen), 0);
      this.tailLen = totalLen;
      this.hasProcessed = true;
      return [new Float32Array(0), new Float32Array(0)];
    }

    const outL = new Float32Array(estimated);
    const outR = new Float32Array(estimated);
    const workL = this.workL;
    const workR = this.workR;
    const step = this.step;
    let pos = this.pos;
    let outCount = 0;

    while (Math.floor(pos) < limit) {
      const base = Math.floor(pos);
      const frac = pos - base;
      const pScaled = frac * PHASES;
      let pIdx = Math.floor(pScaled);
      let pAlpha = pScaled - pIdx;
      if (pIdx >= PHASES) {
        pIdx = PHASES - 1;
        pAlpha = 1;
      }
      const oneMinus = 1 - pAlpha;
      const off0 = pIdx * taps;
      const off1 = off0 + taps;
      const i0 = base - (halfTaps - 1);
      let sumL = 0;
      let sumR = 0;
      for (let k = 0; k < taps; k++) {
        const w = table[off0 + k] * oneMinus + table[off1 + k] * pAlpha;
        sumL += workL[i0 + k] * w;
        sumR += workR[i0 + k] * w;
      }
      outL[outCount] = sumL;
      outR[outCount] = sumR;
      outCount++;
      pos += step;
    }

    const keepStart = Math.max(0, Math.floor(pos) - (halfTaps - 1));
    const newTailLen = totalLen - keepStart;
    if (this.tailL.length < newTailLen) {
      this.tailL = new Float32Array(newTailLen);
      this.tailR = new Float32Array(newTailLen);
    }
    this.tailL.set(workL.subarray(keepStart, totalLen), 0);
    this.tailR.set(workR.subarray(keepStart, totalLen), 0);
    this.tailLen = newTailLen;
    this.pos = pos - keepStart;
    this.hasProcessed = true;

    if (outCount === outL.length) return [outL, outR];
    return [outL.slice(0, outCount), outR.slice(0, outCount)];
  }

  flush() {
    if (this.passthrough || !this.kernel || !this.hasProcessed) {
      this.resetState();
      return [new Float32Array(0), new Float32Array(0)];
    }
    const pad = new Float32Array(this.kernel.halfTaps);
    const tail = this.process([pad, pad]);
    this.resetState();
    return tail;
  }
}
