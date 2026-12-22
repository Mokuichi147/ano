# 設定ファイル

`--config` を省略すると、次の順に最初に見つかった `config.toml` を読みます。どちらも無ければ組み込みの既定値で動きます。ふだん変える項目だけの例は [config.example.toml](../config.example.toml) にあります。項目の一覧は下の表と、各ページを参照してください。

1. カレントディレクトリの `./.ano/config.toml`（プロジェクトごとの設定）
2. OS 標準の設定ディレクトリの `config.toml`

無関係な `./config.toml` を ano の設定と誤認しないよう、カレントディレクトリ直下の `config.toml` は自動では読みません。`--config config.toml` で明示したファイルは引き続き読み込めます。

| OS | 設定ディレクトリ |
| --- | --- |
| macOS | `~/Library/Application Support/ano` |
| Linux | `$XDG_CONFIG_HOME/ano`（既定 `~/.config/ano`） |
| Windows | `%APPDATA%\ano\config` |

`ano provider`・`ano model`・`ano preset`・`ano mcp` は読み込んだ設定ファイルを書き換えます。どこにも無い場合、`ano provider`・`ano model`・`ano preset` は OS 標準の設定ディレクトリに作成します（`ano mcp` は設定済みの MCP サーバーが必要です）。

すべての項目は `ano web` の「設定」画面からも変更できます（[docs/web.md](web.md#画面)）。変わった項目だけを書き換え、コメントはそのまま残します。

スキル・キャラクター・記憶・目標・ルーティン・フィード・スペース・セッションの管理・記事の出来事・予定の候補は、既定で有効です（`enabled = false` で無効にできます）。履歴が保存先に溜まり続ける会話の履歴（`[history]`）だけは既定で無効で、記事の出来事はそれを有効にしたときに動きます。予定の候補はフィードかルーティンを無効にすると一緒に無効になります。

| セクション | 内容 | 詳細 |
| --- | --- | --- |
| `[providers.<name>]` | 接続先（endpoint・API キーの環境変数名・タイムアウト・リトライ・ストリーミング）と、使えるモデル・フォールバック先。名前は自由（旧表記 `[api]` も読めます） | [ローカル AI](#ローカル-ailm-studioollama-など)・[接続先の切り替え](providers.md#複数の接続先を切り替える) |
| `[models."<name>"]` | モデルごとの既定値（接続先・推論の強さ）。モデルはその名前で選べる | [モデルとロール](providers.md#モデルとロール) |
| `[agent.roles]` | メインのエージェント・サブエージェント・レビュー担当・承認の判定に使うモデル（`[models]` の名前） | [モデルとロール](providers.md#モデルとロール) |
| `[agent]` | モデル・instructions・推論設定・プロジェクト指示・承認モード・実行ラウンド数・並行数・tool 出力の上限・圧縮・トークン上限 | [docs/agent-runtime.md](agent-runtime.md) |
| `[users.<id>]` | ユーザーごとの `allowed_tools` / `disabled_tools` | [ポリシーの名前空間](mcp.md#ポリシーの名前空間) |
| `[tools]` | 使わない組み込み tool（`disabled`） | [組み込み tool](tools.md) |
| `[checks.<name>]` | `ano run`・`ano chat` の `workspace_check` で実行する検証コマンド | [権限と検証コマンド](cli.md#権限と検証コマンド) |
| `[[mcp_servers]]` | MCP server の接続方式・許可する tool・承認 | [docs/mcp.md](mcp.md) |
| `[webhook]` | 待ち受けアドレス・署名・ジョブ数とタイムアウト・ジョブの権限（`[webhook.run]`） | [docs/webhook.md](webhook.md) |
| `[automation]` | 自動化のソース（POST されたイベントの受け取り）・ルールとその権限（`run`）・通知先・状態ファイル | [docs/automation.md](automation.md) |
| `[history]` | 保存する場所（内蔵か、サーバーだけか）・自動で同期するサーバー・内蔵の保存先・主体・ローカル未送信キュー・タイムアウト | [docs/chronotope-history.md](chronotope-history.md) |
| `[skills]` | スキルの有効化と保存先 | [スキル](agent-runtime.md#スキルskill_read--skill_save) |
| `[memory]` | 記憶（ユーザーについての事実）の有効化と保存先 | [記憶](agent-runtime.md#記憶memory_save--memory_forget) |
| `[objectives]` | 目標（長期の目標と進捗）の有効化と保存先 | [目標](agent-runtime.md#目標objective_set--objective_log--objective_read) |
| `[routines]` | 会話から作るリマインダーと定期作業の有効化と保存先 | [ルーティン](automation.md#会話から作るリマインダーと定期作業routines) |
| `[feed]` | フィード（提案・記事・報告）の有効化と保存先 | [フィード](agent-runtime.md#フィードfeed_post--feed_read) |
| `[spaces]` | スペース（エージェントが作る小さなページ）の有効化と保存先 | [スペース](agent-runtime.md#スペースspace_save--space_read--space_data_set) |
| `[sessions]` | エージェントがほかのセッションを始める・見る・返信する tool の有効化（`ano web` とアプリ） | [セッションの管理](agent-runtime.md#セッションの管理session_) |
| `[events]` | 記事の出来事を chronotope に保存し、期間で探す機能の有効化（`[history]` が必要） | [記事の出来事](agent-runtime.md#記事の出来事event_save--event_search) |
| `[agenda]` | 会話で話した予定をリマインダーの候補としてフィードに残す機能の有効化（`[feed]` と `[routines]` が必要） | [予定の候補](agent-runtime.md#予定の候補agenda_suggest) |
| `[character]` | キャラクター（名前・性格・口調）の有効化と保存先 | [キャラクター](agent-runtime.md#キャラクターcharacter_update) |

設定の誤りで意図せず制限が外れないよう、次の場合はエラーになります。

- `--config` で明示したファイルが存在しない（ポリシーなしの既定値へ黙って切り替えないため）
- 未知のキーがある（`disable_tools` のような綴り間違いで制限が無効になることを防ぐため）
- `--user` に未定義の名前を指定した（別ユーザーの設定へ切り替えないため）

## 既存のプロジェクト設定の移行

これまでプロジェクト直下の `config.toml` を使っていた場合は、`ano --config config.toml ...` で明示するか、`.ano/config.toml` に移動してください。明示したファイルが無い場合や未知のキーがある場合などの厳密な検証は変わりません。自動探索で選ばれる ano の設定が不正・読み取り不可・リンク切れの場合もエラーにし、別の設定や既定値へ黙って切り替えません。

`run` の `workspace`（`[webhook.run]`・自動化のルール）、MCP の `cwd`、`history.data_dir`、`skills.dir`、`character.dir`、`memory.dir`、`objectives.dir`、`routines.dir`、`feed.dir`、`spaces.dir`、API・provider の `chatgpt_auth_file` の相対パスは設定ファイルのあるディレクトリを基準に解決するため、移動時にはパスを調整してください。たとえば、プロジェクト直下の設定で `workspace = "."` としていた場合、`.ano/config.toml` では `workspace = ".."` とすると同じプロジェクトを指します。MCP の `cwd = "./mcp-servers/files"` も `cwd = "../mcp-servers/files"` に変更します。

CLI の `--workspace` は引き続き起動ディレクトリが基準です。`agent.project_instructions` は workspace 基準なので、workspace を維持する場合は変更しません。MCP の `command` は先頭の `~` だけを展開し、`args` はそのまま子プロセスに渡します。workspace 内で実行する検証コマンドのパスも、設定ファイルの移動だけでは変更する必要はありません。

`history.data_dir` を省略していた場合は、旧保存先のプロジェクト直下の `.ano/history` を移動せずに残してください。設定を `.ano/config.toml` へ移しても、そのキューを引き続き検出して使います。ただし、設定ファイルの隣の `.ano/history`（移動後は `.ano/.ano/history`）も存在する場合は、従来どおりそちらを優先します。使うキューを固定するには `history.data_dir` を明示してください。`history.data_dir` を明示していた場合は、他の相対パスと同様に移動後の設定ファイルを基準に調整してください。

## プロジェクト指示（AGENTS.md）

workspace のルートに `AGENTS.md` があると、その内容をプロジェクト固有の指示として instructions の末尾に追加します。コーディング規約・ビルド方法・触れてはいけないファイルなどを書いておくと、毎回プロンプトで説明する必要がなくなります。

```toml
[agent]
project_instructions = ["AGENTS.md", "docs/agent-rules.md"]   # 既定は ["AGENTS.md"]、[] で無効
```

- 存在しないファイルは無視します。workspace の外を指すリンク、UTF-8 でないファイル、合計 64 KiB を超える場合はエラーになります。
- 追加された指示は「運用者の instructions とユーザーの依頼に反しない範囲で従う」ものとして扱われます。信頼できないリポジトリでは `project_instructions = []` にしてください。

## パスと API キー

`run` の `workspace` と MCP の `cwd` の相対パスは、設定ファイルのあるディレクトリを基準に解決します。OS 標準の設定ディレクトリに置いた設定では、絶対パスか `~/...` で指定してください。先頭の `~`（`~` と `~/...`）はホームディレクトリに展開します（MCP の `command` も同様）。CLI の `--workspace` は起動ディレクトリを基準にします。

API キーは設定ファイルに保存せず、`api_key_env` で指定した環境変数から読み込みます。環境変数は `.env` にも書けます。起動時にカレントディレクトリ（無ければ親ディレクトリ）の `.env`、続いて OS 標準の設定ディレクトリの `.env`（`config.toml` の隣）を読みます。すでに設定されている変数は上書きしないため、優先順はシェルの環境変数、カレントの `.env`、設定ディレクトリの `.env` の順です。設定ディレクトリの `.env` は、どのディレクトリから起動しても使う API キー（MCP の `url` が参照する変数を含む）の置き場所に向いています。秘密情報を含むので、所有者だけが読めるようにしてください（`chmod 600`）。`OPENAI_BASE_URL` は、`base_url` を書いていない OpenAI 形式の接続先と、接続先を 1 つも書いていないときの endpoint になります。`base_url` を書いた接続先・`wire_api = "anthropic"`・`auth = "chatgpt"` の接続先は影響を受けません。

## ローカル AI（LM Studio・Ollama など）

OpenAI 互換の `/v1/responses` を提供するサーバーなら、接続先として足すだけで使えます（名前は自由です）。

```toml
[providers.local]
base_url = "http://127.0.0.1:1234/v1"      # LM Studio。Ollama なら http://127.0.0.1:11434/v1

[models."ロードしたモデル名"]
provider = "local"

[agent]
model = "ロードしたモデル名"
```

- **API キーは不要です。** キーが必須なのは OpenAI 公式の endpoint（`api.openai.com`）だけで、それ以外は `api_key_env` の環境変数が未設定なら Authorization ヘッダーを付けずに送ります。LAN 内の別マシンや Docker 上のサーバーでも同じです。サーバー側で認証を有効にしている場合は、`api_key_env` に指定した環境変数にキーを設定してください。
- `--config` を省略すると `./.ano/config.toml`、OS 標準の設定ディレクトリの `config.toml` の順に探し、どちらも無ければ組み込みの既定値を使います。`./config.toml` は自動では読みません（[設定ファイル](#設定ファイル)）。どこからでも同じ接続先を使うには OS 標準の設定ディレクトリに置くか、環境変数 `OPENAI_BASE_URL` で endpoint を指定してください。設定が読まれていないと、使うモデルが決まっていないというエラーになります。
- LM Studio で Remote MCP を使う場合は、Server Settings で MCP 利用を有効にします。
- 回答はストリーミングで表示します（`stream: true` に対応していない server でも動きます）。
- 長い会話の圧縮は、`/responses/compact` の代わりにモデル自身が書く要約で行います（`[agent] compaction = "auto"` の既定動作）。LM Studio が返す読み込み中のコンテキスト長に近づいたところで圧縮します。llama.cpp の server も `/v1/models` の `meta.n_ctx` から取得します。ほかのサーバーでは `context_window` を指定してください（[履歴の圧縮](agent-runtime.md#履歴の圧縮)）。

`/v1/responses` がなく `/v1/chat/completions` だけを提供するサーバー（llama.cpp・vLLM の一部の構成や、Chat Completions 互換のプロキシなど）には、`wire_api = "chat_completions"` を指定します（`ano provider add NAME --base-url URL --wire-api chat-completions` でも設定できます）。

```toml
[providers.chat]
base_url = "http://192.168.1.10:8080/v1"
wire_api = "chat_completions"

[models."ロードしたモデル名"]
provider = "chat"
```

- 要求と応答を Responses API の形式との間で変換するため、tool の実行・ストリーミング表示・セッション・要約による圧縮はそのまま使えます。サーバーは応答を保存しないので、毎回履歴全体を送ります。
- 推論（`reasoning_content` または `reasoning`）は進捗として表示し、次の要求で assistant メッセージの `reasoning_content` として返します。推論の強さは `reasoning_effort` として送ります。
- 使えるのは function tool（ano の tool と、stdio / Streamable HTTP で直接接続した MCP）だけです。Responses API 管理方式の MCP（`transport = "responses"` か `tunnel_id`）は使えません。

## Claude（Anthropic API）

Anthropic の API キーで Claude を使うには、`wire_api = "anthropic"` を指定します。`base_url` と `api_key_env` を省略すると、`https://api.anthropic.com/v1` と `ANTHROPIC_API_KEY` を使います。

```toml
[providers.claude]
wire_api = "anthropic"

[models."claude-opus-5-5"]
provider = "claude"

[agent]
model = "claude-opus-5-5"          # メインのエージェントで使う
```

```sh
export ANTHROPIC_API_KEY="..."     # または OS 標準の設定ディレクトリの .env に書く
ano provider add claude --wire-api anthropic
ano model list --provider claude   # /v1/models の一覧
```

- Messages API（`POST /v1/messages`）と Responses API の形式を相互に変換するため、tool の実行・ストリーミング表示・セッション・要約による圧縮・フォールバックはそのまま使えます。サーバーは応答を保存しないので、毎回履歴全体を送ります。公式の endpoint では、前回までの履歴をプロンプトキャッシュから読ませる指定（`cache_control`）を付けます。
- 推論の強さ（`reasoning_effort`）は `output_config.effort` として送ります。Claude には推論しない段階がないため、`none` と `minimal` は `low`、`ultra` は `max` にします。`reasoning_summary` を指定すると思考の要約（`thinking.display = "summarized"`）を受け取り、進捗として表示します。指定しなければモデルの既定（Claude Opus 5.5 などは本文を返さない）のままです。
- 思考のブロックは署名ごと履歴に保存し、次の要求で同じ位置に戻します。Claude は思考より前の指示・tool の定義・会話が作られたときと同じでないと思考を受け付けないため、それらが変わったとき（`instructions` の変更、履歴の圧縮など）は、その後の思考を外して送ります。それでも拒否された場合は、思考を外して一度だけ送り直します。
- `tool_search` で読み込んだ tool は遅延読み込み（`defer_loading`）として送り、その検索の結果を `tool_reference`（読み込んだ tool の参照）にします。常に送っている tool と、前の検索で読み込み済みの tool は参照しません（参照するものがない検索の結果は、テキストのまま送ります）。遅延読み込みの tool は参照されるまで前置きに含まれないので、tool を読み込んでも、それまでの思考とプロンプトキャッシュはそのまま使えます。そのために、Claude では読み込んだ tool を同じ会話の間は外しません（`tool_discovery_limit` の2倍を超えても、次のターンでも残します）。会話で最初に遅延読み込みの tool を加えた要求だけは、キャッシュを読めません（思考は外れません）。
- 出力の上限（`max_tokens`）は `agent.max_output_tokens`、未指定なら 64,000（ストリームしない要求は 16,000）です。古いモデルなど上限の小さいモデルでは `max_output_tokens` を指定してください。
- コンテキストの長さは `/v1/models/{model}` の `max_input_tokens` から取得し、その手前で履歴を圧縮します。上限を超えた要求（`prompt is too long`）も圧縮して送り直します。
- 使えるのは function tool（ano の tool と、stdio / Streamable HTTP で直接接続した MCP）だけです。Responses API 管理方式の MCP（`transport = "responses"` か `tunnel_id`）と音声の入力は使えません。画像は使えます。
- `auth = "chatgpt"` とは組み合わせられません。Anthropic 互換の `/v1/messages` を提供するほかのサーバーにも、`base_url` を指定すれば接続できます（キーは任意）。

ロードしたモデル名は `agent.model` または `--model` で指定します。tool calling の品質はモデルの tool use 対応に依存します（native tool use 対応モデルを推奨）。URL 形式の MCP は `url` で登録できますが、Secure MCP Tunnel（`tunnel_id`）は OpenAI Responses API の機能で、LM Studio では使えません。
