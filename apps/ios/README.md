# iPhone / iPad アプリ

ano を iPhone と iPad の中で動かすアプリです。Mac で `ano web` を起動しておく必要はなく、LM Studio などの AI サーバーへ端末から直接つなぎます。返答の読み上げと音声入力も、端末の中だけで行います。

画面は `ano web` の画面（[`web-ui/`](../../web-ui)）を [naui](https://crates.io/crates/naui) の UIKit バックエンドで動かしたもので、macOS・Windows・Linux の[デスクトップアプリ](../desktop/README.md)と同じです。

iOS 26 以上が必要です。

## できること

- **会話。** 複数の会話を保存して続けられます。途中経過・tool の呼び出し・計画を表示し、承認が要る操作は会話の中で許可・拒否します。作業フォルダは、ファイルアプリの「この iPhone 内 › ano」から開けます
- **読み上げ。** [tts-server](#ビルド) の音声合成（Irodori-TTS v5）をアプリの中で動かします。アプリから送った発言への返答を、届いた文から順に読み上げます。参照音声を加えて声を変えられます
- **音声入力。** キーボードのマイクで話すと、iOS の音声入力で文字にします
- **会話の履歴。** [chronotope](../../docs/chronotope-history.md) をアプリの中で開き、会話の原文と記事の出来事を端末に残します。過去の会話は `history_*` の tool で調べられます。設定の「会話の履歴」で切れます。chronotope サーバーに送るときは `history.mode = "server"` にするか、`history.base_url` を変えます
- **ホームと詳細設定。** フィード・目標・予定・覚えていることと、設定の全項目を、`ano web` と同じ画面で使えます

## ビルド

Xcode 26 以上、Rust、[XcodeGen](https://github.com/yonaskolb/XcodeGen) のほかに、読み上げに使う **tts-server のソースが手元に必要です**。tts-server は公開していないため、今のところこのアプリをほかの人がビルドすることはできません。

```sh
brew install xcodegen
cp apps/ios/Config/Local.xcconfig.example apps/ios/Config/Local.xcconfig   # 自分の Team ID を書く
apps/ios/generate.sh
open apps/ios/Ano.xcodeproj
```

- tts-server は ano の隣のフォルダを使います。ほかの場所にある場合は、`apps/ios/Local.env` に `TTS_SERVER_PATH=/path/to/tts-server` と書きます。
- `Ano.xcodeproj` は `project.yml` から生成するもので、git には入れません。ファイルを増やしたら `generate.sh` を実行し直します。
- Rust の部分（[`apps/bridge`](../bridge)）は Xcode のビルドから自動でビルドします。
- 無料の Apple ID で署名したアプリは 7 日で開けなくなります。入れ直せば、会話や設定は残ります。
- 以前の SwiftUI 版と同じ Bundle ID・同じ保存先なので、上書きして入れると会話・設定・API キーを引き継ぎます。naui 版を試していた「ano naui」（`…ano.AnoNaui`）は別のアプリとして残るので、不要なら削除します。

## 使い始める

1. 最初に開いたときの「接続先と読み上げ」の画面で AI サーバーのアドレスを入れ、「接続してモデルの一覧を取得」を押します。`192.168.1.10:1234` のように書くと `http://192.168.1.10:1234/v1` とみなします。LM Studio では「ローカルネットワークで提供」を有効にしてください。初めてつなぐときに、iOS がローカルネットワークの使用の許可を求めます。
2. モデルを選んで保存し、「新しいセッション」を開きます。
3. 読み上げは「接続先と読み上げ › 読み上げ」でモデルを取得してから、右上のスピーカーで有効にします。初回は約 1.5 GB のモデルを取得します。

API キーはキーチェーンに保存し、設定ファイルには書きません。

## Mac で動かす ano との違い

- **コマンドを実行できません。** iOS はアプリがほかのプロセスを起動することを許さないため、`workspace_exec`・検証コマンド・git・stdio の MCP server は使えません。ファイルの読み書き・検索・Web・HTTP の MCP server は使えます。
- **背面では続きません。** ほかのアプリに切り替えると、30 秒ほどで iOS に止められます。長い作業の間はアプリを開いたままにします。
- **自動化は動きません。** 決まった時刻のルーティンやリマインダー、Webhook は `ano serve` の機能で、アプリには入っていません。
- **ログインが要る接続先は使えません。** ChatGPT サブスクリプションへのログインと MCP の OAuth 認可は、ターミナルのコマンドで行うためです。API キーの接続先は使えます。
- 会話や記憶は端末ごとに保存し、Mac の ano とは共有しません。

## 仕組み

[`apps/bridge`](../bridge) は `ano web` の処理（`ano::interface::web::EmbeddedWeb`）と画面（[`web-ui/`](../../web-ui)）をアプリの中で動かす静的ライブラリです。アプリは ano の HTTP のサーバーを立てず、画面からの `ano web` の [API](../../docs/web.md#api) への要求を関数の呼び出しで受けます。`Ano/main.swift` が `ano_main`（`apps/bridge/src/app.rs`）を呼び、以後は naui が画面を持ちます。読み上げ・キーチェーンは Swift の側にあり、画面からは `ano_native_call` で呼びます（`Ano/NativeBridge.swift`）。

chronotope もアプリの中で開き（`history.mode = "embedded"`）、ポートは開きません。データは `Application Support/ano/chronotope` に置きます。設定に `mode` が無く `base_url` が既定のままなら内蔵にし、履歴の設定が無い設定ファイルには、初めて起動したときに `[history] enabled = true` を書き足します。

| 場所 | 内容 |
| --- | --- |
| `../bridge/` | Rust の静的ライブラリと C のヘッダー（デスクトップアプリと共有） |
| `Ano/main.swift`・`Ano/NativeBridge.swift` | ano の起動と、画面から呼ぶ Swift の機能 |
| `Ano/Keychain.swift` | API キーをキーチェーンに置く |
| `Ano/Speech/` | 読み上げと音声入力 |

### 画面

- naui の iOS バックエンド、スピーカーのアイコン、ボタンのアイコンはまだ crates.io に無いため、`web-ui/Cargo.toml` で naui のリポジトリの決まったコミットを参照しています（ブラウザ版も同じ）。
- 「新しいセッション」は空のチャットを開き、最初のメッセージでセッションを始めます。入力欄の下でプリセットと作業フォルダを選べ、プリセットは会話の途中でも切り替えられます。
- サイドバーの上に「新しいセッション」とフィード・目標・予定・覚えていることの入口を置き、それぞれのページを開きます。その下に、セッションを題だけで並べます（iPad では会話の横、iPhone では左上の戻るボタンで出します）。セッションは長押しのメニューで削除できます。右上には読み上げと設定を置き、会話中はタイトルに作業フォルダとモデルを出します。スピーカーを有効にすると、アプリから送った発言への返答を届いた文から読み上げます（設定の「返答を自動で読み上げる」と同じ）。このあいだは返答そのものも、Markdown やコードを使わない短い話し言葉で頼みます。設定は端の歯車で、会話の上に重ねて開き、戻るボタンか左端からのスワイプで会話に戻ります。狭い画面では、計画・使用量の欄は出しません。コピーと読み上げのアイコンは、最新の返答の下にだけ出します。
- naui に無いため今は諦めているもの（キーボードの種類、等幅のフォントなど）は [docs/web.md](../../docs/web.md#画面の実装naui) にまとめています。

## テスト

```sh
cargo test -p ano-bridge
cd apps/ios
xcodebuild -project Ano.xcodeproj -scheme Ano -destination 'platform=iOS Simulator,name=iPhone 17' test
```

シミュレータには iOS の音声認識が無いため、音声入力のテストは実機でだけ動きます。読み上げの合成のテストは、モデルを取得済みのアプリでだけ動きます。
