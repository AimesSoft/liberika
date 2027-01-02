# ブラウザー再生：MKV、ASS フォントと弾幕

[中文](web.zh.md) | [English](web.md) | 日本語

liberika のブラウザービルドには、既存の Rust 弾幕エンジン、リポジトリでパッチを適用した libass と FreeType/HarfBuzz/FriBidi、コンテナーのデマルチプレックス用に絞った FFmpeg が含まれます。`Player` がパイプライン全体を管理し、アプリは Canvas とメディアソースを渡します。別の字幕・弾幕ライブラリは不要です。

このバックエンドは **Erika Web アプリ**の再生操作、トラック選択、チャプター、スクリーンショット、弾幕設定に統合されています。リリース 0.4.0 の `liberika-web-0.4.0.zip` は完全なブラウザーランタイムと `index.html` デモを含み、SHA-256 は `SHA256SUMS` に記録されています。アーカイブ全体を展開し、HTTPS または localhost で配信してください。ネイティブバンドルとは別です。同じランタイムを npm の `@aimessoft/liberika-web` として公開しており、ソースからのビルドも可能です。

[0.4.0 Release](https://github.com/AimesSoft/liberika/releases/tag/v0.4.0) は
`liberika-web-nofont-0.4.0.zip` も提供します。この版では
`Player.create({ canvas, fallbackFont: { data, index } })` でホストからフォントの
バイト列を渡します。WASM の字幕・文字処理は端末のフォントファイルを自動で読めないため、ページでフォントを
提供しない場合は完全版を選んでください。

0.3.6 以降、弾幕のカラー Emoji はブラウザー自身のフォントと Canvas の文字描画を使います。libass 字幕の Emoji は単色です。
現行のソースは Bilibili mode 7 の複数行表示、Z 軸回転、移動の遅延、折れ線の経路、独立した不透明度の変化に対応します。
mode 8 のコード弾幕と mode 9 の BAS は読み飛ばします。[弾幕形式](danmaku_architecture.ja.md)を参照してください。

## MKV 字幕と添付フォント

ブラウザーは元のコンテナーを読みます。WASM 内の FFmpeg がストリームと添付フォントを検出し、ASS/SSA ヘッダーと時刻付きパケットを libass に渡し、フォントデータを登録します。libass はスクリプトのフォント、位置、縁取り、効果を描画します。サーバーは元の MKV を HTTP Range で配信できます。サーバー側での字幕抽出、テキスト変換、焼き込みは不要です。ローカルファイルもメディアサーバーなしで同じパイプラインを使います。

字幕と弾幕は再生クロックと最終コンポジターを共有します。字幕は libass、弾幕の解析、シェーピング、配置、衝突回避はネイティブの Rust エンジンで処理します。両方が liberika 内にあり、ホストは一つの `Player` と Canvas を操作します。字幕・弾幕のスーパーサンプリングはそれぞれ既定で 2 倍解像度になり、表示サイズと動画解像度は変わりません。`player.configureSubtitles({ supersampling: false })` と `player.configureDanmaku({ supersampling: false })` で個別に無効化でき、フィールドを省略すると現在の設定を維持します。

| 段階 | ブラウザーでの実装 |
|---|---|
| 読み込みと分離 | Worker が File/Blob のチャンクまたは HTTP Range を読み、FFmpeg WASM がパケット、トラック、チャプター、添付ファイルを抽出 |
| 音声・映像デコード | WebCodecs を優先し、未対応のトラックは FFmpeg WASM でデコード |
| 字幕描画 | パッチ済み libass + FreeType/HarfBuzz/FriBidi を WASM で実行し、MKV 添付フォントも使用 |
| 弾幕描画 | ネイティブ Rust DFM エンジンを WASM にコンパイル |
| 同期と表示 | Web Audio による音声出力とメディアクロック、WebGPU または WebGL2 による映像・字幕・弾幕の合成 |

コーデック構成はプロファイルと寸法を含め実行時に確認します。`open(source, { hardwareDecode: false })` は `prefer-software` を要求し、既定では `prefer-hardware`、続いて `no-preference` を試します。これはブラウザーへの希望であり、`info.hardwarePreference` は要求値を示し、実際に選択されたハードウェアは示しません。

WebCodecs に対応する設定がない場合やブラウザーの対応判定に失敗した場合、Worker は必要に応じて `software.wasm`（圧縮前で約 2.9 MiB）を読み込み、次のファイルでも再利用します。映像と音声は個別に選択します。`info.backend`（映像）と `info.audioBackend`（音声）は `webcodecs` または `ffmpeg-wasm` を返します。音声を無効にすると後者は `null` になります。どちらも必要なトラックに対応していない場合はエラーになります。再生中のデコードエラーによる自動切り替えは行いません。

## ビルド

必要なもの：Rust（workspace の rust-version を参照）、Node、Python 3、CMake、Meson、Ninja、make、pkg-config、Emscripten **4.0.23**、wasm-bindgen-cli **0.2.130**。

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130 --locked
# ローカルにインストール。シェルの起動ファイルは変更しません。
git clone https://github.com/emscripten-core/emsdk.git target/web-tools/emsdk
target/web-tools/emsdk/emsdk install 4.0.23
target/web-tools/emsdk/emsdk activate 4.0.23
cargo run -p xtask -- web build
python3 scripts/serve_web.py
```

既存の xtask 依存管理を用いて固定バージョンのネイティブソースを取得し、同じ libass パッチを適用してテキスト依存と FFmpeg、Rust WASM をビルドし、完全なパッケージを `target/web/` に出力します。有効化済み SDK は `EMSDK` または PATH 上の `emcc` で指定できます。`web build --skip-native` はビルド済み Web C ライブラリを再利用し、ブリッジ、Rust、ブラウザーパッケージを再ビルドします。ネイティブ依存の出力先は変わらず、Web ライブラリは `target/web-build` に置かれます。

`http://127.0.0.1:18765` を開いてください。サンプルはローカルファイル、外部字幕、Bilibili XML / Dandanplay JSON 弾幕を受け付け、`?src=URL` でリモートメディアを開きます。付属の localhost サーバーは Range に対応します。生成ディレクトリはデプロイ可能なパッケージです。JS、WASM、Worker、ライセンス表記を一緒に保管してください。`python3 scripts/web_npm_package.py` はここから npm パッケージを `target/npm/web` に用意します。`build-manifest.json` に出力の SHA-256 ハッシュが記録されます。

## 組み込み

バンドラーを使う場合は、インストールしてパッケージ名でインポートします。

```sh
npm install @aimessoft/liberika-web
```

```js
import { Player } from '@aimessoft/liberika-web';
```

Vite は設定なしでビルド・開発できます。Worker と 3 つの WASM は `new URL(..., import.meta.url)` で参照しており、この書き方を解釈する他のバンドラーでも同様です。`@aimessoft/liberika-web-nofont` はフォールバックフォントを含まない同じパッケージです。

バンドラーを使わない場合は、生成したランタイム、またはインストールしたパッケージのディレクトリを、相対パスを保ってサイトの `liberika/` ディレクトリにコピーします。以下はユーザーがローカル MKV を選択し再生するページです。埋め込み ASS と添付フォントは自動で読み込まれます。

```html
<input id="media" type="file">
<button id="play" disabled>再生</button>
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
    const info = await player.open(file); // File / Blob、または CORS でアクセス可能な URL
    status.textContent = `${file.name}: ${info.duration.toFixed(1)} s`;
    playButton.disabled = false;
  } catch (error) {
    showError(error);
  } finally {
    fileInput.disabled = false;
  }
};
// ブラウザーの音声ポリシーに従い、ユーザージェスチャーから play() を呼び出す。
playButton.onclick = () => player.play().catch(showError);
// アプリのアンマウント処理で：await player.destroy();
</script>
```

ファイルピッカー、WASM、コマンドキューなどを通してプレーヤーの作成が遅延する場合は、ページ設定時に音声を準備し、そのセッションをプレーヤーに渡します。

```js
import { AudioSession, Player } from './liberika/index.js';
const audioSession = new AudioSession(); // ユーザーの最初のクリックより前
// その後、Canvas が用意できたら：
const player = await Player.create({ canvas, audioSession });
```

セッションは信頼された入力時に音声を同期的に再開し、準備中は無音を維持します。`play()` は再生を要求し、`play` イベントで音声クロックの開始を確認できます。ブラウザーのアクティベーション待ちでメディアコマンドキューをブロックしてはいけません。音声許可待ちでも seek、pause、close は完了します。`destroy()` はセッションも閉じ、入力リスナーを削除します。各プレーヤーが一つのセッションを所有します。

字幕、弾幕、操作には `open()` 後の同じインスタンスを使います。

```js
await player.addDanmaku(await danmakuFile.text()); // Bilibili XML / Dandanplay JSON
await player.addSubtitle(await subtitleFile.text()); // ASS / SSA / SRT / WebVTT
await player.configureDanmaku({ opacity: 0.8, fontSize: 30, delay: 0, supersampling: true });
await player.configureSubtitles({ scale: 1, supersampling: true });
```

`await player.setSubtitleLayout("output")` で黒帯を含む出力全体に字幕を配置できます。映像に合わせた ASS 看板の位置を復元するには既定の `"picture"` を指定してください。`configureSubtitles({layout: "output"})` でも設定できます。WebGPU と WebGL2 は一時停止中も字幕を更新し、映像と弾幕の位置を維持します。

| 操作 | API と動作 |
|---|---|
| 再生 | `play()`、`pause()`、`seek(seconds)`。シーク後も一時停止 / 再生状態を維持 |
| 音量・速度 | `setVolume(0…1)`、`setRate(0.25…4)` |
| トラック | `info.tracks`、`selectAudio(id)`、`selectSubtitle(id)`。`null` で音声 / 字幕を無効化 |
| チャプター | `info.chapters` に `title`、秒単位の `start` / `end`（`end` は `null` の場合あり）。`start` にシーク |
| 外部字幕 | `addSubtitle(text)` は有効な字幕スクリプトを置換。外部トラックの切り替えにはホストがスクリプトを保持 |
| 追加フォント | メディアを開いた後に `addFont(name, bytes)`。ASS の埋め込みフォントは自動読み込み |
| 弾幕ファイル | `addDanmaku(text)` はコメントを追加し、その呼び出しで追加した件数を返す |
| ローカルのリアルタイムコメント | `sendDanmaku(text)` は現在の再生位置に追加。ネットワークへの投稿はホストが担当 |
| 弾幕タイミング | `configureDanmaku({ delay: seconds })` は −60〜60 秒。正の値で遅延 |
| スクリーンショット | `capture(width?)` は映像、字幕、弾幕を含む PNG Blob を返す |
| 閉じる / 再利用 | `close()` は現在のメディアをクリアし、`open()` で別ソースに再利用 |
| 破棄 | `destroy()` は Worker、デコーダー、フレーム、GPU リソース、AudioContext を解放 |

全オプションは `packages/erika_web/index.d.ts` を参照してください。`loaded`、`stats`、`timeupdate`、`error`、`log` は `detail` にデータを持つ CustomEvent、`play`、`pause`、`ended` は通常の Event です。各プレーヤーは専用 Worker、WASM インスタンス、映像フレーム、GPU リソース、AudioContext を所有します。別ファイルには `open()` を再利用し、プレーヤー削除時は `destroy()` を呼びます。Canvas は一度だけ転送され、新しいプレーヤーインスタンスには再利用できません。

メニューを開くときやレイアウトを切り替えるときは、同じインスタンスと Canvas をマウントしたままにします。ホスト側で未処理のスライダー更新をまとめてください。不透明度の変更はグリフアトラスを再利用し、フォントサイズの変更は後述のプレビュー / 確定経路を使います。

## デプロイ

2026-10-22 のリリースビルドでは再生ランタイムがファイル合計 **10.93 MiB**、各ファイルを gzip レベル 9 で圧縮した合計が **4.56 MiB** でした。両 WASM モジュール、JavaScript ランタイム、完全な組み込みフォールバックフォントを含み、ホスト UI、デモ、ドキュメント、メディアは含みません。重複したフォントコピーを削除する前はそれぞれ 17.00 MiB、7.30 MiB でした。サーバーが gzip を有効にすると転送量は圧縮サイズに近づきます。これらはパッケージサイズであり、実行時メモリ使用量ではありません。

- HTTPS または localhost で配信し、JavaScript モジュールの MIME type と `.wasm` 用の `application/wasm` を設定します。JS、3 つの WASM モジュール、Worker、`licenses/` を一緒に配置します。生成された `index.html` は任意のデモです。
- ホストが提供可能なフォントのバイト列を持っている場合は、`liberika-web-nofont` パッケージか `web build --without-fallback-font` で約 6 MB 削り、`Player.create({ canvas, fallbackFont: { data, index } })` でフォントを渡せます。
- Canvas にゼロでない CSS 幅と高さを指定します。`Player` はサイズを監視し描画面を自動更新します。
- リモートメディアはブラウザーからのリクエストを許可する必要があります。8 MiB を超えるファイルには、総サイズが既知の有効な HTTP `206` バイト範囲応答が必要です。クロスオリジンサーバーは `Access-Control-Expose-Headers` で `Content-Range` を公開します。`scripts/serve_web.py` はローカルテスト用に Range をサポートします。
- CORS ヘッダーを返す別オリジン（npm CDN など）からランタイムを読み込めます。その場合 Worker は同一オリジンの blob モジュール経由で起動するため、Content-Security-Policy を設定したページでは `worker-src blob:` の許可が必要です。`worker.js` と同じディレクトリのファイルだけを自分で配信する場合は、`Player.create({ canvas, workerURL })` でアドレスを指定します。
- ランタイムをバージョン付きディレクトリにデプロイするか、エントリーポイントとリソースをまとめて再検証し、キャッシュされた JS が別ビルドの WASM を読み込まないようにします。
- SharedArrayBuffer とクロスオリジン分離は不要です。音声はユーザージェスチャーから開始します。ローカルメディアはユーザーが選択した File/Blob を使います。

## Erika Web への統合

[Erika](https://github.com/MCDFsteve/Erika) は `web_app` ターゲットでこのバックエンドを使います。Rust アプリと Bern UI がブラウザーで動作し、Bern Web 拡張がメディアコマンドを liberika の `Player` に適合させます。ホストはメニューとミニプレーヤーで同じ Canvas と Worker を維持し、ローカル File を直接 Worker に渡し、非同期の字幕・弾幕操作を await します。

拡張のビルドは `cargo run -p xtask -- web build` を実行し、完全なランタイムをアプリに同梱します。アダプターとリリース手順は Erika の `web/player.js`、`web/build.py`、`docs/web-playback.md` を参照してください。Web サイトは上記 JavaScript API を直接利用でき、Bern は Erika ホストとの統合時だけ必要です。

## データフローと性能

- ローカル Blob は Worker 内で小さなチャンクとして読みます。リモートファイルは上限 2 MiB の Range キャッシュを使用。8 MiB 超では HTTP Range が必要で、クロスオリジンでは `Content-Range` を公開します。FFmpeg/libass WASM モジュールのメモリ上限は 512 MiB。動画全体を仮想ファイルシステムにコピーする必要はありません。
- WebCodecs の場合、FFmpeg WASM が圧縮パケットをブラウザーに渡します。選んだ `VideoFrame` を WebGPU または WebGL2 にアップロードし、動画の画素を WASM に読み戻しません。
- WebGPU が `VideoFrame` を直接コピーできない場合、2D の `OffscreenCanvas` を再利用して転送します。メディアを閉じると映像テクスチャーと超解像の作業領域を解放し、読み込んだモデルは保持します。
- 音声と映像で別々にデコード順を維持し、合計 32 パケットまたは 16 MiB に達すると先読みを止めます。最後のパケットでバイト数を超えることがあります。通常は表示待ち 16 枚、デコード中を含めて 24 件で投入を止めます。一度に多数の画像を受け取る場合は表示時刻が近い順に最大 32 枚を保持します。表示の更新ごとにバッファー済み映像の終端時刻を返し、高速再生や映像のみの再生が統計の更新を待たずに進みます。
- seek / open / dispose 時に古いフレームを閉じます。seek は generation により非同期出力を無効化します。ASS パケットと添付フォントは同じデマルチプレクサーで抽出します。
- ネイティブ Rust DFM エンジンが解析、配置、衝突回避、シェーピング、グリフのラスタライズを行います。GPU は一つのコメントのマスクを統合し、不透明度を一度適用します。暗い無彩色には白い縁、彩度の高い色には黒い縁を付けます。
- WebGPU と WebGL2 は `danmaku_batch.js` のインスタンス配置を共有します。テキストマスクは 1 回で描き、カラー絵文字は別に描きます。長文、回転した文字、複数行の文字は重ならない帯に分割し、境界をまたぐ影も合成します。Worker はフレーム間で描画用バッファーを再利用します。
- 不透明度更新はアトラスを再利用します。フォントサイズ変更は既存グリフでプレビューし、120 ms 後、ドラッグ中は最大 500 ms 以内に確定します。可能なら dirty rectangle でアトラスを更新。表示 tick に応答を返すことで、遅い Worker に古いアニメーション要求が蓄積しないようにします。
- 字幕と弾幕は映像とは独立してスーパーサンプリング可能です。ASS のフェードでは色だけを更新できます。サブピクセル移動では繰り返し現れるマスクを最大 8 組まで再利用します。1 組あたり 64 枚、2 MiB までで、それを超えると現在のテクスチャーだけを使います。完全なフォールバックフォントは `erika_core_bg.wasm` に一度だけ埋め込まれ、Worker はメディアを開くたびにそのバイト列を libass に登録します。別の `subfont.ttf` やフォント要求は不要で、インクリメンタルビルドは旧単独アセットを削除します。オフラインでも利用でき、アプリ独自のフォントデータも指定できます。

## 現在の対応範囲

HTTPS または localhost で配信します。`VideoFrame`、OffscreenCanvas、Web Audio と WebGPU または WebGL2 が必要です。プレーヤーごとに Worker を一つ使います。SharedArrayBuffer とクロスオリジン分離は不要です。

### コンテナーとシーク

MP4/MOV、Matroska/WebM、MPEG-TS、AVI、FLV、Ogg を読み取ります。zlib のコンテンツエンコーディングで格納された Matroska トラック（多くの PGS 字幕トラックが該当します）は、デコード前に展開します。WebCodecs は H.264、HEVC、VP8、VP9、AV1、AAC、Opus、Vorbis、MP3、FLAC、ALAC に対応します。ソフトウェアデコーダーは AV1 を除くこれらの形式に加え、MPEG-4 Part 2（Xvid/DivX）、Microsoft MPEG-4 v1–v3、MJPEG、MPEG-1/2 映像、MP2、主な PCM 形式、AC-3、E-AC-3、DTS を扱います。CPU で RGBA 画像を生成し、マルチチャンネル音声をステレオにダウンミックスします。

WebCodecs での MPEG-TS 再生では Annex B の H.264 / HEVC パラメーターセットと ADTS 形式の AAC を扱います。H.264 はパラメーターセットから `avcC` を作成し、長さを付けて送ります。作成できない場合やブラウザーが非対応と判定した場合は Annex B を試します。HEVC は Annex B のまま、MP4 はコンテナー内のデコーダー設定を使用します。

シークできる単体の MPEG-TS ファイルではネイティブ版と Web 版が同じ処理を使います。時刻だけで検索すると参照画像が必要なフレームに着くことがあるため、選択した映像トラックのパケットを確認し、検証済みの開始位置を最大 128 件保持します。キャッシュにない場合は最大 64 秒さかのぼります。追加の走査は 8,192 パケットまたはペイロード 32 MiB が上限です。適切な位置を特定できなければ通常のシークを使います。ブラウザー向けの HLS クライアントは含みません。

シーク中は目標時刻直前の画像を一枚保持し、次の画像かストリームの終端で表示する画像を決めます。プリロールは `stats.droppedVideo` に含めません。デコーダーに空きができると次の表示更新を待たずに処理を再開できます。`stats.presentedVideoTime` は表示した画像の時刻を秒で示します。`await player.seek(t)` 直後の `await player.capture()` は新しい画像を待ちます。次のシーク、ソースの変更、クローズで待機中のキャプチャーを取り消せます。

### 字幕

`info.tracks.filter(t => t.subtitleSupported)` で利用可能な埋め込み字幕を取得します。`player.open` の `preferredSubtitleLanguages` と `preferredAudioLanguages` で希望する言語を指定できます。トラックの用途も考慮し、他の条件が同じ場合に ASS/SSA を優先します。字幕デコーダーを開けないときは次の候補を試します。SubRip、WebVTT、UTF-8 テキスト、MP4 の時刻付きテキスト（`mov_text`）も libass で描画できます。`await player.selectSubtitle(track.id)` で切り替え、`null` で非表示にします。外部字幕には ASS/SSA、SRT、WebVTT を使えます。外部 SRT と WebVTT はプレーンテキストに変換するため、複雑な位置指定やマークアップは失われることがあります。

埋め込み PGS、DVD（VobSub）、DVB 字幕も同じ操作で選択できます。Worker は圧縮パケットを保持し、表示時にパレットを乗算済みアルファの RGBA に展開します。字幕のキャンバス全体が選択した領域に収まるように拡縮し、新しい表示や消去の指示で前の画像を置き換えます。フォント倍率とスーパーサンプリングはテキストに適用されます。`addSubtitle` は外部の `.sup` と `.idx` / `.sub` の組み合わせには対応していません。

1 回の表示は最大 64 個の矩形、合計 4,096 × 2,304 画素までです。インデックスが完成するまで、Worker は 16 MiB 以内で最大 512 個のビットマップパケットを保持します。シーク時は最新のパケットを優先し、4 MiB を目安に最大 32 個を再処理します。それより前のオブジェクトやパレットが必要な場合、次の完全な表示まで画像が欠けることがあります。DVD のパレットがない場合は FFmpeg が色を推定します。

通常のインデックス付きコンテナーでは、選択中の映像トラックで直前のキーフレームを探します。埋め込み字幕を選択中で字幕インデックスが未完成の場合だけ、探索の起点を 5 秒早めます。取得済みのイベントは保持します。ローカルファイルや全体を取得したファイルでは、初回シーク後に Worker が空き時間を使って字幕のインデックスを作成します。上限は 64 MiB です。完了すると、早くから表示されている看板などを復元できます。作成中（`stats.subtitleIndexing` が真）、走査が中止された場合、HTTP Range ソースの場合は、読み戻す範囲より前に始まった字幕が欠けることがあります。読み込み済みの外部スクリプトはこの制限を受けません。

### 出力

出力は SDR です。WebGPU では ArtCNN C4、Anime4K CNN、FSR 1.0、カスタムの `.esr` または mpv hook シェーダーで超解像処理ができます。WebGL2 では元の解像度で描画します。速度変更時は SoundTouch が音高を保ちます。HDR/EDR、Dolby Vision 処理、DRM、長さ不明のライブソースは対象外です。

## 検証

2026-12-25 に macOS で Chrome **150.0.7871.187**（WebGPU と強制 WebGL2）、Playwright Firefox 146.0.1（WebGPU）と 162.0.1（WebGL2）、WebKit 26（WebGL2）と 27.2（WebGPU）の単体回帰テストが通りました。埋め込み SubRip、WebVTT、MP4 時刻付きテキスト、PGS、DVD、DVB 字幕、一時停止中の字幕切り替え、H.264/AAC の TS、長い GOP とオープン GOP でのシークを確認しました。HEVC は対応環境に限ってテストし、今回は Chrome と WebKit で確認しました。合成フェード映像の 13、1、9 秒に移動した直後の PNG と表示が安定した後の PNG で、サンプル画素が一致しました。

2026-10-22、統合された Erika Web アプリは macOS の Chrome **155.0.8059.85** で合成メディアを用いたブラウザー回帰に合格しました。対象は以下の通りです。

- ASS と添付フォントを含む H.264/AAC MKV、VP9/Opus WebM。
- 弾幕 2,000 件、不透明度・サイズのリアルタイム設定、字幕切り替え、外部 SRT、字幕スーパーサンプリング、音声トラック選択。
- pause / seek / rate / volume、HTTP Range、コンテナーチャプターとチャプターへの seek。
- Canvas / Worker を保持したメニュー・ミニプレーヤー切り替え、実ピクセルを確認した PNG キャプチャ、close / reopen、resize、不正ファイルからの復旧。

独立した回帰テストでは、フォント添付のない WebM で中国語・日本語の字幕と弾幕を描画し、フォールバックフォントへの別リクエストがないこと、および共有フォントバイト列が完全なソースアセットと一致することも確認します。また、プリロールよりずっと前に始まった埋め込み ASS イベントへの一時停止中 seek（オープン後の初回 seek、前方への seek、libass が整理したイベントへの巻き戻し seek）後のキャプチャピクセルも検証します。

Erika の回帰テストは `web/browser.test.mjs` にあり、レポートとスクリーンショットは同リポジトリの `target/web-review/` に出力されます。同日、Safari 27.0.1 でも ASS トラック 2 本と添付フォント 5 個を含む 1080p HEVC Main 10 / Opus MKV について、オープン、字幕、pause、チャプター seek、繰り返しスキップを手動検証しました。この過程で、音声アクティベーションがコマンドキューを塞ぐ問題と、HEVC open-GOP の RASL ピクチャーがランダムアクセス後にデコーダーエラーを起こす問題を修正しました。liberika 単独の回帰テストは次の通りです。

```sh
node --test packages/erika_web/tests/*.test.mjs
python3 scripts/web_test_fixtures.py
python3 scripts/serve_web.py
# 別のターミナルで、使い捨てディレクトリに Playwright をインストール：
npm install --prefix target/web-tests playwright@1.58.2
PLAYWRIGHT_MODULE="$PWD/target/web-tests/node_modules/playwright/index.mjs" \
  node packages/erika_web/tests/browser.mjs
```

テストは再生ボタンをクリックして開始し、既定ではインストール済み Chrome を使います。`ERIKA_WEB_ENGINE` は `chromium`、`firefox`、`webkit` から選びます。後者 2 つは `node target/web-tests/node_modules/playwright/cli.js install firefox webkit` でインストールできます。`ERIKA_BROWSER_CHANNEL` は Chromium 専用です。別のテスト URL には `ERIKA_WEB_URL` を設定してください。実際のデコード済みフレームと PCM、埋め込み / 外部字幕、高密度弾幕、不透明度・サイズのリアルタイム変更、pause / seek / rate、HTTP Range 再生、再生終了、再オープン、クリーンアップを確認します。レポートとスクリーンショットは `target/web-tests/` に保存されます。テスト済み構成以外のブラウザー / コーデック対応は引き続き実行時の確認が必要です。
