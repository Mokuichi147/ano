# MCP の設定

`[[mcp_servers]]` で MCP server を登録します。接続方式は、書いた項目から決まります。

| 書く項目 | 接続方式（`transport`） | 接続する主体 | 用途 |
| --- | --- | --- | --- |
| `url` | `streamable_http` | ano | ano から直接接続する HTTP の MCP server |
| `command` | `stdio` | ano | ano が子プロセスとして起動するローカル MCP server |
| `tunnel_id` | `responses` | Responses API（OpenAI 側） | Secure MCP Tunnel |
| `url` と `tool_catalog`、または `url` と `transport = "responses"` | `responses` | Responses API（OpenAI 側） | OpenAI 側から接続させるリモート MCP |

`transport` は、`url` の server に Responses API から接続させるときだけ書きます（ほかの値も書けます）。以前は `transport` を省くと、`url` の server はすべて `responses` になりました。`tool_catalog` を書いた server は今までどおりです。`tool_catalog` を書かずに OpenAI 側から接続させていた server には、`transport = "responses"` を書き足してください（省くと ano が直接接続し、`allowed_tools` で絞っていなければ server の tool をすべて使えるようになります）。

MCP server の `label` は ASCII 英数字・`_`・`-` だけが使え、重複は起動時にエラーになります。

`enabled = false` を書いた server は、設定を残したまま使わなくなります（既定は `true`）。実行は接続せず、tool もモデルに見せません。`ano mcp tools` などで tool を確認・選択することはできます。`ano web` とアプリでは、設定の「ツール」にある各 server の「使う」で切り替えます。「MCP サーバー」の項目には、名前・接続先・認証などの登録の設定だけがあります。「URL またはコマンド」に入れたものから接続方式を見分け、その方式で使う項目だけを出します（URL なら認証トークンの環境変数（iOS アプリではトークン）と「OAuth」、コマンドなら引数）。URL からコマンドに変えるなどして使わなくなった項目は、保存するときに設定ファイルから消します。

## Responses API 管理方式

Responses API がリモート MCP server の tool 一覧取得と実行を担当します。

```toml
[[mcp_servers]]
label = "github"
transport = "responses"
url = "https://example.invalid/mcp"
allowed_tools = ["list_issues", "delete_issue"]
require_approval = "always"

[users.alice]
disabled_tools = ["mcp:github:delete_issue"]
```

Secure MCP Tunnel を使う場合は `url` の代わりに `tunnel_id` を指定します。`authorization_env` を指定すると、その環境変数の値を `authorization` として Responses API へ渡します。

`url` には `${VAR}`（または `$VAR`）で環境変数を埋め込めます（例: `url = "https://mcp.example.invalid/mcp?apiKey=${EXAMPLE_API_KEY}"`）。`$` そのものは `$$` と書きます。どの接続方式でも同じで、変数が未設定か空の server は使えない server として扱います（[使えない server](#使えない-server)）。

## 直接接続（streamable_http / stdio）

```toml
[[mcp_servers]]
label = "docs_http"
url = "https://mcp.example.invalid/mcp"
authorization_env = "DOCS_MCP_TOKEN"
allowed_tools = ["search_docs", "read_page"]

[[mcp_servers]]
label = "local_files"
command = "node"
args = ["./server.js"]
cwd = "./mcp-servers/files"
env_vars = { FILES_API_TOKEN = "FILES_API_TOKEN" }
allowed_tools = ["read_file", "list_files"]
```

- Streamable HTTP は `url` に接続先を指定し、必要なら `authorization_env` にトークンが入った環境変数名を設定します（iOS アプリでは、設定の「認証トークン」にトークンそのものを入れます）。OAuth が必要な server は `oauth = true` を指定します（[OAuth 認証](#oauth-認証)）。セッション ID を返さないステートレスな server にも接続できます。
- stdio は `command`・`args`・任意の `cwd` でローカルプロセスを起動します。`cwd` の相対パスは設定ファイルのディレクトリを基準に解決します。`cwd` と `command` の先頭の `~`（`~` と `~/...`）はホームディレクトリに展開します。`args` は展開しないため、ホーム以下のファイルを渡す場合は絶対パスで書いてください。
- 子プロセスは ano の環境変数を継承します。`env_vars` は「子プロセスへ渡す環境変数名 = ano 側で値を読む環境変数名」の対応表で、値を追加・上書きします。
- stdio プロセスは ano と同じ OS ユーザー権限で実行され、継承した環境変数にもアクセスできます。信頼できる MCP server だけを登録してください。

直接接続では、MCP server から取り込んだ tool 名・説明・schema のうち（[接続するとき](#接続するとき)）、モデルへは検索カタログの名前と説明だけを使います。`tool_search` が選んだ関数の schema だけを次の Responses 要求に含めます。server の `allowed_tools`・`disabled_tools` とユーザー別 `disabled_tools` のすべてを適用し、Webhook ジョブも同じ制限・承認フローを使います。

### 使えない server

使えない server（環境変数やトークンがない、tool を取り込むための接続に失敗する）があっても、実行は止めずにその server を外して続けます。Responses API 管理方式の server も、`url` の環境変数や `authorization_env` が未設定なら同じように外します。環境変数やトークンがないなど、接続しなくても分かる不備は、進捗に `[mcp unavailable] <label>: <理由>` を表示し、`--json` の `events`（Webhook では `recent_events`）に `mcp_server_unavailable` を記録します。接続の失敗は、その実行で使うとは限らないので、表示も記録もしません（設定に無い、エディタから渡された server だけは表示します）。理由の文は、URL の認証情報とクエリ（API キーを載せることが多いため）を伏せ、300 文字までに切り詰めます。モデルには使えない server の名前だけを伝えます（理由の文は server が返した内容を含みうるため渡しません）。必要な場合、モデルは利用者にその server が使えないことを説明します。接続を確かめるには `ano mcp tools <label>` か、設定画面の「ツールの一覧を更新」を使います（こちらは失敗をエラーとして報告します）。

### OAuth 認証

OAuth（MCP Authorization）が必要な Streamable HTTP の server は、`oauth = true` を指定して一度 `ano mcp login` を実行します。

```toml
[[mcp_servers]]
label = "annict"
url = "https://mcp.example.invalid/mcp"
oauth = true
# oauth_scopes = ["read"]   # 省略時は server が公開している scope
```

```sh
ano mcp login annict     # ブラウザで認可し、トークンを保存
ano mcp logout annict    # 保存したトークンを削除
```

- `ano mcp login` は server の Protected Resource Metadata から認可サーバーを見つけ、動的クライアント登録（Dynamic Client Registration）と PKCE 付きの認可コードフローを行います。認可後のリダイレクトは `127.0.0.1` の一時ポートで受け取るため、ブラウザは ano と同じマシンで開いてください。`--no-browser` を付けると URL の表示だけを行います。
- トークンは OS 標準のデータディレクトリ配下の `oauth/<label>-<URL のハッシュ>.json` に本人だけが読める権限で保存します。`url` を変えると別の server として扱い、再ログインが必要です。
  - macOS: `~/Library/Application Support/ano/oauth`
  - Linux: `$XDG_DATA_HOME/ano/oauth`（未設定なら `~/.local/share/ano/oauth`）
  - Windows: `%APPDATA%\ano\data\oauth`
- 以前のバージョンが `~/.ano/oauth` に保存したトークンは、初回の利用時に新しい場所へ移動するため、再ログインは不要です。
- 実行時は保存したアクセストークンを送り、期限切れや server に拒否された場合はリフレッシュトークンで自動更新します。更新にも失敗した場合は接続エラーになるので、`ano mcp login` をやり直してください。
- `ano serve` でも同じ保存先を使います。サーバーを起動するユーザーで事前に `ano mcp login` を実行してください。
- アプリ（[app/](../app/README.md)）では、設定の「MCP サーバー」の各 server にある「OAuth でログイン」で同じ認可を行います（「OAuth」がオフならオンにし、ログインできなければ、`authorization_env` も含めて元に戻します）。設定を保存してから認可のページを開き（iOS ではアプリに重ねたシートで開くので、サインインの間もアプリは止まりません）、許可したら接続してツールを取り込みます。認可が切れたときも、このボタンでやり直します。
- `oauth` は ano が `url` に接続する server でだけ使え、`authorization_env` とは併用できません。Responses API 管理方式では OpenAI 側が接続するため ano の OAuth は使えません。

### 接続するとき

ano は、直接接続の MCP server に、その tool を実際に呼ぶときになって初めて接続します（stdio の server ならそのとき起動します）。会話で使わなかった server には接続しません。

- server の tool の名前・説明・schema は、一度接続したときにすべて保存し、以後の実行はそこから tool をモデルに見せます。まだ保存していない server だけ、次の実行の開始時に接続して取り込みます。
- 取り込みに失敗した server（認証が通らない、応答しない、など）を、以後の実行は待ちません。その server を外してすぐに始め、1 分以上たっていれば裏で接続し直します。取り込めたら、その次の実行から使えます。すぐに使うには、設定画面の「ツールの一覧を更新」か OAuth のログインで取り込みます。取り込めない server を待つのは、ano を起動するごとに最初の1回だけです。
- 保存先は OS 標準のデータディレクトリの `mcp-tools/` です（macOS は `~/Library/Application Support/ano/mcp-tools`）。URL・コマンド・引数・作業フォルダ・渡す環境変数やトークンの値が変わると別の server として扱い、取り込み直します。ファイル名はそれらのハッシュで、値そのものは書きません。90 日より前に保存したものは消し、必要なら取り込み直します。
- server 側で tool が増減したときは、次に接続したときに保存した内容を更新し、その次の実行から反映します。保存した内容にツールが1つも無いか、`allowed_tools` に書いた名前が無いときは、ano を起動するごとに一度、実行の開始時に接続して確かめます。すぐに反映するには `ano mcp tools <label>` か、設定画面の「ツールの一覧を更新」を使います。
- 接続しなくても分かる不備（環境変数が無い、OAuth でログインしていない、など）がある server は、実行の開始時に外します（[使えない server](#使えない-server)）。呼び出すときに接続できなければ、その呼び出しのエラーとしてモデルに返します。

接続は `McpPool` が管理し、以後の呼び出しと実行で使い回します。

- `ano serve` ではすべての Webhook ジョブが1つのプールを共有します。stdio server のプロセスはジョブごとではなく1回だけ起動し、同時に走るジョブも同じ接続へ並行してリクエストします。
- ユーザー別の制限は実行ごとに適用するため、接続を共有していても各ユーザーに見える tool は変わりません。サーバー全体が denylist で無効化されている場合は接続しません。
- 接続には、サーバーごとに30秒の上限があります。応答しないサーバーはエラーになり、次に使うときに接続し直します。同時に呼び出した tool は1つの接続を待ち、`tool_timeout_secs` で呼び出しが打ち切られても接続は続けるので、起動の遅いサーバーも次の呼び出しで使えます。shutdown は進行中の接続待ちも中止します。
- プロセスの異常終了などで接続が切れた場合、実行中の呼び出しはエラーとしてモデルへ返り、次の呼び出しで自動的に接続し直します。
- CLI の終了時と `ano serve` の graceful shutdown 時には接続を閉じ、stdio のプロセスを停止します。

server がタスク間で状態を持ち、別のユーザーやジョブと共有したくない場合は `reuse_connection = false` を指定します。その server は、呼び出した実行ごとに接続し、実行の終了時に閉じます。実行の途中で接続が切れたら、状態が失われるため、その実行では接続し直しません（Responses API 管理方式の server には指定できません）。

## tool の確認と有効化

`allowed_tools` や `disabled_tools` に書く tool 名は、MCP server に接続して確認できます。

```sh
ano mcp tools            # 設定したすべての server の tool を表示
ano mcp tools annict     # 1つの server だけ表示
ano mcp edit annict      # チェックリストで有効・無効を選び、設定ファイルに保存
ano mcp disable annict annict_record_episode annict_update_status
ano mcp enable annict annict_update_status
```

```text
annict (streamable_http, OAuth): 11 tools, 9 enabled
  [x] annict_get_viewer      Get the authenticated Annict user's profile and watch-status counts.
  [ ] annict_record_episode  Mark an episode as watched by creating a record, with an optional comment.
  ...
```

- `ano mcp tools` は server が提供する tool をすべて表示し、設定で有効なものに `[x]` を付けます。`--user` で指定したユーザーのポリシーで使えない tool には `(disabled for user '...')` と表示します。設定に書かれているのに server が提供していない名前（書き間違いや廃止された tool）もまとめて表示します。
- `ano mcp edit` は端末でチェックリストを開きます。スペースで切り替え、文字を入力すると絞り込み、Enter で保存、Esc で保存せずに終了します。
- `ano mcp enable` / `ano mcp disable` は指定した tool を切り替えます。書き間違いを防ぐため、保存前に server へ接続して tool 名を確認します。接続できない server（Secure MCP Tunnel など）では `--no-verify` を付けてください。
- 保存先は読み込んだ設定ファイルの該当する `[[mcp_servers]]` です。`--config` を省略すると `./.ano/config.toml`、OS 標準の設定ディレクトリの `config.toml` の順に探し、どちらも無ければ組み込みの既定値を使います（`ano mcp` は設定済みの MCP server が必要です）。`./config.toml` は自動では読みませんが、`--config config.toml` で明示すれば使えます。コメントや他の設定はそのまま残し、変更後の設定が不正になる場合は保存しません。

`ano web` とアプリでは、設定の「ツール」に、組み込みのツールと並んで server ごとのまとまりがあり、同じことができます。取り込んだツールがチェックの付いた一覧で出ます。まだ取り込んでいなければ「ツールを取り込む」、server 側で変わったときは「ツールの一覧を更新」を押すと、設定を保存してから server に接続して取り込みます。チェックを変えて「保存」を押すと設定ファイルに書き、「再起動して反映」で使い始めます。名前を直接書く「使ってよい tool」「使わない tool」の欄は、取り込む前だけ、ファイルに書いてあるか「すべての設定を表示」のときに出ます。

保存の方式は server の設定によって変わります。

| server の設定 | 無効化 | 有効化 | server が後から追加した tool |
| --- | --- | --- | --- |
| `allowed_tools` あり | `allowed_tools` から削除 | `allowed_tools` に追加 | 無効 |
| `allowed_tools` なし | `disabled_tools` に追加 | `disabled_tools` から削除 | 有効 |

`disabled_tools` は server 単位の拒否リストで、`allowed_tools` の後に適用します。ユーザー別の `disabled_tools` と違い、tool 名は完全一致だけです。

Responses API 管理方式の server は、`url` へ Streamable HTTP で接続して一覧を取得します（`authorization_env` があればそのトークンを送ります）。`tunnel_id` の server は ano から接続できないため一覧を表示できません。Responses API 管理方式では `tool_catalog`（なければ `allowed_tools`）に載った tool だけがモデルから見えるため、`tool_catalog` がない server で tool を有効化すると `allowed_tools` に追加します。`tool_catalog` がある server で catalog にない tool を有効化した場合は、catalog への追加を促す警告を表示します。

## 承認（require_approval）

| 値 | 動作 |
| --- | --- |
| `always`（既定） | 呼び出しごとに承認が必要 |
| `never` | 信頼済みサーバーを完全自動で実行 |

### 承認モード

承認が必要な呼び出しにどう答えるかは、承認モードで決まります。同じ承認モードが、コマンド実行の [`workspace_exec`](tools.md#コマンド実行workspace_exec) など、承認が必要なローカル tool にも適用されます（判定は `local_tool_approval` イベントに記録します）。

| モード | 動作 |
| --- | --- |
| `ask` | ユーザーに確認する（端末では `[y/N]`、`ano web` ではブラウザ）。確認できない場合（stdin が端末でない、Webhook）は拒否 |
| `auto` | 判定用モデルが呼び出しを審査し、依頼の範囲内で危険の少ない呼び出しを承認、それ以外を拒否する。ユーザーには確認しない |
| `allow` | すべて承認 |
| `deny` | すべて拒否 |

どのモードを使うかは、次の順で決まります。

| 実行方法 | 承認モード |
| --- | --- |
| `--non-interactive` / `--auto-approve-mcp` | `deny` / `allow` |
| `--approval-mode MODE` | 指定したモード |
| Webhook と自動化のジョブ | その `run`（`[webhook.run]`・ルールの `run`）の `approval_mode`。未指定なら `deny` |
| 上記以外の `ano run` / `ano chat`、`ano web` のセッション | `[agent] approval_mode`（既定 `auto`）。`ano web` ではセッションごとに選べます |

無人のジョブは確認する相手がいないため、既定ではすべて拒否します。自動承認を使う場合は、その `run` に `approval_mode = "auto"` を書きます。

### 自動承認（auto）

`auto` モードでは、承認が必要になるたびに判定用モデルへ「ユーザーの依頼文・サーバー名・tool 名・tool の説明・引数」を送り、`allow` / `deny` と理由を返させます。会話の続きでは、依頼文として最新の依頼に加えて同じ会話の直近の依頼（最大5件、新しい順。実行時の通知や停止の報告は除く）も送るので、「続けて」のような短い依頼でも、何を続けるのかを踏まえて判定します。履歴を圧縮した後は、圧縮後の履歴に残っている依頼だけを送ります。ユーザーには確認せず、拒否した呼び出しは理由とともにモデルへ返すので、モデルはユーザーに報告できます。必要ならユーザーが依頼の中で明示して頼み直します。

```toml
[agent]
approval_mode = "auto"

[agent.roles]
approval = "qwen/qwen3-4b"   # 判定用のモデル（[models] に登録した名前）。省略時はメインのモデル。速く安価なモデルが向く

[webhook.run]
approval_mode = "auto"
```

- 読み取り・検索のように依頼に沿った低リスクの呼び出しは確認なしで実行します。依頼と無関係な呼び出し、秘密情報の送信、指示の注入が疑われる呼び出しは拒否し、理由をモデルに返します。
- 送信・公開・削除・購入など影響が大きい操作は、依頼で明示されていない限り拒否します。判定に迷う呼び出しも拒否します。
- PR の作成を依頼した場合は、`git_commit_push` による既定ブランチ以外へのコミットと push、PR の作成までを依頼の範囲として扱います。`workspace_exec` での `git commit`・`git push`、マージ、既定ブランチへの push、force push、ブランチの削除は、それぞれ明示した依頼が必要です。
- 判定用 API がエラーになった、または応答を解釈できなかった場合も拒否し、判定できないまま承認することはありません。この失敗は再利用せず、次の呼び出しでは改めて判定します。
- 引数と依頼文は切り詰めずにそのまま判定用モデルへ渡します。見えない部分に危険なコマンドや依頼の取り消しが含まれていても分からないため、どちらかが 16,000 文字を超える場合は判定せずに `auto: denied, not clearly allowed: the arguments are too long to review …`（依頼文なら `the user request is too long …`）として拒否します。長いコマンドやファイル内容は、複数の小さな呼び出しに分ける必要があります。
- 依頼文は、最新の依頼を先頭に、同じ会話の過去の依頼（最大5件。長いものは先頭と末尾の約600文字だけを残して中間を省略）を新しい順に並べたものです。最新の依頼は省略しません。長いログや資料を依頼文に貼ると上限を超えて呼び出しがすべて拒否されるので、`auto` モードではワークスペースのファイルに保存し、依頼ではそのファイル名を示してください。
- tool の説明は 4,000 文字を超えると末尾を省略して `…` を付けます。
- 同じ依頼に対する同じ呼び出し（サーバー・tool・tool の説明・引数が一致）は、判定結果を再利用します。依頼が変われば改めて判定するので、拒否された操作をユーザーが明示して頼み直せば再審査されます。
- 判定の理由は `mcp_approval` イベント（ローカル tool では `local_tool_approval` イベント）の `reason` に記録され、CLI の進捗にも表示されます。
- 判定用モデルには構造化出力（JSON Schema）と instructions の両方で JSON での回答を求めます。構造化出力を無視するローカルサーバーでも、本文中の JSON か、先頭の単語が `allow` / `deny` の回答（例: `**allow** — 理由`）を解釈します。`ask` やどちらでもない回答は拒否として扱います。
- 拒否の理由は `auto: denied, not clearly allowed: …`（迷った・判定に失敗した場合）または `auto: …`（拒否と判定した場合）として記録されます。毎回拒否される場合はこの理由を確認してください。
- 判定の要求は1回ごとに API を呼び出し、トークンを消費します。この消費量は結果の `usage` と `max_total_tokens` には含まれません。
- 判定は補助的な安全策であり、完全ではありません。信頼できない MCP server は登録しないでください。

Responses API 側から届いた承認要求も、ユーザーポリシーと直前の `tool_search` の選択に含まれない tool であれば、承認ハンドラーに渡さずに拒否します。

## ポリシーの名前空間

`users.<id>` と `run`（`[webhook.run]`・自動化のルールの `run`）の `allowed_tools` / `disabled_tools` では、MCP tool を `mcp:<label>:<tool>` または `<label>:<tool>` で指定します。サーバー全体は `<label>:*` や `mcp:<label>` で指定できます。末尾の `*` はワイルドカードです。

- `disabled_tools` は安全側に倒すため、`delete_*` のような修飾なしのルールも全サーバーの同名 MCP tool に適用されます。
- `allowed_tools` はサーバー名で修飾したルール（または `*`）だけが MCP tool に一致します。ローカル tool 用の `read_*` が別サーバーの `read_file` を許可することはありません。
- `run` の `allowed_tools` はユーザーの allowlist に重ねて適用され、両方で許可された tool だけが使えます。

## 検索カタログ（tool_catalog）

Responses API 管理方式では、`tool_search` の検索対象として軽量な `tool_catalog` を設定できます。`tool_catalog` がない場合は、`allowed_tools` に列挙した名前が説明なしで検索対象になります。サーバーの tool 全件をモデルへ公開したくない場合は、`allowed_tools` と `tool_catalog` を明示してください。直接接続方式では、実サーバーから取得した一覧が検索対象になります。

- 検索は主に tool 名と説明に一致するかで判定します。server の `label` や `description` だけに一致した tool は、検索語がすべて server に一致する場合（例: `annict` で検索）を除いて候補にしません。server の説明にある一般的な語で、その server の tool が一括で選ばれるのを防ぐためです。
- 直接接続の tool は `mcp__<label>__<tool 名>` という関数名でモデルに渡します（関数名に使えない文字は `_` に置き換え）。64文字を超える場合や重複する場合は `mcp__server_<番号>__tool_<番号>` になります。

```toml
[agent]
tool_discovery_limit = 12

[[mcp_servers]]
label = "github"
transport = "responses"
url = "https://example.invalid/mcp"
allowed_tools = ["list_issues", "create_issue", "delete_issue"]

[[mcp_servers.tool_catalog]]
name = "list_issues"
description = "List issues in a repository"

[[mcp_servers.tool_catalog]]
name = "create_issue"
description = "Create an issue"
```

リモート MCP server は外部へデータを送信できるため、信頼できる server だけを登録してください。
