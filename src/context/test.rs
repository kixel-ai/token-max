use super::*;
use crate::report::tests::context_piece;
use crate::test_support::make_profile;

/// An OpenCode profile holding `resets`, OpenCode project files' switches.
fn holder(id: &str, resets: &[&(String, Control)]) -> Profile {
    let mut p = make_profile(id, "/synthetic/opencode");
    p.harness = Harness::OpenCode;
    p.project_resets = resets.iter().map(|r| (*r).clone()).collect();
    p
}

/// The `docs` server's line among `profiles`.
fn docs(profiles: &[&str]) -> ContextCost {
    let mut c = context_piece(ContextKind::McpServer, "docs", None, Some(1.0), Some(0));
    c.harness = Harness::OpenCode;
    c.profiles = profiles.iter().map(|p| p.to_string()).collect();
    c
}

#[test]
fn a_project_reset_names_a_line_only_its_file_alone_reaches_whole() {
    let off = crate::opencode::server_off(&crate::opencode::Server {
        name: "docs".into(),
        enabled: false,
        path: vec!["mcp".into(), "servers".into(), "docs".into()],
    });
    let a = ("/a/opencode.json".to_string(), off.clone());
    let b = ("/b/opencode.json".to_string(), off);
    let file =
        |c: &ContextCost, profiles: &[Profile]| project_reset(c, profiles).map(|(f, _)| f.clone());
    // The native profile ran under `a`, the T3 instance elsewhere.
    let profiles = [holder("native", &[&a]), holder("t3", &[])];
    assert_eq!(file(&docs(&["native"]), &profiles), Some(a.0.clone()));
    // A line the instance shares reaches sessions `a` never did.
    assert_eq!(file(&docs(&["native", "t3"]), &profiles), None);
    // Both profiles ran under `a`.
    let both = [holder("native", &[&a]), holder("t3", &[&a])];
    assert_eq!(file(&docs(&["native", "t3"]), &both), Some(a.0.clone()));
    // Two files turn `docs` off, and the line can name only one.
    let two = [holder("native", &[&a, &b])];
    assert_eq!(file(&docs(&["native"]), &two), None);
    // Another feature, or another harness, is not the reset's.
    let mut other = docs(&["native"]);
    other.name = "search".into();
    assert_eq!(file(&other, &profiles), None);
    let mut claude = docs(&["native"]);
    claude.harness = Harness::Claude;
    assert_eq!(file(&claude, &profiles), None);
}
