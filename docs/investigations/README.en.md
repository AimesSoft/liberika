[中文](README.md) | English | [日本語](README.ja.md)

# Investigations and validation records

Read each record in the context of its date, commit and devices. Current integration guidance is in the [documentation index](../README.en.md). Links below identify the language of each original record. Raw logs, screenshots and captured data are not kept in the repository; records keep conclusions, key figures and reproduction steps. Log and screenshot file names mentioned in a record refer to the original evidence, which stays with whoever ran the investigation.

| Record | Scope |
|---|---|
| [2026-12-25 · Playback and rendering validation](2026-12-25-playback-performance.en.md) | Audio continuity, first presentation on Android, browser seeking and rendering timings |
| [#197 headless subtitle export (Chinese)](issue-197-headless-subtitles-2026-11-16/README.md) | 2026-11-16, Apple Metal: real 1080p ASS playback to 640×360 native textures; main/fixed comparison, pixel checks and overlay calls |
| [#205 HTTP cancellation and repeated seeks (Chinese)](issue-205-http-seek-2026-11-16/README.md) | 2026-11-16, macOS / Windows: real HTTP Range, 12 in-flight cancellations, baseline failure and natural EOF after the fix |
| [Issue #213: Rust consumer and Windows host validation](issue-213-rust-consumer-2026-11-16/README.md) | 2026-11-16; explicit HAL patch, Linux compile/link, and Windows xtask/C API/native checks |
| [Vulkan packed fp16 spatial head (Chinese)](sr-gpu-head-2026-11-03/README.md) | 2026-11-03; RTX 5060 Ti, layout/precision analysis and approximately 7–8% network GPU-time reduction |
| [PR #150–#159: goals, trade-offs and runtime validation](pr-150-159/review.en.md) · [中文](pr-150-159/review.zh.md) · [日本語](pr-150-159/review.ja.md) | Investigation on 2026-10-05, OHOS follow-up on 10-08 and main-branch integration on 10-13; HTTP, media detection, timestamps, audio, GPU and lifecycle |
| [Main-branch integration and runtime validation](pr-150-159/merge-validation.en.md) · [中文](pr-150-159/merge-validation.zh.md) · [日本語](pr-150-159/merge-validation.ja.md) | 2026-10-13, PR #164 integration and live checks on Windows, Linux and OHOS |
| [OHOS emulator runtime record](pr-150-159/ohos-runtime.en.md) · [中文](pr-150-159/ohos-runtime.zh.md) · [日本語](pr-150-159/ohos-runtime.ja.md) | 2026-10-08, full Rust runtime, NAPI bridge and emulator |
| [Apple validation handoff](pr-150-159/apple-handoff.en.md) · [中文](pr-150-159/apple-handoff.zh.md) · [日本語](pr-150-159/apple-handoff.ja.md) | Apple validation scope and remaining work for PR #154, #155 and #157 |
| [Reproducing native checks](pr-150-159/scripts/README.md) · [中文](pr-150-159/scripts/README.zh.md) · [日本語](pr-150-159/scripts/README.ja.md) | Scripts and evidence for Windows, Linux, OHOS and Apple checks |
| [Doctor-X audio investigation](doctorx-audio-2026-10-26.en.md) · [中文](doctorx-audio-2026-10-26.zh.md) · [日本語](doctorx-audio-2026-10-26.ja.md) | 2026-10-26, intermittent audio distortion on macOS |
| [v0.1.8 API alignment](v0.1.8-api-alignment.en.md) · [中文](v0.1.8-api-alignment.md) · [日本語](v0.1.8-api-alignment.ja.md) | Bindings, ABI and SDK differences at 0.1.8 |
| [Windows native HDR and texture compatibility](pr129-native-hdr-compatibility.en.md) · [中文](pr129-native-hdr-compatibility.zh.md) · [日本語](pr129-native-hdr-compatibility.ja.md) | Platform paths and experiments for PR #129 |
| [HTTP resource lifecycle](issue-125-verification.en.md) · [中文](issue-125-verification.zh.md) · [日本語](issue-125-verification.ja.md) | 2026-09-28, cancellation, replay and closure for issue #125 |
| [iOS danmaku presentation timing](ios-dfm-frame-pacing.md) · [中文](ios-dfm-frame-pacing.zh.md) · [日本語](ios-dfm-frame-pacing.ja.md) | Display-target sampling and mailbox design for PR #146 |
| [Linux validation: English](linux-validation.en.md) · [中文](linux-validation.zh.md) · [日本語](linux-validation.ja.md) | 2026-09-29, WSLg, GPU, Flutter and C ABI |
