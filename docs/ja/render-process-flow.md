# ウィンドウループと描画フロー

この文書は、OS のイベントループから画面表示までの流れを説明します。
ページの読み込み、CSS、スクリプト、レイアウトの詳細は [rendering-pipeline.md](./rendering-pipeline.md) を参照してください。
GPU 内部の描画処理は [renderer.md](./renderer.md) を参照してください。

## 1. 起動

```rust
let mut tab = Tab::default();
tab.navigate("resource:///test/test.html".parse()?);

let mut browser = BrowserApp::default();
browser.set_default_ui(BrowserUi::with_tab(tab));
browser.run()?;
```

`BrowserApp::run()` は `platform::system::App` を作り、`winit` のイベントループを開始します。
`platform::system::App` は `BrowserHost` トレイトを通して `BrowserApp` と通信します。

```
main
 └─ BrowserApp::run
     └─ platform::system::App::new(Box<dyn BrowserHost>)
         └─ EventLoop::run_app
             └─ App::resumed
                 ├─ GpuRenderer::new(window, font_path)
                 └─ BrowserHost::open_window(window_id, geometry, ...)
```

## 2. イベントループの流れ

```
OS / winit
  │ WindowEvent
  ▼
platform::system::App::window_event
  └─ BrowserHost::handle_window_event(window_id, event, sink)
       └─ BrowserApp::handle_window_event
            ├─ BrowserUi::handle_window_event
            │    ├─ 入力、スクロール、リサイズ、IME を処理
            │    └─ RedrawRequested なら BrowserUi::redraw
            └─ BrowserApp::tick
                 ├─ ネットワーク結果を取り込む
                 ├─ BrowserUi::tick で全タブを進める
                 └─ 取得要求を BrowserResourceLoader へ送る
  │ ShellCommand
  ▼
App が ShellCommand に応じて処理
  ├─ RequestRedraw -> window.request_redraw()
  ├─ RenameWindowTitle -> window.set_title(...)
  ├─ SetCursorIcon / SetImeAllowed
  ├─ OpenNewWindow -> create_window(...)
  └─ Exit -> ウィンドウを閉じる
```

`platform::system::App` は `BrowserCommand` ではなく、`platform` 層が定義する `ShellCommand` だけを扱います。
この境界があるため、イベントループは `browser` 層の型を知りません。

## 3. 再描画のきっかけ

再描画は次のどれかで始まります。

- 入力やページの処理で `BrowserCommand::RequestRedraw` が返ったとき。
- OS から `WindowEvent::RedrawRequested` が届いたとき。
- `about_to_wait` で `BrowserHost::poll_window` が真を返したとき（アニメーションや音声の更新）。
- ウィンドウのリサイズや表示倍率の変更があったとき。

## 4. 1 フレームの描画

```
BrowserUi::redraw(sink)
  └─ BrowserRenderer::redraw(&mut tabs, active_tab, sink)
       ├─ BrowserRenderer::rebuild
       │    ├─ クロームの content 領域を計算
       │    ├─ Tab::draw でページの DrawCommand を生成
       │    ├─ Chrome::draw でタブバーなどを追加
       │    └─ ContextMenu::draw でメニューを追加
       ├─ DrawSink::upload(commands)
       └─ DrawSink::present()
            └─ GpuRenderer::render()（既定の sink）
```

- `Tab::draw` は必要ならビューポートサイズで再配置します。
- ページの `DrawCommand` はクリップと平行移動の中に置かれ、クロームと重なりません。
- `DrawSink::upload` は描画準備だけを行い、`present` が実際の表示を行います。
- `present` が失敗した場合はログに出し、アプリは終了しません。

## 5. ウィンドウ変更

- `WindowEvent::Resized`: `BrowserUi` が描画サイズを更新し、`sink.resize` を呼んで再描画します。
- `WindowEvent::ScaleFactorChanged`: `sink.set_scale_factor` を呼び、論理ピクセルを更新して再描画します。
- 新しいウィンドウは `ShellCommand::OpenNewWindow` から `App::create_window` で作ります。

## 6. テスト用の入口

- ヘッドレスで描画命令だけを見る場合は `examples/tests` の `dump_draw_command` などを使います（[DEVELOP.md](./DEVELOP.md)）。
- GPU を使わずに描画経路を動かす場合は、テスト用の `DrawSink` 実装を差し替えます（[renderer.md](./renderer.md)）。
- 実際のイベントループとウィンドウを含む確認は GUI 起動で行います。

## 7. 関連ドキュメント

- [rendering-pipeline.md](./rendering-pipeline.md): ページ読み込みから描画命令生成まで
- [renderer.md](./renderer.md): GPU レンダラと `DrawSink`
- [architecture.md](./architecture.md): 層の構成と依存方向
- [components.md](./components.md): `engine::ui` のカスタムコンポーネント
- [DEVELOP.md](./DEVELOP.md): 開発用テストコマンド
