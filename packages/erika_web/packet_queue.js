// A demuxer returns interleaved packets. Each decoder must see its packets
// in decode order, including across a seek or when presentation times regress.
// A full video decoder must not block an audio packet already in hand.
export const READ_PACKET = Symbol("read packet");

const MAX_PACKETS = 32;
const READ_AHEAD_BYTES = 16 * 1024 * 1024;

export class PacketQueue {
  #audio = [];
  #video = [];
  #bytes = 0;

  get length() {
    return this.#audio.length + this.#video.length;
  }

  /** Timestamp of the next waiting audio packet, if one was read already. */
  get audioStart() {
    return this.#audio[0]?.timestamp;
  }

  clear() {
    this.#audio.length = this.#video.length = this.#bytes = 0;
  }

  // A ready packet, a request for more input, or null to wait for capacity.
  next(videoReady, audioReady, until) {
    const video = this.#video[0], audio = this.#audio[0];
    const takeVideo = videoReady && (!video || video.timestamp <= until);
    const takeAudio = audioReady && (!audio || audio.timestamp <= until);
    const v = takeVideo && video, a = takeAudio && audio;
    if (v || a) {
      const queue = v && (!a || v.timestamp <= a.timestamp) ? this.#video : this.#audio;
      const packet = queue.shift();
      this.#bytes -= packet.data.byteLength;
      return packet;
    }
    if ((!takeVideo && !takeAudio) || this.length >= MAX_PACKETS ||
        this.#bytes >= READ_AHEAD_BYTES) return null;
    return READ_PACKET;
  }

  // Encoded*Chunk copies its input synchronously. Only packets waiting for
  // their turn need an owned copy that survives the next WASM demux call.
  accept(packet, isVideo, ready, until) {
    const queue = isVideo ? this.#video : this.#audio;
    if (ready && !queue.length && packet.timestamp <= until) return packet;
    packet.data = packet.data.slice();
    queue.push(packet);
    this.#bytes += packet.data.byteLength;
    return null;
  }
}

const MIN_HOLE = 0.1;
const DECODE_WAIT_MS = 100;

// The audio device is the playback clock, so it needs samples even where the
// track has none: before its first packet, across a hole, or after it ends
// ahead of the video. Without them the clock stops, the demuxer never gets to
// read further, and playback cannot resume. All times are media seconds.
export class AudioCoverage {
  constructor(seconds = 0) { this.reset(seconds); }

  reset(seconds) {
    this.read = seconds; // demuxed on any selected track
    this.fed = seconds; // submitted to the audio decoder
    this.decoded = seconds;
    this.sent = seconds; // delivered to the output, silence included
    this.silent = false;
    this.waiting = null;
  }

  deliver(end) {
    if (end <= this.sent) return;
    this.sent = end;
    this.silent = false;
  }

  // Call once the demuxer cannot read any further. `time` is how far the device
  // has consumed the stream. Returns where to extend silence to, or null while
  // audio is queued or on its way.
  silenceUntil(time, rate, nextAudio, now) {
    const scale = Math.max(1, rate);
    // Audio can trail video in the file. Commit to a hole only when the output
    // is about to run dry, then keep enough queued to ride out slow ticks.
    const [low, fill] = this.silent ? [0.3, 0.5] : [0.08, 0.25];
    const end = nextAudio ?? this.read;
    if (this.sent - time > low * scale || end - this.fed < MIN_HOLE) {
      this.waiting = null;
      return null;
    }
    // Some decoders hold their last block until more input arrives. Give the
    // output a moment, but do not wait for a block that may never come.
    if (this.decoded < this.fed - 0.001) {
      this.waiting ??= now;
      if (now - this.waiting < DECODE_WAIT_MS) return null;
    }
    const until = Math.min(end, time + fill * scale);
    return until > this.sent ? until : null;
  }

  addSilence(until) {
    this.sent = until;
    this.silent = true;
  }
}
