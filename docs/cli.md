# CLI の使い方

| コマンド | 内容 |
| --- | --- |
| `ano run [PROMPT]` | タスクを実行します。PROMPT を省略すると stdin から読みます |
| `ano chat` | 同じ会話で複数ターンのやり取りをします（[対話モード](#対話モード)） |
| `ano auth login/status/logout` | ChatGPT サブスクリプションにログインし、保存した認証情報の状態を確認・削除します（[ChatGPT サブスクリプション](chatgpt-subscription.md)） |
| `ano tools` | 利用可能な tool と MCP server を、ポリシーを適用して表示します |
| `ano session PATH` | 保存済みセッションの状態・計画・使用量を表示します（`--json` で全内容） |
| `ano web` | ブラウザで対話する Web UI を起動します。セッションごとに作業フォルダ・モデル・権限・承認モードを選べ、会話は保存して再起動後も続けられます（`--sessions-dir`・`--no-save`。[docs/web.md](web.md)） |
| `ano acp` | ACP に対応したエディタから起動され、Agent Client Protocol で対話します。エディタで開いたフォルダで作業し、承認はエディタで答えます（[docs/acp.md](acp.md)） |
| `ano serve` | Webhook サーバーを起動します。`[automation]` があれば、送られたイベントへの反応と通知も行います（[docs/webhook.md](webhook.md)、[docs/automation.md](automation.md)） |
| `ano automation list` / `ano automation notify NAME [MESSAGE]` | 自動化のソース・ルール・通知先を表示し、通知先へテストを送ります（[`ano automation`](automation.md#ano-automation)） |
| `ano history status/sync/search/get/context/conversations/delete` | 会話の履歴の未送信分とサーバーとの同期の状態を確認し、今すぐ同期し、原文を参照します。`delete ID...` は会話を手元とサーバーの両方から消します（元に戻せません）。`--character ID` で最初以外のキャラクターの履歴を扱います（[履歴](chronotope-history.md)） |
| `ano skills [NAME]` | 保存済みのスキルを一覧表示し、NAME を指定するとその内容を表示します（[スキル](agent-runtime.md#スキルskill_read--skill_save)） |
| `ano memory` / `ano memory add` / `ano memory forget` / `ano memory consolidate` | 記憶した事実を番号付きで一覧し、追加・削除します。`consolidate` は、重なる事実をモデルの提案でまとめます（`--dry-run` で案だけを表示）。`--character ID` で最初以外のキャラクターの記憶を扱います（[記憶](agent-runtime.md#記憶memory_save--memory_forget)） |
| `ano objectives` / `add` / `set` / `log` / `show` / `remove` | 長期の目標を一覧し、追加・変更・進捗の記録・削除をします（[目標](agent-runtime.md#目標objective_set--objective_log--objective_read)） |
| `ano routines` / `add` / `remove` | リマインダーと定期作業を次の時刻つきで一覧し、作成・削除します（[ルーティン](automation.md#会話から作るリマインダーと定期作業routines)） |
| `ano feed` / `rate` / `done` | フィードの項目を一覧し、評価・済みを付けます（[フィード](agent-runtime.md#フィードfeed_post--feed_read)） |
| `ano spaces` / `remove` | スペースを一覧し、削除します（[スペース](agent-runtime.md#スペースspace_save--space_read--space_data_set)） |
| `ano character` / `ano character set` / `ano character list` | キャラクターを表示し、`set --name`・`--tagline`・`--soul`（`--soul-file`）・`--voice`（iOS アプリの読み上げの声）・`--model`（新しいセッションのモデル）で作成・変更します。`list` は複数のキャラクターの `id` を表示し、`--character ID` で最初以外のキャラクターを表示・変更します（[キャラクター](agent-runtime.md#キャラクターcharacter_update)） |
| `ano mcp tools [LABEL]` | MCP server に接続して提供される tool をすべて表示し、設定で有効なものに印を付けます（[tool の確認と有効化](mcp.md#tool-の確認と有効化)） |
| `ano mcp edit LABEL` | MCP server の tool をチェックリストで有効化・無効化し、設定ファイルに保存します（`ano mcp enable/disable LABEL TOOL...` でも可） |
| `ano provider list` | 接続先の一覧（有効・無効、URL、登録したモデル、モデルの絞り込み、フォールバック先）を表示します（[接続先の管理](providers.md#接続先の管理)） |
| `ano provider add/set/remove/enable/disable NAME` | 設定ファイルを直接編集せずに、接続先を追加・変更・削除・有効化・無効化します |
| `ano preset list` | 登録したモデル（`[models]`）と、ロールごとの割り当てを表示します（[モデルとロール](providers.md#モデルとロール)） |
| `ano preset role ROLE NAME` | メインのエージェント（`default`。`[agent].model`）・サブエージェント（`delegate`）・レビュー担当（`review`）・承認の判定（`approval`）・自動化のトリアージ（`triage`）に使うモデルを、登録した名前で選びます |
| `ano model list [--provider NAME]` | 接続先に接続して提供されるモデル（と登録したモデル）をすべて表示し、設定で有効なものに印を付けます（[モデルの有効化](providers.md#接続先の管理)） |
| `ano model add/remove MODEL... [--provider NAME]` | モデル一覧を返さない接続先（ChatGPT サブスクリプションなど）に、使うモデル名を登録・削除します |
| `ano model edit [--provider NAME]` | 接続先のモデルをチェックリストで有効化・無効化し、設定ファイルに保存します（`ano model enable/disable MODEL... [--provider NAME]` でも可） |
| `ano mcp login LABEL` | OAuth が必要な MCP server を認可し、トークンを保存します（`ano mcp logout LABEL` で削除。[OAuth 認証](mcp.md#oauth-認証)） |

共通オプションは `--config PATH`（設定ファイル）と `--user NAME`（`[users]` のユーザー、既定 `default`）です。

## `ano run` / `ano chat` の主なオプション

| オプション | 内容 |
| --- | --- |
| `--workspace PATH` / `--allow-writes` | workspace（既定はカレントディレクトリ）と書き込み許可（[権限と検証コマンド](#権限と検証コマンド)） |
| `--allow-exec` | `workspace_exec` でのコマンド実行を許可（[コマンド実行](tools.md#コマンド実行workspace_exec)） |
| `--preset NAME` | `[models]` に登録したモデルを、名前で選ぶ（接続先と推論の強さも登録した値になる）。`default` は `[agent].model`。`--provider`・`--model`・`--reasoning-effort` はその上に重なる（[モデルとロール](providers.md#モデルとロール)） |
| `--provider NAME` | `[providers]` の接続先を使う（省略時は `[agent].model` の接続先）。その接続先に登録したモデルに切り替わる（[接続先の切り替え](providers.md#複数の接続先を切り替える)） |
| `--model NAME` | モデルを変更（選んだ接続先でのモデル名） |
| `--reasoning-effort LEVEL` | 推論の深さ（`none`・`minimal`・`low`・`medium`・`high`・`xhigh`・`max`・`ultra`。対応範囲はモデルによる。`max`・`ultra` は ChatGPT サブスクリプションの Codex モデルなど） |
| `--goal TEXT` | ゴール（最終的にどうなっていればよいか。満たすべき条件も文中に書ける）を指定し、達成が確認されるまで作業を続ける。プロンプトは省略可（`run` のみ。chat では `/goal`。[ゴールと完了条件](agent-runtime.md#ゴールと完了条件)） |
| `--image PATH` / `--audio PATH` | 画像・音声を入力に追加（複数指定可、`run` のみ） |
| `--disable-tool NAME` | この実行だけ tool を無効化（複数指定可） |
| `--session PATH` / `--recover-session` | 会話を保存・再開（[セッション](agent-runtime.md#会話セッション)） |
| `--compact-threshold-bytes N` / `--max-total-tokens N` | 履歴の圧縮とトークン上限（[圧縮と上限](agent-runtime.md#履歴の圧縮)） |
| `--max-tool-rounds N` | この実行で送る Responses 要求の回数の上限（`agent.max_tool_rounds` を上書き。既定は 100。最後の1回は tool を使わない報告に充てる）。暴走を止める歯止めで、費用の予算には `--max-total-tokens` を使う |
| `--approval-mode MODE` | MCP 呼び出しの承認方法。`ask`（確認）・`auto`（判定用モデルが審査して許可・拒否し、確認はしない。既定）・`allow`・`deny`（[承認モード](mcp.md#承認モード)） |
| `--auto-approve-mcp` / `--non-interactive` | `--approval-mode allow` / `deny` と同じ |
| `--json` | 結果を1つの JSON オブジェクトとして stdout へ出力（`run` のみ） |
| `--quiet` / `--verbose` | 進捗ログを省略 / 途中経過もすべて残し、引数と結果を含めて詳しく表示 |
| `--raw` | 回答の Markdown を整形せずにそのまま出力。stdout が端末のときは、既定で回答を生成しながら表示し、見出し・太字・リスト・表を端末向けに整形します（パイプ先や `--json` では完了後にそのまま出力。`NO_COLOR` を設定すると色と文字装飾を省略。[ストリーミング](agent-runtime.md#回答のストリーミング)） |

```sh
ano run "この画像を説明して" --image ./diagram.png
ano run "この音声の内容に答えて" --audio ./instruction.wav --model gpt-audio-1.5
ano run --disable-tool echo "echo は使わずに答えて"
ano tools
```

## 対話モード

`ano chat` は1つの会話を保ったまま、続けて指示を出せるモードです。前のターンの調査結果や作業計画を引き継ぎます。

```sh
ano chat --allow-writes
ano chat --allow-writes --session .ano/review.json   # 終了後も会話を保存し、あとで再開
```

| 入力 | 動作 |
| --- | --- |
| テキスト | エージェントへの指示として送信 |
| `/plan` / `/usage` | 作業計画 / この会話のトークン使用量を表示 |
| `/model [NAME]` | 現在のモデルを表示 / 今の接続先のまま NAME に切り替える |
| `/models` | 今の接続先が提供するモデルの一覧（使用中と無効なものに印を付ける） |
| `/provider [NAME [MODEL]]` | 接続先の一覧を表示 / 接続先 NAME（とモデル MODEL）に切り替えて会話を続ける（[接続先の切り替え](providers.md#複数の接続先を切り替える)） |
| `/preset [NAME]` | 登録したモデルの一覧を表示（今の設定と一致するものに印） / 登録したモデル NAME と、その接続先・推論の強さに切り替える。`/preset default` で設定の既定に戻る（[モデルとロール](providers.md#モデルとロール)） |
| `/effort [LEVEL]` | 推論の強さを表示 / LEVEL に変える（モデルはそのまま） |
| `/goal TEXT` | ゴールを指定して作業を始める。`/goal` で表示、`/goal clear` で解除 |
| `/skill [観点]` | この会話で上手くいった手順をスキルとして保存するよう依頼する（`[skills]` 有効時。保存は承認モードで確認） |
| `/compact` | 会話を今すぐ圧縮する（要約などで履歴を小さくし、コンテキストを空ける。[履歴の圧縮](agent-runtime.md#履歴の圧縮)） |
| `/clear` | 新しい会話を始める（`--session` 指定時は使えません） |
| `/help` | コマンド一覧 |
| ↑ / ↓ | 以前の入力を呼び出す |
| `/exit`、Ctrl+D | 終了 |
| Ctrl+C | 実行中のターンだけを中断し、会話は続ける（完了した操作は巻き戻しません） |

承認モードの既定は `auto` です。判定用モデルが依頼の範囲内で危険の少ない呼び出しを自動で承認し、それ以外は確認せずに拒否して理由をモデルに返します（[自動承認](mcp.md#自動承認auto)）。すべてを自分で確認するには `--approval-mode ask` か、設定の `[agent] approval_mode = "ask"` を使います。端末では全角文字の表示幅を考慮する行編集を使うため、IME での日本語入力や削除も正しく表示されます。`--session` を付けない場合、会話はプロセス内のメモリだけに保持されます。MCP の承認は同じ端末で確認します。stdin をパイプで渡すと、1行ずつ指示として処理します（承認は拒否されます）。

ブラウザから使う `ano web` は [docs/web.md](web.md) を参照してください。

## 画像・音声入力

音声入力には `input_audio` に対応したモデル（例: `gpt-audio-1.5`）を指定してください。画像と音声を同じリクエストで使う場合は、両方に対応したモデルが必要です。

## 権限と検証コマンド

`ano run` と `ano chat` の権限は、コマンドラインで選びます。workspace は `--workspace`（既定はカレントディレクトリ）、書き込みは `--allow-writes`、`workspace_exec` でのコマンド実行は `--allow-exec`、承認方法は `--approval-mode` です。どれも指定しなければ、カレントディレクトリを読み取り専用で調べます。使える tool は `[users.<id>]` の `allowed_tools`・`disabled_tools` で絞り、この実行だけ外す tool は `--disable-tool` で指定します。

```toml
[users.default]
allowed_tools = ["workspace_*", "history_*"]   # 書かなければすべての tool
```

```sh
ano run --workspace ~/repo --allow-writes --allow-exec "失敗しているテストを直して"
```

`workspace_check` で実行できる検証コマンドは、設定ファイルの `[checks.NAME]` に登録します。`ano run` と `ano chat` が使い、`ano web` と `ano acp` のセッションでは使えません。検証コマンドは ano の OS 権限でプロジェクトのコードを動かすので、信頼できる workspace でだけ使ってください。`timeout_secs` の既定は 90 秒です。

```toml
[checks.test]
program = "cargo"
args = ["test", "--locked"]
description = "プロジェクトのテストを実行"
timeout_secs = 900
```

Webhook のジョブと自動化のルールは、コマンドラインの代わりに設定の `run`（`[webhook.run]`・ルールの `run`）で権限と検証コマンドを決めます（[Webhook](webhook.md)、[自動化](automation.md)）。

以前の版の名前付きの実行環境（`[environments.<name>]`・`--environment`・ルールの `environment`）はなくなりました。`[environments]` を書いた設定ファイルは、移し先（ルールの `run`・`[webhook.run]`）を示すエラーで読み込みを止めます。

## 出力とログ

進捗ログ（tool 名と状態、モデルの途中経過、作業計画の更新）は stderr に出力します。stdout が端末なら、回答は生成しながら stdout に表示します。`--json` の出力は次のフィールドを持ちます。

| フィールド | 内容 |
| --- | --- |
| `text` | 最終回答 |
| `response_id` | 最後の応答の ID |
| `events` | tool 呼び出しなどのイベント（引数と結果を含む） |
| `outcome` | 作業計画から見た完了状態（`completed` / `blocked` / `incomplete`） |
| `plan` | 作業計画（ゴールがあれば `plan.goal` に完了条件ごとの状態と根拠） |
| `usage` | この実行のトークン使用量 |
| `stop_reason` | 停止理由（`final_answer` / `round_limit` / `token_limit` / `usage_unavailable` / `no_progress`） |

```sh
ano run --json --quiet "実装の概要を説明して" | jq .outcome
```

実行エラーは非ゼロの終了コードと stderr のメッセージで返ります。正常終了でも未完了の工程が残る場合があるため、自動処理では `outcome` も確認してください（[作業計画と完了判定](agent-runtime.md#作業計画と完了判定)）。
