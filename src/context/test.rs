use super::tests::{component, costs, costs_of, exposure, request, row, skill_use};
use super::*;
use crate::report::tests::context_piece;
use crate::test_support::make_profile;

/// An OpenCode profile holding `resets`, each a project file's switch in a directory.
fn holder(id: &str, resets: &[(&str, &str)]) -> Profile {
    let mut p = make_profile(id, "/synthetic/opencode");
    p.harness = Harness::OpenCode;
    p.project_resets = resets
        .iter()
        .map(|(directory, file)| ProjectReset {
            directory: directory.to_string(),
            file: crate::owner::FileOwner {
                path: file.to_string(),
            },
            control: crate::opencode::server_off(&crate::opencode::Server {
                name: "docs".into(),
                enabled: false,
                path: vec!["mcp".into(), "servers".into(), "docs".into()],
            }),
        })
        .collect();
    p
}

/// The `docs` server's line among `profiles`.
fn docs(profiles: &[&str]) -> ContextCost {
    let mut c = context_piece(ContextKind::McpServer, "docs", None, Some(1.0), Some(0));
    c.harness = Harness::OpenCode;
    c.profiles = profiles.iter().map(|p| p.to_string()).collect();
    c
}

/// The file `c`'s line names and the directories it reaches, when its requests ran in
/// `directories`.
fn file(
    c: &ContextCost,
    directories: &[Option<&str>],
    profiles: &[Profile],
) -> Option<(String, Vec<String>)> {
    let directories = directories.iter().map(|d| d.map(Text::from)).collect();
    project_reset(c, &directories, profiles).map(|(r, reached)| {
        (
            r.file.path.clone(),
            reached.into_iter().map(str::to_string).collect(),
        )
    })
}

#[test]
fn a_project_reset_names_a_line_only_when_every_request_ran_under_its_file() {
    let a = || Some(("/a/opencode.json".to_string(), vec!["/a".to_string()]));
    // The native profile ran under `/a`, which turns `docs` off, and in `/b`, which doesn't.
    let profiles = [
        holder("native", &[("/a", "/a/opencode.json")]),
        holder("t3", &[]),
    ];
    assert_eq!(file(&docs(&["native"]), &[Some("/a")], &profiles), a());
    // A request from `/b` carried it, which `/a`'s file never reached.
    assert_eq!(
        file(&docs(&["native"]), &[Some("/a"), Some("/b")], &profiles),
        None
    );
    assert_eq!(file(&docs(&["native"]), &[Some("/b")], &profiles), None);
    assert_eq!(file(&docs(&["native"]), &[None], &profiles), None);
    // A line the T3 instance shares still reaches only `/a`'s sessions when they carried it.
    assert_eq!(
        file(&docs(&["native", "t3"]), &[Some("/a")], &profiles),
        a()
    );
    // Two files that each reach every request: the line can name only one.
    let two = [holder(
        "native",
        &[
            ("/a", "/a/opencode.json"),
            ("/a", "/a/.opencode/opencode.json"),
        ],
    )];
    assert_eq!(file(&docs(&["native"]), &[Some("/a")], &two), None);
    // Another feature, or another harness, is not the reset's.
    let mut other = docs(&["native"]);
    other.name = "search".into();
    assert_eq!(file(&other, &[Some("/a")], &profiles), None);
    let mut claude = docs(&["native"]);
    claude.harness = Harness::Claude;
    assert_eq!(file(&claude, &[Some("/a")], &profiles), None);
}

#[test]
fn managed_policy_keeps_a_project_reset_off_under_defaults() {
    let mut profile = holder("native", &[("/repo", "/repo/opencode.json")]);
    let control = crate::opencode::server_off(&crate::opencode::Server {
        name: "docs".into(),
        enabled: true,
        path: vec!["mcp".into(), "servers".into(), "docs".into()],
    });
    profile
        .policy_off
        .push(("/etc/opencode/opencode.json".into(), control.clone()));
    let mut cost = docs(&["native"]);
    cost.control = Some(control);
    cost.setting_file = Some(crate::owner::FileOwner {
        path: "/repo/opencode.json".into(),
    });
    assert_eq!(default_state(&cost, &[profile]), Some(false));
}

#[test]
fn synced_skills_never_credit_a_server_named_anthropic_skills() {
    let scan = ExposureScan {
        components: vec![
            component(
                "pdf",
                Category::SkillListing,
                "anthropic-skills:pdf",
                50,
                &[],
            ),
            component("listing", Category::SkillListing, "skills", 100, &["pdf"]),
            component(
                "server",
                Category::McpSchema,
                "mcp__anthropic-skills__read",
                100,
                &[],
            ),
        ],
        requests: vec![exposure("r", &["server", "listing"], 1, 200)],
        invocations: vec![skill_use(
            InvocationKind::SkillCall,
            "anthropic-skills:pdf",
            2,
        )],
        ..ExposureScan::default()
    };
    let rows = costs(&scan, &[request("r", 1, 0, 0, 200)], 1.0);
    let synced = row(&rows, SYNCED_SKILLS);
    assert_eq!(
        (synced.mcp_server.as_deref(), synced.calls),
        (None, Some(1))
    );
    let server = row(&rows, "anthropic-skills");
    assert_eq!(
        (server.calls, server.last_used, server.verdict),
        (Some(0), None, Some(Verdict::Off))
    );
}

fn docs_listing() -> ExposureScan {
    ExposureScan {
        components: vec![
            component("deploy", Category::SkillListing, "docs:deploy", 50, &[]),
            component(
                "listing",
                Category::SkillListing,
                "skills",
                100,
                &["deploy"],
            ),
            component("server", Category::McpSchema, "mcp__docs__read", 100, &[]),
        ],
        ..ExposureScan::default()
    }
}

#[test]
fn recognizing_a_claude_server_does_not_rewrite_a_cached_listing() {
    let mut scan = docs_listing();
    scan.components.push(component(
        "instructions",
        Category::PluginInstructions,
        "docs",
        100,
        &[],
    ));
    scan.requests = vec![
        exposure("first", &["listing"], 0, 100),
        exposure("next", &["listing", "instructions"], 0, 200),
    ];
    // One token per character. The 100 carried tokens are reads and only the
    // new instructions are 1h writes. Both skill rows refer to the same bytes.
    let rows = costs(
        &scan,
        &[
            request("first", 1, 0, 100, 0),
            request("next", 2, 100, 100, 0),
        ],
        1.0,
    );
    let skill = rows
        .iter()
        .find(|c| c.mcp_server.as_deref() == Some("docs"))
        .unwrap();
    assert_eq!(skill.cost_usd, Usd::from_f64(50.0 * 0.2e-6));
}

#[test]
fn claude_plugin_and_server_sharing_a_namespace_leave_the_skill_unresolved() {
    let w = crate::test_support::Workspace::new();
    std::fs::write(
        w.claude.join("settings.json"),
        r#"{"enabledPlugins":{"docs@market":true}}"#,
    )
    .unwrap();
    let root = w.claude.to_string_lossy().to_string();
    for defaults in [false, true] {
        let mut options = w.scan_options().discovery;
        options.defaults = defaults;
        let p = crate::discovery::profile(
            &options,
            Harness::Claude,
            root.clone(),
            root.clone(),
            "plugin",
        )
        .unwrap();
        let mut scan = docs_listing();
        scan.components.extend([
            component(
                "plugin-server",
                Category::McpSchema,
                "mcp__plugin_docs_local__read",
                100,
                &[],
            ),
            component(
                "plugin-skill",
                Category::SkillListing,
                "plugin_docs_local:deploy",
                50,
                &[],
            ),
            component(
                "both",
                Category::SkillListing,
                "skills",
                150,
                &["deploy", "plugin-skill"],
            ),
        ]);
        scan.requests
            .push(exposure("r", &["server", "plugin-server", "both"], 2, 350));
        let mut r = request("r", 1, 0, 0, 350);
        r.profiles = vec![p.id.clone()].into();
        for (name, at) in [("docs:deploy", 2), ("plugin_docs_local:deploy", 3)] {
            scan.invocations.push(Invocation {
                profiles: vec![p.id.clone()],
                ..skill_use(InvocationKind::SkillCall, name, at)
            });
        }
        let rows = costs_of(&scan, &[r], &[p], 1.0);
        let skill = row(&rows, "docs:deploy");
        assert_eq!((skill.mcp_server.as_deref(), skill.calls), (None, Some(1)));
        assert_eq!(row(&rows, "docs").verdict, Some(Verdict::Off));
        // The plugin's own namespace collides, but its MCP server has a distinct name.
        let skill = row(&rows, "plugin_docs_local:deploy");
        assert_eq!(
            (skill.mcp_server.as_deref(), skill.calls),
            (Some("plugin_docs_local"), Some(1))
        );
        assert_eq!(row(&rows, "plugin_docs_local").calls, Some(1));
    }
}

#[test]
fn claude_project_plugin_only_blocks_mcp_attribution_in_its_own_directory() {
    let w = crate::test_support::Workspace::new();
    let plugin = w.home.join("plugin");
    let server = w.home.join("server");
    std::fs::create_dir_all(plugin.join(".claude")).unwrap();
    std::fs::create_dir(&server).unwrap();
    std::fs::write(
        plugin.join(".claude/settings.json"),
        r#"{"enabledPlugins":{"docs@market":true}}"#,
    )
    .unwrap();
    for defaults in [false, true] {
        let mut options = w.scan_options().discovery;
        options.defaults = defaults;
        let mut profiles = [make_profile("profile", w.claude.to_str().unwrap())];
        let mut scan = docs_listing();
        let mut requests = vec![];
        for (id, cwd, time) in [("a", &plugin, 1), ("b", &server, 3)] {
            let mut r = request(id, time, 0, 0, 200);
            r.cwd = Some(cwd.to_str().unwrap().into());
            r.session = id.into();
            requests.push(r);
            scan.requests
                .push(exposure(id, &["server", "listing"], 1, 200));
            scan.invocations.push(Invocation {
                session: id.into(),
                ..skill_use(InvocationKind::SkillCall, "docs:deploy", time + 1)
            });
        }
        crate::discovery::discover_claude_controls(&options, &mut profiles, &requests).unwrap();
        let rows = costs_of(&scan, &requests, &profiles, 1.0);
        let docs = row(&rows, "docs");
        assert_eq!(
            (docs.calls, docs.last_used),
            (Some(1), Some(4)),
            "defaults={defaults}"
        );
        for (source, last_used) in [(None, 2), (Some("docs"), 4)] {
            let skill = rows
                .iter()
                .find(|c| c.name == "docs:deploy" && c.mcp_server.as_deref() == source)
                .unwrap();
            assert_eq!((skill.calls, skill.last_used), (Some(1), Some(last_used)));
        }
    }
}

#[test]
fn claude_mcp_evidence_applies_from_the_first_joint_listing_and_only_to_that_skill() {
    let mut scan = docs_listing();
    scan.components.extend([
        component("test", Category::SkillListing, "docs:test", 50, &[]),
        component(
            "both",
            Category::SkillListing,
            "skills",
            150,
            &["deploy", "test"],
        ),
    ]);
    // The same listing crosses the point where the server first appears. After
    // disconnection, only deploy has ever appeared alongside that server.
    scan.requests = vec![
        exposure("after", &["both"], 0, 150),
        exposure("joint", &["server", "listing"], 1, 200),
        exposure("before", &["listing"], 0, 100),
    ];
    scan.invocations = vec![
        skill_use(InvocationKind::SkillCall, "docs:deploy", 2),
        skill_use(InvocationKind::SkillRequest, "docs:deploy", 4),
        skill_use(InvocationKind::SkillCall, "docs:deploy", 6),
        skill_use(InvocationKind::SkillCall, "docs:test", 7),
    ];
    let requests = [
        request("before", 1, 0, 0, 100),
        request("joint", 3, 0, 0, 200),
        request("after", 5, 0, 0, 150),
    ];
    let rows = costs(&scan, &requests, 1.0);
    let server = row(&rows, "docs");
    assert_eq!((server.calls, server.last_used), (Some(2), Some(6)));
    assert_eq!(row(&rows, "docs:test").mcp_server, None);
    let deploy = |source| {
        rows.iter()
            .find(|c| c.name == "docs:deploy" && c.mcp_server.as_deref() == source)
            .unwrap()
    };
    let early = deploy(None);
    assert_eq!(
        (early.requests, early.calls, early.last_used),
        (1, Some(1), Some(2))
    );
    let classified = deploy(Some("docs"));
    assert_eq!(
        (classified.requests, classified.calls, classified.last_used),
        (2, Some(2), Some(6))
    );
}

#[test]
fn claude_calls_without_a_listing_need_a_unique_skill_row() {
    let mut scan = docs_listing();
    // The caller has the server from the start but never lists the skill.
    scan.requests.push(exposure("caller", &["server"], 1, 100));
    let caller = request("caller", 0, 0, 0, 100);
    scan.requests
        .push(exposure("joint", &["server", "listing"], 1, 200));
    let mut joint = request("joint", 2, 0, 0, 200);
    joint.session = "with-server".into();
    scan.invocations
        .push(skill_use(InvocationKind::SkillCall, "docs:deploy", 3));
    let rows = costs(&scan, &[caller.clone(), joint.clone()], 1.0);
    assert_eq!(row(&rows, "docs:deploy").calls, Some(1));
    assert_eq!(row(&rows, "docs").calls, Some(1));

    scan.requests.push(exposure("other", &["listing"], 0, 100));
    let mut other = request("other", 1, 0, 0, 100);
    other.session = "without-server".into();
    let rows = costs(&scan, &[caller, joint, other], 1.0);
    let skills: Vec<_> = rows.iter().filter(|c| c.name == "docs:deploy").collect();
    assert_eq!(skills.len(), 2);
    assert!(
        skills
            .iter()
            .all(|c| c.calls == Some(0) && c.last_used.is_none())
    );
    let server = row(&rows, "docs");
    assert_eq!(
        (server.calls, server.last_used, server.verdict),
        (Some(0), None, Some(Verdict::Off))
    );
}
