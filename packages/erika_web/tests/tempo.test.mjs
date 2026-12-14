// Tempo (pitch-preserving rate) regression test against the built
// media.wasm. Feeds a 440 Hz sine through the streaming SoundTouch bridge
// in small AudioData-sized chunks, mirroring worker.js, and asserts the
// output keeps the pitch while its duration scales by 1/tempo.
// Requires a packaged build: cargo run -p xtask -- web build
import test from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";

globalThis.self ??= globalThis;
const { default: createMedia } = await import("../../../target/web/media.js");
const wasmBinary = await readFile(
  new URL("../../../target/web/media.wasm", import.meta.url),
);
const media = await createMedia({ wasmBinary });

const SR = 48000,
  CH = 2,
  FREQ = 440,
  CHUNK = 1024;

function stretch(tempo, seconds = 1, freqs = [FREQ, FREQ]) {
  const st = media._erika_tempo_create(SR, CH);
  assert.ok(st, "tempo processor creation failed");
  media._erika_tempo_set_tempo(st, tempo);
  const frames = SR * seconds;
  const totalOut = [];
  let peak = 0;
  const drain = () => {
    const capacity = 16384;
    const ptr = media._malloc(capacity * CH * 4);
    try {
      for (;;) {
        const n = media._erika_tempo_receive(st, ptr, capacity);
        if (n <= 0) break;
        const view = new Float32Array(media.HEAPF32.buffer, ptr, n * CH);
        for (let i = 0; i < n * CH; i++) {
          totalOut.push(view[i]);
          peak = Math.max(peak, Math.abs(view[i]));
        }
      }
    } finally {
      media._free(ptr);
    }
  };
  for (let base = 0; base < frames; base += CHUNK) {
    const count = Math.min(CHUNK, frames - base);
    const input = new Float32Array(count * CH);
    for (let i = 0; i < count; i++) {
      input[i * CH] = Math.sin((2 * Math.PI * freqs[0] * (base + i)) / SR);
      input[i * CH + 1] = Math.sin((2 * Math.PI * freqs[1] * (base + i)) / SR);
    }
    const ptr = media._malloc(input.byteLength);
    try {
      media.HEAPF32.set(input, ptr >> 2);
      media._erika_tempo_put(st, ptr, count);
    } finally {
      media._free(ptr);
    }
    drain();
  }
  media._erika_tempo_flush(st);
  drain();
  media._erika_tempo_destroy(st);
  const outFrames = totalOut.length / CH;
  const freqOf = (ch) => {
    let crossings = 0;
    for (let i = 1; i < outFrames; i++)
      if ((totalOut[i * CH + ch] >= 0) !== (totalOut[(i - 1) * CH + ch] >= 0))
        crossings++;
    return crossings / 2 / (outFrames / SR);
  };
  let maxDelta = 0;
  for (let i = 1; i < outFrames; i++)
    maxDelta = Math.max(maxDelta, Math.abs(totalOut[i * CH] - totalOut[(i - 1) * CH]));
  return {
    ratio: outFrames / frames,
    freq: freqOf(0),
    freqR: freqOf(1),
    peak,
    maxDelta,
  };
}

test("tempo bridge is exported from media.wasm", () => {
  for (const name of [
    "_erika_tempo_create",
    "_erika_tempo_set_tempo",
    "_erika_tempo_put",
    "_erika_tempo_receive",
    "_erika_tempo_flush",
    "_erika_tempo_destroy",
  ])
    assert.equal(typeof media[name], "function", name);
});

test("tempo 2.0 keeps 440 Hz pitch and halves duration", () => {
  const { ratio, freq, peak } = stretch(2.0);
  assert.ok(Math.abs(freq - FREQ) < 15, `freq ${freq}`);
  assert.ok(Math.abs(ratio - 0.5) < 0.06, `ratio ${ratio}`);
  assert.ok(peak > 0.5, `peak ${peak}`);
});

test("tempo 0.5 keeps 440 Hz pitch and doubles duration", () => {
  const { ratio, freq, peak } = stretch(0.5);
  assert.ok(Math.abs(freq - FREQ) < 15, `freq ${freq}`);
  assert.ok(Math.abs(ratio - 2) < 0.12, `ratio ${ratio}`);
  assert.ok(peak > 0.5, `peak ${peak}`);
});

test("stretched stream is sample-continuous (no internal clicks)", () => {
  const { maxDelta } = stretch(2.0);
  const bound = ((2 * Math.PI * FREQ) / SR) * 2;
  assert.ok(maxDelta < bound, `maxDelta ${maxDelta} bound ${bound}`);
});

test("distinct channels stay separated and pitched through tempo", () => {
  const { freq, freqR } = stretch(2.0, 1, [440, 880]);
  assert.ok(Math.abs(freq - 440) < 15, `L freq ${freq}`);
  assert.ok(Math.abs(freqR - 880) < 25, `R freq ${freqR}`);
});
