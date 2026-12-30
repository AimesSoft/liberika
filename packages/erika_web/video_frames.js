// Own decoded VideoFrames from delivery to presentation. Only a frame returned
// by present() may be uploaded. A reset releases all decoder surfaces, including
// the last picture held while waiting for a seek to finish.
const EARLY_US = 8000;
const DISPLAY_TARGET = 16;
const RGBA_BUDGET = 64 * 1024 * 1024;
const FRAME_LIMIT = 32;
const DECODER_BUDGET = 24;
const IDLE_RETRY_MS = 200;

export class VideoFrames {
  pending = [];
  #inFlight = 0;
  #lastSubmit = 0;
  current = null;
  preroll = null;
  target = 0;
  dropped = 0;
  peak = 0;

  constructor() {
    this.reset();
  }

  reset(seconds = 0) {
    this.cancelWait();
    this.preroll?.close();
    this.current?.close();
    for (const frame of this.pending) frame.close();
    this.preroll = this.current = null;
    this.pending.length = 0;
    this.#inFlight = 0;
    this.target = Math.round(seconds * 1e6);
    this.ready = new Promise((resolve) => { this.resolveReady = resolve; });
  }

  cancelWait() {
    this.resolveReady?.(false);
    this.resolveReady = null;
  }

  get length() { return this.pending.length; }
  get full() {
    // A 4K software frame alone takes ~32 MiB. Use the decoded dimensions
    // because some containers report no size until the first picture.
    const first = this.pending[0];
    if (first?.format === "RGBA") {
      const bytes = first.codedWidth * first.codedHeight * 4;
      if ((this.length + 1) * bytes > RGBA_BUDGET) return true;
    }
    return this.length >= DISPLAY_TARGET;
  }

  // decodeQueueSize drops when the codec accepts a chunk, often long
  // before output(). Budget accepted chunks as well as decoded pictures.
  canDecode(depth, limit, now) {
    if (this.full || depth >= limit) return false;
    if (this.length + Math.max(depth, this.#inFlight) < DECODER_BUDGET) return true;
    // A chunk need not display a picture. Let an idle decoder make slow
    // progress even if it never returned all its credits.
    return !this.length && !depth && now - this.#lastSubmit >= IDLE_RETRY_MS;
  }

  submitted(now, codec, data) {
    this.#lastSubmit = now;
    // VP8 alternate references with show_frame clear are decoded but never
    // delivered to output(). decodeQueueSize still bounds their input.
    if (codec === "vp8" && data.length >= 3 && !(data[0] & 0x10)) return;
    this.#inFlight = Math.min(DECODER_BUDGET, this.#inFlight + 1);
  }

  #checkLimit() {
    // Normally backpressure keeps us below this limit. A decoder may still
    // deliver several pictures per chunk. Preserve the nearest seek result.
    if (this.length > FRAME_LIMIT) {
      this.pending.pop().close();
      this.dropped++;
    }
    this.peak = Math.max(this.peak, this.length);
  }

  push(frame) {
    if (this.#inFlight) this.#inFlight--;
    if (frame.timestamp < this.target) {
      // The target may fall between two pictures, including in VFR video.
      // Retain just the nearest predecessor until its successor is known.
      if (this.current || this.preroll?.timestamp >= frame.timestamp) {
        frame.close();
      } else {
        this.preroll?.close();
        this.preroll = frame;
      }
      return;
    }
    if (this.current && frame.timestamp < this.current.timestamp) {
      frame.close();
      this.dropped++;
      return;
    }
    // Decoder output is normally in presentation order. Only walk back
    // for an out-of-order picture, preserving the order of equal timestamps.
    let i = this.length;
    while (i && this.pending[i - 1].timestamp > frame.timestamp) i--;
    if (i === this.length) this.pending.push(frame);
    else this.pending.splice(i, 0, frame);
    this.#checkLimit();
    this.resolveReady?.(true);
    this.resolveReady = null;
  }

  resolvePreroll() {
    if (!this.preroll) return;
    if (this.pending[0]?.timestamp === this.target) this.preroll.close();
    else this.pending.unshift(this.preroll);
    this.preroll = null;
    this.#checkLimit();
  }

  finish() {
    this.#inFlight = 0;
    // A seek into the last picture's duration has no successor.
    this.resolvePreroll();
    this.resolveReady?.(!!this.length);
    this.resolveReady = null;
  }

  present(seconds) {
    if (this.preroll && this.length) this.resolvePreroll();
    // The early display tolerance is for a moving clock. A paused seek
    // should keep the picture that actually covers the requested time.
    const clock = Math.round(seconds * 1e6);
    const due = clock === this.target ? clock : clock + EARLY_US;
    let count = 0;
    while (count < this.length && this.pending[count].timestamp <= due) count++;
    if (!count && !this.current && this.pending[0]?.timestamp < this.target + 100000)
      count = 1;
    if (!count) return null;
    this.dropped += count - 1;
    while (--count) this.pending.shift().close();
    this.current?.close();
    this.current = this.pending.shift();
    return this.current;
  }

  get bufferedUntil() {
    const end = (frame) => (frame.timestamp + (frame.duration || 41667)) / 1e6;
    let time = this.target / 1e6;
    if (this.current) time = Math.max(time, end(this.current));
    for (const frame of this.pending) time = Math.max(time, end(frame));
    return time;
  }
}
