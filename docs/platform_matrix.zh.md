# liberika 平台能力矩阵

> [中文](platform_matrix.zh.md) · [English](platform_matrix.md) · [日本語](platform_matrix.ja.md)

以下平台以 0.3.9 为基线；浏览器后端已接入 Erika Web，以 npm 包和 Release 中的独立 Web 归档分发，
并有[在线演示](https://liberika.aimes-soft.com/demo/)。Linux 功能仍为实验性；0.3.7 起 Release 提供 x64 / ARM64 × bundled / system 四种包，均以 Ubuntu 22.04 构建。

| 平台 | 最低版本 | 解码 / 渲染 | 音频 | 分发与构建 |
|---|---|---|---|---|
| macOS | 11 | VideoToolbox / 软解 + Metal | CoreAudio | arm64、x64、universal；Flutter / SwiftPM |
| iOS | 13 | VideoToolbox / 软解 + Metal | AudioQueue | 真机与模拟器 XCFramework；Flutter / SwiftPM |
| tvOS | 13 | VideoToolbox / 软解 + Metal | AudioQueue | 真机与模拟器 XCFramework；Flutter / SwiftPM |
| Windows | 10 | D3D11VA / 软解 + D3D11 | WASAPI | x64 / ARM64；Flutter |
| Android | 8 / API 26 | MediaCodec / 软解 + wgpu | AAudio | 四个 ABI；Flutter |
| OpenHarmony | API 18 | AVCodec / 软解 + wgpu | OHAudio | arm64；Flutter / ArkTS OHPM |
| Linux（实验性） | glibc 2.35；system 另需 FFmpeg 8 共享库 | NVDEC / VA-API / 软解 + wgpu | PulseAudio / pipewire-pulse | x64 / ARM64 × bundled / system；Rust / C ABI / Flutter |
| 浏览器 | HTTPS / localhost；`VideoFrame`、OffscreenCanvas、WebGPU 或 WebGL2、Web Audio | WebCodecs / FFmpeg WASM + WebGPU / WebGL2 | Web Audio | npm `@aimessoft/liberika-web`、Release 预编译归档或源码构建 JS / WASM |

原生平台提供 C ABI Presenter；浏览器通过 JavaScript / TypeScript `Player` 接入。
硬件解码能力取决于编码格式、设备及驱动；浏览器会在运行时检查编码配置支持。

## 浏览器播放

音视频轨道分别优先使用 WebCodecs，不支持时按需加载 FFmpeg WASM 软解。FFmpeg WASM 支持读取 MPEG-TS 中的 Annex B H.264 或 HEVC，以及 ADTS AAC。优先使用 WebGPU，必要时回退到 WebGL2。Rust DFM 弹幕和 libass 字幕可分别启用双倍采样。支持内嵌 ASS/SSA 及字体附件、SubRip、WebVTT、UTF-8 纯文本和 MP4 定时文本，内嵌位图字幕支持 PGS、DVD（VobSub）和 DVB。外挂字幕可用 ASS/SSA、SRT 和 WebVTT。大文件远程播放需要 HTTP Range。

输出为 SDR。WebGPU 支持 ArtCNN、Anime4K、FSR 1.0 和自定义超分模型，WebGL2 按原始分辨率绘制。浏览器后端暂不支持 HDR/EDR 和 Dolby Vision 处理。编码要求与跳转限制见[浏览器指南](web.zh.md)。

## 视频表面与 HDR

| 平台 | 原生呈现 | Flutter 纹理与合成 |
|---|---|---|
| Apple | CAMetalLayer，支持 EDR | macOS IOSurface / Metal 纹理用于 Flutter 裁剪和滤镜 |
| Windows | HWND / D3D11，支持 HDR10；透明视频可用 DirectComposition | 共享 D3D11 SDR 纹理；overlay 混合切换到原生层 |
| Android | SDR 使用 TextureView，直接合成的 SurfaceView 可通过 Vulkan 使用 [Auto HDR10 或 FP16 scRGB](rendering.zh.md) | TextureView 兼容路径为 SDR |
| OpenHarmony | OHNativeWindow，wgpu / AVCodec；OHNativeBuffer 导入 | Flutter 外部纹理 |
| Linux | X11 / Wayland；Wayland 可用原生视频层 | RGBA SDR 纹理需要读回；原生层位于透明 Flutter UI 下 |

Android HDR10 / scRGB 和 Linux HDR 需要表面实际支持相应编码。查询
`erika_presenter_get_output_status` 获取当前输出、headroom 与回退原因。

Linux VA-API → Vulkan 直接导入和 WSL GPU 复制路径为实验性实现。纹理合成、
硬件解码和解码帧零拷贝是不同的路径，选择步骤在 [Linux 指南](linux.zh.md)。

## 回退字体

字幕和弹幕缺字时先用系统字体，读不了才用内嵌的 Droid Sans Fallback。

| 平台 | 系统字体 |
|---|---|
| macOS、Windows、Linux | 读系统字体 |
| Android | 按 `fonts.xml` 的语言表选择 |
| OpenHarmony | 读系统字体 |
| iOS、tvOS | 用内嵌字体。iOS 18 起和 tvOS 的系统中文字体 `PingFangUI.ttc` 轮廓在 `hvgl` 表里，FreeType 读不了 |
| 浏览器 | 读不到设备字体，用 wasm 内嵌的字体，或由 `fallbackFont` 传入 |

关掉 `embedded-fallback-font` 后没有内嵌字体：iOS、tvOS 上中文无法显示，浏览器页面必须传入字体。

## 彩色表情

弹幕里的表情用字体自带的颜色画，字幕里是单色（libass 只输出 alpha 位图）。

| 平台 | 表情字体 |
|---|---|
| macOS、iOS、tvOS | Apple Color Emoji |
| Windows | Segoe UI Emoji |
| Linux | 系统里的 Noto Color Emoji 等彩色字体，没有时为单色 |
| Android | Noto Color Emoji，国旗在 `NotoColorEmojiFlags` |
| OpenHarmony | 系统彩色字体 |
| 浏览器 | 浏览器自己的字体 |

## CI 与验证

原生构建覆盖七个预编译平台；Linux workflow 在两个原生架构上构建并检查两种依赖模式，
使用 Xvfb、Mesa、PulseAudio 检查源码与解压后的 Release 包，另在干净 22.04 环境验证运行依赖和 ABI 基线。
Flutter consumer workflow 仍检查原来的六个预编译平台；Linux 通过 `ERIKA_LIBRARY_DIR` 手工接入。
HDR 输出和平台生命周期的设备实验保存在 [验证记录目录](investigations/README.md)。

Web workflow 构建完整 WASM 包并运行独立播放器回归。Erika Web 应用已在 macOS 的
Chrome 155.0.8059.85 验证 H.264/AAC/ASS/字体附件 MKV、VP9/Opus WebM、2000 条
弹幕、实时参数、章节、截图与播放器生命周期。Safari 27.0.1 的 HEVC Main 10 / Opus / ASS
播放及 seek 已手动验证，详见[浏览器指南](web.zh.md)。2026-12-25 独立后端在 macOS 上通过 Chrome、Playwright Firefox 和 WebKit 回归，每个引擎都覆盖了 WebGPU 和 WebGL2。HEVC 仅在 Chrome 和 WebKit 上验证。
