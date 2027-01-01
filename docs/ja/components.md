# コンポーネントアーキテクチャ（`engine::ui`）

## 1. 概要

`engine::ui` は、HTML の置換要素（`<button>`、`<img>`、`<input>`、`<select>` など）の
レイアウト、描画、入力を担当する層です。

通常の要素は `engine::layouter` が `InfoNode` / `LayoutNode` を作り、
`engine::renderer_model` が `DrawCommand` を作ります。
置換要素は `CustomNode` トレイトを実装し、`CustomNodeBridge` を通してレイアウトエンジンにつながります。

ページ全体の流れは [rendering-pipeline.md](./rendering-pipeline.md)、
層の構成は [architecture.md](./architecture.md) を参照してください。

## 2. モジュール構成

```
src/engine/ui/
├── mod.rs
├── custom_node.rs
└── components/
    ├── mod.rs
    ├── custom_node_bridge.rs
    ├── inline_cache.rs
    ├── registry.rs
    ├── audio.rs
    ├── button.rs
    ├── canvas.rs
    ├── image.rs
    ├── input_checkbox.rs
    ├── input_hidden.rs
    ├── input_radio.rs
    ├── input_range.rs
    ├── input_text.rs
    ├── input_text_types.rs
    └── select.rs
```

`engine::ui/mod.rs` は主なモジュールを再公開します。
`engine/layouter/builder/mod.rs` は `ComponentRegistry::new()` を使い、タグ名からコンポーネントを作ります。

## 3. コア概念

### 3.1 `CustomNode` トレイト（`custom_node.rs`）

すべてのコンポーネントが実装するトレイトです。
`Debug + Send + Sync + 'static` を要求します。

| メソッド                                                        | 役割                                                                 |
| --------------------------------------------------------------- | -------------------------------------------------------------------- |
| `draw_sized(cmd_buf, text_style, text_flow_style, style, size)` | 必須。解決済みの content-box サイズで描画する                        |
| `draw(cmd_buf, text_style, text_flow_style)`                    | フォールバック。既定は固有サイズと既定スタイルで `draw_sized` を呼ぶ |
| `popup(text_style, text_flow_style) -> Option<Popup>`           | 開いているポップアップ（選択肢など）を返す                           |
| `intrinsic_size() -> ContentSize`                               | CSS サイズ未指定時の content-box サイズ                              |
| `preserves_intrinsic_aspect_ratio() -> bool`                    | 片側のサイズ指定からもう片側を固有比で決めるか                       |
| `has_ratio_only() -> bool`                                      | サイズは無いが、縦横比だけを持つか（SVG など）                       |
| `accepts_text_input() -> bool`                                  | キーボード・IME 入力を受け付けるか                                   |
| `set_focused(bool)` / `is_focused()`                            | フォーカス状態                                                       |
| `handle_text_input(InputTextEvent) -> bool`                     | テキスト編集イベントを処理する                                       |
| `is_composing()` / `composition_rect()`                         | IME 変換中かどうかと、変換中下線の矩形                               |
| `on_popup_pointer_event(PointerEvent) -> bool`                  | ポップアップ内のポインタイベントを処理する                           |
| `dismiss_popup()`                                               | ポップアップを閉じる                                                 |
| `on_pointer_event(PointerEvent) -> bool`                        | 通常のポインタイベントを処理する                                     |
| `set_hovered(bool)` / `is_hovered()`                            | ホバー状態                                                           |
| `set_checked(bool)`                                             | チェック状態を外部から設定する                                       |
| `needs_repaint() -> bool`                                       | 前回の確認以降に表示が変わったか（フラグを消費する）                 |
| `role()` / `label()` / `value()`                                | アクセシビリティ情報と現在値                                         |
| `is_disabled() -> bool`                                         | 無効化されているか                                                   |

描画命令は **content-box 座標系**で出します。`(0, 0)` は content-box の左上です。
位置合わせは親の transform / clip が行います。

`draw_sized` が主経路です。CSS サイズと解決済みスタイルが渡されます。
`draw` は CSS 情報を使わない場合のフォールバックです。

### 3.2 レイアウトブリッジ（`custom_node_bridge.rs`）

`CustomNodeBridge` は `ui_layout::CustomLayouter` を実装し、`CustomNode` を `ui_layout` に接続します。
ビルド時に解決済みの `ui_layout::Style` を保持し、`display.outer` に応じて次の結果を返します。

| `display.outer` | 返す `LayoutBox`                  |
| --------------- | --------------------------------- |
| `Block`         | `LayoutBox::BlockBox(BoxModel)`   |
| `Inline`        | `LayoutBox::InlineBox(InlineBox)` |
| `None`          | `LayoutBox::None`                 |

`measure()` はどの display 値でも動作し、flex のサイズ計算と auto height に使われます。
レイアウト結果は `LayoutChild::Custom(CustomChild)` としてツリーに保存され、
描画とヒットテストは `LayoutChild::custom_result()` から読み取ります。

### 3.3 サイズ解決（`inline_cache.rs`）

`resolve_border_box_size` は、CSS の `width` / `height`、`box-sizing`、`aspect-ratio`、
`min` / `max` 制約、固有サイズから border-box サイズを求めます。
内部の content-box 計算は `ui_layout` に任せ、padding と border を加算します。

### 3.4 `NodeKind::Custom`（`layouter/types.rs`）

置換要素はレイアウトツリー上で次のように表されます。

```rust
NodeKind::Custom {
    node: Arc<dyn CustomNode>,
    scroll_x: bool,
    scroll_y: bool,
    scroll_offset_x: f32,
    scroll_offset_y: f32,
    style: ContainerStyle,
    layout_style: ui_layout::Style,
    text_style: TextStyle,
    text_flow_style: TextFlowStyle,
}
```

## 4. ビルドから描画まで

```
HTML DOM
  │ builder/mod.rs が ComponentRegistry でタグを判定
  ▼
コンポーネント生成（Arc<dyn CustomNode>）
  │ CustomNodeBridge::new / new_content
  ▼
LayoutNode + InfoNode（NodeKind::Custom）
  │ ui_layout::LayoutEngine::layout
  ▼
配置結果（LayoutBox + CustomChild）
  │ renderer_model::box_model::generate_draw_commands
  ├─ ブロック: draw_sized(cmd_buf, text_style, text_flow_style, layout_style, size)
  ├─ インライン: custom_result() の box と span からサイズを求めて draw_sized
  └─ 開いた popup: ページ内容の上に重ねて描画
  ▼
Vec<DrawCommand> → platform::renderer
```

## 5. 入力フロー（`engine::input`）

`hit_test()` は `LayoutNode` と `InfoNode` からヒットパスを求めます。
対象が `NodeKind::Custom` なら、ポインタ・キーボード・IME のイベントを `CustomNode` へ渡します。

```
キー / IME / ポインタ
  ▼ engine::input
  ▼ hit_test → NodeKind::Custom
  ├─ focus_text_input → set_focused
  ├─ dispatch_text_input → handle_text_input
  ├─ dispatch_pointer → on_pointer_event
  └─ popup 表示中 → on_popup_pointer_event / dismiss_popup
  ▼ 各コンポーネントの状態更新
```

`InputTextEvent` と `PointerEvent` はプラットフォーム非依存の値です。
`engine` は `platform` を参照しません。

## 6. コンポーネント一覧

`ComponentRegistry::new()` が登録するタグは `audio`、`button`、`canvas`、`img`、`input`、`select` です。
`input` は `type` 属性に応じて内部で実装を選びます。

| コンポーネント           | ファイル            | 主な用途                                           |
| ------------------------ | ------------------- | -------------------------------------------------- |
| `AudioComponent`         | `audio.rs`          | `<audio>` の再生状態と操作 UI                      |
| `ButtonComponent`        | `button.rs`         | `<button>`、`<input type="button\|submit\|reset">` |
| `CanvasComponent`        | `canvas.rs`         | `<canvas>` の 2D 描画内容                          |
| `ImageComponent`         | `image.rs`          | `<img>`。画像が無い時は alt を表示                 |
| `InputTextComponent`     | `input_text.rs`     | テキスト入力、IME、キャレット、フォーム送信        |
| `InputCheckboxComponent` | `input_checkbox.rs` | `<input type="checkbox">`                          |
| `InputRadioComponent`    | `input_radio.rs`    | `<input type="radio">`                             |
| `InputRangeComponent`    | `input_range.rs`    | `<input type="range">`                             |
| `InputHiddenComponent`   | `input_hidden.rs`   | `<input type="hidden">`。描画しない                |
| `SelectComponent`        | `select.rs`         | `<select>` と選択肢ポップアップ                    |

主な性質は次のとおりです。

- `ButtonComponent`: hover / press 状態を持ち、`needs_repaint` で再描画を要求します。
- `ImageComponent`: 固有サイズと縦横比を持ち、CSS 制約をサイズ解決へ任せます。
- `InputTextComponent`: `InputTextState` で value、キャレット、preedit、undo/redo を管理します。
  編集結果は書き戻しコールバックで DOM へ返します。
- `SelectComponent`: 開いた選択肢を `Popup` として返し、入力層がヒットテストと外側クリックの処理を行います。

## 7. 新しいコンポーネントを追加する方法

1. `components/` に `CustomNode` を実装した構造体を追加します。
2. `components/mod.rs` にモジュール宣言を追加します。
3. `registry.rs` の `ComponentRegistry::new()` にファクトリを登録します。
   タグの一覧と生成はファクトリが担当するため、`builder/mod.rs` の変更は不要です。
4. 必要なら `CustomNodeContext` から属性、計測器、画像、書き戻しコールバックを受け取ります。
5. `NodeKind::Custom` の描画と入力は既に共通処理があるため、通常は追加変更が不要です。

## 8. 設計上の注意点

- コンポーネントは自身の content-box だけを描き、位置は親の transform に任せます。
- `CustomNode` は `Send + Sync` を実装する必要があります。
- `engine` は `platform` を参照しません。入力と計測はトレイトや値型で抽象化します。
- `ui_layout` は git 依存でリビジョン固定です。不用意に更新しません。

## 9. 関連ドキュメント

- [rendering-pipeline.md](./rendering-pipeline.md): ページ読み込みから描画命令生成まで
- [architecture.md](./architecture.md): 層の構成と依存方向
- [renderer.md](./renderer.md): `DrawCommand` を GPU で描く層
- [render-process-flow.md](./render-process-flow.md): イベントループと再描画
