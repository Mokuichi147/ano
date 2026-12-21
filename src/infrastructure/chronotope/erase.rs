//! 会話の削除。会話のフォルダに印を付けてローカルの原文を消し、chronotope（内蔵とサーバー）からも消す。
//! 印には消し終えた場所を書き、つながらなかった場所からは次の同期で消す。chronotope は消した会話 ID への
//! 記録を断るので、消し終えても印は残し、続きを記録しない。

use super::{
    conversation_dirs, event_path, journal, lock_file, private_dir, server, sync_dir, Chronotope,
    Rejected,
};
use crate::{domain::session::history_owner, infrastructure::fs::atomic_write};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// 削除した会話のフォルダに置く印。会話を消し終えた場所（[`Place`]）を 1 行ずつ書く。
const ERASED_FILE: &str = "erased";
/// 1 回の要求で消す会話の数。
const MAX_BATCH_CONVERSATIONS: usize = 100;

/// 会話を消す chronotope。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Place {
    Embedded,
    Server,
}

impl Place {
    fn name(self) -> &'static str {
        match self {
            Place::Embedded => "embedded",
            Place::Server => "server",
        }
    }
}

pub(super) fn is_erased(dir: &Path) -> bool {
    dir.join(ERASED_FILE).exists()
}

/// 会話 `id` が、`root` か、接続先を変える前の場所で削除されているか。
pub(super) fn erased_anywhere(root: &Path, id: &str) -> Result<bool> {
    let Some(all) = root.parent() else {
        return Ok(false);
    };
    Ok(conversation_dirs(all)?
        .iter()
        .any(|root| is_erased(&root.join(id))))
}

/// 印を付けた会話 `dir` を `place` から消し終えたか。
fn erased_from(dir: &Path, place: Place) -> bool {
    std::fs::read_to_string(dir.join(ERASED_FILE))
        .is_ok_and(|mark| mark.lines().any(|line| line == place.name()))
}

/// 印を付ける。前に消した会話でも、すべての場所から消し直す。
fn mark(dir: &Path) -> Result<()> {
    private_dir(dir)?;
    atomic_write(&dir.join(ERASED_FILE), b"", None)?;
    sync_dir(dir)
}

impl Chronotope {
    /// 記録と検索に使う chronotope。
    pub(super) fn kept_at(&self) -> Place {
        match self.store_dir {
            Some(_) => Place::Embedded,
            None => Place::Server,
        }
    }

    /// 会話を置いている、すべての chronotope。
    fn places(&self) -> Vec<Place> {
        let mut places = vec![self.kept_at()];
        if self.server.is_some() {
            places.push(Place::Server);
        }
        places
    }

    /// `place`（省けば、いずれかの場所）から消し終えていない会話の数。
    pub(super) fn erasures(&self, root: &Path, place: Option<Place>) -> Result<usize> {
        let places = place.map_or_else(|| self.places(), |place| vec![place]);
        Ok(conversation_dirs(root)?
            .iter()
            .filter(|dir| is_erased(dir) && places.iter().any(|place| !erased_from(dir, *place)))
            .count())
    }

    /// `owner` の会話 `conversation` と、そこから起動したサブエージェントの会話を消す。
    /// ローカルの原文はすぐに消え、以後は送られない。返した所有者ごとに [`Self::send_erased`] を
    /// 呼ぶと、chronotope からも消える。
    ///
    /// セッションのキャラクターが途中で消えると、続きは最初のキャラクターの履歴になるので、
    /// `user` のほかのキャラクターの履歴にある同じ会話も消す。接続先を変える前の場所に残っている
    /// 原文も消し、接続先を戻したときには、そのサーバーからも消えるようにする。
    pub fn mark_erased(&self, user: &str, owner: &str, conversation: &str) -> Result<Vec<String>> {
        journal::check_conversation_id(conversation)?;
        // 会話を記録したことのある場所を、所有者ごとに集める。
        let mut owners = BTreeMap::from([(owner.to_string(), vec![self.owner_dir(owner)?])]);
        for root in conversation_dirs(&self.data_dir)? {
            let Some(other) = recorded_owner(&root.join(conversation), user) else {
                continue;
            };
            let current = self.owner_dir(&other)?;
            let roots = owners.entry(other).or_insert_with(|| vec![current]);
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
        for roots in owners.values() {
            let mut ids = vec![conversation.to_string()];
            ids.extend(descendants(roots, conversation)?);
            let current = roots.first().map(|root| ids.iter().map(|id| root.join(id)));
            let before = roots.iter().skip(1).flat_map(|root| {
                let dirs = ids.iter().map(|id| root.join(id));
                dirs.filter(|dir| dir.is_dir())
            });
            let dirs: Vec<PathBuf> = current.into_iter().flatten().chain(before).collect();
            // 途中で止まっても消し直せるよう、サブエージェントの会話から先に印を付ける。
            for dir in dirs.iter().rev() {
                mark(dir)?;
            }
            for dir in &dirs {
                // 印があれば送られず、ここで消せなかったものは `erase_marked` が消す。
                let _ = clear(dir);
            }
        }
        Ok(owners.into_keys().collect())
    }

    /// 印を付けた会話を chronotope から消す。失敗しても印は残り、次の同期で消す。
    pub async fn send_erased(&self, owner: &str) -> Result<()> {
        let root = self.owner_dir(owner)?;
        private_dir(&root)?;
        let mut result = Ok(());
        for place in self.places() {
            // 送信中の同期が同じ会話の原文を持っていることがあるので、終わってから消す。
            let erased = match self.wait_for_sync(&root, place).await {
                Ok(_lock) => self.erase_marked(owner, &root, place).await,
                Err(error) => Err(error),
            };
            // 片方につながらなくても、もう片方からは消す。
            result = result.and(erased);
        }
        result
    }

    async fn wait_for_sync(&self, root: &Path, place: Place) -> Result<std::fs::File> {
        let lock = lock_file(&root.join(if place == self.kept_at() {
            "sync.lock"
        } else {
            "server.lock"
        }))?;
        let deadline = Instant::now() + Duration::from_secs(self.settings.timeout_secs);
        while lock.try_lock().is_err() {
            if Instant::now() >= deadline {
                bail!("履歴の同期が続いているため、chronotope の会話を消せませんでした");
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok(lock)
    }

    /// 印を付けた会話を `place` から消す。`place` へ送る同期のロックを持って呼ぶ。
    pub(super) async fn erase_marked(&self, owner: &str, root: &Path, place: Place) -> Result<()> {
        let mut marked = conversation_dirs(root)?;
        marked.retain(|dir| is_erased(dir) && !erased_from(dir, place));
        if marked.is_empty() {
            return Ok(());
        }
        if let Some(problem) = self.server.as_ref().and_then(|s| s.problem.as_ref()) {
            if place == Place::Server {
                bail!("サーバーの会話を消せませんでした: {problem}");
            }
        }
        let (name, outdated) = match place {
            Place::Embedded => (
                "内蔵の chronotope",
                "内蔵の chronotope が会話の削除に対応していません",
            ),
            Place::Server => (
                "サーバー",
                "サーバーの chronotope が会話の削除に対応していません。chronotope を更新して起動し直してください",
            ),
        };
        for dirs in marked.chunks(MAX_BATCH_CONVERSATIONS) {
            let ids: Vec<String> = dirs
                .iter()
                .filter_map(|dir| dir.file_name())
                .map(|name| name.to_string_lossy().into_owned())
                .collect();
            let body = json!({"op":"erase_conversations", "conversations":ids});
            let reply = match place {
                Place::Embedded => self.post(owner, "write", &body).await,
                // 長い会話を消すには時間がかかる。つながらない相手は、接続の上限で先に分かる。
                Place::Server => {
                    self.post_server(owner, "write", &body, Some(server::REQUEST))
                        .await
                }
            };
            let reply = reply
                .map_err(|error| match error.downcast_ref::<Rejected>() {
                    // 以前の chronotope は、この操作を知らず 400 を返す。
                    Some(Rejected(400)) => error.context(outdated),
                    _ => error,
                })
                .with_context(|| format!("{name}の会話を消せませんでした"))?;
            let erased: HashSet<&str> = reply["conversations"]
                .as_array()
                .context("chronotope の削除応答に conversations がありません")?
                .iter()
                .filter_map(|item| item["conversation"].as_str())
                .collect();
            if reply["owner"] != owner || ids.iter().any(|id| !erased.contains(id.as_str())) {
                bail!("chronotope の削除応答が要求した会話と一致しません");
            }
            for dir in dirs {
                clear(dir)?;
                let path = dir.join(ERASED_FILE);
                let mark = std::fs::read_to_string(&path)? + place.name() + "\n";
                atomic_write(&path, mark.as_bytes(), None)?;
                sync_dir(dir)?;
            }
        }
        Ok(())
    }
}

/// 印とロック以外の、会話のフォルダの中身を消す。
fn clear(dir: &Path) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name() == ERASED_FILE || entry.file_name() == "journal.lock" {
            continue;
        }
        match std::fs::remove_file(entry.path()) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(error)
                    .with_context(|| format!("{} を消せません", entry.path().display()))
            }
            _ => {}
        }
    }
    sync_dir(dir)
}

/// 会話のフォルダ `dir` が `user` のものなら、その履歴の所有者。
fn recorded_owner(dir: &Path, user: &str) -> Option<String> {
    let bytes = std::fs::read(dir.join("manifest.json")).ok()?;
    let manifest: Value = serde_json::from_slice(&bytes).ok()?;
    let binding = &manifest["binding"];
    (binding["user_id"] == user)
        .then(|| history_owner(user, binding["character"].as_str().unwrap_or_default()))
}

/// `conversation` から起動したサブエージェントの会話の ID。その先のものも含み、
/// 起動した側が先に来る。
fn descendants(roots: &[PathBuf], conversation: &str) -> Result<Vec<String>> {
    let mut rest = Vec::new();
    for root in roots {
        for dir in conversation_dirs(root)? {
            if let (Some(parent), Some(name)) = (parent(&dir), dir.file_name()) {
                rest.push((name.to_string_lossy().into_owned(), parent));
            }
        }
    }
    let mut found = Vec::new();
    let mut parents = vec![conversation.to_string()];
    while let Some(id) = parents.pop() {
        rest.retain(|(child, parent)| {
            if *parent != id {
                return true;
            }
            if !found.contains(child) {
                parents.push(child.clone());
                found.push(child.clone());
            }
            false
        });
    }
    Ok(found)
}

/// 会話を起動した会話。どのイベントにも記録されているので、残っている最初のものを読む。
fn parent(dir: &Path) -> Option<String> {
    let first = event_path(dir, 1);
    let path = if first.exists() {
        first
    } else {
        std::fs::read_dir(dir)
            .ok()?
            .flatten()
            .filter_map(|entry| entry.path().file_stem()?.to_str()?.parse::<u64>().ok())
            .min()
            .map(|sequence| event_path(dir, sequence))?
    };
    let event: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    let parent = event["metadata"]["delegation"]["conversation"].as_str()?;
    Some(parent.to_string())
}
