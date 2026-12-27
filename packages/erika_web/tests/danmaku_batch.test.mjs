import test from "node:test";
import assert from "node:assert/strict";
import { DanmakuBatch, DANMAKU_INSTANCE_BYTES } from "../danmaku_batch.js";

const words = DANMAKU_INSTANCE_BYTES / Float32Array.BYTES_PER_ELEMENT;

function group(start, count, x = 0, y = 0, opacity = 0.5) {
  return [start, count, 0, 1, 0, opacity, 1, 0, 0, opacity, 0, 0, 0, 0.25, x, y];
}

function glyph(x, y, w = 8, h = 6) {
  return [x, y, w, h, 0.25, 0.75, 0.1, 0.1];
}

function plan(rows, groups) {
  return {
    glyphs: new Float32Array(rows.flat()),
    groups: new Float32Array(groups.flat()),
  };
}

test("each visible column belongs to one strip containing every covering glyph", () => {
  const batch = new DanmakuBatch();
  const width = 96, height = 32;
  let comparisons = 0;
  for (const count of [1, 4, 5, 8, 19, 47]) {
    for (const sx of [-8, -0.5, 0, 1.75, 11]) {
      for (const step of [0, 0.125, 3.75, 8, 16.25]) {
        for (const origin of [-148, -4.25, 3.75, 96, 202]) {
          const rows = Array.from({ length: count }, (_, i) =>
            glyph(origin + i * step, 5 + (i % 5), 8, 10),
          );
          const data = plan(rows, [group(0, count, sx, -2)]);
          const used = batch.build(data, width, height);
          const columns = new Array(width);
          for (let i = 0; i < used; i++) {
            const base = i * words;
            const [left, top, w, h] = batch.f32.subarray(base, base + 4);
            const first = batch.u32[base + 16];
            const end = first + batch.u32[base + 17];
            assert.ok(left >= 0 && w > 0 && left + w <= width);
            assert.ok(top >= 0 && h > 0 && top + h <= height);
            assert.ok(first < end && end <= count);
            for (let x = left; x < left + w; x++) {
              assert.equal(columns[x], undefined, "opacity must be applied only once");
              columns[x] = { first, end, top, bottom: top + h };
            }
          }
          // Independent reference. Test pixel centers of the fill and of
          // the translated shadow, including off-screen source rectangles.
          for (const [index, [x, y, w, h]] of rows.entries()) {
            for (const [dx, dy] of [[0, 0], [sx, -2]]) {
              for (let p = 0; p < width; p++) {
                if (p + 0.5 < x + dx || p + 0.5 > x + w + dx) continue;
                const strip = columns[p];
                assert.ok(strip && index >= strip.first && index < strip.end);
                assert.ok(strip.top <= y + dy && strip.bottom >= y + h + dy);
                comparisons++;
              }
            }
          }
        }
      }
    }
  }
  assert.ok(comparisons > 10000);
});

test("unordered borders keep their union, paint, and original glyph indices", () => {
  const batch = new DanmakuBatch();
  const rows = [
    glyph(-100, 3),
    glyph(0, 0, 80, 1), glyph(0, 20, 80, 1),
    glyph(0, 0, 1, 20), glyph(79, 0, 1, 20), glyph(3, 6),
    glyph(0, 40),
  ];
  const data = plan(rows, [group(0, 1), group(1, 5, -2, 3), group(6, 1, 0, 0, 0)]);
  assert.equal(batch.build(data, 90, 50), 2);
  assert.deepEqual([...batch.f32.slice(0, 15)], [
    0, 0, 80, 24, 0, 1, 0, 0.5, 1, 0, 0, 0.5, -2, 3, 0.5,
  ]);
  assert.deepEqual([...batch.u32.slice(16, 18)], [1, 5]);
  assert.deepEqual([...batch.u32.slice(words + 16, words + 18)], [6, 1]);
  assert.equal(batch.f32[words + 14], 0);

  const storage = batch.buffer;
  assert.equal(batch.build(plan([], []), 1, 1), 0);
  assert.equal(batch.build(plan(rows, [group(0, 9), group(-1, 1)]), 90, 50), 0);
  assert.equal(batch.buffer, storage);
});

test("angled, vertical and reversed text limit the number of candidate glyphs", () => {
  const batch = new DanmakuBatch();
  for (const [dx, dy] of [[0, 12], [0, -12], [8, 10], [-8, 10], [12, -8], [-12, 0]]) {
    const rows = Array.from({ length: 64 }, (_, i) =>
      glyph(450 + dx * (i - 32), 450 + dy * (i - 32), 15, 15),
    );
    const used = batch.build(plan(rows, [group(0, rows.length, -2, 3)]), 900, 900);
    assert.ok(used >= 8);
    for (let n = 0; n < used; n++) {
      const b = n * words;
      assert.ok(batch.u32[b + 17] <= 9);
      assert.ok(batch.f32[b + 2] <= 80 && batch.f32[b + 3] <= 80);
    }
  }
});

test("irregular runs cover visible masks and shadows exactly once, even after clipping", () => {
  const batch = new DanmakuBatch();
  const width = 65, height = 57;
  let seed = 307;
  function next(bound) {
    seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
    return seed % bound;
  }
  for (let run = 0; run < 80; run++) {
    const count = 5 + next(110);
    const sx = (next(97) - 48) / 4;
    const sy = (next(97) - 48) / 4;
    const rows = Array.from({ length: count }, () =>
      glyph(next(440) / 4 - 22, next(440) / 4 - 25, next(60) / 4 + 1, next(60) / 4 + 1),
    );
    const used = batch.build(plan(rows, [group(0, count, sx, sy)]), width, height);
    const pixels = new Int32Array(width * height).fill(-1);
    for (let i = 0; i < used; i++) {
      const base = i * words;
      const [x, y, w, h] = batch.f32.subarray(base, base + 4);
      assert.ok(x >= 0 && x + w <= width && w > 0);
      assert.ok(y >= 0 && y + h <= height && h > 0);
      for (let row = y; row < y + h; row++) {
        for (let col = x; col < x + w; col++) {
          const at = row * width + col;
          assert.equal(pixels[at], -1);
          pixels[at] = base;
        }
      }
    }
    for (const [idx, [x, y, w, h]] of rows.entries()) {
      for (const [dx, dy] of [[0, 0], [sx, sy]]) {
        for (let row = 0; row < height; row++) {
          if (row + 0.5 < y + dy || row + 0.5 >= y + dy + h) continue;
          for (let col = 0; col < width; col++) {
            if (col + 0.5 < x + dx || col + 0.5 >= x + dx + w) continue;
            const base = pixels[row * width + col];
            assert.notEqual(base, -1);
            const first = batch.u32[base + 16];
            const length = batch.u32[base + 17];
            assert.ok(first <= idx && idx < first + length && first + length <= count);
          }
        }
      }
    }
  }
});
