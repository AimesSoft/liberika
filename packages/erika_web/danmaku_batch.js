// One buffer layout for WebGPU vertex attributes and WebGL2 instancing.
// Each strip owns a disjoint interval of columns or rows. All glyphs touching
// that interval (including overhanging shadows) contribute before opacity.
const WORDS = 20;
export const DANMAKU_INSTANCE_BYTES = WORDS * 4;
const STRIP_GLYPHS = 4;
// Bound work for large, completely overlapping glyphs.
const MAX_BINS = 128;

export class DanmakuBatch {
  constructor() {
    this.buffer = new ArrayBuffer(0);
    this.bins = new Int32Array(MAX_BINS * 4);
    this.count = 0;
  }

  build({ glyphs, groups }, width, height) {
    this.count = 0;
    const capacity = groups.length / 16 + Math.ceil(glyphs.length / 8 / STRIP_GLYPHS);
    if (capacity * DANMAKU_INSTANCE_BYTES > this.buffer.byteLength) {
      const size = Math.max(4096, 2 ** Math.ceil(Math.log2(capacity * DANMAKU_INSTANCE_BYTES)));
      this.buffer = new ArrayBuffer(size);
      this.f32 = new Float32Array(this.buffer);
      this.u32 = new Uint32Array(this.buffer);
    }
    for (let n = 0; n < groups.length; n += 16) {
      const start = groups[n] | 0;
      const count = groups[n + 1] | 0;
      if (start < 0 || count <= 0 || start + count > glyphs.length / 8) continue;
      const end = start + count;
      const sx = groups[n + 14];
      const sy = groups[n + 15];
      const before = Math.min(0, sx);
      const after = Math.max(0, sx);
      let minX = width, minY = height, maxX = 0, maxY = 0;
      let prevX = -Infinity, prevRight = -Infinity;
      let ordered = true, wrapped = false;
      for (let j = start * 8; j < end * 8; j += 8) {
        const x = glyphs[j], y = glyphs[j + 1];
        const right = x + glyphs[j + 2];
        const bottom = y + glyphs[j + 3];
        if (x < prevX || right < prevRight) {
          ordered = false;
          // A large backwards step usually starts a new line.
          if (prevX - x > glyphs[j + 3] * 2) wrapped = true;
        }
        prevX = x;
        prevRight = right;
        minX = Math.min(minX, x);
        minY = Math.min(minY, y);
        maxX = Math.max(maxX, right);
        maxY = Math.max(maxY, bottom);
      }
      let left = Math.max(0, Math.floor(minX + before));
      const top = Math.max(0, Math.floor(minY + Math.min(0, sy)));
      const right = Math.min(width, Math.ceil(maxX + after));
      const bottom = Math.min(height, Math.ceil(maxY + Math.max(0, sy)));
      if (right <= left || bottom <= top) continue;

      // A diagonal line can have sorted X edges but a very large bounding
      // box. Keep its strips tight on both axes, just like vertical text.
      const lineHeight = Math.max(glyphs[start * 8 + 3], glyphs[(end - 1) * 8 + 3]);
      if (count > STRIP_GLYPHS * 2 && (!ordered || maxY - minY > 2 * lineHeight)) {
        this.appendIrregular(glyphs, groups, n, start, end, left, top, right, bottom, wrapped);
        continue;
      }
      if (!ordered || count <= STRIP_GLYPHS) {
        this.append(groups, n, left, top, right, bottom, start, count);
        continue;
      }
      let first = start;
      let last = start;
      for (let next = start + STRIP_GLYPHS; left < right; next += STRIP_GLYPHS) {
        const stop = next >= end ? right : Math.min(right, Math.floor(glyphs[next * 8] + before));
        if (stop <= left) continue;
        while (first < end && glyphs[first * 8] + glyphs[first * 8 + 2] + after <= left) first++;
        last = Math.max(first, last);
        while (last < end && glyphs[last * 8] + before < stop) last++;
        if (last > first) this.append(groups, n, left, top, stop, bottom, first, last - first);
        left = stop;
      }
    }
    return this.count;
  }

  // Split wrapped text by row, other runs along the longer axis. Disjoint bins
  // keep first/last indices in input order and trim the other axis to the
  // union of the touching glyphs. No sorting or glyph duplication is needed.
  appendIrregular(glyphs, groups, n, start, end, left, top, right, bottom, wrapped) {
    const axis = wrapped || bottom - top > right - left ? 1 : 0;
    const origin = axis ? top : left;
    const limit = axis ? bottom : right;
    const extent = limit - origin;
    const crossStart = axis ? left : top;
    const crossEnd = axis ? right : bottom;
    const count = Math.min(MAX_BINS, Math.ceil((end - start) / STRIP_GLYPHS));
    const step = Math.ceil(extent / count);
    const bins = this.bins;
    for (let k = 0; k < count * 4; k += 4) bins[k] = -1;
    const shift = groups[n + 14 + axis], cross = groups[n + 15 - axis];
    for (let i = start; i < end; i++) {
      const u = i * 8 + axis, v = i * 8 + 1 - axis;
      const lo = Math.floor(glyphs[u] + Math.min(0, shift)) - origin;
      const hi = Math.ceil(glyphs[u] + glyphs[u + 2] + Math.max(0, shift)) - origin;
      const a = Math.max(crossStart, Math.floor(glyphs[v] + Math.min(0, cross)));
      const b = Math.min(crossEnd, Math.ceil(glyphs[v] + glyphs[v + 2] + Math.max(0, cross)));
      if (a >= b) continue;
      const until = Math.min(extent, hi);
      for (let j = Math.max(0, Math.floor(lo / step)); j * step < until; j++) {
        const k = j * 4;
        if (bins[k] === -1) {
          bins[k] = i;
          bins[k + 2] = a;
          bins[k + 3] = b;
        } else {
          bins[k + 2] = Math.min(bins[k + 2], a);
          bins[k + 3] = Math.max(bins[k + 3], b);
        }
        bins[k + 1] = i;
      }
    }
    for (let j = 0; j < count; j++) {
      const k = j * 4, first = bins[k];
      if (first === -1) continue;
      const lo = origin + j * step;
      const hi = Math.min(limit, lo + step);
      const a = bins[k + 2], b = bins[k + 3];
      const length = bins[k + 1] - first + 1;
      if (axis) this.append(groups, n, a, lo, b, hi, first, length);
      else this.append(groups, n, lo, a, hi, b, first, length);
    }
  }

  append(groups, n, left, top, right, bottom, first, count) {
    const base = this.count++ * WORDS;
    const a = this.f32;
    a[base] = left;
    a[base + 1] = top;
    a[base + 2] = right - left;
    a[base + 3] = bottom - top;
    for (let i = 0; i < 8; i++) a[base + 4 + i] = groups[n + 2 + i];
    a[base + 12] = groups[n + 14];
    a[base + 13] = groups[n + 15];
    a[base + 14] = groups[n + 5] > 0 ? groups[n + 13] / groups[n + 5] : 0;
    this.u32[base + 16] = first;
    this.u32[base + 17] = count;
  }
}
