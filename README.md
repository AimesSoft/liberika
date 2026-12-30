[English](readme/README.en.md) | [日本語](readme/README.ja.md)

# liberika

> 「GOOD！我是liberika，是NipaPlay里继mdk、video player、libmpv、media kit之后的第五个播放器内核。」
> 「即便算上你，也只有四个播放器内核！」

**NipaPlay 的自研播放内核。** Rust 实现，可嵌入，从解码到渲染一手包办。

> 名字取自《海猫鸣泣之时》的侦探 **古戸ヱリカ**。
> 而 [NipaPlay](https://github.com/AimesSoft/NipaPlay-Reload) 来自《寒蝉鸣泣之时》古手梨花的口癖「にぱー☆」——社区里大家都叫她「梨花」。
> 一个是台前的播放器，一个是幕后的引擎。同出一脉，互为表里。

宿主应用只需提供一个渲染表面并发送播放命令——解码、时序同步、音视频渲染、字幕、弹幕、音频输出均由 liberika 内部完成。原生视频层直接呈现；Flutter 纹理可交给宿主合成。

浏览器也能直接播放 MKV，保留 ASS 字幕特效、字体附件和弹幕，可以先[在线试播](https://liberika.aimes-soft.com/demo/)。

当前版本 **0.4.0**，新增原生 HLS 播放、浏览器软件解码和 Flutter Web 支持，详见[更新日志](CHANGELOG.zh.md)。
接入、构建与内核设计说明见[文档目录](docs/README.md)。

## 能力

- 硬件解码，不可用时自动回退软解。
- HDR/EDR 输出、Dolby Vision 映射，以及 ArtCNN、Anime4K、FSR1 和平台超分（可用性取决于设备与后端）。
- 本地文件与 HTTP(S)，原生平台支持 HLS；可设置请求头和代理，带后台预读与回退缓存。
- libass 字幕与内嵌字体、位图字幕、外挂字幕，按语言和用途自动选轨，[位置可包含黑边](docs/rendering.zh.md)。
- 多轨弹幕、彩色 Emoji 与 Bilibili mode 7 高级弹幕。
- 音频主时钟同步，倍速保持音高。

## 选择接入方式

| 宿主 | 安装或入口 | 指南 |
|---|---|---|
| 浏览器 / JavaScript / TypeScript | `npm install @aimessoft/liberika-web` | [Web 接入与部署](docs/web.zh.md) |
| Flutter | `flutter pub add erika_flutter` | [插件使用指南](packages/erika_flutter/README.zh.md) |
| Swift / Apple | Xcode 添加 `https://github.com/AimesSoft/liberika-swift` | [liberika-swift](https://github.com/AimesSoft/liberika-swift) |
| OpenHarmony / ArkTS | `ohpm install erika`（新版本需等平台审核） | [ArkTS SDK](packages/erika_ohos/README.zh.md) |
| C / C++ | [GitHub Releases](https://github.com/AimesSoft/liberika/releases/latest) 中的 C ABI 归档 | [原生接入](docs/integration.zh.md) |
| Rust | Git 依赖，见[下方示例](#rust) | [构建与依赖](docs/building.zh.md) |
| Linux | [GitHub Releases](https://github.com/AimesSoft/liberika/releases/latest) 中的 x64 / ARM64 包，bundled 内嵌依赖，system 使用系统库 | [Linux 接入](docs/linux.zh.md) |

### 浏览器

```js
import { Player } from '@aimessoft/liberika-web';

const player = await Player.create({ canvas });
await player.open(fileOrURL);
await player.play();
```

Vite 等打包器无需额外配置，页面须通过 HTTPS 或 localhost 访问。编码支持、自行托管、
不含字体的版本和源码构建见 [Web 指南](docs/web.zh.md)。

### Flutter

```dart
import 'package:erika_flutter/erika_flutter.dart';

final player = ErikaPlayer();
await player.open('/path/to/video.mp4');
await player.play();

// 放入 Widget 树；Apple 全播放器可选 ErikaWindowOverlayVideoView。
ErikaVideoView(player: player)
```

需要 Flutter 裁剪或颜色滤镜时改用 `ErikaTextureVideoView`，HDR 等直接呈现使用原生视频层，
差异见[插件指南](packages/erika_flutter/README.zh.md)。

### Rust

```toml
[dependencies]
erika = { git = "https://github.com/AimesSoft/liberika", tag = "v0.4.0" }
```

```rust
use erika::{MediaRequest, Player, PlayerConfig};

let player = Player::new(PlayerConfig::default());
player.open(MediaRequest::new("/path/to/video.mp4"))?;
player.play()?;
```

需先[准备原生依赖](docs/building.zh.md)。`Player` 用于控制和帧订阅，`PresenterRuntime` 托管渲染与音频。
Linux 还需启用 `wgpu` 并配置 HAL 补丁，见 [Linux 接入](docs/linux.zh.md)。

## 平台

| 平台 | 解码 | 渲染 | 音频 | 分发 |
|---|---|---|---|---|
| macOS 11+ | VideoToolbox / 软解 | Metal | CoreAudio | 预编译、Flutter、SwiftPM |
| iOS 13+ | VideoToolbox / 软解 | Metal | AudioQueue | XCFramework、Flutter、SwiftPM |
| tvOS 13+ | VideoToolbox / 软解 | Metal | AudioQueue | XCFramework、Flutter、SwiftPM |
| Windows 10+ | D3D11VA / 软解 | D3D11 | WASAPI | x64 / ARM64 预编译、Flutter |
| Android 8+ | MediaCodec / 软解 | wgpu Vulkan / GLES | AAudio | 四个 ABI 预编译、Flutter |
| OpenHarmony API 18+ | AVCodec / 软解 | wgpu | OHAudio | arm64 预编译、Flutter、OHPM |
| Linux（实验性） | NVDEC / VA-API / 软解 | wgpu X11 / Wayland | PulseAudio / pipewire-pulse | x64 / ARM64 预编译、Flutter |
| 浏览器 | WebCodecs / FFmpeg WASM | WebGPU / WebGL2 | Web Audio | npm、Web 归档 |

视频表面、HDR 路径和各平台限制见[平台矩阵](docs/platform_matrix.zh.md)。

## 开发

```sh
# Apple / Windows / Android / OpenHarmony：构建固定版本的原生依赖。
cargo run -p xtask -- deps build --all --profile lgpl
cargo build -p erika_capi
```

交叉编译、Linux 双模式和构建参数见[构建指南](docs/building.zh.md)，另有[发布指南](docs/releasing.zh.md)和[贡献指南](CONTRIBUTING.zh.md)。

## 仓库结构

| 目录 | 内容 |
|---|---|
| `crates/erika` | 播放、解码、时钟、字幕、弹幕与渲染 |
| `crates/erika_capi` | C ABI 和公开头文件 |
| `crates/erika_ffmpeg_sys` | FFmpeg bindings |
| `packages/erika_flutter` | Flutter 插件 |
| `packages/erika_ohos` | OpenHarmony ArkTS SDK |
| `packages/erika_web` | 浏览器 Player、Worker、WebGPU 或 WebGL2 合成与 TypeScript 类型 |
| `examples` | 原生、Flutter、ArkTS 与浏览器播放器示例 |
| `xtask` | 原生依赖与完整 Web 包构建 |
| `docs` | 接入与设计文档；`investigations/` 保存历史调查和验证记录 |

## 交流

欢迎加入 QQ 群 **961207150**（AimesSoft 交流群）讨论。

## 许可证

Rust workspace 使用 [MPL-2.0](LICENSE)。原生依赖的构建 profile 与许可说明见
[构建指南](docs/building.zh.md#许可证-profile) 和 [第三方声明](packaging/THIRD_PARTY_NOTICES.md)。
