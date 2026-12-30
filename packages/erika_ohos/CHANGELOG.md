# Changelog

## 0.4.0 - 2026-12-31

- `ErikaOpenOptions.httpProxy` (`'http://host:port'`) sends an open's HTTP(S)
  requests through a proxy. Loopback hosts are never proxied.
- `ErikaPlayer.setSubtitleLayout(ErikaSubtitleLayout.Output)` places subtitles
  relative to the full output, including black bars.
- The native runtime opens HLS playlists over HTTP(S), including URLs without a
  file extension, ranks the initial audio and subtitle tracks by language and
  role, and keeps audio playing while rendering stalls.

## 0.3.9 - 2026-12-09

- The ArkTS SDK covers playback, subtitles, danmaku, export and diagnostics,
  aligned with the Flutter, Web and C ABI JSON surfaces; exports run off the
  caller's thread (#281).
- Align with the 0.3.9 native runtime: HTTP sources seek and resume past 2 GiB
  on origins that reject large bounded Ranges, HTTP uses the local 120 ms audio
  lead, and wide ASS subtitle frames no longer crash wgpu.

## 0.3.8 - 2026-11-20

- Align with the 0.3.8 native runtime: HTTP sources resume stalled reads and
  honour bounded `Retry-After`; subtitle and danmaku rendering use less CPU.
  The ArkTS API is unchanged.

## 0.3.7 - 2026-11-13

- Align with the 0.3.7 native runtime: Bilibili mode 7 advanced comments and
  corrected whole-comment opacity in wgpu. The ArkTS API is unchanged.

## 0.3.6 - 2026-11-07

- Align with the 0.3.6 release: color emoji in danmaku, and system fonts first for
  missing glyphs. See the core changelog.

## 0.3.5 - 2026-11-07

- Align with the 0.3.5 patch release. No OpenHarmony behavior changes.

## 0.3.4 - 2026-11-06

- Presenter operations now run on a serialized native owner. Existing synchronous
  APIs, including `renderTick()`, remain available; `startRendering()` enables a
  native frame clock and ArkUI event callbacks. `stopRendering()` restores manual
  scheduling, and `setFrameTrace()` enables hilog ownership/slow-tick diagnostics.
  Dispose joins native work before releasing its NativeWindow. The legacy
  `ErikaOhosPlayerFromId` symbol now returns null to prevent raw-handle escape.
- Added `ErikaPlayer.setUpscaler`, `loadUpscalerModel` and `clearUpscalerModel`
  to load a custom super-resolution network (Erika `.esr` or an FSRCNNX /
  Anime4K CNN mpv hook shader, supplied by the host); select it with
  `setUpscaler(64)`.

## 0.3.3 - 2026-11-01

- Version aligned with liberika 0.3.3; the header adds `erika_presenter_set_muted`. No ArkTS API changes.

## 0.3.2 - 2026-10-31

- Version aligned with liberika 0.3.2; no OpenHarmony changes.

## 0.3.1 - 2026-10-31

- Fixed text subtitles rendering as solid rectangles by enabling libass and
  building its text dependencies (#180).
- Native runtime 0.3.1: opening at a position, the media's end reported,
  a subtitle delay and the current subtitle text through `invokeJson`,
  danmaku capture and native frame texture export (#175).

## 0.3.0 - 2026-10-25

### Default behavior changes

- Enabled subtitle and danmaku supersampling by default; explicit opt-out
  settings remain available.
- Software video decoding now uses FFmpeg frame/slice threading by default;
  `ERIKA_VIDEO_DECODE_THREADS=1` restores single-threaded decoding.

### Playback and SDK updates

- Added native diagnostics, redacted logs, discoverable JSON invocation and
  headless frame export, including sessions and HDR-to-SDR tone mapping.
- Exposed container chapters through presenter JSON (`chapters`, #172).
- Fixed paused seek and subtitle-track switching, including active long cues
  (#171), and kept pending pause intent during asynchronous playback changes.
- Added playback-start failure reasons to traces and handle ordinary HTTP tail
  failures as EOF without masking range/entity verification errors (#169).
- Bounded system fallback-font memory while preserving visible glyphs (#173).
- Improved wgpu compatibility with GLES varying limits and avoided unsupported
  cooperative-matrix discovery on HarmonyOS emulators.
- Updated to the matching 0.3.0 native runtime. The project is now named
  liberika; the ArkTS/OHPM package remains `erika`. iOS/tvOS optional-symbol
  linking is fixed in the shared native release (#170).


## 0.2.1

- Added `httpBackBufferBytes` to `ErikaOpenOptions`, forwarding the HTTP(S)
  rewind budget through the presenter JSON bridge.
- Updated to the matching v0.2.1 native runtime with software decoding fallback
  and cancellable HTTP source and demux teardown.

## 0.1.9

- Published the ArkTS/OHPM package with the matching v0.1.9 native runtime.
- Added `videoAlphaMode` propagation through the ArkTS wrapper and N-API
  bridge while preserving opaque playback as the default.
- Synchronized the OpenHarmony wrapper header with the C API and validated
  HAR installation and consumer HAP builds.

## 0.1.8

- Updated the native runtime with audio-clock recovery after render stalls,
  smooth playback-rate transitions, audio-track startup fallback, and stable
  danmaku placement across planner windows.

- Added HTTP headers and per-open read-ahead tuning to `ErikaPlayer.open`.

## 0.1.7

- Initial ArkTS/OHPM package scaffold.
- Added native N-API presenter bridge for OpenHarmony arm64.
- Added surface attachment, playback control, render ticks, events, screenshots,
  and subtitle memory-font registration.
