[中文](2026-12-25-playback-performance.md) | English | [日本語](2026-12-25-playback-performance.ja.md)

# Playback and rendering validation, 2026-12-25

The work started from `cf04d787`. Audio remains the default master clock. Hosts still control playback through the presenter. A native thread starts on demand to deliver PCM and report the device clock so decoded audio keeps playing when rendering stalls.

These timings were collected before rebasing onto `422de908`. The rebased change includes the playback-rate and track-selection updates from `main` and excludes the separate HLS change in #311.

## Playback continuity and seeking

- Supply 2.4 seconds of silent PCM at 48 kHz, wait for output to start, then withhold display ticks for 700 ms. Previously the Android emulator and Linux VM each recorded 21,600 frames of underflow. AAudio, a PulseAudio null sink and macOS CoreAudio now all recorded zero. Repeating the stall with a video file also yielded zero underflow.
- Seek to 7.82 seconds in an eight-second file. All three backends read the entire tail before stopping, 8,640 sample frames at normal speed and 4,320 at double speed.
- On an Android 16 arm64 emulator playing 1080p H.264 with B-frames at 24 fps, median time from `play` returning to first presentation fell from 618 ms to 188.5 ms. Both builds already included the H.264 start-code fix for MediaCodec. Call `render_tick` about every 40 ms, warm up for five frames and average the next 80. Across six alternating pairs, the median of these means fell from 21.04 ms to 9.28 ms. Sampling the center every fourth frame produced an initial value or a change on all 264 checks. The emulator used SwiftShader. Brightness, frame rates and power use on physical 4K HDR televisions remain unverified.

Both emulator builds could receive queued frames after the pause call returned.
For 12 more pause/resume cycles per build, withhold display ticks for 155–177 ms before pausing.
In 12 cycles on the earlier build and five on the new one, frames arrived after the first paused capture.
Once the position and queue settled, five consecutive checks per cycle had the same center pixel
and received frame count on both builds. Emulator timings vary with host load. The figures above
use the final set of paired runs.

Chrome 150.0.7871.187 on macOS ran the same worker with two WASM builds. The new build seeks back to a keyframe on the selected video track in indexed files. It starts five seconds earlier only when embedded subtitles are active and the index is incomplete. Timing starts before `seek(t)` and ends when `capture(160)` returns the PNG. Decoding and checking the image are outside the timed region.

| Local H.264 input | Median | P95 | Matching RGBA checksums |
|---|---:|---:|---:|
| 320×180 MP4, 120 fps, no audio | 105.3 → 17.4 ms | 126.6 → 21.3 ms | 36/36 |
| 640×360 MKV, 24 fps, embedded ASS | 32.1 → 13.2 ms | 36.7 → 16.1 ms | 36/36 |

Use a 15-second MP4 (GOP 120, two B-frames) and the 12-second `test.mkv` from the [browser regression](../web.md) (GOP 48, silent AAC). Reopen the local Blob, seek to 2.25 seconds while paused and wait for indexing to finish. Seek to 10.125, 6.25, 8.5, 11.625, 9.75 and 7.25 seconds and capture immediately after each seek. Alternate the order of the builds over six rounds and compare checksums of the complete RGBA images at each position. This excludes HTTP Range and the initial index build.

## Individual timings

Apple M5 Pro, macOS 27.3.1, Rust 1.92, release builds. Each row reports medians from alternating intermediate builds before and after the individual change. The measurements do not add up to a playback frame time.

| Workload | Pairs | Before | After |
|---|---:|---:|---:|
| Random 4 KiB read, warm 16 MiB local file | 12 | 11.61 µs | 0.67 µs |
| One of 512 random lookups in a 50,000-cue subtitle index | 16 | 166.88 µs | 0.26 µs |
| Stereo queue, write and read 480 silent frames | 14 | 1.74 µs | 0.25 µs |
| Import 50,000 JSON comments | 16 | 35.94 ms | 11.72 ms |
| Import 50,000 XML comments | 16 | 24.81 ms | 14.26 ms |
| Metal, 1080p static bitmap subtitle composition through completion | 12 | 400.60 µs | 278.42 µs |
| wgpu, 4K HDR to SDR, fixed peak and a different frame each draw | 10 | 0.947 ms | 0.638 ms |
| wgpu, 4K, 3,360 glyphs arranged vertically downwards | 8 | 12.94 ms | 1.56 ms |

The HDR case compares caching policy and the optional lookup table under continuous drawing. It excludes decoding, upload and display. Vertical text timing includes submission, drawing and waiting for GPU completion. For oblique text the median fell from 2.83 ms to 1.66 ms while P95 rose from 3.22 ms to 3.54 ms. Tail latency still varied.

## Reproduction

Prepare native dependencies following the [rendering guide](../rendering.md). Alternate the corresponding tests on the same device. Audio tests require an output route. Benchmarks and device tests are ignored by default.

```sh
cargo test --locked --workspace
cargo test --locked -p erika --features wgpu,libass --lib presenter::audio_tests -- --ignored --nocapture --test-threads=1
for case in bench_avio_reads bench_subtitle_index_queries bench_mobile_spsc_callbacks \
  bench_danmaku_import bench_bitmap_subtitle_metal bench_hdr_4k bench_danmaku_rotated
do
  cargo test --locked --release -p erika --features wgpu,libass --lib "$case" -- --ignored --nocapture --test-threads=1
done
```

See the [browser guide](../web.md) for Chrome, Firefox and WebKit versions and test procedures. The C header comparison covered macOS, 32-bit and 64-bit Android and Windows, and Linux x64. Existing signatures, struct layouts and enum values were unchanged. There is a new subtitle layout API. Consumers with exhaustive matches on Rust `OutputFallbackReason` or Dart `ErikaOutputFallbackReason` should handle the three new HDR fallback reasons.
