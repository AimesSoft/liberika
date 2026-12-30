import { AudioSession } from "./audio.js";
import { AudioOutput } from "./audio_output.js";
export { AudioSession } from "./audio.js";
export { rankAudioTracks, rankSubtitleTracks } from "./track_selection.js";

// A page may only construct a worker from its own origin, so a worker script on
// another origin (a CDN copy of this package) is started through a same-origin
// blob module that imports it. The script still resolves its WASM files against
// its real URL.
function startWorker(workerURL) {
  // Bundlers recognise exactly this expression and bundle the worker with its
  // imports and WASM files; keep it in one piece.
  if (!workerURL && !crossOrigin(import.meta.url))
    return new Worker(new URL("./worker.js", import.meta.url), {
      type: "module",
    });
  const base = import.meta.url,
    url = new URL(workerURL ?? "./worker.js", workerURL ? document.baseURI : base);
  if (!crossOrigin(url)) return new Worker(url, { type: "module" });
  const shim = URL.createObjectURL(
    new Blob([`import ${JSON.stringify(url.href)};`], {
      type: "text/javascript",
    }),
  );
  const worker = new Worker(shim, { type: "module" }),
    release = () => URL.revokeObjectURL(shim);
  // The script is fetched after this returns; release the blob once it ran.
  worker.addEventListener("message", release, { once: true });
  worker.addEventListener("error", release, { once: true });
  return worker;
}
function crossOrigin(url) {
  const { protocol, origin } = new URL(url);
  return /^https?:$/.test(protocol) && origin !== globalThis.location?.origin;
}

/** liberika browser backend: one player owns demux, WebCodecs, libass, danmaku
 * and WebGPU (with automatic WebGL2 fallback) presentation. Serve this package
 * unchanged over HTTPS/localhost. */
export class Player extends EventTarget {
  static async create({
    canvas,
    volume = 1,
    audioSession,
    fallbackFont,
    renderer = "auto",
    workerURL,
  } = {}) {
    if (!canvas?.transferControlToOffscreen)
      throw new Error(
        "An HTML canvas with OffscreenCanvas support is required",
      );
    const player = new Player(canvas, volume, audioSession, workerURL);
    const offscreen = canvas.transferControlToOffscreen();
    try {
      const [initResult] = await Promise.all([
        player.request(
          "init",
          {
            canvas: offscreen,
            ...player.size(),
            font: fallbackFont,
            renderer,
          },
          [offscreen],
        ),
        player.audioOutput.ready,
      ]);
      player.renderer = initResult?.renderer || "webgl2";
      player.observe();
      return player;
    } catch (e) {
      await player.destroy();
      throw e;
    }
  }
  constructor(canvas, volume, audioSession, workerURL) {
    super();
    this.canvas = canvas;
    this.worker = startWorker(workerURL);
    this.pending = new Map();
    this.nextId = 1;
    this.generation = 0;
    this.rate = 1;
    this.playing = false;
    this.disposed = false;
    this.position = 0;
    this.info = null;
    this.renderer = "webgl2";
    this.stats = {};
    this.eof = false;
    this.audio = audioSession ?? new AudioSession();
    this.context = this.audio.context;
    this.audio.addEventListener("statechange", () => {
      if (this.disposed) return;
      this.audioOutput.setPlaying(this.audio.playing);
      if (this.playing === this.audio.playing) return;
      if (!this.audio.playing) this.position = this.currentTime;
      this.playing = this.audio.playing;
      this.dispatchEvent(new Event(this.playing ? "play" : "pause"));
    });
    this.audio.addEventListener("error", (event) => this.fail(event.detail));
    this.audio.addEventListener("blocked", () => this.dispatchEvent(new Event("playblocked")));
    this._volume = Math.max(0, Math.min(1, Number.isFinite(volume) ? volume : 1));
    this._muted = false;
    this._subtitleDelay = 0;
    this.gain = this.context.createGain();
    this.gain.gain.value = this._volume;
    this.gain.connect(this.context.destination);
    this.audioOutput = new AudioOutput({
      context: this.context,
      destination: this.gain,
      workerURL,
      onLog: (message) =>
        this.dispatchEvent(new CustomEvent("log", { detail: message })),
    });
    this.resetClock(0);
    this.worker.onmessage = (event) => this.message(event.data);
    this.worker.onerror = (event) => {
      this.broken = true;
      this.fail(new Error(event.message));
    };
  }
  size() {
    const r = this.canvas.getBoundingClientRect(),
      scale = Math.min(3, devicePixelRatio || 1);
    return {
      width: Math.max(1, Math.min(8192, Math.round(r.width * scale))),
      height: Math.max(1, Math.min(8192, Math.round(r.height * scale))),
      scale,
    };
  }
  observe() {
    this.observer = new ResizeObserver(() =>
      this.worker.postMessage({ type: "resize", ...this.size() }),
    );
    this.observer.observe(this.canvas);
    const tick = () => {
      if (this.disposed) return;
      const time = this.currentTime;
      if (!this.tickInFlight) {
        this.tickInFlight = true;
        this.worker.postMessage({ type: "tick", time, audioTime: this.audioOutput.consumedUntil });
      }
      this.dispatchEvent(new CustomEvent("timeupdate", { detail: time }));
      if (
        this.playing && this.eof &&
        this.info?.duration > 0 &&
        time >= this.info.duration - 0.025
      ) {
        this.pause();
        this.position = this.info.duration;
        this.dispatchEvent(new Event("ended"));
      }
      this.raf = requestAnimationFrame(tick);
    };
    this.raf = requestAnimationFrame(tick);
  }
  request(type, args = {}, transfer = []) {
    if (this.disposed) return Promise.reject(new Error("Player is disposed"));
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.worker.postMessage({ ...args, type, requestId: id }, transfer);
    });
  }
  message(data) {
    if (data.type === "ticked") {
      this.tickInFlight = false;
      if (data.generation === this.generation && data.videoBufferedUntil > this.videoBufferedUntil)
        this.videoBufferedUntil = data.videoBufferedUntil;
      return;
    }
    if (data.type === "reply") {
      const pending = this.pending.get(data.requestId);
      this.pending.delete(data.requestId);
      if (pending) {
        if (data.error) pending.reject(new Error(data.error));
        else pending.resolve(data.result);
      }
      return;
    }
    if (data.type === "audio") {
      if (data.generation === this.generation) this.scheduleAudio(data);
      return;
    }
    if (data.type === "audioHole") {
      if (data.generation === this.generation)
        this.audioOutput.fillHole(data.until);
      return;
    }
    if (data.type === "stats") {
      if (data.generation != null && data.generation !== this.generation) return;
      this.stats = data.stats;
      this.dispatchEvent(new CustomEvent("stats", { detail: data.stats }));
      return;
    }
    if (data.type === "eof" && data.generation === this.generation) {
      this.eof = true;
      this.audioOutput.markEof();
      return;
    }
    if (data.type === "error") {
      this.fail(new Error(data.message));
      return;
    }
    if (data.type === "log")
      this.dispatchEvent(new CustomEvent("log", { detail: data.message }));
  }
  fail(error) {
    this.pause();
    for (const p of this.pending.values()) p.reject(error);
    this.pending.clear();
    this.dispatchEvent(new CustomEvent("error", { detail: error }));
  }
  get audioAnchor() {
    return this.audioOutput.audioAnchor;
  }
  set audioAnchor(value) {
    this.audioOutput.audioAnchor = value;
  }
  get audioBufferedUntil() {
    return this.audioOutput.audioBufferedUntil;
  }
  set audioBufferedUntil(value) {
    this.audioOutput.audioBufferedUntil = value;
  }
  get audioBackend() {
    return this.audioOutput.mode;
  }
  resetClock(seconds) {
    this.position = seconds;
    this.stats = {};
    this.mediaAnchor = seconds;
    this.videoBufferedUntil = seconds;
    this.eof = false;
    this.audioOutput.reset(seconds, this.rate, this.generation);
  }
  scheduleAudio(chunk) {
    this.audioOutput.push(chunk);
  }
  get currentTime() {
    if (!this.playing) return this.position;
    return this.audioOutput.getCurrentTime({
      hasInfo: Boolean(this.info),
      hasAudioTrack: this.info?.audioTrack != null,
      videoBufferedUntil: Math.max(
        this.videoBufferedUntil || 0,
        this.stats.videoBufferedUntil || 0,
      ),
      duration: this.info?.duration || 0,
    });
  }
  async open(input, options = {}) {
    await this.pause();
    this.generation++;
    this.resetClock(0);
    this.info = null;
    this.stats = {};
    const info = await this.request("open", {
      input,
      epoch: this.generation,
      hardwareDecode: options.hardwareDecode !== false,
      rate: this.rate,
      preferredAudioLanguages: Array.isArray(options.preferredAudioLanguages)
        ? options.preferredAudioLanguages
        : [],
      preferredSubtitleLanguages: Array.isArray(options.preferredSubtitleLanguages)
        ? options.preferredSubtitleLanguages
        : [],
    });
    this.info = info;
    this.dispatchEvent(new CustomEvent("loaded", { detail: info }));
    return info;
  }
  async play() {
    if (!this.info) throw new Error("Open media before playing");
    this.audioOutput.setPlaying(true);
    this.audio.play();
  }
  async pause() {
    this.position = this.currentTime;
    this.playing = false;
    this.audioOutput.setPlaying(false);
    await this.audio.pause();
    this.dispatchEvent(new Event("pause"));
  }
  async seek(seconds) {
    if (!Number.isFinite(seconds) || seconds < 0)
      throw new Error("Invalid seek time");
    const playing = this.audio.wanted;
    await this.pause();
    this.generation++;
    this.resetClock(Math.min(seconds, this.info?.duration || seconds));
    await this.request("seek", {
      seconds: this.position,
      epoch: this.generation,
    });
    if (playing) await this.play();
  }
  async selectAudio(id) {
    if (!this.info) throw new Error("Open media before selecting audio");
    if (id != null && id !== -1 && !this.info.tracks.some((t) => t.type === "audio" && t.id === id))
      throw new Error("Unknown audio track");
    const playing = this.audio.wanted,
      seconds = this.currentTime;
    await this.pause();
    this.generation++;
    this.resetClock(seconds);
    const selected = await this.request("audioTrack", {
      id: id ?? -1,
      seconds,
      epoch: this.generation,
    });
    if (selected.selectionError) {
      if (playing) await this.play();
      throw new Error(selected.selectionError);
    }
    Object.assign(this.info, selected);
    if (playing) await this.play();
  }
  async selectSubtitle(id) {
    if (!this.info) throw new Error("Open media before selecting subtitles");
    if (id === -1) id = null;
    if (id != null && !this.info.tracks.some((t) => t.id === id && t.subtitleSupported))
      throw new Error("Unknown or unsupported subtitle track");
    const playing = this.audio.wanted,
      seconds = this.currentTime;
    await this.pause();
    this.generation++;
    this.resetClock(seconds);
    await this.request("subtitleTrack", {
      id,
      seconds,
      epoch: this.generation,
    });
    this.info.subtitleTrack = id;
    if (playing) await this.play();
  }
  addSubtitle(text) {
    return this.request("subtitles", { text: toASS(text) });
  }
  addDanmaku(text) {
    return this.request("danmaku", { text });
  }
  clearDanmaku() {
    return this.request("clearDanmaku");
  }
  sendDanmaku(text, color) {
    return this.request("sendDanmaku", { text, color, seconds: this.currentTime });
  }
  setUpscaler(mode) {
    return this.request("setUpscaler", { mode });
  }
  loadUpscalerModel(name, data) {
    const payload =
      typeof data === "string"
        ? new TextEncoder().encode(data)
        : new Uint8Array(data);
    return this.request("loadUpscalerModel", { name, data: payload });
  }
  clearUpscalerModel() {
    return this.request("clearUpscalerModel");
  }
  getUpscalerStatus() {
    return this.request("getUpscalerStatus");
  }
  capture(width) {
    return this.request("capture", { width, seconds: this.currentTime });
  }
  async close() {
    await this.pause();
    this.generation++;
    this.resetClock(0);
    this.info = null;
    this.stats = {};
    await this.request("close", { epoch: this.generation });
  }
  configureDanmaku(config) {
    return this.request("configure", { config });
  }
  setSubtitleLayout(layout) {
    return this.configureSubtitles({ layout });
  }
  configureSubtitles(config) {
    if (config?.layout !== undefined && !["picture", "output"].includes(config.layout)) {
      throw new Error("Invalid subtitle layout");
    }
    if (config && Number.isFinite(config.delay)) {
      this._subtitleDelay = Math.max(-600, Math.min(600, config.delay));
    }
    return this.request("subtitleOptions", config);
  }
  setSubtitleDelay(seconds) {
    if (!Number.isFinite(seconds)) throw new Error("Invalid subtitle delay");
    this._subtitleDelay = Math.max(-600, Math.min(600, seconds));
    return this.request("subtitleOptions", { delay: this._subtitleDelay });
  }
  getSubtitleDelay() {
    return this._subtitleDelay;
  }
  addFont(name, data) {
    return this.request("font", { name, data: new Uint8Array(data) });
  }
  get volume() {
    return this._volume;
  }
  get muted() {
    return this._muted;
  }
  _applyGain(target) {
    const param = this.gain?.gain;
    if (!param) return;
    const now = this.context.currentTime || 0;
    if (typeof param.cancelScheduledValues === "function") {
      param.cancelScheduledValues(now);
    }
    if (this.playing && typeof param.setTargetAtTime === "function") {
      param.setTargetAtTime(target, now, 0.005);
    } else {
      if (typeof param.setValueAtTime === "function") {
        param.setValueAtTime(target, now);
      }
      param.value = target;
    }
  }
  setVolume(volume) {
    if (!Number.isFinite(volume)) throw new Error("Invalid volume");
    this._volume = Math.max(0, Math.min(1, volume));
    this._applyGain(this._muted ? 0 : this._volume);
  }
  setMuted(muted) {
    this._muted = Boolean(muted);
    this._applyGain(this._muted ? 0 : this._volume);
  }
  getVolume() {
    return { volume: this._volume, muted: this._muted };
  }
  async setRate(rate) {
    if (!Number.isFinite(rate) || rate < 0.25 || rate > 4)
      throw new Error("Playback rate must be between 0.25 and 4");
    if (this.disposed) throw new Error("Player is disposed");
    // Reapplying the current rate would flush both decoders and seek. Allow
    // a request restoring it while a previous rate change is still in flight.
    if (!this.pending.size && rate === this.rate) return;
    if (!this.pending.size && !this.info) {
      this.rate = rate;
      return;
    }
    const time = this.currentTime;
    try {
      // Older custom workers lack the tempo bridge; their blocks then
      // arrive unstretched and the playbackRate path below still applies.
      // Assign rate only after the RPC: a tick recomputing currentTime
      // with the new rate against the old anchor would jump.
      await this.request("setRate", { rate });
    } catch {}
    this.rate = rate;
    await this.seek(time);
  }
  async destroy() {
    if (this.disposed) return;
    cancelAnimationFrame(this.raf);
    this.observer?.disconnect();
    await this.pause();
    try {
      if (!this.broken) await this.request("destroy");
    } finally {
      this.disposed = true;
      this.audioOutput.destroy();
      this.worker.terminate();
      for (const p of this.pending.values())
        p.reject(new Error("Player disposed"));
      this.pending.clear();
      await this.audio.destroy();
    }
  }
}
// Keep full ASS scripts intact. Plain SRT/WebVTT use libass too, with literal
// braces escaped so subtitle text cannot accidentally become ASS overrides.
export function toASS(text) {
  if (/^\s*\[Script Info\]/im.test(text)) return text;
  const stamp = (value) => {
    const parts = value.replace(",", ".").split(":").map(Number);
    const seconds = parts.reduce((a, b) => a * 60 + b, 0);
    if (!Number.isFinite(seconds))
      throw new Error("Invalid subtitle timestamp");
    return `${Math.floor(seconds / 3600)}:${String(Math.floor(seconds / 60) % 60).padStart(2, "0")}:${(seconds % 60).toFixed(2).padStart(5, "0")}`;
  };
  const events = [];
  for (const block of text.replace(/\r/g, "").split(/\n\s*\n/)) {
    const lines = block.split("\n"),
      i = lines.findIndex((l) => l.includes("-->"));
    if (i < 0) continue;
    const match = /^\s*([\d:.,]+)\s+-->\s+([\d:.,]+)/.exec(lines[i]);
    if (!match) continue;
    const body = lines
      .slice(i + 1)
      .join("\\N")
      .replace(/<[^>]*>/g, "")
      .replace(/[{}]/g, "");
    events.push(
      `Dialogue: 0,${stamp(match[1])},${stamp(match[2])},Default,,0,0,0,,${body}`,
    );
  }
  if (!events.length)
    throw new Error("No ASS, SRT or WebVTT subtitle cues found");
  return `[Script Info]\nScriptType: v4.00+\nPlayResX: 1280\nPlayResY: 720\nWrapStyle: 0\n[V4+ Styles]\nFormat: Name,Fontname,Fontsize,PrimaryColour,SecondaryColour,OutlineColour,BackColour,Bold,Italic,Underline,StrikeOut,ScaleX,ScaleY,Spacing,Angle,BorderStyle,Outline,Shadow,Alignment,MarginL,MarginR,MarginV,Encoding\nStyle: Default,sans-serif,36,&H00FFFFFF,&H00FFFFFF,&H00000000,&H80000000,0,0,0,0,100,100,0,0,1,2,1,2,20,20,30,1\n[Events]\nFormat: Layer,Start,End,Style,Name,MarginL,MarginR,MarginV,Effect,Text\n${events.join("\n")}\n`;
}
