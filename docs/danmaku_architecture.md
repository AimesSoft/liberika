# liberika 弹幕子系统架构

[中文](danmaku_architecture.md) | [English](danmaku_architecture.en.md) | [日本語](danmaku_architecture.ja.md)

本文记录当前 liberika 弹幕子系统的实际架构、它和 NipaPlay DFM+ 弹幕系统的对应关系，以及后续应替换/保持的边界。核心结论是：liberika 也应该把自己视为一个 NipaPlay 弹幕系统的原生化承载者。弹幕系统的输入仍然是弹幕文件和用户配置，布局内核应尽量保持 DFM+ 的输入输出语义，最终输出随视频帧一起进入 liberika 原生 renderer。

## 当前目标

liberika 的弹幕不是外部 UI 层，也不是单独跑的显示系统。它是播放核心的一部分：播放器给出当前视频帧和同一时刻的 media time，弹幕布局只使用这个 media time 查询当前应显示的弹幕，renderer 在同一个 render tick 中合成视频、字幕和弹幕。

从抽象上看，目标链路是：

```text
Danmaku file / JSON / XML / user config
  -> DanmakuSession / track manager
  -> active DanmakuTimeline
  -> DFM+ layout core
  -> per-media-time positioned danmaku
  -> Erika render plan
  -> Metal / WGPU native danmaku pass
```

这条链路里，DFM+ 的职责是布局和过滤；liberika 的职责是输入会话、时钟、生命周期、C ABI、字体/字形资源和原生 GPU 合成。二者的边界不能混掉：liberika 不应该重新发明一套“像 DFM 的算法”，而应该让 DFM+ 输入输出语义在 liberika 内核里成立。

## NipaPlay 弹幕系统的抽象结构

NipaPlay 的弹幕系统本质上分成四层。

第一层是输入规范化。弹幕可能来自弹弹 play、本地 JSON、本地 B 站 XML、手动匹配的弹幕轨道或缓存；Flutter 侧把它们整理成统一的 map 列表。每条弹幕抽象上至少包含出现时间、文本、类型、颜色、自发弹幕标记等字段，用户设置则包含字号、显示区域、滚动时长、密度、最大行数、合并重复、屏蔽词、描边、阴影、字体等。

第二层是 DFM+ 准备阶段。NipaPlay 的 `DfmPlusLayoutBridge.configure` 会在弹幕列表、窗口尺寸、字号或配置变化时调用 Rust `dfm_plus_prepare_layout_full`。这个阶段把整条弹幕轨道和用户设置交给 DFM+，DFM+ 完成测量、过滤、重复合并、轨道分配和碰撞避让，输出一个 prepared layout。prepared layout 不代表当前帧；它代表“这条弹幕轨道在当前 viewport/config 下的稳定布局结果”。

第三层是逐帧查询。播放时只把当前播放时间交给 prepared layout 查询当前帧应该显示哪些弹幕。NipaPlay 在 Dart 侧做了同步计算，逻辑等价于 Rust 的 `build_dfm_plus_frame`：用时间二分找可见窗口，再根据 elapsed 计算滚动弹幕的 x，固定弹幕则使用准备阶段算好的居中 x 和 y。

第四层是呈现。NipaPlay 当前用自己的 Flutter/Texture 路径把 positioned danmaku 画出来；这部分不是 DFM+ 布局内核。liberika 要替换的是这一层的呈现方式：保留 DFM+ 的布局输入输出，把 positioned danmaku 转成 liberika 的 glyph atlas / quad instances，然后在 Metal/WGPU 的视频渲染管线里合成。

## NipaPlay DFM+ 内核的输入输出

NipaPlay DFM+ Rust API 的关键文件是 `NipaPlay-Reload/rust/src/api/dfm_plus.rs`。它暴露的抽象是 prepare + frame query。

prepare 输入是一批已规范化的弹幕 item，加上 viewport 和用户配置。item 的核心字段是：`time_seconds`、`text`、`type_code`、`color_argb`、`is_me`，以及用于碰撞一致性的 `paint_width` / `paint_height`。配置的核心字段是：`width`、`height`、`font_size`、`display_area`、`scroll_duration_seconds`、`allow_stacking`、`merge_danmaku`、`max_quantity`、`max_lines_per_type`、`track_gap_ratio`、`outline_width`、`block_words`。

prepare 输出是 prepared layout。它保存 viewport、滚动/固定弹幕时长、排序后的 prepared items、item_times 和轨道统计。prepared item 保存文本、时间、类型、颜色、是否自发、字号倍率、合并计数、y_position、宽度、scroll_speed、duration、是否滚动、固定弹幕 centered_x 等。这个输出是后续逐帧查询的状态来源。

frame query 输入只有 prepared layout handle 和 `current_time_seconds`。输出是当前帧的 positioned items：每个 item 只包含 `item_index`、`x`、`y`、`offstage_x`。文字、颜色、类型等样式不在 frame item 里重复携带，而是通过 `item_index` 回查 prepared item。

这个输入输出模型很重要：DFM+ 的完整能力来自 prepare 阶段统一处理整条轨道，而不是每帧临时决定一条弹幕的位置。liberika 后续要保持这个模型，只是把 handle store 改成 liberika 内部对象生命周期，把输出从 Dart positioned item 改成 liberika render plan。

## liberika 当前弹幕链路

liberika 当前已经有一条原生弹幕链路，主要在这些文件里：

- `crates/erika/src/danmaku.rs` 定义数据模型、字形栅格化和渲染计划。
- `danmaku/timeline.rs` 管理轨道和时间轴，`danmaku/timeline/window.rs` 选出播放或截图所需的条目。
- `presenter/danmaku_planner.rs` 在后台合并窗口并准备布局。
- `crates/erika/src/danmaku/dfm.rs`：liberika 对 NipaPlay DFM+ prepare/frame-query 合约的 adapter。
- `crates/erika/src/danmaku/dfm_core/*`：从 NipaPlay DFM+ 迁入的 model、retainer、filters、measure、factory、timer、types。
- `crates/erika/src/presenter.rs`：把播放器 media time、generation、viewport 和弹幕 engine 接起来。
- `crates/erika/src/core.rs`：`RenderFrameContext` 把视频帧、字幕 overlay、弹幕 render plan 收敛成同一次 renderer 调用的输入。
- `crates/erika/src/renderer/metal/*` 和 `crates/erika/src/renderer/wgpu.rs`：执行原生弹幕 pass。
- `crates/erika_capi/include/erika.h` / `crates/erika_capi/src/lib.rs`：C ABI 暴露加载弹幕、清空、启用、配置和屏蔽词接口。
- `packages/erika_flutter/lib/src/erika_player.dart` 和 `packages/erika_flutter/macos/Classes/ErikaFlutterPlugin.swift`：Flutter wrapper 只调用 liberika C API。

当前实际数据流如下：

```mermaid
flowchart LR
  A["JSON / JSONL / Bilibili XML"] --> B["DanmakuTimeline per track"]
  B --> C["DanmakuSession tracks + offsets + enable state"]
  C --> D["DanmakuLayoutSource"]
  D --> W["layout_window"]
  W --> E["DfmLayoutEngine"]
  E --> F["dfm.rs adapter"]
  F --> G["dfm_core retainer + filters"]
  G --> H["DfmPreparedLayout"]
  H --> I["DanmakuFrameLayout for host queries"]
  H --> M["DanmakuPresentation for playback"]
  M --> J["DanmakuRenderPlan glyph atlas + instances"]
  J --> K["RenderFrameContext"]
  K --> L["Metal / wgpu / D3D11 video + subtitle + danmaku composition"]
```

这里 `dfm_core` 已经不是从零写的 liberika 算法，而是带 MIT attribution 的 NipaPlay DFM+ core 迁入版本。当前仍需要注意的是：`DanmakuSession` 是 liberika 的输入会话层，它负责多弹幕轨、按轨启用、按轨偏移、全局偏移和旧单轨 API 的兼容；`dfm.rs` 是 liberika adapter，它把 active timeline 和 `DanmakuLayoutConfig` 映射成 DFM+ prepare request，再把 DFM+ prepared/frame output 映射回 liberika 的 `DanmakuFrameLayout`。

### 导入与 mode 7 高级弹幕

`danmaku/timeline/json.rs` 按条读取 JSON 数组或 JSONL。根对象里有多个数组时，优先级依次为 `comments`、`danmaku`、`items`。`timeline/xml.rs` 按事件读取 XML，支持片段、CDATA、数字字符引用和预定义实体。插件可直接转换已解析的评论。C 接口只在调用期间借用 UTF-8 输入，返回后的时间轴持有自己的文本。

Bilibili mode 7 的 `<d>` 内容是数组。JSON 轨道的 `type` 可写为 `7`，`content` 可直接传数组，也可传数组的 JSON 字符串。5 项格式保持原位，旧版 7 项格式用最后两项指定终点。纯文本 mode 7 仅在 XML 中转为顶部弹幕。跳过代码弹幕和 BAS（8、9）。

```xml
<d p="0,7,25,16777215,1291190667,0,x,7">[10,20,"1-0.5",4,"A/nB",90,0,20,30,3000,500,true,"",1,"M120,50L220,50L220,250"]</d>
```

在 545×388 的原始视口中，第一行和第二行绕左上角顺时针旋转 90°。文字在 (120, 50) 停留 500 ms，随后用 3 秒沿折线匀速移动，1.5 秒时到达拐点 (220, 50)，3.5 秒时到达 (220, 250)。透明度在完整的 4 秒内从 1 降至 0.5，恰好 4 秒时弹幕消失。

- `DanmakuTimeline::from_bilibili_xml` 保留完整动画。`parse_bilibili_xml` 返回的 `DanmakuItem` 列表仅保留 `special` 的基本字段。`special_motion(i)` 按时间轴内的行号查询附加信息，重复 ID、相同时间戳、过滤和多轨合并都不会混淆动画。
- `mode7.rs` 将显示期限制在 0.1 至 60 秒，区间为 `[开始,结束)`。从零开始计数，数组第 9、10 项分别是移动时长和延迟（毫秒），第 13 项为 0 时直线采用二次缓出。第 14 项可指定绝对 `M/L` 折线。布局时按屏幕距离分配时间，跳转时二分查找当前线段。无效的可选路径回退到端点连线。
- 端点或路径的全部坐标在 `[0,1]` 内时使用相对坐标，否则按发送日期映射历史播放器的像素。2013 年 11 月 10 日前使用 545×388，之后使用 862×568。高级弹幕不占碰撞轨道。
- `rotation.rs` 在图集生成前旋转字形轮廓和彩色表情，角度精度为 0.01°。支持 `/n` 和换行符，空行保留间距。Y 轴透视、按条指定字体和描边开关尚未实现。

## 当前 DFM+ 替换边界

应该替换成“尽量原封不动 DFM+ 内核”的部分，是 `crates/erika/src/danmaku/dfm.rs` 加 `crates/erika/src/danmaku/dfm_core/*` 这一段计算层。

这一段的输入应保持 NipaPlay DFM+ 的抽象：规范化弹幕 item、viewport、字体测量结果、用户配置。liberika 可以用自己的 Rust 类型承载这些字段，但字段语义要对齐 NipaPlay：时间、文本、type_code、颜色、is_me、paint_width/paint_height、display_area、scroll_duration、allow_stacking、merge、max_quantity、max_lines、track_gap、outline、block_words 等都应进入 DFM+ prepare。

`DanmakuSession` 记录各轨道的启用状态和偏移。修改轨道时，播放器把启用轨道的只读视图交给后台。后台在原始时间轴上二分查找，只合并当前窗口所需的条目。全局延迟只影响导入的弹幕，观众发送的弹幕仍按视频时间定位。显式调用 `active_timeline()` 可获取整条合并时间轴。

这一段的输出也应保持 NipaPlay DFM+ 的抽象：prepared layout 保存稳定布局结果；frame query 只根据 media time 输出当前 visible items 的 index 和位置。liberika 之后再把 item_index 对应的文本、颜色、字号、描边等样式转换成 `DanmakuFrameLayout` 和 `DanmakuRenderPlan`。

也就是说，liberika 允许改变的是外壳和最终绘制方式，不允许改变 DFM+ 内核的行为语义。C ABI 暴露给播放器/Flutter 的也应该覆盖 NipaPlay 弹幕系统的输入面：弹幕文件、弹幕 JSON/JSONL/XML、显示区域、字号、滚动时长、密度、最大行数、重复合并、屏蔽词、描边/阴影、启用状态、弹幕轨切换等。

## liberika 当前公开 API

Rust presenter 当前已经支持弹幕 session 输入面：加载/替换默认弹幕、追加多条弹幕轨、删除弹幕轨、按轨启用/禁用、按轨 offset、全局 offset、清空、启用和配置弹幕。旧的 `load_danmaku_file` / `load_danmaku_json` 仍然保留，它们语义是“替换默认弹幕轨”，用于兼容早期单轨调用。

C ABI 当前有这些入口：

```c
ErikaStatus erika_presenter_load_danmaku_file(ErikaPresenterHandle *handle, const char *uri);
ErikaStatus erika_presenter_load_danmaku_json(ErikaPresenterHandle *handle, const char *json);
ErikaStatus erika_presenter_add_danmaku_track_file(ErikaPresenterHandle *handle, const char *uri, const char *name, int64_t offset_micros, uint64_t *out_track_id);
ErikaStatus erika_presenter_add_danmaku_track_json(ErikaPresenterHandle *handle, const char *json, const char *name, int64_t offset_micros, uint64_t *out_track_id);
ErikaStatus erika_presenter_remove_danmaku_track(ErikaPresenterHandle *handle, uint64_t track_id);
ErikaStatus erika_presenter_set_danmaku_track_enabled(ErikaPresenterHandle *handle, uint64_t track_id, bool enabled);
ErikaStatus erika_presenter_set_danmaku_track_offset(ErikaPresenterHandle *handle, uint64_t track_id, int64_t offset_micros);
ErikaStatus erika_presenter_set_danmaku_global_offset(ErikaPresenterHandle *handle, int64_t offset_micros);
ErikaStatus erika_presenter_danmaku_tracks(ErikaPresenterHandle *handle, ErikaDanmakuTrackInfo *out_tracks, uintptr_t capacity, uintptr_t *out_len);
ErikaStatus erika_presenter_clear_danmaku(ErikaPresenterHandle *handle);
ErikaStatus erika_presenter_set_danmaku_enabled(ErikaPresenterHandle *handle, bool enabled);
ErikaStatus erika_presenter_set_danmaku_config(ErikaPresenterHandle *handle, ErikaDanmakuConfig config);
ErikaStatus erika_presenter_set_danmaku_font(ErikaPresenterHandle *handle, const char *family, const char *file_path);
ErikaStatus erika_presenter_set_danmaku_block_words_json(ErikaPresenterHandle *handle, const char *json);
```

`ErikaDanmakuConfig` 当前包含 enabled、font_size、opacity、display_area、scroll_duration_seconds、scroll_speed_factor、track_gap_ratio、outline_width、shadow_offset、shadow_style、merge_duplicates、allow_stacking、allow_scroll_overwrite、max_quantity、max_lines_per_mode、block_top、block_bottom、block_scroll。字符串型字体输入通过独立 `erika_presenter_set_danmaku_font` 传入，避免把临时字符串指针塞进 config struct。

Flutter wrapper 已经对应暴露 `addDanmakuTrackFile`、`addDanmakuTrackJson`、`removeDanmakuTrack`、`setDanmakuTrackEnabled`、`setDanmakuTrackOffset`、`setDanmakuGlobalOffset`、`danmakuTracks`，以及旧的 `loadDanmakuFile` / `loadDanmakuJson` / `clearDanmaku` / `setDanmakuConfig`。`setDanmakuConfig` 现在也能传 `customFontFamily`、`customFontFilePath` 和 DFM+ texture path 语义的 `shadowStyle`。也就是说，播放器侧现在可以按 NipaPlay 式“弹幕文件 + 用户配置 + 轨道控制”把输入推给 liberika，输出则继续跟随视频帧进入原生视图。

这已经补上了最关键的弹幕轨输入处理层和 DFM+ 字体/阴影输入。剩余需要继续对齐的是：远端弹幕源/缓存源的稳定 C ABI、更加结构化的屏蔽规则输入、配置持久化边界、NipaPlay 多内核选择抽象，以及 DFM+ adapter 中少数仍未完全透传的行为开关。

### 由宿主绘制弹幕

Rust 宿主可调用 `PresenterRuntime::set_danmaku_composited(false)`，自行在屏幕或导出的纹理上绘制弹幕。继续调用 `render_tick` 或导出视频帧来推进播放、排版和字形准备。C ABI 和 Flutter 仍默认由引擎合成。

在 presenter 线程上，每次 tick 或修改配置后调用 `danmaku_prepared()`，把最新的 `(Arc<DfmPreparedLayout>, generation)` 交给绘制线程。返回 `None`、跳转或切换轨道时丢弃旧窗口。旧快照不会随透明度等设置变化而更新，即使 generation 相同也要接收新快照。

每次屏幕刷新时，用当前播放时间调用 `window.frame_layout(media_time, generation)`。弹幕坐标以整个 `DanmakuFrameLayout::viewport` 为准，包括黑边区域。在 presenter 线程绘制的宿主也可直接调用 `danmaku_frame_layout(media_time)`。

`set_danmaku_enabled(false)` 会隐藏弹幕并停止规划。弹幕开启时，即使宿主接管屏幕绘制，`capture_frame_rgba_with_danmaku` 仍包含弹幕，普通 `capture_frame_rgba` 始终不含弹幕。

## 时间同步契约

弹幕时间同步由 liberika 播放核心负责，不由弹幕系统自己跑计时器。

`PlayerVideoFrame` 带有 `pts`、`media_time` 和 `generation`。presenter 在 `pump_video` 上传视频帧后，用 `frame.pts.unwrap_or(frame.media_time)` 作为当前弹幕查询时间。之后 `update_overlay` 用同一个 pts 生成字幕 overlay 和 danmaku render plan。最终 renderer 收到 `RenderFrameContext { media_time, generation, overlay, danmaku }`。

renderer 会 gate 掉不匹配的弹幕 plan。Metal 和 WGPU 都要求 plan 的 `generation` 等于 context generation，并且 viewport 与当前输出尺寸一致；media_time 匹配由 presenter 的窗口化 plan 负责——每个 plan 带 `[window_start, window_end]`，播放时间离开窗口后旧 plan 不再进入渲染，renderer 不需要再核对时间。这样 seek、stop、close、弹幕轨切换或配置变化后，旧 generation 或旧窗口的弹幕 plan 不会继续进入渲染。

这个契约的含义是：弹幕位置不是“暂停时不动”这么简单，而是任何时刻都由视频 media timeline 决定。播放位置连续推进时，滚动弹幕随 media time 流式变化；pause 时 media time 不变，所以弹幕位置不变；seek 后 media time 跳到新位置，prepared layout 根据新时间直接查询对应弹幕，旧 plan 因 generation 不匹配被丢弃。

### 播放窗口与绘制复用

`DanmakuTimeline` 的副本和连续窗口共享已排序的弹幕。向窗口追加内容时只复制窗口里的条目。原生播放、截图和浏览器都用 `layout_window` 选择回看范围，至少覆盖滚动弹幕和固定弹幕的显示时长。单独的索引会补入更早开始且仍在播放的 mode 7 动画。过滤、合并后再测量文本，计数后缀也参与居中、避让和速度计算。

排版编号按全量合并时的轨道顺序和轨内位置计算，负延迟移到零之前的条目不占编号。相同时间的条目保留原顺序。浏览器在挂载时分配编号，追加内容不会改动已有编号。文件中的超大或重复 ID 不会合并绘制组。

原生排版线程只保留最近的待处理请求和一个已完成窗口。配置和已加载的字体一起交接，单独切换内存字体也会刷新图集。显示线程检查代次、视口和时间后，才会把当前颜色和透明度应用到新窗口。

`DfmPreparedLayout` 固定已完成的文字遮罩和彩色表情图集。`danmaku/presentation.rs` 中的 `DanmakuPresentation` 按窗口内的条目索引匹配绘制顺序。同一窗口、时间、代次、字号比例和视口可以直接复用上次的渲染计划。滚动弹幕按绝对媒体时间更新横坐标，固定弹幕保持原位。高级弹幕在原位置更新自己的字形和透明度。只有条目变化或在完全透明和可见之间切换时，才从变化处重建剩余部分。画笔设置、字体和窗口替换会使旧结果失效。

原生渲染器通过 `renderer/danmaku_batch.rs` 将弹幕切分为互不重叠的条带。根据首尾字形的位置选择沿 X 轴或 Y 轴扫描，竖排时也只需检查附近的字形。沿扫描方向的两组边缘分别有序时直接合并，其余布局使用通用扫描算法。wgpu 和 D3D11 每个字形使用六个 RGBA32Float 纹素，均衡分行，只有最后一行需要填充。

WebGPU 和 WebGL2 共享 `danmaku_batch.js`。每个实例占 80 字节，覆盖互不重叠的整列或整行像素。一般横排每 4 个字形取一个分界点。较长的旋转、折行或乱序文本按可见范围分段，保留每段内的首尾字形索引和包含阴影的边界。文字遮罩一次绘制，彩色表情单独绘制。

Worker 同步读取 `WebDanmaku.frameForRenderer()` 的几何数组并上传。数组由 JavaScript 持有，WASM 内存增长时仍然有效，下一次调用可覆盖内容。需要保留几何快照时用 `frame()`。两者都按图集版本返回增量更新。

`bench_danmaku_track_edits` 在两条共 5 万条评论的轨道上分别测量调整延迟、发送评论到提交请求及收到结果的耗时。其余测试覆盖窗口准备、逐帧更新、CPU 批处理和 4K 离屏绘制。GPU 测试包含上传和等待，不含视频解码与屏幕显示。

```sh
cargo test --locked --release -p erika --features wgpu --lib bench_danmaku_ -- --ignored --nocapture --test-threads=1
```

## 字体、测量和 glyph atlas

DFM+ 的碰撞结果依赖文本宽高。如果测量和实际绘制使用不同字体指标，轨道分配就会和最终画面不一致。因此 liberika 当前把 `DanmakuTextRasterizer` 放在 layout engine 内部：prepare 阶段会用同一套字体测量文本，render plan 阶段也用同一套 glyph rasterization / atlas 数据。

字号语义现在分成两层。弹幕源文件里的 `size` / XML 第三段仍按 B 站默认 `25` 作为相对基准；播放器和 Flutter wrapper 传入的 `ErikaDanmakuConfig.font_size` 则按 NipaPlay/Flutter 逻辑字号解释，桌面默认是 `30`。liberika 默认嵌入并优先使用 NipaPlay 的 `Droid Sans Fallback` 弹幕字体，然后只按 surface backing scale 把逻辑字号转换到 glyph atlas 的物理像素。调用方不需要、也不应该再额外乘任何 renderer 补偿比例。

liberika 的 render plan 不把整张弹幕文本当一张位图。它把每个字形缓存、打包进持久 glyph atlas，然后输出一批 `DanmakuGlyphInstance`。每个 instance 包含屏幕 rect、atlas tex_rect、正文颜色、描边颜色、阴影颜色和偏移。Metal/WGPU 只需要绑定 atlas 纹理并画 alpha mask quad。

当前 atlas 有 fill alpha 和 outline alpha 两份 mask，后者包含向外膨胀后的整个字形。atlas 带 version，renderer 以 version/尺寸/stride 判断是否复用 GPU 纹理，避免每帧无意义重传整张 atlas。

Metal、D3D11 和 WGPU 共用 `renderer/danmaku_batch.rs`，将同一条弹幕划成互不重叠的条带，每条只查询效果范围与它相交的邻近字形。fragment shader 先分别合并整条弹幕的正文、描边和阴影覆盖率，再按正文覆盖描边、描边覆盖阴影的顺序合成预乘颜色，最后只应用一次整条弹幕的不透明度。相邻字形共享这个合成过程，不同弹幕仍按原顺序叠加。这样半透明白字不会透出自身的黑描边，也不需要每条弹幕的离屏纹理或额外 render pass。SDR 保持输出编码空间的混合语义，EDR 保持已有线性光输出。共享 GPU 像素回读断言覆盖 SDR/浮点输出、1×/2× 字形、透明度、描边、阴影、抗锯齿、透明目标及移动中的重叠边界。D3D11/WGPU 使用实例顶点和 RGBA32Float 字形数据纹理，不要求 fragment storage buffer、浮点线性过滤或 Shader Model 5；彩色 emoji 继续使用独立 picture 路径。

## Renderer 合成位置

弹幕 pass 的位置在视频帧上传之后、present 之前。renderer 的输入不是外部窗口指针，也不是弹幕自己的 render loop，而是 `RenderFrameContext` 内的 `DanmakuRenderPlan`。

Metal 侧在 `render_video_frame_inner` 里先完成视频纹理绘制，再绘制字幕 overlay，再绘制 danmaku glyph instances。WGPU 侧也把 danmaku draw 合入当前视频 draw 流程，并用同样的 plan generation/media_time gate。弹幕统计通过 renderer stats 和 presenter stats 记录 `danmaku_passes`、`danmaku_items`、`danmaku_frames`。

## 当前和 NipaPlay 的差异

当前 liberika 已经保留了 DFM+ 的关键优点：prepare/frame-query 分离、时间窗口二分查询、track retainer、滚动碰撞避让、top/bottom 固定弹幕轨道、显示区域、track gap、密度控制、最大行数、重复合并、屏蔽词和 regex block 的基本结构。现在也补上了弹幕 session 层，可以把多条弹幕轨、按轨 offset、全局 offset、轨道开关统一整理成 active timeline 后再交给 DFM+。

但它还不是“完整原封不动的 NipaPlay 弹幕系统”。主要差异有：

- NipaPlay DFM+ API 使用 `DfmPlusPreparedLayout.handle` 和 `DfmPlusFrameRequest.layout_handle`；liberika 当前用内部 `DfmPreparedLayout` 对象，不需要全局 handle store。这是生命周期外壳差异，不应影响行为。
- NipaPlay prepared/frame 输出里 `frame item -> item_index -> prepared item` 的关系非常清晰；liberika 当前会进一步映射成 `DanmakuPlacedItem`，并提前携带文本/样式。这个可以工作，但必须继续保证 item_index/source id 语义不丢，方便行为对齐和测试对照。
- NipaPlay 的完整设置面来自 Flutter state，包括弹幕轨道、弹幕偏移、自定义字体、显示设置、屏蔽配置等；liberika C ABI 现在已经覆盖弹幕轨、偏移控制、自定义字体路径/family 和 DFM+ shadowStyle，但远端/缓存源、结构化屏蔽规则和配置持久化还需要继续补齐。
- liberika 的 renderer 输出已经原生化，这是预期差异；不应再用 NipaPlay 的最终呈现形态作为 liberika 的实现目标。
- 当前 `dfm_core` 已迁入，但 adapter 里仍有 liberika 自己的补充映射和配置解释。后续要以 NipaPlay DFM+ API 为基准逐项核对，而不是继续手写“风格类似”的行为。

## 后续实现原则

后续要做的是让 liberika 的计算层更像 NipaPlay DFM+，让 liberika 的渲染层更像 liberika 自己。

计算层应该保留 NipaPlay 的输入、输出和内核行为。可以删掉 NipaPlay 的 FRB 生成层、全局 handle store、Flutter widget 依赖，但不要删掉 DFM+ 需要的配置字段和中间状态。liberika adapter 应该只做类型转换、生命周期管理和 renderer-facing projection。

API 层应该把 NipaPlay 弹幕系统的输入面暴露给播放器和 Flutter wrapper。Flutter wrapper 只负责把用户设置、弹幕文件和轨道选择传给 liberika，不自己布局和绘制弹幕。

渲染层应该继续保持 liberika 原生。DFM+ 输出的是“当前 media time 下每条弹幕在哪里、是什么样式”，不是 GPU 纹理或 Flutter 资源。liberika renderer 根据这个输出生成/复用 glyph atlas、quad instances，并在 Metal/WGPU 中和视频同帧合成。

同步层必须保持现在的 generation + media_time 契约。seek、stop、close、track switch、config change 都使旧计划失效；每帧查询只看视频 timeline；弹幕不拥有独立 wall-clock timer。这个契约是解决“视频跳了但弹幕没跳”的根本。


### 实时调整

相同全局延迟是 no-op，透明度只更新 paint config，不重建时间线或字形。字号拖动先按当前 prepared 字号的比例缩放 glyph rect，复用完成布局时冻结的 atlas/UV，不读取后台正在追加的图集；顶部和底部弹幕保持水平居中，底部保持下边缘。120ms 无新输入时提交精确字号重排，持续输入最多等待 500ms；等待期间仍可刷新时间窗口。仅字号变化不提升时间线 generation，旧字号的异步结果可继续按最新字号预览；其他布局/字体变化、seek 仍用 generation 拒绝过期结果。全局延迟变化会清空布局并同步尚未提交的字号。

描边颜色只对接近黑色（RGB 最大通道不超过 64/255）的原色选白色，其余选黑色；判断与不透明度无关，避免饱和红色/蓝色被亮度对比算法误判。
