import init, {
  WebDanmaku,
  WebSrPlanner,
  fallbackFont,
  setEmojiPainter,
  setFallbackFont,
} from "./erika_core.js";
import createMedia from "./media.js";
import { Renderer } from "./renderer.js";
import { WebGpuRenderer } from "./renderer_webgpu.js";
import { Source } from "./source.js";
import { AudioCoverage, PacketQueue, READ_PACKET } from "./packet_queue.js";
import { VideoFrames } from "./video_frames.js";
import { videoPacketGate } from "./codecs.js";
import { decoderSelector, SoftwareDecoder } from "./software_decoder.js";
import createSoftware from "./software.js";
import { rankAudioTracks, rankSubtitleTracks } from "./track_selection.js";

const selectDecoder = decoderSelector(createSoftware);
const backend = (config) => config?.software ? "ffmpeg-wasm" : "webcodecs";
let fallbackFamily = "";
let emojiCanvas;

/** Only the browser reaches the system's color fonts. */
function paintEmoji(text, em) {
  emojiCanvas ??= new OffscreenCanvas(1, 1);
  const context = emojiCanvas.getContext("2d", { willReadFrequently: true });
  const font = `${em}px "Apple Color Emoji","Segoe UI Emoji","Noto Color Emoji",sans-serif`;
  context.font = font;
  const width = Math.ceil(context.measureText(text).width);
  if (!width) return null;
  const height = Math.ceil(em * 1.25);
  emojiCanvas.width = width;
  emojiCanvas.height = height;
  context.font = font;
  context.fillText(text, 0, em);
  const rgba = context.getImageData(0, 0, width, height).data;
  for (let i = 0; i < rgba.length; i += 4) {
    const alpha = rgba[i + 3] / 255;
    rgba[i] *= alpha;
    rgba[i + 1] *= alpha;
    rgba[i + 2] *= alpha;
  }
  return { width, height, rgba };
}
let media,
  source,
  renderer,
  danmaku,
  info,
  video,
  audio,
  videoTrack,
  audioTrack,
  videoConfig,
  audioConfig,
  acceptVideoPacket;
let frames = new VideoFrames(),
  time = 0,
  audioTime = 0,
  generation = 0,
  eof = false,
  flushed = false,
  loaded = false,
  demuxBusy = false,
  scanning = false,
  scanFinished = false,
  queue = Promise.resolve(),
  srQueue = Promise.resolve(),
  destroyed = false,
  rendererLost = false,
  decoderBlocked = false,
  scheduled = false;
const pendingPackets = new PacketQueue();
const audioCoverage = new AudioCoverage();
let seekTarget = 0,
  lastStats = 0,
  decodeError = null,
  subtitleDirty = true,
  subtitleNextChange = 0,
  subtitleLayout = "picture",
  subtitleScale = 1,
  subtitleSampling = 2,
  subtitleDelay = 0,
  dpr = 1,
  danmakuDelay = 0,
  hardwareDecode = true;
const stats = {
  decodedVideo: 0,
  decodedAudio: 0,
  packets: 0,
};
const send = (type, data = {}, transfer = []) =>
  postMessage({ type, ...data }, transfer);
// Pitch-preserving tempo state. The processor lives in media.wasm
// (SoundTouch via tempo.cpp); unity rate bypasses it entirely so the
// common path is unchanged.
let tempoRate = 1,
  tempoPtr = 0,
  tempoChannels = 0,
  tempoSampleRate = 0,
  // Media timeline accounting for stretched output: SoundTouch emits in
  // bursty grains, so blocks are timestamped by the media content they
  // carry (output-side cumulative count), not by the input chunk that
  // happened to trigger their emission.
  tempoStreamStart = null,
  tempoFedEnd = 0,
  tempoOutFrames = 0,
  tempoPendingFrames = 0;
const tempoIn = { ptr: 0, capacity: 0 },
  tempoOut = { ptr: 0, capacity: 0 },
  tempoPending = [];
function tempoReset() {
  if (tempoPtr && media) media._erika_tempo_destroy(tempoPtr);
  tempoPtr = 0;
  tempoChannels = 0;
  tempoSampleRate = 0;
  tempoStreamStart = null;
  tempoFedEnd = 0;
  tempoOutFrames = 0;
  tempoPendingFrames = 0;
  tempoPending.length = 0;
  for (const slot of [tempoIn, tempoOut]) {
    if (slot.ptr && media) media._free(slot.ptr);
    slot.ptr = 0;
    slot.capacity = 0;
  }
}
function tempoBuffer(slot, samples) {
  if (slot.capacity < samples) {
    if (slot.ptr) media._free(slot.ptr);
    slot.ptr = media._malloc(samples * 4);
    if (!slot.ptr) throw new Error("WASM allocation failed");
    slot.capacity = samples;
  }
  return slot.ptr;
}
function tempoEnsure(channels, sampleRate) {
  if (tempoPtr && tempoChannels === channels && tempoSampleRate === sampleRate)
    return tempoPtr;
  tempoReset();
  tempoPtr = media._erika_tempo_create(sampleRate, channels);
  if (!tempoPtr) throw new Error("Tempo processor creation failed");
  media._erika_tempo_set_tempo(tempoPtr, tempoRate);
  tempoChannels = channels;
  tempoSampleRate = sampleRate;
  return tempoPtr;
}
// Drains every available stretched frame into the pending queue.
// Fixed-size batches looped until receive() returns 0: a single capped
// receive truncates long tails (e.g. flush at 0.25x on 192 kHz audio).
function tempoDrainIntoPending(st, channels) {
  const chunkFrames = 4096;
  const outPtr = tempoBuffer(tempoOut, chunkFrames * channels);
  for (;;) {
    const n = media._erika_tempo_receive(st, outPtr, chunkFrames);
    if (n <= 0) break;
    const view = new Float32Array(media.HEAPF32.buffer, outPtr, n * channels);
    const planes = [];
    for (let ch = 0; ch < channels; ch++) {
      const plane = new Float32Array(n);
      for (let i = 0; i < n; i++) plane[i] = view[i * channels + ch];
      planes.push(plane);
    }
    tempoAppendPending(planes);
  }
}
function tempoAppendPending(planes) {
  if (!planes.length) return;
  while (tempoPending.length < planes.length) tempoPending.push([]);
  for (let ch = 0; ch < planes.length; ch++) tempoPending[ch].push(planes[ch]);
  tempoPendingFrames += planes[0].length;
}
// Emits one coalesced block once enough stretched frames accumulated.
// Scheduling half-duration blocks individually makes SoundTouch's bursty
// grain emission collide with the main thread's per-block timestamps
// (overlapping or gapped buffers -> crackle); blocks are therefore
// committed as one continuous stream with content timestamps.
function tempoEmit(force = false) {
  if (!tempoPendingFrames || (!force && tempoPendingFrames < 2048)) return null;
  const planes = tempoPending.map((chunks) => {
    const plane = new Float32Array(tempoPendingFrames);
    let offset = 0;
    for (const chunk of chunks) {
      plane.set(chunk, offset);
      offset += chunk.length;
    }
    return plane;
  });
  const frames = tempoPendingFrames;
  const message = {
    planes,
    timestamp: tempoStreamStart + (tempoOutFrames * tempoRate) / tempoSampleRate,
    sampleRate: tempoSampleRate,
    mediaDuration: (frames * tempoRate) / tempoSampleRate,
    mediaEnd: tempoFedEnd,
  };
  tempoOutFrames += frames;
  tempoPendingFrames = 0;
  tempoPending.length = 0;
  return message;
}
// Returns the block to send, or null when stretched audio is still
// accumulating in the worker (caller sends nothing this block).
function tempoProcess(planes, sampleRate, timestamp) {
  const channels = planes.length,
    frames = planes[0].length;
  const st = tempoEnsure(channels, sampleRate);
  if (tempoStreamStart === null) tempoStreamStart = timestamp;
  tempoFedEnd = timestamp + frames / sampleRate;
  const inPtr = tempoBuffer(tempoIn, frames * channels);
  const view = new Float32Array(media.HEAPF32.buffer, inPtr, frames * channels);
  for (let i = 0; i < frames; i++)
    for (let ch = 0; ch < channels; ch++) view[i * channels + ch] = planes[ch][i];
  media._erika_tempo_put(st, inPtr, frames);
  tempoDrainIntoPending(st, channels);
  return tempoEmit();
}
function tempoFlush() {
  if (!tempoPtr || tempoRate === 1) return;
  media._erika_tempo_flush(tempoPtr);
  tempoDrainIntoPending(tempoPtr, tempoChannels);
  const message = tempoEmit(true);
  if (message) {
    send(
      "audio",
      { generation, ...message },
      message.planes.map((p) => p.buffer),
    );
    audioCoverage.deliver(message.timestamp + message.mediaDuration);
  }
  tempoReset();
}
// Keeps the audio clock running where the selected track has no packets.
function fillAudioHole() {
  if (!audio) return;
  const next = pendingPackets.audioStart;
  const find = () => audioCoverage.silenceUntil(
    audioTime, tempoRate, next === undefined ? undefined : next / 1e6, performance.now());
  let until = find();
  if (until !== null && tempoPtr) {
    // Play out the samples the stretcher still holds. Audio after the hole
    // then starts a new stream at its own timestamp.
    tempoFlush();
    until = find();
  }
  if (until === null) return;
  audioCoverage.addSilence(until);
  send("audioHole", { generation, until });
}
const enqueue = (fn) => {
  const task = queue.then(fn);
  queue = task.catch(() => {});
  return task;
};
// Never hold the demux queue while waiting for a picture. The pump that
// supplies it and a later seek/close must both be able to run.
async function enqueueCapture(fn) {
  const ticket = await enqueue(() => {
    if (!loaded || decodeError) throw decodeError || new Error("No media to capture");
    return { generation, ready: frames.ready };
  });
  if (!await ticket.ready) throw new Error("No video frame for this capture");
  return enqueue(() => {
    if (ticket.generation !== generation) throw new Error("Capture superseded by a new position");
    return fn();
  });
}
const enqueueSr = (fn) => {
  const task = srQueue.then(fn);
  srQueue = task.catch(() => {});
  return task;
};
const SR_METHODS = new Set([
  "setUpscaler",
  "loadUpscalerModel",
  "clearUpscalerModel",
  "getUpscalerStatus",
]);
const check = (result) => {
  if (result < 0)
    throw new Error(
      media.sourceError || media.UTF8ToString(media._erika_error()),
    );
  return result;
};
async function call(name, types = [], values = []) {
  demuxBusy = true;
  media.sourceError = null;
  try {
    return check(
      await media.ccall(name, "number", types, values, { async: true }),
    );
  } finally {
    media.sourceError = null;
    demuxBusy = false;
  }
}
function bytesCall(name, bytes, ...prefix) {
  const ptr = media._malloc(bytes.length + 1);
  if (!ptr) throw new Error("WASM allocation failed");
  try {
    media.HEAPU8.set(bytes, ptr);
    media.HEAPU8[ptr + bytes.length] = 0;
    return check(
      media.ccall(
        name,
        "number",
        [...prefix.map(() => "string"), "number", "number"],
        [...prefix, ptr, bytes.length],
      ),
    );
  } finally {
    media._free(ptr);
  }
}
function disposeDecoders() {
  decoderBlocked = false;
  tempoReset();
  for (const d of [video, audio]) if (d && d.state !== "closed") d.close();
  video = audio = null;
  frames.reset(seekTarget);
}
function failDecoding(error, message) {
  decodeError = error;
  frames.cancelWait();
  send("error", { message });
}
function makeDecoders() {
  const epoch = generation;
  decodeError = null;
  // When preroll has filled the packet queue, wait for decoder capacity
  // instead of requiring a display tick to resume decoding. Browsers without
  // dequeue events still wake the pump on the next tick.
  const resume = () => {
    if (epoch !== generation || !decoderBlocked) return;
    decoderBlocked = false;
    schedulePump();
  };
  acceptVideoPacket = videoPacketGate(videoTrack, videoConfig);
  const videoInit = {
    output(frame) {
      if (epoch !== generation) {
        frame.close();
        return;
      }
      frames.push(frame);
      stats.decodedVideo++;
      resume();
    },
    error(error) {
      if (epoch !== generation) return;
      failDecoding(error, `Video decoder: ${error}`);
    },
  };
  if (videoConfig.software) {
    video = new SoftwareDecoder(videoConfig.software, videoTrack, videoInit.output);
  } else {
    video = new VideoDecoder(videoInit);
    video.ondequeue = resume;
    video.configure(videoConfig);
  }
  if (audioTrack) {
    const audioInit = {
      output(data) {
        try {
          if (epoch !== generation) return;
          const start = data.timestamp / 1e6,
            end = start + data.numberOfFrames / data.sampleRate;
          audioCoverage.decoded = Math.max(audioCoverage.decoded, end);
          if (end <= seekTarget) return;
          const skip = Math.max(
              0,
              Math.ceil((seekTarget - start) * data.sampleRate),
            ),
            count = data.numberOfFrames - skip;
          if (count <= 0) return;
          const planes = [];
          for (let ch = 0; ch < data.numberOfChannels; ch++) {
            if (data.planes) {
              planes.push(data.planes[ch].slice(skip, skip + count));
              continue;
            }
            const plane = new Float32Array(count);
            data.copyTo(plane, {
              planeIndex: ch,
              format: "f32-planar",
              frameOffset: skip,
              frameCount: count,
            });
            planes.push(plane);
          }
          const bypass =
            tempoRate === 1 ||
            typeof media?._erika_tempo_create !== "function";
          const processed = bypass
            ? null
            : tempoProcess(
                planes,
                data.sampleRate,
                Math.max(seekTarget, start),
              );
          if (processed) {
            send(
              "audio",
              { generation: epoch, ...processed },
              processed.planes.map((p) => p.buffer),
            );
            audioCoverage.deliver(processed.timestamp + processed.mediaDuration);
          } else if (bypass) {
            send(
              "audio",
              {
                generation: epoch,
                timestamp: Math.max(seekTarget, start),
                sampleRate: data.sampleRate,
                planes,
              },
              planes.map((p) => p.buffer),
            );
            audioCoverage.deliver(end);
          }
          stats.decodedAudio++;
        } finally {
          data.close?.();
        }
      },
      error(error) {
        if (epoch !== generation) return;
        failDecoding(error, `Audio decoder: ${error}`);
      },
    };
    if (audioConfig.software) {
      audio = new SoftwareDecoder(audioConfig.software, audioTrack, audioInit.output);
    } else {
      audio = new AudioDecoder(audioInit);
      audio.ondequeue = resume;
      audio.configure(audioConfig);
    }
  }
}
async function chooseTrack(candidates, required = false) {
  const errors = [];
  for (const track of candidates) {
    try {
      return [track, await selectDecoder(track, hardwareDecode)];
    } catch (e) {
      errors.push(String(e));
    }
  }
  if (errors.length) throw new Error(errors.join("; "));
  if (required) throw new Error("No video track");
  return [null, null];
}
function schedulePump() {
  if (scheduled || !loaded || (flushed && !scanning) || decodeError) return;
  scheduled = true;
  // Timer, not a microtask: a self-rescheduling microtask pump would
  // starve worker messages (seek/open) forever. The macrotask yield
  // per slice is load-bearing for fairness.
  setTimeout(() => {
    enqueue(() => {
      scheduled = false;
      return pump();
    }).catch((e) => failDecoding(e, String(e)));
  }, 0);
}
// Builds the embedded subtitles' cue index (see erika_scan) while the demuxer
// has nothing to do, a slice at a time so presentation never waits for it.
async function scan(deadline) {
  while (scanning && loaded && performance.now() < deadline) {
    const more = (await call("erika_scan")) > 0;
    scanning = more;
    if (!more) {
      scanFinished = true;
      // The next render can now backfill cues that began before a seek.
      subtitleNextChange = 0;
    }
  }
}
async function pump() {
  if (!loaded || decodeError) return;
  decoderBlocked = false;
  // Tempo scales consumption: scale the slice budget, the lookahead
  // window (in media seconds), and decoder queue headroom so the
  // wall-clock cushion stays roughly constant at high rates instead
  // of draining within seconds (audible gaps at 4x).
  const budget = Math.min(Math.max(tempoRate, 1), 4),
    lookahead = 1.5 * Math.max(1, tempoRate),
    queueScale = Math.min(Math.max(tempoRate, 1), 4);
  const deadline = performance.now() + 8 * budget;
  const feed = (p) => {
    if (p.stream === videoTrack.id) {
      if (!acceptVideoPacket(p)) return;
      // Synchronous decode needs no in-flight credits. A non-coded VOP
      // may never produce a picture to return a credit.
      if (videoConfig.software) return video.decode(p);
      const chunk = { timestamp: p.timestamp, type: p.type, data: p.data };
      if (p.duration > 0) chunk.duration = p.duration;
      frames.submitted(performance.now(), videoTrack.codec, p.data);
      video.decode(new EncodedVideoChunk(chunk));
    } else if (audio) {
      // The demuxer read back for video keyframes and subtitles. Don't
      // spend decoder time on audio that ends well before the seek
      // target (50 ms of priming is enough for the decoder). At high
      // rates this preroll otherwise starves the first stretched
      // blocks and opens a startup gap.
      if (p.timestamp + (p.duration || 100000) < (seekTarget - 0.1) * 1e6) return;
      audioCoverage.fed = Math.max(audioCoverage.fed, (p.timestamp + p.duration) / 1e6);
      if (audioConfig.software) return audio.decode(p);
      const chunk = { timestamp: p.timestamp, type: "key", data: p.data };
      if (p.duration > 0) chunk.duration = p.duration;
      audio.decode(new EncodedAudioChunk(chunk));
    }
  };
  const videoLimit = 8 * queueScale, audioLimit = 16 * queueScale * queueScale;
  let loops = 0;
  while (loaded && loops++ < 64 * budget && performance.now() < deadline) {
    const videoReady = frames.canDecode(video.decodeQueueSize, videoLimit, performance.now());
    const audioReady = audio && audio.decodeQueueSize < audioLimit;
    const until = Math.round((time + lookahead) * 1e6);
    const next = pendingPackets.next(videoReady, audioReady, until);
    if (next && next !== READ_PACKET) {
      feed(next);
      continue;
    }
    if (eof && !pendingPackets.length) break;
    if (!next || eof) {
      // Already-read packets obey the same caps at EOF. Decoder output or
      // dequeue resumes preroll promptly. A display tick frees queued frames.
      decoderBlocked = (!videoReady && !frames.full) || (!!audio && !audioReady);
      fillAudioHole();
      return scan(deadline);
    }
    const result = await call("erika_read");
    if (!result) {
      eof = true;
      continue;
    }
    stats.packets++;
    if (result === 2) {
      // A new subtitle may overlap the currently visible event.
      subtitleNextChange = 0;
      continue;
    }
    const stream = media._erika_packet_stream();
    const isVideo = stream === videoTrack.id;
    if (!isVideo && stream !== audioTrack?.id) continue;
    const ptr = media._erika_packet_data();
    const packet = pendingPackets.accept({
      stream,
      ...((isVideo ? videoConfig : audioConfig).software && {
        pts: Math.round(media._erika_packet_pts()),
        dts: Math.round(media._erika_packet_dts()),
      }),
      timestamp: Math.round(media._erika_packet_time()),
      duration: Math.max(0, Math.round(media._erika_packet_duration())),
      type: media._erika_packet_key() ? "key" : "delta",
      data: media.HEAPU8.subarray(ptr, ptr + media._erika_packet_size()),
    }, isVideo, isVideo ? videoReady : audioReady, until);
    audioCoverage.read = Math.max(audioCoverage.read, media._erika_packet_time() / 1e6);
    if (packet) feed(packet);
  }
  if (eof && !pendingPackets.length && !flushed) {
    await Promise.all([video.flush(), audio?.flush()]);
    frames.finish();
    tempoFlush();
    flushed = true;
    send("eof", { generation });
  } else if (flushed) await scan(deadline);
  else schedulePump();
}
// Only cache the boundaries of events already known to libass. The demux
// pump invalidates them as new subtitle data arrives, even while paused.
function updateSubtitles() {
  if (demuxBusy) return;
  const seconds = Math.max(0, time - subtitleDelay);
  if (!subtitleDirty && seconds * 1000 < subtitleNextChange) return;
  const viewport = subtitleLayout === "output" ? renderer.canvas : renderer;
  const head = media._erika_subtitle_render(
    seconds,
    Math.round(viewport.width * subtitleSampling),
    Math.round(viewport.height * subtitleSampling),
    subtitleScale,
  );
  const change = subtitleDirty ? 2 : media._erika_subtitle_changed();
  if (change) {
    renderer.updateSubtitles(media, head, subtitleSampling, change);
    subtitleDirty = false;
  }
  // A missing boundary API (older WASM) or an animated cue needs every tick.
  const next = Number(media._erika_subtitle_next_change?.(seconds) ?? 0);
  subtitleNextChange = next === -1 ? Infinity : next;
}
function draw(t) {
  if (!loaded || !renderer || rendererLost) return;
  if (t < time) subtitleNextChange = 0;
  time = Math.max(seekTarget, t);
  const chosen = frames.present(time);
  if (chosen) renderer.upload(chosen);
  renderer.begin(subtitleLayout);
  try {
    updateSubtitles();
    renderer.subtitles();
    renderer.danmaku(
      danmaku.frameForRenderer(
        Math.max(0, time - danmakuDelay),
        renderer.canvas.width,
        renderer.canvas.height,
        dpr,
        performance.now(),
      ),
    );
  } finally {
    renderer.end();
  }
  if (performance.now() - lastStats > 250) {
    lastStats = performance.now();
    const upscaler = renderer.getUpscalerStatus();
    send("stats", {
      generation,
      stats: {
        ...stats,
        time,
        videoQueue: frames.length,
        videoBufferedUntil: frames.bufferedUntil,
        presentedVideoTime: frames.current ? frames.current.timestamp / 1e6 : undefined,
        maxVideoQueue: frames.peak,
        droppedVideo: frames.dropped,
        rendered: renderer.frames,
        glyphs: renderer.glyphs,
        atlasUploads: renderer.uploads,
        subtitleImages: renderer.subtitleImages?.length || 0,
        subtitleIndexing: scanning,
        hasVideo: !!frames.current,
        eof: flushed,
        renderer: renderer.backend,
        rendererLost,
        upscaler: {
          mode: upscaler.requestedMode,
          backend: upscaler.activeBackend,
          halfFloat: upscaler.halfFloat,
          upscaledFrames: upscaler.upscaledFrames,
          fallbackCount: upscaler.fallbackCount,
        },
      },
    });
  }
  schedulePump();
}
const methods = {
  async init({ canvas, width, height, scale, font, renderer: preference = "auto" }) {
    destroyed = false;
    rendererLost = false;
    await init();
    setEmojiPainter(paintEmoji);
    if (font) {
      fallbackFamily = setFallbackFont(new Uint8Array(font.data), font.index ?? 0);
    }
    media = await createMedia({
      printErr: (message) => send("log", { message }),
      readSource: (offset, dest, length) =>
        source.read(media, offset, dest, length),
    });
    const mode = String(preference || "auto").toLowerCase();
    if (mode !== "auto" && mode !== "webgpu" && mode !== "webgl2") {
      throw new Error(`Unsupported renderer preference: ${preference}`);
    }
    if (mode !== "webgl2") {
      try {
        const availableModes = Array.from(WebSrPlanner.availableModes());
        renderer = await WebGpuRenderer.create(canvas, {
          srPlannerFactory: (capsJson) => new WebSrPlanner(capsJson),
          availableModes,
          onDeviceLost: ({ message }) => {
            if (destroyed) return;
            rendererLost = true;
            loaded = false;
            frames.cancelWait();
            send("error", { message });
          },
        });
      } catch (error) {
        if (mode === "webgpu" || error?.canvasContextClaimed) throw error;
        send("log", { message: `WebGPU unavailable, falling back to WebGL2: ${error}` });
        renderer = null;
      }
    }
    if (!renderer) {
      if (mode === "webgpu") {
        throw new Error("WebGPU is unavailable in this browser");
      }
      renderer = new Renderer(canvas);
    }
    danmaku = new WebDanmaku();
    dpr = scale;
    renderer.size(width, height, 16, 9);
    return {
      renderer: renderer.backend,
      upscaler: renderer.getUpscalerStatus(),
    };
  },
  async open({
    input,
    epoch,
    hardwareDecode: hardware = true,
    rate,
    preferredAudioLanguages = [],
    preferredSubtitleLanguages = [],
  }) {
    hardwareDecode = hardware;
    // Player.open preserves rate across sources; keep the tempo side
    // in sync instead of silently resetting to pitch-shifted 1x audio.
    tempoRate =
      Number.isFinite(rate) && rate >= 0.25 && rate <= 4 ? rate : 1;
    loaded = false;
    scanning = false;
    scanFinished = false;
    generation = epoch;
    for (const key of Object.keys(stats)) stats[key] = 0;
    disposeDecoders();
    frames = new VideoFrames();
    renderer.clearVideo();
    source?.close();
    source = new Source();
    await source.open(input);
    await call("erika_open", ["number", "string"], [source.size, source.name]);
    info = JSON.parse(media.UTF8ToString(media._erika_info()));
    for (const track of info.tracks) {
      track.extra = media.HEAPU8.slice(
        track.extraPtr,
        track.extraPtr + track.extraSize,
      );
      delete track.extraPtr;
      delete track.extraSize;
    }
    // Reuse the fallback face Rust holds; each media open creates a new libass
    // library, so register it again without fetching a second packaged copy.
    const fallback = fallbackFont();
    if (fallback.length) {
      if (fallbackFamily) {
        media.ccall("erika_set_default_family", "number", ["string"], [fallbackFamily]);
      }
      bytesCall("erika_add_font", fallback, "fallback");
    }
    [videoTrack, videoConfig] = await chooseTrack(info.tracks.filter((t) => t.type === "video" && !t.attachedPic), true);
    [audioTrack, audioConfig] = await chooseTrack(rankAudioTracks(info.tracks, preferredAudioLanguages));
    makeDecoders();
    // Rank only playable tracks. A failed optional decoder should not
    // prevent opening another candidate or playing the video.
    const candidates = rankSubtitleTracks(
      info.tracks.filter((t) => t.subtitleSupported),
      preferredSubtitleLanguages,
    );
    const sub = candidates.find((track) => {
      if (media._erika_subtitle_select(track.id) >= 0) return true;
      track.subtitleSupported = false;
      send("log", { message: "Cannot initialize subtitle track " + track.id });
      return false;
    });
    pendingPackets.clear();
    eof = false;
    flushed = false;
    subtitleNextChange = 0;
    time = audioTime = seekTarget = 0;
    audioCoverage.reset(0);
    subtitleDirty = true;
    renderer.clearSubtitles();
    danmaku.load("[]");
    loaded = true;
    renderer.size(
      renderer.canvas.width,
      renderer.canvas.height,
      videoTrack.width,
      videoTrack.height,
    );
    schedulePump();
    return {
      ...info,
      container: info.container ?? null,
      videoTrack: videoTrack.id,
      audioTrack: audioTrack?.id ?? null,
      subtitleTrack: sub?.id ?? null,
      decoder: videoConfig.codec,
      backend: backend(videoConfig),
      audioBackend: audioTrack ? backend(audioConfig) : null,
      renderer: renderer.backend,
      hardwarePreference: videoConfig.hardwareAcceleration ?? "prefer-software",
    };
  },
  async setRate({ rate }) {
    if (!Number.isFinite(rate) || rate < 0.25 || rate > 4)
      throw new Error("Playback rate must be between 0.25 and 4");
    tempoRate = rate;
    tempoReset();
  },
  async seek({ seconds, epoch }) {
    send("log", { message: "web seek begin" });
    loaded = false;
    generation = epoch;
    seekTarget = time = audioTime = Math.max(0, seconds);
    audioCoverage.reset(time);
    disposeDecoders();
    pendingPackets.clear();
    eof = false;
    flushed = false;
    send("log", { message: "web seek demux" });
    await call("erika_seek", ["number", "number"], [time, videoTrack.id]);
    // The read-back misses cues that began before it; the first seek starts
    // the cue index that finds them. A network source is not read twice.
    scanning = source.local && !scanFinished;
    send("log", { message: "web seek decoder" });
    makeDecoders();
    danmaku.reset();
    renderer.clearSubtitles();
    subtitleDirty = true;
    loaded = true;
    schedulePump();
  },
  async audioTrack({ id, seconds, epoch }) {
    const track = info.tracks.find((t) => t.type === "audio" && t.id === id);
    if (id !== -1 && !track) throw new Error("Unknown audio track");
    try {
      [audioTrack, audioConfig] = await chooseTrack(track ? [track] : []);
    } catch (error) {
      // The host already reset its audio clock. Re-prime the previous track
      // with the new epoch even if the requested decoder could not be loaded.
      await methods.seek({ seconds, epoch });
      return { selectionError: String(error) };
    }
    await methods.seek({ seconds, epoch });
    return { audioTrack: audioTrack?.id ?? null, audioBackend: audioTrack ? backend(audioConfig) : null };
  },
  async subtitleTrack({ id, seconds, epoch }) {
    send("log", { message: "web subtitle select" });
    check(media._erika_subtitle_select(id ?? -1));
    send("log", { message: "web subtitle selected" });
    await methods.seek({ seconds, epoch });
  },
  async subtitles({ text }) {
    bytesCall("erika_subtitle_load", new TextEncoder().encode(text));
    renderer.clearSubtitles();
    subtitleDirty = true;
  },
  async font({ name, data }) {
    bytesCall("erika_add_font", data, name);
    danmaku.add_font(name, data);
    subtitleDirty = true;
  },
  async danmaku({ text }) {
    return danmaku.append(text);
  },
  async clearDanmaku() {
    if (typeof danmaku.clear === "function") danmaku.clear();
    else danmaku.load("[]");
  },
  async configure({ config }) {
    if (Number.isFinite(config.delay)) danmakuDelay = Math.max(-60, Math.min(60, config.delay));
    danmaku.configure(JSON.stringify(config), performance.now());
  },
  async subtitleOptions({ scale, supersampling, delay, layout }) {
    if (layout !== undefined) {
      if (layout !== "picture" && layout !== "output") throw new Error("Invalid subtitle layout");
      subtitleLayout = layout;
    }
    if (Number.isFinite(scale))
      subtitleScale = Math.max(0.25, Math.min(4, scale));
    if (supersampling !== undefined) subtitleSampling = supersampling ? 2 : 1;
    if (Number.isFinite(delay))
      subtitleDelay = Math.max(-600, Math.min(600, delay));
    subtitleDirty = true;
  },
  async sendDanmaku({ text, color, seconds }) {
    danmaku.send(
      text,
      Math.max(0, seconds + 0.2 - danmakuDelay),
      Number.isInteger(color) ? color & 0xffffff : undefined,
    );
  },
  async setUpscaler({ mode }) {
    if (!renderer) throw new Error("Renderer is not initialized");
    return renderer.setUpscaler(mode);
  },
  async loadUpscalerModel({ name, data }) {
    if (!renderer) throw new Error("Renderer is not initialized");
    return renderer.loadUpscalerModel(name, data);
  },
  async clearUpscalerModel() {
    if (!renderer) throw new Error("Renderer is not initialized");
    renderer.clearUpscalerModel();
  },
  async getUpscalerStatus() {
    if (!renderer) throw new Error("Renderer is not initialized");
    return renderer.getUpscalerStatus();
  },
  async capture({ width, seconds }) {
    if (!loaded) throw new Error("No media to capture");
    draw(seconds);
    if (!frames.current) throw new Error("No video frame at this time");
    const w = Math.max(1, Math.min(8192, width || renderer.width));
    const h = Math.max(1, Math.round(w * renderer.canvas.height / renderer.canvas.width));
    const target = new OffscreenCanvas(w, h);
    target.getContext("2d").drawImage(renderer.canvas, 0, 0, w, h);
    return target.convertToBlob({ type: "image/png" });
  },
  async close({ epoch }) {
    loaded = false;
    generation = epoch;
    disposeDecoders();
    source?.close();
    source = null;
    pendingPackets.clear();
    eof = flushed = scanning = scanFinished = false;
    media._erika_close();
    danmaku.load("[]");
    renderer.clearSubtitles();
    renderer.clearVideo();
    renderer.begin();
    renderer.end();
  },
  async destroy() {
    destroyed = true;
    loaded = false;
    scanning = scanFinished = false;
    generation++;
    disposeDecoders();
    source?.close();
    media?._erika_close();
    danmaku?.free();
    renderer?.destroy();
  },
};
onmessage = ({ data }) => {
  if (data.type === "tick") {
    try {
      audioTime = Math.max(seekTarget, data.audioTime);
      draw(data.time);
    } catch (e) {
      loaded = false;
      frames.cancelWait();
      send("error", { message: String(e) });
    } finally {
      // Feed the playable horizon back with the display acknowledgement.
      // At high frame rates an entire queue can drain between stats events.
      send("ticked", { generation, videoBufferedUntil: loaded ? frames.bufferedUntil : 0 });
    }
    return;
  }
  if (data.type === "resize") {
    dpr = data.scale;
    renderer?.size(
      data.width,
      data.height,
      videoTrack?.width || 16,
      videoTrack?.height || 9,
    );
    subtitleDirty = true;
    return;
  }
  const method = methods[data.type];
  if (!method) {
    send("reply", {
      requestId: data.requestId,
      error: `Unknown command ${data.type}`,
    });
    return;
  }
  const schedule = data.type === "capture" ? enqueueCapture :
    SR_METHODS.has(data.type) ? enqueueSr : enqueue;
  schedule(() => {
    if (destroyed && data.type !== "destroy") {
      throw new Error("Player is disposed");
    }
    return method(data);
  }).then(
    (result) => send("reply", { requestId: data.requestId, result }),
    (error) =>
      send("reply", { requestId: data.requestId, error: String(error) }),
  );
};
