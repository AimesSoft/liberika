# 映像出力、トーンマッピング、字幕の位置

[English](rendering.md) · [中文](rendering.zh.md)

## Android の出力選択

Android の既定値は SDR です。`Auto` は映像と再生ウィンドウがあるディスプレイに応じて信号を選びます。

| 指定 | 不透明な映像の Flutter ビュー | 出力 |
| --- | --- | --- |
| `Sdr` | `TextureView` | SDR。HDR 映像はトーンマッピングして表示 |
| `Auto` | 直接合成する `SurfaceView` | SDR 映像は SDR。HDR 映像では 10 ビットの BT.2020/PQ を試す |
| `ExtendedLinear` | 直接合成する `SurfaceView` | FP16 リニア scRGB、BT.709 原色、1.0 は 80 nit |

Flutter では `ErikaPlayer` の作成時に `outputMode: ErikaOutputMode.auto` を指定します。
ネイティブホストは `ErikaPresenterOutputMode_Auto` を選び、
`erika_presenter_attach_wgpu_surface_with_output_capabilities` でサーフェスを接続します。
既存の `extended_linear` は、要求した信号をディスプレイが扱えるかを表します。
`Auto` の場合、HDR 対応で、ユーザーが許可した HDR タイプに `HDR_TYPE_HDR10` が
含まれる場合に限って真にします。`direct_composition` は直接合成するときだけ有効にします。
ディスプレイが変わったら再判定し、対応状況が変化したら接続し直します。
scRGB のヘッドルーム設定は `ExtendedLinear` に適用します。

HDR10 には Android API 28 以上、不透明な映像、サーフェスで利用できる 10 ビットの
Vulkan フォーマット `A2B10G10R10_UNORM_PACK32` が必要です。Android 15 はこれを
`HDR10_ST2084_EXT` と組み合わせて列挙します。Android 12 から 14 のローダーはこの色空間を
列挙しないため、`SRGB_NONLINEAR` との組み合わせも受け入れます。どちらの場合も
スワップチェーンは `HDR10_ST2084_EXT` で作成します。
Rust の依存関係として Erika を使う場合、ルートのマニフェストにも
[wgpu-hal パッチ](../Cargo.toml)を指定してください。
構成時とサイズ変更時にウィンドウの `ADATASPACE_BT2020_PQ` を読み戻して確認します。
字幕と弾幕は線形光で合成してから PQ に符号化します。マスタリングディスプレイとコンテンツの輝度に関する
静的メタデータは `VK_EXT_hdr_metadata` で渡し、この拡張がないデバイスでは `ANativeWindow` に直接設定します。
スクリーンショットは SDR です。

`erika_presenter_get_output_status` または対応する JSON で実際の出力を確認します。
HDR10 が有効なときは `Hdr10Pq`（3）、`TenBitUnorm`（1）、
dataspace `0x09C60000`、`extendedLinearActive = false` です。
2 回のスナップショットで HDR10 のフレーム数が増えるかを確認してください。
交渉に失敗すると SDR に戻ります。HDR の構成や dataspace の確認に失敗した場合は、
再接続まで再試行しません。SDR の構成にも失敗するとエラーを返し、無効なスワップチェーンからの画像取得を止めます。

| 追加のフォールバックコード | 意味 |
| --- | --- |
| 9 | HDR10 に必要なフォーマットと色空間の組み合わせがない |
| 10 | BT.2020/PQ の dataspace を確認できない |
| 11 | パックされたアルファには透明なサーフェスが必要 |

HDR10 ディスプレイで SDR、PQ、SDR の順に再生し、HLG でも確認してください。
回転、再開、ディスプレイの移動後にも、字幕の輝度、キャプチャの色、複数の SDR/HDR プレイヤーの独立性を確認します。
エミュレーターの信号交渉とシェーダーの読み戻しで確認できる範囲には限りがあり、実際の表示輝度は実機での確認が必要です。

## GPU の負荷と診断

- Android の AHardwareBuffer と OpenHarmony の OH_NativeBuffer は Vulkan の YCbCr 変換を共有します。
  同じキューで寸法、フォーマット、パイプラインが一致すれば非公開の RGB ターゲットを再利用します。
  GPU 処理の完了までデコード画像の所有者を保持します。
- Metal、D3D11、wgpu は同一フレームの表示時に HDR から SDR への変換結果を再利用できます。
  ウォームアップ後、直近 16 回の表示で同じアップロードの再利用が 2 回未満なら、追加の画像を経由しません。
  MAIN フックに渡す合成前の映像は引き続き再利用できます。診断の `hdr.tonemapPasses` と
  `hdr.tonemapCacheHits` の差分を確認してください。字幕、弾幕、後処理は毎回更新します。
- ネイティブ wgpu は PQ/HLG から SDR への変換に 65³ の RGBA32F テーブル（4,394,000 バイト）を利用できます。
  自動選択の基準は黒帯を除く映像領域が 3,686,400 ピクセル以上であることです。
  計算シェーダーと書き込み・サンプリング可能な 3D テクスチャが必要です。
  GL と CPU アダプターでは各ピクセルを直接計算します。トーンカーブが変化したらテーブルを再生成し、知覚的な色域変換は別に行います。
- `ERIKA_WGPU_TONEMAP_LUT` はレンダラーの作成前またはビルド時に設定できます。実行時の値が優先です。
  `0`、`off`、`false` で無効にし、`1`、`on`、`true` で対応機器の面積制限を解除します。
  その他の値では自動選択します。`video_tonemap_lut` に有効化やリソース確保・パイプライン作成失敗によるフォールバックを記録します。

## ソフトウェアフレーム、読み戻し、字幕

- ネイティブ wgpu は隙間のない NV12 と P010 の各プレーンをアップロード中だけ参照します。
  行にパディングがある場合は有効画素だけをコピーし、分離した U と V は再利用可能なメモリに
  交互に書き込みます。YUV420P10LE の 10 ビット精度を維持します。Linux ではディスプレイを
  変更した後も保持したデコードフレームから一時停止中の画像を復元できます。
- Metal、D3D11、ネイティブ wgpu は、対応する 4:2:2 や 4:4:4 などの高ビット深度の入力を
  P010 に変換します。色差は 4:2:0 になり、10 ビットを超える入力は 10 ビットに変換します。
  10 ビットに変換できない形式は NV12 にフォールバックします。RGB には映像シェーダーと同じ行列と
  色範囲を適用します。大きなフレームの変換ではレンダラーごとに最大 4 スレッドを使います。
- Dolby Vision L1 がない PQ 映像では、対応する 8 ビットまたは 10 ビットの輝度面を直接サンプリングします。
  符号値を指定の色範囲に制限し、平滑化した平均をフレームごとに 1 回だけニトに変換します。
- 3 組の GPU テクスチャを順に使います。ハードウェア GPU では、整列後のサイズが 1–32 MiB の場合に
  マップしたバッファを 1 個再利用できます。バッファの使用中やソフトウェア描画時はキュー経由で書き込みます。
  サイズや形式の変更、画像のクリア、ネイティブインポートへの切り替えで以前の領域を解放します。
- 不透明な NV12 と変換済み RGB は、SDR の原色と基準白が一致し、黒レベルがゼロなら専用シェーダーで
  伝達関数のべき乗をまとめます。HDR、Dolby Vision 再整形、P010、アルファパック、超解像、
  色域変換、専用パイプラインの作成失敗時には通常のシェーダーを使用します。
- Linux Flutter はサーフェスごとに RGBA 描画先と読み戻しバッファを再利用します。
  C API は有効画素だけを呼び出し元へ直接コピーします。容量不足でもそのフレームは消費されます。
  別のスクリーンショットは待機中のフレームを保持します。
  [Linux 検証手順](linux.ja.md)でリサイズ、シーク、サーフェス交換を確認できます。
- 字幕の表示は再生クロックに従います。プレーンテキストは libass トラックとフォントを再利用し、
  終了時刻がなくても毎フレームのスクリプト再生成を省きます。ASS の時間効果は引き続き更新します。
  Metal と D3D11 は各レンダラーで 32 MiB 以内、最大 64 枚の RGBA プレーンを保持します。
  更新頻度が高い画像や上限を超える画像も描画できます。ネイティブ wgpu はマスクをまとめて描画し、
  字幕キャッシュに別途 32 MiB の上限を設けます。

## 性能測定の再現

マシンの負荷が低いときにリリースビルドで 1 項目ずつ実行し、機器、バックエンド、解像度、
中央値、95 パーセンタイルを記録します。合成フレームを使い、デマルチプレクス、デコード、表示同期は含みません。

| テストのフィルター | 測定範囲 |
| --- | --- |
| `bench_software_upload` | 4 種類の 4K 形式の CPU アップロード時間と GPU 完了までの時間 |
| `bench_software_conversion` | 4K の YUV と RGB の 6 形式でビット深度の変換から GPU 転送完了まで |
| `bench_luma_sampling` | 4 種類の 4K PQ 輝度面の CPU サンプリング時間 |
| `bench_streaming_upload` | NV12 と P010 の連続アップロードと描画。10 フレーム単位でバッファ再利用の有無を比較 |
| `bench_sdr_delivery` | 等倍 NV12 のアップロード、描画、読み戻し、コピー。1080p と 4K で 2 種の SDR シェーダーを交互に計測 |
| `bench_flutter_readback` | 固定の 16×9 入力を 1080p と 4K に拡大し、読み戻して呼び出し元にコピー |
| `bench_hdr_4k` | 計算対応 GPU で解析式とテーブルによる PQ から SDR への描画とキュー完了 |
| `bench_subtitle_composition` | 1080p 映像に静止、移動、再描画するマスクを合成してキュー完了まで計測 |
| `bench_subtitle_raster` | 固定、終了時刻なし、連続更新するテキストを libass で処理する CPU 時間 |
| `bench_bitmap_subtitle` | プレゼンターの処理時間と、macOS では 1920×224 のビットマップを Metal で合成する時間 |

```sh
benchmark=bench_streaming_upload
cargo test --locked --release -p erika --features wgpu,libass --lib "$benchmark" -- --ignored --nocapture --test-threads=1
```

## 字幕の座標

既定の `Picture` はアスペクト比を維持して配置した映像を基準にします。`Output` では下寄せの字幕が下の黒帯も使用できます。
位置指定のある ASS 看板を含めて字幕トラック全体の座標系が変わり、各字幕の位置は組版に従います。
映像の拡大率や弾幕の位置は変わりません。ネイティブ再生、presenter のキャプチャ、テクスチャ出力は同じ設定を使います。

| ホスト | 出力全体を使う指定 |
| --- | --- |
| Rust | `presenter.set_subtitle_layout(SubtitleLayout::Output)?` |
| C | `erika_presenter_set_subtitle_layout(presenter, ErikaSubtitleLayout_Output)` |
| Presenter JSON | `setSubtitleLayout` に `{"layout":1}` |
| Flutter | `await player.setSubtitleLayout(ErikaSubtitleLayout.output)` |
| ArkTS | `player.setSubtitleLayout(ErikaSubtitleLayout.Output)` |
| Web | `await player.setSubtitleLayout("output")` または `await player.configureSubtitles({layout: "output"})` |

既定に戻すときは `Picture`（0）、Dart の `picture`、JavaScript の `"picture"` を使います。
実行環境がこのコマンドに対応していない場合、Flutter メソッドは `false` を返します。
