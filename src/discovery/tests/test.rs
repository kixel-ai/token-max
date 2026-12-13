use super::*;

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
        r#"{"promptCacheTtl":"1h","autoCompactWindow":300000,"enableArtifact":false}"#,
    );
    write(
        w.claude.join("remote-settings.json"),
        r#"{
        "subagentPromptCacheTtl":"5m","crossSessionInbound":"hold","enableArtifact":true,
        "fastMode":false,"cleanupPeriodDays":30,"enabledPlugins":{},"awaySummaryEnabled":true,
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
    }
    for window in [&p.compaction, local.compaction.as_ref().unwrap()] {
        assert!(!window.default.applicable);
        assert_eq!(window.default.value, None);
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
    assert!(p.inbound.as_ref().unwrap().unresolved.is_some());
    assert!(p.bash.as_ref().unwrap().unresolved.is_some());
    assert_eq!(p.retention.as_ref().unwrap().days, None);
    assert!(p.plugins.as_ref().unwrap().managed.is_err());
    for agents in [&p.agents, &p.agents.directories[&cwd]] {
        assert!(agents.unresolved.is_none());
        assert!(agents.effort_unresolved.is_some());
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
        r#"{"env":{"CLAUDE_CODE_USE_VERTEX":"1","MAX_MCP_OUTPUT_TOKENS":"50000"}}"#,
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
}
