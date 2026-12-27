# Building liberika

> Translations: [中文](building.zh.md) · [日本語](building.ja.md)

For browsers, use `cargo run -p xtask -- web build` from current source and
follow the [Web build and deployment guide](web.md). That entry point builds
the Rust danmaku engine, libass and FFmpeg demuxer into a complete JS/WASM
package; audio/video decoding uses WebCodecs. The steps below cover native
platform dependencies and builds.

liberika is a Rust workspace that links a set of **statically built native
dependencies** (FFmpeg, dav1d for AV1 software decode on every target, and optionally
the libass subtitle stack). Those native libraries are not vendored — you build them once with the `xtask` orchestrator,
which stages them under `third_party/dist/`, and the Rust crates link against
that staging directory.

```
xtask deps build  ──▶  third_party/dist/<target>/<profile>/{ffmpeg,dav1d,zlib,libass,…}
                                        │
                          erika_ffmpeg_sys/build.rs  (auto-discovers dist, runs bindgen)
                                        │
                                  cargo build -p erika
```

## Linux dual architecture and dependency modes

Linux release targets are `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu`,
each on a matching native host. Both offer `bundled` / `system` archives built on
Ubuntu 22.04 / glibc 2.35. The common entry point is
`ERIKA_LINUX_DEPENDENCIES=bundled bash scripts/build_linux_release.sh`; change
the mode to `system` for external FFmpeg/font libraries. Bundled reuses
`xtask deps build --all`; system uses a pinned FFmpeg 8 shared SDK only for
building/testing, not distribution. Users may install compatible FFmpeg 8
shared libraries themselves. Both embed patched libass and SoundTouch, while
retaining system desktop/driver dependencies; neither is fully static.
See [Linux integration](linux.md) for prerequisites, verification and archive use.

## Prerequisites

### Rust

- Rust **1.92+** (workspace edition 2024).
- For cross-targets, add the Rust std target, e.g.
  `rustup target add aarch64-apple-ios` or
  `rustup target add x86_64-pc-windows-msvc`.
- tvOS source builds use nightly with `rust-src` and Cargo's `-Z build-std`
  (`panic_abort` std), matching the release workflow.

### Build tools — macOS / Unix host

`tar`, `make`, `clang`, `cmake`, `pkg-config`, and `python3` (with `venv`) must
be on `PATH`. The baseline dav1d build needs Meson and Ninja; `xtask` can
bootstrap them in a Python virtual environment when absent. An x86_64 Apple
target also needs `nasm` for dav1d and FFmpeg assembly, including without
`--all`. On macOS, install the Xcode Command Line Tools and needed tools via Homebrew.

`erika_ffmpeg_sys` runs **bindgen**, which needs `libclang`. If it is not found
automatically, set `LIBCLANG_PATH`.

### Build tools — Windows (`x86_64-pc-windows-msvc`)

- **Visual Studio Build Tools** (MSVC) + Windows SDK, and the **CMake**
  component.
- A **POSIX shell** (Git for Windows or MSYS2) — FFmpeg's `configure` needs it.
- **GNU make** (MSYS2 `make` or MinGW `mingw32-make`).
- `nasm` for x86_64 FFmpeg and dav1d assembly.
- **Python** (with `venv`) for every Windows dependency build; `xtask` can
  provision Meson/Ninja and a `pkg-config` shim automatically.

Run the commands from a shell where the MSVC environment is active (e.g. a
*"x64 Native Tools Command Prompt"*), so `xtask` can locate the toolchain.

### Build tools — Android

- Android SDK plus NDK **r29** (the build also accepts another modern
  side-by-side NDK). `xtask` discovers it from `ANDROID_NDK_HOME`,
  `ANDROID_NDK_ROOT`, `ANDROID_HOME`, `ANDROID_SDK_ROOT`, or the standard
  Android Studio SDK directory.
- CMake, Ninja, GNU make, `nasm` (for x86_64), Python with `venv`, Meson,
  and `pkg-config`. On Windows, Git Bash supplies the POSIX shell required by
  FFmpeg, Visual Studio Build Tools supplies the host linker, and NDK r29's
  bundled `make.exe` is discovered automatically.
- A host C/C++ compiler for Meson-generated build tools. Set `CC_FOR_BUILD` and
  `CXX_FOR_BUILD` when `cc` / `c++` are not on `PATH`.
- Rust standard-library targets for the ABIs you build:
  `aarch64-linux-android`, `armv7-linux-androideabi`,
  `x86_64-linux-android`, and `i686-linux-android`.
- For HarmonyOS: the DevEco Studio OpenHarmony Native SDK, pointed at by
  `OHOS_NDK_HOME` or `OHOS_SDK_NATIVE`, plus the
  `aarch64-unknown-linux-ohos` Rust standard-library target.

liberika's Android minimum is API **26**. Override it with
`ANDROID_API_LEVEL` only when targeting a newer API.

## Native dependencies via `xtask`

`xtask` is a workspace member; invoke it with `cargo run -p xtask -- …`.

```sh
# Inspect what would be built (no side effects)
cargo run -p xtask -- deps plan
cargo run -p xtask -- deps status

# Build the baseline set (zlib + FFmpeg + dav1d on every target) — LGPL profile
cargo run -p xtask -- deps build --profile lgpl

# Build everything, including the libass subtitle stack
cargo run -p xtask -- deps build --all --profile lgpl
```

The examples above use the default `host` target. On Windows x64 and ARM64,
`host` resolves to the matching MSVC target and stages dependencies under
`dist/<triple>/lgpl`, matching a plain `cargo build`. An explicit target still
selects another architecture; for example, on x64:

```powershell
cargo run -p xtask -- deps build --all --profile lgpl --target x86_64-pc-windows-msvc
$env:ERIKA_NATIVE_TARGET = "x86_64-pc-windows-msvc"
cargo build -p erika_capi --target x86_64-pc-windows-msvc
```

Use `aarch64-pc-windows-msvc` for Windows ARM64. Default Cargo builds and
workspace tests enable libass, so they need `--all`, not just the baseline.

Subcommands: `plan` (print the plan), `fetch` (download sources only),
`status` (what is present/built), `build` (fetch + compile).

### Options

| Flag | Values | Default | Meaning |
|------|--------|---------|---------|
| `--profile` | `lgpl`, `gpl-full` | `lgpl` | FFmpeg license profile (see below). |
| `--ffmpeg` | `full`, `common`, `slim`, `slim,<group>…` | `full` | Which formats FFmpeg carries (see [Build what you need](#build-what-you-need)). |
| `--target` | see targets table | `host` | Cross-compile target. |
| `--all` | — | off | Also build libass + FreeType + HarfBuzz + FriBidi (subtitle rendering). The baseline is zlib + FFmpeg + dav1d on every target. |
| `--force` | — | off | Rebuild even if up-to-date markers exist. |
| `--jobs N` | integer | auto | Parallelism for the native builds. |

### Targets

| `--target` | Triple | Notes |
|------------|--------|-------|
| `x86_64-unknown-linux-gnu` (`linux-x64`) | Linux x86_64 | Matching native GNU/Linux host; PIC + VA-API/NVDEC/Vulkan. |
| `aarch64-unknown-linux-gnu` (`linux-arm64`) | Linux ARM64 | Matching native GNU/Linux host; no musl/cross build. |
| `host` | current machine | Default. |
| `aarch64-apple-darwin` | Apple Silicon macOS | |
| `x86_64-apple-darwin` | Intel macOS | |
| `aarch64-apple-ios` | iOS device | |
| `aarch64-apple-ios-sim` | iOS sim (Apple Silicon) | |
| `x86_64-apple-ios` | iOS sim (Intel) | |
| `aarch64-apple-tvos` | tvOS device | Requires nightly + `rust-src`. |
| `aarch64-apple-tvos-sim` | tvOS sim (Apple Silicon) | Requires nightly + `rust-src`. |
| `x86_64-apple-tvos` | tvOS sim (Intel) | Requires nightly + `rust-src`. |
| `x86_64-pc-windows-msvc` (or `windows-x64`) | Windows | Swaps VideoToolbox for D3D11VA/DXVA2 in FFmpeg. |
| `aarch64-pc-windows-msvc` (or `windows-arm64`) | Windows ARM64 | Supports native ARM64 hosts and x64-to-ARM64 cross builds. |
| `aarch64-linux-android` (or `arm64-v8a`) | Android arm64 | Flutter/Play primary device ABI. |
| `armv7-linux-androideabi` (or `armeabi-v7a`) | Android ARMv7 | 32-bit ARM compatibility ABI. |
| `x86_64-linux-android` (or `android-x64`) | Android x86_64 | Emulator and x86_64 device ABI. |
| `i686-linux-android` (or `x86`) | Android x86 | 32-bit emulator compatibility ABI; x86 assembly acceleration is disabled because Android shared libraries cannot contain its non-PIC relocations. |
| `aarch64-unknown-linux-ohos` (or `ohos-arm64`) | HarmonyOS arm64 | Uses the DevEco Studio OpenHarmony Native SDK. |

Deployment minimums default to macOS `11.0` / iOS `13.0` / tvOS `13.0` and can
be overridden with `MACOSX_DEPLOYMENT_TARGET` /
`IPHONEOS_DEPLOYMENT_TARGET` / `TVOS_DEPLOYMENT_TARGET`.

Android builds use `android-26`, `c++_shared`, PIC static dependencies, and the
NDK LLVM toolchain selected for the requested ABI.

HarmonyOS builds take the DevEco Studio `openharmony/native` directory from
`OHOS_NDK_HOME` or `OHOS_SDK_NATIVE` and build FFmpeg, zlib, and liberika with the
`aarch64-unknown-linux-ohos-clang` toolchain inside it. The Flutter plugin's
Hvigor/CMake build runs this chain automatically and packages `liberika_capi.so`
and `liberika_flutter.so` into the HAP.

### Selecting source-build architectures

Flutter consumers select macOS with `ERIKA_MACOS_ARCHS=arm64|x86_64|universal`,
Windows with `ERIKA_WINDOWS_ARCH=x64|arm64`, and Android with
`ERIKA_ANDROID_ABIS=arm64-v8a,armeabi-v7a,x86_64,x86`. Set
`ERIKA_FORCE_SOURCE_BUILD=1` to bypass prebuilt downloads.

The Apple plugins default to the checksummed prebuilt archive, except on macOS
inside a liberika checkout: when the pod script finds
`crates/erika_capi/Cargo.toml` above the package (or `ERIKA_REPO_ROOT` points
at one), it builds `erika_capi` from source so local changes are picked up
without a new prebuilt release. `ERIKA_FORCE_PREBUILT=1` always downloads the
archive instead — use this for in-repo consumers without a Rust toolchain;
note that git dependencies resolved into the pub cache keep the whole
repository and therefore also switch to source builds.

For direct native builds, keep all three target selectors identical:

```sh
cargo run -p xtask -- deps build --all --profile lgpl --target aarch64-apple-darwin
ERIKA_NATIVE_PROFILE=lgpl ERIKA_NATIVE_TARGET=aarch64-apple-darwin \
  cargo build -p erika_capi --release --target aarch64-apple-darwin
```

Direct tvOS builds use nightly and build the standard library from `rust-src`
(the CI pipeline runs `-Z build-std=std,panic_abort`):

```sh
rustup toolchain install nightly --component rust-src
cargo run -p xtask -- deps build --all --profile lgpl \
  --target aarch64-apple-tvos-sim
ERIKA_NATIVE_PROFILE=lgpl ERIKA_NATIVE_TARGET=aarch64-apple-tvos-sim \
  cargo +nightly rustc -Z build-std=std,panic_abort -p erika_capi --release \
  --target aarch64-apple-tvos-sim --no-default-features --features libass \
  --lib --crate-type staticlib
```

On Windows ARM64, use the equivalent PowerShell commands:

```powershell
cargo run -p xtask -- deps build --all --profile lgpl --target aarch64-pc-windows-msvc
$env:ERIKA_NATIVE_PROFILE = "lgpl"
$env:ERIKA_NATIVE_TARGET = "aarch64-pc-windows-msvc"
cargo build -p erika_capi --release --target aarch64-pc-windows-msvc
```

The `xtask --target`, `ERIKA_NATIVE_TARGET`, and Cargo `--target` values must
match, otherwise Cargo can attempt to link native dependencies for a different
architecture.

Windows native libraries link the DLL C runtime (`/MD`) by default, as Rust
does. A host that links the C runtime statically
(`-C target-feature=+crt-static`) needs native libraries that do too, or the
link misses symbols such as `__imp_strtol`: add `--crt static`. The build goes
to its own `<profile>-crt-static` directory, which `erika_ffmpeg_sys` and
`erika` use when Rust links the C runtime statically.

```powershell
# Only for Rust builds with -C target-feature=+crt-static; omit for the default DLL CRT.
cargo run -p xtask -- deps build --all --profile lgpl --target x86_64-pc-windows-msvc --crt static
```

### Android x86_64 build (Windows PowerShell)

```powershell
$env:ANDROID_NDK_HOME = "$env:LOCALAPPDATA\Android\Sdk\ndk\29.0.14206865"
$env:ANDROID_NDK_ROOT = $env:ANDROID_NDK_HOME
$env:ANDROID_API_LEVEL = "26"

rustup target add x86_64-linux-android
cargo run -p xtask -- deps build --all --profile lgpl --target x86_64-linux-android

$bin = "$env:ANDROID_NDK_HOME\toolchains\llvm\prebuilt\windows-x86_64\bin"
$prebuilt = Split-Path $bin -Parent
$env:CARGO_TARGET_X86_64_LINUX_ANDROID_LINKER = "$bin\x86_64-linux-android26-clang.cmd"
$env:CC_X86_64_LINUX_ANDROID = $env:CARGO_TARGET_X86_64_LINUX_ANDROID_LINKER
$env:CXX_X86_64_LINUX_ANDROID = "$bin\x86_64-linux-android26-clang++.cmd"
$env:AR_X86_64_LINUX_ANDROID = "$bin\llvm-ar.exe"
$env:LIBCLANG_PATH = $bin
$env:Path = "$bin;$env:Path"
$env:BINDGEN_EXTRA_CLANG_ARGS_x86_64_linux_android = "--target=x86_64-linux-android26 --sysroot=`"$prebuilt\sysroot`""
$env:CFLAGS_x86_64_linux_android = "-fPIC"
$env:CXXFLAGS_x86_64_linux_android = "-fPIC"
$env:ERIKA_NATIVE_PROFILE = "lgpl"
$env:ERIKA_NATIVE_TARGET = "x86_64-linux-android"

cargo build -p erika_capi --release --target x86_64-linux-android `
  --no-default-features --features libass,wgpu
```

Cargo produces both `liberika_capi.so` and `liberika_capi.a` under
`target/x86_64-linux-android/release`. The Flutter Android Gradle task packages
the cdylib directly together with the matching NDK `libc++_shared.so`.

## Build what you need

A default build carries everything. The switches below are independent, and with
all of them off the build is at its smallest.

### Cargo features

| Feature | Default | When off |
|---|---|---|
| `embedded-fallback-font` | on | No Droid Sans Fallback, about 6 MB less. Nothing is left when the system's fonts cannot be read; see the [platform matrix](platform_matrix.md#fallback-font) |
| `artcnn-r8f64` | on | No R8F64, the largest super resolution network, about 1.8 MB less |
| `libass` | on | No ASS rendering, and no HarfBuzz, so composed emoji are drawn one by one |
| `wgpu` | on in `erika_capi` | No wgpu renderer. Android, OpenHarmony and Linux need it |

### FFmpeg

`xtask deps build --ffmpeg` picks the formats FFmpeg carries, and
`ERIKA_FFMPEG_SET` makes Cargo link that build:

```bash
cargo run -p xtask -- deps build --all --ffmpeg common
ERIKA_FFMPEG_SET=common cargo build -p erika_capi --release \
  --no-default-features --features libass,wgpu,artcnn-r8f64
```

| Value | Decoders | Demuxers | Contents |
|---|---|---|---|
| `full` (default) | 503 | 354 | All of FFmpeg's decoders and demuxers |
| `common` | 204 | 77 | `slim` plus every group below |
| `slim` | 44 | 27 | Mainstream video, audio, containers and subtitles |

`slim` can take groups after it, in the order of this table, such as
`slim,images,streaming`:

| Group | Contents |
|---|---|
| `legacy-video` | RealVideo, H.263, VP3/VP5/VP6, Indeo, Cinepak and more; RM, Bink, SWF |
| `pro-video` | ProRes, DNxHD, FFV1, UtVideo; MXF, NUT, DV |
| `images` | PNG, GIF, WebP, BMP, TIFF |
| `legacy-audio` | MP1/MP2, RealAudio, AMR, ADPCM and more; CAF, AIFF, Musepack |
| `lossless-audio` | ALAC, APE, WavPack, TAK, TTA, DSD, all PCM |
| `subtitles` | SAMI, MicroDVD, VobSub, LRC and other text and external subtitles |
| `streaming` | HLS, concat |

### Size

`liberika_capi.dylib` on macOS arm64, stripped:

| Build | Size | After `xz -9e` |
|---|---|---|
| Default | 36.84 MB | 13.76 MB |
| `common`, no font | 23.16 MB | 8.88 MB |
| `slim`, no font | 21.52 MB | 8.23 MB |
| Also without R8F64 | 19.72 MB | 6.62 MB |
| Also without wgpu | 16.39 MB | 5.63 MB |

Web: `web build --without-fallback-font` takes the wasm from 7.66 MB to 1.59 MB,
and `Player.create({ fallbackFont })` passes the font in instead.

## License profiles

The native build is split into profiles so the license boundary is explicit:

- **`lgpl`** (default) — FFmpeg configured `--disable-gpl --enable-version3`,
  static, no network, file protocol only, a curated demuxer/decoder/parser set,
  zlib enabled, plus VideoToolbox (Apple), D3D11VA/DXVA2 (Windows), or
  JNI/MediaCodec (Android). Every target also includes source-built dav1d
  for AV1 software decode.
- **`gpl-full`** — the same set with `--enable-gpl`. Use only if you accept GPL
  terms for the resulting binary.

The Rust workspace itself is MPL-2.0 (see [`LICENSE`](../LICENSE)). Keep the
profile consistent across `xtask` and your `cargo build`. `cargo run -p xtask --
check license` checks the default feature, configured FFmpeg flags and dav1d
notices; it does not inspect built artifacts or detect mixed profiles.

## The `dist` layout

After a build, libraries land under (per target + profile):

```
third_party/
  cache/                       downloaded archives
  src/                         extracted sources
  build/<target>/<profile>/    out-of-tree build trees
  dist/<target>/<profile>/     install prefixes the crates link:
    ffmpeg/{include,lib}
    dav1d/   zlib/    libass/    freetype/    harfbuzz/    fribidi/
```

For the `host` target the `<target>` path segment is omitted
(`third_party/dist/<profile>/…`).

## How the crates find `dist`

`erika_ffmpeg_sys/build.rs` discovers the FFmpeg prefix automatically:

1. `ERIKA_FFMPEG_DIR`, if set (explicit override).
2. else `third_party/dist/$ERIKA_NATIVE_TARGET/$ERIKA_NATIVE_PROFILE/ffmpeg`,
   if `ERIKA_NATIVE_TARGET` is set.
3. else use an inferred target directory for Windows, Android, iOS (`ios`),
   and tvOS. For other targets, a matching Cargo target directory is used if
   present; otherwise `third_party/dist/<profile>/ffmpeg` is used. Set
   `ERIKA_NATIVE_TARGET` to select the intended staged target explicitly.

Relevant environment variables: `ERIKA_NATIVE_PROFILE`, `ERIKA_NATIVE_TARGET`,
`ERIKA_FFMPEG_DIR`, `ERIKA_DAV1D_DIR`, `ERIKA_ZLIB_DIR`, `LIBCLANG_PATH`, and
`ERIKA_ALLOW_LEGACY_FFMPEG` (escape hatch). liberika requires FFmpeg **8.x**
(`libavutil >= 60`). Set `ERIKA_ALLOW_LEGACY_FFMPEG=1` only for local
compatibility experiments; it skips the bundled dependency version check, not
the pkg-config FFmpeg 8 requirements on the Linux system-library path.

## Compile and test

```sh
cargo build -p erika                 # core library
cargo build -p erika_capi            # C ABI (produces the dylib/staticlib/dll)
cargo test --workspace               # unit + integration tests
```

`erika_capi` produces the artifact native hosts link:

- macOS: `liberika_capi.dylib` (loaded via `dlopen` by the macOS Flutter plugin;
  override with `ERIKA_CAPI_DYLIB`).
- iOS: `liberika_capi.a` (static).
- Windows: `erika_capi.dll` (the Flutter Windows plugin builds it through
  `build_erika_runtime.cmake`).
- Android: per-ABI `liberika_capi.so` plus the matching NDK
  `libc++_shared.so`; `liberika_capi.a` is also available for native embedders.

Android FFmpeg enables H.264, HEVC, MPEG-2, MPEG-4, VP8, VP9 and AV1 MediaCodec decoders.
With compatible hardware, Vulkan imports Surface output through AHardwareBuffer.
ByteBuffer output uses CPU upload and has separate counters. The H.264
MediaCodec path uses four-byte start codes for length-prefixed streams.
The standard bitstream filter keeps its original defaults. AV1 software
fallback uses dav1d 1.5.1 with 8-bit and high-bit-depth support. The 32-bit
Android x86 build disables assembly for PIC compatibility. Bundled FFmpeg
and dav1d require usable SVE before selecting SVE2 on ARM64.

### Run Android kernel tests

On Linux or macOS, install the matching Rust target, set `ANDROID_NDK_HOME`
and put `adb` on PATH. With multiple devices, set `ANDROID_SERIAL`.
The runner builds dependencies, stages the Rust test binary and fixtures
under a temporary directory on the selected device, and removes the directory
on exit. It accepts Rust test filters.

```sh
python3 scripts/check_android.py renderer::wgpu::
python3 scripts/check_android.py
```

### Verify Android output negotiation

For automatic HDR10 selection and SDR fallback, see the
[rendering guide](rendering.md). SDR uses `TextureView`. For opaque video,
`Auto` and `ExtendedLinear` use `SurfaceView` with Flutter Hybrid Composition.
`ExtendedLinear` requires an HDR-capable display, a Vulkan `Rgba16Float` surface
and successful `ADATASPACE_SCRGB_LINEAR` readback (`406913024`, `0x18410000`).
API 26/27 lack the native window dataspace API and use SDR with reason `5`.

Use `getOutputStatus()` in Flutter or
`erika_presenter_get_output_status()` in a native harness; never infer active
output from the requested mode alone. On a non-HDR emulator/device, an
extended-linear request should remain playable and report SDR, a nonzero
`fallbackCount`, and a stable `fallbackReason` in `0..8` (normally `1`,
`display_hdr_unsupported`). On the final API 35 HDR-device acceptance run,
require all of the following:

- `activeEncoding == AndroidExtendedLinearScRgb`,
  `surfaceFormat == SixteenBitFloat`, `nativeDataSpace == 406913024`,
  `extendedLinearActive == true`, `fallbackReason == None`, and increasing
  `extendedLinearFrames`;
- the same state survives resize/rotation and background/foreground recovery;
- independent surfaces work with multiple players; and
- screenshots remain SDR RGBA8, tone-mapped from the current composited frame.

Current emulator/non-HDR coverage validates the fallback branch. Do not mark
the active Android extended-linear path as device-validated until the API 35
HDR-device run above passes.

## Verify the playback path

macOS (shell):

```sh
SAMPLE="/path/to/video.mp4"
cargo run -p macos_native_demo -- "$SAMPLE"
cargo run -p macos_native_demo -- --smoke-seconds 3 "$SAMPLE"
```

Windows (PowerShell):

```powershell
$sample = "C:\path\to\video.mp4"
cargo run -p windows_native_demo -- $sample
cargo run -p windows_native_demo -- --smoke-seconds 3 --metrics-log out.jsonl $sample
cargo run --release -p windows_native_demo -- --upscaler anime4k_ul $sample
cargo run --release -p windows_native_demo -- --upscaler custom --upscaler-model FSRCNNX_x2_8-0-4-1.glsl $sample
```

In the Windows demo, Space toggles playback, Left/Right seek, `U` / `Shift+U`
cycles the upscaler modes and `I` prints the upscaler status; the window title
shows the active mode, backend and GPU time.

The Windows smoke test prints a summary of decode, zero-copy, HDR10, audio and
other metrics on exit; `--metrics-log` writes metrics approximately every 250 ms.
The macOS demo reports playback and errors by default; `--seek-sequence` also
prints decode, render and failure counts.

## Troubleshooting

- **"FFmpeg headers were not found …"** — you haven't run `xtask deps build` for
  this target/profile, or `ERIKA_NATIVE_TARGET`/`ERIKA_NATIVE_PROFILE` don't
  match what you built. Run `deps status` to see what's present.
- **bindgen / libclang errors** — set `LIBCLANG_PATH` to your LLVM `lib`
  directory.
- **Windows: configure fails** — ensure a POSIX shell (Git Bash/MSYS2) and GNU
  make are on `PATH`, and that you launched from an MSVC environment.
- **Android NDK not found** — set `ANDROID_NDK_HOME` explicitly and verify
  `build/cmake/android.toolchain.cmake` exists beneath it.
- **Android Meson native-tool failure** — install a host compiler or set
  `CC_FOR_BUILD` / `CXX_FOR_BUILD`; these compile generators that run on the
  build machine, not Android code.
- **Android extended-linear request remains SDR** — read `fallbackReason` from
  `getOutputStatus()` and keep the numeric code in logs. Common causes are a
  non-HDR display (`1`), non-Hybrid composition (`2`), GLES (`3`), missing
  `Rgba16Float` (`4`), unavailable dataspace API (`5`), or failed
  `SCRGB_LINEAR` verification (`6`). Codes `7` and `8` identify surface
  configuration failure and an Apple-EDR request on an unsupported backend.
- **Legacy FFmpeg rejected** — install or build FFmpeg 8.x. For local
  compatibility experiments only, `ERIKA_ALLOW_LEGACY_FFMPEG=1` skips the
  bundled dependency check, but not Linux system-library pkg-config requirements.
- **License check fails** — inspect the reported default feature, FFmpeg configure
  flags or dav1d notice. The check does not inspect built artifacts; separately
  ensure the selected dependency profile matches the Cargo build.

See [CONTRIBUTING.md](../CONTRIBUTING.md) for the development workflow and
[architecture.md](architecture.md) for how the pieces fit together.
