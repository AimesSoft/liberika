import test from "node:test";
import assert from "node:assert/strict";
import { VideoFrames } from "../video_frames.js";

function picture(timestamp, duration) {
  return {
    timestamp,
    duration,
    closed: false,
    close() {
      assert.equal(this.closed, false, "double release at " + timestamp);
      this.closed = true;
    },
  };
}

test("a long GOP holds one predecessor without showing preroll or filling the display queue", () => {
  const frames = new VideoFrames();
  frames.reset(13);
  const before = Array.from({ length: 390 }, (_, i) => picture(Math.round(i * 1e6 / 30)));
  for (const frame of before) {
    frames.push(frame);
    assert.equal(frames.present(13), null);
    assert.equal(frames.bufferedUntil, 13);
    assert.equal(frames.length, 0);
  }
  assert.equal(before.filter((frame) => !frame.closed).length, 1);
  const match = picture(13e6, 40000);
  frames.push(match);
  assert.equal(frames.present(13), match);
  assert.equal(frames.present(13), null);
  assert.equal(frames.bufferedUntil, 13.04);
  assert.equal(frames.dropped, 0);
  assert.equal(frames.peak, 1);
  assert.ok(before.every((frame) => frame.closed));
  frames.reset();
  assert.ok(match.closed);
});

test("paused VFR seek shows the covering picture even near its end", () => {
  const frames = new VideoFrames();
  frames.reset(4.995);
  const older = picture(3e6), covering = picture(4e6), next = picture(5e6);
  frames.push(next);
  frames.push(covering);
  frames.push(older);
  assert.ok(older.closed);
  assert.equal(frames.present(4.995), covering);
  assert.equal(frames.present(4.995), null);
  assert.equal(frames.current, covering);
  assert.equal(frames.present(5), next);
  assert.ok(covering.closed);
  assert.equal(frames.dropped, 0);
  frames.reset();
  assert.ok(next.closed);
});

test("flush presents the last picture and a newer seek releases an unfinished one", () => {
  const frames = new VideoFrames();
  frames.reset(12);
  const old = picture(11e6);
  frames.push(old);
  frames.reset(8);
  assert.ok(old.closed);
  const last = picture(7.9e6);
  frames.push(last);
  assert.equal(frames.present(8), null);
  frames.finish();
  frames.finish();
  assert.equal(frames.present(8), last);
  frames.reset();
  assert.ok(last.closed);
});

test("presentation is ordered, counts only late pictures, and closes each frame once", () => {
  const frames = new VideoFrames();
  const items = [0, 90000, 30000, 60000, 120000].map((t) => picture(t, 30000));
  for (const f of items) frames.push(f);
  assert.equal(frames.present(0), items[0]);
  assert.equal(frames.present(0.085), items[1]);
  assert.equal(frames.dropped, 2);
  assert.equal(frames.length, 1);
  assert.equal(frames.bufferedUntil, 0.15);
  const late = picture(45000);
  frames.push(late);
  assert.ok(late.closed);
  assert.equal(frames.dropped, 3);
  frames.reset();
  assert.ok(items.every((f) => f.closed));
});

test("captures wait for a covering frame and survive neither a new seek nor a failure", async () => {
  const frames = new VideoFrames();
  frames.reset(9);
  const stale = frames.ready;
  frames.push(picture(5e6));
  assert.equal(await Promise.race([stale, Promise.resolve("waiting")]), "waiting");
  frames.reset(2);
  assert.equal(await stale, false);
  frames.push(picture(1.99e6));
  frames.push(picture(2.2e6));
  assert.equal(await frames.ready, true);
  assert.equal(frames.present(2).timestamp, 1.99e6);
  frames.reset(7);
  frames.finish();
  assert.equal(await frames.ready, false);
  frames.reset(8);
  frames.cancelWait();
  assert.equal(await frames.ready, false);
  frames.reset(9);
  frames.push(picture(8.9e6));
  frames.finish();
  assert.equal(await frames.ready, true);
  frames.reset();
});

test("decoder submissions reserve output slots even after dequeue and during preroll", () => {
  const frames = new VideoFrames();
  let now = 0;
  let ns = 0;
  for (let batch = 0; batch < 20; batch++) {
    const delayed = [];
    while (frames.canDecode(0, 32, now)) {
      frames.submitted(now);
      delayed.push(picture(ns, 20000));
      ns += 20000;
      assert.ok(delayed.length <= 32);
    }
    assert.ok(delayed.length > 0);
    now += 10;
    for (const frame of delayed) frames.push(frame);
    assert.ok(frames.peak <= 32);
    while (frames.length) frames.present(frames.pending[0].timestamp / 1e6);
  }
  assert.equal(frames.dropped, 0);
  frames.reset(6);
  for (let i = 0; i < 300; i++) {
    assert.ok(frames.canDecode(0, 8, now));
    frames.submitted(now);
    frames.push(picture(i * 20000));
  }
  assert.equal(frames.length, 0);
  assert.equal(frames.canDecode(8, 8, now), false);
  frames.reset();
});

test("VP8 invisible reference frames do not consume display slots", () => {
  const frames = new VideoFrames();
  const hidden = Uint8Array.of(0x01, 0, 0);
  const visible = Uint8Array.of(0x11, 0, 0);
  for (let i = 0; i < 64; ++i) {
    const now = i * 40;
    frames.submitted(now, "vp8", hidden);
    assert.ok(frames.canDecode(0, 8, now));
    assert.ok(!frames.canDecode(8, 8, now));
    frames.submitted(now, "vp8", visible);
    frames.push(picture(now * 1000, 40000));
    frames.present(now / 1000);
  }
  // Visible pictures still reserve decoder output even after dequeue.
  for (let i = 0; i < 24; ++i) frames.submitted(3000, "vp8", visible);
  assert.ok(!frames.canDecode(0, 8, 3000));
  frames.reset();
});

test("an idle decoder can recover if earlier chunks produced no pictures", () => {
  const frames = new VideoFrames();
  let count = 0;
  while (frames.canDecode(0, 32, 10)) {
    frames.submitted(10);
    assert.ok(++count <= 32);
  }
  assert.ok(!frames.canDecode(0, 32, 11));
  assert.ok(!frames.canDecode(1, 32, 1000));
  assert.ok(frames.canDecode(0, 32, 1000));
  frames.submitted(1000);
  assert.ok(!frames.canDecode(0, 32, 1000));
  frames.reset(20);
  assert.ok(frames.canDecode(0, 32, 1000));
  frames.reset();
});

test("a burst with several pictures per chunk keeps the nearest pictures and closes the rest", () => {
  const frames = new VideoFrames();
  frames.reset(0.1);
  const inputs = [picture(90000)];
  for (let i = 80; i > 0; i--) inputs.push(picture(100000 + 10000 * i));
  for (const input of inputs) frames.push(input);
  frames.finish();
  assert.equal(frames.length, 32);
  assert.equal(frames.peak, 32);
  assert.equal(frames.present(0.1).timestamp, 90000);
  for (let i = 1; i < 32; i++) {
    assert.equal(frames.present(0.1 + i / 100).timestamp, 100000 + 10000 * i);
  }
  assert.equal(frames.dropped, 49);
  frames.reset();
  assert.ok(inputs.every((frame) => frame.closed));
});

test("software playback limits buffered 4K RGBA pictures", () => {
  const frames = new VideoFrames();
  for (const t of [0, 41000]) {
    assert.equal(frames.full, false);
    frames.push({ ...picture(t), format: "RGBA", codedWidth: 3840, codedHeight: 2160 });
  }
  assert.equal(frames.full, true);
  frames.present(0);
  assert.equal(frames.full, false);
  frames.reset();
});
