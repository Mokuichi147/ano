use super::{
    choose_config_path,
    edit::{with_mcp_tool_filters, with_provider_changes, with_provider_renamed},
    expand_environment_variables, expand_home, remove_provider, save_mcp_tool_filters,
    update_provider, AppConfig, ModelRequest, SettingValue,
};
use std::path::{Path, PathBuf};

const PROVIDERS: &str = "[agent]\nmodel = 'gpt-main'\n[agent.roles]\napproval = 'gpt-mini'\n[api]\ntimeout_secs = 30\n[providers.local]\nbase_url = 'http://192.168.1.10:1234/v1'\n[providers.bare]\nbase_url = 'http://127.0.0.1:8000/v1'\ntimeout_secs = 5\n[models.'qwen/qwen3']\nprovider = 'local'\n[models.gpt-mini]\nprovider = 'api'\n";

fn request(provider: Option<&str>, model: Option<&str>) -> ModelRequest {
    ModelRequest {
        provider: provider.map(str::to_string),
        model: model.map(str::to_string),
        ..ModelRequest::default()
    }
}

#[test]
fn a_provider_brings_its_registered_model_and_later_layers_override_it() {
    let config = AppConfig::parse(PROVIDERS).unwrap();
    let chosen = |requests: &[ModelRequest]| {
        let selection = config.select_model(requests).unwrap();
        (selection.choice.provider, selection.choice.model)
    };
    let owned = |p: &str, m: &str| (p.to_string(), m.to_string());
    assert_eq!(chosen(&[]), owned("api", "gpt-main"));
    // The provider alone brings the model registered for it.
    assert_eq!(
        chosen(&[request(Some("local"), None)]),
        owned("local", "qwen/qwen3")
    );
    assert_eq!(
        chosen(&[
            request(Some("local"), None),
            request(None, Some("qwen3:30b"))
        ]),
        owned("local", "qwen3:30b")
    );
    // A provider without a registered model keeps the model of lower layers.
    assert_eq!(
        chosen(&[
            request(None, Some("env-model")),
            request(Some("bare"), None)
        ]),
        owned("bare", "env-model")
    );
    // Of several, the main agent's comes first, and the one in use stays.
    assert_eq!(
        chosen(&[request(Some("local"), None), request(Some("api"), None)]),
        owned("api", "gpt-main")
    );
    assert_eq!(
        chosen(&[request(None, Some("gpt-mini")), request(Some("api"), None)]),
        owned("api", "gpt-mini")
    );
    let several = AppConfig::parse(&format!(
        "{PROVIDERS}[models.'qwen/qwen3-4b']\nprovider = 'local'\n"
    ))
    .unwrap();
    let error = several
        .select_model(&[request(Some("local"), None)])
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("qwen/qwen3, qwen/qwen3-4b"),
        "{error:#}"
    );
    assert!(config
        .select_model(&[request(Some("missing"), None)])
        .is_err());
    assert!(config.select_model(&[request(None, Some(" "))]).is_err());
}

const PRESETS: &str = "[agent]\nmodel = 'gpt-main'\nreasoning_effort = 'medium'\n[providers.lan]\nbase_url = 'http://127.0.0.1:9/v1'\nmodel = 'qwen'\n[presets.quick]\nprovider = 'lan'\nreasoning_effort = 'low'\n[presets.deep]\nmodel = 'gpt-big'\nreasoning_effort = 'high'\ndescription = 'Hard problems'\n[presets.lighter]\nreasoning_effort = 'minimal'\n[webhook.run]\npreset = 'quick'\nmodel = 'qwen-small'\n";

fn choice(selection: super::ModelSelection) -> (String, String, Option<String>) {
    let choice = selection.choice;
    (choice.provider, choice.model, choice.reasoning_effort)
}

fn owned(provider: &str, model: &str, effort: &str) -> (String, String, Option<String>) {
    (provider.into(), model.into(), Some(effort.into()))
}

#[test]
fn presets_apply_their_provider_model_and_effort_over_lower_layers() {
    let config = AppConfig::parse(PRESETS).unwrap();
    let chosen = |requests: &[ModelRequest]| choice(config.select_model(requests).unwrap());
    let preset = ModelRequest::preset;
    assert_eq!(chosen(&[]), owned("api", "gpt-main", "medium"));
    // A provider brings its model; the effort is the preset's.
    assert_eq!(chosen(&[preset("quick")]), owned("lan", "qwen", "low"));
    // A preset without a provider keeps the provider under it.
    assert_eq!(
        chosen(&[preset("quick"), preset("deep")]),
        owned("lan", "gpt-big", "high")
    );
    // One that sets only the effort keeps the model.
    assert_eq!(
        chosen(&[preset("quick"), preset("lighter")]),
        owned("lan", "qwen", "minimal")
    );
    // The fields of a layer apply over its preset.
    let with_effort = ModelRequest {
        reasoning_effort: Some("high".into()),
        ..preset("quick")
    };
    assert_eq!(chosen(&[with_effort]), owned("lan", "qwen", "high"));
    assert_eq!(
        chosen(&[ModelRequest::from(&config.webhook.run)]),
        owned("lan", "qwen-small", "low")
    );
    // `default` adds nothing to the layers under it.
    assert_eq!(
        chosen(&[preset("quick"), preset("default")]),
        owned("lan", "qwen", "low")
    );
    assert!(config.select_model(&[preset("missing")]).is_err());
    let invalid = ModelRequest {
        reasoning_effort: Some("hight".into()),
        ..ModelRequest::default()
    };
    assert!(config.select_model(&[invalid]).is_err());
}

#[test]
fn the_default_preset_and_the_presets_of_roles() {
    let text = format!("{PRESETS}[agent.roles]\ndelegate = 'lighter'\nreview = 'default'\n")
        .replace(
            "delegate = 'lighter'",
            "default = 'quick'\ndelegate = 'lighter'",
        );
    let config = AppConfig::parse(&text).unwrap();
    assert_eq!(config.default_provider(), Some("lan"));
    assert_eq!(config.provider_names().collect::<Vec<_>>(), ["lan"]);
    let default = config.select_model(&[]).unwrap();
    assert_eq!(choice(default.clone()), owned("lan", "qwen", "low"));

    // A role applies its preset over the main agent's current choice...
    let current = config
        .select_model(&[ModelRequest::preset("deep")])
        .unwrap()
        .choice;
    let role = |preset: &str| choice(config.select_role(&[], &current, preset).unwrap());
    assert_eq!(role("lighter"), owned("lan", "gpt-big", "minimal"));
    // ...and `default` returns to the configured choice.
    assert_eq!(role("default"), owned("lan", "qwen", "low"));
    let base = [ModelRequest::from(&config.webhook.run)];
    assert_eq!(
        choice(config.select_role(&base, &current, "default").unwrap()),
        owned("lan", "qwen-small", "low")
    );
}

#[test]
fn presets_and_their_references_are_validated() {
    for text in [
        "[presets.default]\nmodel = 'x'",
        "[presets.'a b']\nmodel = 'x'",
        "[presets.empty]\ndescription = 'nothing'",
        "[presets.far]\nprovider = 'missing'",
        "[presets.blank]\nmodel = ' '",
        "[presets.hard]\nreasoning_effort = 'hight'",
        "[presets.odd]\nmodel = 'x'\nunknown = 1",
        "[agent]\npreset = 'quick'",
        "[agent.roles]\nreview = 'missing'",
        "[agent.roles]\nplanner = 'default'",
        "[webhook.run]\npreset = 'missing'",
        "[webhook.run]\nreasoning_effort = 'hight'",
    ] {
        assert!(AppConfig::parse(text).is_err(), "{text}");
    }
    assert!(AppConfig::parse("[agent.roles]\napproval = 'default'").is_ok());
    // Codex models on a ChatGPT subscription go beyond xhigh.
    for effort in ["max", "ultra"] {
        let text = format!(
            "[agent]\nreasoning_effort = '{effort}'\n[presets.top]\nreasoning_effort = '{effort}'"
        );
        assert!(AppConfig::parse(&text).is_ok(), "{effort}");
    }
    assert!(AppConfig::parse(PRESETS).is_ok());
}

#[test]
fn renaming_a_provider_updates_the_presets_that_use_it() {
    let renamed = with_provider_renamed(PRESETS, "lan", "desktop").unwrap();
    let config = AppConfig::parse(&renamed).unwrap();
    assert_eq!(config.presets["quick"].provider.as_deref(), Some("desktop"));
    assert!(remove_provider_text(&renamed, "desktop").is_err());
}

/// Whether removing the provider `name` from `text` leaves a valid config.
fn remove_provider_text(text: &str, name: &str) -> anyhow::Result<AppConfig> {
    let mut document: toml_edit::DocumentMut = text.parse()?;
    document["providers"]
        .as_table_like_mut()
        .unwrap()
        .remove(name);
    AppConfig::parse(&document.to_string())
}

#[test]
fn providers_inherit_transport_settings_but_not_the_endpoint() {
    let config = AppConfig::parse(PROVIDERS).unwrap();
    let local = config.provider_settings("local").unwrap();
    assert_eq!(local.base_url, "http://192.168.1.10:1234/v1");
    assert_eq!(local.timeout_secs, 30);
    assert_eq!(local.api_key_env, "OPENAI_API_KEY");
    // OPENAI_BASE_URL only redirects [api].
    assert!(!local.use_base_url_env);
    assert!(config.provider_settings("api").unwrap().use_base_url_env);
    assert_eq!(config.provider_settings("bare").unwrap().timeout_secs, 5);
    assert_eq!(
        config.provider_names().collect::<Vec<_>>(),
        ["api", "bare", "local"]
    );
}

#[test]
fn provider_names_and_references_are_validated() {
    for text in [
        "[agent]\nprovider = 'missing'",
        "[providers.'a b']\nbase_url = 'http://127.0.0.1:1/v1'",
        "[providers.local]\nmodel = ''",
        "[providers.local]\ntimeout_secs = 0",
        "[providers.local]\nunknown = 1",
        "[webhook.run]\nprovider = 'missing'",
        "[webhook.run]\nprovider = ''",
    ] {
        assert!(AppConfig::parse(text).is_err(), "{text}");
    }
    assert!(AppConfig::parse("[providers.local]\n[webhook.run]\nprovider = 'local'").is_ok());
}

#[test]
fn saves_mcp_tool_filters_keeping_comments_and_other_servers() {
    let text = "# servers\n[[mcp_servers]]\nlabel = 'docs'\ntransport = 'stdio'\ncommand = 'node'\n\n[[mcp_servers]]\n# keep this\nlabel = 'files'\ntransport = 'stdio'\ncommand = 'node'\nallowed_tools = ['read', 'write'] # trusted\n\n[users.alice]\ndisabled_tools = ['files:write']\n";
    let mut config = AppConfig::parse(text).unwrap();
    let files = &mut config.mcp_servers[1];
    files.set_tools_enabled(["write"], false);
    files.disabled_tools.push("delete".into());

    let updated = with_mcp_tool_filters(text, files).unwrap();
    assert_eq!(
        updated,
        text.replace(
            "allowed_tools = ['read', 'write'] # trusted\n",
            "allowed_tools = [\"read\"] # trusted\ndisabled_tools = [\"delete\"]\n"
        )
    );

    files.disabled_tools.clear();
    let restored = with_mcp_tool_filters(&updated, files).unwrap();
    assert!(!restored.contains("disabled_tools = [\""));
    assert!(restored.contains("[users.alice]\ndisabled_tools = ['files:write']"));
}

#[test]
fn saves_mcp_tool_filters_of_inline_tables() {
    let text = "mcp_servers = [{ label = 'files', transport = 'stdio', command = 'node' }]\n";
    let mut config = AppConfig::parse(text).unwrap();
    config.mcp_servers[0].set_tools_enabled(["delete"], false);
    let updated = with_mcp_tool_filters(text, &config.mcp_servers[0]).unwrap();
    let reloaded = AppConfig::parse(&updated).unwrap();
    assert_eq!(reloaded.mcp_servers[0].disabled_tools, ["delete"]);
}

#[test]
fn saving_mcp_tool_filters_needs_the_server_in_the_file() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    let text = "[[mcp_servers]]\nlabel = 'files'\ntransport = 'stdio'\ncommand = 'node'\n";
    std::fs::write(&path, text).unwrap();
    let mut server = AppConfig::parse(text).unwrap().mcp_servers.remove(0);
    server.set_tools_enabled(["delete"], false);
    save_mcp_tool_filters(&path, &server).unwrap();
    let saved = AppConfig::load(&path).unwrap();
    assert_eq!(saved.mcp_servers[0].disabled_tools, ["delete"]);

    server.label = "missing".into();
    assert!(save_mcp_tool_filters(&path, &server).is_err());
}

#[test]
fn default_config_is_valid() {
    let config = AppConfig::default();
    config.validate().unwrap();
    assert_eq!(config.agent.settings.max_tool_rounds, 100);
}

#[test]
fn example_config_parses_and_validates() {
    let example = include_str!("../../config.example.toml");
    AppConfig::parse(example).unwrap();
    // And with what it shows commented out: one table at a time, because
    // the examples stand for themselves.
    let shown: String = example
        .lines()
        .map(|line| line.strip_prefix("# ").unwrap_or(line))
        .filter(|line| {
            let key = line.split([' ', '=']).next().unwrap_or_default();
            line.starts_with('[')
                || line.is_empty()
                || (!key.is_empty()
                    && key.chars().all(|c| c.is_ascii_lowercase() || c == '_')
                    && line.contains(" = "))
        })
        .map(|line| format!("{line}\n"))
        .collect();
    AppConfig::parse(&shown).unwrap_or_else(|error| panic!("{error:#}\n{shown}"));
}

#[test]
fn rejects_misspelled_policy_fields() {
    let error = AppConfig::parse("[users.alice]\ndisable_tools = [\"echo\"]\n").unwrap_err();
    assert!(format!("{error:#}").contains("disable_tools"));
}

#[test]
fn rejects_invalid_approval_mode() {
    let text = "[[mcp_servers]]\nlabel = \"a\"\nurl = \"https://x.test\"\nrequire_approval = \"sometimes\"\n";
    assert!(AppConfig::parse(text).is_err());
}

#[test]
fn rejects_duplicate_or_ambiguous_mcp_labels() {
    let duplicate = "[[mcp_servers]]\nlabel = \"a\"\nurl = \"https://x.test\"\n[[mcp_servers]]\nlabel = \"a\"\nurl = \"https://y.test\"\n";
    assert!(AppConfig::parse(duplicate).is_err());

    let colon = "[[mcp_servers]]\nlabel = \"a:b\"\nurl = \"https://x.test\"\n";
    assert!(AppConfig::parse(colon).is_err());
}

#[test]
fn oauth_requires_streamable_http_without_a_static_token() {
    let server = |extra: &str| {
        format!("[[mcp_servers]]\nlabel = 'a'\ntransport = 'streamable_http'\nurl = 'https://x.test/mcp'\n{extra}")
    };
    assert!(AppConfig::parse(&server("oauth = true\noauth_scopes = ['read']")).is_ok());
    for text in [
        server("oauth = true\nauthorization_env = 'TOKEN'"),
        server("oauth_scopes = ['read']"),
        "[[mcp_servers]]\nlabel = 'a'\ntransport = 'responses'\nurl = 'https://x.test/mcp'\noauth = true".into(),
    ] {
        assert!(AppConfig::parse(&text).is_err(), "accepted {text}");
    }
}

#[test]
fn expands_environment_variables_in_url_text() {
    use std::collections::HashMap;
    let mut env = HashMap::new();
    env.insert("HOST".to_string(), "example.test".to_string());
    env.insert("PATH_VAR".to_string(), "/mcp".to_string());
    let get_env = |name: &str| env.get(name).cloned();

    assert_eq!(
        expand_environment_variables("${HOST}${PATH_VAR}", &get_env).unwrap(),
        "example.test/mcp"
    );
    assert_eq!(
        expand_environment_variables("$HOST$/a", &get_env).unwrap(),
        "example.test$/a"
    );

    let plain = "https://host/path?a=b&c=d";
    assert_eq!(
        expand_environment_variables(plain, &get_env).unwrap(),
        plain
    );
    assert_eq!(
        expand_environment_variables("keep ${not id} and unclosed ${HOST", &get_env).unwrap(),
        "keep ${not id} and unclosed ${HOST"
    );
    assert_eq!(
        expand_environment_variables("${HOST.NAME}", &get_env).unwrap(),
        "${HOST.NAME}"
    );
    assert_eq!(expand_environment_variables("$1", &get_env).unwrap(), "$1");
    assert_eq!(expand_environment_variables("$$", &get_env).unwrap(), "$");
    assert_eq!(
        expand_environment_variables("$${HOST}", &get_env).unwrap(),
        "${HOST}"
    );
    assert_eq!(expand_environment_variables("$", &get_env).unwrap(), "$");
}

#[test]
fn missing_or_empty_variable_is_an_error() {
    let mut env = std::collections::HashMap::<String, String>::new();
    env.insert("EMPTY".to_string(), String::new());
    let get_env = |name: &str| env.get(name).cloned();
    assert!(expand_environment_variables("${MISSING}", &get_env).is_err());
    assert!(expand_environment_variables("${EMPTY}", &get_env).is_err());
}

#[test]
fn an_absent_variable_leaves_only_that_server_unusable() {
    let name = "ANO_ENV_EXPAND_MISSING_VAR";
    let saved = std::env::var(name).ok();
    std::env::remove_var(name);
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    std::fs::write(
        &path,
        format!("[[mcp_servers]]\nlabel = 'annict'\ntransport = 'streamable_http'\nurl = \"${{{name}}}/mcp\"\n\n[[mcp_servers]]\nlabel = 'files'\ntransport = 'streamable_http'\nurl = 'https://files.test/mcp'\n"),
    )
    .unwrap();
    let config = AppConfig::load(&path).unwrap();
    let annict = &config.mcp_servers[0];
    let details = format!("{:#}", annict.ensure_usable().unwrap_err());
    assert!(details.contains("annict"), "{details}");
    assert!(details.contains(name), "{details}");
    assert!(config.mcp_servers[1].ensure_usable().is_ok());
    if let Some(value) = saved {
        std::env::set_var(name, value);
    }
}

#[test]
fn the_process_environment_expands_the_config_url() {
    let name = "ANO_ENV_EXPAND_HOST";
    let saved = std::env::var(name).ok();
    std::env::set_var(name, "https://annict.test");
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    std::fs::write(
        &path,
        format!("[[mcp_servers]]\nlabel = 'annict'\ntransport = 'streamable_http'\nurl = \"${{{name}}}/mcp\"\n"),
    )
    .unwrap();
    let config = AppConfig::load(&path).unwrap();
    assert_eq!(
        config.mcp_servers[0].url.as_deref(),
        Some("https://annict.test/mcp")
    );
    match saved {
        Some(value) => std::env::set_var(name, value),
        None => std::env::remove_var(name),
    }
}

#[test]
fn missing_explicit_config_file_is_an_error() {
    assert!(AppConfig::load("definitely-missing-ano-config.toml").is_err());
    assert!(AppConfig::load_or_default("definitely-missing-ano-config.toml").is_ok());
}

#[test]
fn a_namespaced_project_config_comes_before_the_os_one() {
    let directory = tempfile::tempdir().unwrap();
    let local = directory.path().join(".ano/config.toml");
    let user = PathBuf::from("/home/alice/.config/ano/config.toml");
    // Without a project file, the OS one is used even before it exists, so
    // editing commands create it there.
    assert_eq!(
        choose_config_path(directory.path(), Some(user.clone())),
        user
    );
    assert_eq!(choose_config_path(directory.path(), None), local);
    std::fs::create_dir(local.parent().unwrap()).unwrap();
    std::fs::write(&local, "").unwrap();
    assert_eq!(choose_config_path(directory.path(), Some(user)), local);
}

#[test]
fn unrelated_config_toml_is_not_loaded_implicitly() {
    let directory = tempfile::tempdir().unwrap();
    let unrelated = directory.path().join("config.toml");
    std::fs::write(&unrelated, "[other_application]\nproject = 'elsewhere'\n").unwrap();
    let user = directory.path().join("user/ano/config.toml");
    std::fs::create_dir_all(user.parent().unwrap()).unwrap();
    std::fs::write(&user, "[agent]\nmodel = 'shared-model'\n").unwrap();

    let chosen = choose_config_path(directory.path(), Some(user.clone()));
    assert_eq!(chosen, user);
    assert_eq!(
        AppConfig::load_or_default(chosen)
            .unwrap()
            .agent
            .settings
            .model,
        "shared-model"
    );

    // With no OS config, unrelated TOML still does not prevent defaults.
    let chosen = choose_config_path(directory.path(), None);
    assert!(!chosen.exists());
    assert!(AppConfig::load_or_default(chosen).is_ok());
    // Explicitly selecting invalid settings remains an error.
    assert!(AppConfig::load(&unrelated).is_err());
    // Existing ano configs at the old location still work when selected.
    std::fs::write(&unrelated, "[agent]\nmodel = 'explicit-model'\n").unwrap();
    assert_eq!(
        AppConfig::load(&unrelated).unwrap().agent.settings.model,
        "explicit-model"
    );
}

#[test]
fn an_invalid_project_config_does_not_fall_back_to_the_os_one() {
    let directory = tempfile::tempdir().unwrap();
    let local = directory.path().join(".ano/config.toml");
    std::fs::create_dir(local.parent().unwrap()).unwrap();
    std::fs::write(&local, "[agent]\nunknown_setting = true\n").unwrap();
    let user = directory.path().join("user/config.toml");
    std::fs::create_dir(user.parent().unwrap()).unwrap();
    std::fs::write(&user, "").unwrap();
    let chosen = choose_config_path(directory.path(), Some(user));
    assert_eq!(chosen, local);
    assert!(AppConfig::load_or_default(chosen).is_err());
}

#[cfg(unix)]
#[test]
fn dangling_config_links_do_not_silently_fall_back() {
    let directory = tempfile::tempdir().unwrap();
    let local = directory.path().join(".ano/config.toml");
    let user = directory.path().join("user.toml");
    std::fs::create_dir(local.parent().unwrap()).unwrap();
    std::fs::write(&user, "").unwrap();
    std::os::unix::fs::symlink("missing.toml", &local).unwrap();
    assert_eq!(
        choose_config_path(directory.path(), Some(user.clone())),
        local
    );
    assert!(AppConfig::load_or_default(&local).is_err());

    std::fs::remove_file(&local).unwrap();
    std::fs::remove_file(&user).unwrap();
    std::os::unix::fs::symlink("missing.toml", &user).unwrap();
    assert_eq!(
        choose_config_path(directory.path(), Some(user.clone())),
        user
    );
    assert!(AppConfig::load_or_default(&user).is_err());
}

#[cfg(unix)]
#[test]
fn dangling_config_parent_links_do_not_silently_fall_back() {
    let directory = tempfile::tempdir().unwrap();
    let local_dir = directory.path().join(".ano");
    let local = local_dir.join("config.toml");
    let user_dir = directory.path().join("user");
    let user = user_dir.join("ano/config.toml");
    std::fs::create_dir_all(user.parent().unwrap()).unwrap();
    std::fs::write(&user, "").unwrap();
    std::os::unix::fs::symlink("missing-directory", &local_dir).unwrap();
    assert_eq!(
        choose_config_path(directory.path(), Some(user.clone())),
        local
    );
    assert!(AppConfig::load_or_default(&local).is_err());

    std::fs::remove_file(&local_dir).unwrap();
    std::fs::remove_dir_all(&user_dir).unwrap();
    std::os::unix::fs::symlink("missing-directory", &user_dir).unwrap();
    assert_eq!(
        choose_config_path(directory.path(), Some(user.clone())),
        user
    );
    assert!(AppConfig::load_or_default(&user).is_err());

    // A valid parent symlink with no config file still permits defaults.
    std::fs::remove_file(&user_dir).unwrap();
    let target = directory.path().join("valid-directory");
    std::fs::create_dir_all(target.join("ano")).unwrap();
    std::os::unix::fs::symlink(&target, &user_dir).unwrap();
    assert!(AppConfig::load_or_default(&user).is_ok());
    std::os::unix::fs::symlink(&target, &local_dir).unwrap();
    assert_eq!(
        choose_config_path(directory.path(), Some(user.clone())),
        user
    );
}

#[cfg(unix)]
#[test]
fn inaccessible_project_config_does_not_silently_fall_back() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let config_dir = directory.path().join(".ano");
    let local = config_dir.join("config.toml");
    let user = directory.path().join("user.toml");
    std::fs::create_dir(&config_dir).unwrap();
    std::fs::write(&local, "").unwrap();
    std::fs::write(&user, "").unwrap();
    std::fs::set_permissions(&config_dir, std::fs::Permissions::from_mode(0o000)).unwrap();
    let inaccessible = std::fs::symlink_metadata(&local).is_err();
    let chosen = choose_config_path(directory.path(), Some(user));
    let result = AppConfig::load_or_default(&chosen);
    // Restore permissions before assertions so tempdir cleanup always works.
    std::fs::set_permissions(&config_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(chosen, local);
    // Elevated processes may still read the file despite the permission bits.
    if inaccessible {
        assert!(result.is_err());
    }
}

#[test]
fn history_keeps_a_queue_left_in_the_former_default_directory() {
    let directory = tempfile::tempdir().unwrap();
    let mut config = AppConfig::parse("[history]\nenabled = true").unwrap();
    config.resolve_paths(directory.path(), None).unwrap();
    assert_eq!(config.history.data_dir, None);

    let legacy = directory.path().join(".ano/history");
    std::fs::create_dir_all(&legacy).unwrap();
    config.resolve_paths(directory.path(), None).unwrap();
    assert_eq!(config.history.data_dir, Some(legacy));

    let mut config = AppConfig::parse("[history]\ndata_dir = 'queue'").unwrap();
    config.resolve_paths(directory.path(), None).unwrap();
    assert_eq!(
        config.history.data_dir,
        Some(directory.path().join("queue"))
    );
}

#[test]
fn moving_project_config_into_ano_keeps_the_legacy_history_queue() {
    let directory = tempfile::tempdir().unwrap();
    let project_config_dir = directory.path().join(".ano");
    let legacy = project_config_dir.join("history");
    std::fs::create_dir_all(&legacy).unwrap();
    let config_path = project_config_dir.join("config.toml");
    std::fs::write(&config_path, "[history]\nenabled = true\n").unwrap();
    let config = AppConfig::load(&config_path).unwrap();
    assert_eq!(
        config.history.data_dir,
        Some(std::fs::canonicalize(&legacy).unwrap())
    );

    // An explicit queue remains authoritative after moving the config.
    std::fs::write(&config_path, "[history]\ndata_dir = 'other-queue'\n").unwrap();
    let config = AppConfig::load(&config_path).unwrap();
    assert_eq!(
        config.history.data_dir,
        Some(
            std::fs::canonicalize(&project_config_dir)
                .unwrap()
                .join("other-queue")
        )
    );

    // An unrelated history directory next to an OS or explicit config is
    // not a project queue.
    let other = directory.path().join("other");
    std::fs::create_dir_all(other.join("history")).unwrap();
    let mut config = AppConfig::default();
    config.resolve_paths(&other, None).unwrap();
    assert_eq!(config.history.data_dir, None);
}

#[test]
fn config_relative_history_queue_takes_precedence_over_migrated_queue() {
    let directory = tempfile::tempdir().unwrap();
    let config_dir = directory.path().join(".ano");
    let old_default = config_dir.join(".ano/history");
    std::fs::create_dir_all(&old_default).unwrap();
    std::fs::create_dir(config_dir.join("history")).unwrap();
    let path = config_dir.join("config.toml");
    std::fs::write(&path, "[history]\nenabled = true\n").unwrap();
    assert_eq!(
        AppConfig::load(path).unwrap().history.data_dir,
        Some(std::fs::canonicalize(old_default).unwrap())
    );
}

#[cfg(unix)]
#[test]
fn moving_config_into_a_symlinked_ano_keeps_the_legacy_history_queue() {
    let project = tempfile::tempdir().unwrap();
    let storage = tempfile::tempdir().unwrap();
    let legacy = storage.path().join("history");
    std::fs::create_dir(&legacy).unwrap();
    std::os::unix::fs::symlink(storage.path(), project.path().join(".ano")).unwrap();
    let old_config = project.path().join("config.toml");
    let new_config = project.path().join(".ano/config.toml");
    std::fs::write(&old_config, "[history]\nenabled = true\n").unwrap();
    let previous = AppConfig::load(&old_config)
        .unwrap()
        .history
        .data_dir
        .unwrap();
    std::fs::rename(&old_config, &new_config).unwrap();
    let config = AppConfig::load(&new_config).unwrap();
    assert_eq!(
        config.history.data_dir,
        Some(std::fs::canonicalize(previous).unwrap())
    );

    std::fs::write(&new_config, "[history]\ndata_dir = 'other-queue'\n").unwrap();
    assert_eq!(
        AppConfig::load(&new_config).unwrap().history.data_dir,
        Some(
            std::fs::canonicalize(storage.path())
                .unwrap()
                .join("other-queue")
        )
    );
}

#[test]
fn resolves_run_workspaces_relative_to_config_file() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    std::fs::write(&path, "[webhook.run]\nworkspace = 'repo'\n[[mcp_servers]]\nlabel = 'local'\ntransport = 'stdio'\ncommand = 'node'\ncwd = 'servers'\n").unwrap();
    let config = AppConfig::load(&path).unwrap();
    let root = std::fs::canonicalize(directory.path()).unwrap();
    assert_eq!(config.webhook.run.workspace, Some(root.join("repo")));
    assert_eq!(config.mcp_servers[0].cwd, Some(root.join("servers")));
}

#[test]
fn server_urls_must_be_absolute_http_urls() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    std::fs::write(
        &path,
        "[[mcp_servers]]\nlabel = 'schemeless'\ntransport = 'streamable_http'\nurl = 'mcp.example/mcp?apiKey=secret'\n[[mcp_servers]]\nlabel = 'misplaced-userinfo'\ntransport = 'streamable_http'\nurl = 'https://user:secret/part@host/mcp'\n[[mcp_servers]]\nlabel = 'ok'\ntransport = 'streamable_http'\nurl = 'https://mcp.example/mcp'\n",
    )
    .unwrap();
    let config = AppConfig::load(&path).unwrap();
    let reason = config.mcp_servers[0].unavailable.as_deref().unwrap();
    assert_eq!(reason, "url must start with http:// or https://");
    assert!(!reason.contains("secret"));
    assert!(config.mcp_servers[1].unavailable.is_some());
    assert_eq!(config.mcp_servers[2].unavailable, None);
}

#[test]
fn expands_home_in_workspace_cwd_and_command() {
    let directory = tempfile::tempdir().unwrap();
    let mut config = AppConfig::parse("[webhook.run]\nworkspace = '~'\n[automation.sources.s]\nkind = 'webhook'\n[[automation.rules]]\nname = 'project'\nrun = { workspace = '~/repo' }\n[[automation.rules]]\nname = 'literal'\nrun = { workspace = '~user/repo' }\n[[mcp_servers]]\nlabel = 'local'\ntransport = 'stdio'\ncommand = '~/bin/server'\ncwd = '~/servers'\n[[mcp_servers]]\nlabel = 'path'\ntransport = 'stdio'\ncommand = 'node'\n").unwrap();
    let home = Path::new("/home/alice");
    config.resolve_paths(directory.path(), Some(home)).unwrap();
    let rule = |index: usize| {
        config.automation.rules[index]
            .run
            .workspace
            .clone()
            .unwrap()
    };
    assert_eq!(config.webhook.run.workspace.as_deref(), Some(home));
    assert_eq!(rule(0), home.join("repo"));
    assert_eq!(rule(1), directory.path().join("~user/repo"));
    assert_eq!(config.mcp_servers[0].cwd, Some(home.join("servers")));
    assert_eq!(
        config.mcp_servers[0].command.as_deref().map(Path::new),
        Some(home.join("bin/server").as_path())
    );
    assert_eq!(config.mcp_servers[1].command.as_deref(), Some("node"));
}

#[test]
fn unknown_home_is_an_error_only_when_needed() {
    assert!(expand_home(Path::new("~/servers"), None).is_err());
    assert_eq!(expand_home(Path::new("servers"), None).unwrap(), None);
}

#[test]
fn rejects_empty_models_and_zero_budgets() {
    for text in [
        "[agent]\nmodel = '  '",
        "[agent]\nmax_output_tokens = 0",
        "[agent]\nmax_total_tokens = 0",
        "[agent]\ncompact_threshold_bytes = 1023",
        "[agent]\ncompact_threshold_bytes = 16777217",
        "[api]\ntimeout_secs = 0",
        "[webhook]\njob_timeout_secs = 0",
        "[webhook.run]\nmodel = ''",
    ] {
        assert!(AppConfig::parse(text).is_err(), "accepted {text}");
    }
}

#[test]
fn rejects_webhook_paths_that_conflict_with_management_routes() {
    for path in [
        "/jobs",
        "/jobs/task/cancel",
        "/healthz",
        "/tasks/{id}",
        "/:id",
        "/tasks?q=1",
    ] {
        let text = format!("[webhook]\npath = '{path}'");
        assert!(AppConfig::parse(&text).is_err(), "accepted {path}");
    }
    assert!(AppConfig::parse("[webhook]\npath = '/hooks/tasks'").is_ok());
}

#[test]
fn disabled_providers_and_models_cannot_be_selected() {
    let config = AppConfig::parse("[agent]\nmodel = 'gpt-main'\n[api]\ndisabled_models = ['gpt-old*']\n[providers.lan]\nenabled = false\nmodel = 'qwen'\n[providers.box]\nallowed_models = ['llama*']\nmodel = 'llama3'").unwrap();
    let error = config
        .select_model(&[request(Some("lan"), None)])
        .unwrap_err();
    assert!(
        error.to_string().contains("ano provider enable lan"),
        "{error}"
    );
    let error = config
        .select_model(&[request(None, Some("gpt-old-1"))])
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("ano model enable gpt-old-1 --provider api"),
        "{error}"
    );
    assert!(config
        .select_model(&[request(Some("box"), Some("qwen"))])
        .is_err());
    assert_eq!(
        config
            .select_model(&[request(Some("box"), None)])
            .unwrap()
            .choice
            .model,
        "llama3"
    );
    assert!(!config.provider_enabled("lan"));
    assert!(config.provider_enabled("api"));
}

#[test]
fn fallbacks_must_name_other_known_providers() {
    assert!(
        AppConfig::parse("[api]\nfallback = ['lan']\n[providers.lan]\nfallback = ['api']").is_ok()
    );
    for text in [
        "[api]\nfallback = ['missing']",
        "[providers.lan]\nfallback = ['lan']",
        "[providers.lan]\ndisabled_models = ['']",
        "[providers.lan]\nallowed_models = ['qwen/*-4b']",
    ] {
        assert!(AppConfig::parse(text).is_err(), "{text}");
    }
}

#[test]
fn provider_changes_keep_the_rest_of_the_file() {
    let text = "# main endpoint\n[providers.api]\nbase_url = 'http://127.0.0.1:1234/v1' # LM Studio\n\n[agent]\nmodel = 'qwen'\n";
    let text_value = |value: &str| Some(SettingValue::Text(value.into()));
    let added = with_provider_changes(
        text,
        "lan",
        true,
        &[
            ("base_url", text_value("http://192.168.1.10:1234/v1")),
            ("fallback", Some(SettingValue::List(vec!["api".into()]))),
        ],
    )
    .unwrap();
    for kept in text.split("\n\n") {
        assert!(added.contains(kept.trim_end()), "{added}");
    }
    assert!(
        added.contains(
            "[providers.lan]\nbase_url = \"http://192.168.1.10:1234/v1\"\nfallback = [\"api\"]"
        ),
        "{added}"
    );
    let config = AppConfig::parse(&added).unwrap();
    assert_eq!(config.providers["lan"].fallback, ["api"]);
    assert!(with_provider_changes(&added, "lan", true, &[]).is_err());
    assert!(with_provider_changes(text, "missing", false, &[]).is_err());

    let changed = with_provider_changes(
        &added,
        "lan",
        false,
        &[
            ("fallback", None),
            ("enabled", Some(SettingValue::Bool(false))),
        ],
    )
    .unwrap();
    let config = AppConfig::parse(&changed).unwrap();
    assert!(config.providers["lan"].fallback.is_empty());
    assert!(!config.provider_enabled("lan"));

    // A provider has no model of its own.
    let default = with_provider_changes(
        text,
        "api",
        false,
        &[("base_url", text_value("http://127.0.0.1:11434/v1"))],
    )
    .unwrap();
    assert!(
        default.contains("base_url = \"http://127.0.0.1:11434/v1\" # LM Studio"),
        "{default}"
    );
    let model =
        with_provider_changes(text, "api", false, &[("model", text_value("llama3"))]).unwrap();
    assert!(AppConfig::parse(&model).is_err(), "{model}");
    let off = [("enabled", Some(SettingValue::Bool(false)))];
    let disabled = with_provider_changes(text, "api", false, &off).unwrap();
    assert!(!AppConfig::parse(&disabled).unwrap().provider_enabled("api"));
    assert!(with_provider_changes(text, "api", true, &[]).is_err());
}

#[test]
fn provider_files_are_created_and_references_block_removal() {
    let directory = tempfile::tempdir().unwrap();
    // The OS config directory may not exist yet.
    let path = directory.path().join("ano/config.toml");
    update_provider(
        &path,
        "lan",
        true,
        &[("base_url", Some(SettingValue::Text("http://lan/v1".into())))],
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
    }
    let config = AppConfig::load(&path).unwrap();
    assert_eq!(
        config.providers["lan"].base_url.as_deref(),
        Some("http://lan/v1")
    );
    // An invalid result is never written.
    assert!(update_provider(
        &path,
        "lan",
        false,
        &[("timeout_secs", Some(SettingValue::Integer(0)))]
    )
    .is_err());
    update_provider(
        &path,
        "api",
        true,
        &[("fallback", Some(SettingValue::List(vec!["lan".into()])))],
    )
    .unwrap();
    let error = remove_provider(&path, "lan").unwrap_err();
    assert!(format!("{error:#}").contains("fallback"), "{error:#}");
    update_provider(&path, "api", false, &[("fallback", None)]).unwrap();
    remove_provider(&path, "lan").unwrap();
    remove_provider(&path, "api").unwrap();
    assert!(AppConfig::load(&path).unwrap().providers.is_empty());
    assert!(remove_provider(&path, "lan").is_err());
}

#[test]
fn the_earlier_default_provider_still_brings_its_model() {
    // Written the earlier way: [agent] names the provider, and the provider
    // its model and reviewer.
    let text = "[agent]\nmodel = 'gpt-main'\nprovider = 'lan'\n[providers.lan]\nmodel = 'qwen'\napproval_model = 'qwen-mini'\n[providers.bare]\n";
    let config = AppConfig::parse(text).unwrap();
    assert_eq!(config.default_provider(), Some("lan"));
    let selection = config.select_model(&[]).unwrap();
    assert_eq!(selection.choice.provider, "lan");
    assert_eq!(selection.choice.model, "qwen");
    assert_eq!(config.agent.roles.approval.as_deref(), Some("qwen-mini"));
    let reviewer = config
        .select_role(&[], &selection.choice, "qwen-mini")
        .unwrap();
    assert_eq!(
        (
            reviewer.choice.provider.as_str(),
            reviewer.choice.model.as_str()
        ),
        ("lan", "qwen-mini")
    );
    // A default provider without a model uses [agent].model.
    let bare = AppConfig::parse(&text.replace("provider = 'lan'", "provider = 'bare'")).unwrap();
    let selection = bare.select_model(&[]).unwrap();
    assert_eq!(selection.choice.provider, "bare");
    assert_eq!(selection.choice.model, "gpt-main");

    assert_eq!(config.provider_names().collect::<Vec<_>>(), ["bare", "lan"]);
    // `api`, which was always there, is there only where the file used it.
    assert!(config.select_model(&[request(Some("api"), None)]).is_err());
    let referenced = AppConfig::parse(&format!("{text}fallback = ['api']")).unwrap();
    assert_eq!(
        referenced.provider_names().collect::<Vec<_>>(),
        ["api", "bare", "lan"]
    );
    assert_eq!(AppConfig::default().provider_names().count(), 0);
}

#[test]
fn renaming_api_moves_its_connection_to_a_named_provider() {
    let text = "[api]\n# the subscription\nauth = 'chatgpt' # subscription\nmodels = ['gpt-5.6-luna']\ntimeout_secs = 30\n\n[agent]\nmodel = 'gpt-5.6-luna'\n\n[providers.lan]\nbase_url = 'http://192.168.1.10:1234/v1'\nfallback = ['api']\n\n[webhook.run]\nprovider = 'api'\n\n[automation.sources.s]\nkind = 'webhook'\n\n[[automation.rules]]\nname = 'review'\nrun = { provider = 'api' }\n";
    let text = super::migrate::settle_text(text).unwrap();
    let renamed = with_provider_renamed(&text, "api", "chatgpt").unwrap();
    let config = AppConfig::parse(&renamed).unwrap();
    assert!(
        renamed.contains("auth = 'chatgpt' # subscription"),
        "{renamed}"
    );
    let chatgpt = &config.providers["chatgpt"];
    assert_eq!(
        chatgpt.auth,
        crate::infrastructure::openai::ApiAuth::Chatgpt
    );
    assert_eq!(chatgpt.models, ["gpt-5.6-luna"]);
    // The model of [agent] stays on the subscription.
    assert_eq!(config.agent.settings.model, "gpt-5.6-luna");
    assert_eq!(config.default_provider(), Some("chatgpt"));
    assert_eq!(config.provider_model("chatgpt"), Some("gpt-5.6-luna"));
    // Nothing stays behind, and every reference follows. What the other
    // provider took from [api] is its own now.
    assert!(!config.providers.contains_key("api"));
    assert_eq!(chatgpt.timeout_secs, Some(30));
    assert_eq!(config.providers["lan"].timeout_secs, Some(30));
    assert_eq!(config.default_provider(), Some("chatgpt"));
    assert_eq!(config.providers["lan"].fallback, ["chatgpt"]);
    assert_eq!(config.webhook.run.provider.as_deref(), Some("chatgpt"));
    assert_eq!(
        config.automation.rules[0].run.provider.as_deref(),
        Some("chatgpt")
    );
    assert!(!config.provider_names().any(|name| name == "api"));

    let again = with_provider_renamed(&renamed, "chatgpt", "subscription").unwrap();
    let config = AppConfig::parse(&again).unwrap();
    assert_eq!(config.default_provider(), Some("subscription"));
    assert_eq!(config.providers["lan"].fallback, ["subscription"]);
    assert!(with_provider_renamed(&again, "subscription", "lan").is_err());
    // `api` is a name like any other.
    assert!(with_provider_renamed(&again, "subscription", "api").is_ok());
    assert!(with_provider_renamed(&again, "missing", "other").is_err());
}

#[test]
fn features_are_enabled_by_default() {
    let config = AppConfig::parse("").unwrap();
    // The raw history piles up where it is kept, so it stays off, and the
    // events kept in it with it.
    assert!(!config.history.enabled);
    assert!(!config.events.enabled);
    let config = AppConfig::parse("[history]\nenabled = true\n").unwrap();
    for (name, enabled) in [
        ("skills", config.skills.enabled),
        ("character", config.character.enabled),
        ("memory", config.memory.enabled),
        ("objectives", config.objectives.enabled),
        ("routines", config.routines.enabled),
        ("feed", config.feed.enabled),
        ("spaces", config.spaces.enabled),
        ("sessions", config.sessions.enabled),
        ("events", config.events.enabled),
        ("agenda", config.agenda.enabled),
    ] {
        assert!(enabled, "[{name}] should be enabled by default");
    }
}

#[test]
fn a_feature_follows_what_it_needs_off_unless_turned_on_itself() {
    let config = AppConfig::parse("[feed]\nenabled = false\n[history]\nenabled = false\n").unwrap();
    assert!(!config.agenda.enabled);
    assert!(!config.events.enabled);
    assert!(config.routines.enabled);

    let error =
        AppConfig::parse("[routines]\nenabled = false\n[agenda]\nenabled = true\n").unwrap_err();
    assert!(format!("{error:#}").contains("[agenda]"));
    let error =
        AppConfig::parse("[history]\nenabled = false\n[events]\nenabled = true\n").unwrap_err();
    assert!(format!("{error:#}").contains("[events]"));
}

/// The keys serde accepts in the table that `prefix` opens, read from the
/// error for an unknown key; `None` when the table takes any key.
fn accepted_keys(prefix: &str) -> Option<std::collections::BTreeSet<String>> {
    let error = format!(
        "{:#}",
        AppConfig::parse(&format!("{prefix}__probe = 1\n")).unwrap_err()
    );
    let expected = error.split("unknown field `__probe`").nth(1)?;
    let expected = expected.lines().next().unwrap_or_default();
    Some(
        expected
            .split('`')
            .skip(1)
            .step_by(2)
            .map(str::to_string)
            .collect(),
    )
}

/// Every key of every table the settings page edits is in the schema, and
/// the schema names no key the config does not take.
#[test]
fn the_settings_schema_names_every_key() {
    use super::schema::{Field, Kind, SCHEMA};
    fn check(fields: &[Field], header: &str, prefix: &str, checked: &mut Vec<String>) {
        if let Some(mut accepted) = accepted_keys(prefix) {
            // The earlier spelling of [providers.api], checked below.
            // And [presets], which the page no longer edits: its entries
            // are read as before, and are models to register in [models].
            if header.is_empty() {
                accepted.remove("api");
                accepted.remove("presets");
            }
            let named: std::collections::BTreeSet<String> =
                fields.iter().map(|field| field.key.to_string()).collect();
            assert_eq!(named, accepted, "the keys of [{header}]");
            checked.push(header.to_string());
        }
        for field in fields {
            let path = if header.is_empty() {
                field.key.to_string()
            } else {
                format!("{header}.{}", field.key)
            };
            match &field.kind {
                Kind::Table { fields } => {
                    check(fields, &path, &format!("{prefix}[{path}]\n"), checked)
                }
                Kind::Named { fields } => {
                    let path = format!("{path}.entry");
                    check(fields, &path, &format!("{prefix}[{path}]\n"), checked)
                }
                Kind::List { fields, title } => {
                    let start = format!("{prefix}[[{path}]]\n");
                    check(fields, &path, &start, checked);
                    // Items of arrays inside need one whose required keys are set.
                    for field in fields.iter() {
                        if let Kind::List { fields: inner, .. } = &field.kind {
                            let inner_path = format!("{path}.{}", field.key);
                            check(
                                inner,
                                &inner_path,
                                &format!("{start}{title} = 'x'\n[[{inner_path}]]\n"),
                                checked,
                            );
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let mut checked = Vec::new();
    check(SCHEMA, "", "", &mut checked);
    // The kinds of automation take keys of their own, so their tables are
    // not checked here; every other table is.
    for table in [
        "",
        "agent",
        "agent.roles",
        "providers.entry",
        "mcp_servers",
        "mcp_servers.tool_catalog",
        "webhook.run.checks.entry",
        "automation.rules",
        "agenda",
    ] {
        assert!(
            checked.iter().any(|name| name == table),
            "[{table}] was not checked: {checked:?}"
        );
    }
}

/// A model of `[models]` is chosen by its name wherever a preset is, and
/// starts with its own reasoning effort.
#[test]
fn models_are_chosen_by_name_with_their_own_effort() {
    let text = "[agent]\nmodel = 'gpt-main'\n[providers.api]\n[providers.lan]\nbase_url = 'http://127.0.0.1:9/v1'\n[models.'qwen/qwen3-4b']\nprovider = 'lan'\nreasoning_effort = 'low'\n[models.'qwen3.8-27b']\nprovider = 'lan'\nreasoning_effort = 'high'\n[models.bare]\n[models.gpt-main]\nprovider = 'api'\nreasoning_effort = 'xhigh'\n[presets.lighter]\nreasoning_effort = 'minimal'\n[presets.other]\nmodel = 'qwen3.8-27b'\n[agent.roles]\nreview = 'qwen3.8-27b'\n";
    let config = AppConfig::parse(text).unwrap();
    let chosen = |requests: &[ModelRequest]| choice(config.select_model(requests).unwrap());
    let preset = ModelRequest::preset;
    let named = |provider: &str, model: &str, effort: &str| {
        (
            provider.to_string(),
            model.to_string(),
            Some(effort.to_string()),
        )
    };
    // The model of [agent] has its own effort.
    assert_eq!(chosen(&[]), named("api", "gpt-main", "xhigh"));
    // By name, as a preset: the provider, the model, and its effort.
    assert_eq!(
        chosen(&[preset("qwen/qwen3-4b")]),
        named("lan", "qwen/qwen3-4b", "low")
    );
    config.check_preset("qwen3.8-27b").unwrap();
    // Reached another way, the model still starts with its effort.
    assert_eq!(
        chosen(&[request(Some("lan"), Some("qwen/qwen3-4b"))]),
        named("lan", "qwen/qwen3-4b", "low")
    );
    assert_eq!(
        chosen(&[request(Some("lan"), Some("qwen3.8-27b"))]),
        named("lan", "qwen3.8-27b", "high")
    );
    assert_eq!(
        chosen(&[preset("other")]),
        named("api", "qwen3.8-27b", "xhigh")
    );
    // An effort a run asks for wins, in the same layer or a later one.
    let asked = ModelRequest {
        preset: Some("qwen3.8-27b".into()),
        reasoning_effort: Some("max".into()),
        ..ModelRequest::default()
    };
    assert_eq!(chosen(&[asked]), named("lan", "qwen3.8-27b", "max"));
    assert_eq!(
        chosen(&[preset("qwen3.8-27b"), preset("lighter")]),
        named("lan", "qwen3.8-27b", "minimal")
    );
    // A preset's effort holds for a model named beside it.
    let beside = ModelRequest {
        preset: Some("lighter".into()),
        provider: Some("lan".into()),
        model: Some("qwen3.8-27b".into()),
        ..ModelRequest::default()
    };
    assert_eq!(chosen(&[beside]), named("lan", "qwen3.8-27b", "minimal"));
    // A model is not a preset to edit.
    let change = [(
        "reasoning_effort",
        Some(super::SettingValue::Text("low".into())),
    )];
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("models.toml");
    std::fs::write(&file, text).unwrap();
    assert!(super::update_preset(&file, "qwen3.8-27b", false, &change).is_err());
    assert!(super::remove_preset(&file, "qwen3.8-27b").is_err());
    super::update_preset(&file, "lighter", false, &change).unwrap();
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        text.replace("'minimal'", "\"low\"")
    );
    // A model that says nothing keeps what was chosen under it.
    assert_eq!(
        chosen(&[preset("qwen3.8-27b"), preset("bare")]),
        named("lan", "bare", "high")
    );

    for text in [
        "[models.default]\nreasoning_effort = 'low'",
        "[models.x]\nprovider = 'missing'",
        "[models.x]\nreasoning_effort = 'hight'",
        "[models.'x*']",
        "[models.x]\nmodel = 'y'",
        "[models.x]\n[presets.x]\nreasoning_effort = 'low'",
        "[agent.roles]\nreview = 'x'",
    ] {
        assert!(AppConfig::parse(text).is_err(), "{text}");
    }
    // A file without [models] chooses as before.
    let plain = AppConfig::parse("[presets.quick]\nmodel = 'x'").unwrap();
    assert!(plain.models.is_empty());

    // The page saves a model under its name, whatever is in it.
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    let read = super::read_settings(&path).unwrap();
    let values = serde_json::json!({"models": {"qwen/qwen3.8-27b": {"reasoning_effort": "high"}}});
    super::save_settings(&path, &read.revision, &values).unwrap();
    let written = std::fs::read_to_string(&path).unwrap();
    let saved = AppConfig::parse(&written).unwrap();
    assert_eq!(
        saved.models["qwen/qwen3.8-27b"].reasoning_effort.as_deref(),
        Some("high"),
        "{written}"
    );
    // Renaming a provider follows into [models].
    let renamed = with_provider_renamed(text, "lan", "desk").unwrap();
    let renamed = AppConfig::parse(&renamed).unwrap();
    assert_eq!(
        renamed.models["qwen3.8-27b"].provider.as_deref(),
        Some("desk")
    );
}

/// `[api]`, the provider that was always there, is read as one like any
/// other, with what the others took from it written into them.
#[test]
fn the_earlier_api_table_becomes_an_ordinary_provider() {
    let config = AppConfig::parse("[api]\nbase_url = 'http://127.0.0.1:1234/v1'\ntimeout_secs = 30\nstream = false\nmodels = ['a']\n[providers.lan]\nbase_url = 'http://192.168.1.10:1234/v1'\n[providers.own]\ntimeout_secs = 5\n[agent]\nmodel = 'main'\n").unwrap();
    let api = config.provider_settings("api").unwrap();
    assert_eq!(api.base_url, "http://127.0.0.1:1234/v1");
    assert_eq!(api.models, ["a"]);
    let lan = config.provider_settings("lan").unwrap();
    assert_eq!((lan.timeout_secs, lan.stream), (30, false));
    let own = config.provider_settings("own").unwrap();
    assert_eq!((own.timeout_secs, own.stream), (5, false));
    // The model of [agent] ran on it, and is registered for it.
    assert_eq!(config.models["main"].provider.as_deref(), Some("api"));
    let selection = config.select_model(&[]).unwrap();
    assert_eq!(selection.choice.provider, "api");
    assert_eq!(selection.choice.model, "main");

    // Spelled as a provider, its settings are its own.
    let config = AppConfig::parse("[providers.api]\ntimeout_secs = 30\n[providers.lan]\n").unwrap();
    assert_eq!(config.provider_settings("api").unwrap().timeout_secs, 30);
    assert_eq!(config.provider_settings("lan").unwrap().timeout_secs, 600);

    // Holding only what the others took, it was no provider.
    let config = AppConfig::parse("[api]\nmax_retries = 7\n[providers.lan]\n").unwrap();
    assert_eq!(config.provider_names().collect::<Vec<_>>(), ["lan"]);
    assert_eq!(config.provider_settings("lan").unwrap().max_retries, 7);
    // Unless something runs on it, or there is no other.
    for text in [
        "[api]\nmax_retries = 7\n[providers.lan]\nfallback = ['api']\n",
        "[api]\nmax_retries = 7\n[providers.lan]\n[models.x]\nprovider = 'api'\n",
        "[api]\nmax_retries = 7\n[providers.lan]\n[webhook.run]\nprovider = 'api'\nmodel = 'x'\n",
        "[api]\nmax_retries = 7\n[providers.lan]\n[agent]\nmodel = 'x'\n",
        "[api]\nmax_retries = 7\n",
    ] {
        let config = AppConfig::parse(text).unwrap();
        assert_eq!(config.providers["api"].max_retries, Some(7), "{text}");
    }

    for text in [
        "[api]\n[providers.api]\n",
        "[providers.api]\nmodel = 'x'",
        "[providers.api]\napproval_model = 'x'",
        "[providers.api]\ntimeout_secs = 0",
    ] {
        assert!(AppConfig::parse(text).is_err(), "{text}");
    }
}

/// A file as it is found in use: `[api]` only shared the timeout, and the
/// provider and the role chose the models.
#[test]
fn a_file_with_only_shared_settings_under_api_keeps_working_without_it() {
    let text = "[api]\ntimeout_secs = 3600\nmax_retries = 1\n[agent]\nmodel = 'gpt-main'\nprovider = 'chatgpt'\n[agent.roles]\nreview = 'luna'\ndefault = 'best'\n[providers.desk]\nbase_url = 'http://127.0.0.1:1/v1'\ndisabled_models = ['x']\n[providers.chatgpt]\nauth = 'chatgpt'\nmodels = ['gpt-main']\nmodel = 'gpt-main'\nenabled = false\n[providers.server]\nbase_url = 'http://127.0.0.1:2/v1'\napi_key_env = 'K'\nwire_api = 'chat_completions'\nmodel = 'small'\n[presets.luna]\nprovider = 'chatgpt'\nmodel = 'gpt-main'\nreasoning_effort = 'max'\n[presets.best]\nprovider = 'server'\nmodel = 'large'\nreasoning_effort = 'high'\n";
    let config = AppConfig::parse(text).unwrap();
    assert_eq!(
        config.provider_names().collect::<Vec<_>>(),
        ["chatgpt", "desk", "server"]
    );
    for name in ["chatgpt", "desk", "server"] {
        let settings = config.provider_settings(name).unwrap();
        assert_eq!((settings.timeout_secs, settings.max_retries), (3600, 1));
    }
    let selection = config.select_model(&[]).unwrap();
    assert_eq!(selection.choice.provider, "server");
    assert_eq!(selection.choice.model, "large");
}

/// `api` was there to be named without being written, and the settings page
/// wrote models that way.
#[test]
fn an_earlier_file_that_only_names_api_gets_it_as_a_provider() {
    for text in [
        "[models.m]\nprovider = 'api'\n[agent]\nmodel = 'm'\n",
        "[agent]\nmodel = 'm'\n[providers.lan]\nfallback = ['api']\n",
        "[agent]\nmodel = 'm'\n[providers.lan]\n[automation]\nrules = [{ name = 'r', on = ['x'], action = 'run', task = 't', run = { provider = 'api', model = 'x' } }]\n",
        "[api]\ntimeout_secs = 5\n[agent]\nmodel = 'm@lan'\n[models.'m@lan']\n[providers.lan]\n[automation]\nrules = [{ name = 'r', run = { provider = 'api', model = 'x' } }]\n",
    ] {
        let config = super::migrate::settle_text(text).unwrap();
        assert!(config.contains("[providers.api]"), "{config}");
        // Once settled, it is a file like any other.
        assert_eq!(super::migrate::settle_text(&config).unwrap(), config);
    }
    // An edit does not bring back a provider it took away.
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    std::fs::write(
        &path,
        "[providers.api]\n[providers.lan]\n[models.m]\nprovider = 'api'\n",
    )
    .unwrap();
    let error = remove_provider(&path, "api").unwrap_err();
    assert!(format!("{error:#}").contains("uses it"), "{error:#}");
}

/// A provider without a model of its own ran that of `[agent]`: a `run` that
/// names it alone still does, also where the rules are written inline.
#[test]
fn an_earlier_run_on_a_provider_without_models_keeps_its_model() {
    let text = "[api]\nbase_url = 'http://a/v1'\n[agent]\nmodel = 'm'\n[providers.lan]\n[providers.far]\nbase_url = 'http://far/v1'\n[models.big]\nprovider = 'far'\n[webhook.run]\nprovider = 'lan'\n[automation]\nrules = [{ name = 'r', run = { provider = 'lan' } }, { name = 'f', run = { provider = 'far' } }]\n";
    let settled = super::migrate::settle_text(text).unwrap();
    let document: toml::Table = settled.parse().unwrap();
    let run = |index: usize| &document["automation"]["rules"][index]["run"];
    assert_eq!(document["webhook"]["run"]["model"].as_str(), Some("m"));
    assert_eq!(run(0)["model"].as_str(), Some("m"));
    assert!(run(1).get("model").is_none());
    // OPENAI_BASE_URL did not reach the providers with a name.
    assert_eq!(
        document["providers"]["lan"]["base_url"].as_str(),
        Some("https://api.openai.com/v1")
    );
}

/// A model named for a run can only mean the one provider; that of `[agent]`
/// may be from before the provider was added.
#[test]
fn a_model_named_for_a_run_uses_the_only_provider() {
    let one = AppConfig::parse("[providers.lan]\n").unwrap();
    let named = one.select_model(&[request(None, Some("q"))]).unwrap();
    assert_eq!(named.choice.provider, "lan");
    assert_eq!(one.provider_or_default(None).unwrap(), "lan");
    let earlier = AppConfig::parse("[agent]\nmodel = 'gpt'\n[providers.lan]\n").unwrap();
    assert!(earlier.select_model(&[]).is_err());
    let two = AppConfig::parse("[providers.lan]\n[providers.far]\n").unwrap();
    assert!(two.select_model(&[request(None, Some("q"))]).is_err());
    // A session of the environment's provider was saved under its old name.
    let saved = crate::ModelChoice {
        provider: "api".into(),
        model: "gpt".into(),
        reasoning_effort: None,
    };
    let environment = AppConfig::default();
    let resumed = environment
        .select_model(&[environment.saved_request(&saved)])
        .unwrap();
    assert_eq!(resumed.choice.provider, super::ENV_PROVIDER);
    assert!(two.select_model(&[two.saved_request(&saved)]).is_err());
}

/// `MODEL@PROVIDER` registers the model on that provider, so the same model
/// can be there once per provider, each with its effort.
#[test]
fn a_model_is_registered_once_per_provider() {
    let text = "[agent]\nmodel = 'gpt-main'\n[providers.api]\n[providers.lan]\nbase_url = 'http://127.0.0.1:9/v1'\n[providers.far]\nbase_url = 'http://127.0.0.1:8/v1'\n[models.'qwen/q3@lan']\nreasoning_effort = 'high'\n[models.'qwen/q3@far']\nreasoning_effort = 'low'\nprovider = 'far'\n[models.'qwen/q3']\nreasoning_effort = 'minimal'\n[agent.roles]\nreview = 'qwen/q3@lan'\n[webhook]\nsecret_env = 'S'\n[webhook.run]\npreset = 'qwen/q3@lan'\n";
    let config = AppConfig::parse(text).unwrap();
    let chosen = |requests: &[ModelRequest]| choice(config.select_model(requests).unwrap());
    let named = |provider: &str, effort: &str| {
        (
            provider.to_string(),
            "qwen/q3".to_string(),
            Some(effort.to_string()),
        )
    };
    assert_eq!(
        chosen(&[ModelRequest::preset("qwen/q3@lan")]),
        named("lan", "high")
    );
    assert_eq!(
        chosen(&[ModelRequest::preset("qwen/q3@far")]),
        named("far", "low")
    );
    // Reached by provider and model, each has its own effort; elsewhere
    // the model's own entry is the one.
    assert_eq!(
        chosen(&[request(Some("far"), Some("qwen/q3"))]),
        named("far", "low")
    );
    assert_eq!(
        chosen(&[request(None, Some("qwen/q3"))]),
        named("api", "minimal")
    );

    // What follows `@` is the provider only when it names one: models have
    // `@` in their own names too. And `provider` agrees with the name.
    let version =
        "[agent]\nmodel = 'm'\n[providers.api]\n[models.'m@20240620']\nprovider = 'api'\n";
    let version = AppConfig::parse(version).unwrap();
    assert_eq!(
        choice(
            version
                .select_model(&[ModelRequest::preset("m@20240620")])
                .unwrap()
        ),
        ("api".to_string(), "m@20240620".to_string(), None)
    );
    let disagree = text.replace("provider = 'far'", "provider = 'lan'");
    assert!(AppConfig::parse(&disagree).is_err());

    // Renaming the provider renames the model, and what chooses it.
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    std::fs::write(&path, text).unwrap();
    super::rename_provider(&path, "lan", "home").unwrap();
    let renamed = AppConfig::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert!(renamed.models.contains_key("qwen/q3@home"));
    assert!(!renamed.models.contains_key("qwen/q3@lan"));
    assert_eq!(renamed.agent.roles.review.as_deref(), Some("qwen/q3@home"));
    assert_eq!(
        renamed.models["qwen/q3@home"].reasoning_effort.as_deref(),
        Some("high")
    );
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("preset = \"qwen/q3@home\""), "{text}");
}

/// The settings page no longer edits `[presets]`; a file that has them is
/// read as before, and a save leaves them as they are.
#[test]
fn presets_of_earlier_files_are_read_and_left_alone() {
    let text = "# mine\n[providers.lan]\nbase_url = 'http://127.0.0.1:9/v1'\n\n# quick ones\n[presets.quick]\nprovider = 'lan' # the LAN\nmodel = 'qwen/qwen3-4b'\nreasoning_effort = 'low'\n\n[agent.roles]\nreview = 'quick'\n";
    let config = AppConfig::parse(text).unwrap();
    let chosen = config
        .select_model(&[ModelRequest::preset("quick")])
        .unwrap();
    assert_eq!(chosen.choice.model, "qwen/qwen3-4b");
    assert!(super::schema::SCHEMA
        .iter()
        .all(|field| field.key != "presets"));

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    std::fs::write(&path, text).unwrap();
    let read = super::read_settings(&path).unwrap();
    let mut values = read.values.clone();
    values["agent"]["model"] = serde_json::json!("gpt-main");
    // A page from before this sends the presets, changed or taken away.
    values["presets"] = serde_json::json!({ "other": { "model": "x" } });
    super::save_settings(&path, &read.revision, &values).unwrap();
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(
        saved.contains("# quick ones\n[presets.quick]\nprovider = 'lan' # the LAN\n"),
        "{saved}"
    );
    assert!(!saved.contains("other"), "{saved}");
    assert_eq!(
        AppConfig::parse(&saved).unwrap().agent.settings.model,
        "gpt-main"
    );

    // Renaming a provider still reaches them.
    super::rename_provider(&path, "lan", "home").unwrap();
    let renamed = std::fs::read_to_string(&path).unwrap();
    assert!(
        renamed.contains("provider = 'home' # the LAN")
            || renamed.contains("provider = \"home\" # the LAN"),
        "{renamed}"
    );
}

/// The settings page chooses the models of the roles, and the provider of a
/// model, by name.
#[test]
fn the_models_of_roles_are_saved_and_removed() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    std::fs::write(
        &path,
        "[providers.lan]\nbase_url = 'http://127.0.0.1:9/v1'\n[models.small]\n",
    )
    .unwrap();
    let save = |roles: serde_json::Value| {
        let read = super::read_settings(&path).unwrap();
        let mut values = read.values.clone();
        values["models"]["small"]["provider"] = "lan".into();
        values["agent"]["roles"] = roles;
        super::save_settings(&path, &read.revision, &values).unwrap();
        AppConfig::load(&path).unwrap()
    };
    let config = save(serde_json::json!({"review": "small", "delegate": "default"}));
    assert_eq!(config.agent.roles.review.as_deref(), Some("small"));
    assert_eq!(config.agent.roles.delegate.as_deref(), Some("default"));
    assert_eq!(config.models["small"].provider.as_deref(), Some("lan"));
    let config = save(serde_json::json!({"delegate": "default"}));
    assert_eq!(config.agent.roles.review, None);
}

/// The page reads the provider under `providers.api` whichever way the
/// file spells it, and a save keeps the file's spelling.
#[test]
fn the_api_provider_is_saved_in_the_spelling_of_the_file() {
    let directory = tempfile::tempdir().unwrap();
    let save = |name: &str, text: Option<&str>, change: &dyn Fn(&mut serde_json::Value)| {
        let path = directory.path().join(name);
        if let Some(text) = text {
            std::fs::write(&path, text).unwrap();
        }
        let read = super::read_settings(&path).unwrap();
        let mut values = read.values.clone();
        change(&mut values);
        super::save_settings(&path, &read.revision, &values).unwrap();
        std::fs::read_to_string(&path).unwrap()
    };
    let set_url = |values: &mut serde_json::Value| {
        values["providers"]["api"]["base_url"] = serde_json::json!("http://127.0.0.1:9/v1");
    };

    // The earlier spelling is written as it is spelled now, with its comments.
    let old = "# mine\n[api]\n# the LAN\nbase_url = \"http://127.0.0.1:1234/v1\" # LM Studio\ntimeout_secs = 30\n\n[providers.lan]\nbase_url = \"http://lan/v1\"\ntimeout_secs = 5\n";
    let path = directory.path().join("old.toml");
    std::fs::write(&path, old).unwrap();
    let read = super::read_settings(&path).unwrap();
    assert_eq!(read.values["providers"]["api"]["timeout_secs"], 30);
    assert!(read.values.get("api").is_none());
    let text = save("old.toml", None, &set_url);
    assert_eq!(
        text,
        old.replace("127.0.0.1:1234", "127.0.0.1:9")
            .replace("[api]", "[providers.api]"),
        "{text}"
    );
    // Removed, the table goes.
    let text = save("old.toml", None, &|values| {
        values["providers"].as_object_mut().unwrap().remove("api");
    });
    assert!(!text.contains("api]"), "{text}");
    assert!(text.contains("[providers.lan]"), "{text}");

    let text = save(
        "new.toml",
        Some("[providers.lan]\nmodel = \"qwen\"\n"),
        &set_url,
    );
    assert!(
        text.contains("[providers.api]\nbase_url = \"http://127.0.0.1:9/v1\""),
        "{text}"
    );
    let text = save("missing.toml", None, &set_url);
    assert!(text.contains("[providers.api]"), "{text}");

    // One added that sets nothing yet is there, as any provider is.
    let text = save("empty.toml", Some("[agent]\nmodel = \"m\"\n"), &|values| {
        values["providers"]["api"] = serde_json::json!({});
    });
    assert_eq!(text, "[agent]\nmodel = \"m\"\n\n[providers.api]\n");

    // A key a provider does not have is not written.
    let path = directory.path().join("new.toml");
    let read = super::read_settings(&path).unwrap();
    let mut values = read.values.clone();
    values["providers"]["api"]["model"] = serde_json::json!("x");
    values["feed"] = serde_json::json!({"enabled": false});
    super::save_settings(&path, &read.revision, &values).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("model ="), "{text}");
}

/// A provider named `api` is added, changed, and renamed as any other.
#[test]
fn a_provider_named_api_is_edited_as_any_other() {
    let url = [(
        "base_url",
        Some(super::SettingValue::Text("http://x/v1".into())),
    )];
    // One that is not there is added, not changed.
    assert!(with_provider_changes("[agent]\nmodel = 'm'\n", "api", false, &url).is_err());
    let new = with_provider_changes("[agent]\nmodel = 'm'\n", "api", true, &url).unwrap();
    assert!(
        new.contains("[providers.api]\nbase_url = \"http://x/v1\""),
        "{new}"
    );
    assert!(with_provider_changes(&new, "api", true, &url).is_err());

    // Renaming it takes everything along; the others keep their own.
    let text = "[providers.api]\nbase_url = 'http://x/v1'\ntimeout_secs = 30\n[providers.far]\n[models.m]\nprovider = 'api'\nreasoning_effort = 'high'\n[agent]\nmodel = 'm'\n";
    for (text, from, to) in [
        (text.to_string(), "api", "lan"),
        (text.replace("api", "lan"), "lan", "api"),
    ] {
        let renamed = with_provider_renamed(&text, from, to).unwrap();
        let config = AppConfig::parse(&renamed).unwrap();
        assert!(!config.providers.contains_key(from), "{renamed}");
        assert_eq!(config.default_provider(), Some(to));
        assert_eq!(config.provider_settings(to).unwrap().timeout_secs, 30);
        assert_eq!(config.provider_settings("far").unwrap().timeout_secs, 600);
        let selection = config.select_model(&[]).unwrap();
        assert_eq!(selection.choice.model, "m");
        assert_eq!(selection.choice.reasoning_effort.as_deref(), Some("high"));
    }
    // Nothing left of it: no empty table.
    let renamed =
        with_provider_renamed("[providers.api]\nbase_url = 'http://x/v1'\n", "api", "lan").unwrap();
    assert!(!renamed.contains("[providers.api]"), "{renamed}");
}

#[test]
fn settings_are_saved_without_touching_the_rest_of_the_file() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    std::fs::write(
        &path,
        "# my settings\n[agent]\nmodel = \"local\" # the LAN model\nmax_tool_rounds = 50\n\n[providers.lan]\nbase_url = \"http://192.168.1.10:1234/v1\"\n\n[[mcp_servers]]\nlabel = \"docs\"\nurl = \"${DOCS_URL}/mcp\"\n",
    )
    .unwrap();
    let read = super::read_settings(&path).unwrap();
    assert!(read.exists);
    // `${VAR}` stays as written.
    assert_eq!(read.values["mcp_servers"][0]["url"], "${DOCS_URL}/mcp");

    let mut values = read.values.clone();
    values["agent"]["model"] = serde_json::json!("other");
    values["agent"]
        .as_object_mut()
        .unwrap()
        .remove("max_tool_rounds");
    values["memory"] = serde_json::json!({"enabled": false});
    values["providers"].as_object_mut().unwrap().insert(
        "cloud".into(),
        serde_json::json!({"base_url": "http://cloud/v1"}),
    );
    values["mcp_servers"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({"label": "local", "transport": "stdio", "command": "node", "env_vars": {"TOKEN": "MY_TOKEN"}}));
    super::save_settings(&path, &read.revision, &values).unwrap();

    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.starts_with("# my settings\n"), "{text}");
    assert!(text.contains("model = \"other\" # the LAN model"), "{text}");
    assert!(!text.contains("max_tool_rounds"), "{text}");
    let config = AppConfig::parse(&text).unwrap();
    assert!(!config.memory.enabled);
    assert_eq!(
        config.providers["cloud"].base_url.as_deref(),
        Some("http://cloud/v1")
    );
    assert_eq!(config.mcp_servers.len(), 2);
    assert_eq!(config.mcp_servers[1].env_vars["TOKEN"], "MY_TOKEN");

    // Removing an entry and an item, and emptying a table.
    let read = super::read_settings(&path).unwrap();
    let mut values = read.values.clone();
    values["providers"].as_object_mut().unwrap().remove("lan");
    values["mcp_servers"].as_array_mut().unwrap().remove(0);
    values.as_object_mut().unwrap().remove("memory");
    super::save_settings(&path, &read.revision, &values).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    let config = AppConfig::parse(&text).unwrap();
    assert!(!config.providers.contains_key("lan"));
    assert_eq!(config.mcp_servers.len(), 1);
    assert_eq!(config.mcp_servers[0].label, "local");
    assert!(!text.contains("[memory]"), "{text}");
}

#[test]
fn settings_are_not_saved_over_a_change_made_elsewhere_or_when_invalid() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("ano/config.toml");
    // A missing file is created.
    let read = super::read_settings(&path).unwrap();
    assert!(!read.exists);
    super::save_settings(
        &path,
        &read.revision,
        &serde_json::json!({"feed": {"enabled": false}}),
    )
    .unwrap();
    assert!(!AppConfig::load(&path).unwrap().feed.enabled);

    let stale = read.revision;
    let error = super::save_settings(&path, &stale, &serde_json::json!({})).unwrap_err();
    assert!(error.downcast_ref::<super::SettingsConflict>().is_some());

    let read = super::read_settings(&path).unwrap();
    let invalid = serde_json::json!({"agent": {"roles": {"review": "missing"}}});
    assert!(super::save_settings(&path, &read.revision, &invalid).is_err());
    let unknown = serde_json::json!({"agent": {"approval_mode": "sometimes"}});
    assert!(super::save_settings(&path, &read.revision, &unknown).is_err());
    assert!(!AppConfig::load(&path).unwrap().feed.enabled);
}

/// The page speaks of the history, not of the program that keeps it, and
/// names where it is kept by default.
#[test]
fn the_settings_page_shows_the_history_in_plain_words() {
    let schema = serde_json::to_value(super::schema::SCHEMA).unwrap();
    let history = schema
        .as_array()
        .unwrap()
        .iter()
        .find(|field| field["key"] == "history")
        .unwrap();
    assert!(!history.to_string().contains("chronotope"), "{history}");
    let mode = &history["fields"][1];
    assert_eq!(mode["key"], "mode");
    assert_eq!(
        (&mode["options"], &mode["option_labels"]),
        (
            &serde_json::json!(["embedded", "server"]),
            &serde_json::json!(["内蔵", "サーバーのみ"])
        )
    );
    assert_eq!(super::schema::defaults()["history"]["mode"], "embedded");
    assert!(AppConfig::default().history.embedded());
}

#[test]
fn built_in_tools_turned_off_are_off_for_every_user_and_run() {
    let config = AppConfig::parse(
        "[tools]\ndisabled = ['web_fetch', 'feed_post']\n[users.alice]\nallowed_tools = ['web_fetch', 'feed_*', 'mcp:web:*']",
    )
    .unwrap();
    for user in ["default", "alice"] {
        let policy = config.policy_for(user, &[]);
        assert!(policy.is_disabled("web_fetch"), "{user}");
        assert!(policy.is_disabled("feed_post"), "{user}");
        assert!(!policy.is_disabled("feed_read"), "{user}");
        assert!(!policy.is_mcp_tool_disabled("web", "web_fetch"), "{user}");
    }
    let profile = config.execution_profile("alice", "webhook", &config.webhook.run, &[]);
    assert!(profile.policy.is_disabled("web_fetch"));
    assert!(AppConfig::parse("[tools]\ndisabled_tools = ['web_fetch']").is_err());
}

#[test]
fn every_setting_with_a_default_is_in_the_schema() {
    use super::schema::{defaults, Field, Kind, SCHEMA};
    fn check(defaults: &serde_json::Value, fields: &[Field], path: &str) {
        for (key, value) in defaults.as_object().unwrap() {
            let field = fields
                .iter()
                .find(|field| field.key == key)
                .unwrap_or_else(|| panic!("{path}.{key} has a default but no field"));
            match &field.kind {
                Kind::Table { fields } => check(value, fields, &format!("{path}.{key}")),
                Kind::Named { fields } | Kind::List { fields, .. } => {
                    check(&value["*"], fields, &format!("{path}.{key}.*"))
                }
                _ => {}
            }
        }
    }
    check(&defaults(), SCHEMA, "");
}

#[test]
fn configs_with_named_environments_say_how_to_move_them() {
    let error = format!(
        "{:#}",
        AppConfig::parse("[environments.coding]\nallow_writes = true").unwrap_err()
    );
    assert!(error.contains("[environments] was removed"), "{error}");
    assert!(error.contains("[webhook.run]"), "{error}");
    let error = format!(
        "{:#}",
        AppConfig::parse("[automation.sources.s]\nkind = 'webhook'\n[[automation.rules]]\nname = 'a'\ntask = 'x'\nenvironment = 'coding'")
            .unwrap_err()
    );
    assert!(
        error.contains("automation.rules[0].environment was removed"),
        "{error}"
    );
}

#[test]
fn a_run_with_nothing_written_may_do_nothing_without_approval() {
    let config = AppConfig::without_features();
    let profile = config.execution_profile("default", "webhook", &config.webhook.run, &[]);
    assert_eq!(profile.context.environment, "webhook");
    assert_eq!(profile.context.workspace, None);
    assert!(!profile.context.allow_writes);
    assert!(!profile.context.allow_exec);
    assert!(profile.context.checks.is_empty());
    assert_eq!(
        profile.approval_mode,
        crate::domain::approval::ApprovalMode::Deny
    );

    let config = AppConfig::parse(
        "[webhook.run]\nworkspace = '/'\nallow_writes = true\napproval_mode = 'auto'\nallowed_tools = ['workspace_*']\n[webhook.run.checks.test]\nprogram = 'cargo'\nargs = ['test']",
    )
    .unwrap();
    let profile = config.execution_profile("default", "webhook", &config.webhook.run, &[]);
    assert!(profile.context.allow_writes && !profile.context.allow_exec);
    assert_eq!(
        profile.approval_mode,
        crate::domain::approval::ApprovalMode::Auto
    );
    assert!(profile.context.checks.contains_key("test"));
    assert!(!profile.policy.is_allowed("echo"));
}

#[test]
fn the_embedded_history_store_resolves_like_the_other_folders() {
    let directory = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut config = AppConfig::parse("[history]\nmode = 'embedded'\nstore_dir = 'store'").unwrap();
    config
        .resolve_paths(directory.path(), Some(home.path()))
        .unwrap();
    assert_eq!(
        config.history.store_dir,
        Some(directory.path().join("store"))
    );
    let mut config =
        AppConfig::parse("[history]\nmode = 'embedded'\nstore_dir = '~/store'").unwrap();
    config
        .resolve_paths(directory.path(), Some(home.path()))
        .unwrap();
    assert_eq!(config.history.store_dir, Some(home.path().join("store")));
}

/// The earlier spellings of the model a run uses are read as they are
/// spelled now, and saving the settings writes them so.
#[test]
fn saving_settings_writes_the_model_choice_as_spelled_now() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    let old = "[agent]\nmodel = 'gpt-main' # main\nprovider = 'lan'\nreasoning_effort = 'low'\n[providers.lan]\nbase_url = 'http://lan/v1'\nmodel = 'qwen'\n";
    std::fs::write(&path, old).unwrap();
    let read = super::read_settings(&path).unwrap();
    assert_eq!(read.values["agent"]["model"], "qwen");
    assert!(read.values["agent"].get("provider").is_none());
    assert!(read.values["providers"]["lan"].get("model").is_none());
    assert_eq!(read.values["models"]["qwen"]["provider"], "lan");
    let before = AppConfig::parse(old).unwrap().select_model(&[]).unwrap();

    super::save_settings(&path, &read.revision, &read.values).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("model = \"qwen\" # main"), "{text}");
    assert!(!text.contains("provider = 'lan'"), "{text}");
    assert!(!text.contains("model = 'qwen'"), "{text}");
    let after = AppConfig::parse(&text).unwrap().select_model(&[]).unwrap();
    assert_eq!(before.choice, after.choice);
    assert_eq!(after.choice.reasoning_effort.as_deref(), Some("low"));
}

/// Nobody has to have the `api` provider, or gets a model they did not
/// choose.
#[test]
fn neither_the_api_provider_nor_a_model_is_there_unless_set() {
    let empty = AppConfig::default();
    assert_eq!(empty.default_provider(), None);
    assert_eq!(empty.provider_names().count(), 0);
    let error = empty.select_model(&[]).unwrap_err();
    assert!(error.to_string().contains("no model is chosen"), "{error}");

    let config = AppConfig::parse(
        "[providers.lan]\nbase_url = 'http://127.0.0.1:9/v1'\n[models.qwen]\nprovider = 'lan'",
    )
    .unwrap();
    assert_eq!(config.provider_names().collect::<Vec<_>>(), ["lan"]);
    assert!(config.select_model(&[]).is_err());
    let chosen = config
        .select_model(&[ModelRequest::preset("qwen")])
        .unwrap();
    assert_eq!(chosen.choice.provider, "lan");

    // The earlier spelling of the provider brings no model either.
    let earlier =
        AppConfig::parse("[agent]\nprovider = 'lan'\nreasoning_effort = 'low'\n[providers.lan]")
            .unwrap();
    assert!(earlier.models.is_empty());
    assert!(earlier.select_model(&[]).is_err());

    // A model that is not registered runs nowhere while there are providers:
    // which of them serves it is not guessed.
    let unregistered =
        AppConfig::parse("[agent]\nmodel = 'gpt'\n[providers.lan]\nbase_url = 'http://lan/v1'")
            .unwrap();
    assert_eq!(unregistered.default_provider(), None);
    let error = unregistered.select_model(&[]).unwrap_err().to_string();
    assert!(error.contains("no provider is chosen"), "{error}");
    let chosen = unregistered
        .select_model(&[request(Some("lan"), Some("qwen"))])
        .unwrap();
    assert_eq!(chosen.choice.provider, "lan");

    // Without a provider, the environment says where models run.
    let none = AppConfig::parse("[agent]\nmodel = 'gpt'").unwrap();
    assert_eq!(none.default_provider(), Some(super::ENV_PROVIDER));
    assert_eq!(none.provider_names().count(), 0);
    assert_eq!(
        none.select_model(&[]).unwrap().choice.provider,
        super::ENV_PROVIDER
    );

    let off = AppConfig::parse(
        "[agent]\nmodel = 'gpt'\n[models.gpt]\nprovider = 'api'\n[providers.api]\nenabled = false",
    )
    .unwrap();
    assert!(!off.provider_enabled("api"));
    let error = off.select_model(&[]).unwrap_err();
    assert!(error.to_string().contains("'api' is disabled"), "{error}");
}

/// A model of one provider is not asked of another that has none registered.
#[test]
fn a_provider_chosen_alone_does_not_get_the_model_of_another() {
    // As the earlier spelling chose `api` without a model of [agent].
    let config = AppConfig::parse("[agent]\nprovider = 'lan'\n[providers.lan]\nmodel = 'qwen'\n[presets.cloud]\nprovider = 'api'\n").unwrap();
    assert_eq!(config.provider_names().collect::<Vec<_>>(), ["api", "lan"]);
    let error = config
        .select_model(&[ModelRequest::preset("cloud")])
        .unwrap_err()
        .to_string();
    assert!(error.contains("choose a model of 'api' as well"), "{error}");
    let chosen = config
        .select_model(&[request(Some("api"), Some("gpt"))])
        .unwrap();
    assert_eq!(chosen.choice.model, "gpt");
}

/// Whatever a provider is called, taking it away never moves what used it
/// to another without a word.
#[test]
fn a_provider_in_use_is_not_taken_away() {
    use super::edit::with_settings;
    for name in ["api", "lan"] {
        for rest in [
            format!("[models.qwen]\nprovider = '{name}'\n[agent]\nmodel = 'qwen'\n"),
            format!("[models.'qwen@{name}']\n[agent]\nmodel = 'qwen@{name}'\n"),
            format!("[presets.p]\nprovider = '{name}'\nmodel = 'm'\n"),
            format!("[webhook.run]\nprovider = '{name}'\nmodel = 'm'\n"),
            format!("[providers.other]\nfallback = ['{name}']\n"),
        ] {
            let text = format!("[providers.{name}]\nbase_url = 'http://x/v1'\n{rest}");
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("config.toml");
            std::fs::write(&path, &text).unwrap();
            assert!(remove_provider(&path, name).is_err(), "{text}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
            let read = super::read_settings(&path).unwrap();
            let mut values = read.values.clone();
            values["providers"].as_object_mut().unwrap().remove(name);
            assert!(
                super::save_settings(&path, &read.revision, &values).is_err(),
                "{text}"
            );
        }
    }
    // The last one leaves no model to the environment's OpenAI.
    let text = "[providers.lan]\n[agent]\nmodel = 'gpt'\n";
    let error = with_settings(text, &serde_json::json!({"agent": {"model": "gpt"}})).unwrap_err();
    assert!(error.to_string().contains("the last provider"), "{error}");
    with_settings(text, &serde_json::json!({})).unwrap();
}

/// The page takes the presets of a provider away with it, and leaves the
/// others as they are written.
#[test]
fn a_provider_goes_with_its_presets() {
    let rest = "[providers.far]\nbase_url = 'http://y/v1'\n# kept\n[presets.other]\nprovider = 'far'\nmodel = 'n'\n";
    let text = format!(
        "[providers.lan]\nbase_url = 'http://x/v1'\n[presets.p]\nprovider = 'lan'\nmodel = 'm'\n{rest}"
    );
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    std::fs::write(&path, &text).unwrap();
    let read = super::read_settings(&path).unwrap();
    let mut values = read.values.clone();
    values["providers"].as_object_mut().unwrap().remove("lan");
    values["presets"].as_object_mut().unwrap().remove("p");
    super::save_settings(&path, &read.revision, &values).unwrap();
    let saved = std::fs::read_to_string(&path).unwrap();
    assert_eq!(saved.trim(), rest.trim());
}

#[test]
fn the_page_adds_turns_off_and_removes_the_api_provider() {
    use super::edit::with_settings;
    let set = |text: &str, values: serde_json::Value| with_settings(text, &values).unwrap();
    let has = |text: &str| {
        AppConfig::parse(text)
            .unwrap()
            .providers
            .contains_key("api")
    };
    let added = set("", serde_json::json!({"providers": {"api": {}}}));
    assert!(has(&added), "{added}");
    for text in [added.as_str(), "[api]\ntimeout_secs = 5\n"] {
        let off = set(
            text,
            serde_json::json!({"providers": {"api": {"enabled": false}}}),
        );
        assert!(
            !AppConfig::parse(&off).unwrap().provider_enabled("api"),
            "{off}"
        );
        let removed = set(text, serde_json::json!({}));
        assert!(!has(&removed), "{removed}");
    }
}
