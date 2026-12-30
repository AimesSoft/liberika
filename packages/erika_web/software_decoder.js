import { supportedAudio, supportedVideo } from "./codecs.js";

// One instance per worker. Keep the generated ES module statically importable
// by worker bundlers, but defer fetching its WASM until a track needs it.
export function decoderSelector(createSoftware) {
  let software;
  return async (track, hardware = true) => {
    const video = track.type === "video";
    try {
      return video
        ? await supportedVideo(track, globalThis.VideoDecoder, hardware)
        : await supportedAudio(track);
    } catch (browserError) {
      if (video && !globalThis.VideoFrame) throw browserError;
      let lib;
      try {
        lib = await (software ??= createSoftware());
      } catch (error) {
        software = null; // A later open may succeed after a network error.
        throw new Error(`${browserError}. Cannot load software decoder: ${error}`);
      }
      if (!lib.ccall("decoder_supports", "number", ["string", "number"], [track.codec, +video]))
        throw new Error(`${browserError}. No FFmpeg WASM decoder for ${track.codec}`);
      return { codec: track.codec, software: lib };
    }
  };
}

function check(lib, result) {
  if (result < 0)
    throw new Error("FFmpeg WASM: " + lib.UTF8ToString(lib._decoder_error()));
  return result;
}

export class SoftwareDecoder {
  // Decoding and delivery both finish before returning control to the pump.
  decodeQueueSize = 0;

  constructor(lib, track, output) {
    this.lib = lib;
    this.output = output;
    this.video = track.type === "video";
    const size = track.extra.byteLength;
    const extra = size ? lib._malloc(size) : 0;
    if (size && !extra) throw new Error("Software decoder allocation failed");
    try {
      if (size) lib.HEAPU8.set(track.extra, extra);
      this.handle = lib.ccall("decoder_open", "number",
        ["string", ...Array(8).fill("number")],
        [track.codec, +this.video, track.width, track.height, track.sampleRate,
          track.channels, track.codecTag ?? 0, extra, size]);
      if (!this.handle) check(lib, -1);
    } finally {
      if (extra) lib._free(extra);
    }
  }

  close() {
    if (this.handle) this.lib._decoder_close(this.handle);
    this.handle = 0;
  }

  decode(packet) {
    const { lib, handle } = this;
    if (!packet.data.byteLength) return; // An empty packet signals EOF to FFmpeg.
    const ptr = lib._decoder_reserve(handle, packet.data.byteLength);
    if (!ptr) check(lib, -1);
    lib.HEAPU8.set(packet.data, ptr);
    check(lib, lib._decoder_submit(handle, packet.pts, packet.dts,
      packet.duration, +(packet.type === "key")));
    this.drain();
  }

  flush() {
    check(this.lib, this.lib._decoder_finish(this.handle));
    this.drain();
  }

  drain() {
    const { lib, handle } = this;
    while (check(lib, lib._decoder_receive(handle))) {
      const timestamp = lib._decoder_time(handle);
      if (this.video) {
        const codedWidth = lib._decoder_width(handle);
        const codedHeight = lib._decoder_height(handle);
        const stride = lib._decoder_stride(handle);
        const data = lib._decoder_data(handle, 0);
        const duration = lib._decoder_duration(handle);
        this.output(new VideoFrame(lib.HEAPU8.subarray(data, data + stride * codedHeight), {
          format: "RGBA", timestamp, codedWidth, codedHeight,
          layout: [{ offset: 0, stride }],
          ...(duration > 0 && { duration }),
        }));
      } else {
        const numberOfFrames = lib._decoder_samples(handle);
        const numberOfChannels = lib._decoder_channels(handle);
        const sampleRate = lib._decoder_rate(handle);
        // Borrow only until the synchronous output callback copies the range
        // that survived seek trimming, just as it does for AudioData.
        const planes = Array.from({ length: numberOfChannels }, (_, ch) => {
          const start = lib._decoder_data(handle, ch) / 4;
          return lib.HEAPF32.subarray(start, start + numberOfFrames);
        });
        this.output({ timestamp, sampleRate, numberOfChannels, numberOfFrames, planes });
      }
    }
  }
}
