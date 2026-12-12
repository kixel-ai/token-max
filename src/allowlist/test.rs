use super::*;
use serde_json::{Map, json};

fn config(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

const MANAGED: &str = "/etc/claude-code/managed-settings.json";

fn resolve(user: Value, project: Value, managed: Value, remote: Value) -> Option<Allowlist> {
    let (user, project, managed, remote) = (
        config(user),
        config(project),
        config(managed),
        config(remote),
    );
    let scopes = [
        SettingsScope {
            config: &user,
            file: "/u/settings.json",
        },
        SettingsScope {
            config: &project,
            file: "/p/.claude/settings.json",
        },
        SettingsScope {
            config: &managed,
            file: MANAGED,
        },
    ];
    let remote = SettingsScope {
        config: &remote,
        file: "/u/remote-settings.json",
    };
    control(&scopes, MANAGED, remote)
}

fn read(entries: &[&str]) -> Allowlist {
    Allowlist::Read {
        entries: entries.iter().map(|e| e.to_string()).collect(),
        owners: vec!["/u/settings.json:availableModels".into()],
    }
}

#[test]
fn a_managed_list_alone_applies_and_others_concatenate() {
    assert_eq!(resolve(json!({}), json!({}), json!({}), json!({})), None);
    assert_eq!(
        resolve(
            json!({"availableModels": ["sonnet", "opus"]}),
            json!({"availableModels": ["opus", "haiku"]}),
            json!({}),
            json!({})
        ),
        Some(Allowlist::Read {
            entries: vec!["sonnet".into(), "opus".into(), "haiku".into()],
            owners: vec![
                "/u/settings.json:availableModels".into(),
                "/p/.claude/settings.json:availableModels".into()
            ],
        })
    );
    // Lower scopes can't extend a managed list, even an empty one.
    assert_eq!(
        resolve(
            json!({"availableModels": ["opus"]}),
            json!({}),
            json!({"availableModels": []}),
            json!({})
        ),
        Some(Allowlist::Read {
            entries: vec![],
            owners: vec![format!("{MANAGED}:availableModels")],
        })
    );
    // A null sets no list.
    assert_eq!(
        resolve(
            json!({"availableModels": null}),
            json!({}),
            json!({"availableModels": null}),
            json!({})
        ),
        None
    );
    // The admin console's list outranks every file, and is not read.
    assert!(matches!(
        resolve(
            json!({"availableModels": ["opus"]}),
            json!({}),
            json!({}),
            json!({"availableModels": ["sonnet"]})
        ),
        Some(Allowlist::Unknown(why)) if why.contains("/u/remote-settings.json")
    ));
    // A managed key that holds back models the list permits leaves it unknown, with or
    // without a list; set elsewhere, Claude Code ignores it.
    for key in UNRESOLVED {
        assert_eq!(
            resolve(
                json!({}),
                json!({}),
                json!({key: ["claude-opus-5-5"]}),
                json!({})
            ),
            Some(Allowlist::Unknown(format!(
                "{MANAGED}:{key} holds back models the list permits, which token-max doesn't resolve"
            )))
        );
        assert!(matches!(
            resolve(json!({}), json!({}), json!({}), json!({key: "exact"})),
            Some(Allowlist::Unknown(why)) if why.contains(key)
        ));
        assert_eq!(
            resolve(json!({key: "exact"}), json!({}), json!({}), json!({})),
            None
        );
    }
    // A nonempty admin-console policy is the one managed source, so the managed file's
    // list and keys apply nowhere, while user and project lists still concatenate.
    let console = json!({"permissions": {"deny": ["WebFetch"]}});
    for managed in [
        json!({"availableModels": ["opus"]}),
        json!({"deniedModels": ["claude-opus-5-5"]}),
    ] {
        assert_eq!(
            resolve(
                json!({"availableModels": ["sonnet"]}),
                json!({}),
                managed.clone(),
                console.clone()
            ),
            Some(read(&["sonnet"])),
            "{managed}"
        );
        assert_eq!(
            resolve(json!({}), json!({}), managed, console.clone()),
            None
        );
    }
    // A value that is no list of names leaves the list unknown rather than failing.
    assert_eq!(
        resolve(
            json!({}),
            json!({"availableModels": "opus"}),
            json!({}),
            json!({})
        ),
        Some(Allowlist::Unknown(
            "/p/.claude/settings.json:availableModels is not a list of model names".into()
        ))
    );
}

#[test]
fn entries_match_by_family_version_prefix_and_full_id() {
    use Verdict::*;
    let blocked = || Blocked("/u/settings.json:availableModels excludes it".into());
    for (entries, model, expected) in [
        // A family permits its aliases and IDs, in any case and window.
        (&["sonnet"][..], "claude-sonnet-5-5", Permitted),
        (&["Sonnet"], "SONNET[1m]", Permitted),
        (&["sonnet"], "claude-opus-5-5", blocked()),
        (&["sonnet"], "opus", blocked()),
        // A version prefix permits the IDs that extend it by segments, not a longer number.
        (&["claude-fable-5"], "claude-fable-5-2", Permitted),
        (&["claude-fable-5"], "claude-fable-5", Permitted),
        (&["claude-fable-5-1"], "claude-fable-5-2", blocked()),
        (&["claude-opus-5"], "claude-opus-50", blocked()),
        (&["claude-opus-5-5"], "claude-opus-5-5-20260101", Permitted),
        (&["claude-opus-5-5-20260101"], "claude-opus-5-5", blocked()),
        // A specific entry turns off its family's wildcard, not another family's.
        (&["opus", "claude-opus-4-8"], "claude-opus-5-5", blocked()),
        (&["opus", "claude-sonnet-5"], "claude-opus-5-5", Permitted),
        // A narrowed alias runs on the newest version its entries permit.
        (
            &["sonnet", "claude-opus-4-6"],
            "opus",
            Narrowed(vec!["claude-opus-4-6".into()]),
        ),
        (
            &["opus", "claude-opus-5"],
            "Opus[1m]",
            Narrowed(vec!["claude-opus-5".into()]),
        ),
    ] {
        assert_eq!(
            read(entries).verdict(model),
            expected,
            "{entries:?} {model}"
        );
    }
    // An empty list blocks every named model.
    assert_eq!(
        read(&[]).verdict("opus"),
        Blocked(
            "/u/settings.json:availableModels is empty, which blocks every model a setting names"
                .into()
        )
    );
    // An entry token-max can't match leaves what it doesn't permit outright unknown.
    let mantle = read(&["opus", "anthropic.claude-opus-5-5-v1"]);
    assert_eq!(
        mantle.verdict("opus"),
        Unknown(
            "/u/settings.json:availableModels lists an entry token-max can't match to a model"
                .into()
        )
    );
    // So is an alias it narrows, since the entry may permit another version.
    assert!(matches!(
        read(&["claude-opus-4-6", "anthropic.x"]).verdict("opus"),
        Unknown(_)
    ));
    // An entry shaped like an ID but malformed, which could be a pasted secret, is never
    // shown as a version.
    assert_eq!(
        read(&["claude-opus-sk-ant-secret"]).verdict("opus"),
        Unknown(
            "/u/settings.json:availableModels lists an entry token-max can't match to a model"
                .into()
        )
    );
    assert_eq!(
        read(&["claude-opus-5", "anthropic.x"]).verdict("claude-opus-5-5"),
        Permitted
    );
    // Owners of a concatenated list are named together.
    let both = Allowlist::Read {
        entries: vec!["sonnet".into()],
        owners: vec![
            "/u/settings.json:availableModels".into(),
            "/p/settings.json:availableModels".into(),
        ],
    };
    assert_eq!(
        both.verdict("opus"),
        Blocked(
            "availableModels, set in /u/settings.json and /p/settings.json, excludes it".into()
        )
    );
}

#[test]
fn a_narrowed_alias_pairs_when_some_permitted_version_may() {
    // Sonnet 5.5 takes Opus 5 or later.
    assert!(!pairs("claude-sonnet-5-5", &["claude-opus-4-6".into()]));
    assert!(pairs("claude-sonnet-5-5", &["claude-opus-5".into()]));
    // Haiku 5.5 takes Opus 4.7 or later, which the prefix `claude-opus-4` reaches.
    assert!(pairs("claude-haiku-5-5", &["claude-opus-4".into()]));
    assert!(pairs(
        "claude-sonnet-5-5",
        &["claude-opus-4-6".into(), "claude-opus-5-5-20260101".into()]
    ));
}
