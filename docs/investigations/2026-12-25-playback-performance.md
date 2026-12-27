中文 | [English](2026-12-25-playback-performance.en.md) | [日本語](2026-12-25-playback-performance.ja.md)

# 2026-12-25 播放与渲染验证

本轮在 `cf04d787` 基础上分步优化。默认仍以音频为主时钟，宿主通过 presenter 控制播放。
原生端把 PCM 传递和设备时钟反馈移到按需启动的线程。画面暂时停止刷新时，已解码的声音能继续输出。

以下性能数据采集于变基到 `422de908` 之前。变基后保留了 `main` 的倍速播放和选轨更新，未纳入单独评审的 HLS 改动（#311）。

## 播放连续性与跳转

- 将 2.4 秒、48 kHz 的静音 PCM 交给播放器，待设备启动后暂停渲染调用 700 ms。此前 Android 模拟器和 Linux 虚拟机均出现 21,600 帧欠载，改动后 AAudio、PulseAudio 空输出及 macOS CoreAudio 的欠载均为 0。用带视频的文件重复测试也未出现欠载。
- 跳到 8 秒文件的 7.82 秒处。三个后端在结束前都完整读取了最后的 8,640 帧，2 倍速下为 4,320 帧。这里按设备读取的采样帧计数。
- Android 16 arm64 模拟器播放 1080p、24 fps、带 B 帧的 H.264。调用 `play` 返回至首次呈现的中位时间从 618 ms 降到 188.5 ms。两边均已修复 MediaCodec 的 H.264 起始码问题。按约 40 ms 间隔调用 `render_tick`，预热 5 帧后取 80 帧均值，再取 6 组交替运行的中位数，耗时从 21.04 ms 降到 9.28 ms。每 4 帧抽取一次中心像素，264 次都检测到初始值或后续变化。模拟器使用 SwiftShader，电视真机的 4K HDR 亮度、帧率和功耗仍需单独验证。

同一模拟器测试中，前后两个版本都出现过暂停指令返回后仍有已排队的视频帧到达。
另做 12 次暂停与恢复，每次暂停前故意停调渲染 155 至 177 ms。旧版 12 次、新版 5 次在首次暂停截图后
继续接收视频帧。两版每次等位置和队列稳定后，再连续取样 5 次，中心像素和接收帧数均保持不变。
模拟器计时受主机负载影响，以上采用最终一轮配对结果。

在 macOS 上用 Chrome 150.0.7871.187 比较同一 Worker 更换跳转逻辑前后的 WASM。
对带索引的文件，按所选视频轨向前查找关键帧。仅在启用内嵌字幕且索引尚未完整时提前 5 秒查找。
从调用 `seek(t)` 到 `capture(160)` 返回 PNG 为止计时，截图解码和校验在计时之外。

| 本地 H.264 输入 | 中位时间 | P95 | RGBA 校验值一致 |
|---|---:|---:|---:|
| 320×180 MP4，120 fps，无音轨 | 105.3 → 17.4 ms | 126.6 → 21.3 ms | 36/36 |
| 640×360 MKV，24 fps，内嵌 ASS | 32.1 → 13.2 ms | 36.7 → 16.1 ms | 36/36 |

使用 15 秒 MP4（GOP 120、2 个 B 帧）及[浏览器回归](../web.zh.md)的 12 秒 `test.mkv`（GOP 48、静音 AAC）。
每轮重新打开本地 Blob，暂停跳到 2.25 秒并等待字幕索引就绪。依次跳到 10.125、6.25、8.5、11.625、9.75、7.25 秒并立即截图。交替执行 6 轮，每次对照相同位置的完整 RGBA 数据校验值。结果不涵盖 HTTP Range 或首次建索引。

## 分项耗时

Apple M5 Pro、macOS 27.3.1、Rust 1.92，使用 release 构建。每一行对比单项改动前后的中间版本，交替执行后取中位数。各项耗时不能相加或直接折算为播放帧率。

| 项目 | 轮数 | 优化前 | 优化后 |
|---|---:|---:|---:|
| 本地 16 MiB 热缓存文件，随机读 4 KiB | 12 | 11.61 µs | 0.67 µs |
| 5 万条字幕，随机查询 512 次，单次索引查询 | 16 | 166.88 µs | 0.26 µs |
| 立体声队列，写入并读取 480 帧静音数据 | 14 | 1.74 µs | 0.25 µs |
| 5 万条 JSON 弹幕导入 | 16 | 35.94 ms | 11.72 ms |
| 5 万条 XML 弹幕导入 | 16 | 24.81 ms | 14.26 ms |
| Metal 1080p 静态位图字幕合成，含等待完成 | 12 | 400.60 µs | 278.42 µs |
| wgpu 4K HDR 转 SDR，固定峰值，按帧换图 | 10 | 0.947 ms | 0.638 ms |
| wgpu 4K，3,360 个竖排字形向下排列 | 8 | 12.94 ms | 1.56 ms |

HDR 项只比较持续绘制下的缓存策略与可选查找表，未计入解码、上传和显示。
竖排测试包含提交命令、绘制和等待 GPU 完成。改为斜排后中位时间从 2.83 ms 降至 1.66 ms，
P95 从 3.22 ms 升至 3.54 ms，长尾耗时仍有波动。

## 复测

按[渲染指南](../rendering.zh.md)准备原生依赖。在同一设备上交替运行对应测试。
音频测试需要可用的输出设备。微基准与设备测试默认跳过。

```sh
cargo test --locked --workspace
cargo test --locked -p erika --features wgpu,libass --lib presenter::audio_tests -- --ignored --nocapture --test-threads=1
for case in bench_avio_reads bench_subtitle_index_queries bench_mobile_spsc_callbacks \
  bench_danmaku_import bench_bitmap_subtitle_metal bench_hdr_4k bench_danmaku_rotated
do
  cargo test --locked --release -p erika --features wgpu,libass --lib "$case" -- --ignored --nocapture --test-threads=1
done
```

[浏览器指南](../web.zh.md)列出 Chrome、Firefox 和 WebKit 版本及测试方法。
对比 macOS、Android 32/64 位、Windows 32/64 位和 Linux x64 的 C 头文件，已有函数签名、结构布局和枚举值保持一致。新增字幕布局接口。Rust 宿主如果穷举 `OutputFallbackReason`，或 Dart 宿主穷举 `ErikaOutputFallbackReason`，需要处理新增的 3 种 HDR 回退原因。
