# Video output, tone mapping and subtitle placement

[中文](rendering.zh.md) · [日本語](rendering.ja.md)

## Android output selection

The display decides which signals are usable. The source decides whether
`Auto` needs an HDR signal. SDR remains the default.

| Request | Flutter view for opaque video | Output |
| --- | --- | --- |
| `Sdr` | `TextureView` | SDR, including tone-mapped HDR sources |
| `Auto` | Direct `SurfaceView` | SDR for SDR input. For HDR input, try BT.2020/PQ with a 10-bit swapchain. |
| `ExtendedLinear` | Direct `SurfaceView` | FP16 linear scRGB, BT.709 primaries, 1.0 = 80 nit |

In Flutter, pass `outputMode: ErikaOutputMode.auto` to `ErikaPlayer`.
Native hosts use `ErikaPresenterOutputMode_Auto` and
`erika_presenter_attach_wgpu_surface_with_output_capabilities`. The existing
`extended_linear` field describes eligibility for the requested signal.
For `Auto` only set it when the presenting display is HDR-capable and
its user-allowed HDR types include `HDR_TYPE_HDR10`. Set `direct_composition`
only for a directly composed surface. Recheck on display changes and reattach
when eligibility changes. The scRGB headroom settings apply to `ExtendedLinear`.

For HDR10, Erika requires Android API 28+, opaque video and the 10-bit Vulkan
format `A2B10G10R10_UNORM_PACK32` on that surface. Android 15 lists it with
`HDR10_ST2084_EXT`. The Android 12 to 14 loaders do not list that color space,
so Erika also accepts the format with `SRGB_NONLINEAR`. The swapchain is created
with `HDR10_ST2084_EXT` in both cases.
Applications using Erika as a Rust dependency must include the
[workspace wgpu-hal patch](../Cargo.toml) in their own root manifest.
The Android window must report `ADATASPACE_BT2020_PQ` after configuration
and after each resize. The renderer composites subtitles and danmaku in
linear light before PQ encoding. It publishes static mastering and content
light metadata through `VK_EXT_hdr_metadata`, or directly on the
`ANativeWindow` when the device does not expose that extension. Captures stay
SDR.

Check `erika_presenter_get_output_status` or the corresponding JSON status.
Active HDR10 reports `Hdr10Pq` (3), `TenBitUnorm` (1), dataspace
`0x09C60000` and `extendedLinearActive = false`. Compare the HDR10 frame
counter across two snapshots. Failure to negotiate a signal selects SDR.
A failed HDR configuration or dataspace check suppresses further attempts
until reattachment. If SDR configuration also fails, the renderer reports
an error and avoids acquiring from an invalid swapchain.

| Additional fallback code | Meaning |
| --- | --- |
| 9 | No usable HDR10 format and color space pair |
| 10 | BT.2020/PQ dataspace could not be verified |
| 11 | Packed alpha needs a transparent surface |

Validate on an HDR10 display with SDR → PQ → SDR and HLG playback. Repeat
after rotation, resume and display migration. Check subtitle brightness,
screenshot colors and independent SDR/HDR players. Emulator negotiation
and shader readback cannot establish physical display luminance.

## GPU work and diagnostics

- Android AHardwareBuffer and OpenHarmony OH_NativeBuffer imports share
  a Vulkan YCbCr conversion pipeline. A private RGB target can be reused
  on the same queue when the dimensions, format and pipeline match. The
  decoder retains ownership of the original image until GPU work completes.
- Metal, D3D11 and wgpu can reuse a clean HDR-to-SDR image on repeated
  display ticks. After warmup they bypass an extra private image when
  fewer than two of the last 16 presentations reused an upload. The clean
  input to a MAIN hook remains reusable. Compare `hdr.tonemapPasses` and
  `hdr.tonemapCacheHits` between snapshots. Overlays and hooks still update.
- Native wgpu can bake a 65³ RGBA32F table (4,394,000 bytes) for PQ/HLG
  to SDR. Automatic selection starts at 3,686,400 displayed video pixels,
  excluding bars. It requires compute and a sampleable, writable 3D texture.
  GL and CPU adapters use the analytic shader. Changes to the tone curve
  rebuild the table. Perceptual gamut mapping remains a separate step.
- Set `ERIKA_WGPU_TONEMAP_LUT` before renderer creation or at build time.
  The runtime value takes precedence. `0`, `off` or `false` disable it.
  `1`, `on` or `true` bypass the size threshold on eligible devices.
  Other values select automatic mode. The `video_tonemap_lut` diagnostic
  reports activation or a fallback after a resource or pipeline failure.

## Software frames, readback and subtitles

- Native wgpu borrows tightly packed NV12 and P010 planes during upload.
  It packs only visible rows from padded input and interleaves separate U/V
  planes in reusable storage. YUV420P10LE keeps all ten bits. On Linux, a
  retained decoded frame can restore a paused picture after a display change.
- Metal, D3D11 and native wgpu preserve up to ten bits for supported
  high-depth inputs, including 4:2:2 and 4:4:4. The destination is P010
  with 4:2:0 chroma. Higher depths are reduced to ten bits. Inputs with
  no supported ten-bit conversion fall back to NV12. RGB conversion uses
  the matrix and range expected by the video shader. A renderer can use
  up to four conversion threads for large software frames.
- For supported PQ frames without Dolby Vision L1, the presenter measures
  the native 8- or 10-bit luma plane, clamps the sampled codes to the
  declared range and converts the smoothed mean to nits once per frame.
- The renderer rotates three pairs of GPU textures. On hardware adapters,
  repeated uploads can reuse one mapped buffer if the aligned frame occupies
  1–32 MiB. Software adapters and busy buffers use queue writes. Changing
  size or format, clearing the frame or switching to a native import releases
  the previous upload pool.
- For opaque NV12 or converted RGB, a smaller SDR shader handles matching
  primaries, reference whites and zero black level. It combines the two
  transfer powers. HDR, Dolby Vision reshaping, P010, packed alpha, upscaling
  and gamut conversion keep the full shader. A failed specialization also
  selects the full shader.
- Flutter on Linux reuses the RGBA target and readback buffer for one surface.
  The C call copies only visible bytes directly to caller storage. Taking the
  frame consumes it even if the destination is too small. An independent
  screenshot leaves that frame available. [Linux validation](linux.md)
  exercises resize, seek and surface replacement.
- The presenter checks subtitle visibility at the playback clock. Plain text
  reuses a libass track and its fonts across cues. An open-ended cue can stay
  visible without rebuilding its script on each tick. Timed ASS effects still
  advance. Metal and D3D11 cache up to 64 RGBA planes within a 32 MiB budget
  per renderer. Changed and oversize images can still draw without caching.
  Native wgpu batches masks and uses a separate 32 MiB subtitle cache.

## Reproducing the measurements

Run one filter at a time on an idle host. Use a release build and record
the device, backend, resolution, median and p95. These tests use synthetic
frames. They exclude demux, decode and display synchronization.

| Test filter | Timed work |
| --- | --- |
| `bench_software_upload` | Four 4K formats. CPU upload time and time through queue completion |
| `bench_software_conversion` | Six 4K YUV and RGB formats, including depth conversion and upload through GPU completion |
| `bench_luma_sampling` | CPU time to sample a 4K PQ frame in four luma layouts |
| `bench_streaming_upload` | NV12 and P010 uploads plus draws, ten frames per batch, with and without buffer reuse |
| `bench_sdr_delivery` | Full-size NV12 upload, draw, readback and copy. Alternates the full and direct shaders at 1080p and 4K |
| `bench_flutter_readback` | Fixed 16×9 input scaled to 1080p and 4K, readback and caller copy |
| `bench_hdr_4k` | Analytic and table-based PQ to SDR draws on a compute-capable GPU, including queue completion |
| `bench_subtitle_composition` | 1080p video draw plus static, moving or redrawn masks, including queue completion |
| `bench_subtitle_raster` | CPU time for fixed, open-ended and changing text with libass |
| `bench_bitmap_subtitle` | Presenter time and, on macOS, Metal composition with a 1920×224 bitmap |

```sh
benchmark=bench_streaming_upload
cargo test --locked --release -p erika --features wgpu,libass --lib "$benchmark" -- --ignored --nocapture --test-threads=1
```

## Subtitle coordinates

The default `Picture` layout keeps subtitles relative to the fitted video.
Choose `Output` to let bottom-aligned subtitles use the lower bar. It
changes the coordinate system for the entire subtitle track, including
positioned ASS signs. It does not force every cue into a bar. Video framing
and danmaku positions stay unchanged. Native playback, presenter captures
and texture exports use the same setting.

| Host | Select the entire output |
| --- | --- |
| Rust | `presenter.set_subtitle_layout(SubtitleLayout::Output)?` |
| C | `erika_presenter_set_subtitle_layout(presenter, ErikaSubtitleLayout_Output)` |
| Presenter JSON | `setSubtitleLayout` with `{"layout":1}` |
| Flutter | `await player.setSubtitleLayout(ErikaSubtitleLayout.output)` |
| ArkTS | `player.setSubtitleLayout(ErikaSubtitleLayout.Output)` |
| Web | `await player.setSubtitleLayout("output")` or `await player.configureSubtitles({layout: "output"})` |

Use `Picture` (0), Dart `picture` or JavaScript `"picture"` to restore
the default. The Flutter method returns `false` if the runtime lacks
this command.
