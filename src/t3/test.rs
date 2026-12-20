use super::*;

#[test]
fn snapshot_errors_keep_the_category_without_sqlite_text() {
    for (code, category) in [
        (rusqlite::ffi::SQLITE_BUSY, "access failed"),
        (rusqlite::ffi::SQLITE_TOOBIG, "resource bound"),
        (rusqlite::ffi::SQLITE_SCHEMA, "malformed schema"),
    ] {
        let error = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(code),
            Some("PRIVATE_DETAIL".into()),
        );
        let message = Unavailable::from(error).to_string();
        assert!(message.contains(category));
        assert!(!message.contains("PRIVATE_DETAIL"));
    }
}

/// Under `--defaults`, a native OpenCode session and a T3 thread sharing one database, each
/// in its own project, hold only their own project's switches; an ordinary run holds none.
#[test]
fn opencode_project_resets_reach_only_the_profiles_that_ran_there() {
    use crate::test_support::sqlite_writer;
    use crate::test_support::{OPENCODE_START, Workspace, opencode_database};
    use rusqlite::params;
    use serde_json::json;
    let w = Workspace::new();
    let file = opencode_database(&w.home);
    let project = |name: &str, config: Value| {
        let dir = w.home.join(name);
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        let file = dir.join("opencode.json");
        std::fs::write(&file, config.to_string()).unwrap();
        (
            dir.to_string_lossy().into_owned(),
            file.to_string_lossy().into_owned(),
        )
    };
    let (cli_dir, cli_file) = project(
        "cli",
        json!({"mcp": {"servers": {"docs": {"type": "remote", "disabled": true}}}}),
    );
    let (t3_dir, t3_file) = project(
        "t3",
        json!({"permission": {"skill": {"idle-skill": "deny"}}}),
    );
    let db = sqlite_writer(&file);
    db.execute("UPDATE session_v2 SET directory = ?1", [&t3_dir])
        .unwrap();
    db.execute(
        "INSERT INTO session_v2 VALUES ('ses_cli', NULL, ?1, '2.2.0', ?2)",
        params![cli_dir, OPENCODE_START + 10_000],
    )
    .unwrap();
    let step = json!({"model": {"id": "zen-flash", "providerID": "opencode"},
        "tokens": {"input": 1, "output": 1, "reasoning": 0, "cache": {"read": 0, "write": 0}}});
    db.execute(
        "INSERT INTO session_message VALUES ('msg_cli', 'ses_cli', 'assistant', 1, ?1, ?2)",
        params![OPENCODE_START + 10_000, step.to_string()],
    )
    .unwrap();
    drop(db);
    let root = w.home.join(".t3/userdata");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("settings.json"),
        json!({"providerInstances": {"opencode": {"driver": "opencode", "enabled": true}}})
            .to_string(),
    )
    .unwrap();
    let t3 = sqlite_writer(root.join("statev2.sqlite"));
    t3.execute_batch(include_str!("../../test/fixtures/t3-schema.sql"))
        .unwrap();
    t3.execute(
        "INSERT INTO orchestration_v2_projection_provider_threads VALUES('pt','thread','opencode','opencode','2026-01-01T00:00:10Z',?1)",
        [json!({"nativeThreadRef": {"nativeId": "ses_main"}}).to_string()],
    )
    .unwrap();
    drop(t3);
    let resets = |defaults: bool| {
        let mut options = w.scan_options();
        if defaults {
            options.discovery.pretend_defaults();
        }
        let scan = crate::reader::scan(&options).unwrap();
        let of = |t3: bool| -> Vec<(String, Option<String>)> {
            let p = scan
                .profiles
                .iter()
                .find(|p| p.harness == Harness::OpenCode && p.t3.is_some() == t3)
                .unwrap();
            p.project_resets
                .iter()
                .map(|r| {
                    let name = crate::opencode::feature(&r.control).map(|(_, n)| n.to_string());
                    (r.file.path.clone(), name)
                })
                .collect()
        };
        (of(false), of(true))
    };
    let canonical = |f: &str| crate::discovery::realpath(f).unwrap();
    let (native, instance) = resets(true);
    let real = |v: Vec<(String, Option<String>)>| -> Vec<(String, Option<String>)> {
        v.into_iter().map(|(f, n)| (canonical(&f), n)).collect()
    };
    assert_eq!(real(native), [(canonical(&cli_file), Some("docs".into()))]);
    assert_eq!(
        real(instance),
        [(canonical(&t3_file), Some("idle-skill".into()))]
    );
    assert_eq!(resets(false), (vec![], vec![]));
}
