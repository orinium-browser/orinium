# 開発者向けドキュメント

開発で使うコマンドと、各ドキュメントの入口をまとめます。
ページの流れを知りたい場合は [rendering-pipeline.md](./rendering-pipeline.md) から読んでください。

## ドキュメント一覧

| ドキュメント                                       | 内容                                             |
| -------------------------------------------------- | ------------------------------------------------ |
| [architecture.md](./architecture.md)               | 層の構成、依存方向、境界の port                  |
| [rendering-pipeline.md](./rendering-pipeline.md)   | ページ取得からレイアウト、描画命令生成までの流れ |
| [render-process-flow.md](./render-process-flow.md) | ウィンドウのイベントループと再描画               |
| [renderer.md](./renderer.md)                       | `platform::renderer` と `DrawSink`               |
| [components.md](./components.md)                   | `engine::ui` の置換要素コンポーネント            |
| [site-compatibility.md](./site-compatibility.md)   | 実サイトでの確認手順と現在の制約                 |

## 開発用テスト（Examples）

`examples/tests.rs` は、主要なコンポーネントを個別に確認するための開発用ツールです。
コマンド一覧は常に次のコマンドで確認してください。

```bash
cargo run --example tests help
```

コマンドごとの詳しい説明も見られます。

```bash
cargo run --example tests help dump_layoutnode
```

### 主なコマンド

| コマンド                                            | 内容                                                   |
| --------------------------------------------------- | ------------------------------------------------------ |
| `help [COMMAND]`                                    | コマンド一覧、またはコマンドの説明を表示               |
| `fetch_url <URL>`                                   | URL を取得し、ステータス、ヘッダー、本文を表示         |
| `send_request <URL>`                                | リダイレクト処理なしで HTTP/HTTPS 要求を送る           |
| `parse_dom <URL> [..]`                              | HTML を取得して DOM ツリーを表示                       |
| `parse_cssom <URL>`                                 | CSS を取得して CSSOM を表示                            |
| `parse_js <URL_OR_PATH>`                            | JavaScript の解析結果を表示                            |
| `dump_domnode <URL>`                                | HTML を取得し、インラインスクリプト実行後の DOM を表示 |
| `dump_infonode <URL>`                               | HTML と CSS から InfoNode を作り、表示                 |
| `dump_layoutnode <URL> [WIDTH HEIGHT]`              | レイアウト計算を行い、LayoutNode を表示                |
| `dump_layout_geometry <URL> [WIDTH HEIGHT]`         | ボックス、インライン span、行の描画位置を表示          |
| `dump_draw_command <URL> [WIDTH HEIGHT]`            | DrawCommand を生成して表示                             |
| `dump_relative_draw_tree <URL> [WIDTH HEIGHT]`      | transform を合成した相対座標の描画ツリーを表示         |
| `dump_absolute_draw_positions <URL> [WIDTH HEIGHT]` | transform を合成した絶対座標の描画ツリーを表示         |
| `run_layout <URL>`                                  | HTML と CSS からレイアウトを実行                       |
| `hit_test_audit <URL> [WIDTH HEIGHT [GRID]]`        | 描画結果とヒットテストの答えを比較                     |
| `bench_layout_cache <URL> [WIDTH HEIGHT]`           | セレクタマッチキャッシュの再利用を計測                 |
| `webcompat <URL>`                                   | 実サイトの読み込み状態を診断                           |

### 使用例

```bash
# DOM を解析する
cargo run --example tests parse_dom https://example.com

# レイアウト結果を見る
cargo run --example tests dump_layoutnode https://example.com

# 描画命令を見る
cargo run --example tests dump_draw_command https://example.com
```

実サイトでの確認と Chrome との描画比較は [site-compatibility.md](./site-compatibility.md) を参照してください。

## テスト

```bash
# ライブラリのテスト
cargo test --lib

# 統合テスト
cargo test
```

`tests/network_https_test.rs` は実際のネットワークを使うため、既定では実行されません。
