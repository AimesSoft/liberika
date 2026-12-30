# erika_flutter

中文 | [English](README.md) | [日本語](README.ja.md)

[liberika](https://github.com/AimesSoft/liberika) 的 Flutter 插件。liberika 是用 Rust
编写的媒体引擎，支持硬件解码、HDR 输出、ASS 字幕、弹幕和实时超分。支持 Android、iOS、
macOS、Windows、Linux、tvOS、HarmonyOS 和 Web。

各版本的变化见 [CHANGELOG](CHANGELOG.md)。

## 安装

```yaml
dependencies:
  erika_flutter: ^0.3.9
```

除 Linux 和 Web 外，各平台都会在构建时自动下载原生运行库（见 [Linux](#linux) 和 [Web](#web)）。

## 快速上手

```dart
final player = ErikaPlayer();
player.events.listen((event) {
  if (event.kind == ErikaEventKind.ended) {
    // 播放下一项。
  }
});

await player.open(mediaUrl, startPosition: const Duration(minutes: 1));
await player.play();

// 在组件树中：
ErikaVideoView(player: player);

// 用完后：
await player.dispose();
```

| 组件 | 适用场景 |
|---|---|
| `ErikaVideoView` | 默认选择，所有平台可用。 |
| `ErikaWindowOverlayVideoView` | macOS、iOS、tvOS、Windows 和 Linux（Wayland）上的全窗口播放器。视频画在 Flutter 下方的原生图层里。 |
| `ErikaTextureVideoView` | 需要由 Flutter 裁剪、淡入淡出或加滤镜的视频。仅支持 SDR。 |

## 字幕与弹幕

```dart
final track = await player.addExternalSubtitle('https://example.com/ep1.ass');
await player.selectSubtitleTrack(track);
await player.setSubtitleDelay(const Duration(milliseconds: 500));

await player.loadDanmakuFile('https://example.com/ep1.xml');
await player.sendDanmaku('Hello');
```

字幕默认按视频画面定位。调用 `await player.setSubtitleLayout(ErikaSubtitleLayout.output)` 可让字幕使用包含黑边的完整输出区域。用 `ErikaSubtitleLayout.picture` 恢复相对画面的 ASS 定位。如果运行库缺少此命令，方法会返回 `false`。

内嵌的 ASS 字幕（包括附带的字体）由引擎渲染。

## 网络媒体

```dart
await player.open(
  'https://example.com/video.mp4',
  httpHeaders: {'Referer': 'https://example.com/'},
  httpReadAheadBytes: 16 << 20, // 预读窗口，默认 2 MiB
  httpBackBufferBytes: 64 << 20, // 为回退保留的已播放数据，默认 16 MiB
  httpProxy: 'http://127.0.0.1:7890', // 可选；本机地址不走代理
);
```

请求头只用于媒体本身，外挂字幕和弹幕文件不会带上。

## 截图

```dart
final bytes = await player.screenshot(
  width: 1920,
  height: 1080,
  includeDanmaku: true,
);
```

截图包含字幕，返回 RGBA8 字节；Windows 上返回 PNG。

## HDR

Android 默认输出 SDR。不透明视频指定 `ErikaOutputMode.auto` 后使用直接合成的 `SurfaceView`，当显示器、Vulkan 交换链和原生窗口均支持 BT.2020/PQ 时，HDR 视频可以输出 HDR10。SDR 片源保持 SDR。FP16 scRGB 使用 `ErikaOutputMode.extendedLinear`。Apple 平台可自动切换 SDR 和 EDR。

```dart
final player = ErikaPlayer(
  outputMode: ErikaOutputMode.extendedLinear,
  edrHeadroom: 4.0,
);
final status = await player.getOutputStatus();
```

如果显示器用不了所请求的模式，会以 SDR 继续播放；`getOutputStatus()` 可以查看当前
生效的模式和原因。

## 超分

```dart
final player = ErikaPlayer(upscaler: ErikaUpscalerMode.artCnnC4F16Ds);
await player.setUpscaler(ErikaUpscalerMode.anime4kM); // 播放中切换
await player.setUpscaler(ErikaUpscalerMode.off);
```

可选模式包括 ArtCNN、Anime4K、FSR 1，以及平台自带的视频超分（Windows 上的 NVIDIA RTX
VSR 或 Intel VSR，Apple 平台上的 VideoToolbox 和 MetalFX）。要使用自己的模型，调用
`loadUpscalerModel(bytes, name: 'my-model')` 并选择 `ErikaUpscalerMode.custom`。
`getUpscalerStatus()` 显示当前的运行情况。各平台支持哪些模式见
[集成指南](https://github.com/AimesSoft/liberika/blob/main/docs/integration.md#upscaler)。

## 系统媒体控制

播放器会在系统媒体控制（Now Playing、SMTC、MediaSession、AVSession）中显示正在播放
的内容，并响应来自那里的播放、暂停和拖动。打开媒体时传入元数据：

```dart
await player.open(
  mediaUrl,
  metadata: ErikaMediaMetadata(title: 'Episode 1', artwork: coverBytes),
);
```

需要上一项、下一项按钮时，调用
`setSystemMediaNavigation(previousEnabled: true, nextEnabled: true)`。按下后会收到
`ErikaEventKind.systemMediaNavigationRequested` 事件，`event.systemMediaCommand`
说明是哪个按钮，由应用打开对应的项目。

要在后台继续播放音频，用 `ErikaPlayer(allowBackgroundPlayback: true)` 创建播放器。
iOS 还需要在 Xcode 中开启 **Background Modes › Audio, AirPlay, and Picture in
Picture**；Android 13 及以上需要申请 `POST_NOTIFICATIONS` 权限，才能显示媒体通知。

## 平台配置

### Android

要求 API 26 及以上。默认包含 arm64-v8a 和 x86_64 的运行库；用
`-PerikaAndroidAbis=arm64-v8a,armeabi-v7a` 或环境变量 `ERIKA_ANDROID_ABIS` 选择其他 ABI。

### iOS、macOS 和 tvOS

无需额外配置。macOS 默认使用通用库；设置 `ERIKA_MACOS_ARCHS=arm64` 可以只构建一种架构。

### Windows

安装带 C++/WinRT 的 Visual Studio Build Tools 和 Windows SDK。支持 x64 和 ARM64。

在有两块显卡的机器上，可以指定 Erika 使用哪一块。请在启动时、显示任何视频之前设置：

```dart
final adapters = await ErikaPlayer.graphicsAdapters();
final gpu = adapters.where((a) => a.highPerformance && !a.software).firstOrNull;
if (gpu != null) await ErikaPlayer.setPreferredGraphicsAdapter(gpu.luid);
```

这对 `ErikaVideoView` 和 `ErikaWindowOverlayVideoView` 生效；`ErikaTextureVideoView`
始终使用 Flutter 所在的显卡。

### Linux

从 [0.3.9 Release](https://github.com/AimesSoft/liberika/releases/tag/v0.3.9) 下载 Linux
压缩包：选择 x64 或 ARM64，`bundled`（内置 FFmpeg）或 `system`（使用系统的 FFmpeg 8）。
运行 `flutter build linux` 之前，把 `ERIKA_LIBRARY_DIR` 设为其中的 `lib/` 目录。
硬件解码在 NVIDIA 上使用 NVDEC，在 Intel 和 AMD 上使用 VA-API。依赖见
[Linux 指南](https://github.com/AimesSoft/liberika/blob/main/docs/linux.md)。

### HarmonyOS

需要安装带 OpenHarmony Native SDK 的 DevEco Studio。

### Web

播放器运行在
[`@aimessoft/liberika-web`](https://www.npmjs.com/package/@aimessoft/liberika-web) 上，
创建第一个播放器时从 jsDelivr 加载。需要 HTTPS（或 `localhost`）和支持 WebCodecs 的浏览器；
请在用户操作中开始播放，浏览器才会允许出声。使用 `ErikaVideoView`，媒体服务器需要开启 CORS。
HDR、显卡选择、HTTP 请求头和代理、帧导出在 Web 上不可用。

如果设置了 Content-Security-Policy，在 `script-src` 中允许 `https://cdn.jsdelivr.net`，
在 `connect-src` 中允许该 CDN 和媒体所在的源，在 `script-src` 中加上 `'wasm-unsafe-eval'`，
并允许 `worker-src blob:`。要自己托管运行库，把 npm 包复制到 `web/` 目录，并在创建播放器之前
设置地址：

```dart
ErikaWebOptions.runtimeUrl = 'liberika/index.js';
```

### 从源码构建运行库

设置 `ERIKA_FORCE_SOURCE_BUILD=1`，即可从 liberika 源码构建运行库，而不是下载。见
[构建指南](https://github.com/AimesSoft/liberika/blob/main/docs/building.md)。
