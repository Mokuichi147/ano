//! chronotope の原文履歴。ローカルへの保存を先に確定し、HTTP で再送可能な同期を行う。

mod embedded;
mod erase;
mod journal;
mod server;
#[cfg(test)]
mod tests;
mod tools;

use crate::{
    application::{
        ports::{ConversationStore, HistoryBackend},
        registry::ToolRegistry,
    },
    domain::session::SessionBinding,
    infrastructure::{fs::atomic_write, memory_store::MemoryConversation},
};
use anyhow::{bail, Context, Result};
use async_trait::async_trait;
use axum::http::StatusCode;
use reqwest::{
    header::{HeaderMap, HeaderValue, AUTHORIZATION},
    Client, Url,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

/// Where the history is kept: chronotope opened in ano's own process, or
/// only on a chronotope server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HistoryMode {
    /// chronotope opened in the process, keeping its data in `store_dir`,
    /// and synchronized with the server at `base_url` when one is named.
    Embedded,
    /// Only the chronotope server at `base_url`.
    Server,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HistorySettings {
    pub enabled: bool,
    /// Omitted, embedded.
    pub mode: Option<HistoryMode>,
    /// The chronotope server: embedded, the one to synchronize with (none
    /// when omitted); otherwise the one to keep the history on (omitted,
    /// [`DEFAULT_SERVER`]).
    pub base_url: Option<String>,
    /// Where the embedded chronotope keeps its data. Omitted, the OS's data
    /// directory (`default_store_dir`).
    pub store_dir: Option<PathBuf>,
    /// 未送信イベントのキュー。省略時は OS のデータディレクトリの `history`
    /// （[`default_history_dir`]）。
    pub data_dir: Option<PathBuf>,
    pub principal: String,
    pub token_env: Option<String>,
    pub timeout_secs: u64,
}

/// Where `chronotope serve` listens by default.
const DEFAULT_SERVER: &str = "http://127.0.0.1:7878";

impl Default for HistorySettings {
    fn default() -> Self {
        Self {
            // Off unless turned on: the raw history piles up in the data
            // directory.
            enabled: false,
            mode: None,
            base_url: None,
            store_dir: None,
            data_dir: None,
            principal: "ano".into(),
            token_env: None,
            timeout_secs: 5,
        }
    }
}

impl HistorySettings {
    pub fn validate(&self) -> Result<()> {
        let url = Url::parse(self.server_url()).context("history.base_url が不正です")?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            bail!("history.base_url には認証情報・クエリを含まない HTTP(S) URL を指定してください");
        }
        if self.principal.trim().is_empty() || self.principal == "anonymous" {
            bail!("history.principal に匿名以外の主体を指定してください");
        }
        HeaderValue::from_str(&self.principal)
            .context("history.principal がヘッダーに使用できません")?;
        if self.timeout_secs == 0
            || [&self.data_dir, &self.store_dir]
                .into_iter()
                .flatten()
                .any(|dir| dir.as_os_str().is_empty())
        {
            bail!(
                "history.timeout_secs は正の数、data_dir と store_dir は空でないパスにしてください"
            );
        }
        Ok(())
    }

    /// Whether chronotope is opened in the process rather than asked on a server.
    pub fn embedded(&self) -> bool {
        self.mode != Some(HistoryMode::Server)
    }

    /// The server at `base_url`, or the default when it is omitted.
    pub fn server_url(&self) -> &str {
        self.base_url
            .as_deref()
            .unwrap_or(DEFAULT_SERVER)
            .trim_end_matches('/')
    }

    /// `store_dir`, or the default when it is omitted.
    pub fn store_dir(&self) -> Result<PathBuf> {
        match &self.store_dir {
            Some(dir) => Ok(dir.clone()),
            None => default_store_dir().context(
                "OS のデータディレクトリを取得できません。history.store_dir を指定してください",
            ),
        }
    }

    /// `data_dir`, or the default when it is omitted.
    pub fn data_dir(&self) -> Result<PathBuf> {
        match &self.data_dir {
            Some(dir) => Ok(dir.clone()),
            None => default_history_dir().context(
                "OS のデータディレクトリを取得できません。history.data_dir を指定してください",
            ),
        }
    }
}

/// 今のローカルの UTC オフセットを持つグレゴリオ暦の名前（`gregorian+09:00` など）。
pub(crate) fn local_calendar() -> String {
    calendar_for_offset(chrono::Local::now().offset().local_minus_utc())
}

fn calendar_for_offset(seconds: i32) -> String {
    let minutes = seconds / 60;
    let sign = if minutes < 0 { '-' } else { '+' };
    let minutes = minutes.abs();
    format!("gregorian{sign}{:02}:{:02}", minutes / 60, minutes % 60)
}

/// OS のデータディレクトリ（macOS: `~/Library/Application Support/ano`、
/// Linux: `$XDG_DATA_HOME/ano`、Windows: `%APPDATA%\ano\data`）の `history`。
pub fn default_history_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "ano").map(|dirs| dirs.data_dir().join("history"))
}

/// The OS's data directory's `chronotope`, where the embedded chronotope
/// keeps its data, shared by the ano commands and the desktop app.
pub fn default_store_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "ano").map(|dirs| dirs.data_dir().join("chronotope"))
}

/// iOS がアプリのデータの場所を `from` から `to` に移したとき、`settings` の保存先にある
/// 会話の作業フォルダを付け替える。
pub fn relocate_history(settings: &HistorySettings, from: &Path, to: &Path) -> Result<()> {
    journal::relocate(&settings.data_dir()?, from, to)
}

pub struct Chronotope {
    settings: HistorySettings,
    data_dir: PathBuf,
    /// The embedded chronotope's data, when it is opened in the process.
    store_dir: Option<PathBuf>,
    /// The server the embedded chronotope is synchronized with.
    server: Option<server::Server>,
    client: Client,
}

impl Chronotope {
    pub fn new(settings: HistorySettings) -> Result<Self> {
        settings.validate()?;
        let data_dir = settings.data_dir()?;
        let store_dir = if settings.embedded() {
            Some(std::path::absolute(settings.store_dir()?)?)
        } else {
            None
        };
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-chronotope-principal",
            HeaderValue::from_str(&settings.principal)?,
        );
        headers.insert("x-chronotope-kind", HeaderValue::from_static("agent"));
        // 内蔵をサーバーと同期するかは、サーバーの URL を書いたかで決まる。
        let mut server =
            (store_dir.is_some() && settings.base_url.is_some()).then(server::Server::default);
        // 同期しない内蔵ではトークンを送らないので、環境変数が無くても止めない。
        if let Some(name) = settings
            .token_env
            .as_ref()
            .filter(|_| store_dir.is_none() || server.is_some())
        {
            match (server::token(name), &mut server) {
                (Ok(token), _) => {
                    let mut value = HeaderValue::from_str(&format!("Bearer {token}"))?;
                    value.set_sensitive(true);
                    headers.insert(AUTHORIZATION, value);
                }
                // 同期できないだけで、内蔵の履歴は使える。
                (Err(error), Some(server)) => server.problem = Some(format!("{error:#}")),
                (Err(error), None) => return Err(error),
            }
        }
        let client = Client::builder()
            .default_headers(headers)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(settings.timeout_secs))
            // 実行終了時の同期で、到達できない接続先を timeout_secs まで待たない。
            .connect_timeout(Duration::from_secs(settings.timeout_secs.min(2)))
            .build()?;
        Ok(Self {
            settings,
            data_dir,
            store_dir,
            server,
            client,
        })
    }

    /// The history when it is enabled, with its tools registered. With a
    /// server to synchronize with, the history of `users` is kept in step
    /// with it for as long as the returned one is used.
    pub fn from_settings(
        settings: &HistorySettings,
        users: Vec<String>,
        registry: &ToolRegistry,
    ) -> Result<Option<Arc<Self>>> {
        if !settings.enabled {
            return Ok(None);
        }
        let history = Arc::new(Self::new(settings.clone())?);
        history.register_tools(registry)?;
        history.keep_synced(users);
        Ok(Some(history))
    }

    pub fn register_tools(self: &Arc<Self>, registry: &ToolRegistry) -> Result<()> {
        tools::register(self, registry)
    }

    fn owner_dir(&self, user: &str) -> Result<PathBuf> {
        if user.is_empty() || user == "anonymous" {
            bail!("履歴の所有者が不正です");
        }
        HeaderValue::from_str(user).context("履歴の所有者がヘッダーに使用できません")?;
        // 接続先や主体を変更しても、別の保存先へ履歴を誤送信しない。
        let key =
            serde_json::to_vec(&(self.settings.server_url(), &self.settings.principal, user))?;
        Ok(self.data_dir.join(hex::encode(Sha256::digest(key))))
    }

    /// POST `body` to `/v1/{path}` on behalf of `user`, for the other
    /// features that keep data in chronotope (such as events from articles).
    pub(crate) async fn request(&self, user: &str, path: &str, body: &Value) -> Result<Value> {
        self.post(user, path, body).await
    }

    /// 履歴の保存先（内蔵の chronotope か、サーバーだけを使う設定ならサーバー）に送る。
    async fn post(&self, user: &str, path: &str, body: &Value) -> Result<Value> {
        let Some(dir) = &self.store_dir else {
            return self.post_server(user, path, body, None).await;
        };
        delegate(user)?;
        let headers = [
            ("x-chronotope-principal", self.settings.principal.as_str()),
            ("x-chronotope-kind", "agent"),
            ("x-chronotope-on-behalf-of", user),
        ];
        let (status, bytes) =
            embedded::post(dir, path, &headers, serde_json::to_vec(body)?).await?;
        read_reply(status, &bytes)
    }

    /// サーバーに送る。`timeout` を省くと `timeout_secs` まで待つ。
    async fn post_server(
        &self,
        user: &str,
        path: &str,
        body: &Value,
        timeout: Option<Duration>,
    ) -> Result<Value> {
        let mut request = self
            .client
            .post(format!("{}/v1/{path}", self.settings.server_url()))
            .header("x-chronotope-on-behalf-of", delegate(user)?)
            .json(body);
        if let Some(timeout) = timeout {
            request = request.timeout(timeout);
        }
        let response = request
            .send()
            .await
            .context("chronotope に接続できません")?;
        let status = StatusCode::from_u16(response.status().as_u16())?;
        // 失敗した応答の本文は読まない。
        let bytes = if status.is_success() {
            response
                .bytes()
                .await
                .context("chronotope の応答を読めません")?
                .to_vec()
        } else {
            Vec::new()
        };
        read_reply(status, &bytes)
    }

    pub fn status(&self, user: &str) -> Result<Value> {
        let root = self.owner_dir(user)?;
        let pending = pending_events(&root)?.len();
        let erasures = self.erasures(&root, None)?;
        let mut status = json!({
            "pending_events": pending,
            "pending_erasures": erasures,
            "synchronized": pending == 0 && erasures == 0,
        });
        if let Some(server) = self.server_status(&root) {
            status["server"] = server;
        }
        Ok(status)
    }

    /// 読み取り操作は固定し、所有者と委任元をモデルに指定させない。
    pub async fn query(&self, user: &str, op: &str, arguments: Value) -> Result<Value> {
        let mut args = tools::validate_query(op, arguments)?;
        // 未送信分や消し終えていない会話があるときだけ先に送る。送れなかった分は local_sync で示す。
        let root = self.owner_dir(user)?;
        let queued = !pending_events(&root)?.is_empty();
        let sync_error = if queued || self.erasures(&root, Some(self.kept_at()))? > 0 {
            self.sync_queue(user).await.err()
        } else {
            None
        };
        let caught_up = self.refresh_from_server(user).await;
        let period_requested = args.contains_key("time");
        args.insert("op".into(), json!(op));
        args.insert("budget_ms".into(), json!(1000));
        // 相対的な期間をローカルの日付で解決し、時刻もローカルのオフセットで受け取る。
        args.insert("calendar".into(), json!(local_calendar()));
        let mut result = self.post(user, "query", &Value::Object(args)).await?;
        // 古い chronotope は time を無視して全期間の結果を返すため、期間を適用した応答か確かめる。
        if period_requested && result["results"]["period"].is_null() {
            bail!(
                "接続先の chronotope が time による期間の指定に対応していません。chronotope を更新するか、from / to を指定してください"
            );
        }
        result["local_sync"] = self.status(user)?;
        if result["local_sync"]["pending_events"] != 0 {
            result["local_sync"]["warning"] =
                json!("未送信の履歴があります。検索結果に存在しない発言があり得ます。");
        } else if self.erasures(&root, Some(self.kept_at()))? > 0 {
            result["local_sync"]["warning"] =
                json!("chronotope から消し終えていない会話があります。検索結果に、ユーザーが削除した会話の発言が含まれることがあります。");
        }
        if !caught_up {
            result["local_sync"]["server"]["warning"] =
                json!("サーバーとまだ同期できていません。ほかの端末の新しい発言は、まだ検索結果に無いことがあります。");
        }
        if let Some(error) = sync_error {
            result["local_sync"]["error"] = json!(format!("{error:#}"));
        }
        Ok(result)
    }

    /// 未送信のイベントを、すべて履歴の保存先に送る。
    async fn sync_queue(&self, user: &str) -> Result<Value> {
        let root = self.owner_dir(user)?;
        private_dir(&root)?;
        let lock = lock_file(&root.join("sync.lock"))?;
        if lock.try_lock().is_err() {
            return Ok(json!({"busy": true}));
        }
        let mut sent = 0;
        let mut failures = Vec::new();
        let mut dirs = Vec::new();
        match self.erase_marked(user, &root, self.kept_at()).await {
            // 接続できない場合は、会話の送信も失敗する。
            Err(error) if !error.is::<Rejected>() => failures.push(format!("{error:#}")),
            result => {
                failures.extend(result.err().map(|error| format!("{error:#}")));
                dirs = conversation_dirs(&root)?;
            }
        }
        let erased = failures.is_empty();
        // 会話は互いに独立しているため、1 会話の失敗で他の会話の送信を止めない。
        for dir in dirs {
            if let Err(error) = self.sync_conversation(user, &dir, &mut sent).await {
                let rejected = error.is::<Rejected>();
                let name = dir.file_name().unwrap_or_default().to_string_lossy();
                failures.push(format!("会話 {name}: {error:#}"));
                // 接続できない場合は他の会話も失敗するため、待ち時間を重ねない。
                if !rejected {
                    break;
                }
            }
        }
        // 送っている間に削除された会話を、次の同期まで残さない。
        if erased {
            if let Err(error) = self.erase_marked(user, &root, self.kept_at()).await {
                failures.push(format!("{error:#}"));
            }
        }
        if !failures.is_empty() {
            bail!(
                "{sent} 件を送信しましたが、終わっていない同期があります。{}",
                failures.join("; ")
            );
        }
        Ok(json!({"sent_events": sent}))
    }

    /// 1 会話分の未送信イベントを記録順に送り、受領を確認した位置まで送信済みにする。
    async fn sync_conversation(&self, user: &str, dir: &Path, sent: &mut usize) -> Result<()> {
        let pending = pending_in(dir)?;
        let mut done = 0;
        let mut limit = MAX_BATCH_EVENTS;
        while done < pending.len() {
            let mut batch = Vec::new();
            let mut bytes = 0;
            for path in pending[done..].iter().take(limit) {
                let raw = match std::fs::read(path) {
                    // 送っている間に会話が削除された。
                    Err(_) if erase::is_erased(dir) => return Ok(()),
                    raw => raw?,
                };
                if !batch.is_empty() && bytes + raw.len() > MAX_BATCH_BYTES {
                    break;
                }
                bytes += raw.len();
                batch.push(serde_json::from_slice::<Value>(&raw).with_context(|| {
                    format!("ローカルの原文履歴が破損しています: {}", path.display())
                })?);
            }
            match self.record(user, &batch).await {
                Ok(()) => {}
                // 1 件ずつ送り直し、受け付けられる分を進めて拒否されたイベントを特定する。
                Err(error) if error.is::<Rejected>() && batch.len() > 1 => {
                    limit = 1;
                    continue;
                }
                Err(error) if error.is::<Rejected>() => {
                    return Err(error.context(format!(
                        "記録順 {} のイベントが受け付けられませんでした。以降は送信を止めています: {}",
                        batch[0]["sequence"],
                        pending[done].display()
                    )));
                }
                Err(error) => return Err(error),
            }
            done += batch.len();
            *sent += batch.len();
            let through = batch
                .last()
                .and_then(|event| event["sequence"].as_u64())
                .context("ローカルの原文履歴に記録順がありません")?;
            atomic_write(&dir.join(SENT_FILE), through.to_string().as_bytes(), None)?;
            sync_dir(dir)?;
        }
        Ok(())
    }

    async fn record(&self, user: &str, batch: &[Value]) -> Result<()> {
        let reply = self
            .post(
                user,
                "write",
                &json!({"op":"record_events", "events":batch}),
            )
            .await?;
        // 成功の HTTP ステータスだけでは送信済みにしない。全 ID と順序の受領を確認する。
        let acks = reply["events"]
            .as_array()
            .context("chronotope の保存応答に events がありません")?;
        if reply["owner"] != user
            || acks.len() != batch.len()
            || acks.iter().zip(batch).any(|(ack, event)| {
                ack["event_id"] != event["event_id"]
                    || ack["sequence"] != event["sequence"]
                    || !ack["acquisition"].is_string()
            })
        {
            bail!("chronotope の保存応答が送信内容と一致しません。送信済み位置は更新しません");
        }
        Ok(())
    }
}

const MAX_BATCH_EVENTS: usize = 100;
const MAX_BATCH_BYTES: usize = 4 * 1024 * 1024;
/// 会話ごとに、chronotope が受領を確認した最後の記録順を保存する。
const SENT_FILE: &str = "sent";

/// chronotope が内容を理由に拒否した。再送しても成功しない。
#[derive(Debug)]
struct Rejected(u16);

impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "chronotope が HTTP {} で拒否しました", self.0)
    }
}

impl std::error::Error for Rejected {}

#[async_trait]
impl HistoryBackend for Chronotope {
    fn transcript_store(&self, binding: SessionBinding) -> Box<dyn ConversationStore> {
        Box::new(MemoryConversation::transcript_only(binding))
    }

    fn wrap<'a>(
        &self,
        store: &'a mut dyn ConversationStore,
    ) -> Result<Box<dyn ConversationStore + 'a>> {
        let root = self.owner_dir(&store.data().binding.history_owner())?;
        Ok(Box::new(journal::RecordedConversation::open(root, store)?))
    }

    async fn sync_recorded(&self, user: &str) {
        if let Err(error) = self.sync_queue(user).await {
            eprintln!("履歴の同期に失敗しました。原文はローカルに保持されています。ano history sync で再送できます: {error:#}");
        }
        self.sync_server_briefly(user).await;
    }

    async fn sync(&self, user: &str) -> Result<Value> {
        let sent = self.sync_queue(user).await?;
        let exchanged = self
            .sync_server(user)
            .await
            .context("内蔵の履歴をサーバーと同期できませんでした")?;
        let mut status = self.status(user)?;
        for (key, value) in sent.as_object().into_iter().flatten() {
            status[key] = value.clone();
        }
        for (key, value) in exchanged.as_object().into_iter().flatten() {
            status["server"][key] = value.clone();
        }
        Ok(status)
    }
}

/// `user` を委任元として伝えるヘッダーの値。chronotope は文字列として読めない値を無視し、ano の主体の
/// 履歴として扱うので、ほかのユーザーの履歴と混ざらないよう、そのような名前では送らない。
fn delegate(user: &str) -> Result<HeaderValue> {
    let value = HeaderValue::from_str(user)?;
    if value.to_str().is_err() {
        bail!(
            "ユーザー名 {user:?} に ASCII 以外の文字があるため、会話の履歴を保存・検索できません"
        );
    }
    Ok(value)
}

/// chronotope の応答の JSON。失敗の応答はエラーにする。
fn read_reply(status: StatusCode, bytes: &[u8]) -> Result<Value> {
    // エラー本文に履歴や認証情報が含まれていてもログへ流さない。
    if status.is_client_error() && !matches!(status.as_u16(), 408 | 429) {
        return Err(Rejected(status.as_u16()).into());
    }
    if !status.is_success() {
        bail!("chronotope が HTTP {} を返しました", status.as_u16());
    }
    let value: Value =
        serde_json::from_slice(bytes).context("chronotope の JSON 応答が不正です")?;
    if value.get("error").is_some_and(|v| !v.is_null()) {
        bail!("chronotope が操作エラーを返しました");
    }
    Ok(value)
}

fn private_dir(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                bail!("履歴ディレクトリはシンボリックリンクにできません");
            }
            if !metadata.is_dir() {
                bail!(
                    "履歴パスはディレクトリである必要があります: {}",
                    path.display()
                );
            }
            return Ok(());
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        private_dir(parent)?;
    }
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let metadata = std::fs::symlink_metadata(path)?;
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                bail!(
                    "履歴パスはディレクトリである必要があります: {}",
                    path.display()
                );
            }
        }
        Err(e) => return Err(e.into()),
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        sync_dir(parent)?;
    }
    Ok(())
}

fn sync_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    Ok(())
}

fn lock_file(path: &Path) -> Result<File> {
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        bail!("履歴ロックはシンボリックリンクにできません");
    }
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    Ok(opts.open(path)?)
}

fn conversation_dirs(root: &Path) -> Result<Vec<PathBuf>> {
    if !root.exists() {
        return Ok(vec![]);
    }
    let mut dirs = Vec::new();
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            dirs.push(entry.path());
        }
    }
    dirs.sort();
    Ok(dirs)
}

fn sent_through(dir: &Path) -> Result<u64> {
    match std::fs::read_to_string(dir.join(SENT_FILE)) {
        Ok(text) => text
            .trim()
            .parse()
            .with_context(|| format!("送信済み位置が破損しています: {}", dir.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(error.into()),
    }
}

fn event_path(dir: &Path, sequence: u64) -> PathBuf {
    dir.join(format!("{sequence:020}.json"))
}

/// 会話内の記録順は、[`RESUMED_FILE`] の位置を除いて連続するため、送信済み位置の次から順に調べる。
/// 走査量は未送信件数に比例し、保存済みの履歴全体を読み直さない。
/// 削除した会話には、送るイベントは無い。
fn pending_in(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    if erase::is_erased(dir) {
        return Ok(paths);
    }
    let mut sequence = sent_through(dir)?;
    let mut resumed = None;
    loop {
        sequence = sequence
            .checked_add(1)
            .context("履歴の記録順が上限に達しました")?;
        let path = event_path(dir, sequence);
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => paths.push(path),
            Ok(_) => bail!("原文履歴が通常のファイルではありません: {}", path.display()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if resumed.is_none() {
                    resumed = Some(resumed_at(dir)?);
                }
                let next = resumed.iter().flatten().find(|at| **at > sequence);
                match next {
                    Some(at) => sequence = at - 1,
                    None => return Ok(paths),
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
}

/// 接続先を変えて、別の場所に記録していた会話の続きを始めた記録順（小さい順）。
const RESUMED_FILE: &str = "resumed";

fn resumed_at(dir: &Path) -> Result<Vec<u64>> {
    match std::fs::read_to_string(dir.join(RESUMED_FILE)) {
        Ok(text) => text
            .lines()
            .map(|line| line.trim().parse())
            .collect::<Result<_, _>>()
            .with_context(|| format!("記録を再開した位置が破損しています: {}", dir.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error.into()),
    }
}

/// 次に記録する順番。送信済みのファイルを消しても、同じ記録順を再利用しない。
fn next_sequence(dir: &Path) -> Result<u64> {
    let last = match pending_in(dir)?.last() {
        Some(path) => path
            .file_stem()
            .and_then(|name| name.to_str())
            .and_then(|name| name.parse().ok())
            .context("履歴の記録順が読めません")?,
        None => sent_through(dir)?,
    };
    last.checked_add(1)
        .context("履歴の記録順が上限に達しました")
}

/// `root` の会話 `id` に次に記録する順番。キューの場所は接続先ごとに分かれるので、接続先を変える前の
/// 場所にある同じ会話の続きから始める。同じ記録順に別の発言があると、保存先が受け付けない。
fn resume_sequence(root: &Path, id: &str) -> Result<u64> {
    let dir = root.join(id);
    let own = next_sequence(&dir)?;
    let mut next = own;
    if let Some(all) = root.parent() {
        for other in conversation_dirs(all)? {
            let there = other.join(id);
            if other != root && there.is_dir() {
                next = next.max(next_sequence(&there)?);
            }
        }
    }
    if next > own {
        let mut resumed = resumed_at(&dir)?;
        if !resumed.contains(&next) {
            resumed.push(next);
            resumed.sort_unstable();
            let lines: String = resumed.iter().map(|at| format!("{at}\n")).collect();
            atomic_write(&dir.join(RESUMED_FILE), lines.as_bytes(), None)?;
            sync_dir(&dir)?;
        }
    }
    Ok(next)
}

fn pending_events(root: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for dir in conversation_dirs(root)? {
        paths.extend(pending_in(&dir)?);
    }
    Ok(paths)
}
