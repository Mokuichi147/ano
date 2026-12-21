//! 内蔵の chronotope と、サーバー（`history.base_url`）の自動同期。
//!
//! 記録と検索はいつも内蔵で行い、つながるときにサーバーと互いの足りない分を送り合う。
//! つながらない間も内蔵だけで動き、つながったときに追いつく。同期の中身は
//! [`chronotope_server::sync`]、ここは、いつ誰の履歴を同期するかを決める。

use super::{conversation_dirs, erase::Place, lock_file, private_dir, Chronotope, Rejected};
use crate::{
    application::clock::unix_now, domain::session::SessionBinding, infrastructure::fs::atomic_write,
};
use anyhow::{bail, Context, Result};
use chronotope_server::sync::{self, Peer, PeerError, Side, SyncReport, SyncState};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeSet, HashMap},
    fs::TryLockError,
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

/// 動いている間、サーバーと同期する間隔。
const INTERVAL: Duration = Duration::from_secs(60);
/// 同期に失敗したあと、実行の終わりや検索がサーバーを待たない時間。
const OFFLINE: Duration = Duration::from_secs(30);
/// 検索の前に、これより新しい同期があればやり直さない。
const FRESH: Duration = Duration::from_secs(15);
/// 同期の要求 1 回の上限。大きな原文を遅い回線で送ることがあるので、`timeout_secs` より長く待つ。
/// つながらない相手は、接続の上限で先に分かる。
pub(super) const REQUEST: Duration = Duration::from_secs(60);
/// 所有者ごとに、サーバーとの同期の状態を保存する。
const FILE: &str = "server.json";

#[derive(Default)]
pub(super) struct Server {
    /// 同期を始められない理由（トークンの環境変数が無いなど）。
    pub problem: Option<String>,
    recent: Mutex<Recent>,
}

#[derive(Default)]
struct Recent {
    /// 失敗が続いている。
    failing: bool,
    /// 最後に、同期に失敗したか、待ちきれずに切り上げた時刻。
    gave_up: Option<Instant>,
    synced: HashMap<String, Instant>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    #[serde(flatten)]
    state: SyncState,
    /// 最後に同期し終えた時刻（Unix 秒）。
    synced_at: Option<u64>,
    /// 最後の同期が失敗した理由。
    error: Option<String>,
    /// 相手に記録できず、飛ばしたイベントの数。
    skipped: usize,
}

impl Server {
    fn recent(&self) -> MutexGuard<'_, Recent> {
        self.recent
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 少し前に同期できなかったので、待たせずに内蔵だけで動く。
    fn offline(&self) -> bool {
        self.recent()
            .gave_up
            .is_some_and(|gave_up| gave_up.elapsed() < OFFLINE)
    }

    fn fresh(&self, user: &str) -> bool {
        self.recent()
            .synced
            .get(user)
            .is_some_and(|synced| synced.elapsed() < FRESH)
    }

    fn succeeded(&self, user: &str) {
        let mut recent = self.recent();
        recent.failing = false;
        recent.gave_up = None;
        recent.synced.insert(user.into(), Instant::now());
    }

    /// 続けて失敗している間は、最初の 1 回だけ知らせる。
    fn failed(&self, error: &anyhow::Error) {
        let mut recent = self.recent();
        recent.gave_up = Some(Instant::now());
        if !std::mem::replace(&mut recent.failing, true) {
            eprintln!("履歴をサーバーと同期できないため、内蔵だけで動いています。つながったら自動で同期します: {error:#}");
        }
    }
}

/// `user` の履歴を持つ、同期の片側。
struct Owned<'a> {
    history: &'a Chronotope,
    user: &'a str,
    side: Side,
}

impl Peer for Owned<'_> {
    async fn call(&self, path: &'static str, body: Value) -> Result<Value, PeerError> {
        let reply = match self.side {
            Side::Local => self.history.post(self.user, path, &body).await,
            Side::Remote => {
                self.history
                    .post_server(self.user, path, &body, Some(REQUEST))
                    .await
            }
        };
        reply.map_err(|error| PeerError {
            status: error.downcast_ref::<Rejected>().map(|rejected| rejected.0),
            message: format!("{error:#}"),
        })
    }
}

fn load(root: &Path) -> Saved {
    // 読めなければ最初から照合し直す。記録は冪等なので重複しない。
    std::fs::read(root.join(FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save(root: &Path, saved: &Saved) -> Result<()> {
    atomic_write(&root.join(FILE), &serde_json::to_vec(saved)?, None)
}

impl Chronotope {
    /// サーバーとの同期の状態。サーバーを使わなければ None。
    pub(super) fn server_status(&self, root: &Path) -> Option<Value> {
        self.server.as_ref()?;
        let saved = load(root);
        Some(json!({
            "url": self.settings.server_url(),
            "synced_at": saved.synced_at.and_then(|at| {
                chrono::DateTime::from_timestamp(at as i64, 0)
                    .map(|at| at.with_timezone(&chrono::Local).to_rfc3339())
            }),
            "error": saved.error,
            "skipped_events": saved.skipped,
        }))
    }

    /// `user` の履歴をサーバーと同期する。ほかのプロセスが同期していれば、終わるのを待つ。
    pub(super) async fn sync_server(&self, user: &str) -> Result<Value> {
        let Some(server) = &self.server else {
            return Ok(Value::Null);
        };
        let root = self.owner_dir(user)?;
        private_dir(&root)?;
        let lock = lock_file(&root.join("server.lock"))?;
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) => {
                    tokio::time::sleep(Duration::from_millis(100)).await
                }
                Err(TryLockError::Error(error)) => {
                    return Err(error).context("履歴の同期のロックを取れません")
                }
            }
        }
        let mut saved = load(&root);
        // 削除した会話は、先にサーバーからも消す。サーバーが削除を断っても、ほかの会話は同期する。
        let mut refused = None;
        let result = match &server.problem {
            Some(problem) => Err(anyhow::anyhow!("{problem}")),
            None => match self.erase_marked(user, &root, Place::Server).await {
                Err(error) if !error.is::<Rejected>() => Err(error),
                erased => {
                    refused = erased.err();
                    self.exchange(user, &root, &mut saved).await
                }
            },
        };
        match &result {
            Ok(_) => {
                saved.synced_at = Some(unix_now());
                saved.error = refused.as_ref().map(|error| format!("{error:#}"));
                server.succeeded(user);
            }
            Err(error) => {
                saved.error = Some(format!("{error:#}"));
                server.failed(error);
            }
        }
        save(&root, &saved)?;
        match refused {
            Some(error) if result.is_ok() => Err(error),
            _ => result,
        }
    }

    async fn exchange(&self, user: &str, root: &Path, saved: &mut Saved) -> Result<Value> {
        let side = |side| Owned {
            history: self,
            user,
            side,
        };
        let mut state = saved.state.clone();
        let (before, mut told) = (saved.skipped, 0);
        let progress = |state: &SyncState, report: &SyncReport| {
            saved.state = state.clone();
            // 飛ばしたイベントは次の同期で送り直さないので、このあと失敗しても分かるように、ここで残す。
            saved.skipped = before + report.skipped.len();
            for (event, reason) in &report.skipped[told..] {
                eprintln!("履歴のイベント {event} は同期できないため飛ばしました: {reason}");
            }
            told = report.skipped.len();
            // 保存できなくても、次に照合し直すだけなので続ける。
            let _ = save(root, saved);
        };
        let report = sync::sync(
            &side(Side::Local),
            &side(Side::Remote),
            &mut state,
            progress,
        )
        .await
        .map_err(|error| {
            if error.side == Side::Remote && error.is_unsupported() {
                return anyhow::anyhow!(
                    "サーバーの chronotope が同期に対応していません。chronotope を更新してください"
                );
            }
            let side = match error.side {
                Side::Local => "内蔵の履歴",
                Side::Remote => "サーバー",
            };
            anyhow::anyhow!("{side}（{}）: {}", error.op, error.error.message)
        })?;
        Ok(json!({
            "received_events": report.pulled,
            "sent_events": report.pushed,
            "skipped_events": report.skipped.len(),
        }))
    }

    /// 実行の終わりの同期。長く待たせず、残りは次の同期で続ける。
    pub(super) async fn sync_server_briefly(&self, user: &str) {
        let Some(server) = &self.server else {
            return;
        };
        if server.offline() {
            return;
        }
        let limit = Duration::from_secs(self.settings.timeout_secs);
        // 失敗は sync_server が知らせ、状態に残す。
        let done = tokio::time::timeout(limit, self.sync_server(user)).await;
        if done.is_err() {
            server.recent().gave_up = Some(Instant::now());
        }
    }

    /// 検索の前に、ほかの端末の新しい発言を取り込む。サーバーに追いつけなければ false。
    pub(super) async fn refresh_from_server(&self, user: &str) -> bool {
        let Some(server) = &self.server else {
            return true;
        };
        if !server.fresh(user) {
            self.sync_server_briefly(user).await;
        }
        server.fresh(user)
    }

    /// この Chronotope が使われている間、`users` と、履歴を残したことのある所有者の履歴を
    /// サーバーと同期し続ける。
    pub(super) fn keep_synced(self: &Arc<Self>, users: Vec<String>) {
        if self.server.is_none() {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let history = Arc::downgrade(self);
        runtime.spawn(async move {
            // 使われなくなったら（アプリの設定を変えて始め直したときなど）終わる。
            while let Some(history) = history.upgrade() {
                history.sync_owners(&users).await;
                drop(history);
                tokio::time::sleep(INTERVAL).await;
            }
        });
    }

    async fn sync_owners(&self, users: &[String]) {
        let mut owners: BTreeSet<String> = users.iter().cloned().collect();
        owners.extend(self.recorded_owners().unwrap_or_default());
        for owner in owners {
            // 失敗は sync_server が知らせ、状態に残す。次の回でまた試す。
            let _ = self.sync_server(&owner).await;
        }
    }

    /// ano がこの保存先に履歴を残したことのある所有者（ユーザーと、そのキャラクター）。
    fn recorded_owners(&self) -> Result<BTreeSet<String>> {
        let mut owners = BTreeSet::new();
        for root in conversation_dirs(&self.data_dir)? {
            for dir in conversation_dirs(&root)? {
                if let Some(binding) = binding(&dir) {
                    owners.insert(binding.history_owner());
                    // 1 つの場所の会話は、すべて同じ所有者のもの。
                    break;
                }
            }
        }
        Ok(owners)
    }
}

fn binding(dir: &Path) -> Option<SessionBinding> {
    let bytes = std::fs::read(dir.join("manifest.json")).ok()?;
    let manifest: Value = serde_json::from_slice(&bytes).ok()?;
    serde_json::from_value(manifest["binding"].clone()).ok()
}

/// `token_env` のトークン。
pub(super) fn token(name: &str) -> Result<String> {
    let token =
        std::env::var(name).with_context(|| format!("履歴用の認証環境変数 {name} がありません"))?;
    if token.is_empty() {
        bail!("履歴用の認証環境変数 {name} が空です");
    }
    Ok(token)
}
