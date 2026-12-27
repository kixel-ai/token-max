use super::*;
use serde_json::json;

fn config(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

fn env(pairs: &[(&str, &str)]) -> Env {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

const USER: &str = "/home/u/.claude/settings.json";
const PROJECT: &str = "/work/.claude/settings.json";
const MANAGED: &str = "/etc/claude-code/managed-settings.json";

fn resolve(
    user: Value,
    project: Value,
    managed: Value,
    vars: &[(&str, &str)],
    recorded: Option<&str>,
) -> Result<EffortControl, ScanError> {
    resolve_under(user, project, managed, vars, recorded, None)
}

fn resolve_under(
    user: Value,
    project: Value,
    managed: Value,
    vars: &[(&str, &str)],
    recorded: Option<&str>,
    allowlist: Option<&Allowlist>,
) -> Result<EffortControl, ScanError> {
    let (user, project, managed) = (config(user), config(project), config(managed));
    let scopes = [
        SettingsScope {
            config: &user,
            file: USER,
        },
        SettingsScope {
            config: &project,
            file: PROJECT,
        },
        SettingsScope {
            config: &managed,
            file: MANAGED,
        },
    ];
    claude_effort(&ClaudeInput {
        scopes: &scopes,
        user_file: USER,
        env: &env(vars),
        recorded,
        lock: None,
        allowlist,
    })
}

fn level(c: &EffortControl) -> (Option<&str>, Option<&str>, String) {
    (
        c.level.as_deref(),
        c.effective.as_deref(),
        c.owner.to_string(),
    )
}

#[test]
fn claude_models_resolve_through_ids_aliases_and_the_session() {
    for (id, canonical) in [
        ("claude-opus-5-5[1m]", "claude-opus-5-5"),
        ("claude-haiku-5-5-20260101", "claude-haiku-5-5"),
        (
            "us.anthropic.claude-opus-4-6-20260101-v1:0",
            "claude-opus-4-6",
        ),
        ("claude-sonnet-4-6@20260101", "claude-sonnet-4-6"),
    ] {
        assert_eq!(claude_canonical(id).as_deref(), Some(canonical), "{id}");
    }
    assert_eq!(claude_canonical("opus"), None);
    // An alias takes the latest session's model only when it is in the alias's family.
    let c = resolve(
        json!({"model": "opus"}),
        json!({}),
        json!({}),
        &[],
        Some("claude-opus-5-5"),
    )
    .unwrap();
    assert_eq!(c.model.as_deref(), Some("claude-opus-5-5"));
    let c = resolve(
        json!({"model": "opus"}),
        json!({}),
        json!({}),
        &[],
        Some("claude-sonnet-5-5"),
    )
    .unwrap();
    assert!(c.unresolved.is_some());
    let c = resolve(json!({}), json!({}), json!({}), &[], None).unwrap();
    assert!(c.unresolved.is_some());
    // ANTHROPIC_MODEL outranks the settings files.
    let c = resolve(
        json!({"model": "claude-opus-5-5"}),
        json!({}),
        json!({}),
        &[("ANTHROPIC_MODEL", "claude-opus-4-7")],
        None,
    )
    .unwrap();
    assert_eq!(
        (c.model.as_deref(), c.model_owner.to_string().as_str()),
        (Some("claude-opus-4-7"), "ANTHROPIC_MODEL")
    );
    assert_eq!(
        level(&c),
        (
            Some("xhigh"),
            Some("xhigh"),
            "/home/u/.claude/settings.json:modelSettings.claude-opus-4-7.effortLevel (the model's default)".to_string()
        )
    );
}

#[test]
fn an_alias_resolves_within_the_allowlist() {
    let list = |entries: &[&str]| Allowlist::Read {
        entries: entries.iter().map(|e| e.to_string()).collect(),
        owners: vec![format!("{USER}:availableModels")],
    };
    let model = |entries: Option<&[&str]>, recorded: Option<&str>| {
        let list = entries.map(list);
        let c = resolve_under(
            json!({"model": "sonnet"}),
            json!({}),
            json!({}),
            &[],
            recorded,
            list.as_ref(),
        )
        .unwrap();
        (c.model, c.unresolved)
    };
    let newest = Some("claude-sonnet-5-5");
    // With no list, or one that permits the whole family, the recorded version runs.
    for entries in [None, Some(&["sonnet", "opus"][..])] {
        assert_eq!(model(entries, newest), (newest.map(Into::into), None));
    }
    // Exact entries pin the alias to their newest version, whatever was recorded, and a dated
    // snapshot is exact too.
    for recorded in [newest, None] {
        assert_eq!(
            model(
                Some(&["sonnet", "claude-sonnet-4-6", "claude-sonnet-5-20260101"]),
                recorded
            ),
            (Some("claude-sonnet-5".into()), None),
            "{recorded:?}"
        );
    }
    // A version prefix may reach versions token-max doesn't know, so only a recorded version
    // it permits decides; otherwise the version is unknown.
    let prefix = Some(&["sonnet", "claude-sonnet-5"][..]);
    assert_eq!(model(prefix, newest), (newest.map(Into::into), None));
    let unknown = "availableModels permits only claude-sonnet-5 of the sonnet family, so which version sonnet runs is unknown";
    for recorded in [Some("claude-sonnet-4-6"), None] {
        assert_eq!(model(prefix, recorded), (None, Some(unknown.into())));
    }
    // A prefix of an older major can't reach a newer exact entry, which then wins.
    let opus = resolve_under(
        json!({"model": "opus"}),
        json!({}),
        json!({}),
        &[],
        Some("claude-opus-4-7"),
        Some(&list(&["claude-opus-4", "claude-opus-5-5"])),
    )
    .unwrap();
    assert_eq!(opus.model.as_deref(), Some("claude-opus-5-5"));
    // A dated snapshot pins its version, but a prefix of the same major beside it may reach a
    // newer one, so the permitted recorded version decides.
    let opus = resolve_under(
        json!({"model": "opus"}),
        json!({}),
        json!({}),
        &[],
        Some("claude-opus-5-5"),
        Some(&list(&["claude-opus-5", "claude-opus-5-20260101"])),
    )
    .unwrap();
    assert_eq!(opus.model.as_deref(), Some("claude-opus-5-5"));
    // An alias that is no family's name is judged by its family.
    let plan = resolve_under(
        json!({"model": "opusplan"}),
        json!({}),
        json!({}),
        &[],
        Some("claude-opus-5-5"),
        Some(&list(&["opus", "sonnet"])),
    )
    .unwrap();
    assert_eq!(
        (plan.model.as_deref(), plan.unresolved),
        (Some("claude-opus-5-5"), None)
    );
    // A list that blocks the family leaves the model unknown.
    assert_eq!(
        model(Some(&["opus"]), newest),
        (
            None,
            Some(format!(
                "which model sonnet runs is unknown, since {USER}:availableModels excludes it"
            ))
        )
    );
}

#[test]
fn claude_levels_follow_the_documented_order() {
    let opus = Some("claude-opus-5-5");
    // The model's default.
    let c = resolve(json!({}), json!({}), json!({}), &[], opus).unwrap();
    assert_eq!(level(&c).1, Some("medium"));
    // The user's top-level level is ignored on Opus 5.5 but applies on Opus 5.
    let c = resolve(
        json!({"effortLevel": "high"}),
        json!({}),
        json!({}),
        &[],
        opus,
    )
    .unwrap();
    assert_eq!(level(&c).1, Some("medium"));
    let c = resolve(
        json!({"effortLevel": "low"}),
        json!({}),
        json!({}),
        &[],
        Some("claude-opus-5"),
    )
    .unwrap();
    assert_eq!(
        level(&c),
        (
            Some("low"),
            Some("low"),
            "/home/u/.claude/settings.json:effortLevel".to_string()
        )
    );
    // A project's top-level level applies to every model, and outranks a saved per-model level.
    let c = resolve(
        json!({"modelSettings": {"claude-opus-5-5": {"effortLevel": "high"}}}),
        json!({"effortLevel": "low"}),
        json!({}),
        &[],
        opus,
    )
    .unwrap();
    assert_eq!(
        level(&c),
        (
            Some("low"),
            Some("low"),
            "/work/.claude/settings.json:effortLevel".to_string()
        )
    );
    // Within one file, the model's own level wins.
    let c = resolve(
        json!({"effortLevel": "low", "modelSettings": {"claude-opus-5-5[1m]": {"effortLevel": "xhigh"}}}),
        json!({}),
        json!({}),
        &[],
        opus,
    )
    .unwrap();
    assert_eq!(
        level(&c),
        (
            Some("xhigh"),
            Some("xhigh"),
            "/home/u/.claude/settings.json:modelSettings.claude-opus-5-5[1m].effortLevel"
                .to_string()
        )
    );
    // The environment variable outranks every file, and alone can name max.
    let c = resolve(
        json!({"env": {"CLAUDE_CODE_EFFORT_LEVEL": "max"}}),
        json!({}),
        json!({"effortLevel": "low"}),
        &[],
        opus,
    )
    .unwrap();
    assert_eq!(
        level(&c),
        (
            Some("max"),
            Some("max"),
            "/home/u/.claude/settings.json:env.CLAUDE_CODE_EFFORT_LEVEL".to_string()
        )
    );
    let c = resolve(
        json!({}),
        json!({}),
        json!({}),
        &[("CLAUDE_CODE_EFFORT_LEVEL", "max")],
        opus,
    )
    .unwrap();
    assert_eq!(
        level(&c),
        (
            Some("max"),
            Some("max"),
            "CLAUDE_CODE_EFFORT_LEVEL".to_string()
        )
    );
    // Settings never accept max, and an unknown variable value fails loud.
    assert!(
        resolve(
            json!({"effortLevel": "max"}),
            json!({}),
            json!({}),
            &[],
            Some("claude-opus-5")
        )
        .is_err()
    );
    assert!(
        resolve(
            json!({}),
            json!({}),
            json!({}),
            &[("CLAUDE_CODE_EFFORT_LEVEL", "ultracode")],
            opus
        )
        .is_err()
    );
}

#[test]
fn claude_56_models_have_medium_defaults_and_do_not_inherit_55_levels() {
    for (model, legacy) in [
        ("claude-opus-5-6", "claude-opus-5-5"),
        ("claude-sonnet-5-6", "claude-sonnet-5-5"),
    ] {
        let c = resolve(
            json!({"effortLevel": "low", "modelSettings": {legacy: {"effortLevel": "high"}}}),
            json!({}),
            json!({}),
            &[],
            Some(model),
        )
        .unwrap();
        assert_eq!(
            level(&c),
            (
                Some("medium"),
                Some("medium"),
                format!("{USER}:modelSettings.{model}.effortLevel (the model's default)")
            )
        );

        let c = resolve(
            json!({"modelSettings": {model: {"effortLevel": "xhigh"}}}),
            json!({}),
            json!({}),
            &[],
            Some(model),
        )
        .unwrap();
        assert_eq!(level(&c).1, Some("xhigh"));

        let c = resolve(
            json!({}),
            json!({}),
            json!({}),
            &[("CLAUDE_CODE_EFFORT_LEVEL", "max")],
            Some(model),
        )
        .unwrap();
        assert_eq!(level(&c).1, Some("max"));
    }
}

#[test]
fn claude_levels_fall_back_and_caps_lower_them() {
    // xhigh runs as high on Opus 4.6.
    let c = resolve(
        json!({"effortLevel": "xhigh"}),
        json!({}),
        json!({}),
        &[],
        Some("claude-opus-4-6"),
    )
    .unwrap();
    assert_eq!(level(&c).1, Some("high"));
    assert!(c.lowered.unwrap().contains("has no xhigh"));
    assert!(c.caps.is_empty());
    // The lowest cap across files applies, and a model's own entry replaces its file's.
    let c = resolve(
        json!({"maxEffortLevel": "medium", "modelSettings": {"claude-opus-5-5": {"maxEffortLevel": "max"}}}),
        json!({"maxEffortLevel": "high"}),
        json!({}),
        &[("CLAUDE_CODE_EFFORT_LEVEL", "max")],
        Some("claude-opus-5-5"),
    )
    .unwrap();
    assert_eq!(
        level(&c),
        (
            Some("max"),
            Some("high"),
            "CLAUDE_CODE_EFFORT_LEVEL".to_string()
        )
    );
    assert_eq!(
        c.lowered.as_deref(),
        Some("/work/.claude/settings.json:maxEffortLevel caps it at high")
    );
    // Every cap below max is kept, so a higher target can name each one in its way.
    let caps: Vec<(&str, String)> = c
        .caps
        .iter()
        .map(|c| (c.value.as_str(), c.owner.to_string()))
        .collect();
    assert_eq!(
        caps,
        [("high", "/work/.claude/settings.json:maxEffortLevel".into())]
    );
    // auto sends nothing, unless a cap below max makes Claude Code send its default lowered to it.
    let c = resolve(
        json!({}),
        json!({}),
        json!({}),
        &[("CLAUDE_CODE_EFFORT_LEVEL", "auto")],
        Some("claude-opus-4-7"),
    )
    .unwrap();
    assert_eq!(level(&c).1, Some("auto"));
    let c = resolve(
        json!({}),
        json!({}),
        json!({"maxEffortLevel": "high"}),
        &[("CLAUDE_CODE_EFFORT_LEVEL", "unset")],
        Some("claude-opus-4-7"),
    )
    .unwrap();
    assert_eq!(
        level(&c),
        (
            Some("auto"),
            Some("high"),
            "CLAUDE_CODE_EFFORT_LEVEL".to_string()
        )
    );
    // A model without effort has no level, and that is not unknown.
    let c = resolve(
        json!({}),
        json!({}),
        json!({}),
        &[],
        Some("claude-haiku-4-5-20251001"),
    )
    .unwrap();
    assert_eq!((c.level.as_deref(), c.unresolved.as_deref()), (None, None));
}

/// As Claude Code 2.1.340 sent them to a stub API with the lock in a managed file.
#[test]
fn a_managed_lock_outranks_every_level_and_only_managed_caps_lower_it() {
    let locked = |user: Value, managed: Value, vars: &[(&str, &str)], model: &str| {
        let (user, managed) = (config(user), config(managed));
        let scopes = [
            SettingsScope {
                config: &user,
                file: USER,
            },
            SettingsScope {
                config: &managed,
                file: MANAGED,
            },
        ];
        let lock = Lock {
            value: managed.get(LOCK_KEY).expect("a lock"),
            file: MANAGED,
        };
        claude_effort(&ClaudeInput {
            scopes: &scopes,
            user_file: USER,
            env: &env(vars),
            recorded: Some(model),
            lock: Some(lock),
            allowlist: None,
        })
    };
    let opus = "claude-opus-5-5";
    let owner = format!("{MANAGED}:lockedEffortLevel");
    // It outranks the variable and a per-model level, and its owner is the managed file.
    let c = locked(
        json!({"modelSettings": {opus: {"effortLevel": "high"}}}),
        json!({"lockedEffortLevel": "low"}),
        &[("CLAUDE_CODE_EFFORT_LEVEL", "high")],
        opus,
    )
    .unwrap();
    assert_eq!(level(&c), (Some("low"), Some("low"), owner.clone()));
    // The pick reads the same lock, so the card's edit could not move the level.
    assert_eq!(level(c.picked.as_deref().unwrap_or(&c)).2, owner);
    // A user cap does not lower it, and is not one to raise.
    let c = locked(
        json!({"maxEffortLevel": "low", "modelSettings": {opus: {"maxEffortLevel": "low"}}}),
        json!({"lockedEffortLevel": "high"}),
        &[],
        opus,
    )
    .unwrap();
    assert_eq!((level(&c).1, c.caps.len()), (Some("high"), 0));
    // A managed cap, top-level or the model's own, does.
    for managed in [
        json!({"lockedEffortLevel": "high", "maxEffortLevel": "low"}),
        json!({"lockedEffortLevel": "high", "modelSettings": {opus: {"maxEffortLevel": "low"}}}),
    ] {
        let c = locked(json!({}), managed, &[], opus).unwrap();
        assert_eq!(level(&c).1, Some("low"));
        assert_eq!(c.caps.len(), 1);
    }
    // A model without the level runs the highest one below it.
    let c = locked(
        json!({}),
        json!({"lockedEffortLevel": "xhigh"}),
        &[],
        "claude-opus-4-6",
    )
    .unwrap();
    assert_eq!(level(&c).1, Some("high"));
    // Claude Code ignores `max`, `auto` and anything else, which token-max reports.
    for bad in ["max", "auto", "bogus"] {
        let error = locked(json!({}), json!({"lockedEffortLevel": bad}), &[], opus).unwrap_err();
        assert_eq!(error.message, "invalid lockedEffortLevel");
    }
}

#[test]
fn the_session_model_is_the_one_the_latest_session_ran_most() {
    let request = |session: &str, time: Millis, model: &str| {
        let mut r = crate::test_support::make_request();
        let meta = std::sync::Arc::make_mut(&mut r.meta);
        meta.session = session.into();
        meta.model = Some(model.into());
        r.time = time;
        r
    };
    let requests = [
        request("old", 0, "claude-sonnet-5-5"),
        request("new", 1, "claude-opus-5-5"),
        request("new", 2, "claude-opus-5-5"),
        request("new", 3, "claude-haiku-5-5"),
    ];
    let refs: Vec<&Request> = requests.iter().collect();
    assert_eq!(latest_model(&refs), Some("claude-opus-5-5"));
    assert_eq!(latest_model(&refs[..1]), Some("claude-sonnet-5-5"));
    assert_eq!(latest_model(&[]), None);
}

#[test]
fn codex_levels_come_from_config_or_the_catalog() {
    let user_file = "/home/u/.codex/config.toml";
    let user = config(json!({"model": "gpt-6.1-sol"}));
    let scopes = [SettingsScope {
        config: &user,
        file: user_file,
    }];
    let catalog: IndexMap<String, CodexModel> = [(
        "gpt-6.1-sol".to_string(),
        CodexModel {
            default: "low".into(),
        },
    )]
    .into_iter()
    .collect();
    let c = codex_effort(&scopes, user_file, Some(&catalog), None).unwrap();
    assert_eq!(
        level(&c),
        (
            Some("low"),
            Some("low"),
            "/home/u/.codex/config.toml:model_reasoning_effort (the model's default)".to_string()
        )
    );
    let c = codex_effort(&scopes, user_file, None, None).unwrap();
    assert!(c.unresolved.unwrap().contains("cannot be read"));
    let set = config(json!({"model": "gpt-6.1-sol", "model_reasoning_effort": "max"}));
    let scopes = [SettingsScope {
        config: &set,
        file: user_file,
    }];
    let c = codex_effort(&scopes, user_file, None, None).unwrap();
    assert_eq!(
        level(&c),
        (
            Some("max"),
            Some("max"),
            "/home/u/.codex/config.toml:model_reasoning_effort".to_string()
        )
    );
}

#[test]
fn the_pick_takes_its_own_models_level_from_whichever_setting_decides_it() {
    // On the pick's model already, nothing more is resolved.
    let opus = Some("claude-opus-5-6");
    let c = resolve(json!({}), json!({}), json!({}), &[], opus).unwrap();
    assert_eq!(c.picked, None);
    // Off it, the pick's model takes its own entry's level, from another file, under its cap.
    let user = json!({
        "model": "claude-fable-5-2",
        "modelSettings": {"claude-fable-5-2": {"effortLevel": "xhigh"}},
    });
    let project = json!({
        "modelSettings": {"claude-opus-5-6": {"effortLevel": "high", "maxEffortLevel": "low"}},
    });
    let c = resolve(user.clone(), project, json!({}), &[], None).unwrap();
    assert_eq!(
        level(&c).2,
        format!("{USER}:modelSettings.claude-fable-5-2.effortLevel")
    );
    let picked = c.picked.expect("the pick is resolved off its model");
    assert_eq!(
        (
            picked.model.as_deref(),
            picked.model_owner.to_string().as_str()
        ),
        (opus, format!("{USER}:model").as_str())
    );
    let owner = format!("{PROJECT}:modelSettings.claude-opus-5-6.effortLevel");
    assert_eq!(level(&picked), (Some("high"), Some("low"), owner.clone()));
    assert_eq!(picked.caps.len(), 1);
    // With no setting for it, it takes its own default, which differs from Fable's level.
    let c = resolve(user, json!({}), json!({}), &[], None).unwrap();
    let default = format!("{USER}:modelSettings.claude-opus-5-6.effortLevel (the model's default)");
    assert_eq!(
        level(&c.picked.unwrap()),
        (Some("medium"), Some("medium"), default)
    );
    // The variable decides every model's level.
    let c = resolve(
        json!({}),
        json!({}),
        json!({}),
        &[("CLAUDE_CODE_EFFORT_LEVEL", "max")],
        Some("claude-sonnet-5-5"),
    )
    .unwrap();
    assert_eq!(
        level(&c.picked.unwrap()),
        (
            Some("max"),
            Some("max"),
            "CLAUDE_CODE_EFFORT_LEVEL".to_string()
        )
    );
    // An unresolved default has no pick to resolve.
    let c = resolve(json!({}), json!({}), json!({}), &[], None).unwrap();
    assert!(c.unresolved.is_some() && c.picked.is_none());
    // An invalid level only the pick's own row holds leaves the pick unresolved, not the scan;
    // the same level on the current model still fails it.
    let dormant = json!({
        "model": "claude-fable-5-2",
        "modelSettings": {"claude-opus-5-6": {"effortLevel": "max"}},
    });
    let c = resolve(dormant, json!({}), json!({}), &[], None).unwrap();
    assert_eq!(c.unresolved, None);
    let picked = c.picked.expect("the pick is kept, unresolved");
    assert_eq!(
        (picked.level, picked.unresolved.as_deref()),
        (
            None,
            Some(
                format!(
                    "invalid modelSettings effortLevel in {USER}, which only claude-opus-5-6 reads"
                )
                .as_str()
            )
        )
    );
    let live = json!({
        "model": "claude-opus-5-6",
        "modelSettings": {"claude-opus-5-6": {"effortLevel": "max"}},
    });
    assert!(resolve(live, json!({}), json!({}), &[], None).is_err());

    // Codex's level is the model's only when no layer sets one.
    let user_file = "/home/u/.codex/config.toml";
    let catalog: IndexMap<String, CodexModel> = [("gpt-6.1-sol", "low"), ("gpt-6.2-sol", "medium")]
        .into_iter()
        .map(|(m, d)| (m.to_string(), CodexModel { default: d.into() }))
        .collect();
    let unset = config(json!({"model": "gpt-6.1-sol"}));
    let set = config(json!({"model": "gpt-6.1-sol", "model_reasoning_effort": "xhigh"}));
    let picked = |user: &Map<String, Value>| {
        let scopes = [SettingsScope {
            config: user,
            file: user_file,
        }];
        let c = codex_effort(&scopes, user_file, Some(&catalog), None).unwrap();
        assert_eq!(c.model_owner.to_string(), format!("{user_file}:model"));
        let picked = *c.picked.expect("the pick is resolved off its model");
        assert_eq!(picked.model.as_deref(), Some("gpt-6.2-sol"));
        assert_eq!(picked.model_owner, c.model_owner);
        (picked.level, picked.owner.to_string())
    };
    assert_eq!(
        picked(&unset),
        (
            Some("medium".into()),
            format!("{user_file}:model_reasoning_effort (the model's default)")
        )
    );
    assert_eq!(
        picked(&set),
        (
            Some("xhigh".into()),
            format!("{user_file}:model_reasoning_effort")
        )
    );
}

#[test]
fn codex_new_thread_fields_choose_their_owners_independently() {
    let system = config(json!({"models":{"new_thread":{"model":"system"}}}));
    let user = config(json!({"model":"user", "model_reasoning_effort":"low"}));
    let project = config(
        json!({"model":"project", "models":{"new_thread":{"model_reasoning_effort":"high"}}}),
    );
    let local = config(json!({"models":{"new_thread":{"model":"local"}}}));
    let scopes = [
        SettingsScope {
            config: &system,
            file: "system",
        },
        SettingsScope {
            config: &user,
            file: "user",
        },
        SettingsScope {
            config: &project,
            file: "project",
        },
        SettingsScope {
            config: &local,
            file: "local",
        },
    ];
    for (layers, model, effort, model_owner, owner) in [
        (
            2,
            "system",
            "low",
            "system:models.new_thread.model",
            "user:model_reasoning_effort",
        ),
        (
            3,
            "system",
            "high",
            "system:models.new_thread.model",
            "project:models.new_thread.model_reasoning_effort",
        ),
        (
            4,
            "local",
            "high",
            "local:models.new_thread.model",
            "project:models.new_thread.model_reasoning_effort",
        ),
    ] {
        let c = codex_effort(&scopes[..layers], "user", None, Some("recorded")).unwrap();
        assert_eq!(c.model.as_deref(), Some(model));
        assert_eq!(c.effective.as_deref(), Some(effort));
        assert_eq!(c.model_owner.to_string(), model_owner);
        assert_eq!(c.owner.to_string(), owner);
        assert_eq!(c.picked.unwrap().owner.to_string(), owner);
    }
}
