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
import { supportedAudio, supportedVideo, videoPacketGate } from "./codecs.js";
import { rankAudioTracks, rankSubtitleTracks } from "./track_selection.js";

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
let frames = [],
  currentFrame = null,
  time = 0,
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
  scheduled = false;
let packet = null,
  pendingPackets = [],
  seekTarget = 0,
  lastStats = 0,
  decodeError = null,
  subtitleDirty = true,
  subtitleNextChange = 0,
  subtitleScale = 1,
  subtitleSampling = 2,
  subtitleDelay = 0,
  dpr = 1,
  danmakuDelay = 0,
  hardwareDecode = true;
const stats = {
  decodedVideo: 0,
  decodedAudio: 0,
  droppedVideo: 0,
  packets: 0,
  maxVideoQueue: 0,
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
  if (message)
    send(
      "audio",
      { generation, ...message },
      message.planes.map((p) => p.buffer),
    );
  tempoReset();
}
const enqueue = (fn) => {
  const task = queue.then(fn);
  queue = task.catch(() => {});
  return task;
};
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
  tempoReset();
  for (const d of [video, audio]) if (d && d.state !== "closed") d.close();
  video = audio = null;
  for (const f of frames) f.close();
  frames = [];
  currentFrame?.close();
  currentFrame = null;
}
function makeDecoders() {
  const epoch = generation;
  decodeError = null;
  acceptVideoPacket = videoPacketGate(videoTrack);
  video = new VideoDecoder({
    output(frame) {
      if (epoch !== generation) {
        frame.close();
        return;
      }
      frames.push(frame);
      frames.sort((a, b) => a.timestamp - b.timestamp);
      stats.decodedVideo++;
      stats.maxVideoQueue = Math.max(stats.maxVideoQueue, frames.length);
    },
    error(error) {
      if (epoch !== generation) return;
      decodeError = error;
      send("error", { message: `Video decoder: ${error}` });
    },
  });
  video.configure(videoConfig);
  if (audioTrack) {
    audio = new AudioDecoder({
      output(data) {
        try {
          if (epoch !== generation) return;
          const start = data.timestamp / 1e6,
            end = start + data.numberOfFrames / data.sampleRate;
          if (end <= seekTarget) return;
          const skip = Math.max(
              0,
              Math.ceil((seekTarget - start) * data.sampleRate),
            ),
            count = data.numberOfFrames - skip;
          if (count <= 0) return;
          const planes = [];
          for (let ch = 0; ch < data.numberOfChannels; ch++) {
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
          }
          stats.decodedAudio++;
        } finally {
          data.close();
        }
      },
      error(error) {
        if (epoch !== generation) return;
        decodeError = error;
        send("error", { message: `Audio decoder: ${error}` });
      },
    });
    audio.configure(audioConfig);
  }
}
async function selectTracks(videoId, audioId, preferredAudioLanguages = []) {
  const videos = info.tracks.filter(
    (t) => t.type === "video" && (videoId == null || t.id === videoId),
  );
  let errors = [];
  videoTrack = null;
  for (const t of videos) {
    try {
      videoConfig = await supportedVideo(t, globalThis.VideoDecoder, hardwareDecode);
      videoTrack = t;
      break;
    } catch (e) {
      errors.push(String(e));
    }
  }
  if (!videoTrack) throw new Error(errors.join("; ") || "No video track");
  audioTrack = null;
  if (
    audioId != null &&
    audioId !== -1 &&
    !info.tracks.some((t) => t.type === "audio" && t.id === audioId)
  )
    throw new Error("Unknown audio track");
  const audios =
    audioId == null
      ? rankAudioTracks(info.tracks, preferredAudioLanguages)
      : info.tracks.filter((t) => t.type === "audio" && t.id === audioId);
  errors = [];
  if (audioId !== -1)
    for (const t of audios) {
      try {
        audioConfig = await supportedAudio(t);
        audioTrack = t;
        break;
      } catch (e) {
        errors.push(String(e));
      }
    }
  if (audioId !== -1 && audios.length && !audioTrack)
    throw new Error(errors.join("; "));
}
function schedulePump() {
  if (scheduled || !loaded || (eof && !scanning) || decodeError) return;
  scheduled = true;
  // Timer, not a microtask: a self-rescheduling microtask pump would
  // starve worker messages (seek/open) forever. The macrotask yield
  // per slice is load-bearing for fairness.
  setTimeout(() => {
    scheduled = false;
    enqueue(pump).catch((e) => {
      decodeError = e;
      send("error", { message: String(e) });
    });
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
      const chunk = { timestamp: p.timestamp, type: p.type, data: p.data };
      if (p.duration > 0) chunk.duration = p.duration;
      video.decode(new EncodedVideoChunk(chunk));
    } else if (audio) {
      // The demuxer read back 5s for video keyframes/subtitles; don't
      // spend decoder time on audio that ends well before the seek
      // target (50 ms of priming is enough for the decoder). At high
      // rates this preroll otherwise starves the first stretched
      // blocks and opens a startup gap.
      if (p.timestamp + (p.duration || 100000) < (seekTarget - 0.1) * 1e6) return;
      const chunk = { timestamp: p.timestamp, type: "key", data: p.data };
      if (p.duration > 0) chunk.duration = p.duration;
      audio.decode(new EncodedAudioChunk(chunk));
    }
  };
  // Caps are per-stream: a full video queue must not starve audio (and
  // vice versa). Capped packets are held in a bounded pending queue
  // while the pump keeps reading for packets of the other stream;
  // previously one held packet blocked the sequential demuxer and
  // starved audio for seconds at high rates.
  const capped = (p) =>
    p.stream === audioTrack?.id
      ? (audio?.decodeQueueSize || 0) >= 16 * queueScale * queueScale
      : frames.length >= 16 || video.decodeQueueSize >= 8 * queueScale;
  const ahead = (p) => p.timestamp / 1e6 > time + lookahead;
  let loops = 0;
  while (loaded && !eof && loops++ < 64 * budget && performance.now() < deadline) {
    // Feed the oldest held packet that may go: not capped, not ahead
    // of the window, and no older held packet of the same stream
    // (per-stream order is a decoder invariant — feeding a newer
    // video packet first breaks reference chains).
    let heldIdx = -1;
    for (let i = 0; i < pendingPackets.length; i++) {
      const q = pendingPackets[i];
      if (ahead(q)) return scan(deadline);
      if (capped(q)) continue;
      if (pendingPackets.slice(0, i).some((o) => o.stream === q.stream))
        continue;
      heldIdx = i;
      break;
    }
    if (heldIdx >= 0) {
      const [held] = pendingPackets.splice(heldIdx, 1);
      feed(held);
      continue;
    }
    if (!packet) {
      const result = await call("erika_read");
      if (!result) {
        eof = true;
        break;
      }
      stats.packets++;
      if (result === 2) {
        // erika_read added a packet to the selected ASS track. It may
        // overlap the current cue or arrive after the last known boundary.
        subtitleNextChange = 0;
        continue;
      }
      const stream = media._erika_packet_stream(),
        size = media._erika_packet_size(),
        ptr = media._erika_packet_data();
      if (stream !== videoTrack.id && stream !== audioTrack?.id) continue;
      packet = {
        stream,
        timestamp: Math.round(media._erika_packet_time()),
        duration: Math.max(0, Math.round(media._erika_packet_duration())),
        type: media._erika_packet_key() ? "key" : "delta",
        data: media.HEAPU8.slice(ptr, ptr + size),
      };
    }
    if (ahead(packet)) return scan(deadline);
    if (
      capped(packet) ||
      pendingPackets.some((q) => q.stream === packet.stream)
    ) {
      if (pendingPackets.length >= 32) return scan(deadline);
      pendingPackets.push(packet);
      packet = null;
      continue;
    }
    const p = packet;
    packet = null;
    feed(p);
  }
  if (eof && !flushed) {
    flushed = true;
    if (packet) {
      feed(packet);
      packet = null;
    }
    while (pendingPackets.length) feed(pendingPackets.shift());
    await Promise.all([video.flush(), audio?.flush()]);
    tempoFlush();
    send("eof", { generation });
  } else if (eof) await scan(deadline);
  else schedulePump();
}
// Only cache the boundaries of events already known to libass. The demux
// pump invalidates them as new subtitle data arrives, even while paused.
function updateSubtitles() {
  if (demuxBusy) return;
  const seconds = Math.max(0, time - subtitleDelay);
  if (!subtitleDirty && seconds * 1000 < subtitleNextChange) return;
  const head = media._erika_subtitle_render(
    seconds,
    Math.round(renderer.width * subtitleSampling),
    Math.round(renderer.height * subtitleSampling),
    subtitleScale,
  );
  if (subtitleDirty || media._erika_subtitle_changed()) {
    renderer.updateSubtitles(media, head, subtitleSampling);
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
  let chosen = null;
  while (frames.length && frames[0].timestamp / 1e6 <= time + 0.008) {
    if (chosen) {
      chosen.close();
      stats.droppedVideo++;
    }
    chosen = frames.shift();
  }
  if (chosen) {
    currentFrame?.close();
    currentFrame = chosen;
    renderer.upload(chosen);
  }
  if (
    !currentFrame &&
    frames.length &&
    frames[0].timestamp / 1e6 < seekTarget + 0.1
  ) {
    currentFrame = frames.shift();
    renderer.upload(currentFrame);
  }
  renderer.begin();
  try {
    updateSubtitles();
    renderer.subtitles();
    renderer.danmaku(
      danmaku.frame(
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
      stats: {
        ...stats,
        time,
        videoQueue: frames.length,
        videoBufferedUntil: Math.max(
          seekTarget,
          ...[currentFrame, ...frames]
            .filter(Boolean)
            .map((f) => (f.timestamp + (f.duration || 41667)) / 1e6),
        ),
        rendered: renderer.frames,
        glyphs: renderer.glyphs,
        atlasUploads: renderer.uploads,
        subtitleImages: renderer.subtitleImages?.length || 0,
        subtitleIndexing: scanning,
        hasVideo: !!currentFrame,
        eof,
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
    await selectTracks(null, null, preferredAudioLanguages);
    makeDecoders();
    const embeddedSubs = info.tracks.filter(
      (t) => t.type === "subtitle" && ["ass", "ssa"].includes(t.codec),
    );
    const sub = rankSubtitleTracks(embeddedSubs, preferredSubtitleLanguages)[0] ?? null;
    check(media._erika_subtitle_select(sub?.id ?? -1));
    packet = null;
    pendingPackets.length = 0;
    eof = false;
    flushed = false;
    subtitleNextChange = 0;
    time = seekTarget = 0;
    subtitleDirty = true;
    renderer.clearSubtitles();
    renderer.hasVideo = false;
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
      backend: "webcodecs",
      renderer: renderer.backend,
      hardwarePreference: videoConfig.hardwareAcceleration,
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
    generation = epoch;
    seekTarget = time = Math.max(0, seconds);
    disposeDecoders();
    packet = null;
    pendingPackets.length = 0;
    eof = false;
    flushed = false;
    send("log", { message: "web seek demux" });
    await call("erika_seek", ["number"], [Math.max(0, time - 5)]);
    // The read-back misses cues that began before it; the first seek starts
    // the cue index that finds them. A network source is not read twice.
    scanning = source.local && !scanFinished;
    send("log", { message: "web seek decoder" });
    makeDecoders();
    danmaku.reset();
    renderer.clearSubtitles();
    subtitleDirty = true;
    schedulePump();
  },
  async audioTrack({ id, seconds, epoch }) {
    await selectTracks(videoTrack.id, id);
    await methods.seek({ seconds, epoch });
    return audioTrack?.id ?? null;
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
  async subtitleOptions({ scale, supersampling, delay }) {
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
    packet = null;
    pendingPackets.length = 0;
    eof = flushed = scanning = scanFinished = false;
    media._erika_close();
    danmaku.load("[]");
    renderer.clearSubtitles();
    renderer.hasVideo = false;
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
      draw(data.time);
    } catch (e) {
      loaded = false;
      send("error", { message: String(e) });
    } finally {
      send("ticked");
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
  const schedule = SR_METHODS.has(data.type) ? enqueueSr : enqueue;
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
