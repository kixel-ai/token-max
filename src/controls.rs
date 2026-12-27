//! Resolve current settings files and environments into controls with explicit owners.

use crate::collections::{HashMap, IndexMap};
use crate::owner::{Note, SettingOwner, Site};

use serde_json::{Map, Value};

use crate::model::{
    BackgroundControl, BackgroundFeature, BashCapControl, CompactionControls, EventKind, Harness,
    IdleAttribution, IdleControl, Inbound, InboundControl, Location, MemoryControl, Millis,
    PercentOverride, RetentionControl, Scan, SpeedControl, TunedTrigger, TunedWindow,
    WindowControl,
};
use crate::prices::premium_model;
use crate::safe::{MAX_SAFE_INTEGER, ScanError, object};
use crate::version::{Needs, Run, latest_runs, plain};

/// A process environment, from variable name to value.
pub type Env = Variables<String>;

/// Environment variables by name, holding only those some reader here reads, so a secret
/// such as `ANTHROPIC_API_KEY` never enters a scan: building or extending one drops any
/// other. Reading a variable no reader lists fails in debug builds, so a reader that forgets
/// to list one fails its tests rather than silently seeing it unset.
#[derive(Clone, Debug, PartialEq)]
pub struct Variables<V>(HashMap<String, V>);

impl<V> Default for Variables<V> {
    fn default() -> Self {
        Self(HashMap::default())
    }
}

impl<V> Variables<V> {
    /// Set `key` when a reader reads it, returning its earlier value; any other is dropped.
    pub fn insert(&mut self, key: String, value: V) -> Option<V> {
        match readable(&key) {
            true => self.0.insert(key, value),
            false => None,
        }
    }

    /// Unset `key`, returning its value.
    pub fn remove(&mut self, key: &str) -> Option<V> {
        self.0.remove(key)
    }

    /// The value of `key`, which a reader must list.
    pub fn get(&self, key: &str) -> Option<&V> {
        debug_assert!(readable(key), "{key} is read but no reader lists it");
        self.0.get(key)
    }

    /// Whether `key`, which a reader must list, is set.
    pub fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// Keep only the variables `keep` accepts.
    pub fn retain(&mut self, keep: impl FnMut(&String, &mut V) -> bool) {
        self.0.retain(keep);
    }
}

impl<V> std::ops::Deref for Variables<V> {
    type Target = HashMap<String, V>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<V> FromIterator<(String, V)> for Variables<V> {
    fn from_iter<I: IntoIterator<Item = (String, V)>>(iter: I) -> Self {
        let mut variables = Self::default();
        variables.extend(iter);
        variables
    }
}

impl<V> Extend<(String, V)> for Variables<V> {
    fn extend<I: IntoIterator<Item = (String, V)>>(&mut self, iter: I) {
        for (key, value) in iter {
            self.insert(key, value);
        }
    }
}

impl<V> IntoIterator for Variables<V> {
    type Item = (String, V);
    type IntoIter = std::collections::hash_map::IntoIter<String, V>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

impl<'a, V> IntoIterator for &'a Variables<V> {
    type Item = (&'a String, &'a V);
    type IntoIter = std::collections::hash_map::Iter<'a, String, V>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

/// The variables this module's readers read by name; the providers' and feature-flag
/// opt-outs' are in their own tables.
pub(crate) const VARIABLES: &[&str] = &[
    "ANTHROPIC_MODEL",
    "BASH_DEFAULT_TIMEOUT_MS",
    "BASH_MAX_TIMEOUT_MS",
    "CLAUDE_CODE_DISABLE_AGENT_PROGRESS_SUMMARIES",
    "CLAUDE_CODE_DISABLE_AUTO_MEMORY",
    "CLAUDE_CODE_DISABLE_FAST_MODE",
    "CLAUDE_CODE_ENABLE_AWAY_SUMMARY",
    "CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION",
    "CLAUDE_CODE_GOAL_CHECKIN_MINUTES",
    "CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS",
];

/// Whether some reader reads the environment variable `key`: every reader's table, so
/// the allowlist can't drift from what the readers read.
pub(crate) fn readable(key: &str) -> bool {
    let tables: [&[&str]; 8] = [
        VARIABLES,
        crate::discovery::VARIABLES,
        crate::advisor::VARIABLES,
        crate::effort::VARIABLES,
        crate::subagents::VARIABLES,
        crate::opencode::VARIABLES,
        crate::antigravity::VARIABLES,
        crate::t3::ENVIRONMENT,
    ];
    tables.iter().any(|table| table.contains(&key))
        || window_environment(key)
        || CLAUDE_PROVIDERS.iter().any(|p| p.variable == key)
        || CLAUDE_FLAGS_OFF.iter().any(|(k, _)| *k == key)
}

/// One parsed settings file; scopes are listed lowest precedence first.
#[derive(Clone, Copy, Debug)]
pub struct SettingsScope<'a> {
    pub config: &'a Map<String, Value>,
    pub file: &'a str,
}

/// Settings environments merged in precedence order, with each effective key's owner; like
/// [`Env`], only the variables some reader reads.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScopedEnvironment {
    pub values: Variables<Value>,
    pub owners: HashMap<String, SettingOwner>,
}

impl ScopedEnvironment {
    /// Whether a variable is exactly this string; settings may hold other JSON types.
    pub(crate) fn is(&self, key: &str, text: &str) -> bool {
        matches!(self.values.get(key), Some(Value::String(s)) if s == text)
    }
}

/// The setting's value at `key` in the highest scope that sets it, with that scope.
pub(crate) fn highest<'a>(scopes: &[SettingsScope<'a>], key: &str) -> Option<(&'a Value, &'a str)> {
    scopes
        .iter()
        .rev()
        .find_map(|s| s.config.get(key).map(|v| (v, s.file)))
}

/// Settings that apply specifically to new local Codex threads.
pub(crate) fn new_thread(config: &Map<String, Value>) -> &Map<String, Value> {
    members(members(config.get("models")).get("new_thread"))
}

/// The configured value, file and path. A new-thread field in any layer wins
/// over every top-level value, independently for model and effort.
pub(crate) fn codex_default<'a>(
    scopes: &[SettingsScope<'a>],
    key: &str,
) -> Option<(&'a Value, &'a str, String)> {
    scopes
        .iter()
        .rev()
        .find_map(|s| {
            new_thread(s.config)
                .get(key)
                .map(|v| (v, s.file, format!("models.new_thread.{key}")))
        })
        .or_else(|| highest(scopes, key).map(|(v, file)| (v, file, key.into())))
}

/// A settings error on the first line of the file that supplied the value.
pub(crate) fn invalid(message: impl Into<String>, file: &str) -> ScanError {
    ScanError::at(
        message,
        Location {
            file: file.into(),
            line: 1,
        },
    )
}

/// An object member, treating absence and non-objects as empty like `object(value)`.
pub(crate) fn members(value: Option<&Value>) -> &Map<String, Value> {
    object(value.unwrap_or(&Value::Null))
}

/// An integral number, float or not, of magnitude at most 2^53 - 1.
fn safe_integer(value: &Value) -> Option<i64> {
    let n = value.as_f64()?;
    (n.fract() == 0.0 && n.abs() <= MAX_SAFE_INTEGER as f64).then_some(n as i64)
}

/// A value as text: absent is "undefined", arrays join with commas and nulls in them as empty,
/// objects are "[object Object]".
pub(crate) fn js_string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => crate::exposure::number(n),
        Some(Value::String(s)) => s.clone(),
        // Array holes and nulls join as empty strings.
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_string(Some(other)),
            })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

/// Merge terminal environment with settings taking precedence, preserving each effective key's owner.
pub fn scoped_environment(scopes: &[SettingsScope], env: &Env) -> ScopedEnvironment {
    let mut result = ScopedEnvironment::default();
    for (key, value) in env {
        result
            .values
            .insert(key.clone(), Value::String(value.clone()));
        result.owners.insert(key.clone(), SettingOwner::env(key));
    }
    for scope in scopes {
        // A settings file's `env` block may hold a credential, which no reader needs.
        for (key, value) in members(scope.config.get("env"))
            .iter()
            .filter(|(k, _)| readable(k))
        {
            result.values.insert(key.clone(), value.clone());
            result.owners.insert(
                key.clone(),
                SettingOwner::key(scope.file, format!("env.{key}")),
            );
        }
    }
    result
}

/// Resolve native idle settings in precedence order, retaining invalid environment values as unknown.
pub fn idle_controls(scopes: &[SettingsScope], env: &Env) -> Result<IdleControl, ScanError> {
    let first = scopes.first().map_or("settings.json", |s| s.file);
    let mut value = true;
    let mut owner = SettingOwner::key(first, "idleCompaction");
    let mut auto_compact = true;
    let mut threshold = Some(200_000);
    let mut threshold_owner =
        SettingOwner::env("CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS").with(Note::Default);
    let environment = scoped_environment(scopes, env);
    for scope in scopes {
        for key in ["idleCompaction", "autoCompactEnabled"] {
            let Some(setting) = scope.config.get(key) else {
                continue;
            };
            let Value::Bool(setting) = *setting else {
                return Err(invalid(format!("invalid {key}"), scope.file));
            };
            if key == "idleCompaction" {
                value = setting;
                owner = SettingOwner::key(scope.file, key);
            } else {
                auto_compact = setting;
            }
        }
    }
    if auto_compact_disabled(&environment) {
        auto_compact = false;
    }
    let key = "CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS";
    if let Some(setting) = environment.values.get(key) {
        threshold_owner = environment.owners[key].clone();
        let text = js_string(Some(setting));
        threshold = if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) {
            text.parse::<f64>()
                .ok()
                .filter(|n| *n > 0.0 && *n <= MAX_SAFE_INTEGER as f64)
                .map(|n| (n as i64).max(100_000))
        } else {
            None
        };
    }
    Ok(IdleControl {
        value: Some(value),
        owner,
        threshold,
        threshold_owner,
        auto_compact: Some(auto_compact),
        reason: if threshold.is_none() {
            "idle threshold environment value is invalid or unsupported"
        } else {
            "current native files and active-profile environment; unrecorded launch overrides remain outside observed ownership"
        }
        .into(),
        resolved: threshold.is_some(),
        ttl: None,
        compaction: None,
    })
}

fn auto_compact_disabled(environment: &ScopedEnvironment) -> bool {
    environment.is("DISABLE_AUTO_COMPACT", "1") || environment.is("DISABLE_COMPACT", "1")
}

/// A boolean environment value in the forms Claude Code accepts; None for anything else.
pub(crate) fn env_flag(value: &Value) -> Option<bool> {
    match js_string(Some(value)).trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// The last scope's boolean at a dotted key, with its file; an error for any other type.
fn scoped_bool<'a>(
    scopes: &[SettingsScope<'a>],
    key: &str,
) -> Result<Option<(bool, &'a str)>, ScanError> {
    let mut result = None;
    for scope in scopes {
        let mut parts = key.split('.');
        let mut row = parts.next().and_then(|part| scope.config.get(part));
        for part in parts {
            row = row.and_then(|r| r.as_object()?.get(part));
        }
        match row {
            None => {}
            Some(Value::Bool(b)) => result = Some((*b, scope.file)),
            Some(_) => return Err(invalid(format!("invalid {key}"), scope.file)),
        }
    }
    Ok(result)
}

/// A cloud provider Claude Code can send requests to instead of Anthropic's API.
pub(crate) struct ClaudeProvider {
    /// The variable that selects it, read as a boolean.
    pub variable: &'static str,
    /// Its name in Claude Code's docs.
    pub name: &'static str,
    /// The models.dev provider whose prices it bills at, `anthropic` where Anthropic runs it.
    pub pricing: &'static str,
}

/// Claude Code's providers other than Anthropic's API, the first selected one winning.
pub(crate) const CLAUDE_PROVIDERS: [ClaudeProvider; 6] = [
    ClaudeProvider {
        variable: "CLAUDE_CODE_USE_BEDROCK",
        name: "Amazon Bedrock",
        pricing: "amazon-bedrock",
    },
    ClaudeProvider {
        variable: "CLAUDE_CODE_USE_MANTLE",
        name: "Amazon Bedrock's Mantle endpoint",
        pricing: "amazon-bedrock",
    },
    ClaudeProvider {
        variable: "CLAUDE_CODE_USE_VERTEX",
        name: "Google Cloud's Agent Platform",
        pricing: "google-vertex-anthropic",
    },
    ClaudeProvider {
        variable: "CLAUDE_CODE_USE_FOUNDRY",
        name: "Microsoft Foundry",
        pricing: "azure",
    },
    ClaudeProvider {
        variable: "CLAUDE_CODE_USE_ANTHROPIC_AWS",
        name: "Claude Platform on AWS",
        pricing: "anthropic",
    },
    ClaudeProvider {
        variable: "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
        name: "Claude Models on Google Cloud",
        pricing: "anthropic",
    },
];

/// The provider `environment` sends Claude Code's requests to; None for Anthropic's API, which
/// a custom ANTHROPIC_BASE_URL (a gateway or proxy) still speaks.
pub(crate) fn claude_provider(environment: &ScopedEnvironment) -> Option<&'static ClaudeProvider> {
    CLAUDE_PROVIDERS
        .iter()
        .find(|p| environment.values.get(p.variable).and_then(env_flag) == Some(true))
}

/// Variables that stop Claude Code fetching its feature flags, and whether any non-empty value
/// does, even `0`, rather than only a true one.
pub(crate) const CLAUDE_FLAGS_OFF: [(&str, bool); 5] = [
    ("DISABLE_TELEMETRY", true),
    ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", true),
    ("DO_NOT_TRACK", false),
    ("CLAUDE_CODE_DISABLE_FEATURE_FLAGS", false),
    ("DISABLE_GROWTHBOOK", false),
];

/// The variable that stops Claude Code fetching its feature flags in `environment`, an opt-out
/// before a provider; None when it fetches them.
pub(crate) fn claude_flags_off(environment: &ScopedEnvironment) -> Option<&'static str> {
    CLAUDE_FLAGS_OFF
        .iter()
        .find(|(key, any)| match environment.values.get(key) {
            Some(v) if *any => !js_string(Some(v)).is_empty(),
            Some(v) => env_flag(v) == Some(true),
            None => false,
        })
        .map(|(key, _)| *key)
        .or_else(|| claude_provider(environment).map(|p| p.variable))
}

/// Turns off subagent progress summaries when true, from Claude Code 2.1.318.
pub(crate) const PROGRESS_SUMMARIES_OFF: &str = "CLAUDE_CODE_DISABLE_AGENT_PROGRESS_SUMMARIES";

/// Environment variables that can change background generation or its feature-flag gate.
pub(crate) fn claude_background_env() -> impl Iterator<Item = &'static str> {
    [
        "CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION",
        "CLAUDE_CODE_ENABLE_AWAY_SUMMARY",
        "CLAUDE_CODE_GOAL_CHECKIN_MINUTES",
        PROGRESS_SUMMARIES_OFF,
    ]
    .into_iter()
    .chain(CLAUDE_FLAGS_OFF.iter().map(|(key, _)| *key))
    .chain(CLAUDE_PROVIDERS.iter().map(|p| p.variable))
}

/// Resolve Claude background controls in terminal precedence, including settings env over shell.
pub fn claude_background(
    scopes: &[SettingsScope],
    env: &Env,
) -> Result<Vec<BackgroundControl>, ScanError> {
    let first = scopes.first().map_or("settings.json", |s| s.file);
    let environment = scoped_environment(scopes, env);
    let flags = claude_flags_off(&environment).is_none();
    let environment_off = |variable: &str, off: &str| match environment
        .owners
        .get(variable)
        .and_then(SettingOwner::setting)
    {
        Some((file, _)) => (
            format!("\"env\": {{\"{variable}\": \"{off}\"}}"),
            Some(file.to_string()),
        ),
        None => (format!("{variable}={off}"), None),
    };
    let reason = "current terminal settings and active-profile environment applied to history; historical files, --settings, --setting-sources, /cd environment carry-over and hosted launch overrides are not recorded";
    let toggle = |feature, key: &str, variable: &str, off: &str| {
        let forced = environment.values.get(variable).and_then(env_flag);
        let (value, owner, file) = match forced {
            Some(value) => (value, environment.owners[variable].clone(), None),
            None => match scoped_bool(scopes, key)? {
                Some((value, file)) => (value, SettingOwner::key(file, key), Some(file)),
                None => (
                    true,
                    SettingOwner::key(first, key).with(Note::Default),
                    Some(first),
                ),
            },
        };
        Ok::<_, ScanError>((
            BackgroundControl {
                feature,
                value: Some(value),
                reason: reason.into(),
                scope: None,
                owner,
                off: file.map_or_else(
                    || environment_off(variable, off).0,
                    |_| format!("\"{key}\": false"),
                ),
                off_file: file
                    .map(String::from)
                    .or_else(|| environment_off(variable, off).1),
            },
            forced.is_some(),
        ))
    };
    let (mut suggestions, forced) = toggle(
        BackgroundFeature::PromptSuggestions,
        "promptSuggestionEnabled",
        "CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION",
        "false",
    )?;
    if !flags && !forced {
        suggestions.value = Some(false);
        suggestions.owner.notes.push(Note::WithoutFlags);
    }
    let (recaps, _) = toggle(
        BackgroundFeature::SessionRecaps,
        "awaySummaryEnabled",
        "CLAUDE_CODE_ENABLE_AWAY_SUMMARY",
        "0",
    )?;
    let variable = "CLAUDE_CODE_GOAL_CHECKIN_MINUTES";
    // Whole minutes up to a week in plain digits; Claude Code treats anything else as unset.
    let minutes = environment.values.get(variable).and_then(|v| {
        let text = js_string(Some(v));
        if text.is_empty() || text.len() > 5 || !text.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        text.parse::<i64>().ok().filter(|&n| n <= 10_080)
    });
    let goal = BackgroundControl {
        feature: BackgroundFeature::GoalCheckIns,
        value: Some(minutes != Some(0)),
        reason: reason.into(),
        scope: None,
        owner: match minutes {
            Some(_) => environment.owners[variable].clone(),
            None if environment.values.contains_key(variable) => environment.owners[variable]
                .clone()
                .with(Note::InvalidDefault),
            None => SettingOwner::env(variable).with(Note::Default),
        },
        off: environment_off(variable, "0").0,
        off_file: environment_off(variable, "0").1,
    };
    let variable = PROGRESS_SUMMARIES_OFF;
    let disabled = environment.values.get(variable).and_then(env_flag);
    let (off, off_file) = environment_off(variable, "1");
    let summaries = BackgroundControl {
        feature: BackgroundFeature::AgentProgressSummaries,
        value: Some(disabled != Some(true)),
        reason: reason.into(),
        scope: None,
        owner: match disabled {
            Some(_) => environment.owners[variable].clone(),
            None if environment.values.contains_key(variable) => environment.owners[variable]
                .clone()
                .with(Note::InvalidDefault),
            None => SettingOwner::env(variable).with(Note::Default),
        },
        off,
        off_file,
    };
    Ok(vec![suggestions, recaps, goal, summaries])
}

/// Resolve Codex's automatic recaps, lowest-precedence scope first; on by default.
pub fn codex_background(scopes: &[SettingsScope]) -> Result<Vec<BackgroundControl>, ScanError> {
    let key = "tui.auto_recap";
    let user = scopes.last().map_or("config.toml", |s| s.file);
    let (value, file, owner) = match scoped_bool(scopes, key)? {
        Some((value, file)) => (value, file, SettingOwner::key(file, key)),
        None => (true, user, SettingOwner::key(user, key).with(Note::Default)),
    };
    Ok(vec![BackgroundControl {
        feature: BackgroundFeature::AutoRecaps,
        value: Some(value),
        reason: "current config files applied to history; historical files and CLI/session overrides are not recorded".into(),
        scope: None,
        owner,
        off: format!("{key} = false"),
        off_file: Some(file.into()),
    }])
}

/// Claude auto memory, on by default: `CLAUDE_CODE_DISABLE_AUTO_MEMORY` in the
/// environment or settings env wins over `autoMemoryEnabled`.
/// <https://code.claude.com/docs/en/memory#auto-memory>
pub fn claude_memory(scopes: &[SettingsScope], env: &Env) -> Result<MemoryControl, ScanError> {
    let key = "autoMemoryEnabled";
    let variable = "CLAUDE_CODE_DISABLE_AUTO_MEMORY";
    let environment = scoped_environment(scopes, env);
    if let Some(disabled) = environment.values.get(variable).and_then(env_flag) {
        let owner = environment.owners[variable].clone();
        let off_file = owner.setting().map(|(file, _)| file.to_string());
        return Ok(MemoryControl {
            value: !disabled,
            owner,
            off: match off_file {
                Some(_) => format!("\"env\": {{\"{variable}\": \"1\"}}"),
                None => format!("{variable}=1"),
            },
            off_file,
            ..Default::default()
        });
    }
    let first = scopes.first().map_or("settings.json", |s| s.file);
    let (value, owner, file) = match scoped_bool(scopes, key)? {
        Some((value, file)) => (value, SettingOwner::key(file, key), file),
        None => (
            true,
            SettingOwner::key(first, key).with(Note::Default),
            first,
        ),
    };
    Ok(MemoryControl {
        value,
        owner,
        off: format!("\"{key}\": false"),
        off_file: Some(file.into()),
        ..Default::default()
    })
}

/// `crossSessionInbound` as Claude Code resolves it: managed, then user settings, the first
/// value found; then a project or local value from `repository`, only where it is stricter.
/// Neither file setting it leaves Claude Code to decide per message.
/// <https://code.claude.com/docs/en/settings-reference#crosssessioninbound>
pub fn claude_inbound(
    managed: SettingsScope,
    user: SettingsScope,
    repository: &[SettingsScope],
) -> Result<InboundControl, ScanError> {
    let key = "crossSessionInbound";
    let read = |scope: &SettingsScope| match scope.config.get(key) {
        None => Ok(None),
        Some(Value::String(s)) if s == "accept" => Ok(Some(Inbound::Accept)),
        Some(Value::String(s)) if s == "hold" => Ok(Some(Inbound::Hold)),
        Some(Value::String(s)) if s == "refuse" => Ok(Some(Inbound::Refuse)),
        Some(_) => Err(invalid(format!("invalid {key}"), scope.file)),
    };
    // Read both, so an invalid value fails even in the file the first value outranks.
    let found = [read(&managed)?, read(&user)?];
    let mut resolved = [managed, user]
        .iter()
        .zip(found)
        .find_map(|(scope, value)| Some((value?, scope.file)));
    let policy = resolved.is_some_and(|(_, file)| file == managed.file);
    for scope in repository {
        let current = resolved.map(|(value, _)| value);
        let Some(value) = read(scope)? else { continue };
        // A repository value as strict as the user's also holds it there, so Claude Code
        // names the repository; managed settings keep their name.
        let tied = current == Some(value) && value != Inbound::Accept && !policy;
        if value > current.unwrap_or(Inbound::Accept) || tied {
            resolved = Some((value, scope.file));
        }
    }
    Ok(InboundControl {
        value: resolved.map(|(value, _)| value),
        file: resolved.map_or(user.file, |(_, file)| file).to_string(),
        directory: None,
        unresolved: None,
    })
}

/// Codex memories, off by default: `features.memories` turns them on.
/// `memories.use_memories = false` only keeps them out of the prompt and
/// `memories.generate_memories = false` only stops new ones, so both together are
/// off too. Scopes run from lowest to highest precedence; `user` is the file a
/// default is set in.
/// <https://learn.chatgpt.com/docs/customization/memories>
pub fn codex_memory(scopes: &[SettingsScope], user: &str) -> Result<MemoryControl, ScanError> {
    let key = "features.memories";
    let (enabled, file, owner) = match scoped_bool(scopes, key)? {
        Some((value, file)) => (value, file, SettingOwner::key(file, key)),
        None => (
            false,
            user,
            SettingOwner::key(user, key).with(Note::Default),
        ),
    };
    let used = scoped_bool(scopes, "memories.use_memories")?;
    let generated = scoped_bool(scopes, "memories.generate_memories")?;
    let (value, owner) = match (used, generated) {
        (Some((false, used)), Some((false, generated))) if enabled => (
            false,
            SettingOwner::new(Site::Composite {
                first: Box::new(SettingOwner::key(used, "memories.use_memories")),
                other: Box::new(SettingOwner::key(generated, "memories.generate_memories")),
                join: " and ",
                suffix: "",
            }),
        ),
        _ => (enabled, owner),
    };
    Ok(MemoryControl {
        value,
        owner,
        off: format!("{key} = false"),
        off_file: Some(file.into()),
        ..Default::default()
    })
}

/// A positive millisecond count as Claude Code parses it: a leading integer, or an integral exponent form.
fn timeout_millis(value: &Value) -> Option<Millis> {
    let text = js_string(Some(value));
    let text = text.trim();
    let parsed = if text.contains(['e', 'E']) {
        text.parse::<f64>()
            .ok()
            .filter(|n| n.fract() == 0.0 && n.abs() <= MAX_SAFE_INTEGER as f64)
            .map(|n| n as i64)
    } else {
        let number = text.strip_prefix('+').unwrap_or(text);
        let end = number
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(number.len());
        number[..end].parse::<i64>().ok()
    };
    parsed.filter(|n| *n > 0)
}

/// Resolve Claude's foreground Bash ceiling, `max(BASH_MAX_TIMEOUT_MS, BASH_DEFAULT_TIMEOUT_MS)`.
///
/// Invalid or non-positive values fall back to the defaults, as Claude Code does.
pub fn bash_cap_control(scopes: &[SettingsScope], env: &Env) -> BashCapControl {
    let first = scopes.first().map_or("settings.json", |s| s.file);
    let environment = scoped_environment(scopes, env);
    let resolve = |key: &str, default: Millis| -> (Millis, SettingOwner) {
        // An invalid value still owns the setting: it must be fixed where it is set.
        let owner = environment
            .owners
            .get(key)
            .cloned()
            .unwrap_or_else(|| SettingOwner::key(first, format!("env.{key}")));
        let value = environment.values.get(key).and_then(timeout_millis);
        (value.unwrap_or(default), owner)
    };
    let (default_timeout, default_owner) = resolve("BASH_DEFAULT_TIMEOUT_MS", 120_000);
    let (maximum, owner) = resolve("BASH_MAX_TIMEOUT_MS", 600_000);
    BashCapControl {
        value: maximum.max(default_timeout),
        owner,
        default_timeout,
        default_owner,
        unresolved: None,
    }
}

/// Claude's `cleanupPeriodDays`: managed settings outrank the user's, and unset keeps 30 days.
pub fn retention_control(user: SettingsScope, managed: SettingsScope) -> RetentionControl {
    for scope in [managed, user] {
        if let Some(value) = scope.config.get("cleanupPeriodDays") {
            return RetentionControl {
                days: safe_integer(value)
                    .filter(|days| *days >= 1)
                    .map(|days| days as u64),
                owner: SettingOwner::key(scope.file, "cleanupPeriodDays"),
            };
        }
    }
    RetentionControl {
        days: Some(30),
        owner: SettingOwner::key(user.file, "cleanupPeriodDays").with(Note::Default),
    }
}

/// Documented minimum Claude settings and environment window.
pub const CLAUDE_WINDOW_MINIMUM: i64 = 100_000;
/// Documented maximum Claude settings and environment window.
pub const CLAUDE_WINDOW_MAXIMUM: i64 = 1_000_000;

/// The current files and environment that own a profile's compaction windows.
#[derive(Clone, Copy, Debug)]
pub struct CompactionSources<'a> {
    pub harness: Harness,
    pub user: &'a Map<String, Value>,
    pub managed: &'a Map<String, Value>,
    pub env: &'a Env,
    pub file: &'a str,
    pub managed_file: &'a str,
    /// Settings in precedence order; defaults to the user then managed file.
    pub scopes: Option<&'a [SettingsScope<'a>]>,
}

/// Parse `CLAUDE_CODE_AUTO_COMPACT_WINDOW`, such as `300k`, clamped to the documented bounds.
fn window_override(text: &str) -> Option<i64> {
    let (number, scale) = match text.as_bytes().last() {
        Some(b'k' | b'K') => (&text[..text.len() - 1], 1e3),
        Some(b'm' | b'M') => (&text[..text.len() - 1], 1e6),
        _ => (text, 1.0),
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let valid = match number.split_once('.') {
        Some((whole, fraction)) => digits(whole) && digits(fraction),
        None => digits(number),
    };
    if !valid {
        return None;
    }
    let value = number.parse::<f64>().ok()? * scale;
    (value.is_finite() && value > 0.0)
        .then(|| (value.floor() as i64).clamp(CLAUDE_WINDOW_MINIMUM, CLAUDE_WINDOW_MAXIMUM))
}

/// Model keys that may name a per-model row, including bracketed `[1m]` variants.
fn model_key(key: &str) -> bool {
    (1..=160).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:/@<>+[]-".contains(&b))
}

/// Codex's setting for compacting at the end of a turn.
pub const TURN_END_KEY: &str = "model_post_turn_compact_threshold_percent";

/// Codex's turn-end compaction threshold from `scopes`, later ones outranking earlier, such
/// as the system config then the user's. The user's `file` owns it, since a value there
/// outranks every scope given. Codex refuses to start on a value outside 0 to 100.
pub fn turn_end_control(
    scopes: &[SettingsScope],
    file: &str,
) -> Result<crate::model::TurnEndControl, ScanError> {
    let mut percent = None;
    for scope in scopes {
        let Some(value) = scope.config.get(TURN_END_KEY) else {
            continue;
        };
        match safe_integer(value).filter(|n| (0..=100).contains(n)) {
            Some(n) => percent = Some(n),
            None => {
                return Err(invalid("invalid turn-end compaction threshold", scope.file));
            }
        }
    }
    Ok(crate::model::TurnEndControl {
        percent: percent.unwrap_or(0),
        owner: SettingOwner::key(file, TURN_END_KEY),
        unset: percent.is_none(),
        unresolved: None,
    })
}

/// Resolve observed current files and environment, preserving each control's owner.
pub fn compaction_controls(sources: &CompactionSources) -> Result<CompactionControls, ScanError> {
    let CompactionSources {
        harness,
        user,
        managed,
        env,
        file,
        managed_file,
        scopes,
    } = *sources;
    let default_scopes = [
        SettingsScope { config: user, file },
        SettingsScope {
            config: managed,
            file: managed_file,
        },
    ];
    let scopes = scopes.unwrap_or(&default_scopes);
    let environment = scoped_environment(scopes, env);
    let mut models = IndexMap::default();
    if harness == Harness::Codex {
        let value = user.get("model_auto_compact_token_limit");
        if value.is_some_and(|v| safe_integer(v).is_none_or(|n| n <= 0)) {
            return Err(invalid("invalid compaction token limit", file));
        }
        let value = value.and_then(safe_integer);
        let supported = match user.get("model_auto_compact_token_limit_scope") {
            None => true,
            Some(scope) => scope.as_str() == Some("total"),
        };
        let ambiguous = !members(user.get("profiles")).is_empty();
        let reason = if !supported {
            "body-after-prefix or unknown threshold scope is not a total-context window"
        } else if ambiguous {
            "named Codex profiles exist; the active profile/CLI override is not established"
        } else if value.is_none() {
            "tuned model default is not established from current config"
        } else {
            "current explicit total-context limit; launch overrides are not recorded by config"
        };
        return Ok(CompactionControls {
            default: WindowControl {
                value,
                owner: SettingOwner::key(file, "model_auto_compact_token_limit"),
                reason: reason.into(),
                applicable: value.is_some() && supported && !ambiguous,
                minimum_claude_patch: None,
                comparison_unknown: (!supported)
                    .then(|| "effective Codex threshold scope is unsupported".into()),
                unset: false,
                setting: None,
            },
            models,
            capped: false,
            declared: None,
            tuned: IndexMap::default(),
            contexts: IndexMap::default(),
            percent: None,
            layers: None,
            antigravity: None,
        });
    }
    let env_key = "CLAUDE_CODE_AUTO_COMPACT_WINDOW";
    let raw = environment
        .values
        .get(env_key)
        .map(|value| js_string(Some(value)));
    let window = raw.as_deref().and_then(window_override);
    let suffix = window.is_some()
        && raw
            .as_deref()
            .is_some_and(|r| r.ends_with(['k', 'K', 'm', 'M']));
    let disabled = auto_compact_disabled(&environment)
        || highest(scopes, "autoCompactEnabled").map(|(v, _)| v) == Some(&Value::Bool(false));
    // The caller supplies the effective environment and its explicitly owned keys.
    let resolve = |model: Option<&str>| -> Result<WindowControl, ScanError> {
        let mut value: Option<&Value> = None;
        let mut owner = match model {
            Some(model) => {
                SettingOwner::key(file, format!("modelSettings.{model}.autoCompactWindow"))
            }
            None => SettingOwner::key(file, "autoCompactWindow"),
        };
        for scope in scopes {
            if let Some(setting) = scope.config.get("autoCompactWindow") {
                value = Some(setting);
                owner = SettingOwner::key(scope.file, "autoCompactWindow");
            }
            if let Some(model) = model {
                let row = members(members(scope.config.get("modelSettings")).get(model));
                if let Some(setting) = row.get("autoCompactWindow") {
                    value = Some(setting);
                    owner = SettingOwner::key(
                        scope.file,
                        format!("modelSettings.{model}.autoCompactWindow"),
                    );
                }
            }
        }
        if let Some(setting) = value
            && setting.as_str() != Some("auto")
            && safe_integer(setting)
                .is_none_or(|n| !(CLAUDE_WINDOW_MINIMUM..=CLAUDE_WINDOW_MAXIMUM).contains(&n))
        {
            let source = if owner.in_file(managed_file).is_some() {
                managed_file
            } else {
                file
            };
            return Err(invalid("invalid auto-compact window", source));
        }
        let mut value = value.and_then(safe_integer);
        if let Some(window) = window {
            value = Some(window);
            owner = environment
                .owners
                .get(env_key)
                .cloned()
                .unwrap_or_else(|| SettingOwner::key(file, format!("env.{env_key}")));
        }
        let reason = if disabled {
            "automatic compaction is disabled; changing its window alone does not enable it"
        } else if window.is_some() {
            "current environment window override (documented clamp applied)"
        } else if value.is_some() {
            "current user/managed window; project, launch and per-agent overrides may take precedence"
        } else {
            "tuned model default is not established from current files"
        };
        Ok(WindowControl {
            value,
            owner,
            reason: reason.into(),
            applicable: value.is_some() && !disabled,
            minimum_claude_patch: Some(if suffix { 304 } else { 288 }),
            comparison_unknown: None,
            unset: value.is_none() && !disabled,
            setting: None,
        })
    };
    for scope in scopes {
        let settings = scope.config.get("modelSettings");
        if settings.is_some_and(|s| !s.is_object()) {
            return Err(invalid("invalid model settings", scope.file));
        }
        for (key, row) in members(settings) {
            if !model_key(key) || !row.is_object() {
                return Err(invalid("invalid per-model settings", scope.file));
            }
            models.insert(key.clone(), resolve(Some(key))?);
        }
    }
    let mut controls = CompactionControls {
        default: resolve(None)?,
        models,
        capped: environment.is("CLAUDE_CODE_DISABLE_1M_CONTEXT", "1"),
        // Only a positive token count declares a window; anything else leaves the cap in force.
        declared: environment
            .values
            .get("CLAUDE_CODE_MAX_CONTEXT_TOKENS")
            .map(|value| js_string(Some(value)))
            .filter(|text| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|text| text.parse::<u64>().ok())
            .filter(|&n| n > 0),
        tuned: IndexMap::default(),
        contexts: IndexMap::default(),
        percent: percent_override(scopes, env, &environment),
        layers: Some(Box::new(WindowLayers {
            windows: named_windows(scopes),
            defaults: AutoWindow::from(scopes, &environment),
            since: scopes
                .iter()
                .filter_map(|scope| modified(scope.file).ok())
                .max(),
        })),
        antigravity: None,
    };
    date_percent(&mut controls);
    Ok(controls)
}

/// The variables a Claude window resolves from.
const UNKNOWN_ENFORCEMENT_OFF: &str = "CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT";
pub(crate) const TELEMETRY_OFF: &[&str] = &[
    "DISABLE_TELEMETRY",
    "DO_NOT_TRACK",
    "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
];
const MODEL_PINS: &[&str] = &[
    "ANTHROPIC_DEFAULT_FABLE_MODEL",
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
];
const WINDOW_ENVIRONMENT: &[&str] = &[
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_MODEL",
    WINDOW_KEY,
    PERCENT_KEY,
    "DISABLE_COMPACT",
    "DISABLE_AUTO_COMPACT",
    "CLAUDE_CODE_DISABLE_1M_CONTEXT",
    "CLAUDE_CODE_MAX_CONTEXT_TOKENS",
    UNKNOWN_ENFORCEMENT_OFF,
    "CLAUDE_CODE_REMOTE",
    "CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST",
];

/// Environment variables read for Claude Code's compaction controls.
pub(crate) fn window_environment(key: &str) -> bool {
    [WINDOW_ENVIRONMENT, TELEMETRY_OFF, MODEL_PINS]
        .iter()
        .any(|keys| keys.contains(&key))
}

/// The window settings files name, in precedence order.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowLayers {
    windows: Vec<SettingOwner>,
    defaults: AutoWindow,
    since: Option<Millis>,
}

impl WindowLayers {
    /// Enrollment affects only a tuned default, never an explicit window.
    pub(crate) fn unresolved_rollout(&mut self, why: String) {
        self.defaults.rollout = Rollout::Unknown(why);
    }

    /// Every window the settings files name, as the owner each would be, `"auto"` left out.
    pub fn windows(&self) -> &[SettingOwner] {
        &self.windows
    }
}

fn named_windows(scopes: &[SettingsScope]) -> Vec<SettingOwner> {
    let named = |row: &Map<String, Value>| {
        row.get("autoCompactWindow")
            .is_some_and(|v| v.as_str() != Some("auto"))
    };
    let mut owners = vec![];
    for scope in scopes {
        let file = scope.file;
        if named(scope.config) {
            owners.push(SettingOwner::key(file, "autoCompactWindow"));
        }
        for (model, row) in members(scope.config.get("modelSettings")) {
            if named(members(Some(row))) {
                owners.push(SettingOwner::key(
                    file,
                    format!("modelSettings.{model}.autoCompactWindow"),
                ));
            }
        }
    }
    owners
}

/// The variable that lowers every model's trigger to a percentage of its window.
pub const PERCENT_KEY: &str = "CLAUDE_AUTOCOMPACT_PCT_OVERRIDE";

/// The variable that sets every model's window, above each settings row.
pub const WINDOW_KEY: &str = "CLAUDE_CODE_AUTO_COMPACT_WINDOW";

/// Variables that decide a model's trigger, besides the window settings.
const TRIGGER_KEYS: &[&str] = &[
    PERCENT_KEY,
    WINDOW_KEY,
    "CLAUDE_CODE_DISABLE_1M_CONTEXT",
    "CLAUDE_CODE_MAX_CONTEXT_TOKENS",
    UNKNOWN_ENFORCEMENT_OFF,
];

/// Resolve `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE`, or None when it is unset or 100 or more, which
/// never lowers a trigger. Claude Code also ignores one at or above its own default, which is
/// undocumented, so a value below 100 is kept.
fn percent_override(
    scopes: &[SettingsScope],
    env: &Env,
    environment: &ScopedEnvironment,
) -> Option<PercentOverride> {
    let raw = js_string(Some(environment.values.get(PERCENT_KEY)?));
    let text = raw.trim();
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let number = match text.split_once('.') {
        Some((whole, fraction)) => digits(whole) && digits(fraction),
        None => digits(text),
    };
    let value = number.then(|| text.parse::<f64>().ok()).flatten();
    if value.is_some_and(|v| v >= 100.0) {
        return None;
    }
    let mut owners = vec![];
    if env.contains_key(PERCENT_KEY) {
        owners.push(SettingOwner::env(PERCENT_KEY));
    }
    let mut files: Vec<String> = vec![];
    for scope in scopes {
        let variables = members(scope.config.get("env"));
        if variables.contains_key(PERCENT_KEY) {
            owners.push(SettingOwner::key(scope.file, format!("env.{PERCENT_KEY}")));
        }
        let windowed = scope.config.contains_key("autoCompactWindow")
            || members(scope.config.get("modelSettings"))
                .values()
                .any(|row| members(Some(row)).contains_key("autoCompactWindow"));
        if (windowed || TRIGGER_KEYS.iter().any(|k| variables.contains_key(*k)))
            && !files.iter().any(|f| f == scope.file)
        {
            files.push(scope.file.to_string());
        }
    }
    Some(PercentOverride {
        // Claude Code documents 1 to 100; below 1 is no percentage it defines.
        value: value.filter(|v| *v >= 1.0),
        owners,
        files,
        timeless: TRIGGER_KEYS
            .iter()
            .filter(|k| env.contains_key(k))
            .map(|k| k.to_string())
            .collect(),
        since: None,
        observed: IndexMap::default(),
    })
}

/// Credit the variables a T3 instance's own environment sets, and its own window, to T3's
/// settings file, which dates them, rather than to the shell, with or without the override.
pub fn t3_percent(
    compaction: &mut CompactionControls,
    environment: &[String],
    file: &str,
    instance: &str,
    window: bool,
) {
    if let Some(layers) = &mut compaction.layers {
        layers.since = layers.since.max(modified(file).ok());
    }
    // The window variable the instance sets is the effective one, so its own entry owns it.
    if environment.iter().any(|k| k == WINDOW_KEY) {
        let own = SettingOwner::instance_env(file, instance, WINDOW_KEY);
        for control in
            std::iter::once(&mut compaction.default).chain(compaction.models.values_mut())
        {
            if control.owner.variable() == Some(WINDOW_KEY) {
                control.owner = own.clone();
            }
        }
    }
    let Some(percent) = &mut compaction.percent else {
        return;
    };
    // The instance's copy outranks the shell's.
    for owner in &mut percent.owners {
        if let Some(key) = owner.variable()
            && environment.iter().any(|k| k == key)
        {
            *owner = SettingOwner::instance_env(file, instance, key);
        }
    }
    percent.timeless.retain(|key| !environment.contains(key));
    let decides = window
        || environment
            .iter()
            .any(|k| TRIGGER_KEYS.contains(&k.as_str()));
    if decides && !percent.files.iter().any(|f| f == file) {
        percent.files.push(file.to_string());
    }
    date_percent(compaction);
}

/// A shared native window can be edited separately for this model. An override
/// above the model rows stays shared.
fn model_window(owner: &mut SettingOwner, model: &str) -> bool {
    let Site::Key { key, .. } = &mut owner.site else {
        return false;
    };
    if key == "autoCompactWindow" {
        *key = format!("modelSettings.{model}.autoCompactWindow");
    }
    key.starts_with("modelSettings.")
}

/// Date a resolved override by when the last file that decides a trigger changed.
pub fn date_percent(compaction: &mut CompactionControls) {
    let Some(percent) = &mut compaction.percent else {
        return;
    };
    percent.since = None;
    if !percent.timeless.is_empty() {
        return;
    }
    let mut since = Millis::MIN;
    for file in &percent.files {
        let Ok(modified) = modified(file) else {
            return;
        };
        since = since.max(modified);
    }
    percent.since = Some(since);
}

fn modified(file: &str) -> std::io::Result<Millis> {
    let t = std::fs::metadata(file)?.modified()?;
    Ok(match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(after) => Millis::try_from(after.as_millis()).unwrap_or(Millis::MAX),
        Err(before) => Millis::try_from(before.duration().as_millis()).map_or(Millis::MIN, |m| -m),
    })
}

/// The family of a `claude-<family>-` model ID.
fn claude_family(model: &str) -> Option<&'static str> {
    let rest = model.strip_prefix("claude-")?;
    ["opus", "sonnet", "haiku", "fable", "mythos"]
        .into_iter()
        .find(|family| {
            rest.strip_prefix(family)
                .is_some_and(|tail| tail.starts_with('-'))
        })
}

/// Strip a trailing `-` and `digits` ASCII digits, such as a `-20261101` date.
pub(crate) fn strip_dated(text: &str, digits: usize) -> Option<&str> {
    let split = text.len().checked_sub(digits + 1)?;
    let (head, tail) = text.split_at_checked(split)?;
    let tail = tail.strip_prefix('-')?;
    tail.bytes().all(|b| b.is_ascii_digit()).then_some(head)
}

/// Why a capped window that applies to every model stays advisory.
pub const CAPPED_SHARED: &str =
    "the window applies to every model, so no setting changes this model's capped window alone";

/// Exact model settings win; known dated Claude IDs share their undated model row. The value
/// is the trigger, lowered by `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE` where it applies.
pub fn window_control(compaction: &CompactionControls, model: Option<&str>) -> WindowControl {
    let control = window_setting(compaction, model);
    match &compaction.percent {
        Some(percent) => lowered(compaction, percent, model.unwrap_or(""), control),
        None => control,
    }
}

/// The trigger under `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE`. An explicit window below the model's
/// context compacts at the percentage of it. Elsewhere the trigger rests on Claude Code's
/// undocumented default percentage, or on whether the override applies at all where a session
/// compacts at the context limit, so only a recorded trigger under the current settings shows it.
fn lowered(
    compaction: &CompactionControls,
    percent: &PercentOverride,
    model: &str,
    mut control: WindowControl,
) -> WindowControl {
    let owner = percent.owner();
    let Some(value) = percent.value else {
        control.value = None;
        control.applicable = false;
        control.reason = format!(
            "{owner} is not a percentage Claude Code documents, so the trigger is unresolved; {}",
            control.reason
        );
        return control;
    };
    let canonical = strip_dated(model, 8).unwrap_or(model);
    // The context is known when Claude Code holds the model below 1M, or documents it at 1M.
    let context = compaction.contexts.get(canonical).copied().or_else(|| {
        (!compaction.tuned.contains_key(canonical)
            && !compaction.capped
            && native_million(canonical) == Some(true))
        .then_some(CLAUDE_WINDOW_MAXIMUM)
    });
    let percentage = format!("{PERCENT_KEY}={value}");
    // An unresolved alias selection leaves no window to lower, and a recorded trigger cannot
    // show which setting owned it.
    if control.value.is_none() && !control.unset {
        return control;
    }
    if let Some(window) = control.value
        && !control.unset
        && control.setting.is_none()
        && context.is_some_and(|context| window < context)
    {
        let trigger = (window as f64 * value / 100.0).floor() as i64;
        control.value = Some(trigger);
        control.reason = format!(
            "{owner} sets {percentage}, so this {window}-token window compacts at {trigger} tokens; {}",
            control.reason
        );
        return control;
    }
    // A dated ID borrows its undated ID's recorded trigger only under the same settings.
    let borrowed = || {
        (canonical != model
            && percent_key(compaction, percent, model)
                == percent_key(compaction, percent, canonical))
        .then(|| percent.observed.get(canonical))
        .flatten()
    };
    control.value = percent.observed.get(model).or_else(borrowed).copied();
    let evidence = match (control.value, percent.since) {
        (Some(trigger), _) => format!(
            "the latest automatic compaction on this model since the settings that decide it last changed triggered at {trigger} tokens"
        ),
        (None, Some(_)) => "no automatic compaction on this model was recorded since the settings that decide it last changed".into(),
        (None, None) => format!(
            "{} keeps no modification time, so no recorded compaction shows it",
            percent
                .timeless
                .first()
                .or(percent.files.first())
                .map_or("a setting", String::as_str)
        ),
    };
    control.reason = format!(
        "{owner} sets {percentage}, and where this model compacts under it rests on Claude Code's undocumented default percentage; {evidence}; {}",
        control.reason
    );
    match control.value {
        // Recorded triggers differ by model, so only the model's own row holds one.
        Some(_) => {
            // An unset window lacked only its trigger, which the recorded one now gives.
            if control.unset {
                control.applicable = true;
            }
            if !model_window(&mut control.owner, canonical) {
                // A variable or T3 window has no row per model, so the owner keys the model too.
                control.owner.notes.push(Note::RecordedOn(canonical.into()));
            }
        }
        None => control.applicable = false,
    }
    control
}

/// The window a setting or Claude Code's tuned default gives the model, before any percentage.
fn window_setting(compaction: &CompactionControls, model: Option<&str>) -> WindowControl {
    let models = &compaction.models;
    let model = model.unwrap_or("");
    let canonical = strip_dated(model, 8).unwrap_or(model);
    let dated_family = claude_family(canonical).is_some_and(|family| {
        canonical["claude-".len() + family.len() + 1..]
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_digit())
    });
    let current = match models.get(model) {
        Some(row) if !model.is_empty() => row,
        _ => match models.get(canonical) {
            Some(row) if dated_family => row,
            _ => &compaction.default,
        },
    };
    let aliases = match claude_family(model) {
        Some(family) => vec![
            family.to_string(),
            format!("{family}[1m]"),
            format!("{canonical}[1m]"),
        ],
        None => vec![],
    };
    if aliases.iter().any(|alias| {
        models
            .get(alias)
            .is_some_and(|row| row.owner != current.owner)
    }) {
        return WindowControl {
            value: None,
            applicable: false,
            reason: "model alias or [1m] setting may own the current window; effective alias selection is unresolved".into(),
            // The alias's row may name the window, so its triggers do not show the default.
            unset: false,
            ..current.clone()
        };
    }
    let mut control = current.clone();
    let tuned = compaction.tuned.get(canonical);
    if control.unset
        && let Some(tuned) = tuned
    {
        control.reason = tuned.reason.clone();
        control.value = tuned.trigger.tokens();
        control.applicable = control.value.is_some();
        // Tuned windows differ by model and sizing, even when their thresholds are unresolved.
        model_window(&mut control.owner, canonical);
        control
            .owner
            .notes
            .extend(context_owner(compaction, canonical));
    } else if let (Some(setting), Some(cap)) =
        (control.value, tuned.and_then(|t| t.conflicting_cap))
        && setting > cap
    {
        control.value = None;
        control.setting = Some(setting);
        control.applicable = false;
        let reason =
            "the installs that share this setting can cap its window at different context sizes";
        control.reason = reason.into();
        control.comparison_unknown = Some(reason.into());
    } else if let (Some(setting), Some(&context)) =
        (control.value, compaction.contexts.get(canonical))
        && setting > context
    {
        control.setting = Some(setting);
        control.value = Some(context);
        let mut reason = format!(
            "Claude Code caps this {setting}-token window at the model's {context}-token context window"
        );
        // The cap differs by model, so only the model's own row changes its window alone; a
        // variable or T3 window above every row would change other models too.
        if !model_window(&mut control.owner, canonical) {
            control.applicable = false;
            reason += &format!(" and {CAPPED_SHARED}");
        }
        // The owner keys one replayed window, so it names what sets the cap: scopes sized apart
        // never share one, nor do a capped model and an uncapped one under a shared window.
        control
            .owner
            .notes
            .push(context_owner(compaction, canonical).unwrap_or(Note::Capped(context)));
        control.reason = format!("{reason}; {}", control.reason);
    }
    control
}

/// Built-in trigger for the 400K window on native-1M models.
const TUNED_400K: i64 = 367_000;
const TUNED_MILLION: i64 = 967_000;
const TUNED_STANDARD: i64 = 200_000;
const AUTO_400K: Needs = Needs::claude(1, 334);
const UNKNOWN_1M: Needs = Needs::claude(1, 323);
const DECLARE_CLAUDE_ID: Needs = Needs::claude(1, 324);
// The 2.1.223 changelog starts proactive compaction for unrecognized models.
const COMPACT_UNKNOWN: Needs = Needs::claude(1, 223);

/// The part of rollout enrollment the current environment establishes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum Rollout {
    #[default]
    Staged,
    On(&'static str),
    Unknown(String),
    Gateway,
}

/// Settings that resolve sizing or rollout before any transcript evidence.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct AutoWindow {
    rollout: Rollout,
    hosted: bool,
    unenforced: bool,
    extended: std::collections::BTreeSet<String>,
    aliases: std::collections::BTreeSet<String>,
}

impl AutoWindow {
    fn from(scopes: &[SettingsScope], env: &ScopedEnvironment) -> Self {
        let hosted = ["CLAUDE_CODE_REMOTE", "CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST"]
            .iter()
            .any(|key| env.values.get(key).and_then(env_flag) == Some(true));
        let gateway = env
            .values
            .get("ANTHROPIC_BASE_URL")
            .and_then(Value::as_str)
            .is_some_and(|url| {
                !url.is_empty() && url.trim_end_matches('/') != "https://api.anthropic.com"
            });
        // The rollout notes name telemetry opt-outs, rather than all flag-fetch controls.
        let enrolled = claude_flags_off(env)
            .filter(|key| TELEMETRY_OFF.contains(key))
            .or_else(|| {
                claude_provider(env)
                    .filter(|provider| provider.pricing != "anthropic")
                    .map(|provider| provider.variable)
            });
        let rollout = if let Some(source) = enrolled {
            Rollout::On(source)
        } else if gateway {
            Rollout::Gateway
        } else {
            Rollout::Staged
        };
        let model = env
            .values
            .get("ANTHROPIC_MODEL")
            .or_else(|| highest(scopes, "model").map(|(value, _)| value))
            .and_then(Value::as_str);
        let pins = MODEL_PINS
            .iter()
            .filter_map(|key| env.values.get(key).and_then(Value::as_str));
        let extended = pins
            .clone()
            .chain(model)
            .filter_map(extended_model)
            .map(|model| undated_model(model).to_string())
            .collect();
        let mut aliases = pins
            .map(|model| extended_model(model).unwrap_or(model))
            .filter(|model| native_million(model).is_none())
            .map(|model| undated_model(model).to_string())
            .collect::<std::collections::BTreeSet<_>>();
        for scope in scopes {
            aliases.extend(
                members(scope.config.get("modelOverrides"))
                    .values()
                    .filter_map(Value::as_str)
                    .map(|model| undated_model(model).to_string()),
            );
            if let Some(rows) = scope
                .config
                .get("modelPicker")
                .and_then(|picker| picker.get("options"))
                .and_then(Value::as_array)
            {
                aliases.extend(
                    rows.iter()
                        .filter(|row| row.get("behavesAs").is_some())
                        .filter_map(|row| row.get("model").and_then(Value::as_str))
                        .map(|model| undated_model(model).to_string()),
                );
            }
        }
        Self {
            rollout,
            hosted,
            unenforced: env.is(UNKNOWN_ENFORCEMENT_OFF, "1"),
            extended,
            aliases,
        }
    }

    fn of(compaction: &CompactionControls) -> &Self {
        static DEFAULT: AutoWindow = AutoWindow {
            rollout: Rollout::Staged,
            hosted: false,
            unenforced: false,
            extended: std::collections::BTreeSet::new(),
            aliases: std::collections::BTreeSet::new(),
        };
        compaction
            .layers
            .as_ref()
            .map_or(&DEFAULT, |layers| &layers.defaults)
    }
}

/// Whether Claude Code documents an undated model as running a native 1M window, or a 200k one;
/// None for an ID the documented table does not cover.
fn native_million(model: &str) -> Option<bool> {
    let model = extended_model(model).unwrap_or(model);
    // Providers can embed the canonical ID (e.g. us.anthropic.claude-opus-4-8-v1:0).
    let model = model.rsplit(['/', '.']).next()?;
    let model = model.split('@').next()?;
    let model = model
        .split_once("-v")
        .filter(|(_, suffix)| {
            suffix.split_once(':').is_some_and(|(major, minor)| {
                [major, minor]
                    .into_iter()
                    .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
            })
        })
        .map_or(model, |(id, _)| id);
    let model = strip_dated(model, 8).unwrap_or(model);
    let family = claude_family(model)?;
    let mut parts = model["claude-".len() + family.len() + 1..].split('-');
    let number = |part: &str| {
        (!part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
            .then(|| part.parse::<u32>().ok())
            .flatten()
    };
    let major = number(parts.next()?)?;
    let minor = parts.next().map_or(Some(0), number)?;
    if parts.next().is_some() {
        return None;
    }
    let version = (major, minor);
    match family {
        "fable" => Some(true),
        "sonnet" => Some(version >= (5, 0)),
        "opus" => Some(version >= (4, 7)),
        "haiku" if version == (5, 5) => Some(true),
        "haiku" if version < (5, 5) => Some(false),
        _ => None,
    }
}

fn extended_model(model: &str) -> Option<&str> {
    let (base, suffix) = model.split_at_checked(model.len().checked_sub("[1m]".len())?)?;
    suffix.eq_ignore_ascii_case("[1m]").then_some(base)
}

/// The canonical model ID shared by dated releases.
pub(crate) fn undated_model(model: &str) -> &str {
    strip_dated(model, 8).unwrap_or(model)
}

/// What sets a model's context window, and so its tuned window, under one scope's environment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Sizing {
    /// The model's own context window.
    Native,
    /// `CLAUDE_CODE_DISABLE_1M_CONTEXT=1` holds the model at 200k.
    Capped,
    /// `CLAUDE_CODE_MAX_CONTEXT_TOKENS` may size an ID outside the documented table.
    Declared(u64),
    /// An explicitly selected extended-context variant.
    Extended,
    /// A mapped ID or version where Claude Code's effective context is unresolved.
    Unresolved(&'static str),
}

impl Sizing {
    fn of(compaction: &CompactionControls, model: &str, version: Option<&str>) -> Self {
        let settings = AutoWindow::of(compaction);
        let suffix = extended_model(model);
        let model = undated_model(suffix.unwrap_or(model));
        let known = native_million(model);
        if settings.aliases.contains(model)
            || matches!(
                model,
                "default" | "opus" | "opusplan" | "sonnet" | "haiku" | "fable" | "mythos"
            )
        {
            return Self::Unresolved("effective model alias or gateway mapping is unresolved");
        }
        if model.starts_with("claude-mythos")
            || model
                .strip_prefix("claude-")
                .is_some_and(|tail| tail.as_bytes().first().is_some_and(u8::is_ascii_digit))
        {
            return Self::Unresolved("Claude Code documents no default for this model ID");
        }
        if !compaction.capped
            && known != Some(true)
            && (suffix.is_some() || settings.extended.contains(model))
        {
            return Self::Extended;
        }
        if let Some(tokens) = compaction.declared
            && known.is_none()
        {
            if !model.starts_with("claude-") || DECLARE_CLAUDE_ID.met(version) {
                return Self::Declared(tokens);
            }
            if version.and_then(plain).is_none() {
                return Self::Unresolved(
                    "Claude Code's version is unknown, so whether its context declaration applies to this model ID is unresolved",
                );
            }
        }
        if compaction.capped {
            Self::Capped
        } else {
            Self::Native
        }
    }

    /// The context size that caps an explicit window. An input beyond a short, uncapped
    /// context can come from an unrecorded `[1m]` spelling or different historical settings.
    fn context(
        self,
        model: &str,
        version: Option<&str>,
        largest: i64,
        capped: bool,
    ) -> Option<i64> {
        match self {
            Self::Capped => Some(TUNED_STANDARD),
            Self::Extended => Some(CLAUDE_WINDOW_MAXIMUM),
            Self::Declared(tokens) => i64::try_from(tokens)
                .ok()
                .filter(|&tokens| capped || largest <= tokens),
            Self::Unresolved(_) => None,
            Self::Native
                if native_million(model) == Some(true)
                    || UNKNOWN_1M.met(version) && native_million(model).is_none() =>
            {
                Some(CLAUDE_WINDOW_MAXIMUM)
            }
            Self::Native
                if (native_million(model) == Some(false) || version.and_then(plain).is_some())
                    && largest <= TUNED_STANDARD =>
            {
                Some(TUNED_STANDARD)
            }
            Self::Native => None,
        }
    }
}

fn context_owner(compaction: &CompactionControls, model: &str) -> Option<Note> {
    let &context = compaction.contexts.get(model)?;
    if native_million(model).is_none() && compaction.declared == u64::try_from(context).ok() {
        Some(Note::MaxContext(context))
    } else if compaction.capped && context == TUNED_STANDARD {
        Some(Note::LimitedContext)
    } else {
        None
    }
}

/// An automatic boundary and the current controls of the directory that recorded it.
struct Trigger<'a> {
    event: &'a crate::model::StructuralEvent,
    scope: &'a CompactionControls,
    origin: &'a crate::model::Profile,
    start: Option<&'a crate::model::Request>,
    tokens: i64,
}

impl Trigger<'_> {
    fn matches(&self, run: &Run) -> bool {
        let version = self.event.version.as_deref().and_then(plain);
        self.origin.id == run.profile.id
            && version.is_some()
            && version == run.request.version.as_deref().and_then(plain)
            && self
                .event
                .client
                .as_deref()
                .or_else(|| self.start?.client.as_deref())
                == run.client
    }

    fn matches_default(
        &self,
        run: &Run,
        at: &CompactionControls,
        model: &str,
        session: SessionWindow,
    ) -> bool {
        let version = run.request.version.as_deref();
        let settings = AutoWindow::of(at);
        self.matches(run)
            && Sizing::of(self.scope, model, version) == Sizing::of(at, model, version)
            && AutoWindow::of(self.scope) == settings
            && [at, self.scope].into_iter().all(|c| {
                c.layers
                    .as_ref()
                    .and_then(|layer| layer.since)
                    .is_none_or(|since| self.start.is_some_and(|r| r.time > since))
            })
            && (!AUTO_400K.met(version)
                || native_million(model) != Some(true)
                || session == SessionWindow::of(self.start, run, settings))
    }
}

type Starts<'a> = HashMap<(&'a str, Option<&'a str>), &'a crate::model::Request>;

/// What one line's requests show about its compaction windows.
struct Observation<'a> {
    /// The largest input of each model the line used.
    largest: IndexMap<String, i64>,
    /// Automatic compactions on each model under an unset window.
    observed: IndexMap<String, Vec<Trigger<'a>>>,
    /// Automatic compactions under each percent override.
    percented: IndexMap<PercentKey, Vec<Trigger<'a>>>,
    started: Starts<'a>,
    runs: Vec<Run<'a>>,
}

/// What a line's requests show about its compaction windows.
fn observe<'a>(
    group: &crate::rows::Group<'a>,
    scan: &'a Scan,
    undated: &dyn Fn(&str) -> String,
) -> Observation<'a> {
    let history = crate::version::history(scan).filter(|r| group.covers(&r.profiles));
    let runs = latest_runs(&group.members, history.clone(), &scan.sessions);
    let mut largest: IndexMap<String, i64> = IndexMap::default();
    let mut started = Starts::default();
    for r in history {
        // A version change proves a new process started even if the session ID stayed the same.
        for version in [None, r.version.as_deref()] {
            let first = started.entry((&r.session, version)).or_insert(r);
            if r.time < first.time {
                *first = r;
            }
        }
        for p in &r.parts {
            if crate::compaction::is_conversation(p)
                && let Some(model) = &p.model
            {
                let size = largest.entry(undated(model)).or_default();
                *size = (*size).max(p.usage.input.unwrap_or(0));
            }
        }
    }
    // Idle and keepalive read a recorded directory's own controls, else the profile's;
    // an event's are those of the line's profile that recorded it, which holds its cwd.
    let mut observed: IndexMap<String, Vec<Trigger<'_>>> = IndexMap::default();
    let mut percented: IndexMap<PercentKey, Vec<Trigger<'_>>> = IndexMap::default();
    for e in scan.cache_context.boundaries.iter().chain(&scan.events) {
        if let (
            EventKind::Compaction,
            Some("auto"),
            IdleAttribution::Unknown,
            Some(model),
            Some(tokens),
        ) = (
            e.kind,
            e.trigger.as_deref(),
            e.idle_attribution,
            &e.model,
            e.pre_tokens,
        ) && group.covers(&e.profiles)
            && tokens > 0
        {
            let origin = group.recorder(&e.profiles);
            let at = controls_at(origin, e.cwd.as_deref());
            let start = started.get(&(&*e.session, e.version.as_deref())).copied();
            let trigger = Trigger {
                event: e,
                scope: at,
                origin,
                start,
                tokens,
            };
            let unset = window_setting(at, Some(model)).unset;
            // A percentage can lower a trigger below the smallest window a setting may name.
            if let Some(percent) = &at.percent {
                if let Some(since) = percent.since
                    && start.is_some_and(|start| start.time > since)
                {
                    // The recorded ID, since an exact dated row may set its window.
                    let key = percent_key(at, percent, model);
                    percented
                        .entry((model.to_string(), key))
                        .or_default()
                        .push(trigger);
                }
                continue;
            }
            // A trigger under an explicit window, or one an override may have lowered, does
            // not show the default.
            if !(CLAUDE_WINDOW_MINIMUM..=CLAUDE_WINDOW_MAXIMUM).contains(&tokens) || !unset {
                continue;
            }
            observed.entry(undated(model)).or_default().push(trigger);
        }
    }
    Observation {
        largest,
        observed,
        percented,
        started,
        runs,
    }
}

/// A model, and what decides its trigger under an override, which a recorded trigger must
/// share to show the trigger under another directory's controls.
type PercentKey = (String, PercentScope);

/// The override's value, when its settings last changed, the window a setting names (or none)
/// and its owner, and what sizes the model's context.
type PercentScope = (
    Option<u64>,
    Option<Millis>,
    Option<(i64, Site)>,
    bool,
    Option<u64>,
);

fn percent_key(
    compaction: &CompactionControls,
    percent: &PercentOverride,
    model: &str,
) -> PercentScope {
    let control = window_setting(compaction, Some(model));
    // A capped window keeps the setting it caps, independent of its sizing notes.
    let window = (!control.unset).then(|| {
        (
            control.setting.or(control.value).unwrap_or(0),
            control.owner.site,
        )
    });
    (
        percent.value.map(f64::to_bits),
        percent.since,
        window,
        compaction.capped,
        compaction.declared,
    )
}

/// Documented exceptions to the staged native-1M default that a request can establish.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SessionWindow {
    Ordinary,
    ScheduledOrSelfHosted,
    PossiblyHosted,
    LongStart,
    PossibleLongResume,
    PossibleLargePrefix,
    UnknownStart,
}

impl SessionWindow {
    fn of(request: Option<&crate::model::Request>, run: &Run, settings: &AutoWindow) -> Self {
        match run.client {
            Some("scheduled-task" | "self-hosted-runner") => return Self::ScheduledOrSelfHosted,
            _ if settings.hosted => return Self::PossiblyHosted,
            Some("cli" | "claude-vscode" | "ssh-remote" | "sdk-cli") => {}
            Some("t3-code") if run.profile.t3.is_some() => {}
            _ => return Self::PossiblyHosted,
        }
        let input = request
            .into_iter()
            .flat_map(|r| &r.parts)
            .find(|p| crate::compaction::is_conversation(p))
            .and_then(|p| p.usage.input);
        match input {
            Some(size) if size > 400_000 => Self::LongStart,
            Some(size) if size > 180_000 => Self::PossibleLargePrefix,
            Some(_) => Self::Ordinary,
            None => Self::UnknownStart,
        }
    }
}

fn tuned_default(
    model: &str,
    sizing: Sizing,
    context: Option<i64>,
    version: Option<&str>,
    settings: &AutoWindow,
    session: SessionWindow,
) -> (TunedTrigger, String) {
    let unknown = |reason: &str| (TunedTrigger::Unknown, reason.to_string());
    let assumed = |tokens, reason: &str| (TunedTrigger::Known(tokens), reason.to_string());
    let native = native_million(model);
    if native.is_none() && settings.unenforced && !matches!(sizing, Sizing::Unresolved(_)) {
        return unknown(
            "CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT=1 leaves no proactive trigger for an unrecognized ID",
        );
    }
    match sizing {
        Sizing::Unresolved(reason) => return unknown(reason),
        Sizing::Capped => {
            return assumed(
                TUNED_STANDARD,
                "CLAUDE_CODE_DISABLE_1M_CONTEXT=1 holds this model at the documented 200k",
            );
        }
        _ => {}
    }
    match sizing {
        Sizing::Declared(tokens) => {
            return match context {
                Some(value) => (
                    TunedTrigger::Known(value),
                    format!(
                        "assumed Claude Code compacts this unrecognized ID at CLAUDE_CODE_MAX_CONTEXT_TOKENS={tokens}"
                    ),
                ),
                None => unknown(
                    "a recorded request exceeded the declared context, so an unrecorded [1m] spelling or different settings may apply",
                ),
            };
        }
        Sizing::Extended => {
            return unknown(
                "the selected [1m] variant uses a 1M context window, but its compaction trigger is unrecorded",
            );
        }
        _ => {}
    }
    if native == Some(false) {
        return match context {
            Some(value) => assumed(
                value,
                "assumed Claude Code's documented 200k default for this model",
            ),
            None => unknown(
                "a recorded request exceeded this model's documented 200k default, so a [1m] variant may set it. Its tuned default is not established",
            ),
        };
    }
    let Some(version) = version.filter(|v| plain(v).is_some()) else {
        return unknown(
            "Claude Code's version is unknown, so its tuned default is not established",
        );
    };
    if native.is_none() {
        if !COMPACT_UNKNOWN.met(Some(version)) {
            return unknown(
                "this Claude Code version predates proactive compaction at the assumed context of an unrecognized ID",
            );
        }
        return match context {
            Some(value) => (
                TunedTrigger::Known(value),
                format!(
                    "Claude Code {version} assumes a {} context for this unrecognized ID",
                    crate::report::tokens(value)
                ),
            ),
            None => unknown(
                "a recorded request exceeded the context Claude Code assumes for an unrecognized ID on this version. An unrecorded [1m] spelling or different settings may apply",
            ),
        };
    }
    if !AUTO_400K.met(Some(version)) {
        return assumed(
            TUNED_MILLION,
            "assumed Claude Code's documented default of about 967k tokens for native-1M models before v2.1.334",
        );
    }
    match session {
        SessionWindow::ScheduledOrSelfHosted => assumed(
            TUNED_MILLION,
            "Claude Code documents a 1M window (about 967k trigger) for scheduled tasks and self-hosted sessions",
        ),
        SessionWindow::PossiblyHosted => unknown(
            "the client does not establish whether this is a scheduled, self-hosted, or cloud session with a different auto-compact window",
        ),
        SessionWindow::LongStart => unknown(
            "a request exceeded 400k at session start, so a resumed conversation can keep the 1M window until it compacts",
        ),
        SessionWindow::PossibleLongResume => unknown(
            "the latest request exceeded 400k and may follow an unrecorded resume, which can keep the 1M window until compaction",
        ),
        SessionWindow::PossibleLargePrefix => unknown(
            "the first request is large enough for a fixed prefix above about 180k tokens, which can raise the 400k window. Its fixed prefix size is unrecorded",
        ),
        SessionWindow::UnknownStart => unknown(
            "the first request's context is unrecorded, so a resumed long conversation or a fixed prefix that raises the 400k window cannot be ruled out",
        ),
        SessionWindow::Ordinary => match &settings.rollout {
            Rollout::Unknown(why) => (TunedTrigger::CachedRollout, why.clone()),
            Rollout::On(source) => (
                TunedTrigger::Known(TUNED_400K),
                format!(
                    "{source} selects the documented rollout default of a 400k window (about 367k trigger)"
                ),
            ),
            Rollout::Gateway => unknown(
                "the custom ANTHROPIC_BASE_URL preserves a recognized model's context, but does not establish enrollment in the staged rollout",
            ),
            Rollout::Staged => unknown(
                "the staged rollout leaves the 400k or 1M window unresolved for this install",
            ),
        },
    }
}

/// Current trigger, explicit-window cap, and override observations for one settings scope.
struct Tuning {
    tuned: IndexMap<String, TunedWindow>,
    contexts: IndexMap<String, i64>,
    percented: IndexMap<String, i64>,
}

impl Observation<'_> {
    fn session(&self, run: &Run, settings: &AutoWindow) -> SessionWindow {
        let start = self
            .started
            .get(&(&*run.request.session, run.request.version.as_deref()))
            .copied();
        let session = SessionWindow::of(start, run, settings);
        if matches!(
            session,
            SessionWindow::Ordinary | SessionWindow::PossibleLargePrefix
        ) && SessionWindow::of(Some(run.request), run, settings) == SessionWindow::LongStart
        {
            // A same-version resume is indistinguishable from growth within one launch.
            return SessionWindow::PossibleLongResume;
        }
        session
    }

    fn tune(
        &self,
        profile: &crate::model::Profile,
        cwd: Option<&str>,
        compaction: &CompactionControls,
    ) -> Tuning {
        let mut tuned = IndexMap::default();
        let mut contexts = IndexMap::default();
        for (model, &largest) in &self.largest {
            let mut estimates = self.runs.iter().map(|run| {
                let at = if run.profile.id == profile.id {
                    compaction
                } else {
                    controls_at(run.profile, cwd)
                };
                let version = run.request.version.as_deref();
                let settings = AutoWindow::of(at);
                let sizing = Sizing::of(at, model, version);
                let context = sizing.context(model, version, largest, at.capped);
                let session = self.session(run, settings);
                let trigger = (!matches!(sizing, Sizing::Capped | Sizing::Unresolved(_)))
                    .then(|| self.observed.get(model)).flatten()
                    .into_iter().flatten()
                    .filter(|trigger| {
                        let event_model = trigger.event.model.as_deref();
                        window_setting(at, event_model).unset
                            && trigger.matches_default(run, at, model, session)
                    })
                    .max_by_key(|trigger| trigger.event.time);
                let (trigger, reason) = match trigger {
                    Some(trigger) => (
                        TunedTrigger::Known(trigger.tokens),
                        format!("the latest matching automatic compaction on this model triggered at {} tokens", trigger.tokens),
                    ),
                    None => tuned_default(model, sizing, context, version, settings, session),
                };
                (context, trigger, reason)
            });
            let Some((mut context, mut trigger, mut reason)) = estimates.next() else {
                continue;
            };
            let mut min_cap = context;
            let mut context_conflict = false;
            for (other_context, other_trigger, other_reason) in estimates {
                if let Some(cap) = other_context {
                    min_cap = Some(min_cap.map_or(cap, |min| min.min(cap)));
                }
                if context != other_context {
                    context_conflict = true;
                    context = None;
                }
                use TunedTrigger::{CachedRollout, Known, Unknown};
                match (trigger, other_trigger) {
                    (Known(_) | Unknown, CachedRollout) | (Known(_), Unknown) => {
                        trigger = other_trigger;
                        reason = other_reason;
                    }
                    (Known(a), Known(b)) if a != b => {
                        trigger = Unknown;
                        reason = "the installs that share this setting have different auto-compact defaults".into();
                    }
                    _ => {}
                }
            }
            if let Some(context) = context {
                contexts.insert(model.clone(), context);
            }
            tuned.insert(
                model.clone(),
                TunedWindow {
                    trigger,
                    conflicting_cap: min_cap.filter(|_| context_conflict),
                    reason: format!(
                        "no setting names a window. {}",
                        crate::report::capitalize(&reason)
                    ),
                },
            );
        }
        let percented = compaction
            .percent
            .as_ref()
            .map(|percent| {
                self.percented
                    .iter()
                    .filter(|((model, key), _)| *key == percent_key(compaction, percent, model))
                    .filter_map(|((model, _), triggers)| {
                        let unset = window_setting(compaction, Some(model)).unset;
                        let settings = AutoWindow::of(compaction);
                        let trigger = triggers
                            .iter()
                            .filter(|t| {
                                !unset
                                    || self.runs.iter().any(|run| {
                                        t.matches_default(
                                            run,
                                            compaction,
                                            model,
                                            self.session(run, settings),
                                        )
                                    })
                            })
                            .max_by_key(|trigger| trigger.event.time)?;
                        Some((model.clone(), trigger.tokens))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Tuning {
            tuned,
            contexts,
            percented,
        }
    }
}

impl Tuning {
    fn apply(self, compaction: &mut CompactionControls) {
        compaction.tuned = self.tuned;
        compaction.contexts = self.contexts;
        if let Some(percent) = &mut compaction.percent {
            percent.observed = self.percented;
        }
    }
}

fn controls_at<'a>(
    profile: &'a crate::model::Profile,
    cwd: Option<&str>,
) -> &'a CompactionControls {
    cwd.filter(|c| !c.is_empty())
        .and_then(|c| {
            profile
                .idle_directories
                .as_ref()?
                .get(c)?
                .compaction
                .as_ref()
        })
        .unwrap_or(&profile.compaction)
}

/// Resolve each model's current trigger and context from the installs sharing its settings.
pub fn tune_windows(scan: &mut Scan) {
    let groups = crate::rows::groups(
        scan.profiles
            .iter()
            .filter(|p| p.harness == Harness::Claude),
        crate::rows::compaction_owner,
    );
    let mut results = HashMap::default();
    let undated = |model: &str| undated_model(model).to_string();
    for group in groups {
        let observation = observe(&group, scan, &undated);
        for profile in group.members {
            let home = observation.tune(profile, None, &profile.compaction);
            let directories: Vec<_> = profile
                .idle_directories
                .iter()
                .flatten()
                .filter_map(|(cwd, idle)| {
                    Some(observation.tune(profile, Some(cwd), idle.compaction.as_ref()?))
                })
                .collect();
            results.insert(profile.id.clone(), (home, directories));
        }
    }
    for profile in &mut scan.profiles {
        if let Some((main, directories)) = results.remove(&profile.id) {
            main.apply(&mut profile.compaction);
            let controls = profile
                .idle_directories
                .iter_mut()
                .flatten()
                .filter_map(|(_, idle)| idle.compaction.as_mut());
            for (tuning, controls) in directories.into_iter().zip(controls) {
                tuning.apply(controls);
            }
        }
    }
}

/// Whether a current documented Claude model supports the saved fast preference, without
/// resolving custom aliases. Opus 4.8 lost fast mode on 2026-11-30, and Fable requires an
/// explicit `/fast` command even when `fastMode` is saved.
pub fn claude_fast_support(model: Option<&str>) -> Option<bool> {
    let model = model?;
    let base = model.strip_suffix("[1m]").unwrap_or(model);
    let fast = |rest: &str| ["5-5", "5"].contains(&rest);
    if base == "opus"
        || base
            .strip_prefix("claude-opus-")
            .is_some_and(|rest| fast(rest) || strip_dated(rest, 8).is_some_and(fast))
    {
        return Some(true);
    }
    let versioned = |rest: &str| {
        rest.split('-')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    };
    let standard = ["fable", "sonnet", "haiku"].contains(&base)
        || ["opus", "sonnet", "haiku", "fable"]
            .into_iter()
            .any(|family| {
                base.strip_prefix("claude-")
                    .and_then(|rest| rest.strip_prefix(family))
                    .and_then(|rest| rest.strip_prefix('-'))
                    .is_some_and(versioned)
            });
    standard.then_some(false)
}

/// The effective value of a dotted settings key and the scope that supplied it.
struct Effective<'a> {
    value: Option<&'a Value>,
    owner: SettingOwner,
    file: &'a str,
}

/// Resolve current speed controls using documented defaults and explicit disabling gates.
pub fn speed_controls(
    harness: Harness,
    scopes: &[SettingsScope],
    env: &Env,
) -> Result<SpeedControl, ScanError> {
    let first = scopes.first().map_or("settings", |s| s.file);
    let effective = |key: &str| -> Effective {
        let mut result = Effective {
            value: None,
            owner: SettingOwner::key(first, key).with(Note::DocumentedDefault),
            file: first,
        };
        for scope in scopes {
            let mut parts = key.split('.');
            let mut row = parts.next().and_then(|part| scope.config.get(part));
            for part in parts {
                row = row.and_then(|r| object(r).get(part));
            }
            if let Some(row) = row {
                result = Effective {
                    value: Some(row),
                    owner: SettingOwner::key(scope.file, key),
                    file: scope.file,
                };
            }
        }
        result
    };
    let boolean = |key: &str| -> Result<Effective, ScanError> {
        let row = effective(key);
        if row.value.is_some_and(|v| !v.is_boolean()) {
            return Err(invalid(format!("invalid {key}"), row.file));
        }
        Ok(row)
    };
    let result = |value: Option<&str>, owner: &SettingOwner, reason: &str| SpeedControl {
        value: value.map(Into::into),
        owner: owner.clone(),
        replacement: match harness {
            Harness::Claude => "fastMode: false; /fast off for an active session",
            Harness::Codex => "service_tier = \"default\"; /fast off for an active session",
            Harness::OpenCode | Harness::Antigravity => {
                unreachable!("OpenCode and Antigravity have no speed control")
            }
        }
        .into(),
        resolved: value.is_some(),
        reason: reason.into(),
    };
    if harness == Harness::Codex {
        for scope in scopes {
            if scope.config.get("features").is_some_and(|f| !f.is_object()) {
                return Err(invalid("invalid speed features", scope.file));
            }
        }
    }
    if harness == Harness::Claude {
        let model = effective("model");
        let fast = boolean("fastMode")?;
        let opt = boolean("fastModePerSessionOptIn")?;
        let env = scoped_environment(scopes, env);
        if env.is("CLAUDE_CODE_DISABLE_FAST_MODE", "1") {
            return Ok(result(
                Some("standard"),
                &env.owners["CLAUDE_CODE_DISABLE_FAST_MODE"],
                "fast mode disabled by environment",
            ));
        }
        // The managed layer is last, including an enforced false value.
        if fast.value != Some(&Value::Bool(true)) {
            return Ok(result(
                Some("standard"),
                &fast.owner,
                "fast mode off (unset defaults off)",
            ));
        }
        if opt.value == Some(&Value::Bool(true)) {
            return Ok(result(
                Some("standard"),
                &opt.owner,
                "per-session opt-in disables the saved preference at startup; no current session opt-in observed",
            ));
        }
        let gateway = env
            .values
            .get("ANTHROPIC_BASE_URL")
            .is_some_and(|url| url.as_str() != Some("https://api.anthropic.com"));
        if gateway || claude_provider(&env).is_some() {
            return Ok(result(
                None,
                &fast.owner,
                "premium availability/effective ownership through this provider or gateway is unresolved",
            ));
        }
        let environment_model = env.values.get("ANTHROPIC_MODEL");
        // `??` also skips a null settings value.
        let selected = environment_model
            .filter(|v| !v.is_null())
            .or(model.value)
            .and_then(Value::as_str);
        return Ok(match claude_fast_support(selected) {
            Some(true) => result(
                Some("fast"),
                &fast.owner,
                "current supported Opus fast preference; account availability and unrecorded launch/session overrides are unknown",
            ),
            Some(false) => result(
                Some("standard"),
                if environment_model.is_some() {
                    &env.owners["ANTHROPIC_MODEL"]
                } else {
                    &model.owner
                },
                "saved fast preference does not apply to the current model",
            ),
            None => result(
                None,
                &fast.owner,
                "current model alias or fast-mode support is unresolved",
            ),
        });
    }
    let tier = effective("service_tier");
    if tier.value.is_some_and(|v| !v.is_string()) {
        return Err(invalid("invalid service_tier", tier.file));
    }
    let fast = boolean("features.fast_mode")?;
    let ultra = boolean("features.ultrafast_mode")?;
    let value = tier.value.and_then(Value::as_str);
    match value {
        None | Some("default" | "standard") => Ok(result(
            Some("standard"),
            &tier.owner,
            "no premium speed preference; unrecorded API project/session overrides remain unknown",
        )),
        Some(premium @ ("fast" | "priority" | "ultrafast")) => {
            let gate = if premium == "ultrafast" {
                &ultra
            } else {
                &fast
            };
            if gate.value == Some(&Value::Bool(false)) {
                return Ok(result(
                    Some("standard"),
                    &gate.owner,
                    "saved premium tier is disabled by its feature gate",
                ));
            }
            let provider = effective("model_provider");
            if provider.value.is_some_and(|p| p.as_str() != Some("openai")) {
                return Ok(result(
                    None,
                    &tier.owner,
                    "custom provider speed support and ownership are unresolved",
                ));
            }
            let supported = codex_default(scopes, "model")
                .and_then(|(value, _, _)| value.as_str())
                .is_some_and(|m| premium_model(m, premium == "ultrafast"));
            Ok(result(
                supported.then_some(premium),
                &tier.owner,
                if supported {
                    "current premium preference; independent feature gates default on in current Codex; account access and unrecorded session overrides are unknown"
                } else {
                    "saved premium preference has unresolved current model support"
                },
            ))
        }
        Some(_) => Ok(result(
            None,
            &tier.owner,
            "auto, flex, scale or unrecognized tier is not an established standard/premium speed control",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn map(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            _ => panic!("not an object"),
        }
    }

    fn scope<'a>(config: &'a Map<String, Value>, file: &'a str) -> SettingsScope<'a> {
        SettingsScope { config, file }
    }

    fn env(pairs: &[(&str, &str)]) -> Env {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn only_variables_a_reader_reads_enter_a_scan() {
        let shell = env(&[
            ("ANTHROPIC_API_KEY", "sk"),
            ("AWS_SECRET_ACCESS_KEY", "s"),
            ("DISABLE_AUTO_COMPACT", "1"),
            ("CLAUDE_CODE_USE_VERTEX", "1"),
            ("DO_NOT_TRACK", "1"),
            ("OPENCODE_CONFIG_CONTENT", "{}"),
        ]);
        let mut kept: Vec<&str> = shell.keys().map(String::as_str).collect();
        kept.sort();
        assert_eq!(
            kept,
            [
                "CLAUDE_CODE_USE_VERTEX",
                "DISABLE_AUTO_COMPACT",
                "DO_NOT_TRACK",
                "OPENCODE_CONFIG_CONTENT"
            ]
        );
        // A settings file's `env` block is filtered the same way.
        let config = map(json!({"env": {"GITHUB_TOKEN": "ghp", "BASH_MAX_TIMEOUT_MS": "1"}}));
        let scopes = [scope(&config, "s.json")];
        let environment = scoped_environment(&scopes, &shell);
        assert_eq!(environment.values.len(), 5);
        assert!(environment.is("BASH_MAX_TIMEOUT_MS", "1"));
        assert!(!environment.owners.contains_key("GITHUB_TOKEN"));
        // What a reader reads is kept, so the reader still sees it.
        assert!(environment.is("DISABLE_AUTO_COMPACT", "1"));
        let idle = idle_controls(&scopes, &shell).unwrap();
        assert_eq!(idle.auto_compact, Some(false));
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "ANTHROPIC_API_KEY is read but no reader lists it")]
    fn reading_a_variable_no_reader_lists_fails_its_tests() {
        Env::default().get("ANTHROPIC_API_KEY");
    }

    #[test]
    fn a_settings_file_changed_before_1970_still_dates_the_override() {
        let w = crate::test_support::Workspace::new();
        let file = w.home.join("settings.json");
        std::fs::write(&file, "{}").unwrap();
        let before = std::time::UNIX_EPOCH - std::time::Duration::from_secs(86_400);
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(before)
            .unwrap();
        let mut controls = CompactionControls {
            percent: Some(PercentOverride {
                value: Some(50.0),
                files: vec![file.display().to_string()],
                ..Default::default()
            }),
            ..compaction_controls(&claude_sources(&Map::new(), &Map::new(), &Env::default()))
                .unwrap()
        };
        date_percent(&mut controls);
        assert_eq!(controls.percent.unwrap().since, Some(-86_400_000));
    }

    #[test]
    fn a_t3_instance_owns_and_dates_the_override_its_environment_sets() {
        let w = crate::test_support::Workspace::new();
        let state = w.home.join("settings.json");
        std::fs::write(&state, "{}").unwrap();
        let state = state.display().to_string();
        let empty = Map::new();
        let mut env = Env::default();
        env.insert(PERCENT_KEY.into(), "60".into());
        env.insert("CLAUDE_CODE_DISABLE_1M_CONTEXT".into(), "1".into());
        let mut controls = compaction_controls(&claude_sources(&empty, &empty, &env)).unwrap();
        let shell = controls.percent.clone().unwrap();
        assert_eq!(
            shell
                .owners
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            [PERCENT_KEY]
        );
        assert_eq!(shell.since, None);
        // The instance sets the override, but the 1M opt-out still comes from the shell.
        t3_percent(
            &mut controls,
            &[PERCENT_KEY.into()],
            &state,
            "claudeAgent",
            false,
        );
        let percent = controls.percent.clone().unwrap();
        assert_eq!(
            percent
                .owners
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            [format!(
                "{state}:providerInstances.claudeAgent.environment.{PERCENT_KEY}"
            )]
        );
        assert_eq!(percent.files, std::slice::from_ref(&state));
        assert_eq!(percent.timeless, ["CLAUDE_CODE_DISABLE_1M_CONTEXT"]);
        assert_eq!(percent.since, None);
        let environment = [PERCENT_KEY.into(), "CLAUDE_CODE_DISABLE_1M_CONTEXT".into()];
        t3_percent(&mut controls, &environment, &state, "claudeAgent", false);
        let percent = controls.percent.unwrap();
        assert!(percent.timeless.is_empty());
        assert!(percent.since.is_some_and(|t| t > 0));
    }

    #[test]
    fn an_override_neither_lowers_an_unresolved_alias_nor_accepts_a_fraction_of_a_percent() {
        let user = map(json!({
            "env": {PERCENT_KEY: "50"},
            "modelSettings": {
                "opus[1m]": { "autoCompactWindow": 400000 },
                "claude-opus-4-6[1m]": { "autoCompactWindow": 300000 },
            },
        }));
        let empty = Map::new();
        let none = Env::default();
        let mut p = compaction_controls(&claude_sources(&user, &empty, &none)).unwrap();
        assert_eq!(
            p.models.keys().collect::<Vec<_>>(),
            ["opus[1m]", "claude-opus-4-6[1m]"]
        );
        // A recorded trigger cannot say which alias owned the window.
        let percent = p.percent.as_mut().unwrap();
        percent.since = Some(0);
        percent.observed.insert("claude-opus-4-6".into(), 150_000);
        let aliased = window_control(&p, Some("claude-opus-4-6"));
        assert_eq!(aliased.value, None);
        assert!(aliased.reason.contains("alias"));

        // Claude Code documents 1 to 100.
        let fraction = map(json!({"env": {PERCENT_KEY: "0.5"}, "autoCompactWindow": 400000}));
        let p = compaction_controls(&claude_sources(&fraction, &empty, &none)).unwrap();
        assert_eq!(p.percent.as_ref().unwrap().value, None);
        assert_eq!(window_control(&p, Some("claude-opus-4-6")).value, None);
    }

    #[test]
    fn a_recorded_trigger_makes_an_unset_custom_window_applicable() {
        let user = map(json!({"env": {PERCENT_KEY: "50"}}));
        let empty = Map::new();
        let mut p = compaction_controls(&claude_sources(&user, &empty, &Env::default())).unwrap();
        // No documented default covers the ID, so only a recorded trigger resolves it.
        assert!(!window_control(&p, Some("gateway-model")).applicable);
        let percent = p.percent.as_mut().unwrap();
        percent.since = Some(0);
        percent.observed.insert("gateway-model".into(), 120_000);
        let control = window_control(&p, Some("gateway-model"));
        assert_eq!(control.value, Some(120_000));
        assert!(control.applicable);
    }

    #[test]
    fn a_t3_instance_owns_the_window_variable_it_sets_without_the_override() {
        let empty = Map::new();
        let mut env = Env::default();
        env.insert(WINDOW_KEY.into(), "300000".into());
        let mut controls = compaction_controls(&claude_sources(&empty, &empty, &env)).unwrap();
        assert!(controls.percent.is_none());
        assert_eq!(controls.default.owner.to_string(), WINDOW_KEY);
        t3_percent(
            &mut controls,
            &[WINDOW_KEY.into()],
            "t3.json",
            "claudeAgent",
            false,
        );
        assert_eq!(
            controls.default.owner.to_string(),
            format!("t3.json:providerInstances.claudeAgent.environment.{WINDOW_KEY}")
        );
        // A settings file's own variable outranks the instance's and keeps its owner.
        let file = map(json!({"env": {WINDOW_KEY: "300000"}}));
        let mut controls = compaction_controls(&claude_sources(&file, &empty, &env)).unwrap();
        let owner = controls.default.owner.clone();
        t3_percent(
            &mut controls,
            &[WINDOW_KEY.into()],
            "t3.json",
            "claudeAgent",
            false,
        );
        assert_eq!(controls.default.owner, owner);
    }

    fn claude_sources<'a>(
        user: &'a Map<String, Value>,
        managed: &'a Map<String, Value>,
        env: &'a Env,
    ) -> CompactionSources<'a> {
        CompactionSources {
            harness: Harness::Claude,
            user,
            managed,
            env,
            file: "user.json",
            managed_file: "managed.json",
            scopes: None,
        }
    }

    fn speed(
        harness: Harness,
        config: Value,
        extra: Value,
        environment: &[(&str, &str)],
    ) -> Result<SpeedControl, ScanError> {
        let (config, extra) = (map(config), map(extra));
        speed_controls(
            harness,
            &[scope(&config, "user"), scope(&extra, "managed")],
            &env(environment),
        )
    }

    #[test]
    fn javascript_strings_match_number_formatting() {
        assert_eq!(js_string(Some(&json!(150000.0))), "150000");
        assert_eq!(js_string(Some(&json!(1e21))), "1e+21");
        assert_eq!(js_string(Some(&json!(1.5e-7))), "1.5e-7");
        assert_eq!(js_string(Some(&json!(2.5))), "2.5");
        assert_eq!(js_string(Some(&json!(["fast"]))), "fast");
        assert_eq!(js_string(Some(&json!([1, null, "a"]))), "1,,a");
        assert_eq!(js_string(Some(&json!({}))), "[object Object]");
        assert_eq!(js_string(None), "undefined");
    }

    #[test]
    fn idle_thresholds_clamp_and_keep_invalid_values_unknown() {
        let user = map(json!({ "env": { "CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS": 5000 } }));
        let scopes = [scope(&user, "user.json")];
        let c = idle_controls(&scopes, &Env::default()).unwrap();
        assert_eq!(c.threshold, Some(100_000));
        assert_eq!(
            c.threshold_owner.to_string(),
            "user.json:env.CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS"
        );
        assert_eq!(c.owner.to_string(), "user.json:idleCompaction");
        let c = idle_controls(
            &scopes,
            &env(&[("CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS", "2e5")]),
        )
        .unwrap();
        assert_eq!(c.threshold, Some(100_000));
        assert_eq!(
            c.threshold_owner.to_string(),
            "user.json:env.CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS"
        );
        let empty = Map::new();
        let c = idle_controls(
            &[scope(&empty, "user.json")],
            &env(&[("CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS", "2e5")]),
        )
        .unwrap();
        assert_eq!(c.threshold, None);
        assert!(!c.resolved);
        assert_eq!(
            c.threshold_owner.to_string(),
            "CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS"
        );
        let bad = map(json!({ "idleCompaction": "yes" }));
        let error = idle_controls(&[scope(&bad, "bad.json")], &Env::default()).unwrap_err();
        assert_eq!(error.message, "invalid idleCompaction");
        assert_eq!(&*error.location.unwrap().file, "bad.json");
    }

    #[test]
    fn background_controls_follow_settings_env_then_inherited_env_then_settings_keys() {
        let user = map(json!({ "promptSuggestionEnabled": false, "awaySummaryEnabled": false }));
        let managed = map(json!({
            "awaySummaryEnabled": true,
            "env": { "CLAUDE_CODE_GOAL_CHECKIN_MINUTES": "0" }
        }));
        let scopes = [scope(&user, "user.json"), scope(&managed, "managed.json")];
        let c = claude_background(&scopes, &Env::default()).unwrap();
        assert_eq!(
            (
                c[0].value,
                c[0].owner.to_string().as_str(),
                c[0].off.as_str()
            ),
            (
                Some(false),
                "user.json:promptSuggestionEnabled",
                "\"promptSuggestionEnabled\": false"
            )
        );
        assert_eq!(
            (c[1].value, c[1].owner.to_string().as_str()),
            (Some(true), "managed.json:awaySummaryEnabled")
        );
        // Turning it off has to happen where the effective value is set.
        assert_eq!(c[1].off_file.as_deref(), Some("managed.json"));
        assert_eq!(c[2].value, Some(false));
        // A shell variable overrides its paired setting, while managed env replaces the shell.
        let shell = env(&[
            ("CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION", "true"),
            ("CLAUDE_CODE_ENABLE_AWAY_SUMMARY", "maybe"),
            ("CLAUDE_CODE_GOAL_CHECKIN_MINUTES", "1.5"),
        ]);
        let c = claude_background(&scopes, &shell).unwrap();
        assert_eq!(
            (c[0].value, c[0].off.as_str()),
            (Some(true), "CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION=false")
        );
        assert_eq!(c[0].off_file, None);
        assert_eq!(c[1].owner.to_string(), "managed.json:awaySummaryEnabled");
        assert_eq!(c[2].value, Some(false));
    }

    #[test]
    fn progress_summaries_turn_off_only_with_a_true_switch() {
        let user =
            map(json!({ "env": { "CLAUDE_CODE_DISABLE_AGENT_PROGRESS_SUMMARIES": "true" } }));
        let summaries = |scopes: &[SettingsScope<'_>], shell: &[(&str, &str)]| {
            claude_background(scopes, &env(shell)).unwrap().remove(3)
        };
        let c = summaries(&[scope(&user, "user.json")], &[]);
        assert_eq!(c.feature, BackgroundFeature::AgentProgressSummaries);
        assert_eq!(
            (c.value, c.owner.to_string().as_str(), c.off_file.as_deref()),
            (
                Some(false),
                "user.json:env.CLAUDE_CODE_DISABLE_AGENT_PROGRESS_SUMMARIES",
                Some("user.json")
            )
        );
        let empty = Map::new();
        let scopes = [scope(&empty, "user.json")];
        let c = summaries(&scopes, &[]);
        assert_eq!(
            (c.value, c.owner.to_string().as_str(), c.off.as_str()),
            (
                Some(true),
                "CLAUDE_CODE_DISABLE_AGENT_PROGRESS_SUMMARIES (default)",
                "CLAUDE_CODE_DISABLE_AGENT_PROGRESS_SUMMARIES=1"
            )
        );
        for (value, on, owner) in [
            ("0", true, "CLAUDE_CODE_DISABLE_AGENT_PROGRESS_SUMMARIES"),
            ("YES", false, "CLAUDE_CODE_DISABLE_AGENT_PROGRESS_SUMMARIES"),
            (
                "2",
                true,
                "CLAUDE_CODE_DISABLE_AGENT_PROGRESS_SUMMARIES (invalid; default)",
            ),
        ] {
            let c = summaries(
                &scopes,
                &[("CLAUDE_CODE_DISABLE_AGENT_PROGRESS_SUMMARIES", value)],
            );
            assert_eq!(
                (c.value, c.owner.to_string().as_str()),
                (Some(on), owner),
                "{value}"
            );
        }
    }

    #[test]
    fn suggestions_stay_off_without_feature_flags_unless_forced() {
        let empty = Map::new();
        let scopes = [scope(&empty, "user.json")];
        let on = |shell: &[(&str, &str)], flags: bool| {
            let mut environment = env(shell);
            if !flags {
                environment.insert("CLAUDE_CODE_USE_VERTEX".into(), "1".into());
            }
            claude_background(&scopes, &environment).unwrap()[0].value
        };
        assert_eq!(on(&[], true), Some(true));
        assert_eq!(on(&[], false), Some(false));
        assert_eq!(
            on(&[("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "0")], true),
            Some(false)
        );
        assert_eq!(
            on(&[("CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION", "1")], false),
            Some(true)
        );
        assert_eq!(
            on(&[("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "")], true),
            Some(true)
        );
        assert_eq!(on(&[("DISABLE_TELEMETRY", "1")], true), Some(false));
        // The advisor's opt-outs and providers stop the fetch here too.
        assert_eq!(on(&[("DO_NOT_TRACK", "1")], true), Some(false));
        assert_eq!(on(&[("DO_NOT_TRACK", "0")], true), Some(true));
        assert_eq!(on(&[("DISABLE_GROWTHBOOK", "yes")], true), Some(false));
        assert_eq!(
            on(&[("CLAUDE_CODE_USE_BEDROCK", "true")], true),
            Some(false)
        );
        assert_eq!(on(&[("CLAUDE_CODE_USE_MANTLE", "1")], true), Some(false));
        assert_eq!(on(&[("CLAUDE_CODE_USE_BEDROCK", "")], true), Some(true));
        let project = map(json!({ "env": { "CLAUDE_CODE_USE_VERTEX": "1" } }));
        let scoped = [scope(&project, "project.json")];
        assert_eq!(
            claude_background(&scoped, &Env::default()).unwrap()[0].value,
            Some(false)
        );
        let codex = map(json!({ "tui": { "auto_recap": false } }));
        let c = codex_background(&[scope(&codex, "config.toml")]).unwrap();
        assert_eq!(
            (c[0].value, c[0].owner.to_string().as_str()),
            (Some(false), "config.toml:tui.auto_recap")
        );
        let bad = map(json!({ "tui": { "auto_recap": "no" } }));
        let error = codex_background(&[scope(&bad, "config.toml")]).unwrap_err();
        assert_eq!(error.message, "invalid tui.auto_recap");
    }

    #[test]
    fn memory_controls_follow_the_environment_then_settings_with_harness_defaults() {
        let user = map(json!({ "autoMemoryEnabled": false }));
        let managed = map(json!({ "env": { "CLAUDE_CODE_DISABLE_AUTO_MEMORY": "0" } }));
        let empty = Map::new();
        let default = claude_memory(&[scope(&empty, "user.json")], &Env::default()).unwrap();
        assert_eq!(
            (
                default.value,
                default.owner.to_string().as_str(),
                default.off.as_str()
            ),
            (
                true,
                "user.json:autoMemoryEnabled (default)",
                r#""autoMemoryEnabled": false"#
            )
        );
        let set = claude_memory(&[scope(&user, "user.json")], &Env::default()).unwrap();
        assert!(!set.value);
        // The environment wins over the setting, whether from the shell or settings env.
        let shell = env(&[("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1")]);
        let forced = claude_memory(&[scope(&empty, "user.json")], &shell).unwrap();
        assert_eq!(
            (forced.value, forced.off.as_str(), forced.off_file),
            (false, "CLAUDE_CODE_DISABLE_AUTO_MEMORY=1", None)
        );
        let scoped = claude_memory(
            &[scope(&user, "user.json"), scope(&managed, "managed.json")],
            &Env::default(),
        )
        .unwrap();
        assert_eq!(
            (scoped.value, scoped.off_file.as_deref()),
            (true, Some("managed.json"))
        );

        let codex = |config: Value| {
            let config = map(config);
            codex_memory(&[scope(&config, "config.toml")], "config.toml").unwrap()
        };
        assert!(!codex(json!({})).value);
        let on = codex(json!({ "features": { "memories": true } }));
        assert_eq!(
            (on.value, on.off.as_str()),
            (true, "features.memories = false")
        );
        // Keeping them out of the prompt alone still generates new ones.
        let unused = codex(json!({
            "features": { "memories": true },
            "memories": { "use_memories": false },
        }));
        assert!(unused.value);
        let inert = codex(json!({
            "features": { "memories": true },
            "memories": { "use_memories": false, "generate_memories": false },
        }));
        assert_eq!(
            (inert.value, inert.owner.to_string().as_str()),
            (
                false,
                "config.toml:memories.use_memories and config.toml:memories.generate_memories"
            )
        );
    }

    #[test]
    fn per_model_controls_honor_managed_scope_environment_and_dated_ids() {
        let user = map(json!({
            "autoCompactWindow": 600000,
            "modelSettings": { "claude-opus-5-5": { "autoCompactWindow": 400000 } },
            "env": { "CLAUDE_CODE_AUTO_COMPACT_WINDOW": "300k" },
        }));
        let empty = Map::new();
        let none = Env::default();
        let p = compaction_controls(&claude_sources(&user, &empty, &none)).unwrap();
        assert_eq!(
            window_control(&p, Some("claude-opus-5-5-20261101")).value,
            Some(300_000)
        );
        let current = window_control(&p, Some("claude-opus-5-5"));
        assert_eq!(
            current.owner.to_string(),
            "user.json:env.CLAUDE_CODE_AUTO_COMPACT_WINDOW"
        );
        assert_eq!(current.minimum_claude_patch, Some(304));

        let mut quiet = user.clone();
        quiet.insert("env".into(), json!({}));
        let managed = map(json!({ "autoCompactWindow": 500000 }));
        let p = compaction_controls(&claude_sources(&quiet, &managed, &none)).unwrap();
        let current = window_control(&p, Some("claude-opus-5-5"));
        assert_eq!(current.value, Some(500_000));
        assert_eq!(current.owner.to_string(), "managed.json:autoCompactWindow");

        let shell = env(&[("CLAUDE_CODE_AUTO_COMPACT_WINDOW", "200000")]);
        let p = compaction_controls(&claude_sources(&user, &empty, &shell)).unwrap();
        let current = window_control(&p, Some("claude-opus-5-5"));
        assert_eq!(
            current.owner.to_string(),
            "user.json:env.CLAUDE_CODE_AUTO_COMPACT_WINDOW"
        );
        assert_eq!(current.minimum_claude_patch, Some(304));

        let disabled = map(json!({ "autoCompactEnabled": false }));
        let p = compaction_controls(&claude_sources(&user, &disabled, &none)).unwrap();
        assert!(!window_control(&p, Some("claude-opus-5-5")).applicable);

        let negative = map(json!({ "autoCompactWindow": -1 }));
        let error = compaction_controls(&claude_sources(&negative, &empty, &none)).unwrap_err();
        assert_eq!(error.message, "invalid auto-compact window");
        let error = compaction_controls(&claude_sources(&empty, &negative, &none)).unwrap_err();
        assert_eq!(&*error.location.unwrap().file, "managed.json");
        let bad_key = map(json!({ "modelSettings": { "has space": {} } }));
        assert!(compaction_controls(&claude_sources(&bad_key, &empty, &none)).is_err());
        let not_object = map(json!({ "modelSettings": [] }));
        let error = compaction_controls(&claude_sources(&not_object, &empty, &none)).unwrap_err();
        assert_eq!(error.message, "invalid model settings");
    }

    #[test]
    fn codex_limits_require_total_scope_and_a_known_profile() {
        let empty = Map::new();
        let none = Env::default();
        let codex = |user: &Map<String, Value>| {
            compaction_controls(&CompactionSources {
                harness: Harness::Codex,
                user,
                managed: &empty,
                env: &none,
                file: "config.toml",
                managed_file: "managed.json",
                scopes: None,
            })
        };
        let limit = map(json!({ "model_auto_compact_token_limit": 240000.0 }));
        let c = codex(&limit).unwrap().default;
        assert_eq!(c.value, Some(240_000));
        assert!(c.applicable);
        assert_eq!(c.minimum_claude_patch, None);
        let scoped = map(json!({
            "model_auto_compact_token_limit": 240000,
            "model_auto_compact_token_limit_scope": "body_after_prefix",
        }));
        let c = codex(&scoped).unwrap().default;
        assert!(!c.applicable);
        assert_eq!(
            c.comparison_unknown.as_deref(),
            Some("effective Codex threshold scope is unsupported")
        );
        let named = map(json!({
            "model_auto_compact_token_limit": 240000,
            "profiles": { "work": {} },
        }));
        assert!(!codex(&named).unwrap().default.applicable);
        let bad = map(json!({ "model_auto_compact_token_limit": "bad" }));
        assert_eq!(
            codex(&bad).unwrap_err().message,
            "invalid compaction token limit"
        );
    }

    #[test]
    fn environment_windows_parse_suffixes_and_clamp() {
        assert_eq!(window_override("300k"), Some(300_000));
        assert_eq!(window_override("1.5M"), Some(1_000_000));
        assert_eq!(window_override("0.2m"), Some(200_000));
        assert_eq!(window_override("5"), Some(100_000));
        assert_eq!(window_override("0"), None);
        assert_eq!(window_override("1e5"), None);
        assert_eq!(window_override(".5k"), None);
        assert_eq!(window_override("k"), None);
    }

    #[test]
    fn bash_cap_follows_claude_code_parsing_and_precedence() {
        let resolve = |config: Value, pairs: &[(&str, &str)]| {
            let config = map(config);
            let scopes = [scope(&config, "user.json")];
            bash_cap_control(&scopes, &env(pairs))
        };
        let defaults = resolve(json!({}), &[]);
        assert_eq!(defaults.value, 600_000);
        assert_eq!(
            defaults.owner.to_string(),
            "user.json:env.BASH_MAX_TIMEOUT_MS"
        );
        assert_eq!(defaults.default_timeout, 120_000);
        let settings = json!({ "env": { "BASH_MAX_TIMEOUT_MS": 3_300_000 } });
        assert_eq!(resolve(settings.clone(), &[]).value, 3_300_000);
        // Terminal settings env wins over the inherited shell.
        let shell = resolve(settings, &[("BASH_MAX_TIMEOUT_MS", "200000")]);
        assert_eq!(
            (shell.value, shell.owner.to_string().as_str()),
            (3_300_000, "user.json:env.BASH_MAX_TIMEOUT_MS")
        );
        for (text, value) in [
            ("3300000ms", 3_300_000),
            (" 3.3e6 ", 3_300_000),
            ("0", 600_000),
            ("-5", 600_000),
            ("soon", 600_000),
        ] {
            let control = resolve(json!({}), &[("BASH_MAX_TIMEOUT_MS", text)]);
            assert_eq!(control.value, value, "{text}");
            assert_eq!(control.owner.to_string(), "BASH_MAX_TIMEOUT_MS", "{text}");
        }
        // A larger default timeout raises the ceiling past the maximum.
        let control = resolve(
            json!({}),
            &[
                ("BASH_MAX_TIMEOUT_MS", "200000"),
                ("BASH_DEFAULT_TIMEOUT_MS", "900000"),
            ],
        );
        assert_eq!(control.value, 900_000);
    }

    #[test]
    fn fast_support_follows_documented_models() {
        for model in ["opus", "opus[1m]", "claude-opus-5-5"] {
            assert_eq!(claude_fast_support(Some(model)), Some(true), "{model}");
        }
        for model in [
            "sonnet",
            "haiku[1m]",
            "fable",
            "claude-fable-5-2",
            "claude-opus-4-6",
            "claude-opus-4-8",
            "claude-opus-4-8-20261101[1m]",
            "claude-opus-5-6",
            "claude-sonnet-5",
        ] {
            assert_eq!(claude_fast_support(Some(model)), Some(false), "{model}");
        }
        for model in ["custom", "claude-opus-", "claude-opus-4--6", "opus[1m][1m]"] {
            assert_eq!(claude_fast_support(Some(model)), None, "{model}");
        }
        assert_eq!(claude_fast_support(None), None);
        let nested = speed(
            Harness::Codex,
            json!({"service_tier":"fast", "models":{"new_thread":{"model":"gpt-6.2-sol"}}}),
            json!({"model":"unsupported"}),
            &[],
        )
        .unwrap();
        assert_eq!(nested.value.as_deref(), Some("fast"));
        assert!(premium_model("gpt-6.1-sol-2026-01-02", false));
        assert!(premium_model("gpt-5.4-mini", false));
        assert!(!premium_model("gpt-6-luna", true));
        assert!(premium_model("gpt-6.2-sol", false) && premium_model("gpt-6.2-astra", true));
        assert!(premium_model("gpt-6.3-astra", false) && !premium_model("gpt-6.3-astra", true));
        assert!(!premium_model("gpt-6.1-sol-2026-1-02", false));
    }

    #[test]
    fn claude_disabling_controls_suppress_saved_fast_preferences() {
        let c = json!({ "model": "claude-opus-5-5", "fastMode": true });
        let claude = Harness::Claude;
        assert_eq!(
            speed(claude, c.clone(), json!({}), &[])
                .unwrap()
                .value
                .as_deref(),
            Some("fast")
        );
        let cases = [
            (json!({ "fastMode": false }), vec![], "managed:fastMode"),
            (
                json!({ "fastModePerSessionOptIn": true }),
                vec![],
                "managed:fastModePerSessionOptIn",
            ),
            (
                json!({}),
                vec![("CLAUDE_CODE_DISABLE_FAST_MODE", "1")],
                "CLAUDE_CODE_DISABLE_FAST_MODE",
            ),
            (
                json!({ "env": { "CLAUDE_CODE_DISABLE_FAST_MODE": "1" } }),
                vec![],
                "managed:env.CLAUDE_CODE_DISABLE_FAST_MODE",
            ),
            (json!({ "model": "sonnet" }), vec![], "managed:model"),
        ];
        for (extra, environment, owner) in cases {
            let result = speed(claude, c.clone(), extra, &environment).unwrap();
            assert_eq!(result.value.as_deref(), Some("standard"));
            assert_eq!(result.owner.to_string(), owner);
        }
        let opt_in = json!({ "model": "claude-opus-5-5", "fastMode": true, "fastModePerSessionOptIn": true });
        assert_eq!(
            speed(claude, opt_in, json!({}), &[])
                .unwrap()
                .value
                .as_deref(),
            Some("standard")
        );
        let haiku = speed(
            claude,
            c.clone(),
            json!({}),
            &[("ANTHROPIC_MODEL", "haiku")],
        )
        .unwrap();
        assert_eq!(haiku.value.as_deref(), Some("standard"));
        assert_eq!(haiku.owner.to_string(), "ANTHROPIC_MODEL");
        let fable = speed(
            claude,
            json!({ "model": "claude-fable-5-2", "fastMode": true }),
            json!({}),
            &[],
        )
        .unwrap();
        assert_eq!(fable.value.as_deref(), Some("standard"));
        assert_eq!(
            fable.reason,
            "saved fast preference does not apply to the current model"
        );
        assert_eq!(
            speed(claude, json!({}), json!({}), &[])
                .unwrap()
                .value
                .as_deref(),
            Some("standard")
        );
        assert_eq!(
            speed(claude, json!({ "fastMode": true }), json!({}), &[])
                .unwrap()
                .value,
            None
        );
        let gateway = speed(
            claude,
            c,
            json!({}),
            &[("ANTHROPIC_BASE_URL", "https://proxy.invalid")],
        )
        .unwrap();
        assert_eq!(gateway.value, None);
        assert!(!gateway.resolved);
        assert_eq!(
            speed(claude, json!({ "fastMode": "true" }), json!({}), &[])
                .unwrap_err()
                .message,
            "invalid fastMode"
        );
    }

    #[test]
    fn codex_gates_are_independent_and_unsupported_tiers_stay_unknown() {
        let codex = |config: Value| speed(Harness::Codex, config, json!({}), &[]);
        let value = |config: Value| codex(config).unwrap().value;
        let base = json!({ "model": "gpt-6.1-sol", "service_tier": "fast" });
        let with = |extra: Value| {
            let mut config = base.clone();
            for (k, v) in map(extra) {
                config[k] = v;
            }
            config
        };
        assert_eq!(value(base.clone()).as_deref(), Some("fast"));
        assert_eq!(
            value(with(json!({ "features": { "fast_mode": false } }))).as_deref(),
            Some("standard")
        );
        assert_eq!(
            value(with(
                json!({ "service_tier": "ultrafast", "features": { "fast_mode": false } })
            ))
            .as_deref(),
            Some("ultrafast")
        );
        assert_eq!(
            codex(with(
                json!({ "service_tier": "ultrafast", "features": { "ultrafast_mode": false } })
            ))
            .unwrap()
            .owner
            .to_string(),
            "user:features.ultrafast_mode"
        );
        assert_eq!(
            value(with(json!({ "features": { "ultrafast_mode": false } }))).as_deref(),
            Some("fast")
        );
        assert_eq!(value(with(json!({ "model": "custom-model" }))), None);
        assert_eq!(
            value(with(
                json!({ "service_tier": "ultrafast", "model": "gpt-6-luna" })
            )),
            None
        );
        assert_eq!(value(json!({ "service_tier": "auto" })), None);
        assert_eq!(value(json!({})).as_deref(), Some("standard"));
        assert_eq!(value(with(json!({ "model_provider": "azure" }))), None);
        assert!(codex(with(json!({ "features": { "fast_mode": "false" } }))).is_err());
        assert_eq!(
            codex(with(json!({ "features": [] }))).unwrap_err().message,
            "invalid speed features"
        );
        // An invalid value names the file that sets it, not the first one read.
        let error = speed(
            Harness::Codex,
            json!({}),
            json!({ "service_tier": false }),
            &[],
        );
        let error = error.unwrap_err();
        assert!(error.message.contains("service_tier"));
        assert_eq!(&*error.location.unwrap().file, "managed");
    }

    #[test]
    fn documented_windows_follow_the_model_generation() {
        for (model, million) in [
            ("claude-fable-5", Some(true)),
            ("claude-sonnet-5", Some(true)),
            ("claude-sonnet-4-6", Some(false)),
            ("claude-opus-4-7", Some(true)),
            ("claude-opus-4-6", Some(false)),
            ("claude-opus-4", Some(false)),
            ("claude-haiku-5-5", Some(true)),
            ("claude-haiku-4-5", Some(false)),
            ("claude-haiku-6", None),
            ("claude-mythos-5", None),
            ("claude-3-5-sonnet", None),
            ("claude-opus-4-+6", None),
            ("claude-opus-4-6-v1", None),
        ] {
            assert_eq!(native_million(model), million, "{model}");
        }
    }

    #[test]
    fn retention_is_the_managed_value_else_the_users_else_thirty_days() {
        let resolve = |user: Value, managed: Value| {
            let (user, managed) = (map(user), map(managed));
            let c = retention_control(scope(&user, "user"), scope(&managed, "managed"));
            (c.days, c.owner.to_string())
        };
        let at = |days: Option<u64>, owner: &str| (days, owner.to_string());
        assert_eq!(
            resolve(json!({}), json!({})),
            at(Some(30), "user:cleanupPeriodDays (default)")
        );
        assert_eq!(
            resolve(json!({"cleanupPeriodDays": 90}), json!({})),
            at(Some(90), "user:cleanupPeriodDays")
        );
        assert_eq!(
            resolve(
                json!({"cleanupPeriodDays": 90}),
                json!({"cleanupPeriodDays": 7})
            ),
            at(Some(7), "managed:cleanupPeriodDays")
        );
        // JSON writes a whole number more than one way.
        for whole in [json!(30.0), json!(3e1)] {
            assert_eq!(
                resolve(json!({"cleanupPeriodDays": whole}), json!({})).0,
                Some(30)
            );
        }
        // A value Claude Code rejects still owns the setting, with no days to compare.
        for bad in [json!(0), json!(1.5), json!(-3), json!("90"), json!(null)] {
            assert_eq!(
                resolve(json!({"cleanupPeriodDays": bad}), json!({})),
                at(None, "user:cleanupPeriodDays"),
                "{bad}"
            );
        }
    }

    #[test]
    fn inbound_takes_the_first_trusted_value_and_only_stricter_repository_values() {
        let config = |value: Option<&str>| match value {
            Some(v) => map(json!({ "crossSessionInbound": v })),
            None => Map::new(),
        };
        // Managed, user, then each repository file; the value and the file that decides it.
        let resolve = |managed: Option<&str>, user: Option<&str>, repository: &[Option<&str>]| {
            let configs: Vec<Map<String, Value>> =
                repository.iter().map(|value| config(*value)).collect();
            let names: Vec<String> = (0..configs.len()).map(|i| format!("repo{i}")).collect();
            let scopes: Vec<SettingsScope> = configs
                .iter()
                .zip(&names)
                .map(|(config, file)| scope(config, file))
                .collect();
            let (managed, user) = (config(managed), config(user));
            let c =
                claude_inbound(scope(&managed, "managed"), scope(&user, "user"), &scopes).unwrap();
            (c.value.map(Inbound::as_str), c.file)
        };
        let at = |value: Option<&'static str>, file: &str| (value, file.to_string());
        // Unset everywhere leaves the per-message default, set in the user's file.
        assert_eq!(resolve(None, None, &[]), at(None, "user"));
        // Managed outranks the user, whatever either says.
        assert_eq!(
            resolve(Some("accept"), Some("refuse"), &[]),
            at(Some("accept"), "managed")
        );
        assert_eq!(resolve(None, Some("hold"), &[]), at(Some("hold"), "user"));
        // A repository value applies only where stricter, even over managed settings.
        assert_eq!(
            resolve(None, Some("hold"), &[Some("accept")]),
            at(Some("hold"), "user")
        );
        assert_eq!(
            resolve(Some("accept"), None, &[Some("hold"), Some("refuse")]),
            at(Some("refuse"), "repo1")
        );
        // With nothing trusted set, a repository accept stays the per-message default.
        assert_eq!(resolve(None, None, &[Some("accept")]), at(None, "user"));
        assert_eq!(
            resolve(None, None, &[Some("hold")]),
            at(Some("hold"), "repo0")
        );
        // A tie holds it in the repository too, unless managed settings decide it.
        assert_eq!(
            resolve(None, Some("hold"), &[Some("hold")]),
            at(Some("hold"), "repo0")
        );
        assert_eq!(
            resolve(Some("hold"), None, &[Some("hold")]),
            at(Some("hold"), "managed")
        );
        // A value Claude Code does not recognize fails where it is set, even outranked.
        let bad = map(json!({ "crossSessionInbound": "deny" }));
        let managed = config(Some("accept"));
        let error = claude_inbound(
            scope(&managed, "managed"),
            scope(&bad, "/synthetic/settings.json"),
            &[],
        )
        .unwrap_err();
        assert!(error.message.contains("invalid crossSessionInbound"));
    }
}
