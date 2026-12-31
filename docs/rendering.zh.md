# 视频输出、色调映射与字幕位置

[English](rendering.md) · [日本語](rendering.ja.md)

## 选择 Android 输出

Android 默认输出 SDR。`Auto` 会根据当前视频和实际承载播放窗口的显示器选择信号。

| 请求模式 | 不透明视频使用的 Flutter 视图 | 输出 |
| --- | --- | --- |
| `Sdr` | `TextureView` | SDR，HDR 片源经过色调映射 |
| `Auto` | 直接合成的 `SurfaceView` | SDR 片源输出 SDR，HDR 片源尝试 10 位 BT.2020/PQ |
| `ExtendedLinear` | 直接合成的 `SurfaceView` | FP16 线性 scRGB，BT.709 原色，1.0 对应 80 尼特 |

Flutter 创建 `ErikaPlayer` 时传入 `outputMode: ErikaOutputMode.auto`。
原生宿主选用 `ErikaPresenterOutputMode_Auto`，通过
`erika_presenter_attach_wgpu_surface_with_output_capabilities` 绑定表面。
沿用的 `extended_linear` 字段表示显示器是否满足当前模式的信号要求。
在 `Auto` 下，只有显示器支持 HDR 且用户允许的类型包含 `HDR_TYPE_HDR10` 时才设为真。
直接合成表面才设置 `direct_composition`。切换显示器时重新检查，能力变化时重新绑定。
scRGB 的亮度余量设置只用于 `ExtendedLinear`。

HDR10 需要 Android API 28 及以上、不透明视频，以及表面支持 10 位 Vulkan 格式
`A2B10G10R10_UNORM_PACK32`。Android 15 会将它与 `HDR10_ST2084_EXT` 一起列出。
Android 12 至 14 的 loader 不列出这个色彩空间，因此内核也接受它与 `SRGB_NONLINEAR` 的组合。
两种情况下，交换链都使用 `HDR10_ST2084_EXT` 创建。通过 Rust 依赖引入 Erika
的项目还需在自己的根清单中声明[仓库的 wgpu-hal 补丁](../Cargo.toml)。
每次配置和调整尺寸后，内核都会读取窗口的 `ADATASPACE_BT2020_PQ`。
字幕和弹幕在线性光空间合成，再进行 PQ 编码。内核通过 `VK_EXT_hdr_metadata`
提交静态母版与内容亮度元数据，设备未提供该扩展时直接写入 `ANativeWindow`。截图保持 SDR。

用 `erika_presenter_get_output_status` 或对应的 JSON 状态核对实际输出。
HDR10 生效时，编码为 `Hdr10Pq`（3），格式为 `TenBitUnorm`（1），
dataspace 为 `0x09C60000`，`extendedLinearActive = false`。对比两次快照，确认 HDR10 帧计数增长。
协商失败时回退 SDR。若 HDR 配置或 dataspace 校验失败，内核会等到重新绑定表面后再尝试。
若 SDR 配置也失败，内核会返回错误并停止从无效的交换链获取图像。

| 新增回退码 | 含义 |
| --- | --- |
| 9 | 当前表面不提供所需的 HDR10 格式与色彩空间组合 |
| 10 | 无法验证 BT.2020/PQ dataspace |
| 11 | 打包透明通道需要透明表面 |

请在 HDR10 显示器上依次播放 SDR、PQ、SDR，再播放 HLG。旋转屏幕、恢复播放和切换显示器后重复检查，
观察字幕亮度、截图颜色和多个 SDR/HDR 播放器之间是否相互影响。模拟器上的协商与着色器读回只能验证信号链路，实际亮度需要在真机上确认。

## GPU 工作量与诊断

- Android 的 AHardwareBuffer 和 OpenHarmony 的 OH_NativeBuffer 共用 Vulkan YCbCr 转换管线。
  尺寸、格式、管线一致时，同一队列可以复用私有 RGB 目标。内核保留解码图像的持有者，直到 GPU 完成操作。
- Metal、D3D11 和 wgpu 可复用上一次 HDR 转 SDR 后的纯视频图像。预热后，如果最近 16 次呈现中复用同一上传帧的次数不足两次，
  就省去额外的缓存图像。MAIN 后处理已有的纯视频输入仍可复用。对比两次快照中的
  `hdr.tonemapPasses` 和 `hdr.tonemapCacheHits` 了解效果。字幕、弹幕和后处理仍逐次更新。
- 原生 wgpu 为 PQ/HLG 转 SDR 提供 65³ 的 RGBA32F 查找表，占 4,394,000 字节。
  自动模式按视频实际显示面积判断，达到 3,686,400 像素时启用，黑边不计入面积。
  设备需支持计算着色器以及可采样、可写的 3D 纹理。GL 和 CPU 适配器逐像素计算。
  色调曲线变化时重建表，感知色域映射独立执行。
- 在创建渲染器之前或编译时设置 `ERIKA_WGPU_TONEMAP_LUT`，运行时值优先。
  `0`、`off`、`false` 禁用查找表，`1`、`on`、`true` 在支持的设备上取消面积限制，
  其他值使用自动策略。诊断事件 `video_tonemap_lut` 会记录启用情况，以及资源分配或管线创建失败后的回退。

## 软件帧、读回和字幕

- 原生 wgpu 上传时直接借用紧密排列的 NV12、P010 平面。带行填充时只复制有效像素，
  分离的 U、V 在可复用的内存中交错排列。YUV420P10LE 保留全部 10 位精度。
  Linux 可通过保留的解码帧在切换显示器后恢复暂停的画面。
- Metal、D3D11 和原生 wgpu 将支持的高位深输入（包括 4:2:2 和 4:4:4）转为 P010。
  输出使用 4:2:0 色度，超过 10 位的输入降至 10 位。无法转为 10 位的格式回退到 NV12。
  RGB 转换使用与视频着色器一致的矩阵和范围。每个渲染器最多使用四个线程转换大尺寸软件帧。
- 对于没有 Dolby Vision L1 的 PQ 视频，presenter 直接采样支持的 8 位或 10 位亮度平面，
  按帧的色彩范围限制码值，每帧仅将平滑后的平均值转换为尼特。
- 渲染器轮换使用三对 GPU 纹理。在硬件 GPU 上，连续上传且对齐后的帧大小为 1–32 MiB 时，
  可复用一个映射缓冲区。软件渲染或缓冲区仍在使用时，通过队列写入。
  尺寸或格式变化、清空画面、切回原生硬件帧导入时，释放旧的上传资源。
- 对于不透明的 NV12 或已转换的 RGB，若 SDR 输入输出的原色与参考白一致，且黑电平为零，
  专用着色器可合并两次传递函数运算。HDR、Dolby Vision 重塑、P010、打包透明通道、
  超分和色域转换继续使用完整着色器。专用管线创建失败时也会回退。
- Linux Flutter 在同一表面上复用 RGBA 目标和读回缓冲区。C 接口直接将有效像素写入调用方的内存。
  目标空间不足时仍会消费该帧，单独截图则保留待领取的帧。
  [Linux 验证流程](linux.zh.md)覆盖缩放、跳转和表面切换。
- 播放器按播放时钟判断字幕可见性。纯文本在多条字幕之间复用 libass 轨道与字体，
  没有结束时间的字幕无需每帧重建脚本。带时间效果的 ASS 仍随时钟更新。
  Metal 和 D3D11 各自在 32 MiB 预算内缓存最多 64 个 RGBA 平面，变化频繁或超出预算的图片仍可直接绘制。
  原生 wgpu 批量绘制遮罩，字幕缓存预算独立为 32 MiB。

## 复现性能测试

请在空闲机器上用发布构建逐项运行，记录设备、后端、分辨率、中位数和第 95 百分位数。
测试使用合成帧，均不计入解封装、解码和显示同步。

| 测试筛选词 | 计时范围 |
| --- | --- |
| `bench_software_upload` | 四种 4K 格式的 CPU 上传耗时和等待 GPU 完成后的总耗时 |
| `bench_software_conversion` | 六种 4K YUV 和 RGB 格式从位深转换到 GPU 上传完成的耗时 |
| `bench_luma_sampling` | 四种 4K PQ 亮度平面的 CPU 采样耗时 |
| `bench_streaming_upload` | 连续上传并绘制 NV12 和 P010，每批十帧，对比是否复用缓冲区 |
| `bench_sdr_delivery` | 原尺寸 NV12 上传、绘制、读回与复制，在 1080p 和 4K 下交替使用两种 SDR 着色器 |
| `bench_flutter_readback` | 将固定 16×9 输入放大到 1080p、4K，读回并复制给调用方 |
| `bench_hdr_4k` | 具备计算能力的 GPU 上交替执行逐像素计算与查表的 PQ 转 SDR，等待队列完成 |
| `bench_subtitle_composition` | 1080p 视频叠加静止、移动或重绘的遮罩，等待队列完成 |
| `bench_subtitle_raster` | libass 处理固定、有起点无终点和连续变化文本的 CPU 耗时 |
| `bench_bitmap_subtitle` | 播放器处理位图的 CPU 耗时，macOS 还测量 1920×224 位图的 Metal 合成耗时 |

```sh
benchmark=bench_streaming_upload
cargo test --locked --release -p erika --features wgpu,libass --lib "$benchmark" -- --ignored --nocapture --test-threads=1
```

## 字幕坐标

默认的 `Picture` 以等比缩放后的视频画面为基准。切换到 `Output` 后，底部对齐的字幕可以使用下方黑边。
这会改变整条字幕轨道的坐标系，包括有固定位置的 ASS 标牌，具体位置仍由字幕排版决定。
视频缩放和弹幕位置保持不变。原生播放、presenter 截图和纹理导出共用此设置。

| 宿主 | 使用完整输出区域 |
| --- | --- |
| Rust | `presenter.set_subtitle_layout(SubtitleLayout::Output)?` |
| C | `erika_presenter_set_subtitle_layout(presenter, ErikaSubtitleLayout_Output)` |
| Presenter JSON | `setSubtitleLayout`，参数为 `{"layout":1}` |
| Flutter | `await player.setSubtitleLayout(ErikaSubtitleLayout.output)` |
| ArkTS | `player.setSubtitleLayout(ErikaSubtitleLayout.Output)` |
| Web | `await player.setSubtitleLayout("output")` 或 `await player.configureSubtitles({layout: "output"})` |

恢复默认值时使用 `Picture`（0）、Dart 的 `picture` 或 JavaScript 的 `"picture"`。
如果运行库缺少此命令，Flutter 方法会返回 `false`。
