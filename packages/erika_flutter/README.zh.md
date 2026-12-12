# erika_flutter

[中文](README.zh.md) | [English](README.md) | [日本語](README.ja.md)

liberika 媒体播放引擎的 Flutter plugin。

[pub.dev](https://pub.dev/packages/erika_flutter) 当前公开版为 **0.3.7**（核验日期：
2026-11-16）。请使用配套的原生运行库并重新构建应用。

自 0.3.5 起，Windows 原生视频位于透明 Flutter 宿主下方，控件和菜单可正常显示；
仅替换 DLL 无法应用插件的窗口层级修复。`addExternalSubtitle` 失败仍由该调用返回错误，
但不再发出全局播放错误或中断已打开的视频。0.3.6 新增彩色 Emoji 弹幕和字体回退改进，
字幕 Emoji 仍为单色。0.3.7 新增 Bilibili mode 7 的定位、直线运动、时长及透明度渐变，
并提供下述 Linux 预编译包；mode 7 旋转、多行及 mode 8 / 9 尚不支持。

插件让 Dart 不进入热路径：

- Dart 只暴露低频播放器命令和事件流。
- 原生插件提供窗口叠加、platform view 与 Flutter 纹理三种接入方式，对应 `ErikaWindowOverlayVideoView`、`ErikaVideoView` 和 `ErikaTextureVideoView`。具体平台实现见下方。
- macOS 插件加载 liberika 动态库。
- iOS 插件链接 liberika 静态库。
- tvOS 插件链接 liberika 静态库，并在 Apple TV platform view 中承载 Metal layer。
- Windows 插件链接 liberika C ABI DLL，默认下载经过校验的预编译运行库。
- Android 插件默认按 ABI 下载经过校验的预编译 `liberika_capi.so`，并由 `Choreographer` 驱动原生 surface。两平台均可通过配置改为源码构建。
- HarmonyOS 插件注册 Flutter 外部纹理，把它的 `OHNativeWindow` attach 给 liberika，并用 OHAudio 做低延迟 PCM 输出。
- liberika 通过 `ErikaPresenterHandle` 负责播放、渲染、音频、时序和 overlay。

## 起始位置、播放结束与字幕

使用 0.3.1 或更新版插件及配套原生运行库时，`open(startPosition:)` 会请求引擎在呈现第一帧前
跳转到指定位置。若旧版原生运行库不支持，返回 `false`，媒体仍从头打开，宿主可随后
调用 seek。起始位置省略或非正数时从头打开并返回 `true`。

```dart
final player = ErikaPlayer();
final subscription = player.events.listen((event) {
  if (event.kind == ErikaEventKind.ended) {
    // 媒体自然播放结束，可在这里切换到下一项。
  }
});
const start = Duration(minutes: 1, seconds: 30);
final accepted = await player.open(mediaUrl, startPosition: start);
if (!accepted) await player.seek(start); // 兼容旧版运行库。
await player.play();

final supported = await player.setSubtitleDelay(const Duration(milliseconds: 500));
final currentText = await player.subtitleText();
// 宿主不再需要时取消 subscription 并释放播放器。
```

`ended` 仅在自然播放结束引起的 `stopped` 状态之后发出，主动停止不会触发。
字幕偏移为正数时延后显示、负数时提前显示；内嵌和外挂字幕均生效，范围限制为
±10 分钟。`setSubtitleDelay` 在原生运行库无法应用时返回 `false`。
`subtitleText()` 获取应用偏移后当前显示的文本，并去除 ASS 覆盖标签；位图字幕没有
文本，运行库无法提供文本时返回 `null`。不再使用时应取消事件订阅并释放播放器。

## Video Surfaces

全播放器 macOS/iOS/tvOS UI 推荐使用 `ErikaWindowOverlayVideoView`。它会在 Flutter 布局中预留矩形区域，同时插件在旁边托管一个原生 `CAMetalLayer`，让视频保持在 Flutter platform-view compositor 之外。

Windows 上 `ErikaWindowOverlayVideoView` 以 sibling surface 的形式托管一个 window-level Direct3D 11 swapchain，遵循同样的 overlay 模型。

需要标准 Flutter platform view 时则使用 `ErikaVideoView`。Android 的 SDR 视频 surface 是原生 `TextureView`；`ErikaOutputMode.extendedLinear` player 则通过 `PlatformViewLink`/Hybrid Composition 创建 `SurfaceView`，因为 scRGB 不能经过 Flutter texture-layer composition。插件把借用的 `Surface` 交给 liberika，并完整处理创建、resize、销毁、音频焦点、HDR eligibility 和 vsync tick。

Windows 的 `ErikaVideoView` 同样使用原生 swapchain，支持 HDR10。需要 Flutter 裁剪、透明度或颜色滤镜时使用 SDR 的 `ErikaTextureVideoView`：默认 `srcOver` 使用 BGRA8 GPU snapshot，`overlay` 使用 Windows Composition。

## Linux Setup

从 [0.3.7 Release](https://github.com/AimesSoft/liberika/releases/tag/v0.3.7) 下载匹配架构的
Linux x64 或 ARM64 包，选择 `bundled`（内嵌 FFmpeg 与字体栈）或 `system`
（依赖 ABI 兼容的 FFmpeg 8 共享库及系统字体库）。四个包均以 Ubuntu 22.04 / glibc 2.35
为基线；bundled 仍需要系统音频、图形库及驱动，system 不能仅安装 `ffmpeg` 命令。
将 `ERIKA_LIBRARY_DIR` 指向解压后的 `lib/`，再运行 `flutter build linux`。
Linux 包目前不会自动下载。依赖列表和源码构建见 [Linux 指南](https://github.com/AimesSoft/liberika/blob/main/docs/linux.zh.md)。

`ErikaTextureVideoView` 使用 GTK Flutter 纹理；Linux 上的 `ErikaVideoView` 也选择此路径。视频、字幕和弹幕在 GPU 合成后读回 RGBA，输出为 SDR。Wayland 下可用 `ErikaWindowOverlayVideoView` 把原生视频层放在透明 Flutter UI 下方，避免每帧读回；它要求 Wayland 会话，不适用于 X11。

NVIDIA 使用 CUDA/NVDEC，Intel/AMD 使用 VA-API，可回退 FFmpeg 软件解码。WSLg 可通过 `GALLIUM_DRIVER=d3d12 WGPU_BACKEND=gl` 选择 Mesa D3D12 渲染。

## macOS Setup

macOS CocoaPods 构建阶段默认下载并打包经校验、签名的 `liberika_capi.dylib`，默认 arm64+x86_64 universal。通过 `ERIKA_MACOS_ARCHS=arm64`、`x86_64` 或 `arm64,x86_64` 选择架构。运行时通过 `dlopen` 加载；`ERIKA_CAPI_DYLIB` 可覆盖加载路径，`ERIKA_MACOS_CAPI_DYLIB` 可指定要打包的本地动态库（例如发版前本地 `cargo build -p erika_capi --release` 的产物），不做校验和检查，缺少正在构建的架构时构建失败。

macOS 通过 Now Playing 和 Remote Command Center 提供媒体信息、播放、暂停、停止及进度控制。

## 预构建包与源码构建

插件默认下载与当前版本对应的 原生库，并校验 SHA-256。下载失败或校验不一致会明确报错，不会静默回退源码构建。只有在 liberika checkout 中调试源码时才设置 `ERIKA_FORCE_SOURCE_BUILD=1`。自定义 `ERIKA_PREBUILT_TAG` 时，单 ABI 构建须提供对应的 `ERIKA_PREBUILT_SHA256`；Android 多 ABI 构建则须分别提供 `ERIKA_PREBUILT_SHA256_ARM64_V8A`、`ERIKA_PREBUILT_SHA256_ARMEABI_V7A`、`ERIKA_PREBUILT_SHA256_X86_64` 和 `ERIKA_PREBUILT_SHA256_X86`。完整发布方式见 [发布指南](https://github.com/AimesSoft/liberika/blob/main/docs/releasing.zh.md)。
Android 会为每个实际请求的 ABI 只下载一个约 20–22MB 的 runtime 归档，不会获取四 ABI 合并 C API 包或其中的静态库。

源码构建时，macOS 使用 `ERIKA_MACOS_ARCHS=arm64|x86_64|universal`，Windows 使用 `ERIKA_WINDOWS_ARCH=x64|arm64`，Android 使用 `ERIKA_ANDROID_ABIS=arm64-v8a,armeabi-v7a,x86_64,x86`。直接构建原生库时，`xtask --target`、`ERIKA_NATIVE_TARGET` 和 `cargo build --target` 必须使用同一个 target。详细示例见 [构建指南](https://github.com/AimesSoft/liberika/blob/main/docs/building.zh.md)。

## iOS Setup

iOS CocoaPod script phase 默认下载经校验的 C ABI 静态库。只有显式源码构建时才需要 Rust 和对应 iOS target。

宿主应用必须在 Xcode 的 Signing & Capabilities 中启用 Background Modes > Audio, AirPlay, and Picture in Picture，或在 `Info.plist` 的 `UIBackgroundModes` 中加入 `audio`。iOS、tvOS 和 macOS 会注册 Now Playing 信息及系统播放控制；建议通过 `ErikaMediaMetadata` 提供标题、作者、专辑和封面图片字节。

后台播放默认关闭。需要后台继续播放音频时，创建播放器时设置 `ErikaPlayer(allowBackgroundPlayback: true)`。宿主未启用上述 Background Mode 时，即使设置该选项，iOS 也不会保证后台持续播放。

```dart
final player = ErikaPlayer(
  allowBackgroundPlayback: true,
);

final artwork = await rootBundle.load('assets/cover.jpg');
await player.open(
  mediaUrl,
  metadata: ErikaMediaMetadata(
    title: '标题',
    artist: '作者',
    album: '专辑',
    artwork: artwork.buffer.asUint8List(),
  ),
);
await player.play();
```

`allowBackgroundPlayback` 是播放器创建选项，播放器创建后不能动态修改。设为 `false` 时，App 进入后台会暂停播放，返回前台后保持暂停；设为 `true` 时，后台暂停视频解码但继续播放音频，返回前台后恢复视频。系统媒体面板支持播放、暂停和进度调整。封面应传入 JPEG、PNG 等完整编码图片字节，而不是原始像素数据。

## 系统媒体上一项与下一项

播放列表应用可以按当前条目启用系统媒体面板的上一项和下一项按钮。liberika 不会自行选择
媒体，而是发出 `systemMediaNavigationRequested` 事件，让 Dart 始终作为播放列表的唯一
数据源。当前条目变化后应同步更新按钮能力。

```dart
import 'dart:async';

import 'package:erika_flutter/erika_flutter.dart';

class PlaylistController {
  final ErikaPlayer player = ErikaPlayer(allowBackgroundPlayback: true);
  final List<({String title, String url})> items = <({String title, String url})>[
    (title: '第 1 集', url: 'https://example.com/episode-1.mp4'),
    (title: '第 2 集', url: 'https://example.com/episode-2.mp4'),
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

该能力默认关闭，并适用于 iOS、tvOS、macOS、Android、Windows 和 HarmonyOS。切集期间应暂时
关闭两个按钮并阻止重复请求；切换成功后再更新索引、metadata 和按钮能力。该 API 只上报
`previous` 和 `next`，播放、暂停、停止与进度调整仍由各平台的原生系统媒体集成直接处理。

## tvOS Setup

tvOS CocoaPod script phase 默认下载 Apple TV 真机与模拟器的 C ABI 静态库。显式源码构建需要带源码组件的 nightly：

- `rustup toolchain install nightly --component rust-src`

脚本会根据当前 Xcode SDK 与架构选择 `aarch64-apple-tvos`、
`aarch64-apple-tvos-sim` 或 `x86_64-apple-tvos`，并通过
`-Z build-std=std,panic_abort` 完成编译。

## Windows Setup

Windows 插件在 CMake 构建中下载经校验的 `erika_capi.dll`，按生成器的 x64/ARM64 架构选择，并部署到应用旁边。可用 CMake cache 或环境变量 `ERIKA_WINDOWS_ARCH=x64|arm64` 显式选择架构。普通接入需要 Visual Studio Build Tools 和含 C++/WinRT 的 Windows SDK。

设置 `ERIKA_FORCE_SOURCE_BUILD=1` 时才需要对应 MSVC target 的 Rust 工具链，以及通过 `xtask` 构建的原生依赖。调试本地 checkout 可同时设置 `ERIKA_REPO_ROOT`。

Windows 通过 System Media Transport Controls 发布标题、作者、专辑、封面、播放状态和时间线，并支持系统播放、暂停和进度调整。需要包含 C++/WinRT 的 Windows SDK；插件会自动链接所需的 WinRT 系统库。

Windows 上每个 presenter 运行在自己的原生 worker 线程上（create、命令、surface attach/resize/detach、渲染 tick、截图和 destroy），帧请求会合并。方法结果、`EventSink` 事件、SMTC 更新、texture 注册和 HWND/DirectComposition 操作仍留在平台线程。设置 `ERIKA_FLUTTER_FRAME_TRACE=1` 会为每个 presenter 记录一次 `presenter_worker`，并记录在 worker 上测得的慢 tick（`frame_tick ... work_ms=`）。

Linux 采用同样的 owner 模型（16 ms 单调时钟；GTK、view 与 texture 注册留在平台线程）。OpenHarmony 为每个 presenter 提供一个 owner 线程，每个 N-API 函数还有在 ArkTS 线程 resolve promise 的 `...Async` 变体；`ErikaOhosPlayerFromId` 现在返回 null。Android 为每个 presenter 使用专用的 `HandlerThread`。在 macOS、iOS 和 tvOS 上，每个 presenter 拥有专用线程（`ErikaPresenterOwner.swift`），负责 create、命令、渲染、事件轮询、截图和 destroy；`CVDisplayLink`/`CADisplayLink` 只负责唤醒它，缓慢的 `open`、`seek` 或 `dispose` 不再阻塞 UI 线程或延迟渲染。

## Android Setup

Android Gradle 构建默认为选定 ABI 下载经校验的运行时。最低 Android API 26；生成的 `jniLibs` 包含 `liberika_capi.so` 和匹配 ABI 的 NDK `libc++_shared.so`。默认选择 arm64 与 x86_64；可通过 `-PerikaAndroidAbis=arm64-v8a,x86_64` 或 `ERIKA_ANDROID_ABIS` 指定。

Android `content://` 媒体和字幕 URI 会通过 `ContentResolver` 打开并 detach，连同 provider 的 offset/length 作为由 Rust 接管所有权的 `fd://` source 传入 liberika。

Android 使用 MediaSession 和媒体通知接入锁屏、蓝牙耳机及系统媒体面板。`allowBackgroundPlayback: true` 时会启动 `mediaPlayback` 前台 Service，并在后台仅驱动音频；插件 Manifest 已声明前台服务和 Android 13+ 通知权限，但宿主应用仍需按产品流程向用户请求 `POST_NOTIFICATIONS` 运行时权限。该权限被拒绝时，系统媒体会话仍可工作，但通知展示取决于 Android 版本和系统策略。

Android 最低版本仍为 API 26。Extended-linear 还要求 native-window dataspace API（API
28+）；API 26/27 会继续 SDR 播放并报告对应 fallback。API 34+ 上，插件会监听
`Display.registerHdrSdrRatioChangedListener`，把真实 ratio 变化发布给 liberika，让 wgpu 无需
重新 attach surface 就能更新后续帧 target 和输出状态。API 35 上插件还会按
`SurfaceView` 设置 desired HDR headroom，不修改宿主的全局 Window。

## Web Setup

在 Web 上，`ErikaPlayer` 和 `ErikaVideoView` 运行在 liberika 的浏览器运行时
[`@aimessoft/liberika-web`](https://www.npmjs.com/package/@aimessoft/liberika-web)
之上（WebCodecs 与 WASM，不需要原生库）。`ErikaVideoView` 把播放器的 `<canvas>`
作为 platform view 嵌入，请使用它，而不是 texture 与 overlay 视图。

要求：安全上下文（HTTPS 或 `localhost`），浏览器需支持 WebCodecs 的
`VideoDecoder` 与 `AudioDecoder`、`OffscreenCanvas` 和 WebGL2（有 WebGPU 时会使用）。
不需要跨源隔离。请在用户手势中调用 `play()`，浏览器才会允许音频。

运行时在首次使用时从 jsDelivr 导入，并固定为与本包版本一致的
`@aimessoft/liberika-web@0.3.9`。在 Content-Security-Policy 下，页面需要在 `script-src`
（模块及其启动的 worker）和 `connect-src`（worker 从该源获取两个 `.wasm` 文件）中允许 CDN 源，
在 `script-src` 中加入 `'wasm-unsafe-eval'` 以编译 WASM，并允许 `worker-src blob:`
（跨源运行时通过同源 blob 启动 worker）。媒体所在的源同样需要 `connect-src`（`blob:` URL 需加入 `blob:`）。
运行时由自己的源提供时，只需 `script-src 'self' 'wasm-unsafe-eval'`、`connect-src 'self'` 和
`worker-src 'self'`。如需自托管，把 npm 包目录（`index.js`、`worker.js`、两个
`.wasm` 文件和 `licenses/`）复制到应用的 `web/` 目录，并在创建播放器之前设置：

```dart
ErikaWebOptions.runtimeUrl = 'liberika/index.js';
// 仅在不允许 `worker-src blob:`，或运行时位于其他源时需要：
ErikaWebOptions.workerUrl = 'liberika/worker.js';
```

`open` 接受 `http(s)` URL（服务器需允许 CORS；超过 8 MiB 的文件需要字节范围响应并暴露
`Content-Range`），也接受由 `URL.createObjectURL` 生成的 `blob:` URL，运行时会分块读取。
不能使用 `httpHeaders` 和本地文件路径。

支持：播放控制、倍速、音量与静音；状态、位置、时长事件；音轨与字幕轨、章节与容器信息；
内嵌 ASS/SSA（含附件字体）以及外挂 ASS/SRT/WebVTT；字幕缩放与延迟；XML/JSON 弹幕文件、
常用弹幕配置、全局偏移和 `sendDanmaku`（滚动弹幕）；PNG `screenshot`（始终包含字幕和弹幕，
仅按 `width` 缩放）；WebGPU 超分（FSR 1、ArtCNN C4、Anime4K、自定义模型）。输出为 SDR。

不可用的功能会抛出 `UnsupportedError`（Dart API 已约定返回 `false` / `null` / 空列表的除外）：
HDR 与 EDR 输出模式、打包 alpha 视频、显卡选择、输出/资源/presenter 状态、诊断与日志、
字幕样式与内存字体、按轨道删除/启用/偏移弹幕、`open` 的 HTTP 头、预读与回看缓冲大小、GIF 与帧导出、
`setMediaMetadata` 与 `setSystemMediaNavigation`。起始位置会使 `open` 返回 `false`，请在之后 seek。
无法创建播放器时（浏览器不支持、运行时无法访问），`ErikaVideoView` 会显示错误，或显示 `errorBuilder` 返回的内容。没有浏览器对应项的弹幕调节项（描边、阴影、自定义字体、轨道间距、堆叠与数量上限）
会被忽略。

## HarmonyOS Setup

HarmonyOS 模块需要 DevEco Studio 的 OpenHarmony Native SDK。CMake 默认下载并校验
`liberika_capi.so`，再与 `liberika_flutter.so` 一起打包。只有显式设置
`ERIKA_FORCE_SOURCE_BUILD=1` 时才需要 Rust 的 `aarch64-unknown-linux-ohos` target。

HarmonyOS 使用 AVSession 发布媒体元数据、封面、播放状态、进度和倍速，并接收系统播放、暂停、停止及进度调整命令。

HarmonyOS 上请使用 `ErikaVideoView`。它注册 Flutter 外部纹理，把纹理 surface 取为
`OHNativeWindow`，并通过 wgpu Vulkan 渲染。音频走 OHAudio，交错 f32 PCM。

视频解码默认使用 HarmonyOS AVCodec 硬解，支持 H.264 和 HEVC。AVCodec 渲染到
Surface，其 `OHNativeBuffer` 作为 Vulkan 外部图像导入，再由 Vulkan YCbCr sampler
解析，因此帧无需 CPU 拷贝即可到达合成器。不具备所需 Vulkan 扩展的设备回退到
FFmpeg 软解 + CPU 上传；回退会通过 `VideoDecoderChanged` 事件和 presenter 诊断
上报，而不是让播放失败。

## HTTP 请求头

播放 HTTP(S) 视频时，可以通过 `httpHeaders` 传递请求头：

```dart
await player.open(
  'https://example.com/video.mp4',
  httpHeaders: <String, String>{
    'Authorization': 'Bearer token',
    'Referer': 'https://example.com/',
  },
);
```

请求头会随 HEAD、Range GET 和预取请求发送，仅对 HTTP(S) URL 生效；`content://` 和本地
文件播放不使用这些请求头。请避免在应用日志中输出 Authorization、Cookie 等敏感值。

播放引擎自己生成的请求头会被拒绝而不是合并：`Range`、`Host`、`Content-Length`、
`Transfer-Encoding`、`Connection`（大小写不敏感）会让 `open` 抛出异常，不符合 HTTP
字段规则的名称和值同样如此。若打包的 native library 是 0.1.3 或更早的预编译产物（早于
HTTP 请求头支持），带请求头的 `open` 会抛出异常，而不是静默丢弃它们。

请求头只作用于媒体 source——外挂字幕轨道和弹幕 sidecar 文件仍然不带这些请求头拉取。

## HTTP 预读窗口与回看预算

可通过 `httpReadAheadBytes` 为单次 HTTP(S) 打开设置预读窗口：

```dart
await player.open(
  'https://example.com/video.mp4',
  httpReadAheadBytes: 16 * 1024 * 1024,
);
```

正数会覆盖 `ERIKA_HTTP_READAHEAD_BYTES`；null 或 0 会优先采用该环境变量，未设置时使用
native 的 2 MiB 默认值。本地文件忽略此参数。0.1.7 或更早的 native library 不包含新的
options 入口，因此请求预读调参时会抛出明确错误，而不会静默丢弃设置。

`httpBackBufferBytes` 用于设置 HTTP(S) 回看预算，即保留多少已播放数据，使范围内的回退
无需网络请求即可本地命中：

```dart
await player.open(
  'https://example.com/video.mp4',
  httpBackBufferBytes: 89 * 1024 * 1024,
);
```

正数会覆盖 native 的 16 MiB 默认值；null 或 0 保持默认。高码率媒体应按码率设置：71 Mbps
下回退 10 秒约需 89 MB，固定默认值装不下，超出范围的每次回退都会重新锚定数据流而不是
本地命中。本地文件忽略此参数。

## Output Mode

`ErikaPlayer()` 会让 Apple 插件根据当前屏幕和环境选择 SDR 或 Apple EDR；Android 默认
为 SDR。若要从 Dart 强制 Apple EDR：

```dart
final player = ErikaPlayer(
  outputMode: ErikaOutputMode.appleEdr,
  edrHeadroom: 4.0,
);
```

使用 `ErikaOutputMode.sdr` 可强制 SDR 输出。

Android 的高 headroom 模式是 FP16 **extended-linear scRGB**，不是 HDR10/PQ：

```dart
final player = ErikaPlayer(
  outputMode: ErikaOutputMode.extendedLinear,
  edrHeadroom: 4.0,
);
```

`edrHeadroom` 是内容 headroom 上限。Extended-linear player 未传该参数时，liberika 使用默认
4x 内容上限，同时给 `SurfaceView` 传 desired headroom `0`（系统 auto）。显式值在 API 35
上还会作为 per-`SurfaceView` desired headroom。显示器当前 HDR/SDR ratio 可用时，会进一步
约束 wgpu 的有效 target。

只有显示器/surface 支持 HDR、view 是 Hybrid Composition `SurfaceView`、wgpu 选择
Vulkan、surface 暴露 `Rgba16Float`，且配置后的 native window 回读为
`ADATASPACE_SCRGB_LINEAR`（`406913024`、`0x18410000`）时，该模式才会激活。GLES、
`TextureView`、缺少 FP16 或 dataspace 验证失败都会明确回退 SDR。Android scRGB 使用
BT.709 primaries，`1.0 = 80 nit`；不使用 PQ 或 HDR10 metadata。

始终查询协商结果，不要把请求值当成实际输出：

```dart
final status = await player.getOutputStatus();
if (!status.extendedLinearActive) {
  debugPrint(
    'Erika output fallback: '
    '${status.fallbackReason.label} (${status.fallbackReason.nativeValue})',
  );
}
```

`ErikaOutputStatus` 有 13 个字段：`requestedMode`、`activeEncoding`、
`surfaceFormat`、`nativeDataSpace`、`requestedHeadroom`、`activeHeadroom`、
`activeHeadroomKnown`、`extendedLinearActive`、`fallbackReason`、
`fallbackCount`、`dataSpaceFailures`、`headroomUpdates`、
`extendedLinearFrames`。Android scRGB 真正激活时为
`androidExtendedLinearScRgb + sixteenBitFloat + nativeDataSpace 406913024`。
API 34+ 上，Android 暴露有效 ratio 时，`activeHeadroom` 是当前显示器 HDR/SDR ratio，
`activeHeadroomKnown` 为 true；ratio 不可用时，该值只是 fallback，
`activeHeadroomKnown` 为 false。只有 known 状态或 ratio 真实变化时，`headroomUpdates`
才增长；重复 listener 通知会被忽略。

`ErikaOutputFallbackReason` 是稳定 ABI 数值：

| 码 | Dart 值 | 稳定 label |
|----|---------|------------|
| 0 | `none` | `none` |
| 1 | `displayHdrUnsupported` | `display_hdr_unsupported` |
| 2 | `hybridCompositionRequired` | `hybrid_composition_required` |
| 3 | `wgpuBackendNotVulkan` | `wgpu_backend_not_vulkan` |
| 4 | `rgba16FloatSurfaceFormatUnavailable` | `rgba16float_surface_format_unavailable` |
| 5 | `nativeWindowDataSpaceApiUnavailable` | `native_window_dataspace_api_unavailable` |
| 6 | `scrgbDataSpaceVerificationFailed` | `scrgb_dataspace_verification_failed` |
| 7 | `surfaceConfigureFailed` | `surface_configure_failed` |
| 8 | `legacyAppleEdrUnsupported` | `legacy_apple_edr_unsupported` |

`player.screenshot()` 返回当前合成帧（视频 + 字幕 + 弹幕）的原始 SDR RGBA8；即使显示为
Apple EDR 或 Android extended-linear 也一样。Metal、Android/wgpu 与 Windows D3D11
（自 0.3.8 起，返回含视频与字幕的 SDR PNG 字节）均已实现截图。

非 HDR 模拟器/设备覆盖验证的是明确 SDR 回退及其 reason。Active extended-linear 尚不宣称
已通过真机验证；仍需在 API 35 HDR 真机上验收 `Rgba16Float + SCRGB_LINEAR`、旋转/前后台
恢复、动态 HDR/SDR ratio 更新、多 player 和 SDR 截图。

## Upscaler

可以在创建时选择模式，也可以在运行时切换：

```dart
final player = ErikaPlayer(upscaler: ErikaUpscalerMode.artCnnC4F16Ds);
await player.setUpscaler(ErikaUpscalerMode.anime4kM);
```

`ErikaUpscalerMode` 包括 ArtCNN（`artCnnC4F16`、`artCnnC4F32`、`artCnnC4F16Ds`、`artCnnC4F16Dn`、`artCnnC4F32Ds`、`artCnnC4F32Dn`、`artCnnR8F64`）、Anime4K（`anime4kS` ... `anime4kUl`、`anime4kDenoiseS` ... `anime4kDenoiseUl`）、`fsr1`（亮度上的 AMD FSR 1.0，适用于任意内容）、`platformVideo`（平台自带的视频超分）、`metalFxSpatial`（仅 Apple）和 `custom`。使用 `ErikaUpscalerMode.off` 关闭。网络类模式把亮度平面放大 2 倍；`fsr1` 与 `metalFxSpatial` 把亮度缩放到呈现尺寸，`platformVideo` 缩放整帧。

`player.getUpscalerStatus()` 会返回请求模式、当前后端（`off`、`inactive`、`building`、`scalar`、`simdgroupMatrix`、`cooperativeMatrix`、`linalgMatrix`、`videoProcessor`、`videoToolbox`、`metalFx`、`tensorOps`）、fallback 次数、超分帧数和最近 GPU timing（Windows 上现在也会报告 `lastGpuDuration`）。`building` 表示 kernel 正在后台编译，期间播放使用原生采样；`inactive` 表示该模式在此平台无法运行（原因见诊断 `upscaler` 对象）。

用 `await player.loadUpscalerModel(bytes, name: 'my-model')` 加载自己的网络（Erika `.esr` 文件，或 FSRCNNX / Anime4K CNN 的 mpv hook shader；因授权原因不内置 FSRCNNX），然后 `setUpscaler(ErikaUpscalerMode.custom)`；`clearUpscalerModel()` 将其卸载。Linux 上只有 JSON 文件路径方法（`loadUpscalerModelFile`）。

平台说明：

- Windows（D3D11）：所有网络模式（含 `custom`）、`fsr1`，以及通过 NVIDIA RTX Video Super Resolution（需要 RTX GPU，在 NVIDIA App / 控制面板中启用，仅限 SDR 视频）或 Intel VSR 实现的 `platformVideo`。`metalFxSpatial` 为 `inactive`。
- Apple（Metal）：所有网络模式（含 `custom`）、`fsr1`、`metalFxSpatial`，以及通过 VideoToolbox 的 `platformVideo`（仅 2x，8 位 4:2:0 片源，尺寸 96x96 到 960x960，macOS/iOS/tvOS 26+；否则为 `inactive`）。
- Linux、Android 与 OpenHarmony（wgpu/Vulkan）：支持包括 `custom` 在内的全部网络模式以及 `fsr1`；`platformVideo` 与 `metalFxSpatial` 为 `inactive`。GLES 3.0 会保持普通播放，并明确报告 `inactive` 回退。
- Web（WebGPU compute）：`fsr1`、ArtCNN C4、Anime4K 与 `custom`；`artCnnR8F64`、
  `platformVideo` 和 `metalFxSpatial` 会抛出 `UnsupportedError`。仅有 WebGL2 的浏览器按原始分辨率渲染。

完整矩阵与实测耗时见 [docs/integration.zh.md](https://github.com/AimesSoft/liberika/blob/main/docs/integration.zh.md#超分)。
