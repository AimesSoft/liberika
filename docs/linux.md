# Linux native integration (experimental)

> [中文](linux.zh.md) · [English](linux.md) · [日本語](linux.ja.md)

Linux supports the Rust player, C ABI, and Flutter through bundled or system FFmpeg 8.x, liberika's patched libass, wgpu, and PulseAudio. PipeWire desktops need `pipewire-pulse`; WSL2 uses WSLg display and audio services.

Video can render into X11 / Wayland windows. Flutter offers an RGBA SDR texture or a native Wayland video layer. NVIDIA uses NVDEC, Intel/AMD use VA-API, and FFmpeg software decoding is also available. The release workflow builds x86_64 and ARM64 prebuilt bundles in both dependency modes; source builds remain available.

HDR surface negotiation and direct VA-API import are experimental. The [WSL D3D12 GPU-copy bridge](wsl-gpu-copy.md) provides another decode-frame transfer path. Device, performance, and validation results are kept in the [Linux validation record](investigations/linux-validation.en.md).

## Prebuilt bundles and Ubuntu 22.04 builds

| CPU | Embedded dependencies | System dependencies |
|---|---|---|
| x86_64 | `erika-capi-linux-x64-bundled.zip` | `erika-capi-linux-x64-system.zip` |
| ARM64 | `erika-capi-linux-arm64-bundled.zip` | `erika-capi-linux-arm64-system.zip` |

**Both modes build on Ubuntu 22.04 / glibc 2.35**, with maximum requirements
GLIBCXX_3.4.30 and CXXABI_1.3.13. Ubuntu 26.04 is not required.
`bundled` statically embeds FFmpeg, dav1d, zlib, patched libass, FreeType,
HarfBuzz and FriBidi. It is not fully static: libc/libstdc++, PulseAudio,
Fontconfig, VA-API/DRM, Vulkan loader and GPU drivers remain system dependencies.
Fontconfig may itself depend on the system FreeType.

`system` uses FFmpeg 8 and font shared libraries; patched libass and SoundTouch
remain embedded. If your distribution does not ship FFmpeg 8, install or build
ABI-compatible shared libraries yourself (`--enable-shared`) and configure
`ldconfig` or `LD_LIBRARY_PATH`. An `ffmpeg` executable alone is insufficient;
do not rename older libraries. ABI majors: avdevice 62, avfilter 11,
avformat/avcodec 62, swresample 6, swscale 9, avutil 60. Your FFmpeg build must
also support your libc baseline. Its licensing depends on its configuration.
The private FFmpeg build/test SDK is not included in the system archive.

Each archive contains `.so`, `.a`, matching `include/erika.h`, licenses,
`MANIFEST.txt`, `DEPENDENCIES.txt` and a runtime README. See the
[bundle README](../packaging/README.linux.md) for runtime packages.
Flutter accepts `ERIKA_LIBRARY_DIR=/absolute/path/to/extracted/lib`;
there is no automatic Linux archive download.

To build an archive, use a native GNU/Linux host of the desired architecture
with Rust 1.92+, C/C++/Clang, CMake, Ninja, NASM (x64), Meson 1.8.5, pkg-config,
Python 3, zip, and development packages for fonts, PulseAudio, X11/Wayland,
Vulkan, VA-API and DRM. The [Linux workflow](../.github/workflows/linux.yml)
contains the complete Ubuntu 22.04 installation list; its distro Rust/Meson
are too old. Run each mode independently from the repository root:

```bash
ERIKA_LINUX_DEPENDENCIES=bundled bash scripts/build_linux_release.sh
```

```bash
ERIKA_LINUX_DEPENDENCIES=system bash scripts/build_linux_release.sh
```

The entry point prepares a pinned FFmpeg 8 SDK and verified build-only headers,
without replacing libc/loaders or installing GPU drivers. Outputs are isolated
at `target/linux-<mode>/<triple>/release`; ZIP files go to `dist/`. A newer build
host that introduces newer ABI requirements fails verification: use 22.04 for
releases. To run demos/checks in this environment, in Bash first export
`ERIKA_LINUX_DEPENDENCIES=bundled` (or `system`), source
`scripts/linux_build_env.sh`, then call `erika_prepare_linux_deps`.

## Build using distro libraries on Ubuntu 26.04 (alternative)

Rust 1.92+ and FFmpeg **8.x** development libraries are required. Ubuntu 22.04
and 24.04's default FFmpeg packages are too old for this build path.

```bash
sudo apt update
sudo apt install -y \
  build-essential pkg-config clang libclang-dev rustc cargo rustfmt \
  curl ca-certificates meson ninja-build patch xz-utils python3 \
  libavdevice-dev libavfilter-dev libavformat-dev libavcodec-dev \
  libswresample-dev libswscale-dev libavutil-dev \
  libfreetype-dev libharfbuzz-dev libfribidi-dev libfontconfig-dev \
  libpulse-dev libx11-dev libwayland-dev libxkbcommon-dev libxkbcommon-x11-0 \
  libxcursor1 libxi6 libxrandr2 \
  libvulkan-dev mesa-vulkan-drivers libegl1 libgl1-mesa-dri \
  fonts-dejavu-core pulseaudio-utils

bash scripts/build_linux_libass.sh
cargo build --locked -p linux_native_demo -p erika_capi
cargo run --locked -p linux_native_demo -- --wayland /path/to/video.mkv
```

Use `--x11` to select X11, or omit either flag for automatic selection. No media
argument displays a test pattern. Space pauses/resumes, arrows seek by five
seconds, and Esc exits. Build artifacts are in `target/debug`; add `--release`
for `target/release`. On WSL, set `CARGO_TARGET_DIR="$HOME/.cache/erika-target"`
to keep build output on the Linux filesystem. `pactl info` should find a server;
WSLg already provides one. A Vulkan/EGL driver is required; `/dev/dxg` alone
does not establish hardware acceleration (check `vulkaninfo --summary`).

### GPU rendering on WSLg

```bash
bash scripts/run_wsl_gpu.sh --wayland /path/to/video.mkv
# X11 is also supported:
bash scripts/run_wsl_gpu.sh --x11 /path/to/video.mkv
```

The launcher scopes `GALLIUM_DRIVER=d3d12`, `WGPU_BACKEND=gl`, and
`ERIKA_REQUIRE_HARDWARE_GPU=1` to Erika. Optionally select a card with
`MESA_D3D12_DEFAULT_ADAPTER_NAME=NVIDIA` (or AMD/Intel). WSL uses the Windows
GPU driver through `/dev/dxg`; a Linux NVIDIA kernel driver is not needed.
The pipeline is wgpu → EGL/OpenGL → Mesa D3D12 → Windows GPU driver.
Check the `adapter_selected` log with `displayBound: true` for the actual
window device; this machine reports `D3D12 (NVIDIA GeForce RTX 5070)` and
`backend: Gl`. Strict mode rejects CPU/software adapters instead of silently
falling back. Native Linux Vulkan remains available (`WGPU_BACKEND=vulkan`).

EGL is initialized on the actual host display and adapter selection checks
surface compatibility. Successful detach releases that display's EGL objects;
one CPU frame is retained so a paused image survives detach/reattach. NVDEC/VA-API
frames on the WSL OpenGL path are downloaded using FFmpeg and uploaded to wgpu.
This is hardware decode with a CPU transfer; statistics report these separately.

liberika retains WSL's D3D runtime until process exit to keep its thread-local
cleanup callbacks valid after EGL teardown. Audio uses the callback consumption
clock, consistent with the other ring-based outputs. WSLg/RDP device latency is
reported separately for draining/rate transitions; subtracting it from this
clock can starve the bounded audio prefetch window. End-device latency still
depends on the WSLg/RDP sink.

On WSLg, pause keeps the remote audio transport running with silence without
consuming the media ring. Resume continues media consumption without waiting
for the RDP sink to uncork. Ordinary Linux PulseAudio/PipeWire sessions still
cork on pause. PulseAudio cork/flush operations are submitted asynchronously.

Run `bash scripts/check_wsl_gpu.sh` for GPU readback/pixel tests, real audio,
X11/Wayland playback and C ABI lifecycle checks. Playback must reach at least
7.9 seconds of the 8-second fixture within 10 seconds, not merely issue draws.
The RTX 5070 passes all 27 wgpu tests, including readback and thread teardown.

## Integration

Linux defaults to CUDA/NVDEC, then VA-API. Set `ERIKA_HWDEC=cuda`, `vaapi`, or
`software` to select a backend. `ERIKA_CUDA_DEVICE=0` selects a CUDA ordinal;
`ERIKA_VAAPI_DEVICE=/dev/dri/renderD128` selects a render node. NVIDIA needs its
user-space CUDA/NVDEC libraries; Intel needs media-driver/iHD (or i965 on older
cards); AMD needs Mesa radeonsi VA-API. Supported codecs depend on the card and
driver. WSL Intel/AMD additionally depend on the Mesa D3D12 VA driver, not a
presumed `/dev/dri` node. This NVIDIA WSL machine has no `/dev/dri`.

Set `ERIKA_REQUIRE_HARDWARE_DECODE=1` to reject software fallback. This is separate
from the rendering adapter check `ERIKA_REQUIRE_HARDWARE_GPU=1`. Unsupported
videos fail explicitly in strict mode; otherwise transitions are logged.

For Flutter, build `erika_capi --release`, point `ERIKA_LIBRARY_DIR` at the folder
containing `liberika_capi.so`, and use a Linux Flutter SDK with a path dependency
on `packages/erika_flutter`. `ErikaVideoView` and `ErikaTextureVideoView` use GTK's
SDR pixel buffer texture. On Wayland, use `ErikaWindowOverlayVideoView` with a
transparent Flutter video rectangle to present video, subtitles, danmaku and HUD
directly beneath Flutter. The native path avoids per-frame RGBA readback, supports
opaque `srcOver` only, and does not provide Flutter clipping/color filters.
X11 retains the texture path. MPRIS is not implemented. Bundle matching headers
and library. Explicit screenshots still return tightly packed RGBA bytes.
The plugin saves, unbinds and restores GTK's EGL/GLX context around native calls
to avoid `EGL_BAD_ACCESS`. Set `ERIKA_DEBUG_HUD=1` to show the diagnostic HUD.
Installed plugins resolve sibling shared libraries through `$ORIGIN`.

### GPU frame import and HDR

The experimental Vulkan bridge maps VA-API frames through FFmpeg with
`AV_HWFRAME_MAP_READ`, then samples the imported NV12/P010 VkImages. As of
0.3.7 it no longer forces `AV_HWFRAME_MAP_DIRECT`, which caused `EINVAL` on
some FFmpeg 8.1 / 9 driver paths.
This path allocates no destination plane and performs no CPU or GPU pixel copy
between decoder and shader. It requires matching device/format
support, external-memory/semaphore extensions, timeline semaphores and
synchronization2. Physical Intel/AMD import remains unverified. CUDA/Vulkan
transfer is rejected with FFmpeg 8: its import-failure cleanup can crash
([upstream fix](https://github.com/FFmpeg/FFmpeg/commit/c29d710cd5d0f80bbb56f7ec1f35d5fb7ed44d05)).
FFmpeg 9 contains the fix; rebuilding this integration with it still needs
validation. Ordinary NVDEC decode remains available with CPU plane transfer.

`ERIKA_REQUIRE_GPU_FRAMES=1` rejects any CPU decoded-plane upload.
`ERIKA_REQUIRE_ZERO_COPY=1` accepts only the direct VA-API path and rejects
software frames, failed imports, WSL D3D12 copies and CUDA GPU copies. The zero-copy counters
increase only after a successful direct import. Use native Wayland presentation
to also avoid Flutter's RGBA readback; explicit screenshots still read pixels.

Each imported picture retains its decoder reference until wgpu finishes using
both image aliases. Timeline waits and ownership/layout transitions precede
sampling; release returns the images to the external owner before recycling.
The vendored Vulkan HAL preserves the external image's initialized layout on
first use. Current frame replacement waits for outstanding GPU work; this is a
correctness-first implementation, not a throughput/latency acceptance result.

`bash scripts/check_linux_zero_copy.sh` enables test-only FFmpeg Vulkan fixtures.
It checks exact image-handle identity, NV12/P010 pixels against CPU-uploaded
reference images, repeated redraw/screenshot, semaphore advancement, unchanged
producer pixels after release, and teardown with submitted GPU work. This passed
on the RTX 5070 through isolated Mesa Dozen. The fixture is not a VA-API decoder;
physical Intel/AMD decode-to-display zero-copy remains unverified. NVIDIA NVDEC
direct zero-copy is not implemented; its CUDA transfer remains a separate copy path.

Set `ERIKA_LINUX_HDR=auto` to follow HDR/SDR source changes (`on` requests extended
linear output; `off` selects SDR). Only a Vulkan WSI that advertises
`R16G16B16A16_SFLOAT + EXTENDED_SRGB_LINEAR_EXT` is accepted for HDR. A 10-bit SDR
format alone is insufficient. The compositor combines the HDR video subsurface
with SDR Flutter UI and controls final display conversion. `ERIKA_REQUIRE_HDR=1`
rejects HDR sources on SDR-only surfaces or the RGBA8 Flutter texture path.
The default 12.5 scRGB headroom is a content target (1000/80 nits), not a measured
display capability; `activeHeadroomKnown` remains false without a real measurement.
HDR10+ and Dolby Vision passthrough are not implemented by this work.

On the tested WSL system, isolated Mesa Dozen 26.0.8 recognizes the RTX 5070 as a
Vulkan device. A local format-properties experiment reached CUDA external memory
import, which returned `CUDA_ERROR_NOT_SUPPORTED`. WSLg also did not expose HDR
color-management/WSI capabilities. This is a specific interop/display limitation;
hardware OpenGL and Vulkan rendering both work. The experimental Mesa build is
not a required dependency and is not installed by liberika's launcher. The optional
WSL GPU-copy bridge uses Mesa D3D12 VA-API instead of CUDA external-memory import;
see its [build steps, performance results and presentation limits](wsl-gpu-copy.md).

Rust consumers must enable the `wgpu` feature. See the
[native demo](../examples/linux_native_demo/src/main.rs). C consumers use
[`erika.h`](../crates/erika_capi/include/erika.h) and the shared library; see
[the C smoke example](../examples/linux_native_demo/capi_smoke.c).

For an **external Cargo workspace**, also put the HAL patch in that workspace's
root `Cargo.toml`. Cargo does not inherit `[patch.crates-io]` from a dependency.
The Vulkan direct-import path requires liberika's `wgpu-hal` fork to preserve
initialized external image contents; enabling `wgpu` alone is not sufficient.
Pin the dependency and patch to the **same tag or commit**, for example:

```toml
[dependencies]
erika = { git = "https://github.com/AimesSoft/liberika", tag = "v0.3.7", features = ["wgpu"] }

[patch.crates-io]
wgpu-hal = { git = "https://github.com/AimesSoft/liberika", tag = "v0.3.7" }
```

For a local checkout, replace the patch with
`wgpu-hal = { path = "/absolute/path/to/liberika/third_party/wgpu-hal" }`.
This is a `[patch.crates-io]` entry in the consumer's root manifest, not a Cargo
`paths` override. If an existing lockfile still selects the registry HAL, run
`cargo update -p wgpu-hal --precise 29.0.3`, then use `cargo tree -i wgpu-hal`
to confirm it resolves from liberika. Commit the resulting `Cargo.lock`; update
the HAL version along with the liberika tag on upgrades. Other dependencies in
the workspace must accept this HAL version. Prebuilt C/Flutter artifacts already
include the patch and require no consumer Cargo configuration.

Linux Rust consumers also need these settings in their own `.cargo/config.toml`.
The bundled `soundtouch-ffi` disables PIC by default, while erika builds a shared
library; Cargo does not load dependency repositories' `.cargo` settings:

```toml
[env]
CFLAGS_x86_64_unknown_linux_gnu = "-fPIC"
CXXFLAGS_x86_64_unknown_linux_gnu = "-fPIC"
CFLAGS_aarch64_unknown_linux_gnu = "-fPIC"
CXXFLAGS_aarch64_unknown_linux_gnu = "-fPIC"
```

`bash scripts/check_linux_rust_consumer.sh` compiles and links a fresh, separate consumer
workspace with an explicit local patch and PIC configuration; the Linux CI runs it for both CPU
architectures and dependency modes.

For `erika_presenter_attach_wgpu_surface`, `XlibWindow` takes an X11 `Window` ID
and `Display*`; `WaylandSurface` takes `wl_surface*` and `wl_display*`. Cast
pointers through `uintptr_t` to `uint64_t`. Keep both host-owned handles alive
until detach or presenter destruction finishes. Attach/render/resize/detach on
the window event-loop thread, serialize calls per presenter, and drive
`render_tick` once per display frame. Width/height are physical pixels; scale is
an independent DPI factor. Resolve `.so` dependencies using rpath or
`LD_LIBRARY_PATH` and inspect them with `ldd`.

Bare Cargo builds default to system FFmpeg shared libraries and static PIC
**patched libass 0.17.5**, with system font libraries. The script verifies the
upstream archive SHA256 and applies liberika's ordered memory-font fallback
patch; stock libass does not preserve that behavior. For manual builds,
`ERIKA_LIBASS_DIR` accepts an equivalent patched prefix and `ERIKA_FFMPEG_DIR`
selects a static FFmpeg prefix. The reproducible packaging entry point rejects
such overrides and prepares matching dependencies using
`ERIKA_LINUX_DEPENDENCIES=bundled|system`; do not mix the modes' environments.
Cross-compilation and musl are outside this build matrix.
The external FFmpeg's codecs and licensing apply; `ERIKA_NATIVE_PROFILE=lgpl`
does not change its configuration.

After a successful open, PulseAudio retries a lost connection up to five
times. The delays are 200, 400, 800, 1,600 and 3,200 ms. Each handshake has a
five-second timeout. The mainloop timer also runs while paused or when the
PCM queue is full. Reconnection follows the latest playback state. It
preserves queued PCM, volume and rate, while stop clears the queue. A failed
initial open or exhausted retries report an error. Reconfigure the output
to start a fresh connection.

When `pulseaudio` and `pactl` are installed, `scripts/check_linux.sh` runs
restart, cancellation and retry tests against a private null sink. It leaves
the desktop audio server running.

## Validation

The standard check runs a software-decoded Flutter texture test using the
bundled playback fixture. It checks audio after pausing, seek and surface
replacement, consumes an undersized buffer and resizes to 481×271 to exercise
row padding. It also tests recycling after the raster thread releases a
frame. The plugin keeps at most one spare RGBA buffer up to 32 MiB. The
separate hardware check still requires hardware decode. See the
[rendering benchmarks](rendering.md) for upload and readback timings.

```bash
bash scripts/check_linux.sh
# Include Wayland when the display session provides it:
ERIKA_TEST_WAYLAND=1 bash scripts/check_linux.sh
```

The checks cover unit tests, real audio pause/resume, header alignment, playback
and a separately linked C ABI lifecycle test. A display and PulseAudio service
are required. Device versions and measured results are in the
[Linux validation records](investigations/linux-validation.en.md).
