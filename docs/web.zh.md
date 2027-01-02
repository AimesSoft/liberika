# 浏览器播放：MKV、ASS 字体与弹幕

中文 | [English](web.md) | [日本語](web.ja.md)

Web 后端直接属于 liberika。一次构建会同时产出原有 Rust 弹幕引擎、带本仓库补丁的
libass、FreeType、HarfBuzz、FriBidi，以及负责解封装的精简 FFmpeg。应用提供 Canvas
和媒体源，统一通过 `Player` 操作，不需要分别接入弹幕或字幕组件。

这一后端已接入 **Erika Web 应用**，包括播放控件、轨道选择、章节、截图和弹幕设置。
0.4.0 Release 提供独立的 `liberika-web-0.4.0.zip`，包含完整浏览器运行时和
`index.html` 演示页，校验值记录在 `SHA256SUMS`。解压整个归档后通过 HTTPS 或本机
HTTP 服务访问；也可从源码构建。同一运行时以 `@aimessoft/liberika-web` 发布到 npm。

[0.4.0 Release](https://github.com/AimesSoft/liberika/releases/tag/v0.4.0) 还提供
`liberika-web-nofont-0.4.0.zip`。此版本由宿主通过
`Player.create({ canvas, fallbackFont: { data, index } })` 提供字体字节，WASM 字幕和文字路径不能自动读取
设备上安装的系统字体文件；页面不提供回退字体时请选择完整包。

0.3.6 起，弹幕通过浏览器自身的彩色字体和 Canvas 文字绘制显示 Emoji，libass 字幕 Emoji 仍为单色。
当前源码支持 Bilibili mode 7 多行文字、Z 轴旋转、延迟移动、折线路径和独立的透明度渐变。
导入时跳过 mode 8 代码弹幕和 mode 9 BAS。格式细节见[弹幕说明](danmaku_architecture.md)。

## 在浏览器保留 MKV 字幕和字体

浏览器直接读取原始容器：WASM 内的 FFmpeg 发现音视频轨道、ASS/SSA 字幕和字体附件，
把字幕头、带时间戳的字幕包及字体数据交给 libass。libass 按脚本绘制字体、定位、
描边和特效。服务器提供原始 MKV 和 HTTP Range 即可，不需要先提取字幕、转换成
纯文本或把字幕烧录进画面。本地文件使用同一条播放路径，无需媒体服务器。

字幕由 libass 绘制，弹幕复用原生 Rust DFM 引擎完成解析、文字塑形、排版和碰撞避让。
两者共用播放时钟，并在 liberika 内与视频合成；宿主只需维护一个 `Player` 和 Canvas。
高清字幕、高清弹幕均默认开启，各自使用双倍采样，保持显示大小，不提高视频分辨率。
需要关闭时，分别调用 `player.configureSubtitles({ supersampling: false })` 和
`player.configureDanmaku({ supersampling: false })`；省略该字段会保留当前设置。

| 环节 | 浏览器实现 |
|---|---|
| 读取与解封装 | Worker 分块读取 File/Blob 或 HTTP Range，FFmpeg WASM 提取数据包、轨道、章节和附件 |
| 音视频解码 | 优先使用 WebCodecs，不支持的轨道按需使用 FFmpeg WASM 软解 |
| 字幕绘制 | WASM 内的补丁版 libass、FreeType、HarfBuzz、FriBidi，使用 MKV 附带字体 |
| 弹幕绘制 | 编译为 WASM 的原生 Rust DFM 引擎 |
| 同步与呈现 | Web Audio 输出声音并提供时钟，WebGPU（不可用时自动回退 WebGL2）合成视频、计算着色器超分、字幕和弹幕 |

打开时会检测编码配置、profile 和尺寸是否受支持。
默认向浏览器请求 `prefer-hardware`，再尝试 `no-preference`；
`open(source, { hardwareDecode: false })` 请求 `prefer-software`。
`info.hardwarePreference` 记录请求的偏好，不能作为实际硬解的证明。
如果轨道缺少 WebCodecs 映射或浏览器能力检测未通过，Worker 会按需加载
`software.wasm`（未压缩约 2.9 MiB），后续打开文件时复用。音视频独立选择解码器，
例如视频仍用 WebCodecs，只有音频走软解。`info.backend` 和 `info.audioBackend`
分别显示视频和音频的解码方式，取值为 `webcodecs` 或 `ffmpeg-wasm`，关闭音频时后者为 `null`。
两种方式都无法解码所需轨道时会报错。播放中途的解码错误不会触发自动切换。

## 构建和运行

需要 Rust、Python 3、Node、CMake、Meson、Ninja、make、pkg-config，以及
Emscripten 4.0.23 和 wasm-bindgen-cli 0.2.130。

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130 --locked
git clone https://github.com/emscripten-core/emsdk.git target/web-tools/emsdk
target/web-tools/emsdk/emsdk install 4.0.23
target/web-tools/emsdk/emsdk activate 4.0.23
cargo run -p xtask -- web build
python3 scripts/serve_web.py
```

打开 `http://127.0.0.1:18765`，即可选择本地视频、弹幕和字幕。
完整构建自动获取固定版本依赖、应用补丁、编译和打包；已构建过 C 依赖时，可以使用
`cargo run -p xtask -- web build --skip-native`。Web 中间文件位于
`target/web-build`，完整可部署目录是 `target/web`。不会覆盖原生依赖产物，也不会
修改 shell 启动配置。可以用 `EMSDK` 指定现有 SDK。

发布时保留整个产物目录中的 JS、WASM、Worker 与许可证；回退字体已内嵌在 Rust WASM 中。
宿主已有可提供的字体字节时，可用 `liberika-web-nofont` 包或 `web build
--without-fallback-font` 省去约 6 MB，再把字体传给 `Player.create({ canvas, fallbackFont: { data, index } })`。
浏览器需要 HTTPS 或 localhost；本实现不依赖 SharedArrayBuffer 或跨源隔离。
`build-manifest.json` 记录产物的 SHA-256。示例支持 `?src=URL` 打开远程媒体。
`python3 scripts/web_npm_package.py` 从该目录在 `target/npm/web` 生成 npm 包。

## 接入

使用打包器时，安装后按包名导入：

```sh
npm install @aimessoft/liberika-web
```

```js
import { Player } from '@aimessoft/liberika-web';
```

Vite 不需要额外配置即可构建和开发：Worker 与三个 WASM 都通过
`new URL(..., import.meta.url)` 引用，其他识别这种写法的打包器同样适用。
`@aimessoft/liberika-web-nofont` 是不含回退字体的同一个包。

不使用打包器时，将构建产物或已安装的包目录中的运行时资源复制到网站的 `liberika/` 目录，保持相对路径。
下面的页面可选择本地 MKV，再点击播放；内嵌 ASS 和字体附件自动加载。

```html
<input id="media" type="file">
<button id="play" disabled>播放</button>
<canvas id="video" style="width:100%;height:60vh"></canvas>
<pre id="status"></pre>
<script type="module">
import { Player } from './liberika/index.js';
const fileInput = document.querySelector('#media');
const playButton = document.querySelector('#play');
const status = document.querySelector('#status');
const showError = error => { status.textContent = error.message; };
const player = await Player.create({ canvas: document.querySelector('#video') });
player.addEventListener('error', event => showError(event.detail));
fileInput.onchange = async () => {
  const file = fileInput.files[0];
  if (!file) return;
  fileInput.disabled = true;
  playButton.disabled = true;
  try {
    const info = await player.open(file); // 也可传 Blob 或允许跨域的 URL。
    status.textContent = `${file.name}：${info.duration.toFixed(1)} 秒`;
    playButton.disabled = false;
  } catch (error) {
    showError(error);
  } finally {
    fileInput.disabled = false;
  }
};
// 从用户点击中启动音频，满足浏览器的音频策略。
playButton.onclick = () => player.play().catch(showError);
// 在应用卸载播放器的回调中执行：await player.destroy();
</script>
```

如果播放器通过文件选择器、WASM 或命令队列延迟创建，应在页面初始化时准备音频：

```js
import { AudioSession, Player } from './liberika/index.js';
const audioSession = new AudioSession(); // 用户第一次点击之前
// Canvas 就绪后再创建播放器：
const player = await Player.create({ canvas, audioSession });
```

会话在真实用户输入回调中同步启动音频，预热时保持静音。`play()` 表示请求播放，
`play` 事件表示音频时钟已启动。浏览器尚未允许音频时，seek、pause、close 仍能完成，
不会排在无限等待的 `AudioContext.resume()` 后面。每个播放器独占一个会话；
`destroy()` 同时关闭会话并移除输入监听。

打开媒体后，在同一实例上加载弹幕、外挂字幕或调整样式：

```js
await player.addDanmaku(await danmakuFile.text()); // Bilibili XML / Dandanplay JSON
await player.addSubtitle(await subtitleFile.text()); // ASS / SSA / SRT / WebVTT
await player.configureDanmaku({ opacity: 0.8, fontSize: 30, delay: 0, supersampling: true });
await player.configureSubtitles({ scale: 1, supersampling: true });
```

调用 `await player.setSubtitleLayout("output")` 可以使用包含黑边的完整字幕画布。需要对齐画面中的 ASS 标牌时，用 `"picture"` 恢复默认值。也可以调用 `configureSubtitles({layout: "output"})`。WebGPU 和 WebGL2 在暂停时都能刷新字幕，视频和弹幕位置不变。

| 操作 | API 与行为 |
|---|---|
| 播放控制 | `play()`、`pause()`、`seek(seconds)`；跳转保留原有暂停／播放状态 |
| 音量与倍速 | `setVolume(0…1)`、`setRate(0.25…4)` |
| 轨道选择 | `info.tracks`、`selectAudio(id)`、`selectSubtitle(id)`；传 `null` 关闭音轨／字幕 |
| 章节 | `info.chapters` 提供标题 `title` 及以秒为单位的 `start`、`end`（可为 `null`）；用 `seek(chapter.start)` 跳转 |
| 外挂字幕 | `addSubtitle(text)` 替换当前字幕脚本；外部轨道切换由宿主保存脚本并重新加载 |
| 额外字体 | 打开媒体后调用 `addFont(name, bytes)`；ASS 的内嵌字体已自动加载 |
| 弹幕文件 | `addDanmaku(text)` 追加弹幕，返回本次追加数量 |
| 本地即时弹幕 | `sendDanmaku(text)` 在当前播放位置插入弹幕；网络发布由宿主处理 |
| 弹幕偏移 | `configureDanmaku({ delay: seconds })`，范围 −60 到 60 秒，正值延后显示 |
| 超分（WebGPU） | `setUpscaler(mode)`（`"off"`、`"fsr1"`、`"artcnn_c4f16"`、`"artcnn_c4f32"`、`"anime4k_s"`…`"anime4k_ul"`、`"custom"`）、`loadUpscalerModel(name, bytesOrGlsl)`、`clearUpscalerModel()`、`getUpscalerStatus()` |
| 截图 | `capture(width?)` 返回含视频、字幕和弹幕的 PNG Blob |
| 关闭与重用 | `close()` 清空当前媒体；`open()` 可在同一实例打开新源 |
| 释放 | `destroy()` 释放 Worker、解码器、帧、GPU 资源和 AudioContext |

完整类型在 `packages/erika_web/index.d.ts`。`loaded`、`stats`、`timeupdate`、`error`、
`log` 是 CustomEvent，数据在 `detail` 中；`play`、`pause`、`ended` 是普通 Event。
每个播放器拥有独立 Worker、WASM 实例和音频上下文。Canvas 只能转交一次，销毁后
创建新播放器需要新 Canvas。打开菜单或切换播放器布局时，应保留原实例和 Canvas；
连续滑块输入可在宿主合并待处理更新。

## 部署

2026-10-22 release 构建实测：播放运行时原始体积 **10.93 MiB**，逐文件 gzip level 9
压缩后 **4.56 MiB**。包含两个 WASM、JavaScript 运行时和完整内嵌回退字体，不含宿主
界面、演示页、文档与媒体。移除重复字体前分别为 17.00 MiB 和 7.30 MiB。
服务器启用 gzip 后可按压缩体积传输；这里统计的是包体积，不是运行时内存。

- 使用 HTTPS 或 localhost，正确提供 JavaScript 模块和 `application/wasm` MIME 类型。
  保留 JS、三个 WASM、Worker 和 `licenses/`；生成的 `index.html` 是可选演示页。
- Canvas 需要非零 CSS 宽高；`Player` 会观察尺寸并更新绘制表面。
- 远程媒体需要允许浏览器请求。超过 8 MiB 的文件需要正确返回 HTTP `206` 和已知总长度，
  跨域时通过 `Access-Control-Expose-Headers` 暴露 `Content-Range`。
  本地测试可用支持 Range 的 `scripts/serve_web.py`。
- 页面可以从其他源（例如 npm CDN）加载运行时，前提是该源返回 CORS 头。此时 Worker 通过同源
  blob 模块启动，设置了 Content-Security-Policy 的页面需要允许 `worker-src blob:`。只想自行托管
  `worker.js` 及其同目录文件时，用 `Player.create({ canvas, workerURL })` 指定地址。
- 将整套运行时放在版本目录，或让入口与资源一同重新验证缓存，避免新旧 JS/WASM 混用。
- 无需 SharedArrayBuffer 或跨源隔离。音频从用户点击启动，本地媒体通过用户选择的 File/Blob 传入。

## Erika Web 接入实例

[Erika](https://github.com/MCDFsteve/Erika) 的 `web_app` 目标已经使用本后端。
Rust 应用和 Bern 界面运行在浏览器，通过 Bern Web 扩展把媒体命令适配到 liberika
的 `Player`。播放器菜单和迷你播放器共用同一个 Canvas/Worker，本地 File 直接
交给 Worker，字幕和弹幕操作等待异步完成后再更新应用状态。

扩展的构建脚本自动运行 `cargo run -p xtask -- web build`，把完整运行时与应用一起
打包。具体可参考 Erika 的 `web/player.js`、`web/build.py` 和 `docs/web-playback.md`。
其他网站可直接使用上面的 JavaScript API；Bern 只用于 Erika 自身的宿主适配。

## 数据流与性能

本地文件在 Worker 内分块读取；远程大文件通过 2 MiB 的有界缓存按 Range 读取，
不会整部复制进 WASM。跨域服务器需要允许请求并暴露 `Content-Range`。
FFmpeg/libass WASM 模块的内存上限是 512 MiB。
使用 WebCodecs 时，FFmpeg WASM 将压缩包交给浏览器，渲染器把选中的 `VideoFrame` 上传至 WebGPU 或 WebGL2，
不把视频像素读回 Rust/WASM；底层 GPU 复制方式由浏览器决定。
如果 WebGPU 拒绝直接复制 `VideoFrame`，播放器会复用一张 2D `OffscreenCanvas` 中转。
关闭媒体时释放视频纹理和超分中间缓冲区，保留已加载的模型。

Worker 按音轨和视频轨分别保持解码顺序，合计暂存 32 个包或达到 16 MiB 时停止预读。
最后一个包可能跨过字节阈值。通常积累 16 张待显示画面后暂停送帧，连同已提交的解码任务
共用 24 个名额。解码器突发输出时最多保留 32 张待显示画面，优先保留时间较近的画面。
跳转、换源和销毁会释放过期帧并隔离旧的异步结果。每次显示刷新都会反馈视频可播放到的时间，
高倍速和无音轨播放无需等待下一份统计数据。

弹幕复用原生字形图集，不透明度变化不重建图集；GPU 先合并同条弹幕的遮罩，再施加
一次透明度。深色中性文字使用白色描边，彩色文字保留黑色描边。
WebGPU 和 WebGL2 共用 `danmaku_batch.js` 的实例布局。文字遮罩一次绘制，彩色表情单独绘制。
长文本、旋转文字和多行文字可切成互不重叠的条带，越过条带边界的阴影也参与合成。
Worker 跨帧复用几何缓冲区。

字号拖动先缩放已有字形，停止 120 ms 后精确重排，连续拖动最多等待 500 ms。
字形图集优先局部上传。ASS 淡入淡出可仅更新颜色。亚像素移动时最多复用 8 组重复出现的
遮罩，每组上限为 64 张图、2 MiB 遮罩数据。超过限制时仅使用当前纹理。
显示 tick 需要确认，避免 Worker
变慢时积压旧动画请求。完整回退字体仅在 `erika_core_bg.wasm` 中内嵌一次，Worker
每次打开媒体时把这份字节注册给 libass，不再打包或请求独立的 `subfont.ttf`。
增量构建也会清除旧版遗留的独立字体文件。离线字体覆盖保持完整，宿主还可以加载自己的字体数据。

## 支持边界

请通过 HTTPS 或 localhost 提供播放器。浏览器需要支持 `VideoFrame`、OffscreenCanvas、
Web Audio 和 WebGPU 或 WebGL2。每个播放器使用一个 Worker，无需 SharedArrayBuffer 或跨源隔离。

### 容器与跳转

支持 MP4/MOV、MKV/WebM、MPEG-TS、AVI、FLV 和 Ogg。使用 zlib 内容编码的 Matroska
轨道（许多 PGS 字幕轨如此）会在解码前解压。WebCodecs 适配 H.264、HEVC、
VP8、VP9、AV1、AAC、Opus、Vorbis、MP3、FLAC 和 ALAC。除 AV1 外，软解也支持上述编码，
还可解码 MPEG-4 Part 2（Xvid/DivX）、Microsoft MPEG-4 v1–v3、MJPEG、MPEG-1/2 视频、
MP2、常见 PCM 格式、AC-3、E-AC-3 和 DTS。软解使用 CPU 生成 RGBA 视频帧，多声道音频会混为立体声。

使用 WebCodecs 时，MPEG-TS 可通过 Annex B 传入 H.264 或 HEVC 的参数集，也可播放 ADTS 封装的
AAC。对 H.264，Worker 优先从参数集构建 `avcC` 并发送带长度前缀的单元。无法构建或浏览器
报告不支持时，尝试直接发送 Annex B。HEVC 沿用 Annex B，MP4 使用容器提供的解码配置。

原生和 Web 共用可定位的独立 MPEG-TS 文件跳转逻辑。时间戳搜索可能落在依赖帧上，因此播放器
会检查所选视频轨的实际数据包，并缓存最多 128 个已验证的解码起点。未命中时逐步向前回查，
最远 64 秒。额外扫描达到 8192 个包或 32 MiB 包载荷即停止，找不到合适的起点时沿用普通
解封装跳转。这项文件播放能力不包含浏览器 HLS 客户端。

跳转过程中仅保留最靠近目标的前一帧，等后继帧或流结束后确定要显示的画面。预解码的参考帧
不计入 `stats.droppedVideo`。解码队列腾出空位时可在下次显示刷新前继续送帧。
`stats.presentedVideoTime` 表示已显示画面的时间戳，单位为秒。在 `await player.seek(t)` 后
立即调用 `await player.capture()` 会等新画面可用。再次跳转、换源或关闭可以取消等待中的截图。

### 字幕

用 `info.tracks.filter(t => t.subtitleSupported)` 获取可播放的内嵌字幕。`player.open` 的
`preferredSubtitleLanguages` 和 `preferredAudioLanguages` 可指定语言偏好。选轨还会考虑
轨道用途，其他条件相同时优先选择 ASS/SSA。字幕解码器打开失败时会尝试下一条可用轨道。
文字字幕还支持 SubRip、WebVTT、UTF-8 纯文本和 MP4 定时文本（`mov_text`），统一由 libass
绘制。调用 `await player.selectSubtitle(track.id)` 切换字幕，传入 `null` 关闭。外挂字幕支持
ASS/SSA、SRT 和 WebVTT。外挂 SRT、WebVTT 使用纯文本，复杂定位和标记可能丢失。

内嵌 PGS、DVD（VobSub）和 DVB 位图字幕沿用同一选轨接口。Worker 保留压缩包，在显示时
将调色板展开为预乘透明度的 RGBA 图像，按比例将完整字幕画布放入所选区域。新图和清屏
事件会取代前一张图。字体缩放和超采样适用于文字。`addSubtitle` 暂不接受外挂 `.sup` 或
配对的 `.idx` / `.sub` 文件。

一组画面最多 64 个矩形，合计不超过 4,096 × 2,304 个像素。完整索引就绪前，Worker
在 16 MiB 预算内保留最多 512 个位图包。跳转时优先处理最近一个包，总共最多回放
32 个包，回查预算为 4 MiB。若依赖更早的对象或调色板，画面可能要到下一个完整显示事件
才恢复。DVD 轨道缺少调色板时由 FFmpeg 估算颜色。

普通带索引的容器按所选视频轨向前查找关键帧。仅在已选内嵌字幕且字幕索引尚未完成时，
才将查找起点提前 5 秒。已见过的事件会保留。对于本地文件和已整份下载的文件，
首次跳转后 Worker 在空闲时分片建立内嵌字幕索引，预算为 64 MiB。索引完成后可以找回
更早开始、目标时刻仍可见的招牌等长事件。建索引期间（`stats.subtitleIndexing` 为真）、
扫描中止后或使用 HTTP Range 远程源时，跳转可能漏掉在回读窗口之前开始的事件。
已完整加载的外挂脚本不受此限制。

### 输出

浏览器输出 SDR。WebGPU 可运行 ArtCNN C4、Anime4K CNN、FSR 1.0 和自定义 `.esr` 或
mpv hook 超分模型。WebGL2 回退路径以原始分辨率呈现。倍速播放通过 SoundTouch 保持音高。
当前不支持 HDR/EDR、Dolby Vision 处理、DRM 和未知长度的直播。

## 验证

2026-12-25，独立后端在 macOS 上通过 Chrome **150.0.7871.187**（WebGPU 和强制 WebGL2）、
Playwright Firefox 146.0.1（WebGPU）与 162.0.1（WebGL2）、WebKit 26（WebGL2）与
27.2（WebGPU）回归。覆盖内嵌 SubRip、WebVTT、MP4 定时文本、PGS、DVD 和 DVB 字幕、
暂停切轨、H.264/AAC 传输流、长 GOP 和开放式 GOP 跳转。HEVC 只在支持时测试，本轮覆盖
Chrome 和 WebKit。暂停跳到合成渐变视频的第 13、1、9 秒后立即截图，
取样像素均与目标画面稳定显示后相符。

2026-10-22，Erika Web 完整应用在 macOS 的 Chrome **155.0.8059.85** 中使用合成素材
通过浏览器回归，覆盖：

- H.264/AAC MKV、内嵌 ASS 与字体附件，以及 VP9/Opus WebM。
- 2000 条弹幕，实时字号和透明度、字幕切换、外部 SRT、字幕双倍采样及音轨选择。
- 暂停、跳转、倍速、音量、HTTP Range、容器章节和章节定位。
- 菜单／迷你播放器切换时保持 Canvas/Worker，PNG 截图实际像素检查、关闭后重开、
  窗口尺寸变化，以及坏文件后的恢复。

独立后端回归还使用没有字体附件的 WebM，验证中日文字幕与弹幕可同时显示、没有
独立回退字体请求，并检查共享字节与完整原始字体一致。它还在暂停状态下跳入早在预读窗口之前
就开始的内嵌 ASS 事件（打开后的第一次跳转、跳到更晚的位置，以及跳回 libass 已清理的较早事件），
检查截图像素。

Erika 的测试脚本位于 `web/browser.test.mjs`，报告和截图位于该仓库的
`target/web-review/`。同日已在 Safari 27.0.1 使用 1080p HEVC Main 10 / Opus MKV
手动验证打开、内嵌 ASS、暂停、章节定位与连续快进；该文件含两条 ASS 和五份字体附件。
修复了音频启动无限等待堵塞命令队列，以及 HEVC 开放 GOP 在随机访问时把缺少参考帧的
RASL 图像交给解码器而报错的问题。

liberika 独立后端的回归步骤：

```sh
node --test packages/erika_web/tests/*.test.mjs
python3 scripts/web_test_fixtures.py
python3 scripts/serve_web.py
# 另一个终端，在本地测试目录安装 Playwright：
npm install --prefix target/web-tests playwright@1.58.2
PLAYWRIGHT_MODULE="$PWD/target/web-tests/node_modules/playwright/index.mjs" \
  node packages/erika_web/tests/browser.mjs
```

测试通过点击播放按钮启动，默认使用本机 Chrome。`ERIKA_WEB_ENGINE` 可选 `chromium`、
`firefox` 或 `webkit`。后两者可用 `node target/web-tests/node_modules/playwright/cli.js install firefox webkit`
安装。`ERIKA_BROWSER_CHANNEL` 仅用于 Chromium，`ERIKA_WEB_URL` 指定测试地址。独立后端的报告与截图写入
`target/web-tests/`，测试会自行生成媒体素材。
