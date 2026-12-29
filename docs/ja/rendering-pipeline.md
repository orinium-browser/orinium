# ページレンダリングパイプライン

Orinium が URL を受け取ってから画面に描くまでの流れを、フェーズごとに説明します。
対象は `src/browser/core/` と `src/engine/` の現在の実装です。

## 1. 全体の流れ

```
URL
 │
 ▼
Tab::navigate  ──►  HTML 取得（BrowserApp / ResourceLoader）
                         │
                         ▼
                    HTML パース（PageLoader::load_html）
                         │
              ┌──────────┼──────────┐
              ▼          ▼          ▼
        CSS 解決       JS 実行        画像・音声・iframe 取得
   （Batch / Incremental）（通常 / defer / module）
     CSS ワーカー        JS スレッド     ResourceLoader → デコード
              └──────────┼──────────┘
                         ▼
              DOM スナップショット（DomSnapshot）
                         │
                         ▼
              レイアウト構築（レイアウトワーカー）
              CSS カスケード → InfoNode + LayoutNode
                         │
                         ▼
              配置・スクロール・アニメーション（UI スレッド）
                         │
                         ▼
              DrawCommand 生成（renderer_model）
                         │
                         ▼
              DrawSink（GPU レンダラ）→ 画面
```

処理は 1 本の関数で最初から最後まで走るわけではありません。
`Tab::tick()` → `WebView::tick()` を繰り返し呼び、進行中の処理の結果を取り込みながら進みます。

## 2. コンポーネントの役割

`WebView` はパイプラインの入口です。内部の状態は 4 つの部品に分かれています。

| 部品               | ファイル               | 役割                                                                       |
| ------------------ | ---------------------- | -------------------------------------------------------------------------- |
| `PageLoader`       | `webview/loader.rs`    | ページ読み込みのフェーズ管理、HTML パース、CSS 適用、スクリプト実行の進行  |
| `ResourcePipeline` | `webview/resources.rs` | 画像・音声・スクリプト・iframe・`fetch()` などの取得要求の整理と結果の保持 |
| `LayoutEngine`     | `webview/layout.rs`    | レイアウト要求、レイアウト結果の適用、配置、スクロール、アニメーション     |
| `ScriptRuntime`    | `webview/script.rs`    | バックグラウンド JS スレッドとの通信、タスクの順序管理、DOM の同期         |

`WebView` 自身（`webview/mod.rs`）は、これらを順番に呼び出す調整役です。
`webview/fetch.rs` は取得結果を種類別のハンドラへ振り分けます。

外側では次の層が動きます。

- `Tab`（`browser/core/tab.rs`）: 1 タブの状態を持ち、`WebView` のタスクを `TabTask` に変換します。
- `BrowserUi`（`browser/core/ui/`）: タブ一覧、入力、クローム（タブバーなど）を管理します。
- `BrowserApp`（`browser/core/app.rs`）: ネットワーク取得の送信、結果の配送、描画の要求を行います。
- `BrowserResourceLoader`（`browser/core/resource_loader.rs`）: HTTP / HTTPS / `resource:///` / `data:` / `file:` の取得を担当します。

## 3. 1 ティックの流れ

`Tab::tick()` は毎フレーム呼ばれます。順序は次のとおりです。

1. `WebView::tick()` を呼びます。
2. `WebView::tick()` は次の順で処理します。
   1. `PageLoader::tick_page()` でページ読み込みの現在フェーズを進めます。
   2. JS スレッドから完了した結果を取り込みます（`try_apply_js_results`）。
   3. スクリプト由来の取得要求を `WebViewTask::Fetch` にまとめます。
   4. CSS `@import`、未取得の画像を取得対象にします。
   5. デコード済み画像を取り込み、必要なら再レイアウトします。
   6. 期限の来たタイマーを JS スレッドへ送ります。
   7. 完了したレイアウト結果を適用します（`try_apply_layout_results`）。
   8. スクロールイベントを JS スレッドへ送ります。
   9. レイアウト待ちが無ければ、レイアウト待ちのスクリプトとデコード済み画像の通知を解放します。
   10. フォーム操作などの DOM 書き戻しを JS スレッドへ同期します。
   11. アニメーションの現在値をサンプリングします。
   12. `load` イベントを送る条件がそろっていれば送ります。
3. 発生した `WebViewTask` を `TabTask` に変換して `BrowserUi` / `BrowserApp` へ返します。
4. 再描画が必要なら `NeedsRedraw` を返します。

`WebViewTask` には次の種類があります。

- `AskTabHtml`: 最初の HTML 取得を依頼します。
- `Fetch { url, kind }`: CSS、スクリプト、画像、音声、iframe、モジュール、`fetch()` などの取得を依頼します。
- `Navigate { url, post_body }`: フォーム送信などによるページ遷移を依頼します。
- `DevToolsRequest`: DevTools からの検査要求を転送します。

## 4. ページ読み込みのフェーズ

`PageLoader` は `PagePhase` で読み込みの進行状態を持ちます。

```
Init
 └─ AskTabHtml 発行
     ▼
BeforeHtmlParsing
 └─ HTML 到着、パース、JS 初期化
     ▼
HtmlParsed
 ├─ 初回レイアウトを要求
 ├─ 外部 CSS があれば取得要求
 │    ▼
 │  CssPending（取得・Incremental の結果待ち）
 │    ├─ Batch の結果待ち ──► CssProcessing
 │    └─ 全 CSS の結果がそろう ──► CssApplied
 └─ 外部 CSS が無ければ CssApplied
     ▼
CssApplied
 ├─ 通常スクリプト（inline / 外部）を順番に実行
 ├─ defer / module / async を並行して取得・待機
 └─ defer / module の実行と DOMContentLoaded を待つ
     ▼
ScriptApplied
 └─ スクリプト実行と待機がすべて終わる
```

### 4.1 HTML の到着とパース

`Tab::deliver_fetch` が HTML を受け取ると `Tab::on_fetch_succeeded_html` を呼びます。
`PageLoader::load_html` は次を行います。

1. URL のフラグメントからスクロール先を記録します。
2. HTML をパースして DOM を作ります。
3. スタイルシート、画像、音声、スクリプトの一覧を抜き出します。
4. スクリプトが有効なら、DOM のスナップショットを作って JS スレッドを起動します。
5. インライン CSS を CSS 解決用のリストへ入れます。
6. フェーズを `HtmlParsed` に進めます。

HTML のパースには `parse_html` を使います。パース時点で `<noscript>` の扱いが JavaScript 設定によって変わります。

### 4.2 CSS の適用

外部 CSS は取得結果が届くたびに `PageLoader::accept_stylesheet` へ渡します。
ここで `@import` を分離し、参照先の CSS も取得対象に加えます。
CSS 内の画像 URL も同時に `ResourcePipeline` へ登録します。

```
外部 CSS 到着
  │
  ▼
accept_stylesheet
  ├─ CSS 内の画像 URL を登録
  ├─ @import を分離
  ├─ @import があれば、参照先も取得（そろうまで Deferred）
  └─ @import が無ければ本文を確定
       │
       ▼
apply_stylesheet
  │
  ├─ css_strategy = Batch
  │    ├─ loaded_css に追加
  │    ├─ 全外部 CSS が届くまで待つ
  │    ├─ 全件を 1 回で CSS プロセッサへ送る
  │    └─ 結果 1 件を適用 ──► CssApplied
  │
  └─ css_strategy = Incremental
       ├─ 1 ファイルずつ CSS プロセッサへ送る
       ├─ 結果が届くたびに apply_resolved_styles_and_relayout
       └─ 全件の結果を適用 ──► CssApplied
```

適用方法は 2 通りあります。

- `Batch`: すべての外部 CSS が揃ってから、まとめて 1 回処理します。
  フェーズは `CssPending` → `CssProcessing` → `CssApplied` と進みます。
- `Incremental`: 1 ファイル届くたびに処理します。
  フェーズは `CssPending` のまま、結果が届くたびに随時適用します。

CSS の処理はバックグラウンドの CSS プロセッサに渡します。
結果が返ると `LayoutEngine::apply_resolved_styles_and_relayout` が解決済みスタイルへ追加し、再レイアウトします。
動的に追加された `<style>` / `<link>` は `CssSink::Dynamic(node_id)` として扱います。
この場合は 2 方式を通らず、すぐに再解決と再レイアウトを行い、`load` イベントを返します。

### 4.3 スクリプトの実行

CSS の適用が終わると `PageLoader::advance_classic_scripts` がスクリプトを順に処理します。
スクリプトは種類ごとに取得と実行のタイミングが異なります。

```
advance_classic_scripts
  │
  ├─ 最初に一度だけ: 非ブロッキング（defer / async / module）の取得を開始
  │
  ├─ 通常スクリプト（属性なし）
  │    ├─ inline: そのまま JS スレッドへ送り、次のスクリプトへ進む
  │    └─ 外部: 取得を開始して停止
  │         └─ 到着後、順番が合わなければ破棄、合えば実行して次へ進む
  │
  ├─ 外部 defer
  │    ├─ 先に取得を開始
  │    ├─ 到着したら実行タスクを index ごとに保留
  │    └─ 通常スクリプトが終わった後、文書順に実行
  │
  ├─ module（通常は Defer 扱い。async 属性があれば Async）
  │    ├─ JS スレッドへ LoadModule を送る
  │    │    └─ 依存モジュールは JsModule 取得で解決
  │    ├─ Defer なら結果を index ごとに保留
  │    ├─ Defer なら通常スクリプトの後、文書順に実行
  │    └─ Async なら準備できた時点で、順番を待たずに実行
  │
  ├─ async（async 属性あり）
  │    ├─ 先に取得を開始
  │    └─ 到着した時点で、順番を待たずに実行
  │
  ├─ import map
  │    └─ JS スレッドへ登録
  │
  └─ 保留中の defer / module がすべて終わったら
       ├─ DOMContentLoaded を送る
       └─ ScriptApplied へ進む
```

- 通常の外部スクリプトは取得を要求し、到着まで後続のスクリプトを止めます。
- `defer` / `module` のスクリプトは先に取得を始め、通常スクリプトの後に文書順で実行します。
- `module` は通常 `Defer` として扱い、依存モジュールを `FetchKind::JsModule` で取得します。`async` 属性がある場合は `Async` として扱います。
- `async` スクリプトは取得後、実行順を待たずに実行します。
- インラインスクリプトはそのまま JS スレッドへ送ります。
- import map はモジュール解決の設定として JS スレッドへ登録します。
- 動的に追加されたスクリプトは `ResourcePipeline::schedule_dynamic_scripts` が取得と実行を管理します。

JS は別スレッドで動き、UI スレッドとはコマンドと結果をチャネルでやり取りします。
JS が DOM を変更した場合は、結果と一緒に DOM スナップショットが返ります。
UI スレッドはこれを受け取り、DOM のバージョンとインラインスタイルの変更を見て、再レイアウトが必要か判断します。

## 5. 取得と配送

取得要求は次の経路を通ります。

```
WebView::tick
  └─ WebViewTask::Fetch
       └─ Tab::tick → TabTask::Fetch
            └─ BrowserUi::tick
                 └─ BrowserApp::tick → BrowserResourceLoader
                      │
                      ▼
               ネットワーク／ローカル読み込み
                      │
                      ▼
BrowserApp::handle_network_messages
  └─ BrowserUi::deliver_fetch
       └─ Tab::deliver_fetch
            ├─ HTML / FormPost / JavaScript: Tab が処理
            └─ その他: WebView::on_resource_fetched(_failed) が振り分け
```

`Tab::deliver_fetch` は取得時の世代番号を確認します。
ページ遷移が起きた後に古いページの取得結果が届いても、その結果は捨てます。

`FetchKind` の主な種類は次のとおりです。

| 種類                                          | 主な処理先                                             |
| --------------------------------------------- | ------------------------------------------------------ |
| `Html`, `FormPost`                            | HTML パースとページ読み込みの再開                      |
| `Css`                                         | 外部 CSS の適用、`@import` 解決                        |
| `CssImport`                                   | `@import` 先 CSS の適用                                |
| `Script`, `JsModule`                          | スクリプトの実行またはモジュール解決                   |
| `DynamicScript`, `DynamicCss`, `DynamicImage` | JS が追加した要素の読み込み                            |
| `Image`                                       | 画像デコーダへ渡し、完了後に再レイアウト               |
| `Audio`                                       | 音声データとして保持                                   |
| `Iframe`                                      | iframe 用の独立した文書を作成し、JS とレイアウトへ渡す |
| `JavaScript`                                  | `fetch()` の応答。CORS 判定の後 JS スレッドへ返す      |

画像のデコードはバックグラウンドで行われます。
デコードが終わると `ResourcePipeline::try_apply_decoded_images` が取り込み、レイアウトを更新します。

## 6. レイアウト

レイアウトは大きく 2 段階です。

### 6.1 バックグラウンドでのツリー構築

`LayoutEngine::update_layout` が DOM のスナップショットを作り、`LayoutProcessor` に渡します。

1. DOM が変わっていなければ、キャッシュ済みの `DomSnapshot` を使い回します。
2. メディア環境（ビューポート、カラースキーム）、解決済みスタイル、画像、音声、インタラクション状態などを `LayoutTask` にまとめます。
3. レイアウトワーカーが CSS のカスケード、テキスト計測、テーブルレイアウトなどを行い、`InfoNode` と `LayoutNode` を作ります。
4. 新しいタスクが来た場合、ワーカーは古いタスクの作業を飛ばして最新のタスクだけを処理します。
5. 結果はバージョン付きで UI スレッドへ返ります。

`LayoutProcessor` は、ワーカー側で CSS のルール集合とセレクタマッチ結果をキャッシュします。
同じスタイル版本・DOM 版本の間は再利用されます。

### 6.2 UI スレッドでの配置と仕上げ

`try_apply_layout_results` が新しい結果を受け取ると、次を行います。

1. 古いレイアウトからスクロール位置を引き継ぎます。
2. `InfoNode` と `LayoutNode` を保持します。
3. `GeometryHub` と描画の更新フラグを進めます。
4. 配置（`position_layout_if_needed`）を実行します。
5. グリッド、インライン、テーブル、テキスト、アンカー配置の補正を行います。
6. ジオメトリを JS スレッドへ通知します（`JsLayoutMetrics`）。

スクロール、ウィンドウサイズ変更、色スキーム変更、ホバー・クリック状態の変化も再レイアウトのきっかけになります。

## 7. 描画

再描画が必要になると、`BrowserRenderer::rebuild` が呼ばれます。

1. アクティブなタブの `Tab::draw` を呼びます。
2. `Tab::draw` は必要ならビューポートサイズで再配置します。
3. `renderer_model::generate_draw_commands` が `LayoutNode` と `InfoNode` から `Vec<DrawCommand>` を作ります。
4. クロームとコンテキストメニューのコマンドを前後に追加します。
5. コマンドを `DrawSink::upload` へ渡し、`DrawSink::present` で画面に出します。

`DrawCommand` は矩形、テキスト、画像、パス、クリップ、変形などの抽象的な描画命令です。
`browser` 層は GPU の実装を知りません。実際の描画は `platform::renderer` 側の `DrawSink` 実装が行います。

## 8. 入力と DOM の書き戻し

マウス・キーボード・スクロールの入力は `BrowserUi` から `Tab`、`WebView` へ渡ります。

- クリックやポインタ移動はヒットテストで対象の DOM ノードを求めます。
- 対象があれば、ホバー・アクティブ状態を更新し、必要なら再レイアウトします。
- JS のイベントハンドラがあれば、DOM id を付けて JS スレッドへ `Click` や要素イベントを送ります。
- フォームの値変更など UI 側で起きた DOM 変更は、書き戻しキューを通じて JS スレッドへ送ります（`UpdateDom`）。
- JS 側の変更は結果の DOM スナップショットとして戻り、UI 側の DOM を更新します。

スクロール位置の変化は `scroll` イベントとして JS スレッドへ通知します。
URL のフラグメント移動は、レイアウト完了後にスクロール位置へ反映します。
アニメーションは `AnimationRuntime` が現在値を計算し、レイアウトへ上書き値として渡します。

## 9. ナビゲーションと後始末

`Tab::navigate` や `WebView::load_url` が呼ばれると、現在のページ状態を破棄します。

- `PageLoader::reset_for_navigation`: フェーズ、DOM、CSS、スクリプト一覧を初期化します。
- `ResourcePipeline::reset_for_navigation`: 取得待ちの一覧を消します。
- `LayoutEngine::reset`: レイアウト結果、キャッシュ、スクロール位置などを初期化します。
- `ScriptRuntime::teardown`: JS スレッドを停止します。
- タブの世代番号を進め、古い取得結果を無視できるようにします。

フォーム送信などスクリプトからの遷移は `WebViewTask::Navigate` として `Tab` に戻り、同じ手順で新しいページの読み込みを始めます。

## 10. デバッグと計測の入口

- `WebView::is_ready_for_snapshot`: スクリプト、取得、画像デコード、レイアウトがすべて落ち着いたか確認できます。テストの待ち合わせに使います。
- `WebView::inspect` / `Tab::inspect`: DevTools から DOM、レイアウト、スタイルなどを調べます。
- `WebView::set_js_tracing`: JS の実行トレースを収集します。
- `PageLoader` と `LayoutEngine` は `perf_scope!` / `profile_log!` で HTML パース、DOM スナップショット、スタイル解決などの時間を記録します。
- `examples/tests` の開発用ハーネスで、ヘッドレスに DOM パース、レイアウト、描画を確認できます。

## 11. 関連ファイル

層の構成と依存方向は [architecture.md](./architecture.md) を参照してください。
GPU 描画の詳細は [renderer.md](./renderer.md)、
置換要素のコンポーネントは [components.md](./components.md)、
開発用コマンドは [DEVELOP.md](./DEVELOP.md) を参照してください。

| ファイル                                 | 内容                                                                         |
| ---------------------------------------- | ---------------------------------------------------------------------------- |
| `src/browser/core/webview/mod.rs`        | `WebView`、`WebViewTask`、`FetchKind`、`PagePhase`、ティック処理             |
| `src/browser/core/webview/loader.rs`     | `PageLoader`、HTML パース、CSS / スクリプト進行、CSS import 解析             |
| `src/browser/core/webview/resources.rs`  | `ResourcePipeline`、取得要求の整理、画像デコード待ち                         |
| `src/browser/core/webview/layout.rs`     | `LayoutEngine`、スナップショットキャッシュ、配置、スクロール、アニメーション |
| `src/browser/core/webview/script.rs`     | `ScriptRuntime`、JS スレッドとの送受信                                       |
| `src/browser/core/webview/fetch.rs`      | 取得結果の振り分け                                                           |
| `src/browser/core/tab.rs`                | `Tab`、`TabTask`、取得結果の受け取りと配送                                   |
| `src/browser/core/ui/mod.rs`             | `BrowserUi`、入力処理、取得タスクの集約                                      |
| `src/browser/core/ui/renderer.rs`        | クロームとページの描画、`DrawSink` への送信                                  |
| `src/browser/core/app.rs`                | ネットワーク要求の送信と結果の配送                                           |
| `src/engine/layouter/processor.rs`       | レイアウトワーカー                                                           |
| `src/engine/renderer_model/box_model.rs` | `DrawCommand` 生成                                                           |
| `src/engine/js/processor.rs`             | JS スレッドのタスク処理                                                      |

## 12. 関連ドキュメント

- [architecture.md](./architecture.md): 層の構成と依存方向
- [render-process-flow.md](./render-process-flow.md): ウィンドウのイベントループと再描画
- [renderer.md](./renderer.md): GPU レンダラと `DrawSink`
- [components.md](./components.md): `engine::ui` のカスタムコンポーネント
- [DEVELOP.md](./DEVELOP.md): 開発用コマンドとテスト
- [site-compatibility.md](./site-compatibility.md): 実サイトでの確認と制約
