# liberika platform capability matrix

> [中文](platform_matrix.zh.md) · [English](platform_matrix.md) · [日本語](platform_matrix.ja.md)

These platforms use 0.4.0 as their baseline. The browser backend is integrated into Erika Web, ships as an npm package and as a separate Web archive in the Release, and has a [live demo](https://liberika.aimes-soft.com/demo/). Linux remains experimental; since 0.3.7 the Release includes x64 / ARM64 × bundled / system packages, all built on Ubuntu 22.04.

| Platform | Minimum | Decode / render | Audio | Distribution and builds |
|---|---|---|---|---|
| macOS | 11 | VideoToolbox / software + Metal | CoreAudio | arm64, x64, universal; Flutter / SwiftPM |
| iOS | 13 | VideoToolbox / software + Metal | AudioQueue | Device and simulator XCFramework; Flutter / SwiftPM |
| tvOS | 13 | VideoToolbox / software + Metal | AudioQueue | Device and simulator XCFramework; Flutter / SwiftPM |
| Windows | 10 | D3D11VA / software + D3D11 | WASAPI | x64 / ARM64; Flutter |
| Android | 8 / API 26 | MediaCodec / software + wgpu | AAudio | Four ABIs; Flutter |
| OpenHarmony | API 18 | AVCodec / software + wgpu | OHAudio | arm64; Flutter / ArkTS OHPM |
| Linux (experimental) | glibc 2.35; system mode also needs FFmpeg 8 shared libraries | NVDEC / VA-API / software + wgpu | PulseAudio / pipewire-pulse | x64 / ARM64 × bundled / system; Rust / C ABI / Flutter |
| Browser | HTTPS / localhost; `VideoFrame`, OffscreenCanvas, WebGPU or WebGL2, Web Audio | WebCodecs / FFmpeg WASM + WebGPU / WebGL2 | Web Audio | npm `@aimessoft/liberika-web`, prebuilt Release archive, or JS / WASM source build |

Native platforms provide a C ABI Presenter; browsers use the JavaScript / TypeScript `Player`. Hardware decode depends on the codec, device and driver; browser codec configuration support is checked at runtime.

## Browser playback

Each track uses WebCodecs when supported and falls back to FFmpeg WASM on demand. FFmpeg WASM reads containers including MPEG-TS with Annex B H.264 or HEVC and ADTS AAC. The renderer uses WebGPU when available and falls back to WebGL2. Rust DFM danmaku and libass subtitles can each use 2× supersampling. Embedded ASS/SSA with attached fonts, SubRip, WebVTT, UTF-8 text and MP4 timed text are supported. Embedded bitmap formats include PGS, DVD (VobSub) and DVB. External scripts can be ASS/SSA, SRT or WebVTT. Large remote files require HTTP Range.

Output is SDR. WebGPU supports ArtCNN, Anime4K, FSR 1.0 and custom upscalers. WebGL2 renders at native resolution. HDR/EDR and Dolby Vision processing are outside the browser backend's scope. See the [browser guide](web.md) for codec requirements and seek limitations.

## Video surfaces and HDR

| Platform | Native presentation | Flutter texture and composition |
|---|---|---|
| Apple | CAMetalLayer with EDR | macOS IOSurface / Metal texture for Flutter clipping and filters |
| Windows | HWND / D3D11 with HDR10; DirectComposition for transparent video | Shared D3D11 SDR texture; overlay blend switches to the native layer |
| Android | SDR TextureView. Direct SurfaceView with Vulkan for [Auto HDR10 or FP16 scRGB](rendering.md) | TextureView compatibility path is SDR |
| OpenHarmony | OHNativeWindow, wgpu / AVCodec; OHNativeBuffer import | Flutter external texture |
| Linux | X11 / Wayland; native video layer on Wayland | RGBA SDR texture requires readback; native layer sits below transparent Flutter UI |

Android HDR10 / scRGB and Linux HDR require a surface that supports the respective encoding. Query `erika_presenter_get_output_status` for active output, headroom and fallback reason.

Linux VA-API → Vulkan direct import and the WSL GPU-copy path are experimental. Texture composition, hardware decode and zero-copy decoded frames are distinct paths; see the [Linux guide](linux.md) for selection.

## Fallback font

Subtitles and danmaku try the system's fonts for text the requested font lacks, and
use the embedded Droid Sans Fallback when those cannot be read.

| Platform | System fonts |
|---|---|
| macOS, Windows, Linux | Read directly |
| Android | Chosen from the language list in `fonts.xml` |
| OpenHarmony | Read directly |
| iOS, tvOS | Embedded font. From iOS 18 on, and on tvOS, the system's Chinese font `PingFangUI.ttc` keeps its outlines in the `hvgl` table, which FreeType cannot read |
| Browser | Out of reach: the font in the wasm, or one passed as `fallbackFont` |

Without `embedded-fallback-font` there is no embedded font: Chinese does not show on
iOS and tvOS, and a browser page must be given a font.

## Colour emoji

Danmaku draw emoji in the font's own colours. Subtitles draw them in one colour,
since libass only produces alpha bitmaps.

| Platform | Emoji font |
|---|---|
| macOS, iOS, tvOS | Apple Color Emoji |
| Windows | Segoe UI Emoji |
| Linux | A colour font on the system, such as Noto Color Emoji; monochrome without one |
| Android | Noto Color Emoji, with flags in `NotoColorEmojiFlags` |
| OpenHarmony | The system's colour font |
| Browser | The browser's own fonts |

## CI and validation

Native builds cover seven prebuilt platforms. The Linux workflow builds both modes on both native architectures, using Xvfb, Mesa and PulseAudio for source and extracted-release playback checks, plus clean Ubuntu 22.04 runtime/ABI validation. The Flutter consumer workflow still checks its original six platforms; Linux uses `ERIKA_LIBRARY_DIR` for manual integration. Device experiments for HDR output and platform lifecycle are in the [validation archive](investigations/README.md).

The Web workflow builds the complete WASM package and runs standalone player regressions. Erika Web was validated on macOS with Chrome 155.0.8059.85 using H.264/AAC/ASS and attached-font MKV, VP9/Opus WebM, 2,000 danmaku, live settings, chapters, screenshots and player lifecycle; Safari 27.0.1 HEVC Main 10 / Opus / ASS playback and seeking were also manually verified; see the [browser guide](web.md). On 2026-12-25, the standalone player passed macOS regressions with WebGPU and WebGL2 in Chrome, Playwright Firefox and WebKit. HEVC was exercised in Chrome and WebKit only.
