use crate::{
    config::AppConfig,
    infrastructure::{chatgpt::auth::ChatGptAuth, openai::ApiAuth},
};
use anyhow::{bail, Result};
use clap::{Args, Subcommand};
use std::path::PathBuf;

#[derive(Debug, Args)]
pub(super) struct AuthArgs {
    /// 認証情報の保存先（`chatgpt_auth_file`）を使う接続先。省略時は
    /// ChatGPT を使う接続先のもの。
    #[arg(long, global = true)]
    provider: Option<String>,
    #[command(subcommand)]
    command: AuthCommand,
}

#[derive(Debug, Subcommand)]
enum AuthCommand {
    /// 確認コードを使い、ブラウザーで ChatGPT にログインする。
    Login,
    /// 保存済み認証情報の有無と有効期限の状態を表示する（通信しない）。
    Status {
        #[arg(long)]
        json: bool,
    },
    /// ano が保存した ChatGPT 認証情報を削除する。
    Logout,
}

pub(super) async fn run(config: &AppConfig, args: AuthArgs) -> Result<()> {
    let auth = ChatGptAuth::new(auth_file(config, args.provider.as_deref())?.as_deref())?;
    match args.command {
        AuthCommand::Login => {
            tokio::select! {
                result = auth.login(|url, code| {
                    eprintln!("ブラウザーで {url} を開き、次の確認コードを入力してください。\n\n{code}\n\n認証の完了を待っています（Ctrl+C で中止）。");
                }) => result?,
                _ = tokio::signal::ctrl_c() => bail!("ChatGPT ログインを中止しました"),
            }
            println!("ChatGPT にログインしました。接続先が無ければ ano provider add chatgpt --auth chatgpt で追加すると利用できます。");
        }
        AuthCommand::Status { json } => {
            let status = auth.status()?;
            if json {
                println!("{}", serde_json::to_string(&status)?);
            } else if !status.logged_in {
                println!("ChatGPT: 未ログイン。ano auth login を実行してください。");
            } else if status.needs_refresh {
                println!("ChatGPT: 認証情報あり。次回リクエスト時にトークンを更新します。");
            } else {
                println!("ChatGPT: 認証情報あり（サーバーでの有効性は未確認）。");
            }
        }
        AuthCommand::Logout => {
            if auth.logout().await? {
                println!("ano の ChatGPT 認証情報を削除しました。");
            } else {
                println!("ano の ChatGPT 認証情報は保存されていません。");
            }
        }
    }
    Ok(())
}

/// Where the login is kept: the `chatgpt_auth_file` of `provider`, or of the
/// providers that use ChatGPT, which must agree. `None` is the usual place.
fn auth_file(config: &AppConfig, provider: Option<&str>) -> Result<Option<PathBuf>> {
    if let Some(name) = provider {
        return Ok(config.provider_settings(name)?.chatgpt_auth_file);
    }
    let mut files: Vec<Option<PathBuf>> = config
        .providers
        .values()
        .filter(|provider| provider.auth == ApiAuth::Chatgpt)
        .map(|provider| provider.chatgpt_auth_file.clone())
        .collect();
    files.sort();
    files.dedup();
    if files.len() > 1 {
        bail!("ChatGPT を使う接続先ごとに認証情報の保存先が違います。--provider で接続先を指定してください");
    }
    Ok(files.pop().flatten())
}
