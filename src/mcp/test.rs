use super::*;
use crate::model::ControlValue;
use crate::test_support::{Workspace, make_profile};

fn write(path: impl AsRef<Path>, text: &str) {
    let path = path.as_ref();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn deny(server: &str) -> Control {
    Control {
        path: vec!["permissions".into(), "deny".into()],
        value: ControlValue::Text(format!("mcp__{server}")),
        append: true,
    }
}

fn claude(w: &Workspace) -> Profile {
    let root = w.claude.to_string_lossy().into_owned();
    let mut p = make_profile("claude", &root);
    p.claude_config = Some(w.home.join(".claude.json").to_string_lossy().into_owned());
    p
}

#[test]
fn a_claude_server_is_found_in_each_scope_its_state_file_and_projects_declare() {
    let w = Workspace::new();
    let project = w.home.join("project");
    let project = project.to_string_lossy();
    write(
        w.home.join(".claude.json"),
        &serde_json::json!({
            "mcpServers": { "docs.v2": {}, "other": {} },
            "projects": { project.as_ref(): { "mcpServers": { "docs.v2": {} } } },
        })
        .to_string(),
    );
    write(
        format!("{project}/.mcp.json"),
        r#"{"mcpServers": {"docs.v2": {}}}"#,
    );
    let p = claude(&w);
    let file = p.claude_config.clone().unwrap();
    let found = definitions("docs_v2", &deny("docs_v2"), &[&p], &[&p]);
    let entry = |path: &[&str]| {
        Definition::Entry(Entry {
            server: "docs.v2".into(),
            file: file.clone(),
            harness: Harness::Claude,
            path: path.iter().map(|s| s.to_string()).collect(),
        })
    };
    assert_eq!(found.len(), 3, "{found:?}");
    assert_eq!(found[0], entry(&["mcpServers", "docs.v2"]));
    assert_eq!(
        found[1],
        entry(&["projects", &project, "mcpServers", "docs.v2"])
    );
    // A project's .mcp.json is denied by the key it declares, which its tools spell
    // as `docs_v2`.
    let Definition::Deny(shared) = &found[2] else {
        panic!("{found:?}")
    };
    assert_eq!(shared.name, "docs.v2");
    assert_eq!(shared.since, PROJECT);
    assert_eq!(
        shared.step,
        format!(
            "remove it from {}",
            Path::new(project.as_ref()).join(".mcp.json").display()
        )
    );
    let Definition::Entry(local) = &found[1] else {
        unreachable!()
    };
    assert_eq!(
        local.text(),
        format!("mcpServers.docs.v2 of project {project}")
    );
}

#[test]
fn a_server_token_max_cannot_remove_is_denied_by_the_name_it_can_spell() {
    let w = Workspace::new();
    write(
        w.home.join(".claude.json"),
        &serde_json::json!({
            "claudeAiMcpEverConnected": [
                "claude.ai Google Drive", "claude.ai Slack (2)", "claude.ai A.B", "claude.ai A B",
            ],
        })
        .to_string(),
    );
    let p = claude(&w);
    let one = |server: &str| match definitions(server, &deny(server), &[&p], &[&p]).as_slice() {
        [one] => one.clone(),
        all => panic!("{server}: {all:?}"),
    };
    let denied = |server: &str| match one(server) {
        Definition::Deny(d) => (d.name, d.since),
        other => panic!("{server}: {other:?}"),
    };
    let by_hand = |server: &str| match one(server) {
        Definition::Manual { reason, .. } => reason,
        other => panic!("{server}: {other:?}"),
    };
    // A connector by the display name its tools came from, the suffix's `__` collapsed.
    assert_eq!(
        denied("claude_ai_Google_Drive"),
        ("claude.ai Google Drive".into(), CONNECTOR)
    );
    assert_eq!(
        denied("claude_ai_Slack_2"),
        ("claude.ai Slack (2)".into(), CONNECTOR)
    );
    assert!(by_hand("claude_ai_Gmail").ends_with("whose name no state file records"));
    assert!(by_hand("claude_ai_A_B").contains("more than one of its recorded names"));
    // A plugin's server only when the prefix splits into its two names one way.
    assert_eq!(
        denied("plugin_github_github"),
        ("plugin:github:github".into(), PLUGIN)
    );
    assert_eq!(
        denied("plugin_my-tools_my-docs"),
        ("plugin:my-tools:my-docs".into(), PLUGIN)
    );
    // Each profile, or launcher with its own plugins directory, installs its own plugins,
    // so the step says how to start each Claude Code the change covers.
    let step = |profiles: &[&Profile]| match definitions(
        "plugin_github_github",
        &deny("plugin_github_github"),
        profiles,
        profiles,
    )
    .as_slice()
    {
        [Definition::Deny(d)] => d.step.clone(),
        all => panic!("{all:?}"),
    };
    // A report that read no plugins names the profile alone.
    assert_eq!(
        step(&[&p]),
        format!(
            "uninstall or disable the plugin that provides it with /plugin in Claude Code for {}, started the way it usually is",
            p.root
        )
    );
    let plugins = |named: bool, cache_dir: Option<&str>| crate::lsp::Plugins {
        dir: Some("/synthetic/plugins".into()),
        cache_dir: cache_dir.map(String::from),
        named,
        denied: None,
        home: w.home.to_string_lossy().into_owned(),
        user: Ok(Map::new()),
        managed: Ok(Map::new()),
    };
    let mut native = p.clone();
    native.plugins = Some(plugins(false, None));
    // A launcher sharing the root with a plugins directory of its own.
    let mut t3 = crate::test_support::make_t3_profile("claudeAgent", &p.root);
    t3.claude_config = p.claude_config.clone();
    // A report that read no plugins still tells the native and T3 launchers apart.
    assert_eq!(
        step(&[&p, &t3]),
        format!(
            "uninstall or disable the plugin that provides it with /plugin in Claude Code for {0}, started the way it usually is, and again in the Claude Code T3 instance claudeAgent starts for {0}, started the way it usually is",
            p.root
        )
    );
    // A relative cache depends on where Claude Code starts, so it is not named.
    t3.plugins = Some(plugins(true, Some("./plugins")));
    assert!(
        step(&[&t3]).ends_with(&format!("for {}, started the way it usually is", p.root)),
        "{}",
        step(&[&t3])
    );
    let cache = w.home.join("t3-plugins").to_string_lossy().into_owned();
    t3.plugins = Some(plugins(true, Some(&cache)));
    assert_eq!(
        step(&[&native, &t3, &native]),
        format!(
            "uninstall or disable the plugin that provides it with /plugin in Claude Code with CLAUDE_CONFIG_DIR and CLAUDE_CODE_PLUGIN_CACHE_DIR unset, and again in the Claude Code T3 instance claudeAgent starts with CLAUDE_CONFIG_DIR set to {} and CLAUDE_CODE_PLUGIN_CACHE_DIR set to {}",
            p.root, cache
        )
    );
    // Only the launchers that carried the server are named, though every profile on the
    // line still decides the rest.
    let carried = match definitions(
        "plugin_github_github",
        &deny("plugin_github_github"),
        &[&native, &t3],
        &[&t3],
    )
    .as_slice()
    {
        [Definition::Deny(d)] => d.step.clone(),
        all => panic!("{all:?}"),
    };
    assert_eq!(
        carried,
        format!(
            "uninstall or disable the plugin that provides it with /plugin in the Claude Code T3 instance claudeAgent starts with CLAUDE_CONFIG_DIR set to {} and CLAUDE_CODE_PLUGIN_CACHE_DIR set to {}",
            p.root, cache
        )
    );
    for server in ["plugin_a_b_c", "plugin_github", "plugin__x"] {
        assert!(
            by_hand(server).ends_with("does not spell its name"),
            "{server}"
        );
    }
    // A declared key that spells a plugin's or connector's prefix leaves both by hand.
    let project = w.home.join("project");
    let project = project.to_string_lossy();
    write(
        format!("{project}/.mcp.json"),
        r#"{"mcpServers": {"plugin_github_github": {}, "claude_ai_Slack_2": {}}}"#,
    );
    let mut state: Value =
        serde_json::from_str(&fs::read_to_string(w.home.join(".claude.json")).unwrap())
            .unwrap();
    state["projects"] = serde_json::json!({ project.as_ref(): {} });
    write(w.home.join(".claude.json"), &state.to_string());
    for server in ["plugin_github_github", "claude_ai_Slack_2"] {
        let found = definitions(server, &deny(server), &[&p], &[&p]);
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(
            found.iter().all(|d| matches!(
                d, Definition::Manual { reason, .. } if reason.ends_with("the same prefix")
            )),
            "{found:?}"
        );
    }
    assert_eq!(tool_name("docs\u{1F600}"), "docs__");
    assert_eq!(tool_name("claude.ai _A \u{1F600}_"), "claude_ai_A");
    // One found in no file only when its prefix is its name unchanged.
    assert_eq!(denied("docs-v2"), ("docs-v2".into(), ELSEWHERE));
    assert!(by_hand("my_docs").ends_with("does not spell its name"));
}

#[test]
fn a_codex_server_is_its_table_and_codex_apps_have_none() {
    let w = Workspace::new();
    let root = w.codex.to_string_lossy().into_owned();
    let mut p = make_profile("codex", &root);
    p.harness = Harness::Codex;
    p.settings_file = format!("{root}/config.toml");
    let off = |path: &[&str]| Control {
        path: path.iter().map(|s| s.to_string()).collect(),
        value: ControlValue::Bool(false),
        append: false,
    };
    // A table the user's file no longer declares is not offered: removing its path
    // would only undo the turn-off edit that creates it.
    write(&p.settings_file, "model = \"m\"\n");
    let control = off(&["mcp_servers", "my.docs", "enabled"]);
    let found = definitions("my_docs", &control, &[&p], &[&p]);
    let [Definition::Manual { reason, .. }] = found.as_slice() else {
        panic!("{found:?}")
    };
    assert!(
        reason.ends_with(r#"does not declare [mcp_servers.my.docs]"#),
        "{reason}"
    );
    write(
        &p.settings_file,
        "[mcp_servers.\"my.docs\"]\ncommand = \"x\"\n",
    );
    let found = definitions(
        "my_docs",
        &off(&["mcp_servers", "my.docs", "enabled"]),
        &[&p],
        &[&p],
    );
    let [Definition::Entry(entry)] = found.as_slice() else {
        panic!("{found:?}")
    };
    assert_eq!(entry.path, ["mcp_servers", "my.docs"]);
    assert_eq!(entry.text(), r#"[mcp_servers."my.docs"]"#);
    assert!(definitions("codex_apps", &off(&["features", "apps"]), &[&p], &[&p]).is_empty());

    // A project or named profile that configures it too may rely on the user's table.
    let project = w.home.join("project/.codex/config.toml");
    write(&project, "[mcp_servers.\"my.docs\"]\nenabled = true\n");
    p.outranking_files = vec![project.to_string_lossy().into_owned()];
    write(
        &p.settings_file,
        "[mcp_servers.\"my.docs\"]\nenabled = false\n",
    );
    let control = off(&["mcp_servers", "my.docs", "enabled"]);
    let found = definitions("my_docs", &control, &[&p], &[&p]);
    let [Definition::Manual { reason, .. }] = found.as_slice() else {
        panic!("{found:?}")
    };
    assert!(reason.starts_with(&p.outranking_files[0]), "{reason}");
    assert!(turned_off(&[p.clone()]).is_empty());
    // So does another profile on the line that shares the file.
    let mut other = p.clone();
    p.outranking_files.clear();
    assert!(matches!(
        definitions("my_docs", &control, &[&p, &other], &[&p, &other]).as_slice(),
        [Definition::Manual { .. }]
    ));
    assert!(turned_off(&[p.clone(), other.clone()]).is_empty());
    other.outranking_files.clear();
    assert!(matches!(
        definitions("my_docs", &control, &[&p, &other], &[&p, &other]).as_slice(),
        [Definition::Entry(_)]
    ));
    assert_eq!(turned_off(&[p.clone(), other.clone()]).len(), 1);
    // The system config declares it below the user's file: removing the user's table
    // would start it again.
    let system = w.home.join("etc/codex/config.toml");
    write(&system, "[mcp_servers.\"my.docs\"]\ncommand = \"x\"\n");
    p.codex_system_config = Some(system.to_string_lossy().into_owned());
    assert!(matches!(
        definitions("my_docs", &control, &[&p], &[&p]).as_slice(),
        [Definition::Manual { .. }]
    ));
    assert!(turned_off(&[p.clone()]).is_empty());
    p.codex_system_config = None;
    write(
        &p.settings_file,
        "[mcp_servers.\"my.docs\"]\nenabled = false\n[profiles.work.mcp_servers.\"my.docs\"]\nenabled = true\n",
    );
    assert!(matches!(
        definitions("my_docs", &control, &[&p], &[&p]).as_slice(),
        [Definition::Manual { .. }]
    ));
    assert!(turned_off(&[p]).is_empty());
}

#[test]
fn an_opencode_server_needs_nothing_past_its_switch() {
    let w = Workspace::new();
    let root = w
        .home
        .join(".config/opencode")
        .to_string_lossy()
        .into_owned();
    let mut p = make_profile("opencode", &root);
    p.harness = Harness::OpenCode;
    p.settings_file = format!("{root}/opencode.json");
    write(&p.settings_file, r#"{"mcp": {"docs": {"type": "local"}}}"#);
    let control = Control {
        path: vec!["mcp".into(), "docs".into(), "enabled".into()],
        value: ControlValue::Bool(false),
        append: false,
    };
    // Not a deniedMcpServers entry, which only Claude Code reads, in opencode.json.
    assert_eq!(definitions("docs", &control, &[&p], &[&p]), vec![]);
}

#[test]
fn turned_off_servers_are_those_denied_disabled_in_their_project_or_not_enabled() {
    let w = Workspace::new();
    let project = w.home.join("project").to_string_lossy().into_owned();
    write(
        w.home.join(".claude.json"),
        &serde_json::json!({
            "mcpServers": { "denied": {}, "wildcard": {}, "on": {}, "one-tool": {} },
            "projects": { &project: {
                "mcpServers": { "local": {}, "kept": {} },
                "disabledMcpServers": ["local", "on"],
            } },
        })
        .to_string(),
    );
    write(
        w.claude.join("settings.json"),
        r#"{"permissions": {"deny": ["mcp__denied", "mcp__wildcard__*", "mcp__one-tool__read"]}}"#,
    );
    let mut codex = make_profile("codex", &w.codex.to_string_lossy());
    codex.harness = Harness::Codex;
    codex.settings_file = w.codex.join("config.toml").to_string_lossy().into_owned();
    write(
        &codex.settings_file,
        "[mcp_servers.off]\nenabled = false\n[mcp_servers.live]\ncommand = \"x\"\n",
    );
    let found = turned_off(&[claude(&w), claude(&w), codex]);
    let names: Vec<String> = found
        .iter()
        .map(|d| match d {
            Definition::Entry(e) => e.text(),
            Definition::Manual { step, .. } => step.clone(),
            Definition::Deny(d) => d.name.clone(),
        })
        .collect();
    assert_eq!(
        names,
        [
            "mcpServers.denied".to_string(),
            "mcpServers.wildcard".into(),
            format!("mcpServers.local of project {project}"),
            "[mcp_servers.off]".into(),
        ]
    );
}

#[cfg(unix)]
#[test]
fn the_lock_is_released_by_its_holder_and_a_held_or_stale_one_is_left_alone() {
    let w = Workspace::new();
    let file = w.home.join(".claude.json");
    let lock = Lock::take(&file, WAIT).unwrap();
    let dir = w.home.join(".claude.json.lock");
    assert!(dir.is_dir());
    drop(lock);
    assert!(!dir.exists());
    // Another holder's lock, fresh or stale, is never removed here.
    fs::create_dir(&dir).unwrap();
    let held = Lock::take(&file, Duration::ZERO).err().unwrap().to_string();
    assert!(
        held.ends_with("was held by Claude Code for over 0 seconds"),
        "{held}"
    );
    let old = SystemTime::now() - Duration::from_secs(60);
    fs::File::open(&dir).unwrap().set_modified(old).unwrap();
    let stale = Lock::take(&file, Duration::ZERO).err().unwrap().to_string();
    assert!(
        stale.contains("remove it if no Claude Code is running"),
        "{stale}"
    );
    assert!(dir.is_dir());
    fs::remove_dir(&dir).unwrap();
    // A lock another holder replaced is no longer held, and is left to that holder.
    let lock = Lock::take(&file, WAIT).unwrap();
    assert!(lock.held());
    fs::File::open(&dir).unwrap().set_modified(old).unwrap();
    assert!(!lock.held());
    drop(lock);
    assert!(dir.is_dir());
}
