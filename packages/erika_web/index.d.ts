export interface DanmakuOptions {
  enabled?: boolean;
  fontSize?: number;
  opacity?: number;
  area?: number;
  duration?: number;
  delay?: number;
  speed?: number;
  supersampling?: boolean;
  blockTop?: boolean;
  blockBottom?: boolean;
  blockScroll?: boolean;
  blockWords?: string[];
  mergeDuplicates?: boolean;
  /** Paint each comment in a stable color from the colorful sending palette. */
  randomColors?: boolean;
}
export interface Track {
  id: number;
  type: "video" | "audio" | "subtitle" | "attachment" | string;
  codec: string;
  codecTag?: number;
  attachedPic?: boolean;
  /** Present on embedded subtitle tracks. True when this build can render the codec. */
  subtitleSupported?: boolean;
  name: string;
  language: string;
  width: number;
  height: number;
  sampleRate: number;
  channels: number;
  profile: number;
  level: number;
  bitDepth: number;
  extra: Uint8Array;
}
export type RendererPreference = "auto" | "webgpu" | "webgl2";
export type RendererBackend = "webgpu" | "webgl2";
export type UpscalerMode =
  | "off"
  | "fsr1"
  | "artcnn_c4f16"
  | "artcnn_c4f16_ds"
  | "artcnn_c4f16_dn"
  | "artcnn_c4f32"
  | "artcnn_c4f32_ds"
  | "artcnn_c4f32_dn"
  | "anime4k_s"
  | "anime4k_m"
  | "anime4k_l"
  | "anime4k_vl"
  | "anime4k_ul"
  | "anime4k_denoise_s"
  | "anime4k_denoise_m"
  | "anime4k_denoise_l"
  | "anime4k_denoise_vl"
  | "anime4k_denoise_ul"
  | "custom"
  | number;
export interface UpscalerStatus {
  requestedMode: string;
  activeBackend: "off" | "building" | "compute" | "inactive" | "unsupported";
  supported: boolean;
  halfFloat: boolean;
  fallbackCount: number;
  upscaledFrames: number;
  lastError: string | null;
  availableModes: string[];
}
export interface CustomUpscalerModelInfo {
  name: string;
  layers: number;
  macsPerPixel: number;
  parameters: number;
}
export interface ContainerInfo {
  format: string | null;
  bitRate: number | null;
}
export interface MediaInfo {
  duration: number;
  tracks: Track[];
  chapters: { title: string; start: number; end: number | null }[];
  container?: ContainerInfo | null;
  videoTrack: number;
  audioTrack: number | null;
  subtitleTrack: number | null;
  decoder: string;
  /** Decoder of the selected video track. */
  backend: "webcodecs" | "ffmpeg-wasm";
  audioBackend: "webcodecs" | "ffmpeg-wasm" | null;
  renderer: RendererBackend;
  /** A browser hint, not proof that hardware decoding was selected. */
  hardwarePreference: string;
}
export interface PlayerStats {
  time?: number;
  decodedVideo?: number;
  decodedAudio?: number;
  /** Late or excess decoded pictures skipped during playback. Excludes decoder preroll. */
  droppedVideo?: number;
  /** Media timestamp of the displayed picture, in seconds. */
  presentedVideoTime?: number;
  videoBufferedUntil?: number;
  videoQueue?: number;
  maxVideoQueue?: number;
  rendered?: number;
  glyphs?: number;
  atlasUploads?: number;
  subtitleImages?: number;
  /** True while supported embedded subtitle packets of a local file are indexed
   * after its first seek; until then a seek can miss a cue that began more
   * than five seconds before its target. */
  subtitleIndexing?: boolean;
  hasVideo?: boolean;
  eof?: boolean;
  renderer?: RendererBackend;
  rendererLost?: boolean;
  upscaler?: {
    mode: string;
    backend: UpscalerStatus["activeBackend"];
    halfFloat: boolean;
    upscaledFrames: number;
    fallbackCount: number;
  };
}
/** Prepare before opening a file picker or deferring playback through WASM.
 * Player takes ownership of this session and closes it on destroy(). */
export class AudioSession extends EventTarget {
  constructor();
  readonly context: AudioContext;
  readonly wanted: boolean;
  readonly playing: boolean;
  destroy(): Promise<void>;
}
/** Events: loaded(MediaInfo), stats(PlayerStats), timeupdate(number), error(Error),
 * log(string) are CustomEvents; play, pause, playblocked and ended are Events. */
export class Player extends EventTarget {
  static create(options: {
    canvas: HTMLCanvasElement;
    volume?: number;
    audioSession?: AudioSession;
    /** Stands in for text no font covers, in a package built without its own. */
    fallbackFont?: { data: ArrayBuffer | Uint8Array; index?: number };
    /** Presentation backend: "auto" prefers WebGPU and falls back to WebGL2. */
    renderer?: RendererPreference;
    /** Where the page hosts this package's `worker.js`, next to the other
     * runtime files. Defaults to the copy beside `index.js`. */
    workerURL?: string | URL;
  }): Promise<Player>;
  private constructor();
  readonly currentTime: number;
  readonly playing: boolean;
  readonly volume: number;
  readonly muted: boolean;
  readonly info: MediaInfo | null;
  readonly renderer: RendererBackend;
  readonly stats: PlayerStats;
  open(
    source: File | Blob | string,
    options?: {
      hardwareDecode?: boolean;
      preferredAudioLanguages?: string[];
      preferredSubtitleLanguages?: string[];
    },
  ): Promise<MediaInfo>;
  /** Requests playback without blocking commands on browser audio permission.
   * The play event confirms the clock started; trusted input retries activation. */
  play(): Promise<void>;
  pause(): Promise<void>;
  seek(seconds: number): Promise<void>;
  selectAudio(id: number | null): Promise<void>;
  selectSubtitle(id: number | null): Promise<void>;
  addSubtitle(assSrtOrVtt: string): Promise<void>;
  addDanmaku(xmlOrJson: string): Promise<number>;
  clearDanmaku(): Promise<void>;
  /** Shows the viewer's own comment, bordered; `color` is 0xRRGGBB (white by default). */
  sendDanmaku(text: string, color?: number): Promise<void>;
  /** Selects a WebGPU compute super-resolution mode (ArtCNN, Anime4K, FSR 1.0, or custom). */
  setUpscaler(mode: UpscalerMode): Promise<UpscalerStatus>;
  /** Loads a custom .esr network or mpv hook shader (FSRCNNX / Anime4K GLSL) for "custom" mode. */
  loadUpscalerModel(
    name: string,
    data: ArrayBuffer | Uint8Array | string,
  ): Promise<CustomUpscalerModelInfo>;
  clearUpscalerModel(): Promise<void>;
  getUpscalerStatus(): Promise<UpscalerStatus>;
  /** Waits for a picture at the current position. A new seek or close can
   * cancel a pending capture. */
  capture(width?: number): Promise<Blob>;
  close(): Promise<void>;
  addFont(name: string, data: ArrayBuffer | Uint8Array): Promise<void>;
  configureDanmaku(options: DanmakuOptions): Promise<void>;
  /** Use the video picture (default) or the full canvas including the black bars. */
  setSubtitleLayout(layout: "picture" | "output"): Promise<void>;
  configureSubtitles(options: {
    layout?: "picture" | "output";
    scale?: number;
    supersampling?: boolean;
    delay?: number;
  }): Promise<void>;
  /** Shows subtitles later (positive seconds) or earlier (negative); clamped to ±600 s. */
  setSubtitleDelay(seconds: number): Promise<void>;
  getSubtitleDelay(): number;
  setVolume(volume: number): void;
  setMuted(muted: boolean): void;
  getVolume(): { volume: number; muted: boolean };
  /** Changes playback speed while preserving pitch (SoundTouch tempo in the worker). */
  setRate(rate: number): Promise<void>;
  destroy(): Promise<void>;
}
export function toASS(text: string): string;
export function rankAudioTracks<T extends Partial<Track>>(tracks: T[], preferredLanguages?: string[]): T[];
export function rankSubtitleTracks<T extends Partial<Track> & { external?: boolean; preferred?: boolean }>(
  tracks: T[],
  preferredLanguages?: string[],
): T[];
