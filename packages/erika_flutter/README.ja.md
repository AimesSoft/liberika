# erika_flutter

[中文](README.zh.md) | [English](README.md) | 日本語

[liberika](https://github.com/AimesSoft/liberika) の Flutter プラグインです。liberika は
Rust で書かれたメディアエンジンで、ハードウェアデコード、HDR 出力、ASS 字幕、弾幕、
リアルタイム超解像に対応しています。Android、iOS、macOS、Windows、Linux、tvOS、
HarmonyOS、Web で動作します。

各バージョンの変更点は [CHANGELOG](CHANGELOG.md) を参照してください。

## インストール

```yaml
dependencies:
  erika_flutter: ^0.3.9
```

Linux と Web 以外では、ビルド時にネイティブランタイムが自動でダウンロードされます（
[Linux](#linux) と [Web](#web) を参照）。

## クイックスタート

```dart
final player = ErikaPlayer();
player.events.listen((event) {
  if (event.kind == ErikaEventKind.ended) {
    // 次の項目を再生する。
  }
});

await player.open(mediaUrl, startPosition: const Duration(minutes: 1));
await player.play();

// ウィジェットツリー内で:
ErikaVideoView(player: player);

// 使い終わったら:
await player.dispose();
```

| ウィジェット | 用途 |
|---|---|
| `ErikaVideoView` | 標準。すべてのプラットフォームで使えます。 |
| `ErikaWindowOverlayVideoView` | macOS、iOS、tvOS、Windows、Linux（Wayland）のウィンドウ全体を使うプレーヤー。映像は Flutter の下のネイティブレイヤーに描画されます。 |
| `ErikaTextureVideoView` | Flutter でクリップ、フェード、カラーフィルターをかける必要がある映像。SDR のみ。 |

## 字幕と弾幕

```dart
final track = await player.addExternalSubtitle('https://example.com/ep1.ass');
await player.selectSubtitleTrack(track);
await player.setSubtitleDelay(const Duration(milliseconds: 500));

await player.loadDanmakuFile('https://example.com/ep1.xml');
await player.sendDanmaku('Hello');
```

字幕は既定で映像領域を基準にします。`await player.setSubtitleLayout(ErikaSubtitleLayout.output)` で黒帯を含む出力全体を使用できます。ASS の位置を映像基準に戻すには `ErikaSubtitleLayout.picture` を指定します。実行環境がこのコマンドをサポートしていない場合は `false` を返します。

埋め込みの ASS 字幕（添付フォントを含む）はエンジンが描画します。

## ネットワークメディア

```dart
await player.open(
  'https://example.com/video.mp4',
  httpHeaders: {'Referer': 'https://example.com/'},
  httpReadAheadBytes: 16 << 20, // 先読みウィンドウ、既定 2 MiB
  httpBackBufferBytes: 64 << 20, // 巻き戻し用に残す再生済みデータ、既定 16 MiB
  httpProxy: 'http://127.0.0.1:7890', // 任意。ローカルホストは通さない
);
```

ヘッダーはメディア本体にのみ送られ、外部字幕や弾幕ファイルには付きません。

## スクリーンショット

```dart
final bytes = await player.screenshot(
  width: 1920,
  height: 1080,
  includeDanmaku: true,
);
```

字幕を含むフレームが RGBA8 のバイト列で返ります。Windows では PNG です。

## HDR

Android の既定値は SDR です。不透明な映像で `ErikaOutputMode.auto` を指定すると直接合成する `SurfaceView` を使います。ディスプレイ、Vulkan スワップチェーン、ウィンドウが BT.2020/PQ に対応していれば、HDR 映像で HDR10 を選択できます。SDR 映像は SDR を維持します。FP16 scRGB は `ErikaOutputMode.extendedLinear` で指定します。Apple では SDR と EDR の自動切り替えに対応します。

```dart
final player = ErikaPlayer(
  outputMode: ErikaOutputMode.extendedLinear,
  edrHeadroom: 4.0,
);
final status = await player.getOutputStatus();
```

ディスプレイが指定したモードを使えない場合は SDR で再生が続きます。
`getOutputStatus()` で現在のモードとその理由を確認できます。

## 超解像

```dart
final player = ErikaPlayer(upscaler: ErikaUpscalerMode.artCnnC4F16Ds);
await player.setUpscaler(ErikaUpscalerMode.anime4kM); // 再生中に切り替え
await player.setUpscaler(ErikaUpscalerMode.off);
```

ArtCNN、Anime4K、FSR 1 のほか、プラットフォーム自身の映像超解像（Windows では NVIDIA
RTX VSR または Intel VSR、Apple プラットフォームでは VideoToolbox と MetalFX）を使えます。
独自のモデルを使うには `loadUpscalerModel(bytes, name: 'my-model')` を呼び、
`ErikaUpscalerMode.custom` を選びます。`getUpscalerStatus()` で動作状況を確認できます。
プラットフォームごとの対応モードは
[統合ガイド](https://github.com/AimesSoft/liberika/blob/main/docs/integration.md#upscaler)
を参照してください。

## システムのメディアコントロール

プレーヤーは再生中のメディアをシステムのメディアコントロール（Now Playing、SMTC、
MediaSession、AVSession）に表示し、そこからの再生、一時停止、シークに応答します。
メディアを開くときにメタデータを渡します。

```dart
await player.open(
  mediaUrl,
  metadata: ErikaMediaMetadata(title: 'Episode 1', artwork: coverBytes),
);
```

前へ・次へボタンが必要な場合は
`setSystemMediaNavigation(previousEnabled: true, nextEnabled: true)` を呼びます。
押されると `ErikaEventKind.systemMediaNavigationRequested` イベントが届き、
`event.systemMediaCommand` でどのボタンかがわかります。項目を開くのはアプリ側です。

バックグラウンドで音声を再生し続けるには、`ErikaPlayer(allowBackgroundPlayback: true)`
でプレーヤーを作成します。iOS では Xcode で **Background Modes › Audio, AirPlay, and
Picture in Picture** も有効にしてください。Android 13 以降では、メディア通知を表示する
ために `POST_NOTIFICATIONS` 権限をリクエストしてください。

## プラットフォーム別の設定

### Android

API 26 以降が必要です。既定では arm64-v8a と x86_64 のランタイムが含まれます。他の ABI は
`-PerikaAndroidAbis=arm64-v8a,armeabi-v7a` または環境変数 `ERIKA_ANDROID_ABIS` で選べます。

### iOS、macOS、tvOS

追加の設定は不要です。macOS ではユニバーサルライブラリが使われます。
`ERIKA_MACOS_ARCHS=arm64` を設定すると 1 つのアーキテクチャだけをビルドします。

### Windows

C++/WinRT を含む Visual Studio Build Tools と Windows SDK をインストールしてください。
x64 と ARM64 に対応しています。

GPU が 2 つあるマシンでは、Erika が使う GPU を選べます。起動時、映像を表示する前に
設定してください。

```dart
final adapters = await ErikaPlayer.graphicsAdapters();
final gpu = adapters.where((a) => a.highPerformance && !a.software).firstOrNull;
if (gpu != null) await ErikaPlayer.setPreferredGraphicsAdapter(gpu.luid);
```

これは `ErikaVideoView` と `ErikaWindowOverlayVideoView` に適用されます。
`ErikaTextureVideoView` は常に Flutter と同じ GPU を使います。

### Linux

[0.3.9 リリース](https://github.com/AimesSoft/liberika/releases/tag/v0.3.9) から Linux 用
アーカイブをダウンロードします。x64 または ARM64、`bundled`（FFmpeg 同梱）または
`system`（システムの FFmpeg 8 を使用）を選んでください。`flutter build linux` の前に、
`ERIKA_LIBRARY_DIR` をその `lib/` ディレクトリに設定します。ハードウェアデコードは
NVIDIA では NVDEC、Intel と AMD では VA-API を使います。依存関係は
[Linux ガイド](https://github.com/AimesSoft/liberika/blob/main/docs/linux.md) を参照して
ください。

### HarmonyOS

OpenHarmony Native SDK を含む DevEco Studio が必要です。

### Web

プレーヤーは
[`@aimessoft/liberika-web`](https://www.npmjs.com/package/@aimessoft/liberika-web) 上で
動作し、最初のプレーヤーを作成するときに jsDelivr から読み込まれます。HTTPS（または
`localhost`）と WebCodecs に対応したブラウザが必要です。ブラウザが音声を許可するよう、
再生はユーザー操作から開始してください。`ErikaVideoView` を使い、メディアは CORS を有効にして
配信してください。HDR、GPU の選択、HTTP ヘッダーとプロキシ、フレーム書き出しは Web では
使えません。

Content-Security-Policy を設定している場合は、`script-src` に `https://cdn.jsdelivr.net`、
`connect-src` にその CDN とメディアのオリジン、`script-src` に `'wasm-unsafe-eval'` を加え、
`worker-src blob:` を許可してください。ランタイムを自分で配信するには、npm パッケージを `web/`
フォルダーにコピーし、プレーヤーを作成する前に URL を設定します。

```dart
ErikaWebOptions.runtimeUrl = 'liberika/index.js';
```

### ランタイムをソースからビルドする

`ERIKA_FORCE_SOURCE_BUILD=1` を設定すると、ダウンロードの代わりに liberika のソースから
ランタイムをビルドします。
[ビルドガイド](https://github.com/AimesSoft/liberika/blob/main/docs/building.md) を参照して
ください。
