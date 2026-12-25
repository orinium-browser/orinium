<h1 align="center">Orinium Browser</h1>

<div align="center">
  <a href="./LICENSE" target="_blank"><img src="https://img.shields.io/github/license/orinium-browser/orinium" alt="Github license" /></a>
  <img alt="Static Badge" src="https://img.shields.io/badge/rustc-1.87%2B-blue">
  <a href="https://github.com/orinium-browser/orinium/actions" target="_blank"><img src="https://github.com/orinium-browser/orinium/actions/workflows/rust.yml/badge.svg" alt="Action Rust" /></a>
  <br>
  <a href="https://deps.rs/repo/github/orinium-browser/orinium" target="_blank"><img src="https://deps.rs/repo/github/orinium-browser/orinium/status.svg" alt="dependency status" /></a>
  <a href="https://deepwiki.com/orinium-browser/orinium" target="_blank"><img src="https://deepwiki.com/badge.svg" alt="Ask DeepWiki" /></a>
  <a href="https://discord.gg/2zYbEnMC5H" target="_blank"><img src="https://img.shields.io/badge/Discord-5865F2?style=flat&logo=discord&logoColor=white" alt="Discord server" /></a>
</div>

<a href="./README.en.md" align="center">English</a>

> [!NOTE]
> このプロジェクトは現在開発中です。まだ現代的なブラウザには及びませんが、基本的な Web ページを表示できる程度には動作します。

> [!TIP]
> 以下にコードのドキュメントがあります。常に、dev ブランチの最新を保っています。
>
> https://orinium-browser.github.io/orinium/orinium_browser/

## Web を特定企業の実装から分離する

Orinium は、Webを特定企業の実装や方針に依存しない、ユーザーと開発者が制御できるオープンな実行環境へ戻すことを目指すブラウザエンジンです。

現在、多くのブラウザは Chromium に依存しています。Chromium は優れたオープンソースプロジェクトですが、一つの実装が Web 全体の事実上の基準になることは、Web の多様性や独立性に影響を与えます。

ブラウザエンジンが単一の方向へ集中すると、Web 標準の解釈、非標準機能の普及、将来の技術選択が一つの組織の判断に大きく左右される可能性があります。

Orinium は、Google を排除するためのプロジェクトではありません。特定企業による支配点を作らず、Web が誰でも参加でき、誰でも改善できるオープンな技術基盤であり続けることを目指します。

## 拡張機能形式

将来的にこのブラウザエンジンは拡張機能をサポートします。現在サポート予定の形式は、

- Orinium 独自の形式
- Firefox addon
- Chromium manifest v2（部分的）

です。これらの機能のサポートは他のブラウザとの互換性を保つのに役立ち、またこのブラウザに適した独自の機能でより良いユーザーエクスペリエンスを提供できます。

## Run

リポジトリをクローンします。

```bash
git clone https://github.com/orinium-browser/orinium.git
cd orinium
```

Cargo を使って実行可能です。

```bash
cargo run
```

### 使い方

URL を指定して、以下のようにコマンドを実行します。

```bash
cargo run [URL]
```

引数を空にすると、URL に [`resource:///test/test.html`](./resource/test/test.html) が指定されたものとして読み込まれます。

### 開発用テスト

開発用の test harness が `examples/tests.rs` にあります。

```bash
# コマンド一覧を表示
cargo run --example tests help

# URLを指定してDOMをパース
cargo run --example tests parse_dom https://example.com
```

### セキュリティ監査

リポジトリのルートで `cargo security-audit` を実行すると、ブラウザの `Cargo.lock` を [RustSec](https://rustsec.org/) と照合し、TLS の既定設定やフレームの権限などの回帰テストを実行します。さらに、Orinium でローカルのテストページを開き、JavaScript が読める応答と拒否される応答を動的に検証します。初回はビルドとアドバイザリの取得にネットワーク接続が必要です。

```sh
cargo security-audit
cargo security-audit --dynamic-only
cargo security-audit --browser-only
cargo security-audit --dependencies-only --offline
cargo security-audit --json > target/security-audit.json
```

終了コードは合格が `0`、既知の脆弱性の検出またはテスト失敗が `1`、監査未完了または引数エラーが `2` です。[監査範囲と結果の読み方](./tools/security-audit/README.md)を参照してください。

### GitHub と X の動作確認

公開ページの HTTPS 取得と HTML 解析は、次のコマンドで個別に確認できます。外部アクセスを伴うため、通常のテスト実行ではスキップします。

```sh
cargo test --locked --test site_document_test -- --ignored --nocapture
```

この検査ではログインやページ内スクリプトの実行は行いません。フォーム送信とタイムライン形式の JSON 取得は `cargo security-audit --dynamic-only` でローカルの模擬サイトを使って確認できます。[現在の対応範囲と実用化の判定基準](./docs/ja/site-compatibility.md)を参照してください。

### Web Platform Tests

既定では `.local/wpt` の公式 WPT を全件読み込みます。初回の取得手順と対応範囲は [WPT ランナー](./tests/wpt/README.md) を参照してください。

```bash
cargo run --release --example wpt -- --list
cargo run --release --example wpt -- --json target/wpt.json
cargo run --example wpt -- --root tests/wpt
```

## 貢献

[CONTRIBUTING.md](./CONTRIBUTING.md)を参照してください。

アーキテクチャは[architecture.md](./docs/ja/architecture.md)を参照してください。

コミュニティに参加すると、他の開発者と交流したり、最新情報を入手したりできます。
Discordコミュニティは[ここ](https://discord.gg/tMGPgHFsxJ)です！

その他の開発時に目を通しておくと便利なドキュメントは[ここ](./docs/ja)にあります。
