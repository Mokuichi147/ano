# 接続先とモデル

## 複数の接続先を切り替える

接続先は `[providers.<name>]` に名前を付けて登録します。名前は自由で、特別な名前や、無くてはならない接続先はありません。どれも追加・改名・無効化・削除ができます。接続先に書くのは、どこへどうつなぐか（URL・認証・API の種類）だけです。どのモデルを使うかは [`[models]`](#モデルとロール) に接続先と一緒に登録し、`[agent].model` にその名前を書くと、モデルと一緒に接続先と推論の強さも決まります。登録に無い名前を書くと、どの接続先で動かすか決まらないので、実行するとエラーになります。実行のときに `--model` で指定したモデルは、接続先が 1 つだけなら登録が無くてもそこで動かします。

使うモデルに組み込みの既定はありません。`[agent].model` を書かず、`--preset` や `--model` でも選ばずに実行すると、モデルを選ぶよう求めるエラーになります。

接続先を 1 つも書いていない間だけ、環境変数が指す接続先（`OPENAI_API_KEY` の OpenAI か、`OPENAI_BASE_URL` のサーバー）を使います。設定ファイルを作らずに `ano run --model NAME` で試すためのもので、一覧には出ず、接続先を 1 つでも追加すると使われなくなります。

```toml
[providers.lan]
base_url = "http://192.168.1.10:1234/v1"    # LAN の LM Studio

[providers.codex]
auth = "chatgpt"                             # ChatGPT サブスクリプション（base_url は指定不可）

[providers.claude]
wire_api = "anthropic"                       # Anthropic の API キー（ANTHROPIC_API_KEY）で Claude を使う

[models."qwen/qwen3-coder-30b"]
provider = "lan"

[models."gpt-5-codex"]
provider = "codex"

[agent]
model = "qwen/qwen3-coder-30b"               # 使うモデル（接続先は lan）

[webhook.run]
preset = "gpt-5-codex"                       # Webhook のジョブのモデル
```

```sh
ano run --preset gpt-5-codex "テストを実行して結果をまとめて"   # 登録したモデルを名前で選ぶ
ano run --provider lan --model qwen3:30b "..."                   # 接続先とモデルを両方指定
ano chat --provider codex                                        # codex に登録したモデル（gpt-5-codex）を使う
```

- 指定できる項目は `auth`・`chatgpt_auth_file`・`base_url`・`api_key_env`・`wire_api`・`timeout_secs`・`max_retries`・`stream`・`context_window` と、`enabled` です。省略した項目は既定値になり、ほかの接続先の値は引き継ぎません。`base_url` と `api_key_env` の既定値は OpenAI のもの（環境変数 `OPENAI_BASE_URL` があれば `base_url` はその URL。`wire_api = "anthropic"` なら Anthropic の既定値。[Claude（Anthropic API）](configuration.md#claudeanthropic-api)）になります。`context_window` はモデルが1回の要求で受け取れるトークン数で、履歴をその手前で圧縮します（LM Studio は自動で取得。[履歴の圧縮](agent-runtime.md#履歴の圧縮)）。
- モデルは「`[agent].model` → `--preset`/`--provider`/`--model`（無人の実行では `run` の指定） → 対話中の `/preset`/`/provider`/`/model`」の順に上書きします（[モデルとロール](#モデルとロール)）。
- 接続先だけを選んだ場合、今のモデルがその接続先に登録してあればそのまま使います。そうでなければ、`[agent].model` がその接続先のモデルならそれに、その接続先に登録したモデルが 1 つだけならそれに切り替わります。登録したモデルが無ければ、それまでのモデルの名前をそのまま使います（ほかの接続先に登録したモデルなら、エラーになります）。登録したモデルが複数あってどれとも決まらないときはエラーになるので、`--model` かモデルの名前（`--preset`）も指定してください。
- `ano chat` では `/provider lan` や `/model qwen3:30b` で、会話を保ったまま切り替えられます。接続先を変えると、それまでの会話が新しい接続先へ送られます。元の接続先でしか読めない暗号化された推論は履歴から除きます。OpenAI の `/responses/compact` で圧縮済みの会話は、ほかの接続先では読めないため移せません（`/clear` か新しいセッションで始めてください）。
- `--session` の会話は、切り替えた接続先・モデル・推論の強さを記録し、次に `--preset`・`--provider`・`--model` を付けずに再開したときもそれを使います（`--reasoning-effort` だけを付けた場合は、記録した接続先とモデルのまま推論の強さだけを変えます）。保存時と異なる接続先で再開するには `--provider` を明示してください。明示しない限り、別の接続先へ会話を送ることはありません。
- `ano serve` は、`run`（`[webhook.run]` と自動化のルールの `run`）が参照する接続先へ起動時に接続を確認し、ジョブごとにその `run` の接続先・モデル・推論の強さを使います。無効にした接続先やモデルを選ぶ `run` や、モデルが決まらない `run` は、起動時に警告を出し、それを使うジョブがエラーになります（あとで有効にすれば再起動は不要です）。

### 接続先の管理

`ano provider` で接続先を、`ano model` で接続先ごとのモデルを、設定ファイルを直接編集せずに管理できます。設定ファイルのコメントや書式は保ったまま該当箇所だけを書き換えます。書き換え後の設定が不正になる場合は保存しません。設定ファイルがなければ OS 標準の設定ディレクトリに作成します（[設定ファイル](configuration.md#設定ファイル)）。

```sh
ano provider add lan --base-url http://192.168.1.10:1234/v1 --fallback codex
ano provider add codex --auth chatgpt
ano provider add claude --wire-api anthropic
ano provider set lan --timeout-secs 120 --unset fallback   # 変更と削除
ano provider list                                          # [agent].model の接続先に (default)
ano provider rename lan desktop                            # 改名（run・フォールバック先・[models] の指定も追従）
ano provider remove codex                                  # モデル・run・フォールバック先が使っていれば拒否
```

使う接続先は、モデルを選んで決めます（`ano preset role default NAME` で `[agent].model` を変えます）。

使っている接続先は、消しても会話が黙って別の接続先に流れないように、使っているもの（`[models]` の登録・プリセット・`run`・フォールバック先）が残っている間は削除できません。`ano web` の設定画面で削除すると、その接続先のモデルの登録も一緒に外します。

tool と同じように、接続先とモデルを有効化・無効化できます。無効にした接続先やモデルは、`--provider`・`--model`・`run`・`/provider`・`/model` のどこから選んでもエラーになり、フォールバック先からも外れます。`ano model` の `--provider` は、`ano run`・`ano chat` と同じく接続先を選びます。省略すると、`list` はすべての有効な接続先、それ以外は既定の接続先が対象です。

```sh
ano model list                                   # すべての接続先の /v1/models を取得し、有効なものに [x]
ano model list --provider lan
ano model edit --provider lan                    # チェックリストで使うモデルを選ぶ
ano model disable qwen/qwen3-4b --provider lan
ano model enable 'qwen/*' --provider lan         # 末尾の * で前方一致
ano model add gpt-5.6-luna gpt-5.6-mini --provider codex   # 一覧を返さない接続先にモデル名を登録
ano provider disable codex                       # 接続先そのものを無効化（設定は残る）
```

- 設定ファイルでは `allowed_models`（許可リスト。指定時はこれに一致するモデルだけ）と `disabled_models`（拒否リスト）で表します。MCP の `allowed_tools`・`disabled_tools` と同じ考え方です。接続先そのものの無効化は `enabled = false` です。
- モデル一覧を返さない接続先（ChatGPT サブスクリプションや、`/v1/models` のないサーバー）では、`ano model add` で登録したモデル名（設定の `models`）を一覧として使います。一覧を返す接続先でも、一覧にないモデル名を登録して並べられます。
- `enable`・`disable` は、モデル名を「接続先の一覧＋登録したモデル」と照合します。未起動のサーバーで照合を省くには `--no-verify` を付けてください。

### フォールバック

`fallback` に接続先の名前を並べると、接続できない、タイムアウトした、または過負荷（408・429・5xx。リトライ後）の場合に、次の接続先で同じ要求を続けます。

```toml
[providers.lan]
base_url = "http://192.168.1.10:1234/v1"
fallback = ["lan2", "codex"]      # lan が使えなければ lan2、次に codex
```

- 要求のモデルが切り替え先にも登録してあれば、そのまま使います。そうでなければ、`[agent].model` がその接続先のモデルならそれを、そうでなければその接続先に登録したモデル（複数なら名前順で最初の有効なもの）を使います。登録したモデルが無い接続先では、要求と同じモデル名を使います。
- 400 などの要求そのものの誤りでは切り替えません。ストリーミングで回答の表示が始まった後も、表示の重複を避けるため切り替えません。
- 失敗した接続先は5分間、ほかの接続先の後に回します。毎回接続のタイムアウトを待つことはありません。
- 会話は元の接続先に紐づいたままです。切り替え先には、元の接続先でしか読めない暗号化された推論を除いた履歴を送ります。切り替え先の推論も履歴には残しません。OpenAI の `/responses/compact` で圧縮済みの会話と `/responses/compact` 自体は、元の接続先でしか扱えないため切り替えません。
- フォールバック先は、設定した順に1段だけたどります（フォールバック先の `fallback` はたどりません）。無効な接続先や、使うモデルが無効な接続先は飛ばします。起動時にログインや API キーの不足で使えない接続先は、警告を出して飛ばします。
- 会話の内容が別の接続先へ送られるため、送り先として問題のない接続先だけを `fallback` に並べてください。

## モデルとロール

使うモデルは `[models."<モデル名>"]` に登録し、そのモデルを動かす接続先と推論の強さ（`reasoning_effort`）を書きます。登録したモデルは、その名前で選べます。調査は LAN のローカルモデルで、設計の判断は別の接続先のモデルで、のように用途ごとに切り替えられます。

```toml
[models."qwen/qwen3-4b"]                 # 名前はモデルの名前。`.` や `/` を含むので引用符で囲む
provider = "lan"                         # このモデルを動かす接続先（省略時はそのとき使っている接続先）
reasoning_effort = "low"                 # このモデルの既定の強さ

[models."gpt-5-codex"]
provider = "codex"
reasoning_effort = "high"

[agent]
model = "qwen/qwen3-4b"                  # メインのエージェント（--preset などで選ばない実行）

[agent.roles]                            # ロールごとのモデル（`ano preset role ROLE NAME` でも設定できる）
delegate = "qwen/qwen3-4b"               # delegate_task のサブエージェント
review = "gpt-5-codex"                   # review_changes のレビュー担当
approval = "qwen/qwen3-4b"               # approval_mode = "auto" の判定用モデル（未設定ならメインと同じ）
triage = "qwen/qwen3-4b"                 # 自動化のイベントを振り分ける判定用モデル（未設定なら approval と同じ）

[webhook.run]
preset = "gpt-5-codex"                   # Webhook のジョブの既定（provider・model・reasoning_effort で上書き可）
```

```sh
ano run --preset gpt-5-codex "この設計の問題点を洗い出して"
ano run --preset gpt-5-codex --reasoning-effort medium "..."   # 登録した値の上に個別の指定を重ねる
ano preset role review gpt-5-codex                             # レビュー担当のモデル（--unset で解除）
ano preset role default qwen/qwen3-4b                          # メインのモデル（[agent].model。--unset で組み込みのモデルに戻す）
ano preset list                                                # 登録したモデルと、ロールごとの割り当て
```

- 登録したモデルは、`--preset`・`/preset`・`ano web` の選択欄・`run` の `preset`・`[agent.roles]` に名前を書いて選びます（オプションや項目の名前は `preset` のままです）。`ano web` の選択欄では、`/` より前（`qwen/` など）を省いて表示します。
- 推論の強さは、そのモデルに切り替わったときの既定値です。`--model` や `--provider` でそのモデルになったときにも効きます。`--reasoning-effort`・`/effort`・`run` の `reasoning_effort` は、その上に重なります。同じモデルを別の強さで動かすときは、これらで指定します。
- `provider` を書いたモデルの強さは、その接続先で使うときだけ効きます。
- 同じモデルを複数の接続先で使うときは、名前を `モデル名@接続先` にして接続先ごとに登録します（`provider` は書きません）。選ぶときもこの名前を書きます。`--provider` と `--model` でそのモデルになったときは、その接続先の登録の強さが効きます。`ano web` の選択欄では、同じモデルが並ぶときだけ `qwen3.8-27b（mainpc）` のように接続先を添えます。`ano provider rename` は、この名前と、それを書いたロール・`run` の `preset` も書き換えます。

  ```toml
  [models."qwen3.8-27b@mainpc"]
  reasoning_effort = "high"

  [models."qwen3.8-27b@strata"]
  reasoning_effort = "medium"
  ```

- 名前の最後の `@` より後ろは、設定にある接続先の名前のときだけ接続先として読みます。それ以外（`claude-sonnet@20240620` など）は、名前全体がモデルの名前です。
- `default` は予約された名前で、`[agent].model` と、無人の実行では `run` の指定から決まる既定の組を表します。`--preset default` や `/preset default` で、セッションに記録した組や対話中の切り替えから既定に戻せます。
- `[agent].model` は、`--preset` などで選ばない実行でメインのエージェントが使うモデルです。`ano preset role default NAME` では、登録した名前を書きます。
- ロールを指定しないと、サブエージェント・レビュー担当・承認の判定は、メインのエージェントと同じ接続先・モデルで動きます。
- ロールのモデルが使えないとき（接続先やモデルを無効にした、ログインや API キーが無い）は、警告を出して、そのロールを指定しないときと同じモデルで動きます。ロール 1 つのために実行全体は止まりません。承認の判定もこのときメインのモデルが行います。サーバーが応答しないだけのときは切り替えません（接続先の [`fallback`](#フォールバック) で指定します）。登録に無い名前を書いた設定ファイルは、これまでどおりエラーです。
- `ano web` とアプリの設定では、メインのモデルとロールのモデルを、「モデル」に登録したもの（以前のプリセットも含む）から選びます。接続先がオフのモデルには「（接続先がオフ）」と付き、ロールに選んでいると代わりに使うモデルを下に示します。
- 自分の差分を同じモデルに確認させると見落としも同じになりがちなので、`review` だけ別のモデルにする使い方が効果的です。レビュー担当やサブエージェントを別の接続先にすると、その接続先へ作業の内容（依頼・差分・ファイルの内容）が送られます。
- `ano provider rename` は `[models]` の `provider` も書き換えます。`[agent].model` の接続先は無効にできません（先に `ano preset role default NAME` で別のモデルにしてください）。
- `[models]` を書いたファイルは、この表に対応する前の `ano` では読めません。

### 以前のプリセット（`[presets]`）

接続先・モデル・推論の強さに別の名前を付ける `[presets.<name>]` は、`[models]` に置き換わりました。書いてあるファイルはそのまま読め、名前もこれまでどおり選べますが、`ano web` の設定画面には出ません。`ano preset add/set/edit/remove` は、この表の手入れ用に残っています。移すときは、プリセットの `model` を名前にして `[models."<モデル名>"]` を作り、`provider` と `reasoning_effort` を写して、`[agent.roles]` などに書いた名前をモデルの名前に変えます。`[models]` と同じ名前のプリセットは置けません。

### 以前の書き方

以前は、`[agent]` に `provider`（既定の接続先）・`reasoning_effort`・`approval_model` を、`[agent.roles]` に `default` を、接続先に `model`（その接続先に切り替えたときのモデル）と `approval_model` を書いていました。こう書いたファイルもそのまま読め、読み込むときに今の書き方へ読み替えます。`ano web` の設定画面で保存したときや、`ano provider` などのコマンドで設定ファイルを書き換えたときは、今の書き方で書き戻します。

- `[agent.roles].default` は `[agent].model` になります。そのプリセットが接続先や推論の強さを書いておらず `[agent]` から受け継いでいた場合は、受け継いだ値でモデルを `[models]` に登録して、その名前にします。
- `[agent].provider` と、その接続先の `model` は、そのモデルを `[models]` に登録して `[agent].model` にします（同じモデルと接続先の登録やプリセットがあればその名前を使います）。`[agent].reasoning_effort` は、そのモデルの `reasoning_effort` になります（`[models]` に強さが書いてあれば、そちらが優先されていたのでそのままです）。
- 使っていた接続先の `approval_model`（`api` なら `[agent].approval_model`）は、`[models]` に登録して `[agent.roles].approval` にします（`approval` を書いていればそのまま）。ほかの接続先の `approval_model` は、使われていなかったので消します。
- 前の書き方で `[agent]` にも接続先にもモデルを書いていなければ、モデルは未選択のままです（`[agent].reasoning_effort` は付ける先が無いので消えます）。
- 各接続先の `model` は、まだ登録されていなければ `[models]` に登録します。
- 接続先だけを書いたプリセットや `run`（`[webhook.run]`・自動化のルール）には、切り替わっていたモデル（`api` なら `[agent].model`）を `model` として書き足します。

さらに以前は、`api` という接続先が必ずあり、`[api]` という表に書いていました。登録に無いモデルを動かし、ほかの接続先が省略した `timeout_secs`・`max_retries`・`stream` の既定値にもなっていました。今の `api` は、そういう名前の普通の接続先です。`[api]` のあるファイルは、次のように読み替えます。

- `[api]` は `[providers.api]` になります。共通の `timeout_secs`・`max_retries`・`stream` だけを書いていて、どこからも使っていなければ、接続先としては残しません。
- `timeout_secs`・`max_retries`・`stream` は、省略していたほかの接続先にも書き写します。
- `[agent].model` が登録に無い名前なら、`api` のモデルとして `[models]` に登録します（`[providers.api]` と書いてあるファイルでも同じです）。

- `[api]` を書かずに `provider = "api"` やフォールバック先で `api` を指していたファイルには、空の `[providers.api]`（OpenAI）を補います。
- モデルを登録していない接続先だけを指すプリセットや `run` には、それまで使っていた `[agent].model` を `model` として書き足します。
- `[api]` のあるファイルで `base_url` を省略した名前付きの接続先には、OpenAI の URL を書き足します（`OPENAI_BASE_URL` に従うのは `[api]` だけだったためです）。

次の点は自動では引き継ぎません。

- 以前は `OPENAI_BASE_URL` が `[api]` の `base_url` より優先でしたが、今は接続先に `base_url` を書いてあればそちらを使います。
- `[api]` の無いファイルで `base_url` を省略した名前付きの接続先は、以前は必ず OpenAI の URL を使いましたが、今は `OPENAI_BASE_URL` があればその URL を使います（会話と API キーもそこへ送ります）。この環境変数をローカル AI などに向けているなら、OpenAI 用の接続先に `base_url = "https://api.openai.com/v1"` を書いてください。実際の URL は `ano provider list` で確かめられます。
- `[providers.api]` と書いてあるファイルの `timeout_secs`・`max_retries`・`stream` は、`api` だけの設定になります。ほかの接続先でも使うなら、それぞれに書いてください。
