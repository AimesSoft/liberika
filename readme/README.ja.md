[中文](../README.md) | [English](README.en.md) | [日本語](README.ja.md)

# liberika

> 「GOOD！私はliberika、NipaPlayにおいてmdk、video player、libmpv、media kitに次ぐ5番目のプレイヤーカーネルです。」
> 「あなたを数えても、プレイヤーカーネルは4つだけ！」

**NipaPlay の自社開発再生コア。** Rust 実装、組み込み可能、デコードからレンダリングまで一手に引き受けます。

> 名前の由来は『うみねこのなく頃に』の探偵 **古戸ヱリカ**。
> そして [NipaPlay](https://github.com/AimesSoft/NipaPlay-Reload) は『ひぐらしのなく頃に』の古手梨花の口癖「にぱー☆」から——コミュニティではみんな「梨花」と呼んでいます。
> 一方は表舞台のプレイヤー、もう一方は舞台裏のエンジン。同じ世界から生まれた、表裏一体の存在です。

ホストアプリケーションはレンダリングサーフェスの提供と再生コマンドの送信のみを行い、デコード、タイミング同期、映像レンダリング、字幕、弾幕、音声出力はすべて liberika 内部で完結します。

ブラウザーでも MKV を直接再生でき、ASS 字幕の効果、添付フォント、弾幕を保持します。[オンラインデモ](https://liberika.aimes-soft.com/demo/)で試せます。

現行版 **0.4.0** では、ネイティブプレイヤーの HLS 再生、ブラウザーでのソフトウェアデコード、Flutter Web に対応しました。
詳細は[更新履歴](../CHANGELOG.ja.md)、組み込み・ビルド・設計の説明は[ドキュメント一覧](../docs/README.ja.md)を参照してください。

## 機能

- ハードウェアデコードに対応し、利用できない場合はソフトウェアデコードへ自動で切り替えます。
- HDR/EDR 出力、Dolby Vision マッピング、ArtCNN・Anime4K・FSR1 とプラットフォームの超解像（対応状況はデバイスとバックエンドに依存）。
- ローカルファイルと HTTP(S)、ネイティブでは HLS にも対応。カスタムヘッダー、プロキシ、先読み、巻き戻し用キャッシュを備えます。
- libass による字幕と添付フォント、ビットマップ字幕、外部字幕。言語と役割によるトラックの自動選択と、[黒帯を含む字幕の配置](../docs/rendering.ja.md)。
- 複数トラックの弾幕、カラー Emoji、Bilibili mode 7 の高度な弾幕。
- 音声マスタークロックによる同期と、音の高さを保つ速度変更。

## 組み込み

| ホスト | インストール / 入口 | ガイド |
|---|---|---|
| ブラウザー / JavaScript / TypeScript | `npm install @aimessoft/liberika-web` | [Web 組み込み・配信](../docs/web.ja.md) |
| Flutter | `flutter pub add erika_flutter` | [プラグイン](../packages/erika_flutter/README.ja.md) |
| Swift / Apple | Xcode に `https://github.com/AimesSoft/liberika-swift` を追加 | [liberika-swift](https://github.com/AimesSoft/liberika-swift) |
| OpenHarmony / ArkTS | `ohpm install erika`（新バージョンは審査後に公開） | [ArkTS SDK](../packages/erika_ohos/README.ja.md) |
| C / C++ | [GitHub Releases](https://github.com/AimesSoft/liberika/releases/latest) の C ABI アーカイブ | [ネイティブ組み込み](../docs/integration.ja.md) |
| Rust | Git 依存。[下の例](#rust)を参照 | [ビルド](../docs/building.ja.md) |
| Linux | [GitHub Releases](https://github.com/AimesSoft/liberika/releases/latest) の x64 / ARM64 パッケージ。bundled は依存を内蔵し、system はシステムのライブラリを使用 | [Linux](../docs/linux.ja.md) |

### ブラウザー

```js
import { Player } from '@aimessoft/liberika-web';

const player = await Player.create({ canvas });
await player.open(fileOrURL);
await player.play();
```

Vite などのバンドラーは設定不要です。ページは HTTPS または localhost で配信してください。対応コーデック、
セルフホスト、フォントなし版、ソースからのビルドは [Web ガイド](../docs/web.ja.md)で説明しています。

### Flutter

```dart
import 'package:erika_flutter/erika_flutter.dart';

final player = ErikaPlayer();
await player.open('/path/to/video.mp4');
await player.play();

// Widget ツリーに追加。Apple の全画面プレイヤーにはネイティブ overlay も選べます。
ErikaVideoView(player: player)
```

Flutter のクリップやカラーフィルターには `ErikaTextureVideoView`、HDR などの直接出力にはネイティブ映像サーフェスを使います。
違いは[プラグインガイド](../packages/erika_flutter/README.ja.md)を参照してください。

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

先に[ネイティブ依存を準備](../docs/building.ja.md)します。`Player` は制御とフレーム購読、`PresenterRuntime` はレンダリングと音声を担当します。
Linux では `wgpu` と HAL パッチも必要です。[Linux ガイド](../docs/linux.ja.md)を参照してください。

## プラットフォーム

| プラットフォーム | デコード | レンダリング | 音声 | 配布 |
|---|---|---|---|---|
| macOS 11+ | VideoToolbox / software | Metal | CoreAudio | バンドル、Flutter、SwiftPM |
| iOS 13+ | VideoToolbox / software | Metal | AudioQueue | XCFramework、Flutter、SwiftPM |
| tvOS 13+ | VideoToolbox / software | Metal | AudioQueue | XCFramework、Flutter、SwiftPM |
| Windows 10+ | D3D11VA / software | D3D11 | WASAPI | x64 / ARM64 バンドル、Flutter |
| Android 8+ | MediaCodec / software | wgpu Vulkan / GLES | AAudio | 4 ABI バンドル、Flutter |
| OpenHarmony API 18+ | AVCodec / software | wgpu | OHAudio | arm64 バンドル、Flutter、OHPM |
| Linux（実験的） | NVDEC / VA-API / software | wgpu X11 / Wayland | PulseAudio / pipewire-pulse | x64 / ARM64 バンドル、Flutter |
| ブラウザー | WebCodecs / FFmpeg WASM | WebGPU / WebGL2 | Web Audio | npm、Web アーカイブ |

映像サーフェス、HDR、各プラットフォームの制限は[プラットフォーム表](../docs/platform_matrix.ja.md)を参照してください。

## 開発

```sh
# Apple / Windows / Android / OpenHarmony のネイティブ依存
cargo run -p xtask -- deps build --all --profile lgpl
cargo build -p erika_capi
```

クロスビルド、Linux の 2 つのモード、ビルド設定は[ビルドガイド](../docs/building.ja.md)を参照してください。
[リリース](../docs/releasing.ja.md)と[開発者ガイド](../CONTRIBUTING.ja.md)もあります。

## リポジトリ

| ディレクトリ | 内容 |
|---|---|
| `crates/erika` | 再生、デコード、クロック、字幕、弾幕、レンダリング |
| `crates/erika_capi` | C ABI と公開ヘッダー |
| `crates/erika_ffmpeg_sys` | FFmpeg bindings |
| `packages/erika_flutter` | Flutter プラグイン |
| `packages/erika_ohos` | OpenHarmony ArkTS SDK |
| `packages/erika_web` | ブラウザー Player、Worker、WebGPU または WebGL2 合成と TypeScript 型 |
| `examples` | ネイティブ、Flutter、ArkTS、ブラウザープレイヤーのサンプル |
| `xtask` | ネイティブ依存と Web パッケージのビルド |
| `docs` | ガイドと設計。過去の調査・検証記録は `investigations/` |

## コミュニティ

QQ グループ **961207150**（AimesSoft交流群）でも議論できます。

## ライセンス

Rust workspace は [MPL-2.0](../LICENSE) です。ネイティブ依存のプロファイルとライセンスは
[ビルドガイド](../docs/building.ja.md#ライセンス-profile) と
[第三者ライセンス](../packaging/THIRD_PARTY_NOTICES.md) に記載しています。
