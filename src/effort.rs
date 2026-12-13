//! The main session's default reasoning effort: what decides it, the level the session runs
//! at, and what each model and effort pair cost, with no verdict: a different effort
//! changes the output tokens, so no cost is repriced and no saving can be measured.

use std::cmp::Reverse;

use serde_json::{Map, Value};

use crate::collections::IndexMap;
use crate::controls::{
    Env, ScopedEnvironment, SettingsScope, highest, invalid, members, scoped_environment,
};
use crate::model::{
    Action, Agent, Allowlist, CheckBase, EffortCheck, EffortControl, EffortRun, Evidence, Harness,
    Millis, Owned, Profile, Request, Scan,
};
use crate::prices::{Catalog, Sample, Sum, price_request};
use crate::safe::ScanError;

/// The environment variables effort reads by name.
pub(crate) const VARIABLES: &[&str] = &["ANTHROPIC_MODEL", "CLAUDE_CODE_EFFORT_LEVEL"];

const SOURCES: [&str; 5] = [
    "https://code.claude.com/docs/en/model-config#adjust-effort-level (2026-11-14)",
    "https://code.claude.com/docs/en/settings-reference#modelsettings (2026-11-14)",
    "https://claude.dev/blog/which-claude-model-should-you-build-with/ (2026-11-14)",
    "https://developers.openai.com/api/docs/guides/reasoning (2026-11-14)",
    "https://learn.chatgpt.com/docs/config-file/config-reference (2026-11-14)",
];

/// A main-session model and effort.
pub type Pair = (&'static str, &'static str);

/// Kixel's pick of a main-session default for each harness, then the other
/// defaults they accept as fine.
const PICKS: [(Harness, Pair, &[Pair]); 2] = [
    (
        Harness::Claude,
        ("claude-opus-5-5", "medium"),
        &[("claude-opus-5-5", "high")],
    ),
    (
        Harness::Codex,
        ("gpt-6.2-sol", "high"),
        &[("gpt-6.2-sol", "xhigh")],
    ),
];

/// Kixel's pick of a main-session default for `harness`, and the other defaults
/// they accept; None for a harness Kixel has picked none for, such as Antigravity.
pub fn pick(harness: Harness) -> Option<(Pair, &'static [Pair])> {
    PICKS
        .iter()
        .find(|(h, _, _)| *h == harness)
        .map(|(_, pick, accepted)| (*pick, *accepted))
}

/// Whether a resolved default is Kixel's pick for `harness` or one Kixel accepts; false
/// where Kixel has picked none.
pub fn accepted(control: &EffortControl, harness: Harness) -> bool {
    let Some((pick, others)) = pick(harness) else {
        return false;
    };
    let current = (control.model.as_deref(), control.effective.as_deref());
    std::iter::once(&pick)
        .chain(others)
        .any(|(model, effort)| current == (Some(*model), Some(*effort)))
}

/// Whether Claude level `level` is below `than`; false when either is not a Claude level.
pub(crate) fn below(level: &str, than: &str) -> bool {
    rank(level).zip(rank(than)).is_some_and(|(l, t)| l < t)
}

/// Claude Code's effort levels, lowest first.
const LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// A level's rank in [`LEVELS`].
fn rank(level: &str) -> Option<usize> {
    LEVELS.iter().position(|l| *l == level)
}

/// How Claude Code treats one model's effort, from its model configuration docs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ClaudeModel {
    /// Whether it supports `xhigh`; every model that takes effort supports the rest.
    xhigh: bool,
    default: &'static str,
    /// Whether a top-level `effortLevel` in the user's own file still applies to it.
    legacy_user_level: bool,
}

/// A canonical Claude model's effort support: None when the docs do not list it, and
/// `Some(None)` for a listed model that takes no effort.
fn claude_model(model: &str) -> Option<Option<ClaudeModel>> {
    let takes = |xhigh, default, legacy_user_level| {
        Some(Some(ClaudeModel {
            xhigh,
            default,
            legacy_user_level,
        }))
    };
    match model {
        "claude-fable-5-2" | "claude-opus-5-5" | "claude-sonnet-5-5" | "claude-haiku-5-5" => {
            takes(true, "medium", false)
        }
        "claude-opus-4-7" => takes(true, "xhigh", true),
        "claude-fable-5" | "claude-fable-5-1" | "claude-opus-5" | "claude-sonnet-5"
        | "claude-opus-4-8" => takes(true, "high", true),
        "claude-opus-4-6" | "claude-sonnet-4-6" => takes(false, "high", true),
        "claude-opus-4-5" | "claude-sonnet-4-5" | "claude-haiku-4-5" | "claude-opus-4-1"
        | "claude-opus-4" | "claude-sonnet-4" => Some(None),
        other if other.starts_with("claude-3") => Some(None),
        _ => None,
    }
}

/// A Claude model ID without its `[1m]`, provider prefix, version or date suffix, such as
/// `claude-opus-5-5` for `us.anthropic.claude-opus-5-5-20260101-v1:0`; None for an alias.
fn claude_canonical(model: &str) -> Option<String> {
    let model = model.trim().to_ascii_lowercase();
    let model = model.strip_suffix("[1m]").unwrap_or(&model);
    let start = model.find("claude-")?;
    let mut id = model[start..]
        .split([':', '@'])
        .next()
        .unwrap_or_default()
        .to_string();
    // Bedrock's `-v1`.
    if let Some((head, version)) = id.rsplit_once("-v")
        && !version.is_empty()
        && version.bytes().all(|b| b.is_ascii_digit())
    {
        id = head.into();
    }
    if let Some(head) = crate::controls::strip_dated(&id, 8) {
        id = head.into();
    }
    Some(id)
}

/// Claude Code's model aliases, which name a family rather than a model.
fn claude_alias_family(alias: &str) -> Option<Option<&'static str>> {
    let alias = alias.trim().to_ascii_lowercase();
    match alias.strip_suffix("[1m]").unwrap_or(&alias) {
        "opus" | "opusplan" => Some(Some("opus")),
        "sonnet" => Some(Some("sonnet")),
        "haiku" => Some(Some("haiku")),
        "fable" => Some(Some("fable")),
        "default" | "best" => Some(None),
        _ => None,
    }
}

/// The canonical model `alias`, an alias of `family`, runs as now: the version of that family
/// the latest session recorded, or under an allowlist that narrows the family, the newest
/// version its entries name exactly, or else the recorded one when an entry permits it. Err
/// with why when the list blocks the alias or leaves its version unknown, as a version
/// prefix such as `claude-opus-5` does, since newer versions may extend it.
fn alias_model(
    alias: &str,
    family: &str,
    recorded: Option<String>,
    allowlist: Option<&Allowlist>,
) -> Result<Option<String>, String> {
    use crate::allowlist::Verdict;
    let recorded = recorded.filter(|r| r.starts_with(&format!("claude-{family}-")));
    // The list judges an alias by its family, such as `opusplan` by `opus`.
    let entries = match allowlist.map(|l| l.verdict(family)) {
        // A list token-max can't read leaves the recorded model the best evidence of which
        // version runs.
        None | Some(Verdict::Permitted | Verdict::Unknown(_)) => return Ok(recorded),
        Some(Verdict::Blocked(why)) => {
            return Err(format!("which model {alias} runs is unknown, since {why}"));
        }
        Some(Verdict::Narrowed(entries)) => entries,
    };
    // A family, major and minor version names one model, as a dated snapshot does; any other
    // entry is a version prefix, which also permits the versions that extend it.
    let mut exact: Vec<(String, (u32, u32))> = vec![];
    let mut prefixes: Vec<&String> = vec![];
    for e in &entries {
        let dated = crate::controls::strip_dated(e, 8).is_some();
        let pinned = claude_canonical(e)
            .filter(|id| dated || id.split('-').count() == 4)
            .and_then(|id| crate::advisor::version(&id).map(|v| (id, v)));
        match pinned {
            Some(pin) => exact.push(pin),
            None => prefixes.push(e),
        }
    }
    // A prefix reaches only its own major version, so the newest exact entry wins over
    // prefixes of older majors.
    if let Some((id, _)) = exact
        .iter()
        .max_by_key(|(_, v)| *v)
        .filter(|(_, (major, _))| {
            prefixes
                .iter()
                .all(|e| crate::advisor::version(e).is_some_and(|(m, _)| m < *major))
        })
    {
        return Ok(Some(id.clone()));
    }
    let permits = |m: &str| {
        entries
            .iter()
            .any(|e| m == e || m.starts_with(&format!("{e}-")))
    };
    match recorded {
        Some(r) if permits(&r) => Ok(Some(r)),
        _ => Err(format!(
            "availableModels permits only {} of the {family} family, so which version {alias} runs is unknown",
            entries.join(", ")
        )),
    }
}

/// The model the latest main session ran most, so a side request on a small model, such
/// as a title, does not stand for the session's own.
pub(crate) fn latest_model<'a>(requests: &[&'a Request]) -> Option<&'a str> {
    let main = || {
        requests
            .iter()
            .filter(|r| r.agent == Agent::Main && r.model.is_some())
    };
    let session = &main().max_by_key(|r| r.time)?.session;
    let mut counts: IndexMap<&str, usize> = IndexMap::default();
    for r in main().filter(|r| &r.session == session) {
        *counts.entry(r.model.as_deref()?).or_default() += 1;
    }
    // The first seen wins a tie.
    counts
        .iter()
        .rev()
        .max_by_key(|(_, n)| **n)
        .map(|(model, _)| *model)
}

/// What a level owner ends with when no setting names a level.
pub(crate) const MODEL_DEFAULT: &str = " (the model's default)";

/// The model owner when no setting names the model.
pub(crate) const RECORDED: &str = "the latest recorded main-session model";

/// Follows a `model` owner whose value is null, which falls back to the recorded model.
pub(crate) const NULL_MODEL: &str = " (null, so the latest recorded main-session model)";

/// Whether `model_owner` takes the model from the latest session rather than a setting.
pub(crate) fn recorded(model_owner: &str) -> bool {
    model_owner == RECORDED || model_owner.ends_with(NULL_MODEL)
}

/// Why the main-session default is unknown when nothing names or recorded a model.
pub(crate) const NO_MODEL: &str =
    "no setting names the model and no main-session request recorded one";

/// Why it is unknown when only requests whose owner T3 could not settle recorded one.
pub(crate) const UNSETTLED_MODEL: &str = "no setting names the model, and the main-session requests that recorded one may be a T3 thread's, since T3 could not settle their owner";

/// A Claude level setting's value: a string Claude Code accepts there, or an error.
fn claude_level<'a>(
    value: &'a Value,
    key: &str,
    file: &str,
    max: bool,
) -> Result<&'a str, ScanError> {
    match value.as_str() {
        Some(level) if rank(level).is_some() && (max || level != "max") => Ok(level),
        _ => Err(invalid(format!("invalid {key}"), file)),
    }
}

/// The `modelSettings` entry in `config` for a canonical model, and its key.
fn model_entry<'a>(
    config: &'a Map<String, Value>,
    model: &str,
) -> Option<(&'a str, &'a Map<String, Value>)> {
    members(config.get("modelSettings"))
        .iter()
        .find(|(key, _)| claude_canonical(key).as_deref() == Some(model))
        .map(|(key, entry)| (key.as_str(), members(Some(entry))))
}

/// The first Claude Code that honors a managed `lockedEffortLevel`.
pub(crate) const LOCKED_EFFORT: crate::version::Needs = crate::version::Needs::claude(1, 340);

/// The key a managed policy locks the effort level with.
pub(crate) const LOCK_KEY: &str = "lockedEffortLevel";
/// How an unresolved level whose managed lock can't be ruled out begins.
pub(crate) const LOCK_UNKNOWN: &str = "whether a managed policy locks the level is unknown:";

/// A managed `lockedEffortLevel` that discovery established applies: its value and the
/// managed file that sets it.
#[derive(Clone, Copy, Debug)]
pub struct Lock<'a> {
    pub value: &'a Value,
    pub file: &'a str,
}

/// What decides a Claude profile's default effort.
pub struct ClaudeInput<'a> {
    /// The settings files it reads, lowest precedence first.
    pub scopes: &'a [SettingsScope<'a>],
    /// The user's own settings file.
    pub user_file: &'a str,
    pub env: &'a Env,
    /// The model the latest main session ran most.
    pub recorded: Option<&'a str>,
    /// A managed `lockedEffortLevel` that discovery established applies.
    pub lock: Option<Lock<'a>>,
    /// The `availableModels` allowlist, which picks the version a family alias runs as.
    pub allowlist: Option<&'a Allowlist>,
}

/// Resolve a Claude profile's default effort as Claude Code's model configuration docs give
/// it: `CLAUDE_CODE_EFFORT_LEVEL`, then the settings files, then the model's own default,
/// lowered to a supported level and the lowest `maxEffortLevel`. A managed `lock` replaces
/// that level, and only its own file's caps lower it, as Claude Code 2.1.340 sends it.
pub fn claude_effort(input: &ClaudeInput<'_>) -> Result<EffortControl, ScanError> {
    let ClaudeInput {
        scopes,
        user_file,
        env,
        recorded,
        lock,
        allowlist,
    } = *input;
    // Claude Code accepts `low` to `xhigh` here and ignores anything else with a warning.
    let lock = lock
        .map(|l| claude_level(l.value, LOCK_KEY, l.file, false).map(|level| (level, l.file)))
        .transpose()?;
    let environment = scoped_environment(scopes, env);
    // The model: ANTHROPIC_MODEL, then the highest settings file's `model`, then the session.
    let (named, model_owner) = match environment.values.get("ANTHROPIC_MODEL") {
        Some(Value::String(m)) => (
            Some(m.as_str()),
            environment.owners["ANTHROPIC_MODEL"].clone(),
        ),
        _ => match highest(scopes, "model") {
            Some((Value::String(m), file)) => (Some(m.as_str()), format!("{file}:model")),
            // A null outranks the files below it, so it owns the model the session falls back to.
            Some((Value::Null, file)) => (recorded, format!("{file}:model{NULL_MODEL}")),
            None => (recorded, RECORDED.to_string()),
            Some((_, file)) => return Err(invalid("invalid model", file)),
        },
    };
    let recorded_canonical = recorded.and_then(claude_canonical);
    let (model, unknown) = match named {
        None => (None, None),
        Some(m) => match claude_alias_family(m) {
            Some(Some(family)) => {
                match alias_model(m, family, recorded_canonical.clone(), allowlist) {
                    Ok(model) => (model, None),
                    Err(why) => (None, Some(why)),
                }
            }
            // `default` names whichever model Claude Code picks; the latest session shows it.
            Some(None) => (recorded_canonical.clone(), None),
            None => (claude_canonical(m), None),
        },
    };
    let mut control = claude_on(
        scopes,
        user_file,
        &environment,
        lock,
        model,
        named,
        model_owner.clone(),
    )?;
    if let Some(why) = unknown {
        control.unresolved = Some(why);
    }
    let (pick, _) = pick(Harness::Claude).expect("Kixel picks a Claude default");
    if control.unresolved.is_none() && control.model.as_deref() != Some(pick.0) {
        // A setting only the pick reads, such as an invalid level in its own `modelSettings`
        // row, leaves the pick unresolved: the current default reads none of it.
        let mut picked = match claude_on(
            scopes,
            user_file,
            &environment,
            lock,
            Some(pick.0.into()),
            Some(pick.0),
            model_owner.clone(),
        ) {
            Ok(picked) => picked,
            Err(error) => {
                let file = error
                    .location
                    .map_or_else(|| user_file.to_string(), |l| l.file.to_string());
                EffortControl {
                    model: Some(pick.0.into()),
                    model_owner,
                    level: None,
                    unresolved: Some(format!(
                        "{} in {file}, which only {} reads",
                        error.message, pick.0
                    )),
                    owner: file,
                    effective: None,
                    lowered: None,
                    caps: vec![],
                    default: None,
                    picked: None,
                    provider: None,
                }
            }
        };
        // A `[1m]` context window carries over to the pick, as the edit names it.
        if named.is_some_and(|m| m.trim().to_ascii_lowercase().ends_with("[1m]")) {
            picked.model = Some(format!("{}[1m]", pick.0));
        }
        control.picked = Some(Box::new(picked));
    }
    // Claude Platform on AWS and on Google Cloud take Anthropic's own model IDs.
    control.provider = crate::controls::claude_provider(&environment)
        .map(|p| p.pricing)
        .filter(|p| *p != "anthropic")
        .map(String::from);
    Ok(control)
}

/// A Claude profile's default effort on `model`, which `named` names in the settings or
/// `model_owner` records, under a managed `lock` level set in its file; `unresolved` says
/// why when it cannot be resolved.
fn claude_on(
    scopes: &[SettingsScope],
    user_file: &str,
    environment: &ScopedEnvironment,
    lock: Option<(&str, &str)>,
    model: Option<String>,
    named: Option<&str>,
    model_owner: String,
) -> Result<EffortControl, ScanError> {
    let unknown =
        |model: Option<String>, model_owner: String, owner: String, why: String| EffortControl {
            model,
            model_owner,
            level: None,
            owner,
            effective: None,
            lowered: None,
            caps: vec![],
            default: None,
            unresolved: Some(why),
            picked: None,
            provider: None,
        };
    let variable = "CLAUDE_CODE_EFFORT_LEVEL";
    let pinned = environment.values.get(variable);
    let pinned_owner = environment
        .owners
        .get(variable)
        .cloned()
        .unwrap_or_default();
    let default_owner =
        |model: &str| format!("{user_file}:modelSettings.{model}.effortLevel{MODEL_DEFAULT}");
    let Some(model) = model else {
        let why = match named {
            None => NO_MODEL.to_string(),
            Some(m) => {
                format!("the model {m} cannot be resolved to a model in Claude Code's effort table")
            }
        };
        let owner = if pinned.is_some() {
            pinned_owner
        } else {
            user_file.to_string()
        };
        return Ok(unknown(None, model_owner, owner, why));
    };
    let Some(support) = claude_model(&model) else {
        return Ok(unknown(
            Some(model.clone()),
            model_owner,
            default_owner(&model),
            format!(
                "{model} is not in Claude Code's effort table, so its levels and default are unknown"
            ),
        ));
    };
    let Some(support) = support else {
        return Ok(EffortControl {
            lowered: Some(format!("{model} takes no effort level")),
            unresolved: None,
            ..unknown(
                Some(model.clone()),
                model_owner,
                default_owner(&model),
                String::new(),
            )
        });
    };
    // The level: a managed lock, then the environment variable, then the highest file that
    // sets one for this model, then the model's default.
    let (level, owner) = match (lock, pinned) {
        (Some((level, file)), _) => (level, format!("{file}:{LOCK_KEY}")),
        (None, Some(value)) => match value.as_str() {
            Some("auto" | "unset") => ("auto", pinned_owner),
            Some(level) if rank(level).is_some() => (level, pinned_owner),
            _ => {
                return Err(match pinned_owner.split_once(":env.") {
                    Some((file, _)) => invalid(format!("invalid {variable}"), file),
                    None => ScanError::new(format!("invalid {variable}")),
                });
            }
        },
        (None, None) => {
            let mut found = None;
            for scope in scopes.iter().rev() {
                if let Some((key, entry)) = model_entry(scope.config, &model)
                    && let Some(value) = entry.get("effortLevel")
                {
                    let level =
                        claude_level(value, "modelSettings effortLevel", scope.file, false)?;
                    found = Some((
                        level,
                        format!("{}:modelSettings.{key}.effortLevel", scope.file),
                    ));
                    break;
                }
                // The user's own top-level level is the older form, which newer models ignore.
                if let Some(value) = scope.config.get("effortLevel")
                    && (scope.file != user_file || support.legacy_user_level)
                {
                    let level = claude_level(value, "effortLevel", scope.file, false)?;
                    found = Some((level, format!("{}:effortLevel", scope.file)));
                    break;
                }
            }
            found.unwrap_or((support.default, default_owner(&model)))
        }
    };
    // Every cap a scope sets for this model, where a model's own entry replaces its file's;
    // the lowest applies. Under a lock only the managed file's caps still lower it.
    let mut caps: Vec<Owned> = vec![];
    let mut cap: Option<(&str, String)> = None;
    for scope in scopes
        .iter()
        .filter(|s| lock.is_none_or(|(_, file)| s.file == file))
    {
        let entry = model_entry(scope.config, &model);
        let (value, key) =
            match entry.and_then(|(key, e)| e.get("maxEffortLevel").map(|v| (v, key))) {
                Some((value, key)) => (value, format!("modelSettings.{key}.maxEffortLevel")),
                None => match scope.config.get("maxEffortLevel") {
                    Some(value) => (value, "maxEffortLevel".to_string()),
                    None => continue,
                },
            };
        let value = claude_level(value, "maxEffortLevel", scope.file, true)?;
        if value == "max" {
            continue;
        }
        let owner = format!("{}:{key}", scope.file);
        if cap.as_ref().is_none_or(|(c, _)| rank(value) < rank(c)) {
            cap = Some((value, owner.clone()));
        }
        caps.push(Owned {
            value: value.into(),
            owner,
        });
    }
    let supported = |level: &'static str| -> &'static str {
        if level == "xhigh" && !support.xhigh {
            "high"
        } else {
            level
        }
    };
    let as_static = |level: &str| LEVELS[rank(level).expect("validated level")];
    let (effective, lowered) = if level == "auto" {
        match &cap {
            // Below a cap, Claude Code still sends its own default, lowered to the cap.
            Some((c, owner)) => {
                let default = supported(support.default);
                (
                    if rank(c) < rank(default) {
                        as_static(c)
                    } else {
                        default
                    },
                    Some(format!(
                        "{owner} applies, so Claude Code sends the model's default lowered to that cap"
                    )),
                )
            }
            None => ("auto", None),
        }
    } else {
        let mut effective = supported(as_static(level));
        let mut lowered = (effective != level)
            .then(|| format!("{model} has no {level}, so it runs at {effective}"));
        if let Some((c, owner)) = &cap
            && rank(c) < rank(effective)
        {
            effective = as_static(c);
            lowered = Some(format!("{owner} caps it at {c}"));
        }
        (effective, lowered)
    };
    Ok(EffortControl {
        model: Some(model),
        model_owner,
        level: Some(level.into()),
        owner,
        effective: Some(effective.into()),
        lowered,
        caps,
        default: Some(support.default.into()),
        unresolved: None,
        picked: None,
        provider: None,
    })
}

/// One Codex model's reasoning levels from Codex's model catalog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodexModel {
    pub default: String,
}

/// Codex's cached model catalog, `models_cache.json` in its home, by model slug; None when it
/// cannot be read.
pub fn codex_catalog(root: &str) -> Option<IndexMap<String, CodexModel>> {
    let path = std::path::Path::new(root).join("models_cache.json");
    let text = crate::safe::read_regular_capped(path, crate::safe::MAX_CONFIG_BYTES).ok()?;
    let value: Value = serde_json::from_slice(&text).ok()?;
    let mut catalog = IndexMap::default();
    for m in value.get("models")?.as_array()? {
        let (Some(slug), Some(default)) = (
            m.get("slug").and_then(Value::as_str),
            m.get("default_reasoning_level").and_then(Value::as_str),
        ) else {
            continue;
        };
        catalog.insert(
            slug.to_string(),
            CodexModel {
                default: default.into(),
            },
        );
    }
    Some(catalog)
}

/// Settings that apply specifically to new local Codex threads.
pub(crate) fn new_thread(config: &Map<String, Value>) -> &Map<String, Value> {
    members(members(config.get("models")).get("new_thread"))
}

/// Search every layer for the new-thread field before considering any top-level value.
fn codex_field(scopes: &[SettingsScope], key: &str) -> Result<Option<Owned>, ScanError> {
    let nested = scopes
        .iter()
        .rev()
        .find_map(|s| new_thread(s.config).get(key).map(|v| (v, s.file)));
    let prefix = if nested.is_some() {
        "models.new_thread."
    } else {
        ""
    };
    let Some((value, file)) = nested.or_else(|| highest(scopes, key)) else {
        return Ok(None);
    };
    Ok(Some(Owned {
        value: value
            .as_str()
            .ok_or_else(|| invalid(format!("invalid {prefix}{key}"), file))?
            .into(),
        owner: format!("{file}:{prefix}{key}"),
    }))
}

/// Resolve a native Codex thread's saved defaults, falling back to the recorded model
/// and the catalog's effort for the resulting model.
pub fn codex_effort(
    scopes: &[SettingsScope],
    user_file: &str,
    catalog: Option<&IndexMap<String, CodexModel>>,
    recorded: Option<&str>,
) -> Result<EffortControl, ScanError> {
    let (model, model_owner) = match codex_field(scopes, "model")? {
        Some(Owned { value, owner }) => (Some(value), owner),
        None => (recorded.map(String::from), RECORDED.to_string()),
    };
    let mut control = codex_on(scopes, user_file, catalog, model, model_owner.clone())?;
    let (pick, _) = pick(Harness::Codex).expect("Kixel picks a Codex default");
    if control.unresolved.is_none() && control.model.as_deref() != Some(pick.0) {
        let picked = codex_on(scopes, user_file, catalog, Some(pick.0.into()), model_owner)?;
        control.picked = Some(Box::new(picked));
    }
    // Codex's built-in OpenAI provider takes OpenAI's model IDs.
    control.provider = highest(scopes, "model_provider")
        .and_then(|(value, _)| crate::safe::label(value))
        .filter(|p| p != "openai");
    Ok(control)
}

/// A Codex profile's default effort on `model`, which `model_owner` names.
fn codex_on(
    scopes: &[SettingsScope],
    user_file: &str,
    catalog: Option<&IndexMap<String, CodexModel>>,
    model: Option<String>,
    model_owner: String,
) -> Result<EffortControl, ScanError> {
    let key = "model_reasoning_effort";
    let default = model
        .as_deref()
        .and_then(|m| catalog.and_then(|c| c.get(m)))
        .map(|m| m.default.clone());
    let (level, owner) = match codex_field(scopes, key)? {
        Some(Owned { value, owner }) => (Some(value), owner),
        None => (default.clone(), format!("{user_file}:{key}{MODEL_DEFAULT}")),
    };
    let unresolved = level.is_none().then(|| match (&model, catalog) {
        (None, _) => NO_MODEL.to_string(),
        (Some(_), None) => "model_reasoning_effort is unset and Codex's model catalog, models_cache.json, cannot be read for the model's default".to_string(),
        (Some(m), Some(_)) => format!("model_reasoning_effort is unset and Codex's model catalog does not list {m}"),
    });
    Ok(EffortControl {
        model,
        model_owner,
        effective: level.clone(),
        level,
        owner,
        lowered: None,
        caps: vec![],
        default,
        unresolved,
        picked: None,
        provider: None,
    })
}

/// Inputs for the effort checks.
pub struct EffortInput<'a> {
    pub scan: &'a Scan,
    pub catalog: &'a Catalog,
    /// The explicit window start; None uses each profile's first request.
    pub since: Option<Millis>,
    /// The window end.
    pub now: Millis,
}

/// One line per profile with a resolved control.
pub fn effort_checks(input: &EffortInput<'_>) -> Vec<EffortCheck> {
    let owner = |p: &Profile| {
        let e = p.effort.as_ref().expect("filtered on an effort control");
        // One owner can resolve to different levels on different recorded models.
        // The pick's own level can come from a file one profile reads and another does not.
        let picked = e
            .picked
            .as_ref()
            .map(|p| (&p.model, &p.owner, &p.level, &p.effective, &p.caps));
        // Caps and the provider each change the edit the line's card offers.
        format!(
            "{}\n{}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{picked:?}",
            e.owner, e.model_owner, e.model, e.level, e.effective, e.unresolved, e.caps, e.provider
        )
    };
    let controlled = input.scan.profiles.iter().filter(|p| p.effort.is_some());
    crate::rows::groups(controlled, owner)
        .iter()
        .map(|line| check(input, line, line.lead.effort.as_ref().expect("a control")))
        .collect()
}

fn check(
    input: &EffortInput<'_>,
    line: &crate::rows::Group<'_>,
    control: &EffortControl,
) -> EffortCheck {
    let profile = line.lead;
    let requests: Vec<&Request> = input
        .scan
        .requests
        .iter()
        .filter(|r| {
            r.agent == Agent::Main
                && r.harness == profile.harness
                && line.covers(&r.profiles)
                && input.since.is_none_or(|s| r.time >= s)
        })
        .collect();
    // Requests and their cost by recorded model and effort.
    type Pair<'a> = (Option<&'a str>, Option<&'a str>);
    let mut groups: IndexMap<Pair<'_>, (u64, Sum, Sample)> = IndexMap::default();
    let mut all = Sample::default();
    for r in &requests {
        let (n, sum, sample) = groups
            .entry((r.model.as_deref(), r.effort.as_deref()))
            .or_insert_with(|| (0, Sum::new(), Sample::default()));
        let cost = price_request(input.catalog, r);
        *n += 1;
        sample.add_cost(&cost);
        all.add_cost(&cost);
        sum.add(&cost);
    }
    let mut runs: Vec<EffortRun> = groups
        .into_iter()
        .map(|((model, effort), (requests, sum, sample))| EffortRun {
            model: model.map(String::from),
            effort: effort.map(String::from),
            requests,
            cost: sum.cost(),
            estimate: sample.estimate(requests),
        })
        .collect();
    let estimate = all.estimate(requests.len() as u64);
    runs.sort_by_key(|r| Reverse(r.requests));
    let effective = control
        .unresolved
        .is_none()
        .then(|| control.effective.clone())
        .flatten();
    // No level can be weighed against another, so a known one has no verdict.
    let action = if control.unresolved.is_some() {
        Action::Advisory
    } else {
        Action::Keep
    };
    let session = match profile.harness {
        // Antigravity's `/effort` saves the default; only `--effort` is the session's own.
        Harness::Antigravity => {
            "a model or effort picked for a session with --model or --effort outranks the saved default; the recorded efforts show what ran"
        }
        _ => {
            "a level picked in a session, such as with /effort or --effort, outranks the saved default and is not recorded; the recorded efforts show what ran"
        }
    };
    let mut uncertainty = vec![
        "a different effort changes the output tokens, so its cost is not repriced".to_string(),
        session.to_string(),
    ];
    if let Some(why) = &control.unresolved {
        uncertainty.push(why.clone());
    }
    let enterprise = profile.harness == Harness::Claude && profile.provider.is_none();
    if enterprise {
        uncertainty.push("a Claude Enterprise per-role effort cap, which no local file records, could lower the level further".into());
    }
    EffortCheck {
        base: CheckBase {
            profile: profile.id.clone(),
            profiles: line.ids.clone(),
            history_profiles: vec![],
            evidence: Evidence::Estimated,
            action,
            current: effective,
            recommended: None,
            owner: control.owner.clone(),
            since: input.since.or(requests.iter().map(|r| r.time).min()),
            until: Some(input.now),
            window_basis: if input.since.is_none() {
                "available selected usage"
            } else {
                "explicit --since"
            }
            .into(),
            baseline: "the recorded main-session requests by model and effort".into(),
            requests: requests.len() as u64,
            coverage: None,
            savings_usd: None,
            margin: None,
            monthly_savings_usd: None,
            break_even: None,
            assumptions: vec![
                "the current default is applied to the whole window; a level picked in a session is shown only by the recorded efforts".into(),
            ],
            uncertainty,
            sources: match profile.harness {
                Harness::Antigravity => crate::antigravity::EFFORT_SOURCES.map(String::from).into(),
                _ => SOURCES.map(String::from).into(),
            },
            upgrade: None,
        },
        harness: profile.harness,
        control: control.clone(),
        enterprise,
        runs,
        estimate,
    }
}

#[cfg(test)]
mod test;
