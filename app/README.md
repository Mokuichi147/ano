# アプリ（iPhone・iPad・macOS・Windows・Linux）

ano をアプリとして動かします。`ano web` の画面（[`web-ui/`](../web-ui)）を [naui](https://crates.io/crates/naui) で各 OS の部品のまま動かし、ano 本体もアプリの中で動きます。サーバーを立てず、ブラウザもポートも使いません。どの OS でも、画面と ano 本体は同じコード（このフォルダの Rust のクレート `ano-app`）です。

| OS | naui のバックエンド | 入口 |
| --- | --- | --- |
| iPhone・iPad（iOS 26 以上） | UIKit | `Ano/main.swift` → `ano_main`（`src/app.rs`） |
| macOS | AppKit | `src/main.rs`（実行ファイル `ano-app`） |
| Windows | WinUI 3（Windows App SDK） | 同上 |
| Linux | GTK4 / libadwaita | 同上 |

iPhone・iPad と macOS で動作を確かめています。Windows と Linux は naui が対応しているので同じコードで動くはずですが、まだ確かめていません。

## できること

- **会話。** 複数の会話を保存して続けられます。途中経過・tool の呼び出し・計画を表示し、承認が要る操作は会話の中で許可・拒否します。「新しいセッション」は空のチャットを開き、最初のメッセージでセッションを始めます。入力欄の下でプリセットと作業フォルダを選べ、プリセットは会話の途中でも切り替えられます
- **ホームと詳細設定。** フィード・目標・予定・覚えていることと、設定の全項目を、`ano web` と同じ画面で使えます
- **会話の履歴。** [chronotope](../docs/chronotope-history.md) に会話の原文と記事の出来事を残し、過去の会話を `history_*` の tool で調べられます
- **読み上げと音声入力（iPhone・iPad）。** [tts-server](#iphoneipad) の音声合成（Irodori-TTS v5）をアプリの中で動かし、アプリから送った発言への返答を届いた文から順に読み上げます。参照音声を加えて声を変えられます。音声入力はキーボードのマイクを使います。どちらも端末の中だけで行います

### 画面

- サイドバーの上に「新しいセッション」とフィード・目標・予定・覚えていることの入口を置き、それぞれのページを開きます。その下に、セッションを題だけで並べます（iPad やデスクトップでは会話の横、iPhone では左上の戻るボタンで出します）。セッションは長押しのメニューで削除できます。
- 右上には読み上げ（iPhone・iPad）と設定を置き、会話中はタイトルに作業フォルダとモデルを出します。スピーカーを有効にすると、アプリから送った発言への返答を届いた文から読み上げます（設定の「返答を自動で読み上げる」と同じ）。このあいだは返答そのものも、Markdown やコードを使わない短い話し言葉で頼みます。返答を自動で読み上げている間はスピーカーが停止ボタンに変わり、押すとその返答の残りを読まずに止めます（読み上げはオンのまま）。読み上げが有効なら、起動時や声・話し方を変えたときに、選んだ声でモデルと参照音声を先に読み込んでおき、最初の返答から待たずに読み始めます。
- 設定は端の歯車で、会話の上に重ねて開き、戻るボタンか左端からのスワイプで会話に戻ります。狭い画面では、計画・使用量の欄は出しません。コピーと読み上げのアイコンは、最新の返答の下にだけ出します。返答の下の読み上げのアイコンは、読んでいる間は停止ボタンになります。
- naui の iOS バックエンドとアイコンはまだ crates.io に無いため、naui のリポジトリの決まったコミットを参照しています（ブラウザ版も同じ）。naui に無いため今は諦めているもの（キーボードの種類、等幅のフォントなど）は [docs/web.md](../docs/web.md#画面の実装naui) にまとめています。

## デスクトップ（macOS・Windows・Linux）

```sh
cargo run -p ano-app --release
```

macOS では、Dock や Launchpad から開ける `ano.app` にまとめられます。

```sh
app/bundle-macos.sh             # target/release/ano.app を作る
app/bundle-macos.sh --install   # 作って /Applications/ano.app に入れる（同じ名前のアプリは置き換える）
```

- Xcode（またはコマンドラインツール）が要ります。アイコンは iOS 版のものを macOS の形（角丸と余白）にして使います。
- 署名はこの Mac だけで使う ad-hoc 署名です。ほかの Mac に配るものではありません。
- Bundle ID は `com.mokuichi147.ano.desktop` で、iOS 版（`com.mokuichi147.ano`）とは分けています。Apple シリコンの Mac では iOS 版も動くためです。
- 初めて起動したときに、同じネットワークの機器への接続を許可するか聞かれます。LAN の AI サーバー（LM Studio など）を使うなら許可します。
- 更新するときは、もう一度 `--install` を付けて実行します。設定・会話は `.app` の外に保存しているので、そのまま残ります。

Linux では GTK4 と libadwaita の開発用パッケージ、Windows では Windows App SDK が要ります（[naui のドキュメント](https://github.com/Mokuichi147/naui)）。

| オプション | 既定 |
| --- | --- |
| `--config <ファイル>` | `ano` コマンドと同じ設定ファイル（`./.ano/config.toml`、無ければ OS 標準の設定ディレクトリの `config.toml`） |
| `--workspace <フォルダ>` | ホームフォルダ。セッションはこの中のフォルダを作業フォルダに選べます |

- API キーは `ano` コマンドと同じく、環境変数、カレントディレクトリの `.env`、OS 標準の設定ディレクトリの `.env` の順に読みます。macOS や Linux で Dock やランチャーから起動したときは、ログインシェルが export する変数も読みます。
- セッションは OS 標準のデータディレクトリの `app-sessions` に保存します。`ano web` の `web-sessions` とは分けているので、両方を同時に動かせます。
- 設定画面で変えた内容は、指定した設定ファイルに書きます（`ano` コマンドと共有します）。
- 設定ファイルが読めずに起動できないときは、理由と「設定ファイルを退避して起動し直す」を出します。
- 会話の履歴は `ano` コマンドと同じく `[history]` に従います。既定ではアプリの中に保存し、`ano` コマンドと同じ保存先（OS 標準のデータディレクトリの `chronotope`）を同時に使えます。サーバーの URL（`base_url`）を書くと、つながるときに自動で同期します（[会話の履歴](../docs/chronotope-history.md#使い始める)）。
- コマンドの実行、git、stdio の MCP server も使えます。決まった時刻のルーティンや Webhook は `ano serve` の機能で、アプリには入っていません。

## iPhone・iPad

Mac で `ano web` を起動しておく必要はなく、LM Studio などの AI サーバーへ端末から直接つなぎます。

### ビルド

Xcode 26 以上、Rust、[XcodeGen](https://github.com/yonaskolb/XcodeGen) のほかに、読み上げに使う **tts-server のソースが手元に必要です**。tts-server は公開していないため、今のところ iPhone・iPad のアプリをほかの人がビルドすることはできません。

```sh
brew install xcodegen
cp app/Config/Local.xcconfig.example app/Config/Local.xcconfig   # 自分の Team ID を書く
app/generate.sh
open app/Ano.xcodeproj
```

- tts-server は ano の隣のフォルダを使います。ほかの場所にある場合は、`app/Local.env` に `TTS_SERVER_PATH=/path/to/tts-server` と書きます。
- `Ano.xcodeproj` は `project.yml` から生成するもので、git には入れません。ファイルを増やしたら `generate.sh` を実行し直します。
- Rust の部分は Xcode のビルドから自動で静的ライブラリ（`libano_app.a`）にします（`build-bridge.sh`）。
- 無料の Apple ID で署名したアプリは 7 日で開けなくなります。入れ直せば、会話や設定は残ります。
- 以前の SwiftUI 版と同じ Bundle ID・同じ保存先なので、上書きして入れると会話・設定・API キーを引き継ぎます。naui 版を試していた「ano naui」（`…ano.AnoNaui`）は別のアプリとして残るので、不要なら削除します。

### 使い始める

1. 最初に開いたときの「接続先と読み上げ」の画面で AI サーバーのアドレスを入れ、「接続してモデルの一覧を取得」を押します。`192.168.1.10:1234` のように書くと `http://192.168.1.10:1234/v1` とみなします。LM Studio では「ローカルネットワークで提供」を有効にしてください。初めてつなぐときに、iOS がローカルネットワークの使用の許可を求めます。
2. モデルを選んで保存し、「新しいセッション」を開きます。
3. 読み上げは設定の「この端末 › 読み上げ」でモデルを取得してから、右上のスピーカーで有効にします。初回は約 1.5 GB のモデルを取得します。読み上げの設定は変えるとすぐに反映し、「保存」は要りません。

あとから接続先を変えるときは、設定の「接続先」と「モデル › エージェント」を使います。接続先ごとの「API キー」はキーチェーンに保存し、設定ファイルには書きません。iOS では「API キーの環境変数」の欄は出さず、キーを入れた接続先には ano が専用の名前（接続先 `lan` なら `LAN_API_KEY`）を `api_key_env` に書いて、キーをその名前で渡します。ほかの接続先のキーが送られることはありません。アドレスは最初の画面と同じく補います。モデルは設定の「モデル」で接続先を選び、「モデルの一覧を取得」を押して一覧から選ぶと登録されます（一覧を返さない接続先ではモデル名を入力します）。変えたら「保存」してから「再起動して反映」を押します。作業フォルダは、ファイルアプリの「この iPhone 内 › ano」から開けます。

### Mac で動かす ano との違い

- **コマンドを実行できません。** iOS はアプリがほかのプロセスを起動することを許さないため、`workspace_exec`・検証コマンド・git・stdio の MCP server は使えません。ファイルの読み書き・検索・Web・HTTP の MCP server は使えます。
- **背面では続きません。** ほかのアプリに切り替えると、30 秒ほどで iOS に止められます。長い作業の間はアプリを開いたままにします。
- **自動化は動きません。** 決まった時刻のルーティンやリマインダー、Webhook は `ano serve` の機能で、アプリには入っていません。
- **ログインが要る接続先は使えません。** ChatGPT サブスクリプションへのログインは、ターミナルのコマンドで行うためです。API キーの接続先は使えます。
- **MCP の OAuth 認可は設定から行います。** 設定の「MCP サーバー」で server の「登録の設定」を開き、「OAuth」をオンにして「OAuth でログイン」を押します。設定を保存してから認可のページをアプリに重ねて開き、許可すると接続を確かめてツールの数を表示します。新しく追加した server は、そのあと「再起動して反映」を押すと使えます。認可が切れて接続できなくなったときも、同じボタンでログインし直します。
- **MCP のツールは設定で選びます。** 設定の「MCP サーバー」で server の「使うツールを選ぶ」を押すと、ツールの一覧が出ます。使うものにチェックを付けて「保存」し、「再起動して反映」を押します（[tool の確認と有効化](../docs/mcp.md#tool-の確認と有効化)）。
- **会話の履歴は既定で有効です。** chronotope をアプリの中で開き、ポートは開きません。データは `Application Support/ano/chronotope` に置きます。履歴の設定が無い設定ファイルには、起動したときに `[history] enabled = true` を書き足します（設定ファイルがまだ無いときは、最初の画面で保存したあとの起動で書き足します）。設定の「会話の履歴」で「サーバーの URL」に chronotope サーバーを書くと、つながるときに自動で同期し、つながらない間はアプリの中の履歴だけで動きます（[サーバーとの自動同期](../docs/chronotope-history.md#サーバーとの自動同期)）。
- 会話の画面や記憶は端末ごとに保存し、Mac の ano とは共有しません。同じサーバーと同期すれば、過去の会話はどちらの端末からも調べられます。

## 仕組み

`src/` は `ano web` の処理（`ano::interface::web::EmbeddedWeb`）と画面（[`web-ui/`](../web-ui)）をアプリの中で動かします。アプリは ano の HTTP のサーバーを立てず、画面からの `ano web` の [API](../docs/web.md#api) への要求を関数の呼び出しで受けます。iOS では Swift の `main` が `ano_main` を呼び、以後は naui が画面を持ちます。読み上げ・キーチェーンは Swift の側にあり、画面からは `ano_native_call` で呼びます（`Ano/NativeBridge.swift`）。

| 場所 | 内容 |
| --- | --- |
| `src/lib.rs`・`src/app.rs`・`src/history.rs` | ano の起動と画面（すべての OS で共通） |
| `src/main.rs` | デスクトップの入口 |
| `include/` | iOS から呼ぶ C のヘッダー |
| `Ano/` | iOS の入口と Swift の機能（`Speech/` は読み上げと音声入力、`Keychain.swift` は API キー） |
| `project.yml`・`Config/`・`generate.sh`・`build-bridge.sh` | iOS の Xcode プロジェクトの生成とビルド |

## テスト

```sh
cargo test -p ano-app
cd app
xcodebuild -project Ano.xcodeproj -scheme Ano -destination 'platform=iOS Simulator,name=iPhone 17' test
```

シミュレータには iOS の音声認識が無いため、音声入力のテストは実機でだけ動きます。読み上げの合成のテストは、モデルを取得済みのアプリでだけ動きます。
