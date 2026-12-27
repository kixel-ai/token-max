use super::*;

#[test]
fn native_project_plugins_can_collide_with_claude_mcp_skills() {
    let w = Workspace::new();
    let root = w.home.join("repo");
    let cwd = root.join("nested");
    fs::create_dir_all(root.join(".git")).unwrap();
    write(
        cwd.join(".claude/settings.json"),
        r#"{"enabledPlugins":{"docs@market":true}}"#,
    );
    write(
        cwd.join(".claude/settings.local.json"),
        r#"{"enabledPlugins":{"legacy@market":true}}"#,
    );
    write(
        root.join(".claude/settings.local.json"),
        r#"{"enabledPlugins":{"local@market":true}}"#,
    );
    for defaults in [false, true] {
        let mut o = options(&w);
        if defaults {
            o.pretend_defaults();
        }
        let mut data = discover(&o).unwrap();
        let requests = [request(claude(&data), Some(&cwd))];
        discover_claude_controls(&o, &mut data.profiles, &requests).unwrap();
        let p = claude(&data);
        assert!(
            !p.claude_project_plugins.is_empty(),
            "project plugin map is empty"
        );
        let names = &p.claude_project_plugins[&native_path(&cwd)];
        assert!(names.contains("docs"));
        assert!(names.contains("legacy"));
        #[cfg(unix)]
        assert!(names.contains("local"));
    }
}

#[test]
fn remote_policy_selects_the_source_before_parsing_for_each_profile() {
    let w = Workspace::new();
    let opts = options(&w);
    let managed = w.managed_settings_file();
    let remote = w.claude.join("remote-settings.json");
    write(&managed, "{");
    write(&remote, r#"{"unrelated":true}"#);
    write(
        w.claude.join("settings.json"),
        r#"{"promptCacheTtl":"5m","enableArtifact":false}"#,
    );
    let project = w.home.join("project");
    write(
        project.join(".claude/settings.json"),
        r#"{"promptCacheTtl":"1h"}"#,
    );
    for defaults in [false, true] {
        let mut o = opts.clone();
        if defaults {
            o.pretend_defaults();
        }
        let mut data = discover(&o).unwrap();
        let requests = [request(claude(&data), Some(&project))];
        discover_latest_claude_controls(&o, &mut data.profiles, &requests).unwrap();
        discover_inbound(&o, &mut data.profiles, &requests).unwrap();
        discover_claude_controls(&o, &mut data.profiles, &requests).unwrap();
        crate::subagents::discover(&o, &mut data.profiles, &requests, &[]).unwrap();
        let p = claude(&data);
        if defaults {
            assert!(p.policy_off.is_empty());
            assert_eq!(p.pretended_on.len(), 1);
        } else {
            assert_eq!(p.ttl.main.value, Some(Ttl::FiveMinutes));
            assert_eq!(
                p.idle_directories.as_ref().unwrap()[&canonical(&project)]
                    .ttl
                    .as_ref()
                    .unwrap()
                    .main
                    .value,
                Some(Ttl::OneHour)
            );
        }
    }
    let other = w.home.join("other");
    write(other.join("remote-settings.json"), "{");
    let mut o = opts;
    o.claude_dirs = vec![canonical(&w.claude), canonical(&other)];
    assert!(discover(&o).is_err());
    write(
        &managed,
        r#"{"promptCacheTtl":"1h","idleCompaction":false,"crossSessionInbound":"hold","env":{"CLAUDE_CODE_SUBAGENT_MODEL":"haiku"}}"#,
    );
    let mut data = discover(&o).unwrap();
    discover_inbound(&o, &mut data.profiles, &[]).unwrap();
    crate::subagents::discover(&o, &mut data.profiles, &[], &[]).unwrap();
    for p in &data.profiles {
        let local = p.root == canonical(&other);
        assert_eq!(p.ttl.main.value == Some(Ttl::OneHour), local);
        assert_eq!(p.idle.as_ref().unwrap().value, Some(!local));
        assert_eq!(p.inbound.as_ref().unwrap().value.is_some(), local);
        assert_eq!(p.agents.model.is_some(), local);
    }
}

#[test]
fn remote_policy_leaves_only_the_controls_it_sets_unresolved() {
    let w = Workspace::new();
    let o = options(&w);
    write(
        w.claude.join("settings.json"),
        r#"{"promptCacheTtl":"1h","autoCompactWindow":300000,"enableArtifact":false,"env":{"CLAUDE_CODE_SUBAGENT_EFFORT":"max"}}"#,
    );
    write(
        w.claude.join("remote-settings.json"),
        r#"{
        "subagentPromptCacheTtl":"5m","crossSessionInbound":"hold","enableArtifact":true,
        "fastMode":false,"cleanupPeriodDays":30,"enabledPlugins":{"rust-analyzer-lsp@claude-plugins-official":false},"awaySummaryEnabled":true,
        "env":{"CLAUDE_CODE_AUTO_COMPACT_WINDOW":"200k","CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS":"100000",
        "BASH_DEFAULT_TIMEOUT_MS":"800000","CLAUDE_CODE_SUBAGENT_EFFORT":"high"}
    }"#,
    );
    let project = w.home.join("project");
    write(
        project.join(".claude/settings.json"),
        r#"{"env":{"CLAUDE_CODE_SUBAGENT_MODEL":"haiku"}}"#,
    );
    let mut data = discover(&o).unwrap();
    let main = request(claude(&data), Some(&project));
    let mut sub = main.clone();
    sub.agent = Agent::Subagent;
    let requests = [main, sub];
    discover_inbound(&o, &mut data.profiles, &requests).unwrap();
    discover_claude_controls(&o, &mut data.profiles, &requests).unwrap();
    crate::subagents::discover(&o, &mut data.profiles, &requests, &[]).unwrap();
    let p = claude(&data);
    let cwd = canonical(&project);
    let local = &p.idle_directories.as_ref().unwrap()[&cwd];
    for ttl in [&p.ttl, local.ttl.as_ref().unwrap()] {
        assert_eq!(ttl.main.value, Some(Ttl::OneHour));
        assert_eq!(ttl.subagent.value, None);
        assert!(ttl.subagent.reason.contains("remote-settings.json"));
    }
    for idle in [p.idle.as_ref().unwrap(), local] {
        assert!(!idle.resolved);
        assert_eq!(idle.threshold, None);
        assert_eq!(idle.value, Some(true));
    }
    for window in [&p.compaction, local.compaction.as_ref().unwrap()] {
        assert!(!window.default.applicable);
        assert_eq!(window.default.value, None);
        assert_eq!(window.default.setting, Some(300000));
    }
    for speed in [
        p.speed.as_ref().unwrap(),
        &p.speed_directories.as_ref().unwrap()[&cwd],
    ] {
        assert!(!speed.resolved);
    }
    for background in [&p.background, &p.background_directories[&cwd]] {
        assert!(background[0].value.is_some());
        assert_eq!(background[1].value, None);
    }
    assert!(crate::doctor::outranked(
        p,
        &Control {
            path: vec!["enableArtifact".into()],
            value: ControlValue::Bool(false),
            append: false,
        }
    ));
    assert!(p.inbound.as_ref().unwrap().unresolved.is_some());
    assert!(p.bash.as_ref().unwrap().unresolved.is_some());
    assert_eq!(p.retention.as_ref().unwrap().days, None);
    assert!(p.plugins.as_ref().unwrap().managed.is_err());
    for agents in [&p.agents, &p.agents.directories[&cwd]] {
        assert!(agents.unresolved.is_none());
        assert!(agents.effort_unresolved.is_some());
        assert!(agents.effort.is_none());
    }
    let mut defaults = o;
    defaults.pretend_defaults();
    assert!(
        claude(&discover(&defaults).unwrap())
            .pretended_on
            .is_empty()
    );
}

#[test]
fn remote_policy_does_not_supply_a_price_or_output_cap() {
    let w = Workspace::new();
    w.fixture(w.claude.join("projects/project/main.jsonl"), "claude.jsonl");
    write(w.managed_settings_file(), "{");
    write(
        w.claude.join("settings.json"),
        r#"{"env":{"CLAUDE_CODE_SUBAGENT_MODEL":"sonnet","CLAUDE_CODE_USE_VERTEX":"1","MAX_MCP_OUTPUT_TOKENS":"50000"}}"#,
    );
    write(
        w.claude.join("remote-settings.json"),
        r#"{"env":{"CLAUDE_CODE_USE_BEDROCK":"1","MAX_MCP_OUTPUT_TOKENS":"10000","CLAUDE_CODE_PLUGIN_CACHE_DIR":"cache","CLAUDE_CODE_SUBAGENT_MODEL":"opus"}}"#,
    );
    let scan = crate::reader::scan(&w.scan_options()).unwrap();
    assert!(!scan.requests.is_empty());
    assert!(scan.requests.iter().all(|r| r.provider.is_none()));
    let p = scan
        .profiles
        .iter()
        .find(|p| p.harness == Harness::Claude)
        .unwrap();
    assert!(p.unresolved_settings["MAX_MCP_OUTPUT_TOKENS"].contains("may be stale"));
    assert!(!p.settings.contains_key("MAX_MCP_OUTPUT_TOKENS"));
    assert!(p.plugins.as_ref().unwrap().dir.is_none());
    assert!(p.agents.unresolved.is_some());
    assert!(p.agents.model.is_none());
    assert!(p.catalog().is_none());
    assert!(p.advisor.as_ref().unwrap().unresolved.is_some());
    assert!(p.effort.as_ref().unwrap().unresolved.is_some());
}

#[test]
fn remote_policy_matches_individual_rules_and_skills() {
    let w = Workspace::new();
    write(
        w.claude.join("settings.json"),
        r#"{"permissions":{"deny":["WebSearch","WebFetch"]},"skillOverrides":{"one":"off","two":"off"}}"#,
    );
    write(
        w.claude.join("remote-settings.json"),
        r#"{"permissions":{"deny":["WebSearch","mcp__blocked__*"]},"skillOverrides":{"one":"on"},"enabledPlugins":{"other":true}}"#,
    );
    let mut o = options(&w);
    let data = discover(&o).unwrap();
    let p = claude(&data);
    assert!(p.plugins.as_ref().unwrap().managed.is_ok());
    assert_eq!(p.switched_off.len(), 3);
    o.pretend_defaults();
    let mut data = discover(&o).unwrap();
    let mut main = request(claude(&data), Some(&w.home));
    main.agent = Agent::Main;
    let project = canonical(&w.home);
    write(
        claude(&data).claude_config.as_ref().unwrap(),
        serde_json::json!({"projects":{project:{"disabledMcpServers":["blocked","restored"]}}})
            .to_string()
            .as_str(),
    );
    discover_claude_controls(&o, &mut data.profiles, &[main]).unwrap();
    let restored: Vec<_> = claude(&data)
        .pretended_on
        .iter()
        .map(|(_, k)| crate::defaults::switch_name(k))
        .collect();
    assert_eq!(
        restored,
        ["WebFetch tool", "Skill two", "MCP server restored"]
    );
}

fn t3_claude(w: &Workspace) -> Profile {
    // This fixture has no T3 machine policy, even when the host registry can't be read.
    let mut profiles = Vec::new();
    crate::t3::discover_with_policy(&w.scan_options().discovery, &mut profiles, false).unwrap();
    profiles
        .into_iter()
        .find(|p| p.t3.is_some() && p.harness == Harness::Claude)
        .unwrap()
}

#[test]
fn remote_policy_percentage_keeps_a_t3_window_visible_but_unpriced() {
    let w = Workspace::new();
    write(
        w.home.join(".t3/userdata/settings.json"),
        r#"{"providerInstances":{"claudeAgent":{"driver":"claudeAgent","config":{"autoCompactWindow":"300000"}}}}"#,
    );
    write(
        w.claude.join("remote-settings.json"),
        r#"{"env":{"CLAUDE_AUTOCOMPACT_PCT_OVERRIDE":"50"}}"#,
    );
    let p = t3_claude(&w);
    let window = crate::controls::window_control(&p.compaction, Some("claude-opus-5-5"));
    assert_eq!(window.setting, Some(300000));
    assert_eq!(window.value, None);
    assert!(!window.applicable);
    assert!(window.comparison_unknown.is_some());

    write(
        w.claude.join("remote-settings.json"),
        r#"{"env":{"DISABLE_TELEMETRY":"1"}}"#,
    );
    let p = t3_claude(&w);
    let window = crate::controls::window_control(&p.compaction, Some("claude-opus-5-5"));
    assert_eq!(window.value, Some(300000));
    assert_eq!(window.comparison_unknown, None);
}

#[test]
fn cached_rollout_blocks_t3_idle_only_until_the_trigger_is_known() {
    use crate::model::{EventKind, Scan};
    let w = Workspace::new();
    write(w.home.join(".t3/userdata/settings.json"), "{}");
    write(
        w.claude.join("remote-settings.json"),
        r#"{"env":{"DISABLE_TELEMETRY":"1"}}"#,
    );
    let p = t3_claude(&w);
    let mut r = request(&p, None);
    r.version = Some("2.1.334".into());
    r.client = Some("t3-code".into());
    // Only sessions started after the instance settings changed can establish the trigger.
    r.time = 4_102_444_800_000; // 2100-01-01
    r.end_time = r.time;
    let mut event =
        crate::test_support::make_event("auto", &r.session, r.time + 1, EventKind::Compaction);
    event.profiles = r.profiles.clone();
    event.version = r.version.clone();
    event.model = r.model.clone();
    event.trigger = Some("auto".into());
    event.pre_tokens = Some(367_000);
    let mut scan = Scan {
        profiles: vec![p],
        requests: vec![r],
        ..Default::default()
    };
    let window = |scan: &mut Scan| {
        crate::controls::tune_windows(scan);
        let p = &scan.profiles[0];
        let model = Some("claude-opus-5-5");
        // Explicit candidates in the compaction check remain measurable.
        assert_eq!(
            crate::controls::window_control(&p.compaction, model).comparison_unknown,
            None
        );
        crate::idle::Scopes::new(&crate::rows::Group::one(p)).window(None, model)
    };
    let unresolved = window(&mut scan);
    assert_eq!(unresolved.value, None);
    assert!(
        unresolved
            .comparison_unknown
            .as_deref()
            .unwrap()
            .contains("remote-settings.json")
    );
    let version = scan.requests[0].version.take();
    let unversioned = window(&mut scan);
    assert_eq!(unversioned.value, None);
    assert_eq!(unversioned.comparison_unknown, None);
    scan.requests[0].version = version;
    scan.events.push(event);
    let observed = window(&mut scan);
    assert_eq!(observed.value, Some(367_000));
    assert_eq!(observed.comparison_unknown, None);
}
