# Browser playback: MKV, ASS fonts and danmaku

[中文](web.zh.md) | English | [日本語](web.ja.md)

liberika has a browser build containing the existing Rust danmaku engine, the
repository's patched libass with FreeType/HarfBuzz/FriBidi, and a reduced FFmpeg
build for container demuxing. `Player` owns the entire pipeline. Applications
supply a canvas and media source; no separate subtitle or danmaku library is
required.

The backend is integrated into the **Erika Web application**, including its
playback controls, track selection, chapters, screenshots and danmaku settings.
Release 0.4.0 includes `liberika-web-0.4.0.zip`, a complete browser runtime and
`index.html` demo with SHA-256 recorded in `SHA256SUMS`. Extract the whole archive
and serve it over HTTPS or localhost. It is separate from the native bundles.
The same runtime is published to npm as `@aimessoft/liberika-web`, and source builds
remain available.

The [0.4.0 Release](https://github.com/AimesSoft/liberika/releases/tag/v0.4.0)
also includes `liberika-web-nofont-0.4.0.zip`. This variant requires the host to
provide font bytes through `Player.create({ canvas, fallbackFont: { data, index } })`;
the WASM subtitle/text pipeline cannot load installed system font files automatically. Choose the full archive
when the page does not supply a fallback font.

Since 0.3.6, danmaku renders color emoji through the browser’s own color fonts
and canvas text renderer; libass subtitle emoji remain monochrome. The current source also supports
Bilibili mode 7 multiline text, Z rotation, motion delays, polyline paths and
independent alpha ramps. Import skips code (8) and BAS (9). See
[danmaku formats](danmaku_architecture.en.md).

## MKV subtitles and attached fonts

The browser reads the original container. FFmpeg in WASM discovers its streams
and font attachments, feeds ASS/SSA headers and timed packets into libass, and
registers the attached font data. libass renders the script's fonts, positioning,
outlines and effects. A server can deliver the original MKV with HTTP Range;
this path needs no server-side subtitle extraction, text conversion or subtitle
burn-in. Local files use the same pipeline without a media server.

Subtitles and danmaku share the playback clock and final compositor. Subtitle
rendering uses libass; danmaku parsing, shaping, layout and collision avoidance
reuse the native Rust engine. Both remain inside liberika, so the host controls
one `Player` and one canvas. Subtitle and danmaku supersampling are both enabled
by default at 2x resolution, keeping their displayed size and the video resolution.
Disable them independently with `player.configureSubtitles({ supersampling: false })`
and `player.configureDanmaku({ supersampling: false })`; omitting the field preserves
the current setting.

| Stage | Browser implementation |
|---|---|
| Read and demux | Worker reads File/Blob chunks or HTTP ranges; FFmpeg WASM extracts packets, tracks, chapters and attachments |
| Decode audio/video | WebCodecs first, then FFmpeg WASM per unsupported track |
| Render subtitles | Patched libass + FreeType/HarfBuzz/FriBidi in WASM, including MKV font attachments |
| Render danmaku | Native Rust DFM engine compiled to WASM |
| Synchronize and present | Web Audio output and media clock; WebGPU (with automatic WebGL2 fallback) composes video, compute super-resolution, subtitles and danmaku |

Codec configuration is checked at runtime, including profile and dimensions.
`open(source, { hardwareDecode: false })` requests `prefer-software`; the default
tries `prefer-hardware`, then `no-preference`. These are browser preferences;
`info.hardwarePreference` reports the request, not the selected hardware.
If a track has no WebCodecs mapping or fails the capability check, the worker
loads `software.wasm` on demand (about 2.9 MiB before compression) and reuses it
across opens. A supported video track can stay on WebCodecs while FFmpeg decodes
the audio. `info.backend` and `info.audioBackend` report `webcodecs` or
`ffmpeg-wasm` for video and audio respectively. With audio disabled,
`info.audioBackend` is `null`. Playback fails if neither decoder supports a
required track. Errors during playback do not trigger a decoder switch.

## Build

Prerequisites: Rust (see workspace rust-version), Node, Python 3, CMake, Meson,
Ninja, make, pkg-config, Emscripten **4.0.23**, wasm-bindgen-cli **0.2.130**.

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130 --locked
# Install locally; nothing is added to the shell's startup files.
git clone https://github.com/emscripten-core/emsdk.git target/web-tools/emsdk
target/web-tools/emsdk/emsdk install 4.0.23
target/web-tools/emsdk/emsdk activate 4.0.23
cargo run -p xtask -- web build
python3 scripts/serve_web.py
```

The build fetches the pinned native sources using the existing xtask dependency
manager, applies the same libass patches, compiles all text dependencies and
FFmpeg, builds the Rust WASM, and emits the complete package in `target/web/`.
An existing activated SDK can be supplied with `EMSDK` or `emcc` on PATH.
`web build --skip-native` rebuilds the bridge, Rust and browser package while
reusing previously built Web C libraries. Native dependency outputs remain in
their existing directories; Web libraries live in `target/web-build`.

Open `http://127.0.0.1:18765`. The example accepts local files, external subtitles
and Bilibili XML/Dandanplay JSON comments. `?src=URL` opens remote media. The
included localhost server supports Range requests. The generated directory is
a deployable package; keep JS, WASM, workers and license notices together.
`python3 scripts/web_npm_package.py` stages the npm package from it in
`target/npm/web`. `build-manifest.json` records output SHA-256 hashes.

A host that already has font bytes can drop about 6 MB with
the `liberika-web-nofont` package or `web build --without-fallback-font`, and hand the font over with
`Player.create({ canvas, fallbackFont: { data, index } })`.

## Embed

With a bundler, install the package and import it by name:

```sh
npm install @aimessoft/liberika-web
```

```js
import { Player } from '@aimessoft/liberika-web';
```

Vite builds and serves it without configuration: the worker and all three WASM
files are referenced through `new URL(..., import.meta.url)`, which other
bundlers that follow that form also pick up. `@aimessoft/liberika-web-nofont` is the
same package without the fallback font.

Without a bundler, copy the generated runtime, or the installed package
directory, into your site's `liberika/` directory, preserving its relative
paths. The following page lets a user select a local MKV and then
start playback. Embedded ASS and font attachments are loaded automatically.

```html
<input id="media" type="file">
<button id="play" disabled>Play</button>
<canvas id="video" style="width:100%;height:60vh"></canvas>
<pre id="status"></pre>
<script type="module">
import { Player } from './liberika/index.js';
const fileInput = document.querySelector('#media');
const playButton = document.querySelector('#play');
const status = document.querySelector('#status');
const showError = error => { status.textContent = error.message; };
const player = await Player.create({ canvas: document.querySelector('#video') });
player.addEventListener('error', event => showError(event.detail));
fileInput.onchange = async () => {
  const file = fileInput.files[0];
  if (!file) return;
  fileInput.disabled = true;
  playButton.disabled = true;
  try {
    const info = await player.open(file); // File / Blob, or a CORS-accessible URL
    status.textContent = `${file.name}: ${info.duration.toFixed(1)} s`;
    playButton.disabled = false;
  } catch (error) {
    showError(error);
  } finally {
    fileInput.disabled = false;
  }
};
// Call play() from a user gesture to satisfy browser audio policy.
playButton.onclick = () => player.play().catch(showError);
// In your application's unmount handler: await player.destroy();
</script>
```

If player creation is deferred through a file picker, WASM, or a command queue,
prepare audio at page setup and pass that session to the player:

```js
import { AudioSession, Player } from './liberika/index.js';
const audioSession = new AudioSession(); // before the user's first click
// Later, once the canvas exists:
const player = await Player.create({ canvas, audioSession });
```

The session resumes audio synchronously on trusted input and keeps priming silent.
`play()` requests playback; the `play` event confirms the audio clock started.
Browser activation must never block the media command queue: seek, pause and
close still complete while audio permission is pending. `destroy()` also closes
the session and removes its input listeners. Each player owns one session.

For subtitles, danmaku and controls, call the same instance after `open()`:

```js
await player.addDanmaku(await danmakuFile.text()); // Bilibili XML / Dandanplay JSON
await player.addSubtitle(await subtitleFile.text()); // ASS / SSA / SRT / WebVTT
await player.configureDanmaku({ opacity: 0.8, fontSize: 30, delay: 0, supersampling: true });
await player.configureSubtitles({ scale: 1, supersampling: true });
```

Use `await player.setSubtitleLayout("output")` to include black bars in the
subtitle canvas. Restore the default with `"picture"` for ASS signs aligned
to the video. The equivalent option is `configureSubtitles({layout: "output"})`.
Both WebGPU and WebGL2 redraw paused subtitles without moving the video or danmaku.

| Operation | API and behavior |
|---|---|
| Playback | `play()`, `pause()`, `seek(seconds)`; seek retains the paused/playing state |
| Volume / rate | `setVolume(0…1)`, `setRate(0.25…4)` |
| Tracks | `info.tracks`, `selectAudio(id)`, `selectSubtitle(id)`; `null` disables audio/subtitles |
| Chapters | `info.chapters` supplies a `title` and `start`/`end` times in seconds (`end` may be `null`); seek to a chapter's `start` |
| External subtitles | `addSubtitle(text)` replaces the active subtitle script; the host retains scripts for external-track switching |
| Additional fonts | `addFont(name, bytes)` after opening media; embedded fonts already load automatically for ASS |
| Danmaku files | `addDanmaku(text)` appends comments and returns the number added by that call |
| Live local comment | `sendDanmaku(text)` inserts a comment at the current playback position; network publishing belongs to the host |
| Danmaku timing | `configureDanmaku({ delay: seconds })`, from −60 to 60; positive values delay comments |
| Super-resolution (WebGPU) | `setUpscaler(mode)` (`"off"`, `"fsr1"`, `"artcnn_c4f16"`, `"artcnn_c4f32"`, `"anime4k_s"`…`"anime4k_ul"`, `"custom"`), `loadUpscalerModel(name, bytesOrGlsl)`, `clearUpscalerModel()`, `getUpscalerStatus()` |
| Screenshot | `capture(width?)` returns a PNG Blob of video with subtitles and danmaku |
| Close / reuse | `close()` clears the current media; `open()` reuses the player for another source |
| Dispose | `destroy()` releases the Worker, decoders, frames, GPU resources and AudioContext |

See `packages/erika_web/index.d.ts` for all options. `loaded`, `stats`, `timeupdate`,
`error` and `log` are CustomEvents with data in `detail`. `play`, `pause` and
`ended` are ordinary Events. Each player owns a dedicated worker, WASM instances,
video frames, GPU resources and an AudioContext. Reuse `open()` for another file;
call `destroy()` when removing a player. A canvas is transferred once and cannot
be reused for a new player instance.

Keep that instance and canvas mounted when opening menus or switching player
layouts. Coalesce pending slider updates in the host; opacity changes reuse
the glyph atlas, while font-size changes use the preview/settling path below.

## Deployment

The 2026-10-22 release build's playback runtime measures **10.93 MiB** as files
and **4.56 MiB** when each file is gzip-compressed at level 9. This includes
both WASM modules, their JavaScript runtime and the complete embedded fallback
font; it excludes the host UI, demo, documentation and media. Removing the
second font copy reduced these totals from 17.00 MiB and 7.30 MiB respectively.
Network transfer approaches the compressed size when the server enables gzip;
these figures are package sizes, not runtime memory usage.

- Serve the runtime over HTTPS or localhost, with JavaScript module MIME types
  and `application/wasm` for `.wasm`. Keep the JS, all three WASM modules, workers
  and `licenses/` together. The generated `index.html` is an optional demo.
- Give the canvas a nonzero CSS width and height. `Player` observes its size
  and updates its drawing surface automatically.
- Remote media must allow browser requests. Files larger than 8 MiB require
  valid HTTP `206` byte-range responses with a known total length; cross-origin
  servers must expose `Content-Range` through `Access-Control-Expose-Headers`.
  The included `scripts/serve_web.py` supports Range for local testing.
- A page may load the runtime from another origin, such as an npm CDN, when
  that origin sends CORS headers. The worker then starts through a same-origin
  blob module, which a Content-Security-Policy must allow with
  `worker-src blob:`. To host only `worker.js` and the files beside it
  yourself, pass its address as `Player.create({ canvas, workerURL })`.
- Deploy each runtime as a versioned directory, or revalidate its entry points
  and resources together, so cached JS does not load a different WASM build.
- SharedArrayBuffer and cross-origin isolation are not required. Start audio
  from a user gesture. Local media comes from a File/Blob chosen by the user.

## Erika Web integration

[Erika](https://github.com/MCDFsteve/Erika) uses this backend in its `web_app`
target. Its Rust application and Bern UI run in the browser; a Bern Web
extension adapts media commands to liberika's `Player`. The host keeps the same
canvas and worker for player menus and the mini player, passes local Files
directly to the worker, and awaits asynchronous subtitle/danmaku operations.

The extension build runs `cargo run -p xtask -- web build` and packages the
complete runtime with the application. See Erika's `web/player.js`,
`web/build.py` and `docs/web-playback.md` for the adapter and release workflow.
Websites can use the JavaScript API
above directly; Bern is only needed for the Erika host integration.

## Data flow and performance

- Local Blob data is read in the worker in small chunks. Remote files use a
  bounded 2 MiB range cache. Files larger than 8 MiB require HTTP Range; servers
  must expose `Content-Range` for cross-origin requests. The FFmpeg/libass WASM
  module's memory is capped at 512 MiB. No complete-video copy into a virtual
  filesystem is needed.
- On the WebCodecs path, FFmpeg passes through compressed packets. The renderer uploads each selected
  `VideoFrame` to WebGPU or WebGL2 without reading video pixels back into WASM.
  The browser controls the underlying copy path. If WebGPU rejects the frame
  type, the renderer reuses a 2D `OffscreenCanvas` for the upload. Closing media
  releases video textures and upscaling scratch buffers while keeping loaded models.
- The worker preserves decode order separately for audio and video. It stops reading
  at 32 queued packets or 16 MiB total. The last packet can cross the byte threshold.
  Submission normally pauses at 16 pending pictures or 24 including outstanding
  decoder work. Bursts retain at most 32 pending pictures, nearest first.
  Each display tick reports the buffered video end so high rates and video-only
  playback can advance independently of periodic statistics.
- During a seek the worker keeps one preceding picture until it knows which
  picture covers the target. Decoder preroll stays off screen and is excluded
  from `stats.droppedVideo`. When a full decoder makes room, the worker can
  resume feeding it before the next display tick.
- `stats.presentedVideoTime` is the displayed picture's timestamp in seconds.
  After `await player.seek(t)`, `await player.capture()` waits for a new picture.
  Another seek, a source change or close can cancel a pending capture.
- The native Rust DFM engine performs comment parsing, layout, collision
  avoidance, shaping and glyph rasterization. The GPU unions one comment's
  masks and applies its opacity once; dark neutral colors use a white outline,
  saturated colors retain black outlines.
- WebGPU and WebGL2 share the instance layout in `danmaku_batch.js`. Text masks
  use one instanced draw. Color emoji use a separate draw. Long, rotated and
  multiline comments are split into non-overlapping strips, including any
  shadows that extend across strip boundaries. The worker reuses geometry
  buffers between frames.
- Opacity updates reuse the atlas. Font-size changes preview using existing
  glyphs, then settle after 120 ms, with a 500 ms upper bound during dragging.
  Atlas updates use dirty rectangles when possible. Display ticks are
  acknowledged so a slow worker does not accumulate stale animation requests.
- Subtitles and danmaku can supersample independently of video. Unchanged ASS
  bitmaps retain their GPU textures. Fades can change tint without uploading
  pixels. For subpixel motion the worker can reuse up to eight mask lists,
  each limited to 64 images and 2 MiB of mask rows. Larger lists use only
  the current textures. The complete fallback font is embedded
  once in `erika_core_bg.wasm`; the worker registers those bytes with libass on
  each media open. No separate `subfont.ttf` file or font request is needed,
  and incremental builds remove the former standalone asset. The fallback is
  available offline; applications can also provide their own font data.

## Current scope

Serve the player over HTTPS or localhost. It uses one worker per player and
requires `VideoFrame`, OffscreenCanvas, Web Audio and
either WebGPU or WebGL2. SharedArrayBuffer and cross-origin isolation are optional.

### Containers and seeking

The demuxer reads MP4/MOV, Matroska/WebM, MPEG-TS, AVI, FLV and Ogg. Matroska
tracks stored with zlib content encoding, including many PGS subtitle tracks,
are decompressed before decode. The WebCodecs
adapters handle H.264, HEVC, VP8, VP9, AV1, AAC, Opus, Vorbis, MP3, FLAC and ALAC.
The software module supports these codecs except AV1, plus MPEG-4 Part 2
(Xvid/DivX), Microsoft MPEG-4 v1–v3, MJPEG, MPEG-1/2 video, MP2, common PCM formats,
AC-3, E-AC-3 and DTS. Software decoding uses CPU time to produce RGBA frames
and downmixes multichannel audio to stereo.

On the WebCodecs path, the worker adapts compressed packets as needed.
For MPEG-TS, the worker builds `avcC` from H.264 Annex B parameter sets and sends
length-prefixed units when possible. It tries Annex B if the record cannot be
built or WebCodecs reports no support. HEVC keeps Annex B framing and ADTS AAC
keeps its own headers. MP4 uses the container's decoder configuration records.

For standalone, seekable MPEG-TS files, the native and Web demuxers share a
128-entry cache of verified random access points. A timestamp search alone can
return a dependent picture. On a miss the player checks packets on the selected
video stream, progressively looking back up to 64 seconds. The extra scan stops
at 8,192 packets or 32 MiB of packet payload. The regular demuxer seek remains
the fallback. This is file playback and does not add a browser HLS client.

### Subtitles

Use `info.tracks.filter(t => t.subtitleSupported)` to list playable embedded
subtitles. Pass `preferredSubtitleLanguages` or `preferredAudioLanguages` to
`player.open` to rank tracks by language. The worker considers track roles and
prefers ASS/SSA among otherwise equal candidates. It tries the next supported
track if a subtitle decoder cannot open. The player can also decode SubRip,
WebVTT, UTF-8 text and MP4 timed text (`mov_text`) for libass. Use
`await player.selectSubtitle(track.id)` to switch or `null` to hide subtitles.
External ASS/SSA, SRT and WebVTT scripts are supported. External SRT and WebVTT
use plain text and can lose rich positioning and markup.

Embedded PGS, DVD (VobSub) and DVB subtitles use the same selector. The
worker keeps their compressed packets until the display time. It expands the
visible palette to premultiplied RGBA, fits the entire subtitle canvas in the
chosen viewport and replaces or clears the previous picture at each display
event. Font scale and supersampling apply to text. External `.sup` or paired
`.idx`/`.sub` files are not accepted by `addSubtitle`.

A bitmap display can contain up to 64 rectangles and 4,096 × 2,304 pixels in
total. Before a complete index is available, the worker retains up to 512
bitmap packets within a 16 MiB budget. A seek replays up to 32 packets with
a 4 MiB lookback budget, always considering the latest packet. An older
object or palette outside these limits can be missing until the next full
display set. A DVD stream without a palette uses FFmpeg's color estimates.

For ordinary indexed containers, the worker seeks backwards to a keyframe on
the selected video track. It starts five seconds earlier only when an embedded
subtitle track is active and its index is incomplete. Observed events are retained. On first seek, the worker also indexes supported subtitle
packets in idle slices for a local file or a file fetched in full. The index
has a 64 MiB budget. While `stats.subtitleIndexing` is true, after an abandoned
scan or on HTTP Range sources, a cue that started before the read-back window
can be missing. A completed index restores active long cues such as signs.
External full scripts are already available in memory.

### Output

Output is SDR. WebGPU compute shaders support ArtCNN C4, Anime4K CNN, FSR 1.0
and custom `.esr` or mpv hook shaders. WebGL2 renders at native resolution.
SoundTouch preserves pitch during speed changes. HDR/EDR,
Dolby Vision processing, DRM and live sources of unknown length are outside
this backend's current scope.

## Verification

On 2026-12-25, the standalone suite passed on macOS in Chrome **150.0.7871.187**
(WebGPU and forced WebGL2), Playwright Firefox 146.0.1 (WebGPU) and 162.0.1
(WebGL2), and WebKit 26 (WebGL2) and 27.2 (WebGPU). It checked embedded
SubRip, WebVTT, MP4 timed text, PGS, DVD and DVB subtitles, track changes
while paused, H.264/AAC transport streams and seeks across long and open GOPs.
HEVC runs only when supported and was exercised in Chrome and WebKit. Immediate PNG captures at 13, 1
and 9 seconds in a synthetic fade matched the settled pixels at each position.

On 2026-10-22, the integrated Erika Web application passed browser regression
in Chrome **155.0.8059.85** on macOS using synthetic media. Coverage includes:

- H.264/AAC MKV with embedded ASS and a font attachment; VP9/Opus WebM.
- 2,000 danmaku comments, live opacity/size settings, subtitle switching,
  external SRT, subtitle supersampling and audio-track selection.
- Pause/seek/rate/volume, HTTP Range, container chapters and chapter seeking.
- Menu/mini-player transitions retaining the canvas/worker, PNG capture with
  actual pixel checks, close/reopen, resize and recovery after an invalid file.

The standalone regression also renders Chinese/Japanese subtitles and danmaku
on a WebM with no font attachments, checks that no separate fallback-font request
occurs, and verifies that the shared font bytes match the complete source asset.
It checks the captured pixels after paused seeks into embedded ASS cues that
began long before the preroll window: the first seek after opening, a forward
seek and a backward seek to a cue libass had pruned.

Erika's regression lives in `web/browser.test.mjs`; its report and screenshots
are written to `target/web-review/` in that repository. On the same date, Safari
27.0.1 was manually verified with a 1080p HEVC Main 10 / Opus MKV containing two
ASS tracks and five font attachments: opening, subtitles, pause, chapter seeking
and repeated skips. This fixed audio activation blocking the command queue and
HEVC open-GOP RASL pictures causing decoder failure after random access.
Run liberika's standalone regression as follows:

```sh
node --test packages/erika_web/tests/*.test.mjs
python3 scripts/web_test_fixtures.py
python3 scripts/serve_web.py
# In another terminal; install Playwright in a disposable directory:
npm install --prefix target/web-tests playwright@1.58.2
PLAYWRIGHT_MODULE="$PWD/target/web-tests/node_modules/playwright/index.mjs" \
  node packages/erika_web/tests/browser.mjs
```

The test clicks Play and defaults to installed Chrome. Set `ERIKA_WEB_ENGINE`
to `chromium`, `firefox` or `webkit`. Install the latter two with
`node target/web-tests/node_modules/playwright/cli.js install firefox webkit`.
`ERIKA_BROWSER_CHANNEL` applies only to Chromium. Set `ERIKA_WEB_URL` for
another local test URL. It checks actual decoded frames and
PCM, embedded/external subtitles, dense danmaku, live opacity/size changes,
pause/seek/rate, HTTP range playback, end of playback, reopen and cleanup.
Reports/screenshots are saved under `target/web-tests/`. Browser/codec support
outside tested configurations remains subject to runtime checks.
