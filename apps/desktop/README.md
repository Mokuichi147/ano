# デスクトップアプリ（macOS・Windows・Linux）

ano をデスクトップのアプリとして動かします。`ano web` の画面（[`web-ui/`](../../web-ui)）を [naui](https://crates.io/crates/naui) でそのまま動かし、ano 本体はアプリの中で動きます。サーバーを立てず、ブラウザもポートも使いません。

画面は各 OS の部品で描きます。

| OS | naui のバックエンド |
| --- | --- |
| macOS | AppKit |
| Windows | WinUI 3（Windows App SDK） |
| Linux | GTK4 / libadwaita |

macOS で動作を確かめています。Windows と Linux は naui が対応しているので同じコードで動くはずですが、まだ確かめていません。

## 起動

```sh
cargo run -p ano-desktop --release
```

実行ファイルは `ano-app` です。Linux では GTK4 と libadwaita の開発用パッケージ、Windows では Windows App SDK が要ります（[naui のドキュメント](https://github.com/Mokuichi147/naui)）。

| オプション | 既定 |
| --- | --- |
| `--config <ファイル>` | `ano` コマンドと同じ設定ファイル（`./.ano/config.toml`、無ければ OS 標準の設定ディレクトリの `config.toml`） |
| `--workspace <フォルダ>` | ホームフォルダ。セッションはこの中のフォルダを作業フォルダに選べます |

- API キーは `ano` コマンドと同じく、環境変数、カレントディレクトリの `.env`、OS 標準の設定ディレクトリの `.env` の順に読みます。macOS や Linux で Dock やランチャーから起動したときは、ログインシェルが export する変数も読みます。
- セッションは OS 標準のデータディレクトリの `app-sessions` に保存します。`ano web` の `web-sessions` とは分けているので、両方を同時に動かせます。
- 設定画面で変えた内容は、指定した設定ファイルに書きます（`ano` コマンドと共有します）。
- 設定ファイルが読めずに起動できないときは、理由と「設定ファイルを退避して起動し直す」を出します。

## iPhone / iPad アプリとの違い

画面と ano 本体は [iPhone / iPad アプリの naui 版](../ios/README.md#naui-版anonaui)と同じもの（[`apps/bridge`](../bridge)）です。iOS だけにあるのは次のものです。

- 読み上げ（tts-server）と、キーチェーンに API キーを置く接続先の画面。どちらも Swift の側にあります
- 会話の履歴の既定。iOS では何も書かなくても履歴が有効で、chronotope をアプリの中で開きます。デスクトップでは `ano` コマンドと同じく、`[history]` の `enabled` と `mode` に従います。`mode = "embedded"` ならアプリの中で開き、`ano` コマンドと同じ保存先（OS 標準のデータディレクトリの `chronotope`）を同時に使えます（[会話の履歴](../../docs/chronotope-history.md#使い始める)）

デスクトップではコマンドの実行、git、stdio の MCP server も使えます。決まった時刻のルーティンや Webhook は `ano serve` の機能で、アプリには入っていません。
