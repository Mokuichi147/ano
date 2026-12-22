//! `[tools]`: the built-in tools that are turned off, one by one, and what
//! the settings page says about each to choose from.

use serde::{Deserialize, Serialize};

/// `[tools]` of the config file.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ToolSettings {
    /// Built-in tools never used, by their exact names. MCP servers have
    /// their own `disabled_tools`.
    pub disabled: Vec<String>,
}

/// Built-in tools that belong together.
#[derive(Debug, Serialize)]
pub struct ToolGroup {
    /// The table of the config file that turns the group on and off as a
    /// feature (`feature`), or only a name for the group.
    pub key: &'static str,
    pub label: &'static str,
    pub feature: bool,
    pub tools: &'static [BuiltInTool],
}

#[derive(Debug, Serialize)]
pub struct BuiltInTool {
    pub name: &'static str,
    pub description: &'static str,
}

const fn tools(key: &'static str, label: &'static str, tools: &'static [BuiltInTool]) -> ToolGroup {
    ToolGroup {
        key,
        label,
        feature: false,
        tools,
    }
}

const fn feature(
    key: &'static str,
    label: &'static str,
    tools: &'static [BuiltInTool],
) -> ToolGroup {
    ToolGroup {
        key,
        label,
        feature: true,
        tools,
    }
}

const fn tool(name: &'static str, description: &'static str) -> BuiltInTool {
    BuiltInTool { name, description }
}

/// Every built-in tool, in the order the page shows them. `tool_search` is
/// not among them: without it the model finds none of the others.
pub const BUILT_IN: &[ToolGroup] = &[
    tools(
        "files",
        "ファイル",
        &[
            tool("workspace_list", "フォルダの中を一覧にする"),
            tool("workspace_find", "名前でファイルやフォルダを探す"),
            tool("workspace_search", "ファイルの中の文字を探す"),
            tool("workspace_read", "ファイルを読む"),
            tool("workspace_edit", "ファイルの一部を書き換える"),
            tool("workspace_write", "ファイルに書き込む"),
            tool(
                "workspace_move",
                "ファイルやフォルダを移動する・名前を変える",
            ),
            tool("workspace_delete", "ファイルやフォルダを削除する"),
        ],
    ),
    tools(
        "commands",
        "コマンド",
        &[
            tool("workspace_exec", "コマンドを実行する（承認が必要）"),
            tool("workspace_check", "登録した確認コマンドを実行する"),
        ],
    ),
    tools(
        "git",
        "Git",
        &[
            tool("git_diff", "まだコミットしていない変更を見る"),
            tool(
                "review_changes",
                "変更を別のエージェントにレビューさせる。オフにすると git_commit_push も使えません",
            ),
            tool(
                "git_commit_push",
                "変更をコミットして push する（承認が必要）",
            ),
        ],
    ),
    tools(
        "web",
        "Web",
        &[tool("web_fetch", "Web ページを読む（承認が必要）")],
    ),
    tools(
        "work",
        "作業の進め方",
        &[
            tool("task_plan", "作業の計画を立てて進み具合を記録する"),
            tool("delegate_task", "作業をサブエージェントに任せる"),
        ],
    ),
    feature(
        "memory",
        "記憶",
        &[
            tool("memory_save", "あなたについての事実を覚える（承認が必要）"),
            tool("memory_forget", "覚えた事実を忘れる（承認が必要）"),
        ],
    ),
    feature(
        "objectives",
        "目標",
        &[
            tool("objective_set", "目標を作る・変える（承認が必要）"),
            tool("objective_log", "目標の進捗を記録する"),
            tool(
                "objective_read",
                "目標と進捗を読む。オフにすると、目標を会話に載せません",
            ),
        ],
    ),
    feature(
        "routines",
        "ルーティン",
        &[
            tool(
                "routine_create",
                "リマインダーや定期作業を作る（承認が必要）",
            ),
            tool(
                "routine_delete",
                "リマインダーや定期作業を消す（承認が必要）",
            ),
        ],
    ),
    feature(
        "agenda",
        "予定の候補",
        &[tool(
            "agenda_suggest",
            "会話に出た予定を、リマインダーの候補としてフィードに残す",
        )],
    ),
    feature(
        "feed",
        "フィード",
        &[
            tool("feed_post", "提案・記事・報告をフィードに残す"),
            tool("feed_read", "フィードの最近の項目と評価を読む"),
        ],
    ),
    feature(
        "spaces",
        "スペース",
        &[
            tool("space_save", "スペースを作る・置き換える"),
            tool("space_read", "スペースのページとデータを読む"),
            tool("space_data_set", "スペースのデータだけを置き換える"),
        ],
    ),
    feature(
        "sessions",
        "セッションの管理",
        &[
            tool("session_list", "ほかのセッションを一覧にする"),
            tool(
                "session_read",
                "ほかのセッションの様子を見る・終わるのを待つ",
            ),
            tool(
                "session_start",
                "別のタスクを新しいセッションで始める（承認が必要）",
            ),
            tool("session_send", "ほかのセッションに返信する（承認が必要）"),
            tool(
                "session_stop",
                "ほかのセッションの実行を止める（承認が必要）",
            ),
        ],
    ),
    feature(
        "skills",
        "スキル",
        &[
            tool(
                "skill_read",
                "保存したスキルを読む。オフにすると、スキルを使いません",
            ),
            tool(
                "skill_save",
                "上手くいった手順をスキルとして保存する（承認が必要）",
            ),
        ],
    ),
    feature(
        "character",
        "キャラクター",
        &[tool(
            "character_update",
            "自分の名前・性格・口調を変える（承認が必要）",
        )],
    ),
    feature(
        "history",
        "会話の履歴",
        &[
            tool("history_search", "過去の会話を検索する"),
            tool("history_get", "過去の発言の原文を読む"),
            tool("history_context", "過去の発言の前後を読む"),
            tool("history_conversations", "過去の会話を一覧にする"),
        ],
    ),
    feature(
        "events",
        "記事の出来事",
        &[
            tool("event_save", "記事が告げる日付の決まった出来事を保存する"),
            tool("event_search", "保存した出来事を期間で探す"),
        ],
    ),
    tools(
        "probe",
        "動作確認",
        &[
            tool("unix_time", "現在の時刻（UNIX 時刻）を返す"),
            tool("echo", "渡した値をそのまま返す"),
        ],
    ),
];
