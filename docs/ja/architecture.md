# Orinium Browser Architecture

この文書は層の構成と依存方向を説明します。
処理の流れは目的別に次の文書へ分けています。

| 知りたいこと                                            | ドキュメント                                       |
| ------------------------------------------------------- | -------------------------------------------------- |
| ページの取得、CSS、スクリプト、レイアウト、描画命令生成 | [rendering-pipeline.md](./rendering-pipeline.md)   |
| ウィンドウのイベントループと再描画                      | [render-process-flow.md](./render-process-flow.md) |
| GPU レンダラと `DrawSink`                               | [renderer.md](./renderer.md)                       |
| `engine::ui` の置換要素コンポーネント                   | [components.md](./components.md)                   |
| 開発用コマンドとテスト                                  | [DEVELOP.md](./DEVELOP.md)                         |
| 実サイトでの確認と制約                                  | [site-compatibility.md](./site-compatibility.md)   |

## 1. 全体構成

```
User Input
   │
   ▼
platform::system::App (winit)
   │ BrowserHost
   ▼
browser::core (BrowserApp, BrowserUi, Tab)
   │ FetchRequest
   ▼
platform::network / BrowserResourceLoader
   │ HTML bytes
   ▼
engine::html::parser
   │ DOM Tree
   ▼
engine::layouter (builder, css_resolver)
   │ InfoNode + LayoutNode
   ▼
engine::renderer_model + browser::core::ui::BrowserRenderer
   │ Vec<DrawCommand>
   ▼
platform::renderer::DrawSink (GpuRenderer)
   │ upload / present
   ▼
Window Frame
```

詳しい処理順は [rendering-pipeline.md](./rendering-pipeline.md) と
[render-process-flow.md](./render-process-flow.md) にあります。

## 2. 各レイヤの責務

| レイヤ                     | 主なモジュール                                                                              | 役割                                                                                      |
| -------------------------- | ------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------- |
| **Application**            | `main.rs`, `examples/tests.rs`                                                              | エントリポイント、CLI、プロセス管理 (`ProcessHandler`)。                                  |
| **browser::core**          | `src/browser/core/` {`app`, `tab`, `command`, `ui/`, `webview/`, `resource_loader`}         | 全体を統合するオーケストレーション層。アプリ起動、タブ管理、ページ処理、UI 統合。         |
| **engine::html / css**     | `src/engine/html/`・`src/engine/css/`                                                       | トークナイズ、パース、DOM/CSSOM 構築。                                                    |
| **engine::layouter**       | `src/engine/layouter/` {`builder`, `css_resolver`, `text_layouter`, `types`}                | HTML/CSS のレイアウト計算、InfoNode/LayoutNode の生成。                                   |
| **engine::renderer_model** | `src/engine/renderer_model/` {`box_model`, `draw_command`, `geom`, `path`}                  | レイアウト結果から `DrawCommand` を生成する論理描画層。                                   |
| **engine::bridge**         | `src/engine/bridge/` {`text`, `audio`}                                                      | engine と platform の境界となる port（trait）定義。text 計測・音声再生の抽象。            |
| **platform::renderer**     | `src/platform/renderer/` {`gpu`, `glyph/`, `text/`, `image`, `scroll_bar`, `text_measurer`} | GPU 抽象（`wgpu` ベース）。実際の描画実行、フォント・テクスチャ管理。                     |
| **platform::network**      | `src/platform/network/`                                                                     | TCP/TLS 通信、HTTP 処理、キャッシュ、Cookie 管理（別プロセス也可能）。                    |
| **platform::system**       | `src/platform/system/` {`app`, `shell`}                                                     | OS ウィンドウとイベントループ (`winit`) の管理。`shell` が `BrowserHost` port。           |
| **platform::io**           | `src/platform/io/`                                                                          | OS 依存の入出力抽象。ファイル・設定管理など。                                             |
| **platform::audio**        | `src/platform/audio/`                                                                       | サウンド再生（`cpal` / `symphonia` ベース）。`PlatformAudioSink` が engine へ実装を提供。 |

## 3. 簡単な実行フロー

層をまたぐ大まかな流れです。
各段階の詳しい処理は [rendering-pipeline.md](./rendering-pipeline.md) を参照してください。

```mermaid
sequenceDiagram
    participant Shell as platform::system::App
    participant UI as browser::core (Tab/WebView)
    participant Net as platform::network
    participant Engine as engine (html/css/JS/layouter)
    participant Draw as engine::renderer_model + BrowserRenderer
    participant Sink as platform::renderer::DrawSink

    Shell->>UI: WindowEvent
    UI->>Net: FetchRequest
    Net-->>UI: HTML / サブリソース
    UI->>Engine: DOM、CSS、スクリプト、レイアウトタスク
    Engine-->>UI: InfoNode + LayoutNode
    UI->>Draw: レイアウト結果
    Draw-->>UI: Vec<DrawCommand>
    UI->>Sink: upload / present
    Sink-->>Shell: ウィンドウに表示
```

ウィンドウイベントと再描画の詳細は [render-process-flow.md](./render-process-flow.md)、
GPU 側の処理は [renderer.md](./renderer.md) を参照してください。

## 4. 依存方向と逆転依存

依存は内側（ドメインコア）に向かって張られます。

```
browser  →  platform  →  engine
   └──────────────────→  engine
```

- `engine` は最内層（ドメインコア）。外部クレートと Rust std のみに依存し、I/O は行いません。
- `platform`（アダプタ）は `engine` を参照してよい。engine が宣言した port を実装し、engine のデータ型を利用します。
- `browser`（オーケストレーション）は `platform` と `engine` の両方を参照してよい。
- 逆方向の参照は禁止。特に `engine` は `platform` を、`platform` は `browser` を参照しません。
- 循環依存は禁止。

> [!NOTE]
> `engine`層は`platform`層を参照しません
> `platform`層も `browser` 層を参照しません

### 依存方向図

```
┌─────────────────────┐
│ browser::core       │
│ (app, tab, command) │
└──────┬───────┬──────┘
       │       │
       ▼       │
┌──────────────┴──────┐
│ platform            │
│ (renderer, network, │
│  system, io, audio) │
└──────────┬──────────┘
           ▼
┌─────────────────────┐
│ engine              │
│ (html, css, layouter,│
│  renderer_model     │
│  tree, input, ui,   │
│  bridge)            │
└─────────────────────┘
```

- 矢印は依存方向を示す
- 外側の層が内側を参照する。コアはクレート内部の何にも依存しない
- `engine` は `platform` に依存しません。外部クレートと Rust std のみに依存します。
- `platform` は `engine` に依存します（port の実装と共有データ型）。

### 境界には「下位層が所有する型」だけを渡す

上位層から下位層へ何かを渡すとき、その型は下位層が所有するものでなければなりません。
そうでないと、下位層が上位層の内部構造を知ることになり、依存が逆転します。

境界は port（trait）として定義し、具象実装は下位層に、注入は上位層から行います。

| port                                                    | 定義する層 | 実装する層                | 注入する層                      |
| ------------------------------------------------------- | ---------- | ------------------------- | ------------------------------- |
| `engine::bridge::text::TextMeasurer`                    | engine     | platform                  | browser                         |
| `engine::bridge::audio::AudioSink` / `AudioSinkFactory` | engine     | platform                  | browser（`LayoutTask` 経由）    |
| `platform::system::shell::BrowserHost`                  | platform   | browser                   | browser（`App::new`）           |
| `platform::renderer::draw_sink::DrawSink`               | platform   | platform（`GpuRenderer`） | platform（`WindowState::sink`） |

`platform::system::App` は `BrowserApp` を **所有せず**、`Box<dyn BrowserHost>` を所有します。
ウィンドウの中身を `BrowserUi` として渡す代わりに、window geometry（`WindowGeometry`）だけを渡します。

### 描画は `DrawSink` 越しにだけ届く

browser 層は `DrawCommand` を生成するだけで、**それを実際に描画するのは sink の役目**です。
`&mut GpuRenderer` をコールチェーンで渡すのではなく、`&mut dyn DrawSink` を渡します。
これにより browser 層は「描画が wgpu の surface 上で行われる」という前提を知らずに済み、
`WindowState::sink` を差し替えるだけで offscreen / remote / 記録用 sink に切り替えられます。

`upload`（記録・アップロード）と `present`（描画・提示）が分かれているのは、
提示せずに記録だけを行う sink を作れるようにするためです。

### 機械的な検証

上記ルールは `scripts/check_layering.sh` で検査し、CI でも実行されます。
違反参照（doc コメントを含む）を検出すると非 0 で終了します。

## 5. 関連ドキュメント

- [rendering-pipeline.md](./rendering-pipeline.md): ページ読み込みから描画命令生成まで
- [render-process-flow.md](./render-process-flow.md): イベントループと再描画
- [renderer.md](./renderer.md): GPU レンダラと `DrawSink`
- [components.md](./components.md): `engine::ui` のカスタムコンポーネント
- [DEVELOP.md](./DEVELOP.md): 開発用コマンド
- [site-compatibility.md](./site-compatibility.md): 実サイトでの確認状況

<!--
イベントは上位層から下位層へ伝播し、下位層に上位を参照させず、必要な場合は Callback / Channel を利用
-->
