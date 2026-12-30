# erika_flutter

[中文](README.zh.md) | English | [日本語](README.ja.md)

Flutter plugin for [liberika](https://github.com/AimesSoft/liberika), a Rust media
engine with hardware decoding, HDR output, ASS subtitles, danmaku and real-time
upscaling. Supports Android, iOS, macOS, Windows, Linux, tvOS, HarmonyOS and Web.

See the [changelog](CHANGELOG.md) for what changed in each version.

## Install

```yaml
dependencies:
  erika_flutter: ^0.3.9
```

The native runtime is downloaded during the build on every platform except
Linux and Web (see [Linux](#linux) and [Web](#web)).

## Quick start

```dart
final player = ErikaPlayer();
player.events.listen((event) {
  if (event.kind == ErikaEventKind.ended) {
    // Play the next item.
  }
});

await player.open(mediaUrl, startPosition: const Duration(minutes: 1));
await player.play();

// In the widget tree:
ErikaVideoView(player: player);

// When finished:
await player.dispose();
```

| Widget | Use it for |
|---|---|
| `ErikaVideoView` | The default; works on every platform. |
| `ErikaWindowOverlayVideoView` | Full-window players on macOS, iOS, tvOS, Windows and Linux (Wayland). Video is drawn in a native layer below Flutter. |
| `ErikaTextureVideoView` | Video that Flutter has to clip, fade or color-filter. SDR only. |

## Subtitles and danmaku

```dart
final track = await player.addExternalSubtitle('https://example.com/ep1.ass');
await player.selectSubtitleTrack(track);
await player.setSubtitleDelay(const Duration(milliseconds: 500));

await player.loadDanmakuFile('https://example.com/ep1.xml');
await player.sendDanmaku('Hello');
```

Subtitles use the video picture by default. To include black bars, call
`await player.setSubtitleLayout(ErikaSubtitleLayout.output)`. Use
`ErikaSubtitleLayout.picture` to restore picture-relative ASS positions.
The method returns `false` if the native runtime lacks this command.

Embedded ASS subtitles, including attached fonts, are rendered by the engine.

## Network media

```dart
await player.open(
  'https://example.com/video.mp4',
  httpHeaders: {'Referer': 'https://example.com/'},
  httpReadAheadBytes: 16 << 20, // read-ahead window, default 2 MiB
  httpBackBufferBytes: 64 << 20, // played data kept for rewinds, default 16 MiB
  httpProxy: 'http://127.0.0.1:7890', // optional; loopback hosts skip it
);
```

Headers are sent only for the media itself, not for external subtitles or
danmaku files.

## Screenshots

```dart
final bytes = await player.screenshot(
  width: 1920,
  height: 1080,
  includeDanmaku: true,
);
```

The frame includes subtitles and is returned as RGBA8 bytes, or as a PNG on
Windows.

## HDR

On Android, SDR is the default. For opaque video, `ErikaOutputMode.auto`
uses a directly composed `SurfaceView` and selects HDR10 for HDR sources
when the display, Vulkan swapchain and native window support BT.2020/PQ.
SDR sources stay SDR. The FP16 scRGB path uses `ErikaOutputMode.extendedLinear`.
Apple platforms can switch between SDR and EDR automatically.

```dart
final player = ErikaPlayer(
  outputMode: ErikaOutputMode.extendedLinear,
  edrHeadroom: 4.0,
);
final status = await player.getOutputStatus();
```

If the display can't use the requested mode, playback continues in SDR;
`getOutputStatus()` tells you what is active and why.

## Upscaling

```dart
final player = ErikaPlayer(upscaler: ErikaUpscalerMode.artCnnC4F16Ds);
await player.setUpscaler(ErikaUpscalerMode.anime4kM); // switch while playing
await player.setUpscaler(ErikaUpscalerMode.off);
```

Modes include ArtCNN, Anime4K, FSR 1 and the platform's own video super
resolution (NVIDIA RTX VSR or Intel VSR on Windows, VideoToolbox and MetalFX on
Apple platforms). To use your own model, call
`loadUpscalerModel(bytes, name: 'my-model')` and select
`ErikaUpscalerMode.custom`. `getUpscalerStatus()` shows what is running. See the
[integration guide](https://github.com/AimesSoft/liberika/blob/main/docs/integration.md#upscaler)
for which modes each platform supports.

## System media controls

The player shows its media in the system controls (Now Playing, SMTC,
MediaSession, AVSession) and handles play, pause and seek from them. Pass
metadata when opening:

```dart
await player.open(
  mediaUrl,
  metadata: ErikaMediaMetadata(title: 'Episode 1', artwork: coverBytes),
);
```

For previous and next buttons, call
`setSystemMediaNavigation(previousEnabled: true, nextEnabled: true)`. Presses
arrive as `ErikaEventKind.systemMediaNavigationRequested` events with
`event.systemMediaCommand`; your app opens the item.

To keep audio playing in the background, create the player with
`ErikaPlayer(allowBackgroundPlayback: true)`. On iOS, also enable **Background
Modes › Audio, AirPlay, and Picture in Picture** in Xcode. On Android 13 and
later, request the `POST_NOTIFICATIONS` permission so the media notification
can be shown.

## Platform setup

### Android

Requires API 26 or later. The arm64-v8a and x86_64 runtimes are included by
default; choose others with `-PerikaAndroidAbis=arm64-v8a,armeabi-v7a` or the
`ERIKA_ANDROID_ABIS` environment variable.

### iOS, macOS and tvOS

No extra setup. macOS gets a universal library; set `ERIKA_MACOS_ARCHS=arm64`
to build only one architecture.

### Windows

Install Visual Studio Build Tools with C++/WinRT and a Windows SDK. x64 and
ARM64 are supported.

On machines with two GPUs, you can choose the one Erika uses. Do it at startup,
before any video is shown:

```dart
final adapters = await ErikaPlayer.graphicsAdapters();
final gpu = adapters.where((a) => a.highPerformance && !a.software).firstOrNull;
if (gpu != null) await ErikaPlayer.setPreferredGraphicsAdapter(gpu.luid);
```

This applies to `ErikaVideoView` and `ErikaWindowOverlayVideoView`;
`ErikaTextureVideoView` always uses Flutter's GPU.

### Linux

Download the Linux archive from the
[0.3.9 release](https://github.com/AimesSoft/liberika/releases/tag/v0.3.9): x64
or ARM64, `bundled` (includes FFmpeg) or `system` (uses the system FFmpeg 8).
Set `ERIKA_LIBRARY_DIR` to its `lib/` directory before `flutter build linux`.
Hardware decoding uses NVDEC on NVIDIA and VA-API on Intel and AMD. See the
[Linux guide](https://github.com/AimesSoft/liberika/blob/main/docs/linux.md) for
dependencies.

### HarmonyOS

Requires DevEco Studio with the OpenHarmony Native SDK.

### Web

The player runs on
[`@aimessoft/liberika-web`](https://www.npmjs.com/package/@aimessoft/liberika-web),
loaded from jsDelivr when the first player is created. It needs HTTPS (or
`localhost`) and a browser with WebCodecs; start playback from a user gesture so
the browser allows sound. Use `ErikaVideoView`, and serve media with CORS
enabled. HDR, GPU selection, HTTP headers and proxies, and frame export are not
available.

With a Content-Security-Policy, allow `https://cdn.jsdelivr.net` in `script-src`,
the CDN and your media origins in `connect-src`, `'wasm-unsafe-eval'` in
`script-src`, and `worker-src blob:`. To serve the runtime yourself, copy the npm
package into your `web/` folder and set its URL before creating a player:

```dart
ErikaWebOptions.runtimeUrl = 'liberika/index.js';
```

### Building the runtime from source

Set `ERIKA_FORCE_SOURCE_BUILD=1` to build the runtime from a liberika checkout
instead of downloading it. See the
[build guide](https://github.com/AimesSoft/liberika/blob/main/docs/building.md).
