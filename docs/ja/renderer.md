# platform::renderer

`platform::renderer` は、`Vec<DrawCommand>` を GPU で描く層です。
この文書は GPU バックエンドと `DrawSink` の実装を説明します。
ウィンドウイベントの流れは [render-process-flow.md](./render-process-flow.md)、
ページから描画命令を作るまでの流れは [rendering-pipeline.md](./rendering-pipeline.md) を参照してください。

## 1. モジュール構成

| ファイル                | 役割                                                                  |
| ----------------------- | --------------------------------------------------------------------- |
| `draw_sink.rs`          | 描画結果の受け取り先を定める `DrawSink` トレイトと `DrawError`        |
| `gpu.rs`                | `wgpu` を使う `GpuRenderer`。`DrawSink` の既定実装                    |
| `mesh.rs`               | `DrawCommand` を頂点・テキスト節・画像に変換する `MeshBuilder`        |
| `image.rs`              | 画像テクスチャの準備と描画を行う `ImageRenderer`                      |
| `text/text_renderer.rs` | テキストのレイアウト、グリフのラスタライズ、描画                      |
| `text/atlas.rs`         | グリフキャッシュ（`GlyphAtlas`）                                      |
| `text/global_font.rs`   | フォントシステムと追加フォントの読み込み                              |
| `text_cache.rs`         | テキスト計測とレイアウトのキャッシュ                                  |
| `text_measurer.rs`      | `engine::bridge::text::TextMeasurer` の実装（`PlatformTextMeasurer`） |
| `shader/*.wgsl`         | 図形、テキスト、画像用の WGSL シェーダ                                |

## 2. 起動と初期化

`GpuRenderer` の起動方法は 2 通りあります。

- `GpuRenderer::new(window, font_path)`: OS ウィンドウに結び付けた描画に使います。
  ウィンドウの `Arc<Window>` から `wgpu::Surface` を作ります。
- `GpuRenderer::offscreen(width, height)`: ウィンドウを持たない描画に使います。
  ヘッドレス比較用の `snapshot()` はこの経路で使います。

起動時は次の順で初期化します。

1. `wgpu::Instance` と `Surface` を作ります。
2. GPU アダプタとデバイス、キューを取得します。
3. Surface のフォーマットとサイズを決め、設定します。
4. 図形用のメインパイプラインを作ります。
5. `MeshBuilder`、画像用の `ImageRenderer`、必要なら `TextRenderer` を用意します。

バックエンドは環境変数 `ORINIUM_WGPU_BACKEND` で選べます（`gl`, `vulkan`, `metal`, `dx12`, `primary`）。
指定が無い場合は環境に合わせて選びます。たとえば WSLg と Wayland の組み合わせでは GL を優先します。

## 3. DrawSink の契約

`browser` 層は `GpuRenderer` を直接知りません。
`DrawSink` トレイトを通して描画命令を渡します。

```rust
pub trait DrawSink {
    fn upload(&mut self, commands: &[DrawCommand]);
    fn present(&mut self) -> Result<(), DrawError>;
    fn resize(&mut self, size: (u32, u32));
    fn set_scale_factor(&mut self, scale_factor: f64);
}
```

- `upload` は受け取った命令を記録し、次のフレームの準備をします。提示はしません。
- `present` は記録した内容を描画して画面に出します。
- `resize` と `set_scale_factor` は表示領域と表示倍率の変更を伝えます。
- 失敗は `DrawError::Surface` または `DrawError::Rejected` で表します。

`upload` と `present` が分かれているため、ウィンドウを持たない記録用の sink や offscreen の sink も作れます。
既定の実装は `GpuRenderer` で、`platform::system::App` がウィンドウごとに 1 つ保持します。

## 4. 命令から描画までの流れ

```
DrawCommand の列
  │  DrawSink::upload
  ▼
GpuRenderer::parse_draw_commands
  ├─ MeshBuilder::build
  │    ├─ PushTransform / PushClip を積み重ねる
  │    ├─ Fill を頂点（三角形）へ変換
  │    ├─ DrawText をテキスト節へ変換
  │    └─ 画像を含む塗りを画像項目へ変換
  ├─ 頂点バッファを更新
  ├─ ImageRenderer::prepare で画像テクスチャを準備
  └─ TextRenderer::queue でテキスト節を登録
       │
       ▼
DrawSink::present
  └─ GpuRenderer::render
       ├─ Surface からフレームを取得
       └─ render_view
            ├─ メインパイプラインで図形を描く
            ├─ 画像項目を順に描く
            └─ テキスト節を順に描く
                 │
                 ▼
             画面に表示
```

`MeshBuilder` は `DrawItem` の列も作ります。
`DrawItem` は図形、テキスト、画像の描画順を保つため、`render_view` はこの順序で描きます。

## 5. 図形とクリップ

- 座標変換は `PushTransform` / `PopTransform` で積み重ねます。
- クリップは `PushClip` / `PopClip` で積み重ねます。
- 塗りはパスを三角形に分割し、単色またはグラデーションの色を頂点に載せます。
- クリップは画面矩形と交差させ、はみ出した頂点を切り取ります。
- `DrawCommand::SystemUi` は現在描画していません。

## 6. テキスト

- `PlatformTextMeasurer` はレイアウト中の文字幅と高さを測ります。
- `TextRenderer` はテキスト節ごとにフォントと整形結果をキャッシュします。
- グリフは `GlyphAtlas` にラスタライズしてアップロードします。
- グラデーション付きのテキストや、画面外のテキストは必要に応じてカリングします。
- フォントシステムは `text/global_font.rs` で共有します。

## 7. 画像

- `ImageRenderer` は画像項目ごとにテクスチャとバインドグループを用意します。
- `ImageRenderer::prepare` がテクスチャの作成とアップロードを行います。
- `draw_at` が対応する画像項目を描画します。

## 8. ヘッドレス描画

`GpuRenderer::offscreen` が作ったレンダラは `snapshot(commands)` を呼べます。
`snapshot` はオフスクリーンのテクスチャへ描き、ピクセルを読み戻して `RgbaImage` を返します。
Chrome との差分比較はこの経路を使います。手順は [site-compatibility.md](./site-compatibility.md) を参照してください。

## 9. 関連ドキュメント

- [render-process-flow.md](./render-process-flow.md): イベントループと再描画の流れ
- [rendering-pipeline.md](./rendering-pipeline.md): ページ読み込みから描画命令生成まで
- [architecture.md](./architecture.md): 層の構成と依存方向
- [components.md](./components.md): `engine::ui` のカスタムコンポーネント
