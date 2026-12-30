[中文](../README.md) | [English](README.en.md) | [日本語](README.ja.md)

# liberika

> "GOOD! I'm liberika, the fifth player kernel in NipaPlay after mdk, video player, libmpv, and media kit."
> "Even counting you, there are only four player kernels!"

**The in-house playback core of NipaPlay.** Written in Rust, embeddable, handling everything from decode to render.

> Named after the detective **Furudo Erika** from *Umineko When They Cry*.
> [NipaPlay](https://github.com/AimesSoft/NipaPlay-Reload) takes its name from **Furude Rika**'s catchphrase "nipah~☆" in *Higurashi When They Cry* — the community simply calls her "Rika".
> One is the player the audience sees; the other is the engine behind the curtain. Two sides of the same coin, from the same universe.

The host application provides a rendering surface and sends playback commands — decoding, timing, video rendering, subtitles, danmaku, and audio output are handled entirely inside liberika. Native video surfaces present directly; Flutter textures can participate in host composition.

It also plays MKV directly in the browser, keeping ASS effects, attached fonts and danmaku. [Try the live demo](https://liberika.aimes-soft.com/demo/).

The current release, **0.4.0**, adds HLS to the native players, software decoding in the browser and Flutter Web support;
see the [changelog](../CHANGELOG.md). Integration, build and design guides are in the [documentation index](../docs/README.en.md).

## Features

- Hardware decoding with automatic software fallback.
- HDR/EDR output, Dolby Vision mapping, and ArtCNN, Anime4K, FSR1 and platform upscaling where the device and backend support them.
- Local files and HTTP(S), plus HLS on native platforms, with custom headers, proxies, background read-ahead and a rewind cache.
- Subtitles through libass with attached fonts, bitmap and external subtitles, automatic track choice by language and role, and [placement that can include black bars](../docs/rendering.md).
- Multiple danmaku tracks, color emoji and Bilibili mode 7 comments.
- Audio-master synchronization and pitch-preserving playback rates.

## Integration

| Host | Install / entry point | Guide |
|---|---|---|
| Browser / JavaScript / TypeScript | `npm install @aimessoft/liberika-web` | [Web integration and deployment](../docs/web.md) |
| Flutter | `flutter pub add erika_flutter` | [Plugin guide](../packages/erika_flutter/README.md) |
| Swift / Apple | Add `https://github.com/AimesSoft/liberika-swift` in Xcode | [liberika-swift](https://github.com/AimesSoft/liberika-swift) |
| OpenHarmony / ArkTS | `ohpm install erika` (new versions wait for platform review) | [ArkTS SDK](../packages/erika_ohos/README.md) |
| C / C++ | C ABI archive from [GitHub Releases](https://github.com/AimesSoft/liberika/releases/latest) | [Native integration](../docs/integration.md) |
| Rust | Git dependency, see the [example below](#rust) | [Build guide](../docs/building.md) |
| Linux | x64 / ARM64 packages from [GitHub Releases](https://github.com/AimesSoft/liberika/releases/latest): bundled embeds the dependencies, system uses installed libraries | [Linux guide](../docs/linux.md) |

### Browser

```js
import { Player } from '@aimessoft/liberika-web';

const player = await Player.create({ canvas });
await player.open(fileOrURL);
await player.play();
```

Vite and similar bundlers need no configuration. Serve the page over HTTPS or localhost. The [Web guide](../docs/web.md)
covers codec support, self-hosting, the build without a font and building from source.

### Flutter

```dart
import 'package:erika_flutter/erika_flutter.dart';

final player = ErikaPlayer();
await player.open('/path/to/video.mp4');
await player.play();

// Add to the widget tree. Apple full-player UIs can use the native overlay.
ErikaVideoView(player: player)
```

Use `ErikaTextureVideoView` for Flutter clipping and color filters, and a native video surface for direct output such as HDR.
The [plugin guide](../packages/erika_flutter/README.md) explains the differences.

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

[Prepare the native dependencies](../docs/building.md) first. `Player` exposes controls and frame subscriptions;
`PresenterRuntime` owns rendering and audio. Linux also needs `wgpu` and the HAL patch, see [Linux integration](../docs/linux.md).

## Platforms

| Platform | Decode | Render | Audio | Distribution |
|---|---|---|---|---|
| macOS 11+ | VideoToolbox / software | Metal | CoreAudio | Native bundles, Flutter, SwiftPM |
| iOS 13+ | VideoToolbox / software | Metal | AudioQueue | XCFramework, Flutter, SwiftPM |
| tvOS 13+ | VideoToolbox / software | Metal | AudioQueue | XCFramework, Flutter, SwiftPM |
| Windows 10+ | D3D11VA / software | D3D11 | WASAPI | x64 / ARM64 bundles, Flutter |
| Android 8+ | MediaCodec / software | wgpu Vulkan / GLES | AAudio | Four ABI bundles, Flutter |
| OpenHarmony API 18+ | AVCodec / software | wgpu | OHAudio | arm64 bundle, Flutter, OHPM |
| Linux (experimental) | NVDEC / VA-API / software | wgpu X11 / Wayland | PulseAudio / pipewire-pulse | x64 / ARM64 bundles, Flutter |
| Browser | WebCodecs / FFmpeg WASM | WebGPU / WebGL2 | Web Audio | npm, Web archive |

The [platform matrix](../docs/platform_matrix.md) covers video surfaces, HDR paths and per-platform limits.

## Development

```sh
# Apple / Windows / Android / OpenHarmony native dependencies
cargo run -p xtask -- deps build --all --profile lgpl
cargo build -p erika_capi
```

See [building](../docs/building.md) for cross builds, the two Linux modes and build options, plus the
[release](../docs/releasing.md) and [contributing](../CONTRIBUTING.md) guides.

## Repository

| Directory | Purpose |
|---|---|
| `crates/erika` | Playback, decode, clocks, subtitles, danmaku and rendering |
| `crates/erika_capi` | C ABI and public header |
| `crates/erika_ffmpeg_sys` | FFmpeg bindings |
| `packages/erika_flutter` | Flutter plugin |
| `packages/erika_ohos` | OpenHarmony ArkTS SDK |
| `packages/erika_web` | Browser Player, Worker, WebGPU or WebGL2 compositor and TypeScript types |
| `examples` | Native, Flutter, ArkTS and browser player examples |
| `xtask` | Native dependencies and complete Web package builds |
| `docs` | Guides and design; historical investigation and validation records in `investigations/` |

## Community

Feel free to join QQ group **961207150** (AimesSoft交流群) for discussion.

## License

Rust workspace: [MPL-2.0](../LICENSE). Native dependency profiles and notices are
covered in the [build guide](../docs/building.md#license-profiles) and
[third-party notices](../packaging/THIRD_PARTY_NOTICES.md).
