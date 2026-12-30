import test from "node:test";
import assert from "node:assert/strict";
import { AudioCoverage, PacketQueue, READ_PACKET } from "../packet_queue.js";

const packet = (timestamp, bytes = 1) => ({ timestamp, data: new Uint8Array(bytes).fill(99) });

test("blocked streams preserve decode order, even for B-frames and at EOF", () => {
  const packets = new PacketQueue();
  assert.equal(packets.next(true, true, 4), READ_PACKET);
  const reference = packet(9);
  assert.equal(packets.accept(reference, true, true, 4), null);
  const leading = packet(3);
  assert.equal(packets.accept(leading, true, true, 4), null);
  assert.equal(packets.next(true, false, 4), null);
  assert.equal(packets.next(true, true, 4), READ_PACKET);
  const audio = packet(4);
  assert.equal(packets.accept(audio, false, true, 4), audio);
  const next = packet(5);
  assert.equal(packets.accept(next, false, true, 4), null);
  assert.equal(packets.next(true, true, 4), null);
  assert.equal(packets.next(false, false, 12), null);
  assert.equal(packets.next(false, true, 12), next);
  assert.equal(packets.next(true, true, 12), reference);
  assert.equal(packets.next(true, true, 12), leading);
  assert.equal(packets.length, 0);
});

test("the fast path borrows the packet, held bytes survive reuse of the WASM heap", () => {
  const packets = new PacketQueue();
  const heap = new Uint8Array(1024);
  const first = { timestamp: 0, data: heap.subarray(20, 60) };
  assert.equal(packets.accept(first, true, true, 0).data.buffer, heap.buffer);
  assert.equal(packets.accept(first, true, false, 0), null);
  heap.fill(8);
  const held = packets.next(true, true, 0);
  assert.deepEqual(held.data, new Uint8Array(40));
  assert.equal(held.data.buffer.byteLength, 40);
});

test("both packet count and retained bytes stop read-ahead until space is released", () => {
  const packets = new PacketQueue();
  for (const [count, bytes] of [[32, 3], [2, 8 * 1024 * 1024]]) {
    for (let i = 0; i < count; i++) {
      assert.equal(packets.next(false, true, 1), READ_PACKET);
      packets.accept(packet(i, bytes), true, false, 1);
    }
    assert.equal(packets.length, count);
    assert.equal(packets.next(false, true, 1), null);
    assert.equal(packets.next(true, true, 1).timestamp, 0);
    assert.equal(packets.next(false, true, 1), READ_PACKET);
    packets.clear();
    assert.equal(packets.length, 0);
  }
});

test("silence covers a hole in the audio track only when the output is about to run dry", () => {
  const audio = new AudioCoverage(10);
  Object.assign(audio, { read: 12.5, fed: 11, decoded: 11 });
  audio.deliver(11);
  assert.equal(audio.silenceUntil(10.5, 1, undefined, 0), null, "audio is still queued");
  assert.equal(audio.silenceUntil(10.95, 1, undefined, 0), 11.2);
  audio.addSilence(11.2);
  assert.equal(audio.silenceUntil(10.95, 1, undefined, 0), 11.45, "keep a longer cushion inside the hole");
  audio.addSilence(11.45);
  assert.equal(audio.silenceUntil(11, 1, undefined, 0), null, "paused playback does not accumulate silence");
  assert.equal(audio.silenceUntil(11.2, 1, 11.5, 0), 11.5, "never past the next audio packet");
  audio.fed = audio.decoded = 11.52;
  audio.deliver(11.52);
  assert.equal(audio.silent, false);
  assert.equal(audio.silenceUntil(11.5, 1, 11.52, 0), null, "contiguous audio is not a hole");
});

test("a slow or delaying audio decoder is given time before silence replaces it", () => {
  const audio = new AudioCoverage(0.9);
  Object.assign(audio, { read: 2.4, fed: 1 });
  assert.equal(audio.silenceUntil(0.9, 1, undefined, 1000), null);
  assert.equal(audio.silenceUntil(0.9, 1, undefined, 1050), null);
  assert.equal(audio.silenceUntil(0.9, 1, undefined, 1100), 1.15, "the last block may never arrive");
  audio.reset(0.9);
  Object.assign(audio, { read: 2.4, fed: 1, decoded: 1 });
  assert.equal(audio.silenceUntil(0.9, 1, undefined, 0), 1.15);
  assert.equal(audio.silenceUntil(0.9, 4, undefined, 0), 1.9, "cover the same wall time at higher rates");
});
