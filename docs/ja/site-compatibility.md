# GitHub と X の動作確認

GitHub の Pull Request 作成と X のタイムライン閲覧を、Orinium を日常利用できるか判断するための操作として追跡します。実サイトではログアウト状態での公開ページの取得、JavaScript の実行、DOM の更新とレイアウトツリーの生成までを検査します。ログイン後の操作は未確認です。

この文書は実サイトでの確認方法と結果だけを扱います。
開発用の基本コマンドは [DEVELOP.md](./DEVELOP.md)、
パイプラインの仕組みは [rendering-pipeline.md](./rendering-pipeline.md)、
描画層は [renderer.md](./renderer.md) を参照してください。

## 再現できる検査

| 実行コマンド                                                                             | 確認できること                                                                                                                                                                                                                 |
| ---------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `cargo test --locked --test module_script_test`                                          | 通信を模擬した WebView で、モジュールの依存関係、Import Map、非同期の読み込み順、ストリーム、属性操作、CSS 規則の編集、URL パラメーターの反復を検査します。                                                                    |
| `cargo run --locked --example drive -- https://github.com/orinium-browser/orinium/pulls` | 公開 PR 一覧で外部スクリプトと依存モジュールを読み込み、実行エラーと DOM 更新を記録します。                                                                                                                                    |
| `cargo run --locked --example drive -- https://x.com/`                                   | X の公開トップページでログアウト画面の初期化を追跡します。                                                                                                                                                                     |
| `cargo test --locked --test site_document_test -- --ignored --nocapture`                 | [Orinium の公開 PR 一覧](https://github.com/orinium-browser/orinium/pulls)と [X のトップページ](https://x.com/)に HTTPS でアクセスし、HTTP ステータス、タイトル、初期 DOM の要素数を確認します。外部スクリプトは実行しません。 |
| `cargo security-audit --dynamic-only`                                                    | 通常権限のタブとループバック HTTP で、同一オリジンへのフォーム送信、Cookie の更新、別オリジンへの転送、Fetch、XMLHttpRequest、DOM 更新を検査します。                                                                           |
| `cargo security-audit`                                                                   | 動的テストに加えて、ブラウザのセキュリティ回帰テストと RustSec による依存関係の照合を実行します。                                                                                                                              |

`drive` はプロファイルを使わず、WebView からネットワーク処理を直接呼び出します。フォームの POST と JavaScript からの GET 以外の要求は送信しません。`skipped-write` はこの検査で止めた JavaScript の要求の件数です。`RUST_LOG=ytprobe=info` で、止めた要求のメソッドと送信先のオリジンを確認できます。`js-fetch` にはモジュールの取得要求も含まれ、成功件数を表すものではありません。終了コードが 0 でも `JS errors` と `Module script failed` に加え、目的の要素が DOM に残るかを確認してください。

[模擬サイトのテスト](../../src/browser/core/app/security_scenarios.rs)では、日本語を含むタイトルと本文を送信し、303 応答を受けて新しいページへ移動します。転送先から相対 URL で JSON を読み、先頭の項目が DOM に反映されることを確認します。サーバーは毎回新しいポートで起動し、テスト用の値だけを扱います。

## Chrome との描画比較

同じ HTML と CSS を両ブラウザに渡して差分を測ります。スクリプトと外部画像は除き、スタイルシートを HTML に埋め込んでください。Chrome ではライトモード、デバイス倍率 1、スクロールバー非表示で表示領域だけを PNG に保存します。

```powershell
cargo run --locked --example css_pixels -- page.html chrome.png target/pixels
```

Orinium は JavaScript を無効にして参照 PNG と同じ大きさで描画します。`target/pixels/orinium.png` は実際の表示、`target/pixels/diff.png` の赤い部分は RGB のうち 1 成分でも異なる画素です。標準出力で差分の数と比率を確認できます。完全一致で終了コード 0、差分があれば 1 になります。外部画像の取得は省略し、その件数を標準エラーに表示します。フォントや描画環境が異なる場合も差分に含まれます。

## 2026年12月15日の確認結果

ログアウト状態で公開ページを取得しました。通常は `DRIVE_RUN_SECS=28` を指定し、GitHub は 42 秒でも再確認しました。X は起動中にも `DRIVE_EVAL` で見出しを読み取りました。配信される JavaScript と通信状況で結果は変わります。

| ページ                | 確認できた動作と残っている問題                                                                                                                                                                                                                                                                                                         |
| --------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| GitHub の公開 PR 一覧 | React の起動後も [#190](https://github.com/orinium-browser/orinium/pull/190) と [#189](https://github.com/orinium-browser/orinium/pull/189) の見出しとリンクが残りました。`react-app` 内はリンク 10 件、ボタン 12 件で、最初の計測から 60 秒後まで 4 回確認しました。検査ツールは `collector.github.com` への POST を 1 件止めました。 |
| GitHub の PR #190     | 詳細 URL を直接開き、タイトル、コメント本文 3 件、変更ファイルへのリンクを確認しました。`relative-time` の `format`、反復処理、`pull-requests` モジュールのコンストラクターで例外が発生しました。                                                                                                                                      |
| X のトップページ      | 見出し「Happening now.」、フォーム 1 件、入力欄 2 個を DOM で確認しました。PixiByte の Symbol 修正前後の両方で、未定義の値に対して `t` を呼び出す例外がコンソールに出ました。投稿の表示は未確認です。                                                                                                                                  |

PR 一覧が消える原因は、PixiByte が `Symbol.for("react.strict_mode")` を文字列として返し、React がそれを要素名として `document.createElement()` に渡すことでした。再発を検知するため、[WebView のテスト](../../tests/module_script_test.rs)に、別モジュールから読み込んだ Symbol と HTML タグ名を判別するケースを追加しました。

### 公式 WPT の抜粋

公式 WPT の `performance-timeline/` から `po-`、`observer-buffered-false`、`supportedEntryTypes` で始まるページを実行しました。27 ページ中 13 ページが成功し、Worker 版 12 ページはスキップしました。画像の取得を記録する `po-observe.html` と `po-resource.html` は 4.4 秒でタイムアウトしました。結果を取得できたサブテストは 30 件すべて成功しました。

登録済みのカスタム要素は `new` で直接構築でき、DOM に追加してもコンストラクターは再実行されません。`document.createElement()` で作成し、基底クラスが `Reflect.construct()` を呼ぶ場合にも、元の DOM 要素を初期化できます。公式 WPT の `custom-elements/HTMLElement-constructor.html` は 12 件中 6 件が成功しました。継承先の検査、Proxy を経由した構築、登録時の `.prototype` の取得順に課題が残っています。

公式 WPT の `document.getElementsByName-` は HTML 9 ページの 27 件すべてが成功しました。XHTML 6 ページはランナーが未対応のためスキップしました。`Element.attributes` の反復、属性の値の更新と削除は WebView の回帰テストで確認しています。

URL 関連では次の公式 WPT が通りました。`url/url-setters.any.html` の条件別の 4 ページはランナーが未対応のためスキップしました。

| ページ                                     | 成功したサブテスト |
| ------------------------------------------ | -----------------: |
| `url/urlsearchparams-foreach.any.html`     |              8 / 8 |
| `url/urlsearchparams-getall.any.html`      |              2 / 2 |
| `url/url-searchparams.any.html`            |              4 / 4 |
| `url/url-setters-stripping.any.html`       |          320 / 320 |
| `url/url-setters-lone-surrogates.any.html` |              5 / 5 |

`CSSStyleSheet-constructable-cssRules.html` は規則リストの同一性を保つ検査を通過し、スタイルの適用で失敗しました。`nested-imports.html` は動的な Python 応答、`dom/nodes/attributes.html` はランナーが別オリジンと判定する URL のため完走できていません。

## Web Worker の対応範囲

- 通常の Worker と、`type: "module"` を指定したモジュール Worker に対応しています。モジュール Worker は静的な `import` と動的な `import()` を読み込めます。
- Worker の URL は `http(s)` の同一オリジン、`blob:`、`data:` に対応しています。`blob:` は作成元のオリジンを確認します。
- `importScripts` は `blob:`、`data:`、同一オリジンの `http(s)` に対応しています。モジュール Worker では `importScripts` を `TypeError` にします。
- `postMessage` の転送可能オブジェクト、`terminate()`、Worker 内の `close()`、エラーイベントの `message` に対応しています。モジュール Worker を含む Worker 内で `Worker` を作成でき、子 Worker のエラーは親の Worker オブジェクトのエラーイベントに届きます。
- `SharedWorker` は基本形に対応しています。`worker.port` と Worker 内の `onconnect` で 1 つの接続ポートを受け取ります。ただし、複数の文書や複数の接続で同じ Worker を共有することはできません。
- `ServiceWorker`、`SharedArrayBuffer` と `Atomics`、別オリジンの Worker スクリプトには対応していません。
- Worker 内では `fetch` と `XMLHttpRequest` を利用できません。
- Worker のエラーイベントは `message` を渡します。`filename`、`lineno`、`colno`、`error` は未対応です。

## メディア要素の対応範囲

- `<audio>` 要素と `new Audio(src)` に対応しています。`play()`、`pause()`、`load()` で再生を操作できます。
- `paused`、`ended`、`duration`、`currentTime`、`readyState`、`volume`、`muted` を読み書きできます。`play()` と `pause()` は `play`、`playing`、`pause` イベントを発火します。再生完了時と長さを取得した時には `ended` と `loadedmetadata` を発火します。
- 再生は描画された `<audio>` コンポーネントの音声出力を使います。文書に追加していない要素（DOM に挿入していない `new Audio(src)`）は再生できません。
- `currentTime` への代入は再生位置を移動します。長さを超える値は長さに合わせます。読み込み前の代入は位置を保持し、次の `play()` で反映します。
- `volume` と `muted` はスクリプトが読む値だけを保持します。実際の音量と消音には未対応です。
- `load()` は状態をリセットし、次の `play()` でソースを読み込み直します。
- `timeupdate`、`seeking`、`seeked`、`canplay` などのイベントには未対応です。`<video>` の再生には未対応です。`play()` は音声の再生に失敗しても Promise を拒否しません。ソースがない場合だけ `NotSupportedError` で拒否します。

## 現在の制約

- HTTP Cookie はメモリ上でオリジンごとに管理します。別オリジンへの自動転送や再起動後の復元には対応していません。`document.cookie` とネットワーク側の保存領域はまだ別です。
- `document.domain` はオリジンのホスト名を返します。このプロパティへの代入によるオリジン制限の緩和には対応していません。
- フォームの POST は同一オリジンの `application/x-www-form-urlencoded` に対応しています。ファイル添付、マルチパート送信、すべての入力制約の検証は未対応です。
- 外部モジュールの依存関係の解決と評価には未実装の部分があります。公開ページの検査では、ログイン後の UI、レイアウト、イベント処理を判定できません。
- `ReadableStream` は通常のリーダーに対応しています。バイトストリームと BYOB リーダーは未対応です。`Intl.Segmenter` は Unicode の標準の境界を使い、言語別の辞書による分割は行いません。
- `PerformanceObserver` は `mark` と `measure` に対応しています。画像やスクリプトの取得に関する `resource` は未対応です。
- `Document` と `ShadowRoot` はそれぞれ独立した `adoptedStyleSheets` の配列を保持します。シートの規則は編集できます。描画への反映と配列を直接変更した際の検証は未対応です。
- PixiByte は `Symbol()` と `Symbol.for()` の戻り値をプリミティブとして扱います。`Symbol.iterator` などの組み込みキーは従来の文字列表現を使用しています。
- Fetch は同一オリジンの応答にもヘッダーの公開制限を適用しています。独自のレスポンスヘッダーを読む統合テストではサーバーが `Access-Control-Expose-Headers` で明示的に許可しています。

## 実用化の判定基準

| 操作                      | 確認する結果                                                                                                                               |
| ------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------ |
| GitHub で差分を読む       | PR 一覧から詳細を開き、変更ファイルを切り替えて差分を読み、戻る操作で一覧に戻れる。                                                        |
| GitHub で下書き PR を作る | 検証用リポジトリで比較元と比較先を選べる。日本語のタイトルと本文を編集し、送信後に作成した PR が表示される。再読み込みで二重投稿されない。 |
| X のタイムラインを読む    | ログイン後に複数の投稿が読める。スクロールで続きが読み込まれ、投稿詳細から元の位置に戻れる。                                               |
| セッションを終了する      | ログアウト後に再読み込みや履歴移動をしても、前の利用者の非公開情報が表示されない。                                                         |

実アカウントでの検証に進む前に、Cookie の同期、オリジン間の分離、プロセス分離と TLS 検証を確認します。公開ページの検査と模擬サイトの検査は、どちらも実際の投稿やアカウント変更を行いません。
