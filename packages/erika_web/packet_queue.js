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
