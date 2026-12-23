//! The branches of a repository, and working trees of their own for them.
//!
//! A session that works on another branch than the one checked out gets a
//! git worktree, so neither the user's checkout nor another session's is
//! switched under it. Worktrees are made in `.ano/worktrees/` of the
//! repository: inside the folder ano was given, and hidden from the
//! repository's own status by a `.gitignore` there.

use super::git::Git;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Where worktrees go, in the repository.
const WORKTREES: &str = ".ano/worktrees";
/// Branches listed at most, those committed to last first.
const MAX_BRANCHES: usize = 300;
/// Longest name of a worktree's folder, in characters.
const MAX_FOLDER_CHARS: usize = 80;

/// A branch a session can work on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Branch {
    pub name: String,
    /// The remote that has it, when there is no local branch yet; as of the
    /// last fetch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Branches {
    /// The one checked out in the folder; `None` on a detached HEAD.
    pub current: Option<String>,
    pub branches: Vec<Branch>,
}

/// A worktree ano made, as a session keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Worktree {
    /// The folder the user chose, which the worktree stands in for.
    pub folder: PathBuf,
    /// The working tree whose `.ano/worktrees` it is in.
    pub repository: PathBuf,
    pub path: PathBuf,
}

/// Where to work on a branch.
pub struct Opened {
    /// The chosen folder as it is on that branch.
    pub workspace: PathBuf,
    /// The worktree that holds it, when it is one of ano's.
    pub worktree: Option<Worktree>,
    /// It was made just now, and the branch too when it is named.
    made: Option<Option<String>>,
}

/// Neither the repository nor its remotes have the branch, which may be made.
#[derive(Debug)]
pub struct MissingBranch(pub String);

impl std::fmt::Display for MissingBranch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "ブランチ「{}」はありません", self.0)
    }
}

impl std::error::Error for MissingBranch {}

/// What became of a worktree nobody works in any more.
#[derive(Debug, PartialEq, Eq)]
pub enum Removal {
    Removed,
    /// It holds something that would be lost, or could not be removed.
    Kept(String),
}

/// The branches of the repository `folder` is in, or `None` when it is in
/// none.
pub async fn branches(folder: &Path) -> Result<Option<Branches>> {
    if !in_repository(folder) {
        return Ok(None);
    }
    let git = Git::open(folder).await?;
    let current = git.current_branch().await?;
    let remotes = git.run(&["remote"]).await?;
    let listed = git
        .run(&[
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname)",
            "refs/heads",
            "refs/remotes",
        ])
        .await?;
    let mut branches: Vec<Branch> = Vec::new();
    let local: std::collections::HashSet<&str> = listed
        .lines()
        .filter_map(|name| name.strip_prefix("refs/heads/"))
        .collect();
    for name in listed.lines() {
        if branches.len() >= MAX_BRANCHES {
            break;
        }
        if let Some(name) = name.strip_prefix("refs/heads/") {
            branches.push(Branch {
                name: name.to_string(),
                remote: None,
            });
        } else if let Some((remote, name)) = remote_branch(name, &remotes) {
            let known = local.contains(name) || branches.iter().any(|known| known.name == name);
            if !known {
                branches.push(Branch {
                    name: name.to_string(),
                    remote: Some(remote.to_string()),
                });
            }
        }
    }
    Ok(Some(Branches { current, branches }))
}

/// The remote and the branch of `refs/remotes/...`, but not its `HEAD`.
fn remote_branch<'a>(reference: &'a str, remotes: &'a str) -> Option<(&'a str, &'a str)> {
    let name = reference.strip_prefix("refs/remotes/")?;
    // The name of a remote may hold slashes too.
    remotes
        .lines()
        .filter_map(|remote| {
            let branch = name.strip_prefix(remote)?.strip_prefix('/')?;
            (branch != "HEAD").then_some((remote, branch))
        })
        .max_by_key(|(remote, _)| remote.len())
}

/// Whether `folder` is in a repository, without running `git`.
pub fn in_repository(folder: &Path) -> bool {
    folder
        .ancestors()
        .any(|folder| folder.join(".git").exists())
}

/// Where to work on `branch` of the repository that `folder` (canonical) is
/// in: `folder` itself when the branch is checked out there, the working
/// tree that has it checked out, or a new worktree. With `create` the branch
/// is made at the commit checked out in `folder`. Never outside `root`, when
/// there is one.
pub async fn open_branch(
    folder: &Path,
    root: Option<&Path>,
    branch: &str,
    create: bool,
) -> Result<Opened> {
    if !in_repository(folder) {
        bail!(
            "{} は Git のリポジトリではないので、ブランチを選べません",
            folder.display()
        );
    }
    let git = Git::open(folder).await?;
    let named = git.run(&["check-ref-format", "--branch", branch]).await;
    // It resolves `@{-1}` to a name; only names are meant here.
    if named.is_err() || named.is_ok_and(|name| name.trim() != branch) {
        bail!("ブランチ名「{branch}」は使えません");
    }
    let exists = git.branch_exists(branch).await?;
    if create && exists {
        bail!("ブランチ「{branch}」は既にあります");
    }
    // The remote's branch of that name, which a local one is to follow.
    let upstream = if exists {
        None
    } else {
        upstream(&git, branch).await?
    };
    match &upstream {
        Some(upstream) if create => {
            bail!("ブランチ「{branch}」は、リモートに {upstream} として既にあります")
        }
        None if !exists && !create => return Err(MissingBranch(branch.to_string()).into()),
        _ => {}
    }
    if exists && git.current_branch().await?.as_deref() == Some(branch) {
        return Ok(Opened {
            workspace: folder.to_path_buf(),
            worktree: None,
            made: None,
        });
    }

    let inside = |path: &Path| root.is_none_or(|root| path.starts_with(root));
    let prefix = git.run(&["rev-parse", "--show-prefix"]).await?;
    let prefix = PathBuf::from(prefix.trim_end_matches(['\n', '\r']));
    let trees = trees(&git).await?;
    // The main working tree, or the one the folder is in when that is all
    // that may be used.
    let top = git.run(&["rev-parse", "--show-toplevel"]).await?;
    let top = PathBuf::from(top.trim_end_matches(['\n', '\r']));
    let repository = trees
        .first()
        .filter(|main| !main.bare)
        .map(|main| main.path.clone())
        .into_iter()
        .chain([top])
        .filter_map(|tree| std::fs::canonicalize(tree).ok())
        .find(|tree| inside(tree))
        .with_context(|| {
            format!(
                "{} のリポジトリは、選べる作業フォルダの外にあります。リポジトリを含むフォルダを --workspace にするか、--allow-any-workspace を付けて ano web を起動してください",
                folder.display()
            )
        })?;
    let ours = worktrees_folder(&repository)?;
    if !inside(&ours) {
        bail!("{} は、選べる作業フォルダの外にあります", ours.display());
    }
    let kept = |path: &Path| Worktree {
        folder: folder.to_path_buf(),
        repository: repository.clone(),
        path: path.to_path_buf(),
    };

    if let Some(tree) = trees
        .iter()
        .find(|tree| tree.branch.as_deref() == Some(branch))
    {
        match std::fs::canonicalize(&tree.path) {
            Ok(path) => {
                // Its files may not all be there.
                if tree.unfinished {
                    bail!(
                        "ブランチ「{branch}」の作業フォルダ {} は、作成が途中で止まっています。`git worktree remove -f -f` で消すと、作り直せます",
                        path.display()
                    );
                }
                if !inside(&path) {
                    bail!(
                        "ブランチ「{branch}」は、選べる作業フォルダの外の {} で使われています",
                        path.display()
                    );
                }
                return Ok(Opened {
                    workspace: folder_in(&path, &prefix, branch)?,
                    worktree: path.starts_with(&ours).then(|| kept(&path)),
                    made: None,
                });
            }
            // Its folder was deleted by hand, and git still holds the branch
            // for it.
            Err(_) if tree.path.starts_with(&ours) => {
                let gone = tree.path.display().to_string();
                git.run(&["worktree", "remove", "--force", &gone]).await?;
            }
            Err(_) => bail!(
                "ブランチ「{branch}」は、見つからない作業フォルダ {} で使われています。`git worktree prune` で登録を消せます",
                tree.path.display()
            ),
        }
    }

    let path = free_folder(&ours, branch);
    let shown = path.display().to_string();
    let mut args = vec!["worktree", "add", "--quiet"];
    match &upstream {
        _ if exists => args.extend([shown.as_str(), branch]),
        Some(upstream) => args.extend(["--track", "-b", branch, &shown, upstream]),
        None => args.extend(["-b", branch, &shown, "HEAD"]),
    }
    git.run(&args).await?;
    let made = (!exists).then(|| branch.to_string());
    let mut opened = Opened {
        workspace: path.clone(),
        worktree: Some(kept(&path)),
        made: Some(made),
    };
    match folder_in(&path, &prefix, branch) {
        Ok(workspace) => {
            opened.workspace = workspace;
            Ok(opened)
        }
        Err(error) => {
            opened.undo().await;
            Err(error)
        }
    }
}

impl Opened {
    /// Take back what was made, when no session came to work in it.
    pub async fn undo(self) {
        let (Some(worktree), Some(branch)) = (self.worktree, self.made) else {
            return;
        };
        let undone = async {
            let git = Git::open(&worktree.repository).await?;
            let path = worktree.path.display().to_string();
            git.run(&["worktree", "remove", "--force", &path]).await?;
            if let Some(branch) = branch {
                git.run(&["branch", "--quiet", "-D", &branch]).await?;
            }
            anyhow::Ok(())
        };
        if let Err(error) = undone.await {
            eprintln!("warning: a worktree is left behind: {error:#}");
        }
    }
}

/// Remove `worktree`, which nobody works in any more, unless that would
/// lose something: changes not committed, files git does not know, or
/// commits on no branch. Its branch stays. What `.gitignore` leaves out,
/// such as build results, goes with it.
pub async fn remove(worktree: &Worktree) -> Removal {
    let removed = async {
        let git = Git::open(&worktree.repository).await?;
        if worktree.path.exists() {
            let tree = Git::open(&worktree.path).await?;
            if tree.current_branch().await?.is_none() {
                bail!("ブランチの無いコミットがあります");
            }
            if !tree
                .run(&["status", "--porcelain", "--untracked-files=all"])
                .await?
                .trim()
                .is_empty()
            {
                bail!("コミットしていない変更があります");
            }
        }
        let path = worktree.path.display().to_string();
        // Without --force git checks again.
        git.run(&["worktree", "remove", &path]).await.map(drop)
    };
    match removed.await {
        Ok(()) => Removal::Removed,
        Err(error) => Removal::Kept(format!("{error:#}")),
    }
}

/// The branch of a remote called `branch`, as of the last fetch: `origin`'s
/// when several have one, as the list of branches may name another.
async fn upstream(git: &Git, branch: &str) -> Result<Option<String>> {
    let remotes = git.run(&["remote"]).await?;
    let mut remotes: Vec<&str> = remotes.lines().collect();
    remotes.sort_by_key(|remote| *remote != "origin");
    for remote in remotes {
        let reference = format!("refs/remotes/{remote}/{branch}");
        if git.ref_exists(&reference).await? {
            return Ok(Some(format!("{remote}/{branch}")));
        }
    }
    Ok(None)
}

struct Tree {
    path: PathBuf,
    branch: Option<String>,
    bare: bool,
    /// git was stopped while making it.
    unfinished: bool,
}

/// The working trees of the repository, the main one first when git says
/// where it is.
async fn trees(git: &Git) -> Result<Vec<Tree>> {
    let listed = git.run(&["worktree", "list", "--porcelain"]).await?;
    let mut trees: Vec<Tree> = Vec::new();
    for line in listed.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            trees.push(Tree {
                path: PathBuf::from(path),
                branch: None,
                bare: false,
                unfinished: false,
            });
        } else if let Some(tree) = trees.last_mut() {
            if let Some(branch) = line.strip_prefix("branch refs/heads/") {
                tree.branch = Some(branch.to_string());
            } else if line == "bare" {
                tree.bare = true;
            } else if line == "locked initializing" {
                tree.unfinished = true;
            }
        }
    }
    // Where the git directory is elsewhere, as a submodule's is, git names
    // that instead of the working tree.
    if let Some(main) = trees.first_mut().filter(|main| !main.bare) {
        if !main.path.join(".git").exists() {
            let tree = git.run(&["config", "--get", "core.worktree"]).await;
            let tree = tree
                .ok()
                .map(|tree| main.path.join(tree.trim_end_matches(['\n', '\r'])))
                .and_then(|tree| std::fs::canonicalize(tree).ok());
            match tree {
                Some(tree) => main.path = tree,
                None => {
                    trees.remove(0);
                }
            }
        }
    }
    Ok(trees)
}

/// `.ano/worktrees` of `repository`, made when missing, where git does not
/// see what is in it.
fn worktrees_folder(repository: &Path) -> Result<PathBuf> {
    let folder = repository.join(WORKTREES);
    std::fs::create_dir_all(&folder)
        .with_context(|| format!("failed to create {}", folder.display()))?;
    let ignore = folder.join(".gitignore");
    if !ignore.exists() {
        std::fs::write(&ignore, "*\n")
            .with_context(|| format!("failed to write {}", ignore.display()))?;
    }
    Ok(std::fs::canonicalize(folder)?)
}

/// A folder of `parent` that does not exist yet, named after `branch`.
fn free_folder(parent: &Path, branch: &str) -> PathBuf {
    let name: String = branch
        .chars()
        .map(|c| match c {
            c if c.is_alphanumeric() || matches!(c, '.' | '_' | '-') => c,
            _ => '-',
        })
        .take(MAX_FOLDER_CHARS)
        .collect();
    let name = name.trim_start_matches('.');
    std::iter::once(parent.join(name))
        .chain((2..).map(|number| parent.join(format!("{name}-{number}"))))
        .find(|path| std::fs::symlink_metadata(path).is_err())
        .expect("some number is free")
}

/// The folder `prefix` of the working tree at `path`, which must have it on
/// `branch` and may not lead out through a symbolic link.
fn folder_in(path: &Path, prefix: &Path, branch: &str) -> Result<PathBuf> {
    let folder = std::fs::canonicalize(path.join(prefix))
        .ok()
        .filter(|folder| folder.is_dir())
        .with_context(|| {
            format!(
                "ブランチ「{branch}」にはフォルダ {} がありません",
                prefix.display()
            )
        })?;
    if !folder.starts_with(path) {
        bail!(
            "ブランチ「{branch}」のフォルダ {} は、リポジトリの外を指しています",
            prefix.display()
        );
    }
    Ok(folder)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["-c", "init.defaultBranch=main"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    /// A repository on `main` with the folder `app`, and the branch `side`
    /// without it.
    fn repository() -> (tempfile::TempDir, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let repo = std::fs::canonicalize(root.path()).unwrap().join("repo");
        std::fs::create_dir_all(repo.join("app")).unwrap();
        git(&repo, &["init", "--quiet"]);
        std::fs::write(repo.join("a.txt"), "a").unwrap();
        git(&repo, &["add", "a.txt"]);
        git(&repo, &["commit", "--quiet", "-m", "first"]);
        git(&repo, &["branch", "side"]);
        std::fs::write(repo.join("app/b.txt"), "b").unwrap();
        git(&repo, &["add", "app"]);
        git(&repo, &["commit", "--quiet", "-m", "second"]);
        (root, repo)
    }

    async fn refused(folder: &Path, root: Option<&Path>, branch: &str, create: bool) -> String {
        match open_branch(folder, root, branch, create).await {
            Ok(_) => panic!("{branch} was opened"),
            Err(error) => format!("{error:#}"),
        }
    }

    #[tokio::test]
    async fn branches_are_listed_with_those_only_a_remote_has() {
        let (root, repo) = repository();
        let clone = repo.with_file_name("clone");
        git(root.path(), &["clone", "--quiet", "repo", "clone"]);
        git(&clone, &["branch", "local"]);
        let listed = branches(&clone.join("app")).await.unwrap().unwrap();
        assert_eq!(listed.current.as_deref(), Some("main"));
        let find = |name: &str| {
            let found: Vec<_> = listed.branches.iter().filter(|b| b.name == name).collect();
            assert_eq!(found.len(), 1, "{name}: {:?}", listed.branches);
            found[0].remote.clone()
        };
        assert_eq!(find("main"), None);
        assert_eq!(find("local"), None);
        assert_eq!(find("side").as_deref(), Some("origin"));
        assert!(listed.branches.iter().all(|branch| branch.name != "HEAD"));
        assert_eq!(branches(root.path()).await.unwrap(), None);

        // Such a branch is not made anew, and follows the remote's once it
        // is worked on.
        assert!(refused(&clone, None, "side", true)
            .await
            .contains("origin/side"));
        let opened = open_branch(&clone, None, "side", false).await.unwrap();
        assert_eq!(
            git(
                &opened.workspace,
                &["rev-parse", "--abbrev-ref", "side@{upstream}"]
            ),
            "origin/side"
        );
    }

    #[tokio::test]
    async fn another_branch_gets_a_worktree_and_the_checkout_stays() {
        let (_root, repo) = repository();
        std::fs::write(repo.join("a.txt"), "changed").unwrap();

        // The branch checked out is worked on where it is.
        let same = open_branch(&repo, Some(&repo), "main", false)
            .await
            .unwrap();
        assert_eq!((same.workspace, same.worktree), (repo.clone(), None));

        let side = open_branch(&repo, Some(&repo), "side", false)
            .await
            .unwrap();
        assert_eq!(side.workspace, repo.join(".ano/worktrees/side"));
        assert_eq!(
            std::fs::read_to_string(side.workspace.join("a.txt")).unwrap(),
            "a"
        );
        assert_eq!(git(&repo, &["branch", "--show-current"]), "main");
        // Nothing of it shows in the repository.
        assert_eq!(git(&repo, &["status", "--porcelain"]), "M a.txt");

        // The next session on the branch works in the same place.
        let again = open_branch(&repo, Some(&repo), "side", false)
            .await
            .unwrap();
        assert_eq!(again.workspace, side.workspace);
        assert_eq!(again.worktree, side.worktree);

        // A folder of the repository stays that folder, on a new branch.
        let new = open_branch(&repo.join("app"), Some(&repo), "feat/x", true)
            .await
            .unwrap();
        assert_eq!(new.workspace, repo.join(".ano/worktrees/feat-x/app"));
        assert_eq!(git(&new.workspace, &["branch", "--show-current"]), "feat/x");
        let folder = &new.worktree.as_ref().unwrap().folder;
        assert_eq!(folder, &repo.join("app"));
        // From a worktree, the next goes beside it, not into it.
        let beside = open_branch(&new.workspace, Some(&repo), "feat-x", true)
            .await
            .unwrap();
        assert_eq!(beside.workspace, repo.join(".ano/worktrees/feat-x-2/app"));
    }

    #[tokio::test]
    async fn what_cannot_be_opened_leaves_nothing_behind() {
        let (root, repo) = repository();
        let outside = std::fs::canonicalize(root.path()).unwrap();
        assert!(refused(&outside, None, "side", false)
            .await
            .contains("リポジトリではない"));
        assert!(refused(&repo, None, "missing", false)
            .await
            .contains("ありません"));
        assert!(refused(&repo, None, "side", true)
            .await
            .contains("既にあります"));
        for name in ["-f", "a..b", "@{-1}", "", "a b"] {
            assert!(
                refused(&repo, None, name, true)
                    .await
                    .contains("使えません"),
                "{name}"
            );
        }
        // `side` has no such folder.
        let app = repo.join("app");
        assert!(refused(&app, None, "side", false)
            .await
            .contains("フォルダ app"));
        // The repository is outside what may be chosen.
        assert!(refused(&app, Some(&app), "side", false)
            .await
            .contains("--workspace"));
        // So is the working tree that has the branch.
        let elsewhere = outside.join("elsewhere");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "--quiet",
                &elsewhere.display().to_string(),
                "side",
            ],
        );
        assert!(refused(&repo, Some(&repo), "side", false)
            .await
            .contains("elsewhere"));
        assert_eq!(
            git(&repo, &["worktree", "list", "--porcelain"])
                .lines()
                .filter(|line| line.starts_with("worktree "))
                .count(),
            2
        );

        // Nor one whose making was cut short.
        let half = repo.join(".ano/worktrees/half");
        let shown = half.display().to_string();
        git(&repo, &["worktree", "add", "--quiet", "-b", "half", &shown]);
        git(
            &repo,
            &["worktree", "lock", "--reason", "initializing", &shown],
        );
        assert!(refused(&repo, None, "half", false)
            .await
            .contains("途中で止まって"));

        let opened = open_branch(&repo, None, "new", true).await.unwrap();
        let path = opened.workspace.clone();
        opened.undo().await;
        assert!(!path.exists());
        assert_eq!(git(&repo, &["branch", "--list", "new"]), "");
    }

    #[tokio::test]
    async fn a_submodule_has_its_worktrees_in_itself() {
        let (root, repo) = repository();
        let top = std::fs::canonicalize(root.path()).unwrap().join("top");
        std::fs::create_dir(&top).unwrap();
        git(&top, &["init", "--quiet"]);
        git(
            &top,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "--quiet",
                "add",
                &repo.display().to_string(),
                "sub",
            ],
        );
        let sub = top.join("sub");
        let side = open_branch(&sub, Some(&top), "side", false).await.unwrap();
        assert_eq!(side.workspace, sub.join(".ano/worktrees/side"));
        // Back from there, the branch checked out is in the submodule.
        let main = open_branch(&side.workspace, Some(&top), "main", false)
            .await
            .unwrap();
        assert_eq!(main.workspace, sub);
        assert_eq!(remove(&side.worktree.unwrap()).await, Removal::Removed);
    }

    #[tokio::test]
    async fn a_worktree_is_removed_only_when_nothing_is_lost() {
        let (_root, repo) = repository();
        let opened = open_branch(&repo, None, "side", false).await.unwrap();
        let worktree = opened.worktree.unwrap();
        let file = worktree.path.join("new.txt");
        std::fs::write(&file, "x").unwrap();
        assert!(matches!(remove(&worktree).await, Removal::Kept(_)));
        assert!(file.exists());
        std::fs::remove_file(&file).unwrap();
        // A commit on no branch would be lost with the worktree.
        git(&worktree.path, &["checkout", "--quiet", "--detach"]);
        assert!(matches!(remove(&worktree).await, Removal::Kept(_)));
        git(&worktree.path, &["checkout", "--quiet", "side"]);
        assert_eq!(remove(&worktree).await, Removal::Removed);
        assert!(!worktree.path.exists());
        assert_ne!(git(&repo, &["branch", "--list", "side"]), "");

        // One whose folder was deleted by hand does not hold its branch.
        let opened = open_branch(&repo, None, "side", false).await.unwrap();
        std::fs::remove_dir_all(&opened.workspace).unwrap();
        let again = open_branch(&repo, None, "side", false).await.unwrap();
        assert!(again.workspace.join("a.txt").exists());
    }
}
