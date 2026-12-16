# Orinium の WPT ランナー

Orinium の WebView をページごとに別プロセスで起動し、ローカルの [Web Platform Tests](https://web-platform-tests.org/) をウィンドウなしで実行します。実行中に外部のテストサーバーへは接続しません。

## 実行方法

既定では `.local/wpt` の公式チェックアウトを使います。初回はリポジトリのルートで次のコマンドを実行してください。取得済みの場合はクローンを省略し、WPT の更新時にマニフェストを再生成してください。

```sh
git clone --depth 1 https://github.com/web-platform-tests/wpt.git .local/wpt
cd .local/wpt
python wpt manifest
cd ../..
```

引数なしで実行すると、`MANIFEST.json` のうち補助ファイルを除く全テスト URL が対象です。バリアントも個別に列挙し、未対応の形式や実行環境は `SKIP` に記録します。全件実行には時間がかかります。マニフェストがない場合は警告を表示し、HTML と Window 向けスクリプトの探索に切り替えます。

```sh
cargo run --release --example wpt -- --list
cargo run --release --example wpt -- all --json target/wpt.json
cargo run --example wpt -- css
cargo run --example wpt -- html
cargo run --example wpt -- dom
cargo run --example wpt -- css/css-sizing --filter grid --list
cargo run --example wpt -- dom/nodes/Element-remove.html
```

同梱の小規模なサンプルは `cargo run --example wpt -- --root tests/wpt` で実行できます。

手元の [WPT チェックアウト](https://github.com/web-platform-tests/wpt) を使う場合は、`resources/testharness.js` があるルートを指定します。ファイルとディレクトリはそのルートからの相対パスです。

```sh
cargo run --example wpt -- dom/nodes --root ../wpt --filter Element --limit 20
cargo run --example wpt -- css --root ../wpt --timeout-ms 65000 --json target/css.json
```

- `--list` で候補を列挙します。実行時にページを解析して対応可否を判定します。
- `--filter` はパスの部分一致で絞り込みます。`--limit` はパス順で先頭から件数を制限します。
- `--timeout-ms` は起動・描画を含めた 1 ページの上限です。通常は 15,000 ミリ秒、公式マニフェストで `timeout=long` のテストは 65,000 ミリ秒です。明示した値はどちらにも適用します。
- `--open` は従来の GUI でオンラインの CSS2 一覧を開きます。
- ランナー自体の回帰テストは `cargo test --example wpt` で実行できます。wgpu による画像比較の検証も含める場合は `cargo test --example wpt -- --include-ignored` を使います。

## 結果の読み方

`--json` ではページ単位の合計を `summary`、最上位ディレクトリ別の集計を `suites`、サブテストの合計を `subtests` に記録します。`results` にはページごとの所要時間、ステータス、メッセージ、各サブテストの名前と判定を保存します。

| 判定 | 意味 |
| --- | --- |
| PASS | 全サブテストが成功、または参照画像との比較が期待どおり |
| FAIL | アサーション失敗、未実行のサブテスト、または画像比較の失敗 |
| TIMEOUT | ハーネスの時間切れ、または親プロセスが制限時間で停止 |
| CRASH | ページを実行するプロセスが異常終了 |
| ERROR | リソース取得、スクリプトの実行、ハーネス、描画などでエラー |
| SKIP | ランナーの未対応機能や満たされていない前提条件を検出 |

サブテストの `NOTRUN` は集計時に FAIL、`PRECONDITION_FAILED` は SKIP に含め、個別の判定は JSON に残します。リファレンステストはページ数にのみ含めます。

終了コードは成功時に `0`、失敗・エラー・全件スキップ時に `1`、引数の誤り・候補なし・レポート書き込み失敗時に `2` です。テストが失敗した場合も後続のテストを実行し、指定した JSON を保存します。

## 対応範囲

- [testharness.js](https://web-platform-tests.org/writing-tests/testharness.html) の完了コールバックで結果を取得します。対象は UTF-8 の HTML、`.window.js`、`.any.js` の Window 版です。`// META: script=` の補助スクリプトも読み込みます。画面出力用の `testharnessreport.js` はランナー側で置き換えます。
- HTML 内の `<script type="module">` は WebView で実行します。ローカルの `.js` と `.mjs` には `text/javascript` を設定します。公式チェックアウトの重複インポートの検査は `cargo run --example wpt -- --filter the-script-element/module/duplicated-imports-` で実行できます。動的なサーバー応答を必要とする検査は対象外です。
- Test262 は WPT のレポーターと補助スクリプトを利用します。モジュール、raw 実行、エラー発生段階の区別を必要とする負例は `SKIP` にします。
- HTML のクラッシュテストは読み込みからオフスクリーン描画まで処理します。
- [リファレンステスト](https://web-platform-tests.org/writing-tests/reftests.html) は HTML の参照先が 1 件の `rel=match` または `rel=mismatch` に対応します。800×600、倍率 1 で Orinium の wgpu レンダラーを使い、全ピクセルを比較します。利用可能な wgpu アダプターが必要です。比較失敗時は `--artifacts` で指定したディレクトリのテストパス配下に `actual.png` と `reference.png` を保存します。
- 読み込み先は `http://web-platform.test:8000/` に対応するローカルファイルとデータ URL です。公式の wptserve、HTTP ヘッダーや動的レスポンス、複数オリジン、HTTPS、Worker、testdriver、バリアント、XHTML、あいまいな画像比較には未対応です。未対応の条件をすべて検出できるわけではないため、失敗の調査時はテストの前提条件も確認してください。

## 同梱ファイルの出典

このディレクトリのテスト、参照ページ、補助スクリプト、`resources/testharness.js` は [web-platform-tests/wpt の ccf39e179a](https://github.com/web-platform-tests/wpt/tree/ccf39e179acf872b818bef49e505199f1a278a9e) から取得しました。[BSD 3-Clause ライセンス](./LICENSE.md) が適用されます。
