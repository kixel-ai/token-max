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
