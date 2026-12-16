# Orinium セキュリティ監査

信頼できる Orinium のチェックアウトで、リポジトリのルートから実行します。ブラウザのチェックでは、このチェックアウトのビルドスクリプトとテストコードが実行されます。

```sh
cargo security-audit
```

## 監査する範囲

- 依存関係はルートの `Cargo.lock` を [RustSec のアドバイザリ](https://rustsec.org/) とローカルで照合します。該当するパッケージ、使用中のバージョン、アドバイザリ ID、修正済みバージョンの範囲を表示します。修正済みの範囲が複数の指摘で異なる場合は、すべてを満たす更新先を選んでください。依存関係は自動更新しません。
- 保守停止などの情報は警告として集計します。レジストリから取り下げられたバージョンの照合は含まないため、CI の警告数とは異なることがあります。
- ブラウザは [対象テストの一覧](./src/browser.rs) にあるテストを実行します。TLS 証明書検証の初期値、別オリジンへのリダイレクト、キャッシュ、応答の展開上限、ファイルアクセス、オリジンの比較、子フレームへの権限継承、CORS と応答ヘッダーの公開範囲を検証します。Unix ではシンボリックリンクのテストも実行します。

監査ツールは独立した Cargo ワークスペースです。ツール自身のロックファイル、ブラウザ独自のコードやローカル依存の未報告の問題、起動後に変更した設定は依存関係の監査対象に含みません。合格は、指定した検査の範囲で問題が見つからなかったことを意味します。

## ページからセキュリティ機構を検証する

```sh
cargo security-audit --dynamic-only
```

[動的テスト](../../src/browser/core/app/security_scenarios.rs)では、各ケースで `127.0.0.1` の異なるポートに HTTP サーバーを用意します。Orinium の通常権限のタブに[テストページ](../../src/browser/core/app/security_scenarios.html)を読み込み、JavaScript の処理結果を DOM から取得します。外部のサイトや利用者の閲覧データは使いません。

| 検査 | 期待する動作 |
|---|---|
| 同一オリジン | 許可ヘッダーがなくても本文を読める |
| 別オリジンの Fetch | `Access-Control-Allow-Origin` が送信元と一致すれば読める。欠落・不一致なら拒否される |
| 応答ヘッダー | 明示した `X-Visible` は読める。未公開の `X-Hidden` と、公開リストに含めた `Set-Cookie` は読めない |
| 別オリジンへのリダイレクト | 最終応答に許可があれば転送後の本文を読める。なければ拒否される |
| XMLHttpRequest | 許可があれば本文を読める。拒否時はエラーになり、ステータスは 0 で本文は空になる |
| URL スキーム | `data:` の本文は読める。テスト用の `file:` とブラウザ内の `resource:` への要求は権限で拒否される |
| セッションとフォーム | 日本語を含むフォームを POST し、303 応答で更新された Cookie を転送先の GET にだけ引き継ぐ。`credentials: "omit"` では送信せず、後続の同一オリジンの JSON 取得では送信する |

HTTP の検査ではサーバー側で要求を観測し、通信処理が最終 URL で 200 応答を受け取ったことも確認します。拒否時は Orinium が返した理由を照合します。通信エラー、JavaScript の未実行、結果待ちのタイムアウトはいずれも失敗です。CORS の期待値は Fetch Standard の [CORS check](https://fetch.spec.whatwg.org/#cors-check) と [CORS filtered response](https://fetch.spec.whatwg.org/#concept-filtered-response-cors) を参照しています。

動的テストでは `BrowserApp`、タブ、リソースローダー、IPC チャネル、HTTP 処理、JavaScript 実行系を使います。各ケースのネットワーク処理は同一プロセスのスレッド上で実行し、ページと後続の要求で接続プールを共有します。OS のプロセス分離、TLS ハンドシェイク、未検査の入力や設定の安全性はこの結果から判断できません。

セッションの検査では、送信ボタンを押してから転送先で JSON の先頭項目が DOM に反映されるまでを追跡します。サーバー側で POST 本文、送信先、Cookie の有無を照合します。実サービスへの投稿は行いません。

## 実行オプション

| コマンド | 動作 |
|---|---|
| `cargo security-audit --dynamic-only` | ページを読み込む動的テストだけを実行 |
| `cargo security-audit --browser-only` | ブラウザの回帰テストと動的テストを実行 |
| `cargo security-audit --dependencies-only` | 公式データベースを更新して依存関係だけを照合 |
| `cargo security-audit --offline` | キャッシュ済みの情報で照合し、Cargo のテストもオフラインで実行 |
| `cargo security-audit --json` | 監査結果を標準出力に JSON で出力 |

初回はネットワークに接続して実行してください。監査ツールのビルドも含めて外部からの取得を止める場合は、初回実行後に `cargo --offline security-audit --offline` を使います。動的テストはオフラインでもループバック通信を使います。オンライン更新の失敗時は自動で古い情報に切り替えません。キャッシュがない場合や RustSec が期限切れと判定する場合は、オンラインで再実行してください。

## 結果の読み方

| 終了コード | 判定 | 意味 |
|---|---|---|
| 0 | `PASS` | 指定した検査が完了。警告だけの場合も含む |
| 1 | `FAIL` | 既知の脆弱性に該当する依存関係、またはテストの失敗あり |
| 2 | `INCOMPLETE` | データベース取得失敗、テストのビルド失敗、対象テストの削除・改名・無効化など。引数エラーも終了コードは 2 |

いずれかの検査が失敗しても、残りの検査を続けます。未完了と検出が同時に発生した場合は未完了が優先されます。JSON の `dependencies.vulnerabilities.list` と `dependencies.warnings` で依存関係の詳細を確認できます。回帰テストは `browser`、動的テストは `dynamic` の下に `passed`、`failed`、`not_run` を出力します。実行上の問題は `errors` に記録します。選択しなかった検査の値は `null` です。

## ツールの開発

```sh
cargo test --locked --manifest-path tools/security-audit/Cargo.toml
cargo fmt --manifest-path tools/security-audit/Cargo.toml --check
```
