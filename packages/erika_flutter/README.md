# erika_flutter

[中文](README.zh.md) | English | [日本語](README.ja.md)

Flutter plugin for the liberika media playback engine.

The latest [pub.dev release](https://pub.dev/packages/erika_flutter) is **0.3.7**
(verified 2026-11-16). Use the matching native runtime and rebuild the application.

Since 0.3.5, Windows native video stays below the transparent Flutter host so
controls and menus remain visible; replacing the DLL alone does not update the
plugin's window ordering. A failed `addExternalSubtitle` still fails that call,
but no longer raises a global playback error or stops the opened video.
Version 0.3.6 adds color emoji danmaku and improves font fallback; subtitle emoji
remain monochrome. Version 0.3.7 adds Bilibili mode 7 positioning, linear motion,
duration and alpha fades, plus the Linux archives described below. Rotation,
multiline mode 7 and modes 8 / 9 remain unsupported.

The plugin keeps Dart out of the hot path:

- Dart exposes low-frequency player commands and event streams.
- The native plugins offer window overlays, platform views, and Flutter textures
  through `ErikaWindowOverlayVideoView`, `ErikaVideoView`, and
  `ErikaTextureVideoView`. Platform behavior is described below.
- The macOS plugin loads the liberika dynamic library.
- The iOS plugin links the liberika static library.
- The tvOS plugin links the liberika static library and hosts its Metal layer in an
  Apple TV platform view.
- The Windows plugin links the liberika C ABI DLL; by default it downloads a verified prebuilt runtime.
- The Android plugin uses a verified prebuilt `liberika_capi.so` per ABI by default and drives its native surface from `Choreographer`. Both platforms can build the runtime from source when configured.
- The HarmonyOS plugin registers a Flutter external texture, attaches its
  `OHNativeWindow` to liberika, and uses OHAudio for low-latency PCM output.
- liberika owns playback, rendering, audio, timing, and overlays through
  `ErikaPresenterHandle`.

## Start position, playback completion and subtitles

With the 0.3.1 or later plugin and matching native runtime, `open(startPosition:)` asks
the engine to seek before presenting the first frame. It returns `false` when
an older native runtime cannot accept the position; the media still opens at
the beginning, so the host can seek afterward. A missing or non-positive start
position opens at the beginning and returns `true`.

```dart
final player = ErikaPlayer();
final subscription = player.events.listen((event) {
  if (event.kind == ErikaEventKind.ended) {
    // Natural end of media; advance the playlist here.
  }
});
const start = Duration(minutes: 1, seconds: 30);
final accepted = await player.open(mediaUrl, startPosition: start);
if (!accepted) await player.seek(start); // Compatibility with older runtimes.
await player.play();

final supported = await player.setSubtitleDelay(const Duration(milliseconds: 500));
final currentText = await player.subtitleText();
// Cancel subscription and dispose the player when the host is finished.
```

`ended` follows the `stopped` state after natural completion; an explicit stop
does not emit it. Positive subtitle delay shows text later and negative delay
shows it earlier, clamped to ±10 minutes for embedded and external subtitles.
`setSubtitleDelay` returns `false` when the native runtime cannot apply it.
`subtitleText()` returns currently displayed text with the delay applied; ASS
override tags are removed. Bitmap subtitles have no text, and `null` means the
native runtime cannot report text. Cancel the event subscription and dispose
the player when no longer needed.

## Video Surfaces

Use `ErikaWindowOverlayVideoView` for full-player macOS/iOS/tvOS UIs. It reserves a
Flutter layout rect while the plugin hosts a sibling native `CAMetalLayer`, so
video stays outside Flutter's platform-view compositor.

On Windows `ErikaWindowOverlayVideoView` hosts a window-level Direct3D 11
swapchain as a sibling surface, following the same overlay model.

Windows `ErikaVideoView` uses that native path too, including for default
opaque `srcOver` playback. It preserves HDR10 negotiation outside Flutter's
texture compositor. `ErikaTextureVideoView` is an explicit **SDR-only** option
for content that needs Flutter opacity, clipping or color filters. Its default
`srcOver` uses BGRA8 GPU snapshots; `overlay` uses native Windows Composition.
Other Windows blend modes are rejected explicitly.

Windows texture output requires the matching v0.1.8 or newer native runtime.
The package pins its native version and checksums in `native_artifacts.properties`.
Older runtimes lack the optional texture API but can still create native players.

Use `ErikaVideoView` when a standard Flutter platform view is required for a
small embedder, compatibility path, or diagnostics.

On Android the SDR video surface is a native `TextureView`. An
`ErikaOutputMode.extendedLinear` player instead creates a `SurfaceView` through
`PlatformViewLink`/Hybrid Composition, because scRGB must bypass Flutter's
texture-layer composition. The plugin forwards the borrowed `Surface` to liberika
and handles creation, resize, destruction, audio focus, HDR eligibility, and
vsync ticks.

## Linux Setup

Download the matching Linux archive from the
[0.3.7 Release](https://github.com/AimesSoft/liberika/releases/tag/v0.3.7): choose
x64 or ARM64, then `bundled` (embedded FFmpeg/font libraries) or `system`
(ABI-compatible FFmpeg 8 shared libraries and system font libraries). All four
use an Ubuntu 22.04 / glibc 2.35 baseline. Bundled still needs system audio and
graphics libraries and drivers; system needs the actual shared libraries, not
just the `ffmpeg` executable. See [Linux setup](https://github.com/AimesSoft/liberika/blob/main/docs/linux.md)
for dependencies or a source build.

Set `ERIKA_LIBRARY_DIR` to the extracted `lib/` directory before running
`flutter build linux`. Linux archives are not downloaded automatically.
The plugin bundles that library and uses a GTK Flutter texture. Use `ErikaTextureVideoView` (also selected by `ErikaVideoView`
on Linux). GPU composition includes subtitles and danmaku; pixels are read back
as RGBA for Flutter. Linux screenshots return tightly packed RGBA bytes.

NVIDIA uses CUDA/NVDEC; Intel and AMD use VA-API. Set
`ERIKA_REQUIRE_HARDWARE_DECODE=1` to fail explicitly if hardware decoding is
unavailable. WSLg also needs `GALLIUM_DRIVER=d3d12 WGPU_BACKEND=gl` for hardware
rendering. The texture path provides SDR output. On Wayland, `ErikaWindowOverlayVideoView`
places a native video layer below transparent Flutter UI and avoids per-frame
readback. This overlay path requires a Wayland session and does not run on X11.

## macOS Setup

The macOS plugin's podspec build phase downloads and bundles a verified,
codesigned
`liberika_capi.dylib`. It defaults to an arm64+x86_64 universal library. A
consuming project can set `ERIKA_MACOS_ARCHS=arm64`, `x86_64`, or
`arm64,x86_64`; `universal` remains the default. Prebuilt mode selects the
matching `macos-arm64`, `macos-x64`, or `macos-universal` archive. At runtime
the plugin loads the library via `dlopen`.

The macOS plugin publishes title, artist, album, artwork, playback state, and
timeline through Now Playing, and handles system play, pause, stop, and seek
commands through Remote Command Center.

Overrides: `ERIKA_CAPI_DYLIB` forces the runtime dylib path; `ERIKA_MACOS_CAPI_DYLIB`
points the build phase at an explicit dylib to bundle instead of building or
downloading, such as a local `cargo build -p erika_capi --release` used before
a release. It is not checksum-verified; the build fails when it lacks an
architecture being built.

## Native binaries

The plugin downloads its version-pinned native runtime by default on macOS,
Windows, iOS, tvOS, Android, and OpenHarmony. Every archive is pinned by SHA-256;
a missing or invalid archive fails with an explicit error instead of silently
requiring a Rust, FFmpeg, or NDK toolchain. See the
[release guide](https://github.com/AimesSoft/liberika/blob/main/docs/releasing.md).
Android downloads one approximately 20–22 MB runtime archive per requested ABI;
it does not fetch the four-ABI C API bundle or its static libraries.

When debugging local liberika changes from a liberika checkout, set
`ERIKA_FORCE_SOURCE_BUILD=1`. A custom `ERIKA_PREBUILT_TAG` must be accompanied
by the matching `ERIKA_PREBUILT_SHA256`. A custom multi-ABI Android build uses
the per-ABI variables `ERIKA_PREBUILT_SHA256_ARM64_V8A`,
`ERIKA_PREBUILT_SHA256_ARMEABI_V7A`, `ERIKA_PREBUILT_SHA256_X86_64`, and
`ERIKA_PREBUILT_SHA256_X86` instead.

For source builds, select macOS with `ERIKA_MACOS_ARCHS=arm64|x86_64|universal`,
Windows with `ERIKA_WINDOWS_ARCH=x64|arm64`, and Android with
`ERIKA_ANDROID_ABIS=arm64-v8a,armeabi-v7a,x86_64,x86`. For direct native builds,
`xtask --target`, `ERIKA_NATIVE_TARGET`, and `cargo build --target` must name the
same target. See the
[build guide](https://github.com/AimesSoft/liberika/blob/main/docs/building.md).

## iOS Setup

The iOS CocoaPod script phase downloads the verified C ABI static library.
Rust is required only for an explicit source build.

The host app must enable **Background Modes > Audio, AirPlay, and Picture in Picture** under Xcode's Signing & Capabilities, or add `audio` to `UIBackgroundModes` in `Info.plist`. The player registers Now Playing metadata and playback controls with Control Center. Pass an `ErikaMediaMetadata` value to provide the title, artist, album, and encoded artwork bytes.

Background playback is disabled by default. Create the player with `ErikaPlayer(allowBackgroundPlayback: true)` to keep audio playing in the background. iOS does not guarantee continued background playback unless the host app also enables the Background Mode described above.

```dart
final player = ErikaPlayer(
  allowBackgroundPlayback: true,
);

final artwork = await rootBundle.load('assets/cover.jpg');
await player.open(
  mediaUrl,
  metadata: ErikaMediaMetadata(
    title: 'Title',
    artist: 'Artist',
    album: 'Album',
    artwork: artwork.buffer.asUint8List(),
  ),
);
await player.play();
```

`allowBackgroundPlayback` is a player creation option and cannot be changed after the native player has been created. When it is `false`, playback pauses as the app enters the background and remains paused on return. When it is `true`, video decoding is suspended while audio continues in the background, and video resumes when the app becomes active. Control Center supports play, pause, and position changes. Artwork must contain complete encoded image bytes in a format supported by `UIImage`, such as JPEG or PNG, rather than raw pixels.

## System Media Navigation

Playlist apps can enable the system previous and next buttons for the active
item. liberika emits a `systemMediaNavigationRequested` event instead of choosing
the next media item itself, so Dart remains the source of truth for the
playlist. Update the capabilities whenever the active item changes.

```dart
import 'dart:async';

import 'package:erika_flutter/erika_flutter.dart';

class PlaylistController {
  final ErikaPlayer player = ErikaPlayer(allowBackgroundPlayback: true);
  final List<({String title, String url})> items = <({String title, String url})>[
    (title: 'Episode 1', url: 'https://example.com/episode-1.mp4'),
    (title: 'Episode 2', url: 'https://example.com/episode-2.mp4'),
  ];

  StreamSubscription<ErikaPlayerEvent>? subscription;
  int index = 0;
  bool switching = false;

  Future<void> initialize() async {
    subscription = player.events.listen((ErikaPlayerEvent event) async {
      if (event.kind != ErikaEventKind.systemMediaNavigationRequested) {
        return;
      }
      switch (event.systemMediaCommand) {
        case ErikaSystemMediaCommand.previous:
          await openAt(index - 1);
        case ErikaSystemMediaCommand.next:
          await openAt(index + 1);
        case null:
          break;
      }
    });
    await openAt(0);
  }

  Future<void> openAt(int newIndex) async {
    if (switching || newIndex < 0 || newIndex >= items.length) {
      return;
    }
    switching = true;
    await player.setSystemMediaNavigation(
      previousEnabled: false,
      nextEnabled: false,
    );
    try {
      final item = items[newIndex];
      await player.open(
        item.url,
        metadata: ErikaMediaMetadata(title: item.title),
      );
      await player.play();
      index = newIndex;
    } finally {
      switching = false;
      await player.setSystemMediaNavigation(
        previousEnabled: index > 0,
        nextEnabled: index + 1 < items.length,
      );
    }
  }

  Future<void> dispose() async {
    await subscription?.cancel();
    await player.dispose();
  }
}
```

The capabilities default to disabled and work on iOS, tvOS, macOS, Android,
Windows, and HarmonyOS. Disable both buttons and reject duplicate requests while an item
is switching, then update the index, metadata, and capabilities after a
successful switch. Only `previous` and `next` are emitted by this API. Play,
pause, stop, and seek continue to be handled directly by the native
system-media integration.

## tvOS Setup

The tvOS CocoaPod script phase downloads the verified C ABI static library for
Apple TV devices and simulators. An explicit source build requires nightly with its source component:

- `rustup toolchain install nightly --component rust-src`

The script selects `aarch64-apple-tvos`, `aarch64-apple-tvos-sim`, or
`x86_64-apple-tvos` from the active Xcode SDK and architecture, then compiles it
with `-Z build-std=std,panic_abort`.

## Windows Setup

The Windows plugin (`ErikaFlutterPluginCApi`) downloads the verified liberika C ABI
runtime (`erika_capi.dll`) during the CMake build,
automatically following the CMake generator's x64 or ARM64 architecture and
staging the DLL next to the app. A consuming project can explicitly select the
architecture with the `ERIKA_WINDOWS_ARCH=x64|arm64` CMake cache entry or
environment variable. Advanced integrations can set
`ERIKA_NATIVE_TARGET=x86_64-pc-windows-msvc|aarch64-pc-windows-msvc` directly.
Normal consumers only need Visual Studio Build Tools with C++/WinRT and a
Windows SDK. An explicit source build additionally requires:

- Rust toolchain with the matching MSVC target (`rustup target add x86_64-pc-windows-msvc` or `rustup target add aarch64-pc-windows-msvc`)
- Visual Studio Build Tools with x64/ARM64 C++ tools + Windows SDK
- Native dependencies built into `third_party/dist/<target>/`
  (via the repo `xtask deps build` flow)

Set `ERIKA_REPO_ROOT` together with `ERIKA_FORCE_SOURCE_BUILD=1` when developing
against a liberika checkout.

The Windows plugin publishes title, artist, album, artwork, playback state, and
timeline through System Media Transport Controls (SMTC), and handles system
play, pause, and seek commands. A Windows SDK with C++/WinRT is required; the
plugin links the required WinRT system libraries automatically.

Each presenter runs on its own native worker thread on Windows (create, commands, surface
attach/resize/detach, render ticks, capture and destroy), and frame requests coalesce. Method results,
`EventSink` events, SMTC updates, texture registration and HWND/DirectComposition operations stay on the
platform thread. Set `ERIKA_FLUTTER_FRAME_TRACE=1` to log `presenter_worker` once per presenter and slow
ticks (`frame_tick ... work_ms=`) measured on the worker.

Linux uses the same owner model (a 16 ms monotonic clock; GTK, view and texture registration stay on
the platform thread). OpenHarmony has one owner thread per presenter, and every N-API function also
has an `...Async` variant that resolves a promise on the ArkTS thread; `ErikaOhosPlayerFromId` now
returns null. Android uses a dedicated `HandlerThread` per presenter. On macOS, iOS and tvOS each
presenter owns a dedicated thread (`ErikaPresenterOwner.swift`) for create, commands, rendering, event
polling, capture and destroy; `CVDisplayLink`/`CADisplayLink` only wake it, and a slow `open`, `seek` or
`dispose` no longer blocks the UI thread or delays rendering.

## Android Setup

The Android Gradle plugin downloads the verified runtime for each selected ABI.
Android API 26 or newer is required. The generated `jniLibs` include both
`liberika_capi.so` and the matching NDK `libc++_shared.so`. By default arm64 and
x86_64 are selected; override
this with `-PerikaAndroidAbis=arm64-v8a,x86_64` or `ERIKA_ANDROID_ABIS`.

Android `content://` media and subtitle URIs are opened through
`ContentResolver`, detached, and passed to liberika as owned `fd://` sources with
their provider offset and length.

Android uses MediaSession and a media notification for lock-screen, Bluetooth,
and system media controls. With `allowBackgroundPlayback: true`, a
`mediaPlayback` foreground service keeps audio running while video decoding is
suspended. The plugin manifest declares the foreground-service and Android 13+
notification permissions, but the host app must request `POST_NOTIFICATIONS`
at runtime as appropriate for its product flow. If permission is denied, the
media session remains available while notification visibility depends on the
Android version and system policy.

Android's minimum remains API 26. Extended-linear output additionally needs the
native-window dataspace API (API 28+); API 26/27 continue in SDR and report the
specific fallback. On API 34+, the plugin observes
`Display.registerHdrSdrRatioChangedListener` and publishes real ratio changes
to liberika, allowing wgpu to update subsequent frame targets and output status
without reattaching the surface. On API 35 it also applies per-`SurfaceView`
desired HDR headroom without changing the host window globally.

## Web Setup

On Web `ErikaPlayer` and `ErikaVideoView` run on liberika's browser runtime,
[`@aimessoft/liberika-web`](https://www.npmjs.com/package/@aimessoft/liberika-web)
(WebCodecs and WASM; no native library). `ErikaVideoView` hosts the player's
`<canvas>` as a platform view; use it instead of the texture and overlay views.

Requirements: a secure context (HTTPS or `localhost`) and a browser with
WebCodecs `VideoDecoder` and `AudioDecoder`, `OffscreenCanvas` and WebGL2
(WebGPU is used when present). Cross-origin isolation is not needed. Call
`play()` from a user gesture so the browser allows audio.

The runtime is imported on first use from jsDelivr, pinned to
`@aimessoft/liberika-web@0.3.9`, the version matching this package. Behind a
Content-Security-Policy, the page needs the CDN origin in `script-src` (the
module and the worker it starts) and in `connect-src` (the worker fetches two
`.wasm` files from there), `'wasm-unsafe-eval'` in `script-src` to compile them,
and `worker-src blob:` (a cross-origin runtime starts its worker through a
same-origin blob). Media origins also need `connect-src` (add `blob:` for
`blob:` URLs). A runtime served from your own origin needs only
`script-src 'self' 'wasm-unsafe-eval'`, `connect-src 'self'` and
`worker-src 'self'`. To self-host, copy the npm package directory (`index.js`, `worker.js`, both `.wasm`
files and `licenses/`) into your `web/` folder and, before creating a player:

```dart
ErikaWebOptions.runtimeUrl = 'liberika/index.js';
// Only if `worker-src blob:` is not allowed, or the runtime is cross-origin:
ErikaWebOptions.workerUrl = 'liberika/worker.js';
```

`open` accepts an `http(s)` URL (the server must allow CORS; files over 8 MiB
need byte-range responses with `Content-Range` exposed) or a `blob:` URL from
`URL.createObjectURL`, which the runtime reads in chunks. `httpHeaders` and
local file paths cannot be used.

Supported: playback control, rate, volume and mute; state, position and
duration events; audio and subtitle tracks, chapters and container info;
embedded ASS/SSA with attached fonts and external ASS/SRT/WebVTT; subtitle
scale and delay; danmaku from XML/JSON files, the common configuration options,
global offset and `sendDanmaku` (scrolling); PNG `screenshot` (always includes
subtitles and danmaku, sized by `width`); WebGPU upscalers (FSR 1, ArtCNN C4,
Anime4K, custom models). Output is SDR.

Not available, and reported with `UnsupportedError` (or `false` / `null` /
empty where the Dart API already defines that): HDR and EDR output modes, packed
alpha video, graphics adapter selection, output, resource and presenter status,
diagnostics and logs, subtitle style and memory fonts, per-track danmaku
removal, enabling and offsets, HTTP headers, read-ahead and back-buffer sizes on `open`, GIF
and frame export, `setMediaMetadata` and `setSystemMediaNavigation`. A start
position makes `open` return `false`, so seek afterwards. If the player cannot be
created (unsupported browser, unreachable runtime), `ErikaVideoView` shows the
error, or what its `errorBuilder` returns. Danmaku tuning options without a
browser counterpart (outline, shadow, custom font, track spacing, stacking and
quantity limits) are ignored.

## HarmonyOS Setup

The HarmonyOS module requires DevEco Studio's OpenHarmony Native SDK. Its CMake
build downloads and verifies `liberika_capi.so`, then packages it beside
`liberika_flutter.so`. Rust and the `aarch64-unknown-linux-ohos` target are only
required when `ERIKA_FORCE_SOURCE_BUILD=1` is explicitly selected.

HarmonyOS uses AVSession to publish metadata, artwork, playback state, position,
and playback rate, and handles system play, pause, stop, and seek commands.

Use `ErikaVideoView` on HarmonyOS. It registers a Flutter external texture,
obtains the texture surface as an `OHNativeWindow`, and renders through wgpu
Vulkan. Audio uses OHAudio with interleaved f32 PCM.

Video decoding defaults to HarmonyOS AVCodec hardware decoding for H.264 and
HEVC. AVCodec renders into a Surface whose `OHNativeBuffer` is imported as a
Vulkan external image and resolved with a Vulkan YCbCr sampler, so frames reach
the compositor without a CPU copy. Devices that do not expose the required
Vulkan extensions fall back to FFmpeg software decoding and CPU upload; the
fallback is reported through `VideoDecoderChanged` events and the presenter
diagnostics rather than failing playback.

## HTTP Headers

For HTTP(S) video playback, pass request headers through `httpHeaders`:

```dart
await player.open(
  'https://example.com/video.mp4',
  httpHeaders: <String, String>{
    'Authorization': 'Bearer token',
    'Referer': 'https://example.com/',
  },
);
```

Headers are sent with HEAD, Range GET, and prefetch requests, and only apply to
HTTP(S) URLs. Headers are ignored for `content://` and local-file playback.
Avoid writing sensitive values such as Authorization and Cookie to application
logs.

Headers the playback engine derives itself are rejected instead of merged:
`Range`, `Host`, `Content-Length`, `Transfer-Encoding`, and `Connection`
(case-insensitive) make `open` throw, as do names and values that are not valid
HTTP field tokens. If the bundled native library is a 0.1.3-or-earlier prebuilt
that predates HTTP header support, an `open` that carries headers throws rather
than silently dropping them.

Headers apply to the media source only — external subtitle tracks and danmaku
sidecar files are still fetched without them.

## HTTP read-ahead and rewind budget

Use `httpReadAheadBytes` to tune the HTTP(S) read-ahead window for one open:

```dart
await player.open(
  'https://example.com/video.mp4',
  httpReadAheadBytes: 16 * 1024 * 1024,
);
```

A positive value overrides `ERIKA_HTTP_READAHEAD_BYTES`. Null or zero uses that
environment variable when set, otherwise the native 2 MiB default. Local files
ignore this option. A native library from 0.1.7 or earlier does not export the
options entry point, so requesting read-ahead with one throws a descriptive
error instead of silently dropping the setting.

Use `httpBackBufferBytes` to size the HTTP(S) rewind budget: how much
already-played data stays cached so a rewind inside it is served without a
network request.

```dart
await player.open(
  'https://example.com/video.mp4',
  httpBackBufferBytes: 89 * 1024 * 1024,
);
```

A positive value overrides the native 16 MiB default; null or zero keeps it.
Size it from the bitrate for high-bitrate media: a -10 s skip at 71 Mbps covers
~89 MB, which the fixed default cannot hold, so every rewind past it re-anchors
the stream instead of being served locally. Local files ignore this option.

## Output Mode

`ErikaPlayer()` lets the Apple plugins choose SDR or Apple EDR from the current
screen and environment; Android defaults to SDR. To force Apple EDR from Dart:

```dart
final player = ErikaPlayer(
  outputMode: ErikaOutputMode.appleEdr,
  edrHeadroom: 4.0,
);
```

Use `ErikaOutputMode.sdr` to force SDR output.

Android's high-headroom mode is FP16 **extended-linear scRGB**, not HDR10/PQ:

```dart
final player = ErikaPlayer(
  outputMode: ErikaOutputMode.extendedLinear,
  edrHeadroom: 4.0,
);
```

`edrHeadroom` is a content-headroom ceiling. If it is omitted for an
extended-linear player, liberika uses a 4x content ceiling while the
`SurfaceView` receives desired headroom `0` (system auto). An explicit value is
also applied as the per-`SurfaceView` desired headroom on API 35. The current
display HDR/SDR ratio, when available, further bounds the effective wgpu target.

The mode activates only when all of these hold: the display/surface is
HDR-capable, the view is a Hybrid-Composition `SurfaceView`, wgpu selected
Vulkan, the surface exposes `Rgba16Float`, and the configured native window
reads back `ADATASPACE_SCRGB_LINEAR` (`406913024`, `0x18410000`). GLES,
`TextureView`, missing FP16 support, and dataspace failures explicitly fall
back to SDR. Android scRGB uses BT.709 primaries with `1.0 = 80 nit`; it does
not use PQ or HDR10 metadata.

Always query the negotiated state instead of trusting the request:

```dart
final status = await player.getOutputStatus();
if (!status.extendedLinearActive) {
  debugPrint(
    'Erika output fallback: '
    '${status.fallbackReason.label} (${status.fallbackReason.nativeValue})',
  );
}
```

`ErikaOutputStatus` contains 13 fields: `requestedMode`, `activeEncoding`,
`surfaceFormat`, `nativeDataSpace`, `requestedHeadroom`, `activeHeadroom`,
`activeHeadroomKnown`, `extendedLinearActive`, `fallbackReason`,
`fallbackCount`, `dataSpaceFailures`, `headroomUpdates`, and
`extendedLinearFrames`. Active Android scRGB is
`androidExtendedLinearScRgb + sixteenBitFloat + nativeDataSpace 406913024`.
On API 34+, `activeHeadroom` is the current display HDR/SDR ratio and
`activeHeadroomKnown` is true when Android exposes a valid ratio. If the ratio
is unavailable, the value is only a fallback and `activeHeadroomKnown` is
false. `headroomUpdates` increments only when the known state or ratio really
changes; duplicate listener notifications are ignored.

`ErikaOutputFallbackReason` values are stable ABI codes:

| Code | Dart value | Stable label |
|------|------------|--------------|
| 0 | `none` | `none` |
| 1 | `displayHdrUnsupported` | `display_hdr_unsupported` |
| 2 | `hybridCompositionRequired` | `hybrid_composition_required` |
| 3 | `wgpuBackendNotVulkan` | `wgpu_backend_not_vulkan` |
| 4 | `rgba16FloatSurfaceFormatUnavailable` | `rgba16float_surface_format_unavailable` |
| 5 | `nativeWindowDataSpaceApiUnavailable` | `native_window_dataspace_api_unavailable` |
| 6 | `scrgbDataSpaceVerificationFailed` | `scrgb_dataspace_verification_failed` |
| 7 | `surfaceConfigureFailed` | `surface_configure_failed` |
| 8 | `legacyAppleEdrUnsupported` | `legacy_apple_edr_unsupported` |

`player.screenshot()` returns raw SDR RGBA8 for the current composited frame
(video + subtitle + danmaku), even when the display is Apple EDR or Android
extended-linear. Metal, Android/wgpu, and Windows D3D11 (since 0.3.8, encoded
as SDR PNG with video and subtitles) implement capture.

Non-HDR emulator/device coverage verifies the explicit SDR fallback and its
reason. Active extended-linear output is not yet claimed as device-validated;
acceptance still requires an API 35 HDR device with `Rgba16Float +
SCRGB_LINEAR`, live HDR/SDR-ratio updates, rotation/background recovery,
multiple players, and SDR screenshot checks.

## Upscaler

Select a mode at creation time, or switch it later at runtime:

```dart
final player = ErikaPlayer(upscaler: ErikaUpscalerMode.artCnnC4F16Ds);
await player.setUpscaler(ErikaUpscalerMode.anime4kM);
```

`ErikaUpscalerMode` covers ArtCNN (`artCnnC4F16`, `artCnnC4F32`, `artCnnC4F16Ds`,
`artCnnC4F16Dn`, `artCnnC4F32Ds`, `artCnnC4F32Dn`, `artCnnR8F64`), Anime4K
(`anime4kS` ... `anime4kUl`, `anime4kDenoiseS` ... `anime4kDenoiseUl`), `fsr1`
(AMD FSR 1.0 on luma, any content), `platformVideo` (the platform's video super
resolution), `metalFxSpatial` (Apple only) and `custom`. Use
`ErikaUpscalerMode.off` to disable it. Network modes upscale the luma plane 2x;
`fsr1` and `metalFxSpatial` scale luma to the presented size and `platformVideo`
scales the whole frame.

Call `player.getUpscalerStatus()` to inspect the requested mode, active backend
(`off`, `inactive`, `building`, `scalar`, `simdgroupMatrix`, `cooperativeMatrix`,
`linalgMatrix`, `videoProcessor`, `videoToolbox`, `metalFx`, `tensorOps`), fallback
count, upscaled frame count, and recent GPU timings (`lastGpuDuration` is now
reported on Windows too). `building` means kernels are compiling in the background
and playback uses native sampling meanwhile; `inactive` means the mode cannot run on
this platform (the reason is in the diagnostics `upscaler` object).

Load your own network with `await player.loadUpscalerModel(bytes, name: 'my-model')`
(an Erika `.esr` file or an FSRCNNX / Anime4K CNN mpv hook shader; FSRCNNX is not
bundled for licensing reasons), then `setUpscaler(ErikaUpscalerMode.custom)`;
`clearUpscalerModel()` unloads it. On Linux only the JSON file-path method
(`loadUpscalerModelFile`) is available.

Platform notes:

- Windows (D3D11): every network mode including `custom`, `fsr1`, and `platformVideo`
  through NVIDIA RTX Video Super Resolution (an RTX GPU, enabled in the NVIDIA App /
  Control Panel, SDR video only) or Intel VSR. `metalFxSpatial` is `inactive`.
- Apple (Metal): every network mode including `custom`, `fsr1`, `metalFxSpatial`, and
  `platformVideo` through VideoToolbox (2x only, 8-bit 4:2:0 sources between 96x96 and
  960x960, macOS/iOS/tvOS 26+; otherwise `inactive`).
- Linux, Android and OpenHarmony (wgpu/Vulkan): every network mode including
  `custom`, and `fsr1`; `platformVideo` and `metalFxSpatial` are `inactive`. GLES
  3.0 keeps normal playback and reports an explicit `inactive` fallback.
- Web (WebGPU compute): `fsr1`, ArtCNN C4, Anime4K and `custom`; `artCnnR8F64`,
  `platformVideo` and `metalFxSpatial` throw `UnsupportedError`. WebGL2-only
  browsers render at native resolution.

See [docs/integration.md](https://github.com/AimesSoft/liberika/blob/main/docs/integration.md#upscaler) for the full matrix and
measured timings.
