# liberika のビルド

> 翻訳：[English](building.md) · [中文](building.zh.md)

ブラウザー向けには現在のソースで `cargo run -p xtask -- web build` を使います。
[Web ビルド・配信ガイド（英語）](web.md) を参照してください。Rust 弾幕エンジン、
libass、FFmpeg demuxer を含む JS/WASM パッケージを一括ビルドし、音声・映像は
WebCodecs でデコードします。以下はネイティブプラットフォームの依存とビルド手順です。

liberika は一連の**静的ビルドされたネイティブ依存**（FFmpeg、全ターゲット向け dav1d AV1
ソフトウェアフォールバック、オプションの libass 字幕スタック）をリンクする Rust workspace です。これらのネイティブライブラリは vendoring
されていません——`xtask` オーケストレータで一度ビルドすると `third_party/dist/` 配下に
配置され、Rust crate がそのステージングディレクトリをリンクします。

```
xtask deps build  ──▶  third_party/dist/<target>/<profile>/{ffmpeg,dav1d,zlib,libass,…}
                                        │
                          erika_ffmpeg_sys/build.rs（dist を自動発見、bindgen 実行）
                                        │
                                  cargo build -p erika
```

> 英語版：[building.md](building.md)。

## Linux の 2 アーキテクチャ・2 依存モード

`x86_64-unknown-linux-gnu` と `aarch64-unknown-linux-gnu` を対応するネイティブホストでビルドします。
各 CPU に `bundled` / `system` を用意し、両方とも Ubuntu 22.04 / glibc 2.35 が基準です。
共通入口は `ERIKA_LINUX_DEPENDENCIES=bundled bash scripts/build_linux_release.sh`。
`system` に変更すると FFmpeg・フォントライブラリを外部依存にします。
bundled は `xtask deps build --all` を再利用し、system は固定 FFmpeg 8 共有 SDK をビルド・テストのみに使用し配布しません。
利用者は ABI 互換の FFmpeg 8 共有ライブラリを自分で導入できます。
両方ともパッチ済み libass と SoundTouch を内蔵し、システムのデスクトップ・ドライバに依存するため完全静的ではありません。
導入と検証は [Linux ガイド](linux.ja.md) を参照してください。

## 前提

### Rust

- Rust **1.92+**（workspace edition 2024）。
- クロスターゲットでは対応する Rust std target を追加：
  `rustup target add aarch64-apple-ios` や
  `rustup target add x86_64-pc-windows-msvc`。
- tvOS source build は `rust-src` 付き nightly と Cargo `-Z build-std`
  （`panic_abort` std）を使い、release workflow と一致させます。

### ビルドツール —— macOS / Unix ホスト

`tar`、`make`、`clang`、`cmake`、`pkg-config`、`python3`（`venv` 付き）が `PATH` 上に
必要です。基本セットの dav1d に Meson と Ninja が必要で、未導入なら `xtask` が Python
仮想環境に用意できます。x86_64 Apple ターゲットでは `--all` がなくても dav1d と FFmpeg
のアセンブリに `nasm` が必要です。macOS では Xcode Command Line Tools と必要なツールを導入します。

`erika_ffmpeg_sys` は **bindgen** を実行するため `libclang` が必要です。自動で見つから
ない場合は `LIBCLANG_PATH` を設定します。

### ビルドツール —— Windows（`x86_64-pc-windows-msvc`）

- **Visual Studio Build Tools**（MSVC）+ Windows SDK、および **CMake** コンポーネント。
- **POSIX シェル**（Git for Windows または MSYS2）——FFmpeg の `configure` に必要。
- **GNU make**（MSYS2 `make` または MinGW `mingw32-make`）。
- x86_64 FFmpeg と dav1d のアセンブリに `nasm`。
- Windows の依存ビルドには常に **Python**（`venv` 付き）が必要です。`xtask` は Meson/Ninja と `pkg-config` シムを自動で用意できます。

MSVC 環境が有効なシェル（*"x64 Native Tools Command Prompt"* など）からコマンドを実行し、
`xtask` がツールチェーンを見つけられるようにします。

### ビルドツール —— Android

Android SDK + NDK r29、CMake、Ninja、GNU make、Python (`venv`)、Meson、
`pkg-config` が必要です。x86_64 では `nasm` も必要です。Windows ホストでは
Git Bash と Visual Studio Build Tools を使用します。NDK は `ANDROID_NDK_HOME`、
`ANDROID_NDK_ROOT`、SDK 環境変数、または Android Studio の既定 SDK から自動検出されます。
Android の最小 API は 26 です。

## `xtask` でネイティブ依存をビルド

`xtask` は workspace メンバーで、`cargo run -p xtask -- …` で呼びます。

```sh
# 何がビルドされるか確認（副作用なし）
cargo run -p xtask -- deps plan
cargo run -p xtask -- deps status

# 基本セット（全ターゲットで zlib + FFmpeg + dav1d）—— LGPL profile
cargo run -p xtask -- deps build --profile lgpl

# libass 字幕スタックを含めすべて
cargo run -p xtask -- deps build --all --profile lgpl
```

上の例は既定の `host` を使用します。Windows x64 / ARM64 では、`host` は対応する
MSVC ターゲットに解決され、依存を `dist/<triple>/lgpl` に配置します。これは
`--target` なしの `cargo build` と一致します。別の CPU には明示的なターゲットを
指定できます。x64 の例：

```powershell
cargo run -p xtask -- deps build --all --profile lgpl --target x86_64-pc-windows-msvc
$env:ERIKA_NATIVE_TARGET = "x86_64-pc-windows-msvc"
cargo build -p erika_capi --target x86_64-pc-windows-msvc
```

Windows ARM64 では `aarch64-pc-windows-msvc` を使用します。既定の Cargo ビルドと
workspace テストは libass を有効にするため、基本セットだけでなく `--all` が必要です。

サブコマンド：`plan`（計画を表示）、`fetch`（ソースのみ取得）、`status`（存在/ビルド
状況）、`build`（取得 + コンパイル）。

### オプション

| フラグ | 値 | 既定 | 意味 |
|--------|----|------|------|
| `--profile` | `lgpl`、`gpl-full` | `lgpl` | FFmpeg ライセンス profile（下記）。 |
| `--ffmpeg` | `full`、`common`、`slim`、`slim,<グループ>…` | `full` | FFmpeg に含める形式（[必要な分だけビルド](#必要な分だけビルド)を参照）。 |
| `--target` | ターゲット表参照 | `host` | クロスコンパイル先。 |
| `--all` | — | off | libass + FreeType + HarfBuzz + FriBidi（字幕描画）も。全ターゲットの基本セットは zlib + FFmpeg + dav1d。 |
| `--force` | — | off | 最新マーカーがあっても再ビルド。 |
| `--jobs N` | 整数 | 自動 | ネイティブビルドの並列度。 |

### ターゲット

| `--target` | Triple | 備考 |
|------------|--------|------|
| `x86_64-unknown-linux-gnu`（`linux-x64`） | Linux x86_64 | 同一 CPU の GNU/Linux ホスト専用。PIC + VA-API/NVDEC/Vulkan。 |
| `aarch64-unknown-linux-gnu`（`linux-arm64`） | Linux ARM64 | 同一 CPU の GNU/Linux ホスト専用。musl / cross build は対象外。 |
| `host` | 現在のマシン | 既定。 |
| `aarch64-apple-darwin` | Apple Silicon macOS | |
| `x86_64-apple-darwin` | Intel macOS | |
| `aarch64-apple-ios` | iOS 実機 | |
| `aarch64-apple-ios-sim` | iOS sim（Apple Silicon） | |
| `x86_64-apple-ios` | iOS sim（Intel） | |
| `aarch64-apple-tvos` | tvOS 実機 | nightly + `rust-src` が必要。 |
| `aarch64-apple-tvos-sim` | tvOS sim（Apple Silicon） | nightly + `rust-src` が必要。 |
| `x86_64-apple-tvos` | tvOS sim（Intel） | nightly + `rust-src` が必要。 |
| `x86_64-pc-windows-msvc`（または `windows-x64`） | Windows | FFmpeg で VideoToolbox を D3D11VA/DXVA2 に置換。 |
| `aarch64-pc-windows-msvc`（または `windows-arm64`） | Windows ARM64 | ARM64 native host と x64 から ARM64 への cross build をサポート。 |
| `aarch64-linux-android`（`arm64-v8a`） | Android arm64 | |
| `armv7-linux-androideabi`（`armeabi-v7a`） | Android ARMv7 | |
| `x86_64-linux-android`（`android-x64`） | Android x86_64 | |
| `i686-linux-android`（`x86`） | Android x86 | Android 共有ライブラリで非 PIC 再配置を避けるため、x86 アセンブリ高速化を無効化。 |
| `aarch64-unknown-linux-ohos`（`ohos-arm64`） | HarmonyOS arm64 | DevEco Studio の OpenHarmony Native SDK を使用。`OHOS_NDK_HOME` または `OHOS_SDK_NATIVE` と `aarch64-unknown-linux-ohos` Rust target が必要。 |

デプロイ最小バージョンは既定で macOS `11.0` / iOS `13.0` / tvOS `13.0`。
`MACOSX_DEPLOYMENT_TARGET` / `IPHONEOS_DEPLOYMENT_TARGET` /
`TVOS_DEPLOYMENT_TARGET` で上書き可能。

HarmonyOS build は `OHOS_NDK_HOME` または `OHOS_SDK_NATIVE` が指す DevEco Studio の
`openharmony/native` ディレクトリを使い、その中の `aarch64-unknown-linux-ohos-clang`
で FFmpeg、zlib、liberika を build します。Flutter plugin の Hvigor/CMake build が
この chain を自動実行し、`liberika_capi.so` と `liberika_flutter.so` を HAP に
package します。

### Source build architecture の選択

Flutter の依存 project は、macOS では `ERIKA_MACOS_ARCHS=arm64|x86_64|universal`、Windows では `ERIKA_WINDOWS_ARCH=x64|arm64`、Android では `ERIKA_ANDROID_ABIS=arm64-v8a,armeabi-v7a,x86_64,x86` で architecture を選択します。`ERIKA_FORCE_SOURCE_BUILD=1` を設定すると prebuilt download を無効化できます。

Apple plugin の既定は checksum 検証済み prebuilt アーカイブですが、liberika checkout 内の macOS だけは例外です。pod script が package の上位に `crates/erika_capi/Cargo.toml` を見つけた場合（または `ERIKA_REPO_ROOT` が指す場合）、新しい prebuilt release を待たずにローカルの変更を取り込めるよう、`erika_capi` をソースからビルドします。`ERIKA_FORCE_PREBUILT=1` を設定すると常にアーカイブのダウンロードになります——Rust toolchain の無いリポジトリ内 consumer はこちらを使ってください。pub cache に解決された git dependency はリポジトリ全体を保持するため、こちらもソースビルドに切り替わる点に注意してください。

native library を直接 build する場合、3 つの target 指定を一致させます：

```sh
cargo run -p xtask -- deps build --all --profile lgpl --target aarch64-apple-darwin
ERIKA_NATIVE_PROFILE=lgpl ERIKA_NATIVE_TARGET=aarch64-apple-darwin \
  cargo build -p erika_capi --release --target aarch64-apple-darwin
```

Rust の tvOS target は tier 3 のため、直接 build する場合は nightly と
`rust-src` から standard library を build します：

```sh
rustup toolchain install nightly --component rust-src
cargo run -p xtask -- deps build --all --profile lgpl \
  --target aarch64-apple-tvos-sim
ERIKA_NATIVE_PROFILE=lgpl ERIKA_NATIVE_TARGET=aarch64-apple-tvos-sim \
  cargo +nightly rustc -Z build-std=std,panic_abort -p erika_capi --release \
  --target aarch64-apple-tvos-sim --no-default-features --features libass \
  --lib --crate-type staticlib
```

Windows ARM64 では対応する PowerShell command を使います：

```powershell
cargo run -p xtask -- deps build --all --profile lgpl --target aarch64-pc-windows-msvc
$env:ERIKA_NATIVE_PROFILE = "lgpl"
$env:ERIKA_NATIVE_TARGET = "aarch64-pc-windows-msvc"
cargo build -p erika_capi --release --target aarch64-pc-windows-msvc
```

`xtask --target`、`ERIKA_NATIVE_TARGET`、Cargo `--target` は同じ値にしてください。一致しない場合、Cargo が別 architecture の native dependency を link する可能性があります。

Windows の native library は既定で C runtime の DLL（`/MD`）を link します（Rust の既定と同じ）。host が `-C target-feature=+crt-static` で C runtime を静的に link する場合は native library も静的にする必要があり、そうしないと link 時に `__imp_strtol` などが見つかりません：`--crt static` を付けてください。成果物は別の `<profile>-crt-static` directory に置かれ、Rust が C runtime を静的に link するとき `erika_ffmpeg_sys` と `erika` が自動的に使います。

```powershell
# Rust の -C target-feature=+crt-static 使用時のみ。既定の DLL CRT では付けません。
cargo run -p xtask -- deps build --all --profile lgpl --target x86_64-pc-windows-msvc --crt static
```

## 必要な分だけビルド

既定のビルドはすべてを含みます。以下のスイッチは互いに独立で、すべて切ると最小になります。

### Cargo feature

| Feature | 既定 | 無効時 |
|---|---|---|
| `embedded-fallback-font` | 有効 | Droid Sans Fallback を含めず、約 6 MB 小さくなります。システムフォントを読めないと代わりがありません。[プラットフォーム一覧](platform_matrix.ja.md#フォールバックフォント)を参照 |
| `artcnn-r8f64` | 有効 | 最大の超解像ネットワーク R8F64 を含めず、約 1.8 MB 小さくなります |
| `libass` | 有効 | ASS を描画せず、HarfBuzz もないため、組み合わせ絵文字は 1 つずつ描きます |
| `wgpu` | `erika_capi` で有効 | wgpu レンダラーを含めません。Android、OpenHarmony、Linux には必要です |

### FFmpeg

`xtask deps build --ffmpeg` で FFmpeg に含める形式を選び、`ERIKA_FFMPEG_SET` で Cargo が
同じビルドをリンクします。

```bash
cargo run -p xtask -- deps build --all --ffmpeg common
ERIKA_FFMPEG_SET=common cargo build -p erika_capi --release \
  --no-default-features --features libass,wgpu,artcnn-r8f64
```

| 値 | デコーダ | デマルチプレクサ | 内容 |
|---|---|---|---|
| `full`（既定） | 503 | 354 | FFmpeg のすべてのデコーダとデマルチプレクサ |
| `common` | 204 | 77 | `slim` と下記の全グループ |
| `slim` | 44 | 27 | 主流の映像、音声、コンテナ、字幕 |

`slim` の後ろにはグループを下表の順で続けられます。例: `slim,images,streaming`

| グループ | 内容 |
|---|---|
| `legacy-video` | RealVideo、H.263、VP3/VP5/VP6、Indeo、Cinepak など。RM、Bink、SWF |
| `pro-video` | ProRes、DNxHD、FFV1、UtVideo。MXF、NUT、DV |
| `images` | PNG、GIF、WebP、BMP、TIFF |
| `legacy-audio` | MP1/MP2、RealAudio、AMR、ADPCM など。CAF、AIFF、Musepack |
| `lossless-audio` | ALAC、APE、WavPack、TAK、TTA、DSD、すべての PCM |
| `subtitles` | SAMI、MicroDVD、VobSub、LRC などのテキスト字幕と外部字幕 |
| `streaming` | HLS、concat |

### サイズ

macOS arm64 の `liberika_capi.dylib`（strip 済み）:

| ビルド | サイズ | `xz -9e` 後 |
|---|---|---|
| 既定 | 36.84 MB | 13.76 MB |
| `common`、フォントなし | 23.16 MB | 8.88 MB |
| `slim`、フォントなし | 21.52 MB | 8.23 MB |
| さらに R8F64 なし | 19.72 MB | 6.62 MB |
| さらに wgpu なし | 16.39 MB | 5.63 MB |

Web: `web build --without-fallback-font` で wasm は 7.66 MB から 1.59 MB になり、フォントは
`Player.create({ fallbackFont })` で渡します。

## ライセンス profile

ネイティブビルドはライセンス境界を明示するため profile で分かれています：

- **`lgpl`**（既定）—— FFmpeg を `--disable-gpl --enable-version3`、静的、ネットワーク
  なし、file プロトコルのみ、厳選した demuxer/decoder/parser セット、zlib 有効、加えて
  VideoToolbox（Apple）、D3D11VA/DXVA2（Windows）、または JNI/MediaCodec（Android）で構成。全ターゲットにソースビルドの dav1d AV1 ソフトウェアデコーダーを含む。
- **`gpl-full`** —— 同じセットに `--enable-gpl`。成果物の GPL 条項を受け入れる場合のみ。

Rust workspace 自体は MPL-2.0（[`LICENSE`](../LICENSE)）。`xtask` と `cargo build` で
profile を一致させます。`cargo run -p xtask -- check license` は既定 feature、FFmpeg の
構成フラグ、dav1d のライセンス表記を検査します。ビルド済み成果物や profile の混在は検査しません。

## `dist` レイアウト

ビルド後、ライブラリは（target + profile ごとに）次に配置されます：

```
third_party/
  cache/                       ダウンロードしたアーカイブ
  src/                         展開したソース
  build/<target>/<profile>/    out-of-tree ビルドツリー
  dist/<target>/<profile>/     crate がリンクする install prefix:
    ffmpeg/{include,lib}
    dav1d/   zlib/    libass/    freetype/    harfbuzz/    fribidi/
```

`host` ターゲットでは `<target>` のパスセグメントは省略されます
（`third_party/dist/<profile>/…`）。

## crate が `dist` を見つける仕組み

`erika_ffmpeg_sys/build.rs` が FFmpeg prefix を自動発見します：

1. `ERIKA_FFMPEG_DIR`（設定されていれば明示上書き）。
2. なければ `third_party/dist/$ERIKA_NATIVE_TARGET/$ERIKA_NATIVE_PROFILE/ffmpeg`
   （`ERIKA_NATIVE_TARGET` が設定されている場合）。
3. なければ Windows、Android、iOS（`ios`）、tvOS のターゲットディレクトリを推定します。
   その他は一致する Cargo ターゲットディレクトリがあればそれを使用し、なければ
   `third_party/dist/<profile>/ffmpeg` を使用します。`ERIKA_NATIVE_TARGET` で明示的に選択できます。

関連する環境変数：`ERIKA_NATIVE_PROFILE`、`ERIKA_NATIVE_TARGET`、`ERIKA_FFMPEG_DIR`、
`ERIKA_DAV1D_DIR`、`ERIKA_ZLIB_DIR`、`LIBCLANG_PATH`、`ERIKA_ALLOW_LEGACY_FFMPEG`（脱出ハッチ）。liberika は
FFmpeg **8.x**（`libavutil >= 60`）を要求します。`ERIKA_ALLOW_LEGACY_FFMPEG=1` はローカルの
互換性実験専用で、bundled 依存のバージョン検査のみを省略します。Linux のシステムライブラリ
経路では pkg-config による FFmpeg 8 の要件が引き続き適用されます。

## コンパイルとテスト

```sh
cargo build -p erika                 # コアライブラリ
cargo build -p erika_capi            # C ABI（dylib/staticlib/dll を生成）
cargo test --workspace               # ユニット + 統合テスト
```

`erika_capi` はネイティブホストがリンクする成果物を生成します：

- macOS：`liberika_capi.dylib`（macOS Flutter プラグインが `dlopen` で読み込む。
  `ERIKA_CAPI_DYLIB` で上書き）。
- iOS：`liberika_capi.a`（静的）。
- Windows：`erika_capi.dll`（Flutter Windows プラグインが `build_erika_runtime.cmake`
  でビルド）。
- Android：ABI ごとの `liberika_capi.so` と対応する NDK
  `libc++_shared.so`。ネイティブ埋め込み向けの `liberika_capi.a` も生成されます。

Android の FFmpeg は H.264、HEVC、MPEG-2、MPEG-4、VP8、VP9、AV1 の MediaCodec デコーダーを有効にします。
対応機器では Vulkan が AHardwareBuffer 経由で Surface の出力を取り込みます。ByteBuffer 出力は CPU でアップロードし、個別に集計します。
H.264 MediaCodec では長さプレフィックスを 4 バイトの開始コードに変換します。汎用フィルターの既定値は維持します。
AV1 ソフトウェアデコードでは 8 ビットと高ビット深度に対応した dav1d 1.5.1 を使用します。
32 ビット Android x86 では PIC のためアセンブリを無効にします。ARM64 では同梱の FFmpeg と dav1d は SVE が使える場合に限り SVE2 を選択します。

### Android カーネルテスト

Linux または macOS で対応する Rust ターゲットをインストールし、`ANDROID_NDK_HOME` と `adb` の PATH を設定してください。
複数の端末がある場合は `ANDROID_SERIAL` で指定します。スクリプトは依存関係をビルドし、テストバイナリと素材を端末の一時ディレクトリに転送し、終了時に消去します。Rust のテストフィルターを指定できます。

```sh
python3 scripts/check_android.py renderer::wgpu::
python3 scripts/check_android.py
```

### Android 出力交渉の検証

HDR10 の自動選択と SDR へのフォールバックは[レンダリングガイド](rendering.ja.md)を参照してください。
SDR は `TextureView`、不透明な映像の `Auto` と `ExtendedLinear` は Flutter Hybrid Composition の `SurfaceView` を使います。
`ExtendedLinear` には HDR 対応ディスプレイと Vulkan の `Rgba16Float` サーフェスが必要で、
構成後に `ADATASPACE_SCRGB_LINEAR`（`406913024`、`0x18410000`）を読み戻して確認します。
API 26/27 は native window dataspace API がないため、理由 `5` で SDR に戻ります。

Flutter harness は `getOutputStatus()`、native harness は
`erika_presenter_get_output_status()` を使い、requested mode だけで active output を
推測しないでください。non-HDR emulator/device では extended-linear を要求しても再生を
継続し、SDR、非ゼロの `fallbackCount`、安定した `fallbackReason` `0..8`（通常は `1`、
`display_hdr_unsupported`）を報告する必要があります。最終の API 35 HDR 実機 acceptance
では以下をすべて要求します。

- `activeEncoding == AndroidExtendedLinearScRgb`、
  `surfaceFormat == SixteenBitFloat`、`nativeDataSpace == 406913024`、
  `extendedLinearActive == true`、`fallbackReason == None`、かつ
  `extendedLinearFrames` が増加すること。
- resize/rotation と background/foreground recovery 後も同じ状態を維持すること。
- multiple player が独立した surface で動作すること。
- screenshot が常に current composited frame を tone-map した SDR RGBA8 であること。

現在の emulator/non-HDR coverage が検証するのは fallback branch です。上記 API 35 HDR
実機テストが通るまで Android active extended-linear path を実機検証済みとしません。

## 再生パスの検証

macOS（シェル）：

```sh
SAMPLE="/path/to/video.mp4"
cargo run -p macos_native_demo -- "$SAMPLE"
cargo run -p macos_native_demo -- --smoke-seconds 3 "$SAMPLE"
```

Windows（PowerShell）：

```powershell
$sample = "C:\path\to\video.mp4"
cargo run -p windows_native_demo -- $sample
cargo run -p windows_native_demo -- --smoke-seconds 3 --metrics-log out.jsonl $sample
cargo run --release -p windows_native_demo -- --upscaler anime4k_ul $sample
cargo run --release -p windows_native_demo -- --upscaler custom --upscaler-model FSRCNNX_x2_8-0-4-1.glsl $sample
```

Windows demo では Space で再生/一時停止、左右キーでシーク、`U` / `Shift+U` でアップスケーラのモードを切り替え、`I` でアップスケーラの状態を出力します。ウィンドウタイトルには現在のモード、バックエンド、GPU 時間が表示されます。

Windows の smoke test は終了時にデコード、ゼロコピー、HDR10、音声などの集計値を出力し、
`--metrics-log` は約 250 ms ごとに指標を書き込みます。macOS demo は既定で再生とエラーを
報告し、`--seek-sequence` 使用時にはデコード、描画、失敗のカウントも出力します。

## トラブルシューティング

- **「FFmpeg headers were not found …」** —— その target/profile で `xtask deps build` を
  実行していないか、`ERIKA_NATIVE_TARGET`/`ERIKA_NATIVE_PROFILE` がビルドしたものと不一致。
  `deps status` で存在を確認。
- **bindgen / libclang エラー** —— `LIBCLANG_PATH` を LLVM の `lib` ディレクトリに設定。
- **Windows：configure 失敗** —— POSIX シェル（Git Bash/MSYS2）と GNU make が `PATH` 上に
  あり、MSVC 環境から起動していることを確認。
- **Android NDK が見つからない** —— `ANDROID_NDK_HOME` を設定し、
  `build/cmake/android.toolchain.cmake` の存在を確認。
- **Android で extended-linear を要求しても SDR のまま** —— `getOutputStatus()` の
  `fallbackReason` を読み、numeric code をログに残します。主な原因は HDR 非対応 display
  （`1`）、Hybrid Composition ではない（`2`）、GLES（`3`）、`Rgba16Float` 不在（`4`）、
  dataspace API 不在（`5`）、`SCRGB_LINEAR` verification failure（`6`）です。`7` と `8` は
  surface configure failure と unsupported backend での Apple EDR request を表します。
- **旧 FFmpeg が拒否される** —— FFmpeg 8.x をインストールまたはビルドします。
  `ERIKA_ALLOW_LEGACY_FFMPEG=1` はローカルの互換性実験で bundled 依存の検査だけを省略し、
  Linux システムライブラリの pkg-config バージョン要件は省略しません。
- **license チェック失敗** —— エラーに従い既定 feature、FFmpeg 構成フラグ、dav1d の
  ライセンス表記を確認します。成果物は検査しないため、依存と Cargo の profile 一致は別途確認します。

開発ワークフローは [CONTRIBUTING.ja.md](../CONTRIBUTING.ja.md)、各部分の組み合わせ方は
[architecture.ja.md](architecture.ja.md) を参照してください。
