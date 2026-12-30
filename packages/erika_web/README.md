# liberika Web

An embeddable browser player for MKV with ASS subtitles, attached fonts and
danmaku. The backend is part of liberika and is integrated into Erika Web.

```sh
npm install @aimessoft/liberika-web
```

Vite and other bundlers that follow `new URL(..., import.meta.url)` pick up the
worker and all three WASM files without configuration. Without a bundler, serve the
package directory unchanged and import its `index.js`; from another origin, such
as a CDN, the worker is started through a same-origin blob, so a page with a
Content-Security-Policy needs `worker-src blob:`. A host that serves `worker.js`
itself, beside the other runtime files, names it with
`Player.create({ canvas, workerURL })`.

The same runtime is in `liberika-web-X.Y.Z.zip` on each
[Release](https://github.com/AimesSoft/liberika/releases), with an `index.html`
demo, and builds from source with `cargo run -p xtask -- web build` into
`target/web/`. The `packages/erika_web` source directory alone has no WASM and
is not deployable.

[Build, API and browser requirements](../../docs/web.md) ·
[中文说明](../../docs/web.zh.md) · [日本語ガイド](../../docs/web.ja.md)

The package includes the native Rust danmaku engine, portable WGSL
super-resolution planner, patched libass, text libraries and FFmpeg demuxer as
WASM. The worker checks WebCodecs support for each track and loads
`software.wasm` only when needed. This enables AVI playback with MPEG-4 Part 2
(Xvid/DivX), MJPEG, MPEG-2 video, PCM, AC-3 and DTS. Check `player.info.backend`
and `player.info.audioBackend` for the selected decoders. Web Audio supplies audio output
and the clock; WebGPU composites video, GPU-compute super-resolution (ArtCNN,
Anime4K, FSR 1.0, and custom `.esr` / mpv hook shaders), subtitles and danmaku
into one canvas, automatically falling back to WebGL2 where WebGPU is
unavailable. Embedded ASS fonts load automatically,
and subtitle/danmaku supersampling is independent of the video resolution.
The complete fallback font is embedded once in the Rust WASM and supplied to
libass by the worker; no standalone font download is required.
`@aimessoft/liberika-web-nofont`, about 6 MB smaller, or a build with `web build --without-fallback-font`,
requires the host to supply font bytes instead; the WASM subtitle/text pipeline
cannot load installed system font files automatically:
`Player.create({ canvas, fallbackFont: { data, index } })`.

Bilibili mode 7 supports multiline text, Z rotation, motion delays, polyline
paths and independent alpha ramps. Import skips code (8) and BAS (9).
Color emoji danmaku arrived in 0.3.6 and uses the browser’s own color fonts
through canvas text drawing; libass subtitle emoji remain monochrome.

```js
import { AudioSession, Player } from '@aimessoft/liberika-web';

const audioSession = new AudioSession(); // page setup, before the first click
const player = await Player.create({ canvas, audioSession });
const info = await player.open(fileOrURL);
// In a user-gesture handler:
await player.play();
```

Preparing audio before a file picker or asynchronous host command preserves
Safari's user activation. `play()` requests playback; the `play` event confirms
it started. Pending audio activation does not block seek, pause or close.

`Player` also supports pause/seek, tracks, chapters, external subtitles,
additional fonts, appended danmaku files, live style settings and PNG capture.
Keep the instance and canvas across UI transitions; call `close()` to clear
media or `destroy()` when removing the player. See `index.d.ts` for the full API.

Use `await player.setSubtitleLayout("output")` to include black bars in the
subtitle canvas. Restore the default with `"picture"` for ASS signs aligned
to the video. The equivalent option is `configureSubtitles({layout: "output"})`.
Both WebGPU and WebGL2 redraw paused subtitles without moving the video or danmaku.

Use `info.tracks.filter(t => t.subtitleSupported)` for embedded ASS/SSA,
SubRip, WebVTT, UTF-8, MP4 timed text, PGS, DVD (VobSub) and DVB subtitles.
Pass `preferredSubtitleLanguages` and `preferredAudioLanguages` to `player.open`
to set language preferences. ASS/SSA wins among otherwise equal subtitle tracks.
Font scale and supersampling apply to text.
Bitmap subtitles use the source canvas and support color, transparency,
replacements and clear events. External bitmap files are not supported.
Pass a track ID to `selectSubtitle(id)` or `null` to hide subtitles.

Seekable MPEG-TS files can carry H.264 or HEVC Annex B video and ADTS AAC
audio when the browser supports those configurations. After `await player.seek(t)`,
`await player.capture()` waits for the new picture. A newer seek or close can
cancel a pending capture. `player.stats.presentedVideoTime` reports the displayed
picture's timestamp in seconds.

Serve over HTTPS or localhost. Remote media needs CORS when cross-origin;
large files need HTTP Range and an exposed `Content-Range`. Playback requires
`VideoFrame`, OffscreenCanvas, WebGPU or WebGL2, and Web Audio.
The standalone player was tested in Chrome, Playwright Firefox and WebKit on
macOS. HEVC coverage includes Chrome and WebKit. Browser codec support varies.
The worker can reframe H.264 from TS for WebCodecs and reuse a 2D canvas if
WebGPU cannot copy a decoded frame directly. See the guide for tested versions,
seek behavior and codec requirements.

## Licenses

liberika is MPL-2.0. The WASM files also contain FFmpeg and FriBidi
(LGPL-2.1-or-later), libass (ISC), HarfBuzz (MIT-style), FreeType (FTL) and,
in `@aimessoft/liberika-web`, the Droid Sans Fallback font (Apache-2.0). Their texts are
in `licenses/`.
