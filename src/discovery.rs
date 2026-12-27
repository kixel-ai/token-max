//! Find Claude and Codex profiles, resolve their current settings and freeze history files.

use crate::collections::{HashSet, IndexMap, IndexSet};
use crate::owner::{SettingOwner, Site};
use std::cmp::Ordering;
use std::fs;
use std::io::ErrorKind;

use serde_json::{Map, Value};

use crate::controls::{
    CLAUDE_PROVIDERS, CompactionSources, Env, SettingsScope, TURN_END_KEY, bash_cap_control,
    claude_background, claude_background_env, claude_inbound, claude_memory, claude_provider,
    codex_background, codex_memory, compaction_controls, highest, idle_controls, js_string,
    members, new_thread, retention_control, scoped_environment, speed_controls,
};
use crate::effort::{claude_effort, codex_catalog, codex_effort, latest_model};
use crate::model::{
    Agent, Allowlist, BackgroundControl, Billing, Control, ControlValue, Harness, Harnesses,
    IdleControl, InboundControl, Location, MemoryControl, PerBucket, Profile, Request, RootOrigin,
    RootState, RootStatus, Scalar, Snapshot, SpeedControl, Ttl, TtlControl,
};
use crate::safe::{ScanError, identity, label};

/// The environment variables discovery reads by name.
pub(crate) const VARIABLES: &[&str] = &[
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "OPENCODE_DB",
    "T3CODE_HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "DISABLE_PROMPT_CACHING",
    "FORCE_PROMPT_CACHING_5M",
    "ENABLE_PROMPT_CACHING_1H",
    "CLAUDE_CODE_PROMPT_CACHE_TTL",
    "CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL",
    "BASH_MAX_OUTPUT_LENGTH",
    "MAX_MCP_OUTPUT_TOKENS",
    crate::lsp::CACHE_DIR,
];

/// Where discovery looks; explicit roots limit the entire scan, otherwise host-local profiles are discovered.
#[derive(Clone, Debug)]
pub struct DiscoveryOptions {
    /// The home directory, where host-local profiles are looked for.
    pub home: String,
    /// The environment discovery reads settings overrides from.
    pub env: Env,
    /// Explicit Claude config directories.
    pub claude_dirs: Vec<String>,
    /// Explicit Codex home directories.
    pub codex_dirs: Vec<String>,
    /// Explicit OpenCode data directories, each holding an `opencode.db`.
    pub opencode_dirs: Vec<String>,
    /// Explicit Antigravity directories, such as `~/.gemini/antigravity-cli`.
    pub antigravity_dirs: Vec<String>,
    /// Whether to discover the harnesses whose history is not replayed, OpenCode and
    /// Antigravity, at all; the transcript audit reads neither.
    pub unreplayed: bool,
    /// Explicit T3 state directories: settings.json, and statev2.sqlite when it exists.
    pub t3_dirs: Vec<String>,
    /// The harnesses to discover; the others' roots, T3 instances and histories are never
    /// looked at.
    pub harnesses: Harnesses,
    /// The system managed Claude settings file; overridable for host adapters and synthetic tests.
    pub managed_settings_file: String,
    /// Where an MDM profile delivers Claude Code's managed settings, which token-max only
    /// checks for: macOS's managed preferences, and none elsewhere.
    pub managed_preferences: Vec<String>,
    /// OpenCode's platform managed configuration directory.
    pub opencode_system_dir: String,
    /// OpenCode's macOS managed preferences, or the synthetic paths used by tests.
    pub opencode_managed_preferences: Vec<String>,
    /// The system Codex config file.
    pub codex_system_config_file: String,
    /// The managed Codex requirements file.
    pub codex_requirements_file: String,
    /// Read every user, project and local settings file as unset, as `doctor --defaults`
    /// shows the report; managed and system policy still apply.
    pub defaults: bool,
    /// Whether to look for the token-audit skill, which only `doctor`'s and `vibes`' card
    /// reads; Antigravity's lookup reads its settings, which nothing else here may.
    pub skills: bool,
    /// How each Claude profile pays, by its canonical root, as doctor asked.
    pub billing: IndexMap<String, Billing>,
}

impl DiscoveryOptions {
    /// This host's home directory, system settings files, and the process environment's
    /// variables that some reader reads, which [`Env`] alone keeps.
    pub fn host() -> Result<Self, ScanError> {
        let home =
            std::env::home_dir().ok_or_else(|| ScanError::new("cannot discover home directory"))?;
        Ok(Self {
            home: home.to_string_lossy().into_owned(),
            env: std::env::vars_os()
                // Filtered before any value is copied, though `Env` would drop the rest.
                .filter(|(k, _)| k.to_str().is_some_and(crate::controls::readable))
                .map(|(k, v)| {
                    (
                        k.to_string_lossy().into_owned(),
                        v.to_string_lossy().into_owned(),
                    )
                })
                .collect(),
            claude_dirs: vec![],
            codex_dirs: vec![],
            opencode_dirs: vec![],
            antigravity_dirs: vec![],
            unreplayed: true,
            harnesses: Harnesses::ALL,
            t3_dirs: vec![],
            managed_settings_file: managed_settings_path(std::env::consts::OS).into(),
            managed_preferences: managed_preferences_paths(std::env::consts::OS),
            opencode_system_dir: opencode_system_directory(std::env::consts::OS),
            opencode_managed_preferences: opencode_managed_preferences_paths(std::env::consts::OS),
            codex_system_config_file: "/etc/codex/config.toml".into(),
            codex_requirements_file: "/etc/codex/requirements.toml".into(),
            skills: false,
            defaults: false,
            billing: IndexMap::default(),
        })
    }

    /// Pretend the settings files and the shell's setting variables away, keeping the
    /// variables that only say where each CLI keeps its files or sends its requests.
    pub fn pretend_defaults(&mut self) {
        self.defaults = true;
        self.env.retain(|k, _| {
            matches!(
                k.as_str(),
                "CLAUDE_CONFIG_DIR"
                    | "CODEX_HOME"
                    | "T3CODE_HOME"
                    | "XDG_DATA_HOME"
                    | "XDG_CONFIG_HOME"
                    | "OPENCODE_DB"
            ) || CLAUDE_PROVIDERS.iter().any(|p| p.variable == k)
        });
    }

    /// Whether `file` is managed or system policy, which `--defaults` keeps.
    fn policy(&self, file: &str) -> bool {
        [
            &self.managed_settings_file,
            &self.codex_system_config_file,
            &self.codex_requirements_file,
        ]
        .contains(&&file.to_string())
    }

    /// Under `--defaults`, record each switch `file` really turns off that policy does
    /// not also turn off, since `--defaults` shows that feature on.
    fn pretend_on(&self, profile: &mut Profile, file: &str) -> Result<(), ScanError> {
        if !self.defaults {
            return Ok(());
        }
        let harness = profile.harness;
        let config = settings(file, harness)?;
        let found = match harness {
            Harness::Claude => {
                // Defaults reset settings, but attribution still describes the recorded skills.
                profile.claude_plugins.extend(plugin_names(&config));
                switched_off(harness, &config)
            }
            Harness::Codex => {
                let mut found = switched_off(harness, &config);
                found.extend(allowlists(&config));
                found
            }
            Harness::OpenCode | Harness::Antigravity => {
                unreachable!("only Claude and Codex use discovery's profile switches")
            }
        };
        Self::pretend_switches_on(profile, file, found);
        Ok(())
    }

    /// [`Self::pretend_on`] for a project-level `file`, where one that can't be read turns
    /// nothing on and is recorded on the profile.
    fn pretend_project_on(&self, profile: &mut Profile, file: &str) -> Result<(), ScanError> {
        if self.defaults && settings(file, profile.harness).is_err() {
            leave_out(&mut profile.unreadable_project_files, file);
            return Ok(());
        }
        self.pretend_on(profile, file)
    }

    /// Under `--defaults`, record each server the state file `file` turns off with
    /// `/mcp` in the project at `cwd`, which Claude Code keys by the directory or its
    /// repository's root.
    fn pretend_mcp_on(&self, profile: &mut Profile, cwd: &str) -> Result<(), ScanError> {
        if !self.defaults {
            return Ok(());
        }
        let Some(file) = profile.claude_config.clone() else {
            return Ok(());
        };
        let paths = project_directories(cwd, &[".git".into()])?;
        let root = paths.last().map_or(cwd, String::as_str);
        let state = self::state(&file)?;
        let mut found = vec![];
        for (project, entry) in members(state.get("projects")) {
            if project != cwd && project != root {
                continue;
            }
            let names = entry.get("disabledMcpServers").and_then(Value::as_array);
            for name in names.into_iter().flatten().filter_map(Value::as_str) {
                found.push(Control {
                    path: vec![
                        "projects".into(),
                        project.clone(),
                        "disabledMcpServers".into(),
                    ],
                    value: ControlValue::Text(name.into()),
                    append: true,
                });
            }
        }
        Self::pretend_switches_on(profile, &file, found);
        Ok(())
    }

    /// Record each restored switch once, unless policy keeps it off or leaves it unknown.
    fn pretend_switches_on(profile: &mut Profile, file: &str, found: Vec<Control>) {
        let policy = &profile.policy_off;
        let on = &mut profile.pretended_on;
        for control in found {
            // Two allowlists differ by what they list, so each tool is checked in context.
            let allowlist = control.path.last().is_some_and(|k| k == "enabled_tools");
            let kept = !allowlist
                && policy
                    .iter()
                    .any(|(_, k)| crate::defaults::covers(k, &control));
            let seen = on
                .iter()
                .any(|(f, k)| f == file && crate::defaults::same_switch(k, &control));
            if !kept
                && !seen
                && !profile
                    .unresolved_settings
                    .contains_key(&control.path.join("."))
                && !profile
                    .cached_denials
                    .iter()
                    .any(|deny| crate::defaults::covers(deny, &control))
            {
                on.push((file.to_string(), control));
            }
        }
    }

    /// Whether directory flags chose the profiles, which limits the whole scan to them.
    pub(crate) fn explicit(&self) -> bool {
        !self.claude_dirs.is_empty()
            || !self.codex_dirs.is_empty()
            || !self.opencode_dirs.is_empty()
            || !self.antigravity_dirs.is_empty()
            || !self.t3_dirs.is_empty()
    }

    /// Read a project-level settings file as [`Self::settings`] does, or None when it can't
    /// be read or parsed, which `left_out` records. A checkout's file, such as one left
    /// mid-merge, is no reason to fail the scan, so the caller leaves what that project's
    /// settings decide unresolved instead.
    pub(crate) fn project_settings(
        &self,
        file: &str,
        harness: Harness,
        left_out: &mut Vec<String>,
    ) -> Option<Map<String, Value>> {
        let config = self.settings(file, harness).ok();
        if config.is_none() {
            leave_out(left_out, file);
        }
        config
    }

    /// Read a settings file as this run sees it. Under `--defaults` a user, project or
    /// local file sets nothing, except that a Codex file keeps the MCP servers it
    /// declares, each on, since a server is something installed, not a setting's value,
    /// and either CLI's file keeps the provider its requests went to.
    pub(crate) fn settings(
        &self,
        file: &str,
        harness: Harness,
    ) -> Result<Map<String, Value>, ScanError> {
        if !self.defaults || self.policy(file) {
            return settings(file, harness);
        }
        let mut real = settings(file, harness)?;
        let mut pretended = Map::new();
        if harness == Harness::OpenCode {
            return Ok(crate::opencode::pretended(real));
        }
        if harness == Harness::Claude {
            // Which cloud the requests went to, and so how they were billed.
            let env: Map<String, Value> = members(real.get("env"))
                .iter()
                .filter(|(k, _)| CLAUDE_PROVIDERS.iter().any(|p| p.variable == k.as_str()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            if !env.is_empty() {
                pretended.insert("env".into(), Value::Object(env));
            }
            return Ok(pretended);
        }
        if let Some(Value::Object(mut servers)) = real.remove("mcp_servers") {
            for server in servers.values_mut() {
                if let Value::Object(server) = server {
                    for key in ["enabled", "enabled_tools", "disabled_tools"] {
                        server.remove(key);
                    }
                }
            }
            pretended.insert("mcp_servers".into(), Value::Object(servers));
        }
        for key in ["model_provider", "model_providers"] {
            if let Some(value) = real.remove(key) {
                pretended.insert(key.into(), value);
            }
        }
        Ok(pretended)
    }
}

/// Every root considered, the selected profiles, and each history file's frozen identity and length.
#[derive(Clone, Debug, PartialEq)]
pub struct Discovery {
    pub roots: Vec<RootStatus>,
    pub profiles: Vec<Profile>,
    pub snapshots: Vec<Snapshot>,
    pub t3: Vec<crate::model::T3State>,
}

impl Discovery {
    /// The Claude profile roots on the Anthropic API that have transcripts, whose unset main
    /// TTL defaults by how each pays, so doctor asks; T3 Code's instances share a native root,
    /// and so its account and answer.
    pub fn billing_roots(&self) -> Vec<String> {
        // A `projects` directory with no transcript in it has nothing to price.
        let read: HashSet<&str> = self
            .snapshots
            .iter()
            .flat_map(|s| s.profiles.iter().map(String::as_str))
            .collect();
        let roots: IndexSet<&str> = self
            .profiles
            .iter()
            .filter(|p| {
                p.harness == Harness::Claude
                    && p.provider.is_none()
                    && !p.provider_unresolved
                    && read.contains(p.id.as_str())
            })
            .map(|p| p.root.as_str())
            .collect();
        roots.into_iter().map(str::to_string).collect()
    }
}

/// A safe error naming a path without its contents.
pub(crate) fn error(message: &str, file: &str, line: u64) -> ScanError {
    ScanError::at(
        message,
        Location {
            file: file.into(),
            line,
        },
    )
}

/// Node's `ENOENT` and `ENOTDIR`, which both mean the path is not there.
pub(crate) fn absent(kind: ErrorKind) -> bool {
    matches!(kind, ErrorKind::NotFound | ErrorKind::NotADirectory)
}

/// Join the non-empty parts and normalize them lexically, as Node's `path.join` does.
pub(crate) fn join(parts: &[&str]) -> String {
    let mut path = std::path::PathBuf::new();
    for part in parts.iter().filter(|p| !p.is_empty()) {
        path.push(part);
    }
    lexical(&path)
}

/// Collapse `.` and `..` without touching the file system, as Node's `path.normalize` does.
pub(crate) fn lexical(path: &std::path::Path) -> String {
    use std::path::Component;
    let mut out: Vec<Component> = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match out.last() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => out.push(component),
            },
            other => out.push(other),
        }
    }
    let joined: std::path::PathBuf = out.iter().collect();
    match joined.to_string_lossy().into_owned() {
        empty if empty.is_empty() => ".".into(),
        text => text,
    }
}

/// Node's `path.resolve` for one path, relative to the process working directory.
pub(crate) fn resolve(path: &str) -> String {
    std::path::absolute(path)
        .map(|absolute| lexical(&absolute))
        .unwrap_or_else(|_| path.to_string())
}

/// Node's `path.dirname`: a root is its own parent.
pub(crate) fn dirname(path: &str) -> &str {
    match std::path::Path::new(path).parent().and_then(|p| p.to_str()) {
        Some("") => ".",
        Some(parent) => parent,
        None => path,
    }
}

/// The last component of a file path.
pub(crate) fn basename(path: &str) -> &str {
    std::path::Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
}

/// `fs.realpath`, as a string. Canonical Windows paths carry a `\\?\` prefix Node never shows.
pub(crate) fn realpath(path: &str) -> std::io::Result<String> {
    let canonical = fs::canonicalize(path)?
        .into_os_string()
        .into_string()
        .map_err(|_| std::io::Error::from(ErrorKind::InvalidData))?;
    Ok(match canonical.strip_prefix(r"\\?\") {
        Some(rest) => match rest.strip_prefix(r"UNC\") {
            Some(share) => format!(r"\\{share}"),
            None => rest.to_string(),
        },
        None => canonical,
    })
}

/// The ICU root collation weight of a printable ASCII character; letters share a weight across case.
fn collation_weight(c: char) -> Option<u32> {
    const ORDER: &str = " _-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$0123456789abcdefghijklmnopqrstuvwxyz";
    match c {
        '\0'..='\x1f' | '\x7f' => None,
        c if c.is_ascii() => ORDER.find(c.to_ascii_lowercase()).map(|i| i as u32),
        // Non-ASCII has no table here; it sorts after ASCII by code point.
        c => Some(0x100 + c as u32),
    }
}

/// ICU root collation for printable ASCII paths:
/// punctuation before digits before letters, then lowercase before uppercase.
pub(crate) fn locale_compare(a: &str, b: &str) -> Ordering {
    let primary = |s: &str| s.chars().filter_map(collation_weight).collect::<Vec<_>>();
    let tertiary = |s: &str| {
        s.chars()
            .filter(|c| collation_weight(*c).is_some())
            .map(|c| c.is_ascii_uppercase())
            .collect::<Vec<_>>()
    };
    primary(a)
        .cmp(&primary(b))
        .then_with(|| tertiary(a).cmp(&tertiary(b)))
}

/// Parse Codex settings into the shared JSON shape.
pub(crate) fn parse_toml(text: &str) -> Option<Value> {
    let document = toml_edit::Document::parse(text).ok()?;
    toml_object(document.as_table())
}

fn toml_item(item: &toml_edit::Item) -> Option<Value> {
    use toml_edit::Item;
    match item {
        Item::Value(value) => toml_json(value),
        Item::Table(table) => toml_object(table),
        Item::ArrayOfTables(tables) => Some(Value::Array(
            tables
                .iter()
                .map(|table| toml_object(table))
                .collect::<Option<_>>()?,
        )),
        Item::None => unreachable!("parsed TOML has a value for every key"),
    }
}

fn toml_object(table: &dyn toml_edit::TableLike) -> Option<Value> {
    let mut map = table
        .iter()
        .map(|(key, item)| Some((key.to_owned(), toml_item(item)?)))
        .collect::<Option<Map<_, _>>>()?;
    // Settings consumers such as the MCP cleanup walk enumerate keys in this order.
    map.sort_keys();
    Some(Value::Object(map))
}

/// Convert TOML into JSON: a date becomes an empty object, a non-finite float null.
fn toml_json(value: &toml_edit::Value) -> Option<Value> {
    use toml_edit::Value as Toml;
    Some(match value {
        Toml::String(s) => Value::String(s.value().clone()),
        Toml::Integer(n) => {
            let n = *n.value();
            // An integer outside a double's safe-integer range fails the parse.
            if n.unsigned_abs() > crate::safe::MAX_SAFE_INTEGER as u64 {
                return None;
            }
            Value::from(n)
        }
        // Non-finite floats behave like null in every check: never a number, string or boolean.
        Toml::Float(f) => {
            serde_json::Number::from_f64(*f.value()).map_or(Value::Null, Value::Number)
        }
        Toml::Boolean(b) => Value::Bool(*b.value()),
        // A date is an object without enumerable members.
        Toml::Datetime(_) => Value::Object(Map::new()),
        Toml::Array(items) => Value::Array(items.iter().map(toml_json).collect::<Option<_>>()?),
        Toml::InlineTable(table) => return toml_object(table),
    })
}

/// Read a settings file; a missing file is empty, anything unreadable or malformed fails.
pub(crate) fn settings(file: &str, harness: Harness) -> Result<Map<String, Value>, ScanError> {
    read_settings(file, harness, crate::safe::MAX_CONFIG_BYTES)
}

/// Read a profile's Claude Code state file, its `claude_config`, as [`settings`] does but
/// up to [`crate::safe::MAX_STATE_BYTES`].
pub(crate) fn state(file: &str) -> Result<Map<String, Value>, ScanError> {
    read_settings(file, Harness::Claude, crate::safe::MAX_STATE_BYTES)
}

fn read_settings(file: &str, harness: Harness, max: u64) -> Result<Map<String, Value>, ScanError> {
    let bytes = match crate::safe::read_regular_capped(file, max) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Map::new()),
        Err(_) => return Err(error("cannot read settings", file, 1)),
    };
    // Node decodes UTF-8 lossily before parsing.
    let text = String::from_utf8_lossy(&bytes);
    // Antigravity reads a file saved with a byte order mark.
    let text = match harness {
        Harness::Antigravity => text.trim_start_matches('\u{feff}'),
        _ => &text,
    };
    let value = match harness {
        Harness::Claude => serde_json::from_str::<Value>(text).ok(),
        Harness::Codex => parse_toml(text),
        Harness::OpenCode => crate::opencode::parse_config(text),
        Harness::Antigravity => serde_json::from_str::<Value>(text).ok(),
    };
    match value {
        Some(Value::Object(map)) => Ok(map),
        _ => Err(error("invalid settings file", file, 1)),
    }
}

fn ttl(value: Option<&Value>) -> Option<Ttl> {
    match value?.as_str()? {
        "5m" => Some(Ttl::FiveMinutes),
        "1h" => Some(Ttl::OneHour),
        _ => None,
    }
}

/// Documented system file for an `std::env::consts::OS`; other managed delivery mechanisms remain unobserved.
pub fn managed_settings_path(os: &str) -> &'static str {
    match os {
        "macos" => "/Library/Application Support/ClaudeCode/managed-settings.json",
        "windows" => "C:\\Program Files\\ClaudeCode\\managed-settings.json",
        _ => "/etc/claude-code/managed-settings.json",
    }
}

/// Where an MDM profile puts Claude Code's `com.anthropic.claudecode` managed preferences on
/// an `std::env::consts::OS`, for the machine and for this user. Windows' HKLM registry
/// policy is not a file, so none is listed there.
fn managed_preferences_paths(os: &str) -> Vec<String> {
    const PLIST: &str = "com.anthropic.claudecode.plist";
    if os != "macos" {
        return vec![];
    }
    let mut paths = vec![format!("/Library/Managed Preferences/{PLIST}")];
    if let Ok(user) = std::env::var("USER") {
        paths.push(format!("/Library/Managed Preferences/{user}/{PLIST}"));
    }
    paths
}

/// OpenCode's platform managed configuration directory. Windows follows the drive containing
/// the system directory, rather than the process's `ProgramData` environment override.
fn opencode_system_directory(os: &str) -> String {
    match os {
        "macos" => "/Library/Application Support/opencode".into(),
        "windows" => {
            let drive = std::env::var_os("SystemDrive")
                .filter(|d| !d.is_empty())
                .unwrap_or_else(|| "C:".into());
            format!(r"{}\ProgramData\opencode", drive.to_string_lossy())
        }
        _ => "/etc/opencode".into(),
    }
}

/// OpenCode's macOS managed preferences, most specific first. OpenCode only reads the first
/// one that exists. Other platforms have no file-backed preference source.
fn opencode_managed_preferences_paths(os: &str) -> Vec<String> {
    if os != "macos" {
        return vec![];
    }
    let machine = "/Library/Managed Preferences/ai.opencode.managed.plist";
    let Some(user) = std::env::var_os("USER") else {
        return vec![machine.into()];
    };
    let user = user.to_string_lossy();
    if user.is_empty() || user == "." || user == ".." || user.contains(['/', '\\', '\0']) {
        return vec![machine.into()];
    }
    vec![
        format!("/Library/Managed Preferences/{user}/ai.opencode.managed.plist"),
        machine.into(),
    ]
}

/// Claude Code selects a single managed source per profile. Never open a displaced file.
pub(crate) struct Policy {
    file: String,
    remote: Result<Map<String, Value>, ScanError>,
    pub(crate) managed: Map<String, Value>,
}

impl Policy {
    pub(crate) fn read(options: &DiscoveryOptions, root: &str) -> Result<Self, ScanError> {
        let file = join(&[root, "remote-settings.json"]);
        let remote = settings(&file, Harness::Claude);
        let managed = if matches!(&remote, Ok(cache) if !cache.is_empty()) {
            Map::new()
        } else {
            settings(&options.managed_settings_file, Harness::Claude)?
        };
        Ok(Self {
            file,
            remote,
            managed,
        })
    }

    /// Why a control is unknown when the cache sets one of its keys or variables.
    pub(crate) fn sets(&self, keys: &[&str], variables: &[&str]) -> Option<String> {
        let remote = self.remote.as_ref().ok()?;
        let file = &self.file;
        let env = members(remote.get("env"));
        let key = keys
            .iter()
            .find(|k| remote.get(**k).is_some_and(|v| !v.is_null()))
            .map(|k| k.to_string())
            .or_else(|| {
                variables
                    .iter()
                    .find(|v| env.contains_key(**v))
                    .map(|v| format!("env.{v}"))
            })?;
        Some(format!(
            "the admin console's settings, cached in {file}, set {key}, which token-max doesn't resolve, since the cache may be stale"
        ))
    }

    fn variable(&self, matches: impl Fn(&str) -> bool) -> Option<String> {
        let env = self.remote.as_ref().ok()?.get("env")?.as_object()?;
        let key = env.keys().find(|key| matches(key))?;
        self.sets(&[], &[key])
    }

    /// Compaction evidence dates the selected source even when it sets no window.
    fn source<'a>(&'a self, managed: &'a str) -> &'a str {
        match &self.remote {
            Ok(remote) if !remote.is_empty() => &self.file,
            _ => managed,
        }
    }

    fn provider(&self) -> Option<String> {
        self.variable(|key| CLAUDE_PROVIDERS.iter().any(|p| p.variable == key))
    }

    fn speed(&self, speed: &mut SpeedControl) {
        if let Some(why) = self
            .sets(
                &["fastMode", "fastModePerSessionOptIn", "model"],
                &[
                    "CLAUDE_CODE_DISABLE_FAST_MODE",
                    "ANTHROPIC_MODEL",
                    "ANTHROPIC_BASE_URL",
                ],
            )
            .or_else(|| self.provider())
        {
            speed.resolved = false;
            speed.value = None;
            speed.reason = why;
        }
    }

    fn idle(&self, idle: &mut IdleControl) {
        let toggle = self.sets(&["idleCompaction"], &[]);
        let auto = self.sets(
            &["autoCompactEnabled"],
            &["DISABLE_AUTO_COMPACT", "DISABLE_COMPACT"],
        );
        let threshold = self.sets(&[], &["CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS"]);
        if toggle.is_some() {
            idle.value = None;
        }
        if auto.is_some() {
            idle.auto_compact = None;
        }
        if threshold.is_some() {
            idle.threshold = None;
        }
        if let Some(why) = toggle.or(auto).or(threshold) {
            idle.resolved = false;
            idle.reason = why;
        }
    }

    fn compaction(&self, windows: &mut crate::model::CompactionControls) {
        if let Some(layers) = &mut windows.layers
            && let Some(why) = self.sets(&[], crate::controls::TELEMETRY_OFF)
        {
            layers.unresolved_rollout(why);
        }
        let Some(why) = self
            .sets(
                &[
                    "autoCompactWindow",
                    "modelSettings",
                    "autoCompactEnabled",
                    "model",
                    "modelOverrides",
                    "modelPicker",
                ],
                &[],
            )
            .or_else(|| {
                self.variable(|key| {
                    crate::controls::window_environment(key)
                        && !crate::controls::TELEMETRY_OFF.contains(&key)
                })
            })
            .or_else(|| self.provider())
        else {
            return;
        };
        for window in std::iter::once(&mut windows.default).chain(windows.models.values_mut()) {
            window.unresolve(&why);
        }
        windows.percent = None;
    }

    fn background(&self, controls: &mut [BackgroundControl]) {
        use crate::model::BackgroundFeature::*;
        for control in controls {
            let why = match control.feature {
                PromptSuggestions => self
                    .sets(
                        &["promptSuggestionEnabled"],
                        &["CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION"],
                    )
                    .or_else(|| {
                        self.variable(|key| {
                            crate::controls::CLAUDE_FLAGS_OFF
                                .iter()
                                .any(|(k, _)| *k == key)
                        })
                    })
                    .or_else(|| self.provider()),
                SessionRecaps => self.sets(
                    &["awaySummaryEnabled"],
                    &["CLAUDE_CODE_ENABLE_AWAY_SUMMARY"],
                ),
                GoalCheckIns => self.sets(&[], &["CLAUDE_CODE_GOAL_CHECKIN_MINUTES"]),
                AgentProgressSummaries => {
                    self.sets(&[], &[crate::controls::PROGRESS_SUMMARIES_OFF])
                }
                AutoRecaps => continue,
            };
            if let Some(why) = why {
                unresolved_background(std::slice::from_mut(control), "admin console policy", &why);
            }
        }
    }
}

/// The settings and variables Claude's auto memory reads.
const MEMORY_KEYS: (&[&str], &[&str]) =
    (&["autoMemoryEnabled"], &["CLAUDE_CODE_DISABLE_AUTO_MEMORY"]);

/// The settings and variables Claude's main-session model and effort read.
const EFFORT_KEYS: (&[&str], &[&str]) = (
    &["model", "effortLevel", "maxEffortLevel", "modelSettings"],
    &["ANTHROPIC_MODEL", "CLAUDE_CODE_EFFORT_LEVEL"],
);

/// Settle whether Claude Code's managed `lockedEffortLevel` decides a profile's effort:
/// None when no managed source in force sets it or the latest session's Claude Code
/// predates it, the managed file's lock when that file is the source in force, and why it
/// is unknown when a source token-max can't read, or a cache that may be stale, may set it.
/// A nonempty cache without the lock is taken as in force, as it is for every other reader.
///
/// Claude Code takes most managed keys from the first source that delivers any policy:
/// the admin console's settings, cached in `remote-settings.json`, then an MDM profile,
/// then the managed file merged with `managed-settings.d`.
fn effort_lock<'a>(
    options: &'a DiscoveryOptions,
    managed: &'a Map<String, Value>,
    remote: &Result<Map<String, Value>, ScanError>,
    remote_file: &str,
    version: Option<&str>,
) -> Result<Option<crate::effort::Lock<'a>>, String> {
    use crate::effort::{LOCK_KEY, LOCKED_EFFORT};
    let managed_file = options.managed_settings_file.as_str();
    let mut unread: Vec<String> = vec![];
    match remote {
        Err(_) => unread.push(format!(
            "the admin console's settings, cached in {remote_file}, can't be read"
        )),
        Ok(remote) if remote.contains_key(LOCK_KEY) => unread.push(format!(
            "the admin console's settings, cached in {remote_file}, set {LOCK_KEY}, and the cache may be stale"
        )),
        // A nonempty cache is the one managed source in force, so neither the managed file
        // nor the sources it outranks set the lock.
        Ok(remote) if !remote.is_empty() => return Ok(None),
        Ok(_) => {}
    }
    let drop_ins = std::path::Path::new(managed_file).with_file_name("managed-settings.d");
    let has_drop_in = match fs::read_dir(&drop_ins) {
        Ok(entries) => entries
            .flatten()
            .any(|e| e.path().extension().is_some_and(|x| x == "json")),
        Err(e) => e.kind() != ErrorKind::NotFound,
    };
    if has_drop_in {
        unread.push(format!(
            "{}, which token-max doesn't read, may set {LOCK_KEY}",
            drop_ins.display()
        ));
    }
    for plist in &options.managed_preferences {
        if !matches!(fs::metadata(plist), Err(e) if e.kind() == ErrorKind::NotFound) {
            unread.push(format!(
                "the MDM profile {plist}, which token-max doesn't read, may set {LOCK_KEY}"
            ));
        }
    }
    let lock = managed.get(LOCK_KEY);
    if unread.is_empty() && lock.is_none() {
        return Ok(None);
    }
    match version.filter(|v| crate::version::plain(v).is_some()) {
        // An older Claude Code ignores the key wherever it is set.
        Some(v) if !LOCKED_EFFORT.met(Some(v)) => return Ok(None),
        Some(_) => {}
        None => unread.push(format!(
            "the latest main session recorded no Claude Code version, and only {} and later honor {LOCK_KEY}",
            LOCKED_EFFORT.number()
        )),
    }
    if !unread.is_empty() {
        return Err(unread.join("; "));
    }
    Ok(lock.map(|value| crate::effort::Lock {
        value,
        file: managed_file,
    }))
}

/// The settings that own a profile's TTL controls.
struct TtlSources<'a> {
    policy: Option<&'a Policy>,
    /// Merged effective settings, for the setting values themselves.
    config: &'a Map<String, Value>,
    env: &'a Env,
    file: &'a str,
    managed: &'a Map<String, Value>,
    managed_file: &'a str,
    /// Settings in precedence order; defaults to the merged config then the managed file.
    scopes: Option<&'a [SettingsScope<'a>]>,
    /// How the profile pays, which picks the main conversation's default.
    billing: Option<Billing>,
}

fn ttl_controls(sources: &TtlSources) -> (PerBucket<TtlControl>, Option<&'static str>) {
    let TtlSources {
        policy,
        config,
        env,
        file,
        managed,
        managed_file,
        scopes,
        billing,
    } = *sources;
    let default_scopes = [
        SettingsScope { config, file },
        SettingsScope {
            config: managed,
            file: managed_file,
        },
    ];
    let scopes = scopes.unwrap_or(&default_scopes);
    let setting_owner = |key: &str| {
        let source = highest(scopes, key).map_or(file, |(_, f)| f);
        SettingOwner::key(source, key)
    };
    let environment = scoped_environment(scopes, env);
    let provider = claude_provider(&environment);
    let is = |key: &str| environment.is(key, "1");
    let env_owner = |key: &str| {
        environment
            .owners
            .get(key)
            .cloned()
            .unwrap_or_else(|| SettingOwner::key(file, format!("env.{key}")))
    };
    let bucket = |subagent: bool| {
        let (variable, key) = if subagent {
            (
                "CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL",
                "subagentPromptCacheTtl",
            )
        } else {
            ("CLAUDE_CODE_PROMPT_CACHE_TTL", "promptCacheTtl")
        };
        let mut value = None;
        let mut owner = setting_owner(key);
        if let Some(policy) = policy
            && let Some(reason) = policy
                .sets(
                    &[key],
                    &[
                        variable,
                        "DISABLE_PROMPT_CACHING",
                        "FORCE_PROMPT_CACHING_5M",
                        "ENABLE_PROMPT_CACHING_1H",
                    ],
                )
                .or_else(|| if subagent { None } else { policy.provider() })
        {
            return TtlControl {
                value: None,
                owner: SettingOwner::key(&policy.file, key),
                reason,
                varies: false,
            };
        }
        let reason;
        if is("DISABLE_PROMPT_CACHING") {
            reason = "prompt caching is disabled";
        } else if is("FORCE_PROMPT_CACHING_5M") {
            value = Some(Ttl::FiveMinutes);
            owner = env_owner("FORCE_PROMPT_CACHING_5M");
            reason = "environment override";
        } else if let Some(t) = ttl(environment.values.get(variable)) {
            value = Some(t);
            owner = env_owner(variable);
            reason = "environment override";
        } else if let Some(t) = ttl(config.get(key)) {
            value = Some(t);
            reason = "current user/managed setting";
        } else if is("ENABLE_PROMPT_CACHING_1H") {
            value = Some(Ttl::OneHour);
            owner = env_owner("ENABLE_PROMPT_CACHING_1H");
            reason = "environment override; agent frontmatter may take precedence";
        } else if subagent {
            value = Some(Ttl::FiveMinutes);
            reason = "documented default; agent frontmatter and server helpers may override";
        } else if provider.is_some() {
            value = Some(Ttl::FiveMinutes);
            reason = "explicit cloud-provider billing default";
        } else if let Some(billing) = billing {
            value = Some(billing.main_ttl());
            reason = match billing {
                Billing::Plan => TTL_PLAN_DEFAULT,
                Billing::Api => TTL_API_DEFAULT,
            };
        } else {
            reason = TTL_BILLING_UNKNOWN;
        }
        TtlControl {
            value,
            owner,
            reason: reason.into(),
            varies: false,
        }
    };
    (
        PerBucket {
            main: bucket(false),
            subagent: bucket(true),
        },
        provider.map(|p| p.pricing),
    )
}

/// An answered billing default holds only where every recorded project defaults the same way.
/// A project that sends its requests to a cloud provider defaults the main conversation to 5m
/// under the same unset setting as a plan's 1h, so the profile's main default is unknown
/// again, as without an answer, and pinning the replay's winner covers both.
fn unanswer_mixed_defaults(profile: &mut Profile) {
    let answered = |t: &TtlControl| t.reason == TTL_PLAN_DEFAULT || t.reason == TTL_API_DEFAULT;
    let main = &profile.ttl.main;
    if !answered(main) {
        return;
    }
    let mixed = profile
        .idle_directories
        .iter()
        .flatten()
        .filter_map(|(_, c)| c.ttl.as_ref())
        .any(|t| t.main.owner == main.owner && t.main.value != main.value);
    if !mixed {
        return;
    }
    let unknown = |t: &mut TtlControl| {
        if answered(t) {
            t.value = None;
            t.reason = TTL_BILLING_UNKNOWN.into();
        }
    };
    unknown(&mut profile.ttl.main);
    for control in profile.idle_directories.iter_mut().flatten() {
        if let Some(ttl) = &mut control.1.ttl {
            unknown(&mut ttl.main);
        }
    }
    profile.billing = None;
}

/// Provider inferred at a recorded directory, including a return to the public API.
#[derive(Debug)]
pub(crate) enum ProjectProvider {
    Resolved(Option<&'static str>),
    Unknown,
}

/// Price catalog by profile and working directory.
pub(crate) type ProjectProviders = IndexMap<String, IndexMap<String, ProjectProvider>>;

/// Each existing recorded directory's cache TTLs for a Claude profile under `env`: the user,
/// project, local and managed settings Claude Code reads there. Subagents count, since they
/// read the same files. A missing directory runs nothing more, so it decides no current value.
/// `known` holds directories already read, which keep that one observation. A directory whose
/// project settings can't be read decides none either, and is recorded on the profile.
fn directory_ttls(
    options: &DiscoveryOptions,
    policy: &Policy,
    profile: &mut Profile,
    env: Option<&Env>,
    requests: &[Request],
    providers: &mut ProjectProviders,
    known: IndexMap<String, PerBucket<TtlControl>>,
) -> Result<IndexMap<String, PerBucket<TtlControl>>, ScanError> {
    let mut result = known;
    let providers = providers.entry(profile.id.clone()).or_default();
    let unread: Vec<&str> =
        directories(requests.iter().filter(|r| r.profiles.contains(&profile.id)))
            .into_iter()
            .filter(|cwd| !result.contains_key(*cwd))
            .collect();
    if unread.is_empty() {
        return Ok(result);
    }
    let managed_file = options.managed_settings_file.as_str();
    let user = options.settings(&profile.settings_file, Harness::Claude)?;
    let managed = &policy.managed;
    for cwd in unread {
        if !existing_directory(cwd)? {
            continue;
        }
        let [
            (project_file, project),
            (legacy_file, legacy),
            (local_file, local),
        ] = match claude_project_settings(cwd, options, &mut profile.unreadable_project_files)? {
            Ok(read) => read,
            Err(broken) => {
                providers.insert(cwd.to_string(), ProjectProvider::Unknown);
                result.insert(cwd.to_string(), unknown_ttls(&broken));
                continue;
            }
        };
        let project_plugins = profile
            .claude_project_plugins
            .entry(cwd.to_string())
            .or_default();
        for config in [&project, &legacy, &local] {
            project_plugins.extend(plugin_names(config));
        }
        if options.defaults {
            for file in [&project_file, &legacy_file, &local_file] {
                if let Ok(config) = settings(file, Harness::Claude) {
                    project_plugins.extend(plugin_names(&config));
                }
            }
        }
        // Even when T3 policy or launch settings prevent resolving controls,
        // a project provider override makes the profile price unsafe to assume.
        let Some(env) = env else {
            if [&project, &legacy, &local].iter().any(|config| {
                let vars = members(config.get("env"));
                CLAUDE_PROVIDERS
                    .iter()
                    .any(|p| vars.contains_key(p.variable))
            }) {
                providers.insert(cwd.to_string(), ProjectProvider::Unknown);
            }
            continue;
        };
        let scopes = [
            SettingsScope {
                config: &user,
                file: &profile.settings_file,
            },
            SettingsScope {
                config: &project,
                file: &project_file,
            },
            SettingsScope {
                config: &legacy,
                file: &legacy_file,
            },
            SettingsScope {
                config: &local,
                file: &local_file,
            },
            SettingsScope {
                config: managed,
                file: managed_file,
            },
        ];
        let config = merged(&[&user, &project, &legacy, &local, managed]);
        let (ttl, provider) = ttl_controls(&TtlSources {
            policy: Some(policy),
            config: &config,
            env,
            file: &profile.settings_file,
            managed,
            managed_file,
            scopes: Some(&scopes),
            billing: profile.billing,
        });
        providers.insert(cwd.to_string(), ProjectProvider::Resolved(provider));
        result.insert(cwd.to_string(), ttl);
    }
    Ok(result)
}

/// A profile's TTL is one value only when every recorded project its requests ran in gets
/// it from the same owner at the same value; otherwise it `varies`, and each directory keeps
/// its own. An unset default whose billing is unknown does not vary while every project
/// leaves it to the same setting, since pinning it covers them.
pub(crate) fn settle_ttls<'d>(
    profile: &mut Profile,
    directories: impl Iterator<Item = &'d str> + Clone,
) {
    for bucket in [crate::model::Bucket::Main, crate::model::Bucket::Subagent] {
        let ttl = profile.ttl.get(bucket);
        let pinnable = ttl.value.is_none() && ttl.reason == TTL_BILLING_UNKNOWN;
        let owner = crate::rows::canonical(&ttl.owner);
        // Pinning a TTL covers another default, but not a project that turns caching off.
        let varies = directories
            .clone()
            .filter_map(|cwd| profile.ttl_directories.get(cwd))
            .map(|d| d.get(bucket))
            .any(|d| {
                crate::rows::canonical(&d.owner) != owner
                    || (d.value != ttl.value && !pinnable)
                    || (pinnable && d.value.is_none() && d.reason != ttl.reason)
            });
        if varies {
            let ttl = profile.ttl.get_mut(bucket);
            ttl.varies = true;
            ttl.reason = TTL_PROJECTS_DIFFER.into();
            // The window replay applies one TTL across the profile, so its comparison is
            // unknown too, as under unresolved T3 ownership.
            let compaction = &mut profile.compaction;
            compaction.default.comparison_unknown = Some(TTL_PROJECTS_DIFFER.into());
            for c in compaction.models.values_mut() {
                c.comparison_unknown = Some(TTL_PROJECTS_DIFFER.into());
            }
        }
    }
}

/// Why a profile's TTL has no one value: its recorded projects set it differently.
pub const TTL_PROJECTS_DIFFER: &str = "recorded projects set it differently, so no one value describes every request; each project's own settings decide its sessions";

/// Why an unset main-conversation TTL has no known value: Claude Code picks it by billing.
pub const TTL_BILLING_UNKNOWN: &str = "billing state is unknown; main default can change from a Claude plan's included usage to usage credits";
/// An unset main-conversation TTL on a profile answered as paid by a Claude plan.
pub const TTL_PLAN_DEFAULT: &str = "Claude plan default, as answered; requests past the plan's included usage are paid with usage credits and get 5m";
/// An unset main-conversation TTL on a profile answered as paid by an API key or usage credits.
pub const TTL_API_DEFAULT: &str = "API key or usage credits default, as answered";

/// Codex's byte budget for the AGENTS.md chain it loads.
const AGENTS_BUDGET: &str = "project_doc_max_bytes";

/// Settings that current or planned checks consume; anything else is never retained.
const STRUCTURAL_SETTINGS: [&str; 20] = [
    "project_doc_max_bytes",
    "bashOutputMaxChars",
    "tool_output_token_limit",
    "promptCacheTtl",
    "subagentPromptCacheTtl",
    "idleCompaction",
    "fastMode",
    "fastModePerSessionOptIn",
    "autoCompact",
    "autoCompactEnabled",
    "autoCompactWindow",
    "model",
    "model_provider",
    "service_tier",
    "model_auto_compact_token_limit",
    "model_auto_compact_token_limit_scope",
    "model_post_turn_compact_threshold_percent",
    "model_context_window",
    "effort",
    "realtime_active",
];

/// Retain only settings that current or planned checks consume.
pub fn structural_settings(config: &Map<String, Value>) -> IndexMap<String, Scalar> {
    let mut result = IndexMap::default();
    for key in STRUCTURAL_SETTINGS {
        let value = config.get(key).unwrap_or(&Value::Null);
        let scalar = match value {
            Value::Bool(b) => Scalar::Bool(*b),
            Value::Number(n) => Scalar::Number(n.as_f64().unwrap_or_default()),
            other => match label(other) {
                Some(text) => Scalar::Text(text),
                None => continue,
            },
        };
        result.insert(key.to_string(), scalar);
    }
    result
}

/// Merge settings objects key by key like `Object.assign`, with their `env` objects merged too.
fn merged(configs: &[&Map<String, Value>]) -> Map<String, Value> {
    let mut result = Map::new();
    let mut env = Map::new();
    for config in configs {
        result.extend(config.iter().map(|(k, v)| (k.clone(), v.clone())));
        env.extend(
            members(config.get("env"))
                .iter()
                .map(|(k, v)| (k.clone(), v.clone())),
        );
    }
    result.insert("env".into(), Value::Object(env));
    result
}

/// Each distinct recorded working directory, in first-seen order.
pub(crate) fn directories<'a>(requests: impl Iterator<Item = &'a Request>) -> IndexSet<&'a str> {
    requests
        .filter_map(|r| r.cwd.as_deref().filter(|cwd| !cwd.is_empty()))
        .collect()
}

/// Directories from the recorded cwd up to the nearest project marker, closest first.
pub(crate) fn project_directories(cwd: &str, markers: &[String]) -> Result<Vec<String>, ScanError> {
    let mut paths = vec![];
    let mut path = cwd;
    loop {
        paths.push(path.to_string());
        if markers.is_empty() {
            return Ok(paths);
        }
        for marker in markers {
            match fs::metadata(std::path::Path::new(path).join(marker)) {
                Ok(_) => return Ok(paths),
                Err(e) if absent(e.kind()) => {}
                Err(_) => return Err(error("cannot inspect project scope", path, 0)),
            }
        }
        if dirname(path) == path {
            return Ok(vec![cwd.to_string()]);
        }
        path = dirname(path);
    }
}

/// Where a checkout's Git metadata lives, read from Git's path metadata alone.
#[derive(Debug, PartialEq)]
pub(crate) struct GitDir {
    /// The directory holding the repository's shared `config`.
    pub common: String,
    /// Whether the checkout is a linked worktree, whose common directory belongs to another.
    pub linked: bool,
}

/// The Git directory of the checkout rooted at `root`, or None when it has no `.git`.
pub(crate) fn git_dir(root: &str) -> Result<Option<GitDir>, ScanError> {
    let dotgit = join(&[root, ".git"]);
    let meta = match fs::metadata(&dotgit) {
        Ok(meta) => meta,
        Err(e) if absent(e.kind()) => return Ok(None),
        Err(_) => return Err(error("cannot inspect git directory", &dotgit, 0)),
    };
    let own = |common: String| {
        Ok(Some(GitDir {
            common,
            linked: false,
        }))
    };
    if meta.is_dir() {
        return own(dotgit);
    }
    if !meta.is_file() {
        return Err(error("unsupported git directory pointer", &dotgit, 0));
    }
    let text =
        git_text(&dotgit).map_err(|_| error("cannot read git directory pointer", &dotgit, 0))?;
    let gitdir = text
        .trim()
        .strip_prefix("gitdir: ")
        .filter(|p| !p.is_empty() && !p.contains(['\n', '\r']))
        .ok_or_else(|| error("invalid git directory pointer", &dotgit, 0))?;
    let gitdir = std::path::Path::new(root).join(gitdir);
    let common_file = gitdir.join("commondir");
    // Never opened unless it is a file, so a named pipe can't block the scan.
    if fs::metadata(&common_file).is_ok_and(|m| !m.is_file()) {
        return Err(error(
            "unsupported git common directory pointer",
            &common_file.to_string_lossy(),
            0,
        ));
    }
    let common = match git_text(&common_file) {
        Ok(text) => text,
        // A submodule's own directory, not a linked worktree.
        Err(e) if absent(e.kind()) => return own(gitdir.to_string_lossy().into_owned()),
        Err(_) => {
            return Err(error(
                "cannot read git common directory",
                &common_file.to_string_lossy(),
                0,
            ));
        }
    };
    let common = common.trim();
    if common.is_empty() || common.contains(['\n', '\r']) {
        return Err(error(
            "invalid git common directory",
            &common_file.to_string_lossy(),
            0,
        ));
    }
    let common = realpath(&gitdir.join(common).to_string_lossy()).map_err(|_| {
        error(
            "cannot resolve git common directory",
            &common_file.to_string_lossy(),
            0,
        )
    })?;
    Ok(Some(GitDir {
        common,
        linked: true,
    }))
}

/// One of Git's small pointer files as UTF-8 text, read as any untrusted config is.
fn git_text(file: impl AsRef<std::path::Path>) -> std::io::Result<String> {
    let bytes = crate::safe::read_regular_capped(file, crate::safe::MAX_CONFIG_BYTES)?;
    String::from_utf8(bytes).map_err(|_| ErrorKind::InvalidData.into())
}

/// The main checkout of a linked worktree, reading only Git's path metadata.
pub(crate) fn main_checkout(root: &str) -> Result<String, ScanError> {
    let Some(GitDir {
        common,
        linked: true,
    }) = git_dir(root)?
    else {
        return Ok(root.into());
    };
    // Like Claude Code, a common directory outside a checkout (a bare repository, or a
    // submodule under .git/modules) is itself the root; lacking .git, it owns no local file.
    if std::path::Path::new(&common)
        .file_name()
        .is_some_and(|n| n == ".git")
    {
        Ok(dirname(&common).into())
    } else {
        Ok(common)
    }
}

/// Claude keeps the local file at the main root only for user-owned Unix repositories.
fn claude_local_root(root: &str, options: &DiscoveryOptions) -> Result<Option<String>, ScanError> {
    #[cfg(windows)]
    {
        let _ = (root, options);
        Ok(None)
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let main = main_checkout(root)?;
        if realpath(&main).map_err(|_| error("cannot resolve local settings root", &main, 0))?
            == realpath(&options.home)
                .map_err(|_| error("cannot resolve home directory", &options.home, 0))?
        {
            return Ok(None);
        }
        for path in [&main, &join(&[&main, ".git"]), &join(&[&main, ".claude"])] {
            match fs::metadata(path) {
                // getuid has no preconditions and does not mutate process state.
                Ok(meta) if meta.uid() == unsafe { libc::getuid() } => {}
                Ok(_) => return Ok(None),
                Err(e) if absent(e.kind()) && path.ends_with(".claude") => {}
                Err(e) if absent(e.kind()) => return Ok(None),
                Err(_) => return Err(error("cannot inspect local settings ownership", path, 0)),
            }
        }
        Ok(Some(main))
    }
}

/// Leave each control unresolved for `reason`, which `scope` names in a few words so a report
/// can tell the groups of directories that resolved apart.
fn unresolved_background(controls: &mut [BackgroundControl], scope: &str, reason: &str) {
    for control in controls {
        control.value = None;
        control.reason = reason.into();
        control.scope = Some(scope.into());
    }
}

/// Whether a recorded working directory still exists as an absolute directory.
pub(crate) fn existing_directory(cwd: &str) -> Result<bool, ScanError> {
    match fs::metadata(cwd) {
        Ok(meta) => Ok(meta.is_dir() && std::path::Path::new(cwd).is_absolute()),
        Err(e) if absent(e.kind()) => Ok(false),
        Err(_) => Err(error("cannot inspect working directory", cwd, 0)),
    }
}

/// Record a project-level settings file that can't be read, once, however its path is spelled.
fn leave_out(left_out: &mut Vec<String>, file: &str) {
    if !left_out.iter().any(|f| same_file(f, file)) {
        left_out.push(file.into());
    }
}

/// A directory's cache TTLs when its project settings `files` can't be read: unknown, owned
/// by those files, so the profile's TTL varies across its projects.
fn unknown_ttls(files: &[String]) -> PerBucket<TtlControl> {
    let control = TtlControl {
        value: None,
        owner: SettingOwner::new(Site::Unresolved(files.join(", "))),
        reason: unreadable_project(files),
        varies: false,
    };
    PerBucket {
        main: control.clone(),
        subagent: control,
    }
}

/// Why a project's settings-derived values are unresolved when `files` can't be read.
pub(crate) fn unreadable_project(files: &[String]) -> String {
    format!(
        "project settings {} can't be read or parsed, so what they set there is unknown",
        files.join(", ")
    )
}

/// The project, legacy local and local settings Claude reads at an existing `cwd`, each with
/// its file; or, when one can't be read, each such file, also recorded on the profile.
pub(crate) fn claude_project_settings(
    cwd: &str,
    options: &DiscoveryOptions,
    left_out: &mut Vec<String>,
) -> Result<Result<[SettingsFile; 3], Vec<String>>, ScanError> {
    let files = claude_project_files(cwd, options)?;
    let mut broken: Vec<String> = vec![];
    let read = files.map(|file| {
        let config = options.project_settings(&file, Harness::Claude, left_out);
        // At a checkout's root the two local files are one.
        if config.is_none() && !broken.contains(&file) {
            broken.push(file.clone());
        }
        (file, config.unwrap_or_default())
    });
    Ok(match broken.is_empty() {
        true => Ok(read),
        false => Err(broken),
    })
}

/// The project, legacy local and local settings files Claude reads at an existing `cwd`.
pub(crate) fn claude_project_files(
    cwd: &str,
    options: &DiscoveryOptions,
) -> Result<[String; 3], ScanError> {
    let paths = project_directories(cwd, &[".git".into()])?;
    let root = paths.last().expect("cwd is included");
    let local_root = claude_local_root(root, options)?;
    Ok([
        join(&[cwd, ".claude", "settings.json"]),
        join(&[cwd, ".claude", "settings.local.json"]),
        join(&[
            local_root.as_deref().unwrap_or(cwd),
            ".claude",
            "settings.local.json",
        ]),
    ])
}

/// Resolve each Claude profile's `crossSessionInbound` at its latest main-session request's
/// directory, as auto memory's is; without an existing one, user and managed settings decide.
/// It runs once T3 has attributed requests, so an instance reads its own sessions' directory,
/// and a request whose owner T3 can't settle decides for no profile.
pub fn discover_inbound(
    options: &DiscoveryOptions,
    profiles: &mut [Profile],
    requests: &[Request],
) -> Result<(), ScanError> {
    let managed_file = options.managed_settings_file.as_str();
    let t3 = t3_instances(profiles);
    for profile in profiles.iter_mut().filter(|p| p.harness == Harness::Claude) {
        let policy = Policy::read(options, &profile.root)?;
        let managed = &policy.managed;
        let user = options.settings(&profile.settings_file, Harness::Claude)?;
        let directory = latest_settled(requests, profile, &t3)?.directory;
        let (repository, unresolved) = match directory {
            Some(cwd) => match claude_project_configs(options, profile, cwd)? {
                Ok(configs) => (configs, None),
                Err(why) => (vec![], Some(why)),
            },
            None => (vec![], None),
        };
        let scopes: Vec<SettingsScope> = repository
            .iter()
            .map(|(file, config)| SettingsScope { config, file })
            .collect();
        let mut inbound = InboundControl {
            directory: directory.map(String::from),
            ..claude_inbound(
                SettingsScope {
                    config: managed,
                    file: managed_file,
                },
                SettingsScope {
                    config: &user,
                    file: &profile.settings_file,
                },
                &scopes,
            )?
        };
        inbound.unresolved = unresolved.or_else(|| policy.sets(&["crossSessionInbound"], &[]));
        profile.inbound = Some(inbound);
    }
    Ok(())
}

/// Every T3 instance's profile ID.
fn t3_instances(profiles: &[Profile]) -> HashSet<String> {
    profiles
        .iter()
        .filter(|p| p.t3.is_some())
        .map(|p| p.id.to_string())
        .collect()
}

/// Whether T3 settled that `profile` owns `r`. A request whose owner T3 can't settle keeps
/// every candidate, so a native profile counts only requests that name no T3 instance, and
/// an instance only those that name it alone. One T3 marked unsettled decides for no one,
/// even when it names a single candidate. Nor is a Codex session T3 started, by its
/// originator, a native profile's.
fn owned_by(r: &Request, profile: &Profile, t3: &HashSet<String>) -> bool {
    if !r.profiles.iter().any(|p| **p == *profile.id) || crate::t3::unsettled(r) {
        return false;
    }
    if profile.t3.is_some() {
        r.profiles.iter().all(|p| **p == *profile.id)
    } else {
        !r.profiles.iter().any(|p| t3.contains(p)) && !crate::t3::started(r)
    }
}

/// Where a profile's own settled main-session requests last ran, and the model they recorded.
struct Latest<'a> {
    /// The latest settled request's directory, when it still exists.
    directory: Option<&'a str>,
    /// The model the latest settled main session ran most.
    model: Option<&'a str>,
    /// The Claude Code version the latest settled request recorded.
    version: Option<&'a str>,
}

/// Find where `profile`'s own latest main-session request ran, among those T3 settled to it:
/// a T3 thread that shares the profile's history never decides, nor does a request whose
/// owner T3 can't settle. It runs once T3 has attributed requests.
fn latest_settled<'a>(
    requests: &'a [Request],
    profile: &Profile,
    t3: &HashSet<String>,
) -> Result<Latest<'a>, ScanError> {
    let mine: Vec<&Request> = requests
        .iter()
        .filter(|r| r.agent == Agent::Main && owned_by(r, profile, t3))
        .collect();
    let deciding = crate::memory::deciding_request(&mine);
    let latest = deciding.and_then(|r| r.cwd.as_deref());
    Ok(Latest {
        version: deciding.and_then(|r| r.version.as_deref()),
        directory: match latest {
            Some(cwd) if existing_directory(cwd)? => Some(cwd),
            _ => None,
        },
        model: latest_model(&mine),
    })
}

/// A model only requests T3 left unsettled recorded is no evidence for `profile`, but saying
/// none was recorded would be wrong, so name the reason the default is unknown.
fn note_unsettled_model(
    effort: &mut crate::model::EffortControl,
    profile: &Profile,
    requests: &[Request],
) {
    if effort.unresolved.as_deref() == Some(crate::effort::NO_MODEL)
        && requests.iter().any(|r| {
            r.agent == Agent::Main
                && r.model.is_some()
                && r.profiles.iter().any(|p| **p == *profile.id)
        })
    {
        effort.unresolved = Some(crate::effort::UNSETTLED_MODEL.into());
    }
}

/// A settings file and what it holds.
pub(crate) type SettingsFile = (String, Map<String, Value>);

/// The Claude settings files `profile` reads at an existing `cwd`, besides its own: a session
/// in the home directory reads the user's own file as its project's. When one can't be read,
/// why what they set is unknown instead, with the profile recording the file.
fn claude_project_configs(
    options: &DiscoveryOptions,
    profile: &mut Profile,
    cwd: &str,
) -> Result<Result<Vec<SettingsFile>, String>, ScanError> {
    let mut configs = vec![];
    let mut broken = vec![];
    for file in claude_project_files(cwd, options)? {
        if !same_file(&file, &profile.settings_file) {
            match options.project_settings(
                &file,
                Harness::Claude,
                &mut profile.unreadable_project_files,
            ) {
                Some(config) => configs.push((file, config)),
                // At a checkout's root the two local files are one.
                None if broken.contains(&file) => {}
                None => broken.push(file),
            }
        }
    }
    Ok(match broken.is_empty() {
        true => Ok(configs),
        false => Err(unreadable_project(&broken)),
    })
}

/// Resolve each native Claude profile's auto memory, main-session effort, advisor and model
/// allowlist at its latest main-session request's directory; without an existing one, the
/// user and managed files decide. A nonempty admin-console cache replaces the managed file. It runs once T3 has attributed requests, so a T3 thread that shares the
/// profile's history never decides them, nor does a request whose owner T3 can't settle.
pub fn discover_latest_claude_controls(
    options: &DiscoveryOptions,
    profiles: &mut [Profile],
    requests: &[Request],
) -> Result<(), ScanError> {
    let env = &options.env;
    let empty = Env::default();
    let default_root = join(&[&options.home, ".claude"]);
    let configured = env.get("CLAUDE_CONFIG_DIR").unwrap_or(&default_root);
    let active = realpath(&resolve(configured)).unwrap_or_default();
    let managed_file = options.managed_settings_file.as_str();
    let t3 = t3_instances(profiles);
    let native = profiles
        .iter_mut()
        .filter(|p| p.harness == Harness::Claude && p.t3.is_none());
    // T3 resolves its instances' controls itself, and they get no advisor: T3 picks each
    // thread's main model, which an advisor ranks against.
    for profile in native {
        let user = options.settings(&profile.settings_file, Harness::Claude)?;
        let local_env = if active == profile.root { env } else { &empty };
        let Latest {
            directory,
            model,
            version,
        } = latest_settled(requests, profile, &t3)?;
        let (project, unresolved) = match directory {
            Some(cwd) => match claude_project_configs(options, profile, cwd)? {
                Ok(configs) => (configs, None),
                Err(why) => (vec![], Some(why)),
            },
            None => (vec![], None),
        };
        let policy = Policy::read(options, &profile.root)?;
        let remote_file = &policy.file;
        let scopes: Vec<SettingsScope> = std::iter::once(SettingsScope {
            config: &user,
            file: &profile.settings_file,
        })
        .chain(
            project
                .iter()
                .map(|(file, config)| SettingsScope { config, file }),
        )
        .chain(std::iter::once(SettingsScope {
            config: &policy.managed,
            file: managed_file,
        }))
        .collect();
        let mut memory = MemoryControl {
            directory: directory.map(Into::into),
            ..claude_memory(&scopes, local_env)?
        };
        memory.unresolved = policy.sets(MEMORY_KEYS.0, MEMORY_KEYS.1);
        let (lock, lock_unknown) = match effort_lock(
            options,
            &policy.managed,
            &policy.remote,
            remote_file,
            version,
        ) {
            Ok(lock) => (lock, None),
            Err(why) => (None, Some(why)),
        };
        profile.allowlist = match &policy.remote {
            Ok(remote) => {
                let remote = SettingsScope {
                    config: remote,
                    file: remote_file,
                };
                crate::allowlist::control(&scopes, managed_file, remote)
            }
            Err(_) => Some(Allowlist::Unknown(format!(
                "the admin console's settings, cached in {remote_file}, can't be read"
            ))),
        };
        // A project file that can't be read may set its own allowlist.
        if let Some(why) = &unresolved {
            profile.allowlist = Some(Allowlist::Unknown(why.clone()));
        }
        // Read before effort: the list picks the version a model alias runs as.
        let mut effort = claude_effort(&crate::effort::ClaudeInput {
            scopes: &scopes,
            user_file: &profile.settings_file,
            env: local_env,
            recorded: model,
            lock,
            allowlist: profile.allowlist.as_ref(),
        })?;
        note_unsettled_model(&mut effort, profile, requests);
        // A model that takes no level has nothing a lock could set, but the pick a card
        // would switch it to may take one.
        if let Some(why) = lock_unknown {
            let lock_unknown = |control: &mut crate::model::EffortControl| {
                if control.unresolved.is_none() && control.level.is_some() {
                    control.unresolved = Some(format!("{} {why}", crate::effort::LOCK_UNKNOWN));
                }
            };
            if let Some(picked) = effort.picked.as_deref_mut() {
                lock_unknown(picked);
            }
            lock_unknown(&mut effort);
        }
        // A cached model, level or cap may replace both the line's and the pick's.
        if let Some(why) = policy
            .sets(EFFORT_KEYS.0, EFFORT_KEYS.1)
            .or_else(|| policy.provider())
        {
            if let Some(picked) = effort.picked.as_deref_mut() {
                picked.unresolved.get_or_insert_with(|| why.clone());
            }
            effort.unresolved.get_or_insert(why);
        }
        // A cached main model leaves the one an advisor would rank against unknown.
        if policy.sets(&["model"], &["ANTHROPIC_MODEL"]).is_some() {
            effort.model = None;
        }
        if let Some(why) = &unresolved {
            memory.unresolved = Some(why.clone());
            effort.unresolved = Some(why.clone());
        }
        profile.memory = Some(memory);
        profile.effort = Some(effort);
        // Read where effort is: the advisor card ranks against that main-session default.
        let mut advisor = crate::advisor::control(&scopes, local_env, &profile.settings_file);
        advisor.unresolved = policy
            .sets(&["advisorModel"], crate::advisor::VARIABLES)
            .or_else(|| policy.provider());
        // Claude Code disables an advisor the allowlist blocks for the whole session.
        if advisor.blocked.is_none()
            && let (Some(model), Some(list)) = (&advisor.model, &profile.allowlist)
            && let crate::allowlist::Verdict::Blocked(why) = list.verdict(model)
        {
            advisor.blocked = Some(why);
        }
        profile.advisor = Some(advisor);
        profile.project_files = project.into_iter().map(|(file, _)| file).collect();
    }
    Ok(())
}

/// Where a repository checks in instructions for its agents, under each directory from a
/// session's own to its checkout's root.
pub(crate) const PROJECT_INSTRUCTIONS: [&[&str]; 3] =
    [&["CLAUDE.md"], &[".claude", "CLAUDE.md"], &["AGENTS.md"]];

/// For each profile with a memory control, whether each directory its main sessions since
/// `since` ran in holds a project instruction file now, for `vibes`' memory card.
pub fn discover_instructions(
    profiles: &mut [Profile],
    requests: &[Request],
    since: Option<crate::model::Millis>,
) -> Result<(), ScanError> {
    for profile in profiles.iter_mut() {
        let Some(memory) = &mut profile.memory else {
            continue;
        };
        let mine = requests.iter().filter(|r| {
            r.agent == Agent::Main
                && r.profiles.contains(&profile.id)
                && since.is_none_or(|since| r.time >= since)
        });
        for cwd in directories(mine) {
            let found = match existing_directory(cwd)? {
                true => Some(project_instructions(cwd, &profile.root)?),
                false => None,
            };
            memory.instructed.insert(cwd.into(), found);
        }
    }
    Ok(())
}

/// Whether a project instruction file sits between `cwd` and the root of the Git checkout
/// that holds it, outside `root`, the profile's own directory, where the user's own
/// instructions live. A directory in no checkout has none to check in.
fn project_instructions(cwd: &str, root: &str) -> Result<bool, ScanError> {
    // A symlinked directory sits in the checkout its target does, not its link's.
    let cwd = realpath(cwd).map_err(|_| error("cannot resolve working directory", cwd, 0))?;
    let paths = project_directories(&cwd, &[".git".into()])?;
    let top = paths.last().expect("cwd is included");
    if git_dir(top)?.is_none() {
        return Ok(false);
    }
    for path in &paths {
        for parts in PROJECT_INSTRUCTIONS {
            let file = join(&[&[path.as_str()], parts].concat());
            if std::path::Path::new(&file).starts_with(root) {
                continue;
            }
            match fs::metadata(&file) {
                Ok(meta) if meta.is_file() => return Ok(true),
                Ok(_) => {}
                Err(e) if absent(e.kind()) => {}
                Err(_) => return Err(error("cannot inspect instruction file", &file, 0)),
            }
        }
    }
    Ok(false)
}

/// Resolve current project/local controls at recorded directories, preserving every owner.
pub fn discover_claude_controls(
    options: &DiscoveryOptions,
    profiles: &mut [Profile],
    requests: &[Request],
) -> Result<ProjectProviders, ScanError> {
    let mut providers = ProjectProviders::default();
    let env = &options.env;
    let empty = Env::default();
    let default_root = join(&[&options.home, ".claude"]);
    let configured = env.get("CLAUDE_CONFIG_DIR").unwrap_or(&default_root);
    let active = realpath(&resolve(configured)).unwrap_or_default();
    let managed_file = options.managed_settings_file.as_str();
    for profile in profiles
        .iter_mut()
        .filter(|p| p.harness == Harness::Claude && p.t3.is_none())
    {
        profile.background_requests.clear();
        let user = options.settings(&profile.settings_file, Harness::Claude)?;
        let policy = Policy::read(options, &profile.root)?;
        let managed_file = policy.source(managed_file);
        let managed = &policy.managed;
        let local_env = if active == profile.root { env } else { &empty };
        let mut outranking: Vec<String> = vec![];
        if !managed.is_empty() {
            outranking.push(managed_file.into());
        }
        let mut speed_directories = IndexMap::default();
        let mut idle_directories = IndexMap::default();
        // Existing directories whose settings the idle controls read.
        let mut read: Vec<&str> = vec![];
        let relevant: Vec<&Request> = requests
            .iter()
            .filter(|r| r.agent == Agent::Main && r.profiles.contains(&profile.id))
            .collect();
        if relevant
            .iter()
            .any(|r| r.cwd.as_deref().is_none_or(str::is_empty))
            && let Some(idle) = &mut profile.idle
        {
            idle.resolved = false;
            idle.reason = "recorded working directory is absent; current project/local ownership cannot be resolved".into();
        }
        let mut unknown = profile.background.clone();
        unresolved_background(
            &mut unknown,
            "working directory absent",
            "recorded working directory is absent; current project/local ownership and launch selection are unresolved",
        );
        profile
            .background_directories
            .insert(String::new(), unknown);
        for cwd in directories(relevant.into_iter()) {
            let mut unresolved = |profile: &mut Profile, label: &str, reasons: [&str; 3]| {
                let mut controls = profile.background.clone();
                unresolved_background(&mut controls, label, reasons[0]);
                profile.background_directories.insert(cwd.into(), controls);
                if let Some(mut speed) = profile.speed.clone() {
                    speed.resolved = false;
                    speed.value = None;
                    speed.reason = reasons[1].into();
                    speed_directories.insert(cwd.into(), speed);
                }
                if let Some(mut idle) = profile.idle.clone() {
                    idle.resolved = false;
                    idle.reason = reasons[2].into();
                    idle_directories.insert(cwd.into(), idle);
                }
            };
            if !existing_directory(cwd)? {
                unresolved(
                    profile,
                    "working directory missing",
                    [
                        "recorded working directory is missing or not absolute; current project/local ownership and launch selection are unresolved",
                        "recorded working directory no longer exists; current ownership unresolved",
                        "recorded working directory no longer exists; current project/local ownership is unresolved",
                    ],
                );
                continue;
            }
            let [
                (project_file, project),
                (legacy_file, legacy),
                (local_file, local),
            ] = match claude_project_settings(cwd, options, &mut profile.unreadable_project_files)?
            {
                Ok(read) => read,
                Err(broken) => {
                    let why = unreadable_project(&broken);
                    unresolved(profile, "project settings unreadable", [&why; 3]);
                    // Its TTLs and window are unknown, which the TTL pass records.
                    if let Some(idle) = idle_directories.get_mut(cwd) {
                        idle.ttl = None;
                        idle.compaction = None;
                    }
                    continue;
                }
            };
            let project_plugins = profile
                .claude_project_plugins
                .entry(cwd.to_string())
                .or_default();
            for config in [&project, &legacy, &local] {
                project_plugins.extend(plugin_names(config));
            }
            if options.defaults {
                for file in [&project_file, &legacy_file, &local_file] {
                    if let Ok(config) = settings(file, Harness::Claude) {
                        project_plugins.extend(plugin_names(&config));
                    }
                }
            }
            for file in [&project_file, &legacy_file, &local_file] {
                options.pretend_project_on(profile, file)?;
            }
            options.pretend_mcp_on(profile, cwd)?;
            for (file, config) in [
                (&project_file, &project),
                (&legacy_file, &legacy),
                (&local_file, &local),
            ] {
                // A session in the home directory reads the user's own file as its project's.
                // Under --defaults a project file sets no switch.
                if !config.is_empty()
                    && !options.defaults
                    && !same_file(file, &profile.settings_file)
                    && !outranking.contains(file)
                {
                    outranking.push(file.clone());
                }
            }
            let scopes = [
                SettingsScope {
                    config: &user,
                    file: &profile.settings_file,
                },
                SettingsScope {
                    config: &project,
                    file: &project_file,
                },
                SettingsScope {
                    config: &legacy,
                    file: &legacy_file,
                },
                SettingsScope {
                    config: &local,
                    file: &local_file,
                },
                SettingsScope {
                    config: managed,
                    file: managed_file,
                },
            ];
            let mut speed = speed_controls(Harness::Claude, &scopes, local_env)?;
            policy.speed(&mut speed);
            let mut idle = idle_controls(&scopes, local_env)?;
            policy.idle(&mut idle);
            let mut background = claude_background(&scopes, local_env)?;
            policy.background(&mut background);
            let settings_env = scoped_environment(&scopes, &empty);
            let launch_conflict = claude_background_env().any(|key| {
                settings_env
                    .values
                    .get(key)
                    .zip(local_env.get(key))
                    .is_some_and(|(setting, inherited)| js_string(Some(setting)) != *inherited)
            });
            let mut conflicted = None;
            for request in requests.iter().filter(|r| {
                launch_conflict
                    && r.agent == Agent::Main
                    && r.profiles.contains(&profile.id)
                    && r.cwd.as_deref() == Some(cwd)
                    && r.client.as_deref() != Some("cli")
            }) {
                let controls = conflicted.get_or_insert_with(|| {
                    let mut controls = background.clone();
                    unresolved_background(
                        &mut controls,
                        "launch environment conflict",
                        "settings env and inherited environment conflict; the recorded client does not establish terminal versus hosted launch precedence",
                    );
                    std::sync::Arc::<[BackgroundControl]>::from(controls)
                });
                profile
                    .background_requests
                    .insert(request.id.clone(), controls.clone());
            }
            let config = merged(&[&user, &project, &legacy, &local, managed]);
            read.push(cwd);
            let (ttl, provider) = ttl_controls(&TtlSources {
                policy: Some(&policy),
                config: &config,
                env: local_env,
                file: &profile.settings_file,
                managed,
                managed_file,
                scopes: Some(&scopes),
                billing: profile.billing,
            });
            providers
                .entry(profile.id.clone())
                .or_default()
                .insert(cwd.to_string(), ProjectProvider::Resolved(provider));
            idle.ttl = Some(ttl);
            let mut compaction = compaction_controls(&CompactionSources {
                harness: Harness::Claude,
                user: &user,
                managed,
                env: local_env,
                file: &profile.settings_file,
                managed_file,
                scopes: Some(&scopes),
            })?;
            policy.compaction(&mut compaction);
            idle.compaction = Some(compaction);
            profile
                .background_directories
                .insert(cwd.to_string(), background);
            speed_directories.insert(cwd.to_string(), speed);
            idle_directories.insert(cwd.to_string(), idle);
        }
        profile.speed_directories = Some(speed_directories);
        profile.idle_directories = Some(idle_directories);
        unanswer_mixed_defaults(profile);
        // The main-agent directories keep the TTLs idle compaction read, so both see one
        // observation of each file.
        let known = read
            .into_iter()
            .filter_map(|cwd| {
                let idle = profile.idle_directories.as_ref()?.get(cwd)?;
                Some((cwd.to_string(), idle.ttl.clone()?))
            })
            .collect();
        profile.ttl_directories = directory_ttls(
            options,
            &policy,
            profile,
            Some(local_env),
            requests,
            &mut providers,
            known,
        )?;
        profile.outranking_files = outranking;
        // /cd reapplies the new env over the old one; removed keys can survive it.
        let mut session_cwds = crate::collections::HashMap::default();
        // Every request whose session changed directory shares its directory's unresolved list.
        let mut carried: crate::collections::HashMap<&str, std::sync::Arc<[BackgroundControl]>> =
            crate::collections::HashMap::default();
        for request in requests
            .iter()
            .filter(|r| r.agent == Agent::Main && r.profiles.contains(&profile.id))
        {
            let (previous, changed) = session_cwds
                .entry(&request.session)
                .or_insert((request.cwd.as_deref(), false));
            *changed |= *previous != request.cwd.as_deref();
            *previous = request.cwd.as_deref();
            let cwd = request.cwd.as_deref().unwrap_or_default();
            if *changed && let Some(controls) = profile.background_directories.get(cwd) {
                let controls = carried.entry(cwd).or_insert_with(|| {
                    let mut controls = controls.clone();
                    unresolved_background(
                        &mut controls,
                        "working directory changed",
                        "session working directory changed; /cd environment carry-over and launch selection are not recorded",
                    );
                    controls.into()
                });
                profile
                    .background_requests
                    .insert(request.id.clone(), controls.clone());
            }
        }
    }
    pretend_t3_projects_on(options, profiles, requests, Harness::Claude)?;
    // A T3 instance that inherits its window reads it from the same project/local files,
    // under the instance's own environment; its other controls stay T3's.
    for profile in profiles.iter_mut().filter(|p| p.harness == Harness::Claude) {
        let Some(t3) = &profile.t3 else {
            continue;
        };
        let env = t3.env.clone();
        let inherited = t3.inherited_window;
        let t3_file = std::path::Path::new(&t3.state)
            .join("settings.json")
            .display()
            .to_string();
        let (instance, environment) = (t3.instance.clone(), t3.environment.clone());
        let policy = Policy::read(options, &profile.root)?;
        let ttls = directory_ttls(
            options,
            &policy,
            profile,
            env.as_ref(),
            requests,
            &mut providers,
            IndexMap::default(),
        )?;
        let Some(env) = &env else { continue };
        profile.ttl_directories = ttls.clone();
        if !inherited {
            continue;
        }
        let user = options.settings(&profile.settings_file, Harness::Claude)?;
        let managed_file = policy.source(managed_file);
        let managed = &policy.managed;
        let user_scope = SettingsScope {
            config: &user,
            file: &profile.settings_file,
        };
        let managed_scope = SettingsScope {
            config: managed,
            file: managed_file,
        };
        // T3 reads only the window and TTLs from a directory's control.
        let mut base = IdleControl {
            ttl: Some(profile.ttl.clone()),
            ..idle_controls(&[user_scope, managed_scope], env)?
        };
        policy.idle(&mut base);
        let mut directories_controls = IndexMap::default();
        // As for a native profile, a missing or unrecorded directory keeps the home's window.
        for cwd in directories(
            requests
                .iter()
                .filter(|r| r.agent == Agent::Main && r.profiles.contains(&profile.id)),
        ) {
            if !existing_directory(cwd)? {
                continue;
            }
            let [
                (project_file, project),
                (legacy_file, legacy),
                (local_file, local),
            ] = match claude_project_settings(cwd, options, &mut profile.unreadable_project_files)?
            {
                Ok(read) => read,
                Err(broken) => {
                    directories_controls.insert(
                        cwd.to_string(),
                        IdleControl {
                            resolved: false,
                            reason: unreadable_project(&broken),
                            ttl: Some(unknown_ttls(&broken)),
                            compaction: None,
                            ..base.clone()
                        },
                    );
                    continue;
                }
            };
            let scopes = [
                user_scope,
                SettingsScope {
                    config: &project,
                    file: &project_file,
                },
                SettingsScope {
                    config: &legacy,
                    file: &legacy_file,
                },
                SettingsScope {
                    config: &local,
                    file: &local_file,
                },
                managed_scope,
            ];
            let mut compaction = compaction_controls(&CompactionSources {
                harness: Harness::Claude,
                user: &user,
                managed,
                env,
                file: &profile.settings_file,
                managed_file,
                scopes: Some(&scopes),
            })?;
            policy.compaction(&mut compaction);
            crate::controls::t3_percent(&mut compaction, &environment, &t3_file, &instance, false);
            directories_controls.insert(
                cwd.to_string(),
                IdleControl {
                    compaction: Some(compaction),
                    ttl: ttls.get(cwd).cloned().or_else(|| base.ttl.clone()),
                    ..base.clone()
                },
            );
        }
        profile.idle_directories = Some(directories_controls);
    }
    Ok(providers)
}

/// Whether a profile or project file can change speed, model or gates.
fn sets_codex_speed(config: &Map<String, Value>) -> bool {
    new_thread(config).contains_key("model")
        || ["model", "model_provider", "service_tier", "features"]
            .iter()
            .any(|key| config.contains_key(*key))
}

/// Codex's project root markers from its system and user settings, `.git` by default.
pub(crate) fn codex_markers(
    scopes: &[SettingsScope],
    file: &str,
) -> Result<Vec<String>, ScanError> {
    match highest(scopes, "project_root_markers").map(|(v, _)| v) {
        None => Ok(vec![".git".into()]),
        Some(Value::Array(values)) if values.iter().all(Value::is_string) => Ok(values
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect()),
        Some(_) => Err(error("invalid project_root_markers", file, 1)),
    }
}

/// A directory's current Codex trust level: the exact directory's, then its project root's.
/// Trust is never inferred from the fact that requests exist.
pub(crate) fn codex_trust<'a>(
    scopes: &[SettingsScope<'a>],
    cwd: &str,
    root: &str,
) -> Option<&'a str> {
    [cwd, root].into_iter().find_map(|path| {
        scopes.iter().rev().find_map(|scope| {
            members(scope.config.get("projects"))
                .get(path)
                .and_then(|p| p.get("trust_level"))
                .and_then(Value::as_str)
        })
    })
}

/// Resolve Codex project controls without inferring trust or a selected launch profile.
pub fn discover_codex_controls(
    options: &DiscoveryOptions,
    profiles: &mut [Profile],
    requests: &[Request],
) -> Result<(), ScanError> {
    for profile in profiles
        .iter_mut()
        .filter(|p| p.harness == Harness::Codex && p.t3.is_none())
    {
        pretend_named_profiles_on(options, profile)?;
        let settings_file = profile.settings_file.clone();
        let user = options.settings(&profile.settings_file, Harness::Codex)?;
        let system = options.settings(&options.codex_system_config_file, Harness::Codex)?;
        let base_scopes = [
            SettingsScope {
                config: &system,
                file: &options.codex_system_config_file,
            },
            SettingsScope {
                config: &user,
                file: &settings_file,
            },
        ];
        let mut base = codex_background(&base_scopes)?;
        let legacy_selection =
            user.contains_key("profile") || !members(user.get("profiles")).is_empty();
        if legacy_selection {
            unresolved_background(
                &mut base,
                "legacy profile configuration",
                "legacy profile configuration exists; current Codex removed it in 0.134.0, but installed version and launch selection are unresolved",
            );
        }
        let selected = codex_selected(options, profile, &user)?;
        let memory_profiles = selected.memory;
        let selected_memory = selected.memory_reason;
        let marker_selection = legacy_selection || selected.markers;
        // Files that can replace the system and user instruction budget for some runs.
        let mut budget_overrides: Vec<String> = members(user.get("profiles"))
            .iter()
            .filter(|(_, p)| members(Some(p)).contains_key(AGENTS_BUDGET))
            .map(|(name, _)| format!("{}:profiles.{name}", profile.settings_file))
            .collect();
        let mut outranking: Vec<String> = vec![];
        // Other files that set the turn-end compaction threshold, which a --profile selection
        // or a project could apply.
        let mut turn_end_files: Vec<String> = members(user.get("profiles"))
            .iter()
            .filter(|(_, p)| members(Some(p)).contains_key(TURN_END_KEY))
            .map(|(name, _)| format!("{}:profiles.{name}", profile.settings_file))
            .collect();
        for name in named_profile_files(options, &profile.root)? {
            let file = join(&[&profile.root, &name]);
            let config = options.settings(&file, Harness::Codex)?;
            if !config.is_empty() {
                outranking.push(file.clone());
            }
            if config.contains_key(TURN_END_KEY) {
                turn_end_files.push(file.clone());
            }
            if config.contains_key(AGENTS_BUDGET) {
                budget_overrides.push(file.clone());
            }
            if members(config.get("tui")).contains_key("auto_recap") {
                // Validate only the allowlisted control; profile selection is not in history.
                codex_background(&[SettingsScope {
                    config: &config,
                    file: &file,
                }])?;
                unresolved_background(
                    &mut base,
                    "named config profiles",
                    "named config profiles can override automatic recaps; --profile and CLI/session selection are not recorded",
                );
                base[0].owner = SettingOwner::new(Site::Composite {
                    first: Box::new(std::mem::take(&mut base[0].owner)),
                    other: Box::new(SettingOwner::key(&file, "tui.auto_recap")),
                    join: "; ",
                    suffix: " (--profile selection unresolved)",
                });
            }
        }
        // Named profiles can set memories too, and which one launched is not recorded.
        if let Some(memory) = &mut profile.memory {
            memory.unresolved = selected_memory.map(String::from);
            memory.overrides = memory_profiles.clone();
        }
        profile.background = base.clone();
        let mut unknown = base.clone();
        unresolved_background(
            &mut unknown,
            "working directory absent",
            "recorded working directory is absent; current project trust, ownership and launch selection are unresolved",
        );
        profile
            .background_directories
            .insert(String::new(), unknown);
        let markers = codex_markers(&base_scopes, &profile.settings_file)?;
        let mine: Vec<&Request> = requests
            .iter()
            .filter(|r| r.profiles.contains(&profile.id))
            .collect();
        let cwds = directories(mine.iter().copied());
        for cwd in cwds {
            if !existing_directory(cwd)? {
                let mut controls = base.clone();
                unresolved_background(
                    &mut controls,
                    "working directory missing",
                    "recorded working directory is missing or not absolute; current project trust and ownership are unresolved",
                );
                profile.background_directories.insert(cwd.into(), controls);
                continue;
            }
            let paths = project_directories(cwd, &markers)?;
            let root = paths.last().expect("cwd is included");
            let trust = codex_trust(&base_scopes, cwd, root);
            let mut layers = Vec::new();
            let mut broken = vec![];
            for path in &paths {
                if trust == Some("untrusted") {
                    continue;
                }
                let file = join(&[path, ".codex", "config.toml"]);
                let Some(config) = options.project_settings(
                    &file,
                    Harness::Codex,
                    &mut profile.unreadable_project_files,
                ) else {
                    // It may set anything a layer can, which no run records.
                    for files in [&mut budget_overrides, &mut turn_end_files] {
                        if !files.contains(&file) {
                            files.push(file.clone());
                        }
                    }
                    broken.push(file);
                    continue;
                };
                options.pretend_project_on(profile, &file)?;
                let overrides = sets_codex_speed(&config);
                let known = profile
                    .speed_directories
                    .as_ref()
                    .is_some_and(|d| d.contains_key(cwd));
                if overrides && !known {
                    let speed = profile
                        .speed
                        .clone()
                        .expect("every discovered profile has a speed control");
                    profile.speed_directories.get_or_insert_default().insert(cwd.into(), SpeedControl {
                        value: None, resolved: false, owner: SettingOwner::file(file.clone()),
                        reason: "current project overrides exist; trust, profile and CLI/session selection are not established".into(),
                        ..speed
                    });
                }
                if config.contains_key(AGENTS_BUDGET)
                    && file != profile.settings_file
                    && !budget_overrides.contains(&file)
                {
                    budget_overrides.push(file.clone());
                }
                if config.contains_key(TURN_END_KEY)
                    && !same_file(&file, &profile.settings_file)
                    && !turn_end_files.contains(&file)
                {
                    turn_end_files.push(file.clone());
                }
                // A layer Codex may read, unless it is the user's own file again. Under
                // --defaults one holds only server declarations, which set no switch.
                if !config.is_empty()
                    && !options.defaults
                    && !same_file(&file, &profile.settings_file)
                    && !outranking.contains(&file)
                {
                    outranking.push(file.clone());
                }
                layers.push((file, config));
            }
            // A named profile's project_root_markers or projects can trust or root a
            // project differently, so any project config up to the home may apply.
            if marker_selection {
                let keep = |config: &Map<String, Value>| !config.is_empty();
                for file in ancestor_codex_configs(
                    options,
                    cwd,
                    &profile.settings_file,
                    &options.home,
                    keep,
                    &mut profile.unreadable_project_files,
                )? {
                    if same_file(&file, &profile.settings_file) {
                        continue;
                    }
                    let config = options.project_settings(
                        &file,
                        Harness::Codex,
                        &mut profile.unreadable_project_files,
                    );
                    if config
                        .as_ref()
                        .is_none_or(|config| config.contains_key(TURN_END_KEY))
                        && !turn_end_files.contains(&file)
                    {
                        turn_end_files.push(file.clone());
                    }
                    // One that can't be read would hold back every switch in the profile.
                    if config.is_some() && !outranking.contains(&file) {
                        outranking.push(file);
                    }
                }
            }
            let mut scopes = base_scopes.to_vec();
            if trust != Some("untrusted") {
                scopes.extend(
                    layers
                        .iter()
                        .rev()
                        .map(|(file, config)| SettingsScope { config, file }),
                );
            }
            let has_override = trust != Some("untrusted")
                && layers
                    .iter()
                    .any(|(_, c)| members(c.get("tui")).contains_key("auto_recap"));
            let mut controls = if has_override {
                codex_background(&scopes)?
            } else {
                base.clone()
            };
            if has_override && trust != Some("trusted") {
                unresolved_background(
                    &mut controls,
                    "project trust unknown",
                    "project automatic recap overrides exist, but current project trust is unknown; historical trust and CLI/session selection are not recorded",
                );
            }
            if marker_selection {
                unresolved_background(
                    &mut controls,
                    if legacy_selection {
                        "legacy profile configuration"
                    } else {
                        "named profiles change root or trust"
                    },
                    if legacy_selection {
                        "legacy profile configuration exists; installed version and launch selection are unresolved"
                    } else {
                        "named profiles can change project root or trust discovery; --profile and CLI/session selection are not recorded"
                    },
                );
            }
            if trust == Some("untrusted") {
                for c in &mut controls {
                    c.reason +=
                        "; current project is untrusted, so project config layers are ignored";
                }
            }
            if !broken.is_empty() {
                let why = unreadable_project(&broken);
                unresolved_background(&mut controls, "project settings unreadable", &why);
                let speed = profile
                    .speed
                    .clone()
                    .expect("every discovered profile has a speed control");
                profile.speed_directories.get_or_insert_default().insert(
                    cwd.into(),
                    SpeedControl {
                        value: None,
                        resolved: false,
                        owner: SettingOwner::new(Site::Unresolved(broken.join(", "))),
                        reason: why,
                        ..speed
                    },
                );
            }
            profile.background_directories.insert(cwd.into(), controls);
        }
        if let Some(control) = &mut profile.turn_end {
            control.unresolved = (!turn_end_files.is_empty()).then(|| {
                format!(
                    "{} can set {TURN_END_KEY} for some runs, and which applied is not recorded",
                    turn_end_files.join(", ")
                )
            });
        }
        profile.outranking_files = outranking;
        profile.instruction_budget_unresolved = (!budget_overrides.is_empty()).then(|| {
            format!(
                "{} can set {AGENTS_BUDGET} for some runs, which the transcripts do not record",
                budget_overrides.join(", ")
            )
        });
    }
    pretend_t3_projects_on(options, profiles, requests, Harness::Codex)
}

/// What a Codex home's named profiles could change, since which one launched is not recorded.
struct Selected {
    /// Files that set memories, which a --profile selection could apply.
    memory: Vec<String>,
    /// Why memories are unresolved when one does.
    memory_reason: Option<&'static str>,
    /// Named profiles and whether they set the model or its effort. Even selecting
    /// a profile without either setting bypasses the new-thread table.
    effort: Vec<(String, bool)>,
    /// Whether one sets the project root markers or trusted projects.
    markers: bool,
}

fn codex_selected(
    options: &DiscoveryOptions,
    profile: &Profile,
    user: &Map<String, Value>,
) -> Result<Selected, ScanError> {
    let named = members(user.get("profiles"));
    let mut memory: Vec<String> = named
        .values()
        .any(|p| sets_codex_memory(members(Some(p))))
        .then(|| profile.settings_file.clone())
        .into_iter()
        .collect();
    let mut effort: Vec<_> = named
        .iter()
        .map(|(name, p)| {
            (
                format!("{}:profiles.{name}", profile.settings_file),
                sets_codex_effort(members(Some(p))),
            )
        })
        .collect();
    let mut markers = false;
    for name in named_profile_files(options, &profile.root)? {
        let file = join(&[&profile.root, &name]);
        let config = options.settings(&file, Harness::Codex)?;
        if sets_codex_memory(&config) {
            memory.push(file.clone());
        }
        effort.push((file, sets_codex_effort(&config)));
        markers |= config.contains_key("project_root_markers") || config.contains_key("projects");
    }
    Ok(Selected {
        memory_reason: (!memory.is_empty()).then_some(
            "a named config profile sets memories, and --profile selection is not recorded",
        ),
        memory,
        effort,
        markers,
    })
}

/// Resolve each native Codex profile's memory and main-session default at its latest
/// main-session request's directory, from the layers Codex trusts there; without an existing
/// one, the user and system files decide. It runs once T3 has attributed requests, so a T3
/// thread that shares the profile's history never decides them, nor does a request whose
/// owner T3 can't settle.
pub fn discover_latest_codex_controls(
    options: &DiscoveryOptions,
    profiles: &mut [Profile],
    requests: &[Request],
) -> Result<(), ScanError> {
    let t3 = t3_instances(profiles);
    for profile in profiles
        .iter_mut()
        .filter(|p| p.harness == Harness::Codex && p.t3.is_none())
    {
        let Latest {
            directory, model, ..
        } = latest_settled(requests, profile, &t3)?;
        let user = options.settings(&profile.settings_file, Harness::Codex)?;
        let system = options.settings(&options.codex_system_config_file, Harness::Codex)?;
        let base_scopes = [
            SettingsScope {
                config: &system,
                file: &options.codex_system_config_file,
            },
            SettingsScope {
                config: &user,
                file: &profile.settings_file,
            },
        ];
        let selected = codex_selected(options, profile, &user)?;
        let marker_selection = selected.markers
            || user.contains_key("profile")
            || !members(user.get("profiles")).is_empty();
        let catalog = codex_catalog(&profile.root);
        let mut effort_files = Vec::new();
        let mut layers = Vec::new();
        let mut trusted = base_scopes.to_vec();
        let mut broken_why = None;
        if let Some(cwd) = directory {
            let markers = codex_markers(&base_scopes, &profile.settings_file)?;
            let paths = project_directories(cwd, &markers)?;
            let root = paths.last().expect("cwd is included");
            let trust = codex_trust(&base_scopes, cwd, root);
            let mut broken = vec![];
            for path in &paths {
                if trust == Some("untrusted") {
                    continue;
                }
                let file = join(&[path, ".codex", "config.toml"]);
                match options.project_settings(
                    &file,
                    Harness::Codex,
                    &mut profile.unreadable_project_files,
                ) {
                    Some(config) => layers.push((file, config)),
                    None => broken.push(file),
                }
            }
            // Codex reads a project's config only once the project is trusted.
            if trust == Some("trusted") {
                trusted.extend(
                    layers
                        .iter()
                        .rev()
                        .map(|(file, config)| SettingsScope { config, file }),
                );
            }
            let untrusted: Vec<String> = layers
                .iter()
                .filter(|(_, config)| trust.is_none() && sets_codex_memory(config))
                .map(|(file, _)| file.clone())
                .collect();
            broken_why = (!broken.is_empty()).then(|| unreadable_project(&broken));
            effort_files.extend(
                layers
                    .iter()
                    .filter(|(_, config)| trust.is_none() && sets_codex_effort(config))
                    .map(|(file, _)| file.clone()),
            );
            // A named profile's project_root_markers or projects can change which
            // project layers apply, as for memories.
            if marker_selection {
                for file in ancestor_codex_configs(
                    options,
                    cwd,
                    &profile.settings_file,
                    &options.home,
                    sets_codex_effort,
                    &mut profile.unreadable_project_files,
                )? {
                    if !effort_files.iter().any(|f| same_file(f, &file)) {
                        effort_files.push(file);
                    }
                }
            }
            let untrusted_layer = !untrusted.is_empty();
            // A named profile's project_root_markers or projects can change which
            // project layers apply, which matters only where one sets memories.
            let moved = if marker_selection {
                ancestors_setting_codex_memory(
                    options,
                    cwd,
                    &profile.settings_file,
                    &options.home,
                    &mut profile.unreadable_project_files,
                )?
            } else {
                vec![]
            };
            let moved_layer = !moved.is_empty();
            let mut overrides = selected.memory.clone();
            // The walk names files by resolved path, the project layers by the
            // recorded one, so compare them resolved.
            let same = |a: &str, b: &str| {
                a == b || realpath(a).is_ok_and(|a| realpath(b).is_ok_and(|b| a == b))
            };
            for file in untrusted.into_iter().chain(moved).chain(broken) {
                if !overrides.iter().any(|o| same(o, &file)) {
                    overrides.push(file);
                }
            }
            let reasons: Vec<&str> = [
                untrusted_layer.then_some(
                    "a project .codex/config.toml sets memories, but the project's trust is not recorded",
                ),
                moved_layer.then_some(
                    "a .codex/config.toml above the latest session's directory sets memories, and a named config profile that can change which project config applies may have been selected",
                ),
                selected.memory_reason,
                broken_why.as_deref(),
            ]
            .into_iter()
            .flatten()
            .collect();
            profile.memory = Some(MemoryControl {
                directory: Some(cwd.into()),
                unresolved: (!reasons.is_empty()).then(|| reasons.join("; ")),
                overrides,
                stored: codex_memory_stored(&profile.root),
                ..codex_memory(&trusted, &profile.settings_file)?
            });
        }
        profile.plan_effort = plan_effort(&trusted)?;
        let mut effort = codex_effort(&trusted, &profile.settings_file, catalog.as_ref(), model)?;
        if broken_why.is_some() {
            effort.unresolved = broken_why;
        }
        let has_new_thread = trusted
            .iter()
            .any(|s| sets_model_or_effort(new_thread(s.config)));
        note_unsettled_model(&mut effort, profile, requests);
        effort_files.extend(
            selected
                .effort
                .into_iter()
                .filter_map(|(file, sets)| (sets || has_new_thread).then_some(file)),
        );
        if !effort_files.is_empty() && effort.unresolved.is_none() {
            effort.unresolved = Some(format!(
                "{} can change the model or model_reasoning_effort for some runs, and which applied is not recorded",
                effort_files.join(", ")
            ));
        }
        profile.effort = Some(effort);
    }
    Ok(())
}

/// Under `--defaults`, what a Codex home's named profile files turn off, which --defaults
/// shows on, for the servers a default user has: those the files it reads declare.
fn pretend_named_profiles_on(
    options: &DiscoveryOptions,
    profile: &mut Profile,
) -> Result<(), ScanError> {
    if !options.defaults {
        return Ok(());
    }
    for name in profile_file_names(&profile.root)? {
        let file = join(&[&profile.root, &name]);
        let config = settings(&file, Harness::Codex)?;
        let mut found = switched_off(Harness::Codex, &config);
        found.extend(allowlists(&config));
        found.retain(|k| k.path[0] != "mcp_servers" || profile.mcp_servers.contains(&k.path[1]));
        DiscoveryOptions::pretend_switches_on(profile, &file, found);
    }
    Ok(())
}

/// Under `--defaults`, what the project files at each directory a T3 instance's requests
/// ran in turn off, as for a native profile: the CLI it launches reads them there. A Codex
/// project reads as untrusted by no file and rooted at `.git`, since the defaults hold no
/// trust or markers.
fn pretend_t3_projects_on(
    options: &DiscoveryOptions,
    profiles: &mut [Profile],
    requests: &[Request],
    harness: Harness,
) -> Result<(), ScanError> {
    if !options.defaults {
        return Ok(());
    }
    for profile in profiles
        .iter_mut()
        .filter(|p| p.harness == harness && p.t3.is_some())
    {
        if harness == Harness::Codex {
            pretend_named_profiles_on(options, profile)?;
        }
        let mine = requests.iter().filter(|r| r.profiles.contains(&profile.id));
        let cwds: Vec<String> = directories(mine).into_iter().map(String::from).collect();
        for cwd in cwds {
            if !existing_directory(&cwd)? {
                continue;
            }
            let files = match harness {
                Harness::Claude => claude_project_files(&cwd, options)?.to_vec(),
                Harness::Codex => project_directories(&cwd, &[".git".into()])?
                    .iter()
                    .map(|path| join(&[path, ".codex", "config.toml"]))
                    .collect(),
                Harness::OpenCode | Harness::Antigravity => {
                    unreachable!("only Claude and Codex use discovery's profile switches")
                }
            };
            for file in &files {
                options.pretend_project_on(profile, file)?;
            }
            options.pretend_mcp_on(profile, &cwd)?;
        }
    }
    Ok(())
}

/// Plan mode is a separate configured value, even when T3 selects the main effort.
fn plan_effort(scopes: &[SettingsScope]) -> Result<Option<crate::model::Owned>, ScanError> {
    let key = "plan_mode_reasoning_effort";
    let Some((value, file)) = highest(scopes, key) else {
        return Ok(None);
    };
    Ok(Some(crate::model::Owned {
        value: label(value)
            .ok_or_else(|| crate::controls::invalid(format!("invalid {key}"), file))?,
        owner: SettingOwner::key(file, key),
    }))
}

/// Whether a Codex config sets the model or its reasoning effort.
fn sets_codex_effort(config: &Map<String, Value>) -> bool {
    sets_model_or_effort(config) || sets_model_or_effort(new_thread(config))
}

fn sets_model_or_effort(config: &Map<String, Value>) -> bool {
    config.contains_key("model") || config.contains_key("model_reasoning_effort")
}

/// Whether a Codex config sets whether memories are on, used or generated.
fn sets_codex_memory(config: &Map<String, Value>) -> bool {
    let memories = members(config.get("memories"));
    members(config.get("features")).contains_key("memories")
        || memories.contains_key("use_memories")
        || memories.contains_key("generate_memories")
}

/// Whether a Codex home holds a memory store, which Codex writes only once it has
/// generated memories.
fn codex_memory_stored(root: &str) -> bool {
    ["memories", "memories_v2"]
        .iter()
        .any(|name| std::path::Path::new(&join(&[root, name])).is_dir())
}

/// Every `.codex/config.toml` from `cwd` up to the user's home, or the filesystem root
/// outside it, other than the user's own, that sets memories, whichever of them a
/// project root would include. A home's `.codex` is the user layer, and directories
/// above a home hold no one's project.
fn ancestors_setting_codex_memory(
    options: &DiscoveryOptions,
    cwd: &str,
    user: &str,
    home: &str,
    left_out: &mut Vec<String>,
) -> Result<Vec<String>, ScanError> {
    ancestor_codex_configs(options, cwd, user, home, sets_codex_memory, left_out)
}

/// Whether two paths name one file, as recorded or once resolved; a file that does not
/// exist yet, such as one an edit would create, resolves through its directory.
pub(crate) fn same_file(a: &str, b: &str) -> bool {
    let resolve = |path: &str| {
        realpath(path).ok().or_else(|| {
            let path = std::path::Path::new(path);
            let dir = path.parent().filter(|d| !d.as_os_str().is_empty())?;
            let dir = realpath(dir.to_str()?).ok()?;
            Some(join(&[&dir, path.file_name()?.to_str()?]))
        })
    };
    a == b || resolve(a).is_some_and(|a| resolve(b).is_some_and(|b| a == b))
}

/// Every `.codex/config.toml` from `cwd` up to the user's home, or the filesystem root
/// outside it, other than the user's own, whose settings `keep` accepts, or that can't be
/// read, so may set anything; `left_out` records each of those.
fn ancestor_codex_configs(
    options: &DiscoveryOptions,
    cwd: &str,
    user: &str,
    home: &str,
    keep: impl Fn(&Map<String, Value>) -> bool,
    left_out: &mut Vec<String>,
) -> Result<Vec<String>, ScanError> {
    // Walk and stop on normalized forms, such as resolved symlinks and Windows' `\\?\`
    // prefix: a symlinked cwd's physical parents are its ancestors, not the link's. A path
    // that no longer exists is walked as recorded.
    let normal = |path: &str| realpath(path).unwrap_or_else(|_| path.to_string());
    let home = normal(home);
    let cwd = normal(cwd);
    let mut files = vec![];
    let mut path = cwd.as_str();
    loop {
        let file = join(&[path, ".codex", "config.toml"]);
        if file != user
            && options
                .project_settings(&file, Harness::Codex, left_out)
                .is_none_or(|config| keep(&config))
        {
            files.push(file);
        }
        if path == home || dirname(path) == path {
            return Ok(files);
        }
        path = dirname(path);
    }
}

/// Whether a file name selects a named Codex profile, as in `--profile NAME`.
fn named_profile_file(name: &str) -> bool {
    name.strip_suffix(".config.toml").is_some_and(|stem| {
        !stem.is_empty()
            && stem
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    })
}

/// Named profile files in stable order, shared by control discovery; none under
/// `--defaults`, whose user selects no `--profile`.
pub(crate) fn named_profile_files(
    options: &DiscoveryOptions,
    root: &str,
) -> Result<Vec<String>, ScanError> {
    if options.defaults {
        return Ok(vec![]);
    }
    profile_file_names(root)
}

/// The named profile files in a Codex home, in stable order, whatever the run pretends.
fn profile_file_names(root: &str) -> Result<Vec<String>, ScanError> {
    let unreadable = || error("cannot read settings", root, 0);
    let mut names = Vec::new();
    for entry in fs::read_dir(root).map_err(|_| unreadable())? {
        let name = entry.map_err(|_| unreadable())?.file_name();
        if let Some(name) = name.to_str().filter(|n| named_profile_file(n)) {
            names.push(name.to_string());
        }
    }
    names.sort_unstable();
    Ok(names)
}

/// The Codex files that can override or block a profile's saved speed.
struct CodexSpeedSources<'a> {
    options: &'a DiscoveryOptions,
    scopes: &'a [SettingsScope<'a>],
    user: &'a Map<String, Value>,
    requirements: &'a Map<String, Value>,
    requirements_file: &'a str,
    canonical: &'a str,
    settings_file: &'a str,
}

/// Lower a saved Codex premium tier to what managed requirements and unobserved profiles allow.
fn codex_speed(speed: &mut SpeedControl, sources: &CodexSpeedSources) -> Result<(), ScanError> {
    let CodexSpeedSources {
        options,
        scopes,
        user,
        requirements,
        requirements_file,
        canonical,
        settings_file,
    } = *sources;
    let base_tier = highest(scopes, "service_tier").map(|(v, _)| v.clone());
    // `?? baseTier`: a null tier also falls back.
    let or_base =
        |tier: Option<&Value>| tier.filter(|t| !t.is_null()).cloned().or(base_tier.clone());
    let mut possible = vec![base_tier.clone()];
    for row in members(user.get("profiles")).values() {
        possible.push(or_base(members(Some(row)).get("service_tier")));
    }
    let features = members(requirements.get("features"));
    for key in ["fast_mode", "ultrafast_mode"] {
        let value = features.get(key);
        if value.is_some_and(|v| !v.is_boolean()) {
            return Err(error(
                "invalid required speed feature",
                requirements_file,
                1,
            ));
        }
        let current = speed.value.as_deref();
        let premium = if key == "fast_mode" {
            matches!(current, Some("fast" | "priority"))
        } else {
            current == Some("ultrafast")
        };
        if value == Some(&Value::Bool(false)) && premium {
            speed.value = Some("standard".into());
            speed.owner = SettingOwner::key(requirements_file, format!("features.{key}"));
            speed.reason = "premium tier blocked by managed requirements".into();
            speed.resolved = true;
        }
    }
    if user.contains_key("profile") || !members(user.get("profiles")).is_empty() {
        speed.value = None;
        speed.resolved = false;
        speed.reason = "legacy profile selector/tables exist; current Codex removed them in 0.134.0, installed version and selected profile are unresolved".into();
    }
    for name in named_profile_files(options, canonical)? {
        let file = join(&[canonical, &name]);
        let config = options.settings(&file, Harness::Codex)?;
        possible.push(or_base(config.get("service_tier")));
        if sets_codex_speed(&config)
            || scopes
                .iter()
                .any(|s| new_thread(s.config).contains_key("model"))
        {
            speed.value = None;
            speed.resolved = false;
            speed.reason = "named profile files can override speed/model/gates; --profile selection is unobserved".into();
            speed.owner = SettingOwner::new(Site::Unresolved(format!(
                "{settings_file}; {file} (--profile selection unresolved)"
            )));
        }
    }
    let disabled = |key: &str| features.get(key) == Some(&Value::Bool(false));
    let blocked = |tier: &Option<Value>| {
        (matches!(js_string(tier.as_ref()).as_str(), "fast" | "priority") && disabled("fast_mode"))
            || (tier.as_ref().and_then(Value::as_str) == Some("ultrafast")
                && disabled("ultrafast_mode"))
    };
    // An unobserved profile cannot bypass a hard policy block. A different,
    // allowed premium tier still keeps profile selection unresolved.
    if possible.iter().any(blocked)
        && possible.iter().all(|tier| {
            tier.is_none()
                || matches!(js_string(tier.as_ref()).as_str(), "standard" | "default")
                || blocked(tier)
        })
    {
        speed.value = Some("standard".into());
        speed.resolved = true;
        speed.owner = SettingOwner::key(requirements_file, "features");
        speed.reason = "all locally configured premium tiers are blocked by managed requirements, including profile alternatives".into();
    }
    Ok(())
}

/// The file identity that deduplicates hard links and aliases.
type FileKey = (u64, u64, String);

/// A file's identity and length, read together so a replacement cannot pair one file's length
/// with another's identity.
#[cfg(unix)]
fn file_key(info: &fs::Metadata, _canonical: &str) -> std::io::Result<(FileKey, u64)> {
    use std::os::unix::fs::MetadataExt;
    Ok(((info.dev(), info.ino(), String::new()), info.len()))
}

/// The volume serial number and file index Node's `stat` reports as `dev` and `ino` on Windows,
/// with the length from the same handle.
#[cfg(windows)]
fn file_key(info: &fs::Metadata, canonical: &str) -> std::io::Result<(FileKey, u64)> {
    let handle = winapi_util::Handle::from_path_any(canonical);
    Ok(
        match handle.and_then(|h| winapi_util::file::information(&h)) {
            Ok(file) => (
                (
                    file.volume_serial_number(),
                    file.file_index(),
                    String::new(),
                ),
                file.file_size(),
            ),
            // Moved or deleted since its metadata was read.
            Err(e) if e.kind() == ErrorKind::NotFound => return Err(e),
            // An unopenable file fails later at read time with a safe error.
            Err(_) => ((0, 0, canonical.to_string()), info.len()),
        },
    )
}

/// Without device and inode numbers, the canonical path is the identity.
#[cfg(not(any(unix, windows)))]
fn file_key(info: &fs::Metadata, canonical: &str) -> std::io::Result<(FileKey, u64)> {
    Ok(((0, 0, canonical.to_string()), info.len()))
}

/// Where a Codex home keeps the rollouts it archives, which it moves out of `sessions`.
const CODEX_ARCHIVE: &str = "archived_sessions";

/// The canonical directory at `path` that holds transcripts; None when it does not exist.
fn history_directory(path: &str) -> Result<Option<String>, ScanError> {
    match realpath(path) {
        Ok(history) => Ok(Some(history)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(error("cannot inspect transcript directory", path, 0)),
    }
}

/// A path under a history directory, as one look at it found it.
struct Found {
    canonical: String,
    info: fs::Metadata,
    key: FileKey,
    length: u64,
}

impl Found {
    fn at(path: &str, kind: Option<fs::FileType>) -> std::io::Result<Self> {
        // A known non-symlink type means the path is already canonical: its parent was.
        let canonical = match kind {
            Some(kind) if !kind.is_symlink() => path.to_string(),
            _ => realpath(path)?,
        };
        let info = fs::metadata(&canonical)?;
        let (key, length) = file_key(&info, &canonical)?;
        Ok(Self {
            canonical,
            info,
            key,
            length,
        })
    }

    /// The rollout listed at `path`, which its Codex home has since moved to `archive`.
    fn archived(path: &str, archive: &str) -> Option<Self> {
        let moved = join(&[archive, basename(path)]);
        Self::at(&moved, None).ok().filter(|f| f.info.is_file())
    }
}

#[cfg(test)]
type OnListed = Box<dyn FnMut(&str)>;

#[cfg(test)]
thread_local! {
    /// Called with each history directory once it is listed and before its entries are
    /// inspected, so a test can move a transcript between the two.
    pub(crate) static ON_LISTED: std::cell::RefCell<Option<OnListed>> =
        const { std::cell::RefCell::new(None) };
}

/// Snapshots in discovery order, and the directories each profile has already walked.
#[derive(Default)]
struct Walk {
    files: IndexMap<FileKey, Snapshot>,
    visited: HashSet<(FileKey, usize)>,
}

impl Walk {
    /// Record every `.jsonl` file under `history`, depth first in sorted order, without following a directory twice.
    /// A Codex rollout archived after its directory was listed is recorded where it moved.
    fn history(&mut self, history: &str, index: usize, profile: &Profile) -> Result<(), ScanError> {
        let archive =
            (profile.harness == Harness::Codex).then(|| join(&[&profile.root, CODEX_ARCHIVE]));
        let mut stack: Vec<(String, Option<fs::FileType>)> = vec![(history.to_string(), None)];
        while let Some((path, kind)) = stack.pop() {
            let fail = || error("cannot snapshot selected history", &path, 0);
            let transcript = path.ends_with(".jsonl");
            if kind.is_some_and(|k| !(k.is_symlink() || k.is_dir() || k.is_file() && transcript)) {
                continue;
            }
            let found = Found::at(&path, kind).or_else(|e| {
                let gone = transcript && e.kind() == ErrorKind::NotFound;
                let archive = archive.as_deref().filter(|_| gone);
                archive
                    .and_then(|archive| Found::archived(&path, archive))
                    .ok_or_else(fail)
            })?;
            let Found {
                canonical,
                info,
                key,
                length,
            } = found;
            if info.is_dir() {
                if !self.visited.insert((key, index)) {
                    continue;
                }
                let mut entries = Vec::new();
                for entry in fs::read_dir(&canonical).map_err(|_| fail())? {
                    let entry = entry.map_err(|_| fail())?;
                    let name = entry.file_name();
                    // Node names entries lossily; a non-UTF-8 name then fails to resolve.
                    // Where the listing has no types, an entry moved since has none either.
                    let kind = match name.to_str().map(|_| entry.file_type()) {
                        Some(Ok(kind)) => Some(kind),
                        Some(Err(e)) if e.kind() != ErrorKind::NotFound => return Err(fail()),
                        _ => None,
                    };
                    entries.push((name.to_string_lossy().into_owned(), kind));
                }
                // Names sort by UTF-16 code units.
                entries.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
                for (name, kind) in entries.into_iter().rev() {
                    stack.push((join(&[&canonical, &name]), kind));
                }
                #[cfg(test)]
                ON_LISTED.with_borrow_mut(|hook| {
                    if let Some(hook) = hook {
                        hook(&canonical);
                    }
                });
            } else if info.is_file() && transcript {
                let id = &profile.id;
                match self.files.get_mut(&key) {
                    Some(previous) => {
                        if !previous.profiles.contains(id) {
                            previous.profiles.push(id.clone());
                            previous.archives.extend(archive.clone());
                        }
                    }
                    None => {
                        let snapshot = Snapshot {
                            file: canonical,
                            harness: profile.harness,
                            profiles: vec![id.clone()],
                            archives: archive.iter().cloned().collect(),
                            bytes: length,
                            device: key.0,
                            inode: key.1,
                            times: crate::model::FileTimes::of(&info),
                            deferred_bytes: 0,
                            skipped_lines: 0,
                            unreadable: Default::default(),
                            lines: 0,
                        };
                        self.files.insert(key, snapshot);
                    }
                }
            }
        }
        Ok(())
    }
}

/// Add a candidate root; an explicit root keeps its origin, and explicit selection excludes the rest.
fn add_root(
    candidates: &mut IndexMap<String, RootStatus>,
    explicit: bool,
    harness: Harness,
    path: &str,
    origin: RootOrigin,
) {
    let absolute = resolve(path);
    let key = format!("{}{absolute}", harness.as_str());
    if candidates
        .get(&key)
        .is_some_and(|previous| previous.origin == RootOrigin::Explicit)
    {
        return;
    }
    let status = if explicit && origin != RootOrigin::Explicit {
        RootState::Excluded
    } else {
        RootState::Selected
    };
    candidates.insert(
        key,
        RootStatus {
            harness,
            path: absolute,
            status,
            origin,
        },
    );
}

/// A plugin's namespace is the name before its marketplace suffix. Even a plugin now
/// disabled could have provided a skill in the recorded history.
fn plugin_names(config: &Map<String, Value>) -> impl Iterator<Item = String> + '_ {
    members(config.get("enabledPlugins")).keys().map(|id| {
        id.split_once('@')
            .map_or(id.as_str(), |(name, _)| name)
            .to_owned()
    })
}

/// Resolve one canonical root's current settings into a profile, without walking its histories.
pub(crate) fn profile(
    options: &DiscoveryOptions,
    harness: Harness,
    canonical: String,
    alias: String,
    key: &str,
) -> Result<Profile, ScanError> {
    debug_assert_ne!(
        harness,
        Harness::OpenCode,
        "OpenCode profiles are its own module's"
    );
    let claude = harness == Harness::Claude;
    let settings_file = join(&[
        &canonical,
        if claude {
            "settings.json"
        } else {
            "config.toml"
        },
    ]);
    let user = options.settings(&settings_file, harness)?;
    let managed_file = options.managed_settings_file.as_str();
    let policy = claude
        .then(|| Policy::read(options, &canonical))
        .transpose()?;
    let managed_file = policy
        .as_ref()
        .map_or(managed_file, |p| p.source(managed_file));
    let empty_managed = Map::new();
    let managed = policy.as_ref().map_or(&empty_managed, |p| &p.managed);
    let combined;
    let config = if claude {
        combined = merged(&[&user, managed]);
        &combined
    } else {
        &user
    };
    // Shell overrides belong only to the selected active profile, never every alias.
    let (variable, default_dir) = if claude {
        ("CLAUDE_CONFIG_DIR", ".claude")
    } else {
        ("CODEX_HOME", ".codex")
    };
    let default_root = join(&[&options.home, default_dir]);
    let active = resolve(options.env.get(variable).unwrap_or(&default_root));
    let active = realpath(&active).unwrap_or(active);
    let empty = Env::default();
    let local_env = if active == canonical {
        &options.env
    } else {
        &empty
    };
    let environment = scoped_environment(
        &[SettingsScope {
            config,
            file: &settings_file,
        }],
        local_env,
    );
    let provider = if claude {
        claude_provider(&environment)
            .map(|p| p.pricing)
            .map(String::from)
    } else {
        label(config.get("model_provider").unwrap_or(&Value::Null))
    };
    let system_file = options.codex_system_config_file.as_str();
    let system = if claude {
        Map::new()
    } else {
        settings(system_file, Harness::Codex)?
    };
    let speed_scopes = if claude {
        [
            SettingsScope {
                config: &user,
                file: &settings_file,
            },
            SettingsScope {
                config: managed,
                file: managed_file,
            },
        ]
    } else {
        [
            SettingsScope {
                config: &system,
                file: system_file,
            },
            SettingsScope {
                config: &user,
                file: &settings_file,
            },
        ]
    };
    let requirements_file = options.codex_requirements_file.as_str();
    let requirements = if claude {
        Map::new()
    } else {
        settings(requirements_file, Harness::Codex)?
    };
    let mut speed = speed_controls(harness, &speed_scopes, local_env)?;
    let bash = claude.then(|| bash_cap_control(&speed_scopes, local_env));
    let retention = claude.then(|| {
        retention_control(
            SettingsScope {
                config: &user,
                file: &settings_file,
            },
            SettingsScope {
                config: managed,
                file: managed_file,
            },
        )
    });
    let turn_end = if claude {
        None
    } else {
        Some(crate::controls::turn_end_control(
            &speed_scopes,
            &settings_file,
        )?)
    };
    if !claude {
        codex_speed(
            &mut speed,
            &CodexSpeedSources {
                options,
                scopes: &speed_scopes,
                user: &user,
                requirements: &requirements,
                requirements_file,
                canonical: &canonical,
                settings_file: &settings_file,
            },
        )?;
    }
    let mut histories = Vec::new();
    let names: &[&str] = if claude {
        &["projects"]
    } else {
        &["sessions", CODEX_ARCHIVE]
    };
    for name in names {
        histories.extend(history_directory(&join(&[&canonical, name]))?);
    }
    // Only a Claude profile on the Anthropic API has a billing-dependent default.
    let provider_unresolved = policy.as_ref().and_then(Policy::provider).is_some();
    let billing = (claude && !provider_unresolved && provider.is_none())
        .then(|| options.billing.get(&canonical).copied())
        .flatten();
    let (ttl, _) = ttl_controls(&TtlSources {
        policy: policy.as_ref(),
        config,
        env: local_env,
        file: &settings_file,
        managed,
        managed_file,
        scopes: None,
        billing,
    });
    let mut settings = structural_settings(config);
    let mut instruction_budget_file = None;
    if !claude {
        if settings.contains_key(AGENTS_BUDGET) {
            instruction_budget_file = Some(settings_file.clone());
        } else if let Some(value) = structural_settings(&system).shift_remove(AGENTS_BUDGET) {
            // The system config sets Codex's instruction budget unless the user's replaces it.
            settings.insert(AGENTS_BUDGET.into(), value);
            instruction_budget_file = Some(system_file.to_string());
        }
    }
    if claude {
        // Output caps use the same terminal environment precedence as other controls.
        for key in ["BASH_MAX_OUTPUT_LENGTH", "MAX_MCP_OUTPUT_TOKENS"] {
            let value = environment.values.get(key).and_then(Value::as_str);
            if let Some(n) = value.and_then(|v| v.trim().parse::<f64>().ok()) {
                settings.insert(key.into(), Scalar::Number(n));
            }
        }
    }
    let mcp_servers = if claude {
        vec![]
    } else {
        members(config.get("mcp_servers")).keys().cloned().collect()
    };
    let compaction = compaction_controls(&CompactionSources {
        harness,
        user: &user,
        managed,
        env: local_env,
        file: &settings_file,
        managed_file,
        scopes: None,
    })?;
    let idle = if claude {
        Some(idle_controls(
            &[
                SettingsScope {
                    config: &user,
                    file: &settings_file,
                },
                SettingsScope {
                    config: managed,
                    file: managed_file,
                },
            ],
            local_env,
        )?)
    } else {
        None
    };
    let background = if claude {
        claude_background(&speed_scopes, local_env)?
    } else {
        codex_background(&speed_scopes)?
    };
    let memory = if claude {
        // T3 instances keep this; native profiles resolve theirs again at their latest session.
        MemoryControl {
            unresolved: policy
                .as_ref()
                .and_then(|p| p.sets(MEMORY_KEYS.0, MEMORY_KEYS.1)),
            ..claude_memory(&speed_scopes, local_env)?
        }
    } else {
        MemoryControl {
            stored: codex_memory_stored(&canonical),
            ..codex_memory(&speed_scopes, &settings_file)?
        }
    };
    // A shell's CLAUDE_CONFIG_DIR keeps Claude Code's state inside it, even when it names
    // the default directory.
    let explicit = options.env.contains_key(variable) && active == canonical;
    // `--defaults`, whose report has no cards, reads no plugins.
    let plugins = (claude && !options.defaults).then(|| {
        let cache_dir = environment
            .values
            .get(crate::lsp::CACHE_DIR)
            .and_then(Value::as_str)
            .filter(|d| !d.is_empty())
            .map(|d| crate::lsp::expand(&options.home, d));
        crate::lsp::Plugins {
            dir: Some(match &cache_dir {
                Some(dir) => dir.clone(),
                None => join(&[&canonical, "plugins"]),
            }),
            cache_dir,
            // Without the variable, a shell reaches only the default home.
            named: explicit
                || !realpath(&join(&[&options.home, ".claude"])).is_ok_and(|d| d == canonical),
            denied: crate::lsp::denies_lsp(&[(managed, managed_file), (&user, &settings_file)]),
            home: options.home.clone(),
            user: crate::lsp::enabled_entries(&user, &settings_file),
            managed: crate::lsp::enabled_entries(managed, managed_file),
        }
    });
    let claude_config = claude.then(|| claude_config(&options.home, &canonical, explicit));
    // Claude Code rewrites its state file while it runs, so one that doesn't parse now
    // leaves the install unknown, as a missing one does, rather than failing the scan.
    let updater = claude_config
        .as_ref()
        .and_then(|state| self::state(state).ok())
        .and_then(|state| updater(&state));
    let plan_effort = if claude {
        None
    } else {
        plan_effort(&speed_scopes)?
    };
    let mut profile = Profile {
        id: identity(key),
        harness,
        root: canonical,
        aliases: vec![alias],
        histories,
        settings_file,
        ttl,
        provider,
        billing,
        settings,
        mcp_servers,
        claude_plugins: if claude {
            plugin_names(&user).chain(plugin_names(managed)).collect()
        } else {
            HashSet::default()
        },
        claude_project_plugins: IndexMap::default(),
        compaction,
        idle,
        speed: Some(speed),
        bash,
        retention,
        turn_end,
        plan_effort,
        effort: None,
        advisor: None,
        allowlist: None,
        project_files: vec![],
        speed_directories: None,
        idle_directories: None,
        background,
        background_directories: IndexMap::default(),
        background_requests: IndexMap::default(),
        memory: Some(memory),
        inbound: None,
        t3: None,
        plugins,
        // Discovery looks once every profile, T3's included, is known.
        skill: None,
        agents: crate::model::AgentControls::default(),
        instruction_budget_file,
        instruction_budget_unresolved: None,
        outranking_files: vec![],
        unreadable_project_files: vec![],
        ttl_directories: IndexMap::default(),
        claude_config,
        updater,
        codex_system_config: (!claude).then(|| system_file.to_string()),
        switched_off: switched_off(harness, &user),
        pretended_on: vec![],
        policy_off: vec![],
        unresolved_settings: IndexMap::default(),
        cached_denials: vec![],
        provider_unresolved,
        project_resets: vec![],
        real_global: vec![],
        cache_stack: None,
    };
    if let Some(policy) = &policy {
        if let Some(speed) = &mut profile.speed {
            policy.speed(speed);
        }
        if let Some(idle) = &mut profile.idle {
            policy.idle(idle);
        }
        policy.compaction(&mut profile.compaction);
        policy.background(&mut profile.background);
        if let Some(bash) = &mut profile.bash {
            bash.unresolved = policy.sets(&[], &["BASH_DEFAULT_TIMEOUT_MS", "BASH_MAX_TIMEOUT_MS"]);
        }
        if let Some(retention) = &mut profile.retention
            && policy.sets(&["cleanupPeriodDays"], &[]).is_some()
        {
            retention.days = None;
            retention.owner = SettingOwner::key(&policy.file, "cleanupPeriodDays");
        }
        if let Some(plugins) = &mut profile.plugins {
            let cache = policy.sets(&[], &[crate::lsp::CACHE_DIR]);
            if cache.is_some() {
                plugins.dir = None;
                plugins.cache_dir = None;
            }
            let cached = policy.remote.as_ref().ok();
            let plugin = cached.is_some_and(|r| {
                members(r.get("enabledPlugins"))
                    .keys()
                    .any(|id| crate::lsp::official(id))
            });
            let denied =
                cached.is_some_and(|r| crate::lsp::denies_lsp(&[(r, &policy.file)]).is_some());
            if let Some(why) = cache.or_else(|| {
                if plugin {
                    policy.sets(&["enabledPlugins"], &[])
                } else if denied {
                    policy.sets(&["permissions"], &[])
                } else {
                    None
                }
            }) {
                plugins.managed = Err(crate::lsp::Unread::Policy(why));
            }
        }
        for key in [
            "enableArtifact",
            "enableWorkflows",
            "syncClaudeAiSkills",
            "bashOutputMaxChars",
        ] {
            if let Some(why) = policy.sets(&[key], &[]) {
                profile.unresolved_settings.insert(key.into(), why);
            }
        }
        if let Ok(remote) = &policy.remote {
            profile.claude_plugins.extend(plugin_names(remote));
            if let Some(why) = policy.sets(&["skillOverrides"], &[]) {
                for skill in members(remote.get("skillOverrides")).keys() {
                    profile
                        .unresolved_settings
                        .insert(format!("skillOverrides.{skill}"), why.clone());
                }
            }
            // Deny rules add together. Only a matching cached rule could prevent
            // --defaults restoring a user rule or a server disabled through /mcp.
            if options.defaults {
                profile.cached_denials = switched_off(harness, remote)
                    .into_iter()
                    .filter(|c| c.append)
                    .collect();
            }
        }
        for key in ["BASH_MAX_OUTPUT_LENGTH", "MAX_MCP_OUTPUT_TOKENS"] {
            if let Some(why) = policy.sets(&[], &[key]) {
                profile.unresolved_settings.insert(key.into(), why);
            }
        }
        profile
            .switched_off
            .retain(|k| !profile.unresolved_settings.contains_key(&k.path.join(".")));
        profile.settings.retain(|key, _| {
            !profile.unresolved_settings.contains_key(key) && policy.sets(&[key], &[]).is_none()
        });
    }
    // What the real file turns off, which --defaults shows on unless policy keeps it off.
    if options.defaults {
        let (file, off) = if claude {
            (managed_file, switched_off(harness, managed))
        } else {
            let mut off = switched_off(harness, &system);
            off.extend(allowlists(&system));
            (system_file, off)
        };
        profile.policy_off = off.into_iter().map(|k| (file.to_string(), k)).collect();
    }
    let file = profile.settings_file.clone();
    options.pretend_on(&mut profile, &file)?;
    Ok(profile)
}

/// The command that upgrades Claude Code, as its state file's `installMethod` names it:
/// only a native install's is known, since a package manager's, such as npm's, Nix's or
/// Homebrew's, may not be the one that installed it.
fn updater(state: &Map<String, Value>) -> Option<&'static str> {
    (state.get("installMethod")?.as_str()? == "native").then_some("claude update")
}

/// Claude Code's state file for a canonical root: `.claude.json` inside a root the shell's
/// `CLAUDE_CONFIG_DIR` selects, else `~/.claude.json` beside the default `~/.claude`, else
/// `.claude.json` inside the root, as another `CLAUDE_CONFIG_DIR` would place it.
fn claude_config(home: &str, canonical: &str, explicit: bool) -> String {
    let default = join(&[home, ".claude"]);
    if !explicit && realpath(&default).is_ok_and(|d| d == canonical) {
        join(&[home, ".claude.json"])
    } else {
        join(&[canonical, ".claude.json"])
    }
}

/// The tools, skills and MCP servers a profile's own settings file turns off, each as the
/// control the report's lines name for it. A Claude `permissions.deny` rule turns a tool off
/// only when it names the tool alone, without a pattern in parentheses.
fn switched_off(harness: Harness, user: &Map<String, Value>) -> Vec<Control> {
    let off = |path: &[&str]| Control {
        path: path.iter().map(|p| p.to_string()).collect(),
        value: ControlValue::Bool(false),
        append: false,
    };
    let mut result = vec![];
    if harness == Harness::Claude {
        for key in ["enableArtifact", "enableWorkflows", "syncClaudeAiSkills"] {
            if user.get(key) == Some(&Value::Bool(false)) {
                result.push(off(&[key]));
            }
        }
        let rules = user.get("permissions").and_then(|p| p.get("deny"));
        for rule in rules.and_then(Value::as_array).into_iter().flatten() {
            if let Some(rule) = rule.as_str().filter(|r| !r.is_empty() && !r.contains('(')) {
                result.push(Control {
                    path: vec!["permissions".into(), "deny".into()],
                    value: ControlValue::Text(rule.into()),
                    append: true,
                });
            }
        }
        for (name, value) in members(user.get("skillOverrides")) {
            if let Some(value) = value.as_str().filter(|v| *v != "on") {
                result.push(Control {
                    path: vec!["skillOverrides".into(), name.clone()],
                    value: ControlValue::Text(value.into()),
                    append: false,
                });
            }
        }
        return result;
    }
    if user.get("features").and_then(|f| f.get("apps")) == Some(&Value::Bool(false)) {
        result.push(off(&["features", "apps"]));
    }
    for (id, server) in members(user.get("mcp_servers")) {
        if server.get("enabled") == Some(&Value::Bool(false)) {
            result.push(off(&["mcp_servers", id, "enabled"]));
            continue;
        }
        let tools = server.get("disabled_tools").and_then(Value::as_array);
        for tool in tools.into_iter().flatten().filter_map(Value::as_str) {
            result.push(Control {
                path: vec!["mcp_servers".into(), id.clone(), "disabled_tools".into()],
                value: ControlValue::Text(tool.into()),
                append: true,
            });
        }
    }
    let skills = user.get("skills").and_then(|s| s.get("config"));
    for entry in skills.and_then(Value::as_array).into_iter().flatten() {
        if entry.get("enabled") == Some(&Value::Bool(false))
            && let Some(path) = entry.get("path").and_then(Value::as_str)
        {
            result.push(Control {
                path: vec!["skills".into(), "config".into()],
                value: ControlValue::Skill {
                    path: path.into(),
                    enabled: false,
                },
                append: true,
            });
        }
    }
    result
}

/// Each Codex MCP server's `enabled_tools` allowlist, as a control whose value lists the
/// tools it keeps, one per line.
fn allowlists(config: &Map<String, Value>) -> Vec<Control> {
    members(config.get("mcp_servers"))
        .iter()
        .filter_map(|(id, server)| {
            let tools = server.get("enabled_tools")?.as_array()?;
            let kept: Vec<&str> = tools.iter().filter_map(Value::as_str).collect();
            Some(Control {
                path: vec!["mcp_servers".into(), id.clone(), "enabled_tools".into()],
                value: ControlValue::Text(kept.join("\n")),
                append: false,
            })
        })
        .collect()
}

/// The default roots of OpenCode and Antigravity, whose history is not replayed; a missing
/// one is skipped.
fn unreplayed_roots(home: &str, env: &Env) -> Vec<(Harness, String)> {
    let empty = Env::default();
    let mut roots = vec![
        (Harness::OpenCode, crate::opencode::data_dir(home, &empty)),
        (Harness::Antigravity, crate::antigravity::cli_root(home)),
    ];
    // `XDG_DATA_HOME` is set for every XDG program, not to select OpenCode, so the data
    // directory it implies is a default one too.
    if env.get("XDG_DATA_HOME").is_some_and(|d| !d.is_empty()) {
        roots.push((Harness::OpenCode, crate::opencode::data_dir(home, env)));
    }
    roots
}

/// The harnesses whose sessions the transcript audit reads none of, OpenCode and Antigravity,
/// that discovery would find a profile of here; none when directory flags select the profiles.
pub fn unaudited(options: &DiscoveryOptions) -> Vec<Harness> {
    let mut found = vec![];
    if options.explicit() {
        return found;
    }
    for (harness, root) in unreplayed_roots(&options.home, &options.env) {
        if !found.contains(&harness) && std::path::Path::new(&root).is_dir() {
            found.push(harness);
        }
    }
    found
}

/// Discover configuration aliases and freeze every selected file's length before parsing.
pub fn discover(options: &DiscoveryOptions) -> Result<Discovery, ScanError> {
    let home = options.home.as_str();
    let env = &options.env;
    let explicit = options.explicit();
    let mut candidates = IndexMap::default();
    let selected = |harness| options.harnesses.has(harness);
    let add = |candidates: &mut IndexMap<String, RootStatus>, harness, path: &str, origin| {
        if selected(harness) {
            add_root(candidates, explicit, harness, path, origin)
        }
    };
    let defaults = [(Harness::Claude, ".claude"), (Harness::Codex, ".codex")];
    for (harness, name) in defaults {
        add(
            &mut candidates,
            harness,
            &join(&[home, name]),
            RootOrigin::Default,
        );
    }
    let empty = Env::default();
    if options.unreplayed {
        for (harness, root) in unreplayed_roots(home, env) {
            add(&mut candidates, harness, &root, RootOrigin::Default);
        }
    }
    for (harness, variable) in [
        (Harness::Claude, "CLAUDE_CONFIG_DIR"),
        (Harness::Codex, "CODEX_HOME"),
    ] {
        if let Some(dir) = env.get(variable).filter(|d| !d.is_empty()) {
            add(&mut candidates, harness, dir, RootOrigin::Environment);
        }
    }
    let unreadable = || error("cannot discover home directory", home, 0);
    let mut entries = Vec::new();
    let named = selected(Harness::Claude) || selected(Harness::Codex);
    for entry in named
        .then(|| fs::read_dir(home).map_err(|_| unreadable()))
        .transpose()?
        .into_iter()
        .flatten()
    {
        let entry = entry.map_err(|_| unreadable())?;
        let kind = entry.file_type().map_err(|_| unreadable())?;
        entries.push((entry.file_name().to_string_lossy().into_owned(), kind));
    }
    // Node lists directories in byte order.
    entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    for (name, kind) in entries {
        if !(kind.is_dir() || kind.is_symlink()) {
            continue;
        }
        let (harness, histories) = if name.starts_with(".claude") {
            (Harness::Claude, "projects")
        } else if name.starts_with(".codex") {
            (Harness::Codex, "sessions")
        } else {
            continue;
        };
        if !selected(harness) {
            continue;
        }
        let path = join(&[home, &name]);
        if candidates.contains_key(&format!("{}{}", harness.as_str(), resolve(&path))) {
            continue;
        }
        let found = match fs::metadata(&path) {
            Ok(info) if !info.is_dir() => false,
            Ok(_) => match fs::metadata(join(&[&path, histories])) {
                Ok(_) => true,
                Err(e) => !absent(e.kind()),
            },
            Err(e) => !absent(e.kind()),
        };
        if found {
            add(&mut candidates, harness, &path, RootOrigin::Discovered);
        }
    }
    for path in &options.claude_dirs {
        add(&mut candidates, Harness::Claude, path, RootOrigin::Explicit);
    }
    for path in &options.codex_dirs {
        add(&mut candidates, Harness::Codex, path, RootOrigin::Explicit);
    }
    for path in &options.opencode_dirs {
        add(
            &mut candidates,
            Harness::OpenCode,
            path,
            RootOrigin::Explicit,
        );
    }
    for path in &options.antigravity_dirs {
        add(
            &mut candidates,
            Harness::Antigravity,
            path,
            RootOrigin::Explicit,
        );
    }
    let mut roots: Vec<RootStatus> = candidates.into_values().collect();
    // The shell's override reaches the agy it starts, which reads only `~/.gemini`.
    let active_agy = realpath(&crate::antigravity::cli_root(home)).unwrap_or_default();
    roots.sort_by(|a, b| locale_compare(&a.path, &b.path));
    let mut profiles: IndexMap<String, Profile> = IndexMap::default();
    // The profiles a root in its harness's default directory selected.
    let mut defaulted: HashSet<String> = HashSet::default();
    for root in &mut roots {
        if root.status == RootState::Excluded {
            continue;
        }
        let state = |e: std::io::Error| {
            if e.kind() == ErrorKind::NotFound {
                RootState::Missing
            } else {
                RootState::Inaccessible
            }
        };
        let canonical =
            realpath(&root.path).map_err(state).and_then(|canonical| {
                match fs::metadata(&canonical) {
                    Ok(info) if info.is_dir() => Ok(canonical),
                    Ok(_) => Err(RootState::Inaccessible),
                    Err(e) => Err(state(e)),
                }
            });
        let canonical = match canonical {
            Ok(canonical) => canonical,
            Err(status) => {
                root.status = status;
                if root.origin == RootOrigin::Default && status == RootState::Missing {
                    continue;
                }
                return Err(error(
                    "selected root is missing or inaccessible",
                    &root.path,
                    0,
                ));
            }
        };
        let key = format!("{}{canonical}", root.harness.as_str());
        if root.origin == RootOrigin::Default {
            defaulted.insert(key.clone());
        }
        if let Some(previous) = profiles.get_mut(&key) {
            previous.aliases.push(root.path.clone());
            continue;
        }
        let shell = if canonical == active_agy { env } else { &empty };
        let profile = match root.harness {
            Harness::Claude | Harness::Codex => {
                profile(options, root.harness, canonical, root.path.clone(), &key)?
            }
            Harness::OpenCode => crate::opencode::profile(
                options,
                canonical,
                root.path.clone(),
                &key,
                &crate::opencode::Inline::shell(),
            )?,
            Harness::Antigravity => {
                let mut profile = crate::antigravity::profile(
                    canonical,
                    root.path.clone(),
                    &key,
                    crate::antigravity::Override::shell(shell),
                )?;
                let settings = options.settings(&profile.settings_file, Harness::Antigravity);
                profile.effort = Some(crate::antigravity::effort(settings, &profile.settings_file));
                profile
            }
        };
        profiles.insert(key, profile);
    }
    let mut profiles: Vec<Profile> = profiles.into_values().collect();
    let t3 = crate::t3::discover(options, &mut profiles)?;
    // Each profile, T3's included, finds the token-audit skill against the homes a bare
    // `token-max skill install` from the shell writes, never one T3 injects. OpenCode and
    // Antigravity read it from `~/.agents`, which a bare install writes when it, the shell's
    // Codex home or either's default directory exists; Antigravity reads its own copies
    // first. Only the card looks, so `--defaults` reads none.
    if options.skills && !options.defaults {
        // The install reads an empty variable as unset.
        let installer = |variable: &str, default: &str| {
            let dir = env.get(variable).filter(|v| !v.is_empty());
            let dir = resolve(
                dir.map_or_else(|| join(&[home, default]), Clone::clone)
                    .as_str(),
            );
            realpath(&dir).unwrap_or(dir)
        };
        let (claude, codex) = (
            installer("CLAUDE_CONFIG_DIR", ".claude"),
            installer("CODEX_HOME", ".codex"),
        );
        for profile in &mut profiles {
            if matches!(profile.harness, Harness::Claude | Harness::Codex) {
                let homes = crate::skill::Homes {
                    user: home,
                    active: if profile.harness == Harness::Claude {
                        &claude
                    } else {
                        &codex
                    },
                    gemini: &[],
                };
                profile.skill = crate::skill::found(profile.harness, &profile.root, &homes);
                continue;
            }
            // Each path that names a native Antigravity root sits in the GEMINI_HOME it
            // selects; T3 gives an instance its own, whatever its root links to.
            let gemini: Vec<String> = match (profile.harness, &profile.t3) {
                (Harness::Antigravity, Some(t3)) => {
                    let home = crate::t3::antigravity_home(&t3.state, &t3.instance);
                    vec![home.to_string_lossy().into_owned()]
                }
                (Harness::Antigravity, None) => profile
                    .aliases
                    .iter()
                    .map(|alias| dirname(alias).to_string())
                    .collect(),
                _ => vec![],
            };
            let homes = crate::skill::Homes {
                user: home,
                active: &codex,
                gemini: &gemini,
            };
            // A bare install writes `~/.agents` for a profile in its default directory too.
            let key = format!("{}{}", profile.harness.as_str(), profile.root);
            let default = profile.t3.is_none() && defaulted.contains(&key);
            profile.skill =
                crate::skill::found(profile.harness, &profile.root, &homes).map(|mut found| {
                    found.default |= default;
                    found
                });
        }
    }
    let mut walk = Walk::default();
    // OpenCode's database and Antigravity's transcripts are read by their own modules.
    for (index, profile) in profiles.iter_mut().enumerate() {
        if profile.harness.own_reader() {
            continue;
        }
        for history in &profile.histories {
            walk.history(history, index, profile)?;
        }
        // Codex creates its archive with the first rollout it archives, which may be now.
        if profile.harness == Harness::Codex
            && let Some(archive) = history_directory(&join(&[&profile.root, CODEX_ARCHIVE]))?
            && !profile.histories.contains(&archive)
        {
            walk.history(&archive, index, profile)?;
            profile.histories.push(archive);
        }
    }
    Ok(Discovery {
        roots,
        profiles,
        snapshots: walk.files.into_values().collect(),
        t3,
    })
}

#[cfg(test)]
mod tests {
    mod test;
    use super::*;

    /// Both Codex passes, as the reader runs them around T3's attribution.
    fn codex_controls(
        options: &DiscoveryOptions,
        profiles: &mut [Profile],
        requests: &[Request],
    ) -> Result<(), ScanError> {
        discover_codex_controls(options, profiles, requests)?;
        discover_latest_codex_controls(options, profiles, requests)
    }
    use crate::test_support::{Workspace, make_request, native_path};
    use std::path::Path;

    #[test]
    fn codex_toml_preserves_settings_order_and_scalar_rules() {
        let config = parse_toml(
            r#"
            year = 2026-11-30
            [[servers]]
            port = 42
            limits = { z = inf, a = true }
            "#,
        )
        .unwrap();
        assert_eq!(
            config.to_string(),
            r#"{"servers":[{"limits":{"a":true,"z":null},"port":42}],"year":{}}"#
        );
        assert!(parse_toml("options = [{ limit = 9_007_199_254_740_992 }]").is_none());
    }

    #[test]
    fn project_instructions_sit_between_a_directory_and_its_checkout_root() {
        let w = Workspace::new();
        let path = |p: &Path| p.to_string_lossy().into_owned();
        let found = |dir: &Path| project_instructions(&path(dir), &path(&w.claude)).unwrap();
        let repo = w.home.join("repo");
        let deep = repo.join("a").join("b");
        fs::create_dir_all(&deep).unwrap();
        fs::write(repo.join("AGENTS.md"), "synthetic\n").unwrap();
        // Outside any checkout there is nothing to check in, unless the scratch directory
        // itself sits in one.
        let top = project_directories(&path(&w.home), &[".git".into()]).unwrap();
        if git_dir(top.last().unwrap()).unwrap().is_none() {
            assert!(!found(&deep));
        }
        fs::create_dir(repo.join(".git")).unwrap();
        assert!(found(&deep) && found(&repo));
        // A directory by the file's name is no file; a .claude/CLAUDE.md partway up is.
        fs::remove_file(repo.join("AGENTS.md")).unwrap();
        fs::create_dir(repo.join("AGENTS.md")).unwrap();
        assert!(!found(&deep));
        fs::create_dir_all(repo.join("a").join(".claude")).unwrap();
        fs::write(
            repo.join("a").join(".claude").join("CLAUDE.md"),
            "synthetic\n",
        )
        .unwrap();
        assert!(found(&deep) && !found(&repo));
        // A home directory that is itself a checkout keeps the user's own file in the
        // profile's directory, which is no project's.
        fs::create_dir(w.home.join(".git")).unwrap();
        fs::write(w.claude.join("CLAUDE.md"), "synthetic\n").unwrap();
        assert!(!found(&w.home));
        // A link to a directory in the checkout is read at its target.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&deep, w.home.join("link")).unwrap();
            assert!(found(&w.home.join("link")));
        }

        // Each main session's directory since the window's start, and none that is gone.
        let mut profile = crate::test_support::make_profile("profile", &path(&w.claude));
        profile.memory = Some(claude_memory(&[], &Env::default()).unwrap());
        let gone = path(&w.home.join("gone"));
        let request = |time, cwd: &str, agent| {
            let mut r = make_request();
            r.time = time;
            let meta = std::sync::Arc::make_mut(&mut r.meta);
            meta.cwd = Some(cwd.into());
            meta.agent = agent;
            r
        };
        let requests = [
            request(0, &path(&repo), Agent::Main),
            request(5, &path(&deep), Agent::Main),
            request(5, &gone, Agent::Main),
            request(5, &path(&w.home), Agent::Subagent),
        ];
        let mut profiles = [profile];
        discover_instructions(&mut profiles, &requests, Some(5)).unwrap();
        let instructed = &profiles[0].memory.as_ref().unwrap().instructed;
        assert_eq!(
            instructed
                .iter()
                .map(|(d, f)| (d.clone(), *f))
                .collect::<Vec<_>>(),
            [(path(&deep), Some(true)), (gone, None)]
        );
    }

    #[test]
    fn a_settings_file_names_the_switches_it_turns_off() {
        let map = |v: Value| v.as_object().unwrap().clone();
        let names = |harness, v: Value| -> Vec<String> {
            switched_off(harness, &map(v))
                .iter()
                .map(crate::defaults::switch_name)
                .collect()
        };
        let claude = serde_json::json!({
            "enableArtifact": false,
            "enableWorkflows": true,
            "syncClaudeAiSkills": false,
            "permissions": {"deny": ["Monitor", "Bash(rm:*)", "mcp__github", "Skill(docs:deploy)", ""]},
            "skillOverrides": {"pdf": "user-invocable-only", "docx": "on"},
        });
        assert_eq!(
            names(Harness::Claude, claude.clone()),
            [
                "Artifact tool",
                "Skills synced from claude.ai",
                "Monitor tool",
                "MCP server github",
                "Skill pdf"
            ]
        );
        let codex = serde_json::json!({
            "features": {"apps": false},
            "mcp_servers": {
                "docs": {"enabled": false, "disabled_tools": ["read"]},
                "live": {"command": "x", "disabled_tools": ["write"]},
            },
            "skills": {"config": [
                {"path": "/s/imagegen/SKILL.md", "enabled": false},
                {"path": "/s/other/SKILL.md", "enabled": true},
            ]},
        });
        assert_eq!(
            names(Harness::Codex, codex),
            [
                "ChatGPT apps",
                "MCP server docs",
                "MCP tool live.write",
                "Skill imagegen"
            ]
        );
    }

    fn canonical(path: &Path) -> String {
        realpath(&native_path(path)).unwrap()
    }

    fn write(path: impl AsRef<Path>, contents: &str) {
        let path = path.as_ref();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn options(w: &Workspace) -> DiscoveryOptions {
        DiscoveryOptions {
            home: native_path(&w.home),
            env: Env::default(),
            claude_dirs: vec![],
            codex_dirs: vec![],
            opencode_dirs: vec![],
            antigravity_dirs: vec![],
            unreplayed: true,
            harnesses: Harnesses::ALL,
            t3_dirs: vec![],
            managed_settings_file: native_path(w.managed_settings_file()),
            managed_preferences: vec![],
            opencode_system_dir: native_path(w.home.join("opencode-system")),
            opencode_managed_preferences: vec![],
            codex_system_config_file: native_path(w.home.join("system.toml")),
            codex_requirements_file: native_path(w.home.join("requirements.toml")),
            skills: true,
            defaults: false,
            billing: IndexMap::default(),
        }
    }

    fn env(pairs: &[(&str, &str)]) -> Env {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn claude(discovery: &Discovery) -> &Profile {
        discovery
            .profiles
            .iter()
            .find(|p| p.harness == Harness::Claude)
            .unwrap()
    }

    fn request(profile: &Profile, cwd: Option<&Path>) -> Request {
        {
            let mut built = Request { ..make_request() };
            built.profiles = vec![profile.id.clone()].into();
            built.cwd = cwd.map(|c| native_path(c).into());
            built
        }
    }

    #[test]
    fn codex_new_thread_selection_and_trust_can_make_the_default_unknown() {
        let w = Workspace::new();
        let mut opts = options(&w);
        let cwd = w.home.join("repo");
        let project = cwd.join(".codex/config.toml");
        let user = w.codex.join("config.toml");
        let base = "model = 'base'\nmodel_reasoning_effort = 'low'\n";
        write(&user, base);
        write(&project, "[models.new_thread]\nmodel = 'project'\n");
        let resolve = |opts: &DiscoveryOptions| {
            let mut p = discover(opts)
                .unwrap()
                .profiles
                .into_iter()
                .find(|p| p.harness == Harness::Codex)
                .unwrap();
            let mut r = request(&p, Some(&cwd));
            r.harness = Harness::Codex;
            codex_controls(opts, std::slice::from_mut(&mut p), &[r]).unwrap();
            p.effort.unwrap()
        };
        assert!(
            resolve(&opts)
                .unresolved
                .unwrap()
                .contains(&native_path(&project))
        );
        write(&project, "");
        write(
            w.codex.join("work.config.toml"),
            "[models.new_thread]\nmodel_reasoning_effort = 'high'\n",
        );
        assert!(
            resolve(&opts)
                .unresolved
                .unwrap()
                .contains("work.config.toml")
        );
        write(
            w.codex.join("work.config.toml"),
            "model_provider = 'openai'\n",
        );
        assert_eq!(resolve(&opts).unresolved, None);
        write(
            &opts.codex_system_config_file,
            "[models.new_thread]\nmodel = 'system'\nmodel_reasoning_effort = 'medium'\n",
        );
        assert!(
            resolve(&opts)
                .unresolved
                .unwrap()
                .contains("work.config.toml")
        );
        fs::remove_file(w.codex.join("work.config.toml")).unwrap();
        write(
            &user,
            &format!(
                "{base}[models.new_thread]\nmodel = 'user'\n[profiles.work]\nmodel_provider = 'openai'\n"
            ),
        );
        assert!(resolve(&opts).unresolved.unwrap().contains("profiles.work"));
        opts.pretend_defaults();
        let c = resolve(&opts);
        assert_eq!(c.unresolved, None);
        assert_eq!(c.model.as_deref(), Some("system"));
        assert_eq!(c.effective.as_deref(), Some("medium"));
    }

    #[test]
    fn codex_memory_ancestors_stop_at_the_home() {
        let w = Workspace::new();
        let home = w.home.join("user");
        let cwd = home.join("repo/nested");
        for dir in [&w.home, &home, &home.join("repo"), &cwd] {
            std::fs::create_dir_all(dir.join(".codex")).unwrap();
            std::fs::write(
                dir.join(".codex/config.toml"),
                "[features]\nmemories = true\n",
            )
            .unwrap();
        }
        let file = |dir: &Path| native_path(dir.join(".codex/config.toml"));
        let o = options(&w);
        let found = |stop: &Path| {
            ancestors_setting_codex_memory(
                &o,
                &native_path(&cwd),
                &file(&home),
                &native_path(stop),
                &mut vec![],
            )
            .unwrap()
        };
        // The home's own is the user layer, and above the home is no one's project.
        assert_eq!(found(&home), [file(&cwd), file(&home.join("repo"))]);
        // Outside the home, the walk reaches the filesystem root, still skipping the user's.
        let outside = found(&cwd.join("elsewhere"));
        assert!(outside.contains(&file(&w.home)) && !outside.contains(&file(&home)));
        // A symlinked cwd outside the home walks its target's ancestors, not the link's.
        #[cfg(unix)]
        {
            let outside = w.home.join("outside");
            std::fs::create_dir_all(outside.join(".codex")).unwrap();
            std::fs::write(
                outside.join(".codex/config.toml"),
                "[features]\nmemories = true\n",
            )
            .unwrap();
            let link = outside.join("link");
            std::os::unix::fs::symlink(&cwd, &link).unwrap();
            let linked = ancestors_setting_codex_memory(
                &o,
                &native_path(&link),
                &file(&home),
                &native_path(&home),
                &mut vec![],
            )
            .unwrap();
            assert_eq!(linked, [file(&cwd), file(&home.join("repo"))]);
        }
    }

    #[cfg(windows)]
    #[test]
    fn node_win32_path_semantics() {
        assert_eq!(join(&[r"C:\a\b", r"..\c", "d"]), r"C:\a\c\d");
        assert_eq!(join(&["a", "..", ".."]), "..");
        assert_eq!(join(&["", ""]), ".");
        assert_eq!(dirname(r"C:\a\b"), r"C:\a");
        assert_eq!(dirname(r"C:\a"), r"C:\");
        assert_eq!(dirname(r"C:\"), r"C:\");
        assert_eq!(dirname("a"), ".");
        assert!(!realpath(".").unwrap().starts_with(r"\\?\"));
    }

    #[test]
    fn roots_sort_like_javascript_locale_compare() {
        let mut paths = vec![
            "/x/.claudeB",
            "/x/.claude/a",
            "/x/.claude1",
            "/x/.claude-x",
            "/x/.claudea",
            "/x/.claude.a",
            "/x/.claude_x",
            "/x/.claude",
        ];
        paths.sort_by(|a, b| locale_compare(a, b));
        assert_eq!(
            paths,
            [
                "/x/.claude",
                "/x/.claude_x",
                "/x/.claude-x",
                "/x/.claude.a",
                "/x/.claude/a",
                "/x/.claude1",
                "/x/.claudea",
                "/x/.claudeB",
            ]
        );
        let mut cases = vec!["A/B", "a/B", "A/b", "a/b"];
        cases.sort_by(|a, b| locale_compare(a, b));
        assert_eq!(cases, ["a/b", "a/B", "A/b", "A/B"]);
    }

    #[test]
    fn toml_values_take_javascript_shapes() {
        let w = Workspace::new();
        let file = w.home.join("config.toml");
        write(
            &file,
            "a = 1979-05-27\nb = nan\nc = 2.0\n[d]\ne = [1, 'x']\n",
        );
        let config = settings(&native_path(&file), Harness::Codex).unwrap();
        assert_eq!(config["a"], serde_json::json!({}));
        assert_eq!(config["b"], Value::Null);
        assert_eq!(config["c"], serde_json::json!(2.0));
        assert_eq!(config["d"], serde_json::json!({ "e": [1, "x"] }));
        write(&file, "a = 9007199254740993\n");
        let error = settings(&native_path(&file), Harness::Codex).unwrap_err();
        assert_eq!(error.message, "invalid settings file");
        write(&file, "a = [");
        assert!(settings(&native_path(&file), Harness::Codex).is_err());
        assert!(
            settings(&native_path(w.home.join("absent.toml")), Harness::Codex)
                .unwrap()
                .is_empty()
        );
        let error = settings(&native_path(&w.claude), Harness::Claude).unwrap_err();
        assert_eq!(error.message, "cannot read settings");
        let json = w.home.join("settings.json");
        write(&json, "[]");
        let error = settings(&native_path(&json), Harness::Claude).unwrap_err();
        assert_eq!(error.message, "invalid settings file");
        assert_eq!(error.location.unwrap().line, 1);
    }

    #[test]
    fn structural_settings_keep_only_whitelisted_metadata() {
        let config = serde_json::json!({
            "model": "claude-opus-5-5",
            "fastMode": true,
            "effort": "free text",
            "model_context_window": 400000,
            "privateText": "PRIVATE",
        });
        let settings = structural_settings(crate::safe::object(&config));
        assert_eq!(
            settings.keys().collect::<Vec<_>>(),
            ["fastMode", "model", "model_context_window"]
        );
        assert_eq!(settings["model"], Scalar::Text("claude-opus-5-5".into()));
    }

    #[test]
    fn claude_state_lives_beside_the_default_root_unless_the_shell_selects_it() {
        let w = Workspace::new();
        let home = native_path(&w.home);
        let state = |env: Env| {
            let data = discover(&DiscoveryOptions { env, ..options(&w) }).unwrap();
            claude(&data).claude_config.clone().unwrap()
        };
        assert_eq!(state(Env::default()), join(&[&home, ".claude.json"]));
        let root = realpath(&native_path(&w.claude)).unwrap();
        assert_eq!(
            state(env(&[("CLAUDE_CONFIG_DIR", &native_path(&w.claude))])),
            join(&[&root, ".claude.json"])
        );
    }

    #[test]
    fn only_a_native_install_names_its_update_command() {
        let w = Workspace::new();
        let updater = || claude(&discover(&options(&w)).unwrap()).updater;
        assert_eq!(updater(), None);
        for (method, expected) in [
            ("native", Some("claude update")),
            ("global", None),
            ("unknown", None),
        ] {
            write(
                w.home.join(".claude.json"),
                &format!(r#"{{"installMethod": "{method}"}}"#),
            );
            assert_eq!(updater(), expected, "{method}");
        }
        write(w.home.join(".claude.json"), "{");
        assert_eq!(updater(), None);
    }

    #[test]
    fn only_a_state_file_read_as_one_gets_its_larger_budget() {
        let w = Workspace::new();
        // Named as Claude Code's state file but past a settings file's budget, as an
        // `OPENCODE_CONFIG` could name it: the name alone buys no larger read.
        let file = w.home.join("project").join(".claude.json");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::File::create(&file)
            .unwrap()
            .set_len(crate::safe::MAX_CONFIG_BYTES + 1)
            .unwrap();
        let file = native_path(&file);
        let message = |r: Result<Map<String, Value>, ScanError>| r.unwrap_err().message;
        assert_eq!(
            message(settings(&file, Harness::OpenCode)),
            "cannot read settings"
        );
        // Read as a profile's state file it is read whole, and then fails as not JSON.
        assert_eq!(message(state(&file)), "invalid settings file");
    }

    // Current environment overrides are scoped to the active config root.
    #[test]
    fn environment_overrides_are_scoped_to_the_active_root() {
        let w = Workspace::new();
        let other = w.home.join(".claude-other");
        fs::create_dir_all(other.join("projects")).unwrap();
        write(
            other.join("settings.json"),
            r#"{"promptCacheTtl":"1h","subagentPromptCacheTtl":"1h"}"#,
        );
        let data = discover(&DiscoveryOptions {
            env: env(&[
                ("CLAUDE_CONFIG_DIR", &native_path(&w.claude)),
                ("FORCE_PROMPT_CACHING_5M", "1"),
                ("CLAUDE_CODE_PROMPT_CACHE_TTL", "1h"),
            ]),
            ..options(&w)
        })
        .unwrap();
        let root = |path: &Path| {
            let path = canonical(path);
            data.profiles.iter().find(|p| p.root == path).unwrap()
        };
        assert_eq!(root(&w.claude).ttl.main.value, Some(Ttl::FiveMinutes));
        assert_eq!(
            root(&w.claude).ttl.main.owner.to_string(),
            "FORCE_PROMPT_CACHING_5M"
        );
        assert_eq!(root(&other).ttl.main.value, Some(Ttl::OneHour));
        assert_eq!(root(&other).ttl.main.reason, "current user/managed setting");
    }

    #[test]
    fn defaults_pretend_user_files_and_setting_variables_away_but_keep_policy() {
        let w = Workspace::new();
        write(
            w.claude.join("settings.json"),
            r#"{"promptCacheTtl":"5m","permissions":{"deny":["WebFetch","WebSearch"]}}"#,
        );
        write(
            w.codex.join("config.toml"),
            "service_tier = 'fast'\n[mcp_servers.docs]\ncommand = 'docs'\nenabled = false\n[mcp_servers.kit]\ncommand = 'kit'\nenabled_tools = ['a']\n",
        );
        // The system allowlist keeps tool b of kit off whatever the user's files say.
        write(
            w.home.join("system.toml"),
            "[mcp_servers.kit]\nenabled_tools = ['a']\n",
        );
        // A --profile selection would leave speed unresolved; a default user makes none.
        write(w.codex.join("work.config.toml"), "service_tier = 'fast'\n");
        write(
            w.managed_settings_file(),
            r#"{"subagentPromptCacheTtl":"1h","permissions":{"deny":["WebSearch"]}}"#,
        );
        let mut o = options(&w);
        o.env = env(&[
            ("CLAUDE_CONFIG_DIR", &native_path(&w.claude)),
            ("CLAUDE_CODE_PROMPT_CACHE_TTL", "5m"),
        ]);
        o.pretend_defaults();
        assert_eq!(
            o.env.keys().collect::<Vec<_>>(),
            [&"CLAUDE_CONFIG_DIR".to_string()]
        );
        let data = discover(&o).unwrap();
        let claude = claude(&data);
        assert_eq!(claude.ttl.main.value, None);
        // Managed policy still sets what it sets.
        assert_eq!(claude.ttl.subagent.value, Some(Ttl::OneHour));
        assert!(claude.switched_off.is_empty());
        assert_eq!(
            claude
                .pretended_on
                .iter()
                .map(|(_, k)| crate::defaults::switch_name(k))
                .collect::<Vec<_>>(),
            ["WebFetch tool"]
        );
        let codex = data
            .profiles
            .iter()
            .find(|p| p.harness == Harness::Codex)
            .unwrap();
        // The servers stay declared, and on, with every tool.
        assert_eq!(codex.mcp_servers, ["docs", "kit"]);
        assert!(codex.switched_off.is_empty());
        let tool = |name: &str| Control {
            path: vec!["mcp_servers".into(), "kit".into(), "disabled_tools".into()],
            value: ControlValue::Text(name.into()),
            append: true,
        };
        let policy = |t| {
            codex
                .policy_off
                .iter()
                .any(|(_, k)| crate::defaults::covers(k, &tool(t)))
        };
        assert_eq!((policy("a"), policy("b")), (false, true));
        let on: Vec<&[String]> = codex
            .pretended_on
            .iter()
            .map(|(_, k)| k.path.as_slice())
            .collect();
        assert_eq!(
            on,
            [
                ["mcp_servers", "docs", "enabled"],
                ["mcp_servers", "kit", "enabled_tools"]
            ]
        );
        assert_eq!(
            codex.speed.as_ref().unwrap().value.as_deref(),
            Some("standard")
        );
        // Where requests went decides how they are priced, from the shell or the file.
        for (shell, file, provider) in [
            (Some("CLAUDE_CODE_USE_BEDROCK"), "{}", "amazon-bedrock"),
            (
                None,
                r#"{"env":{"CLAUDE_CODE_USE_VERTEX":"1","CLAUDE_CODE_PROMPT_CACHE_TTL":"1h"}}"#,
                "google-vertex-anthropic",
            ),
        ] {
            write(w.claude.join("settings.json"), file);
            let mut o = options(&w);
            o.env = env(&[("CLAUDE_CONFIG_DIR", &native_path(&w.claude))]);
            if let Some(variable) = shell {
                o.env.insert(variable.into(), "1".into());
            }
            o.pretend_defaults();
            let data = discover(&o).unwrap();
            let profile = super::tests::claude(&data);
            assert_eq!(profile.provider.as_deref(), Some(provider));
            assert_eq!(profile.ttl.main.value, Some(Ttl::FiveMinutes), "{provider}");
        }
    }

    #[test]
    fn defaults_restore_project_named_profile_and_mcp_state_switches() {
        let w = Workspace::new();
        let repo = w.home.join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        write(
            repo.join(".claude/settings.json"),
            r#"{"permissions":{"deny":["WebFetch"]}}"#,
        );
        // A project layer that turns a server back on sets nothing a default user has.
        write(
            repo.join(".codex/config.toml"),
            "[mcp_servers.docs]\ncommand = 'docs'\nenabled = true\n",
        );
        write(
            w.codex.join("config.toml"),
            "[mcp_servers.docs]\ncommand = 'docs'\n",
        );
        write(
            w.codex.join("work.config.toml"),
            "[mcp_servers.docs]\nenabled = false\n[mcp_servers.lint]\ncommand = 'lint'\nenabled = false\n",
        );
        let state = claude(&discover(&options(&w)).unwrap())
            .claude_config
            .clone()
            .unwrap();
        // /mcp turned two servers off in the repo; policy denies one's tools by wildcard.
        write(
            &state,
            &serde_json::json!({"projects": {native_path(&repo): {"disabledMcpServers": ["notes", "blocked"]}}})
                .to_string(),
        );
        write(
            w.managed_settings_file(),
            r#"{"permissions":{"deny":["mcp__blocked__*"]}}"#,
        );
        let mut o = options(&w);
        o.pretend_defaults();
        let restored = |t3: bool| {
            let mut d = discover(&o).unwrap();
            for p in &mut d.profiles {
                p.t3 = t3.then(|| crate::model::T3Instance {
                    state: String::new(),
                    instance: "synthetic".into(),
                    enabled: true,
                    idle_mode: crate::model::T3IdleMode::Off,
                    idle_owner: SettingOwner::default(),
                    settings_unresolved: false,
                    limitations: vec![],
                    env: None,
                    inherited_window: true,
                    environment: vec![],
                    retained_since: None,
                });
            }
            let requests: Vec<Request> =
                d.profiles.iter().map(|p| request(p, Some(&repo))).collect();
            discover_claude_controls(&o, &mut d.profiles, &requests).unwrap();
            codex_controls(&o, &mut d.profiles, &requests).unwrap();
            let names = |harness| {
                let p = d.profiles.iter().find(|p| p.harness == harness).unwrap();
                p.pretended_on
                    .iter()
                    .map(|(_, k)| crate::defaults::switch_name(k))
                    .collect::<Vec<_>>()
            };
            let codex = d
                .profiles
                .iter()
                .find(|p| p.harness == Harness::Codex)
                .unwrap();
            (
                names(Harness::Claude),
                names(Harness::Codex),
                codex.outranking_files.clone(),
            )
        };
        for t3 in [false, true] {
            let (claude, codex, outranking) = restored(t3);
            assert_eq!(claude, ["WebFetch tool", "MCP server notes"], "t3 {t3}");
            // Only the server the main file declares is a default user's.
            assert_eq!(codex, ["MCP server docs"], "t3 {t3}");
            assert!(outranking.is_empty(), "{outranking:?}");
        }
    }

    // Managed TTL controls retain the managed owner and API-key presence leaves billing unknown.
    #[test]
    fn managed_ttl_controls_keep_the_managed_owner() {
        let w = Workspace::new();
        let managed = native_path(w.managed_settings_file());
        write(w.claude.join("settings.json"), r#"{"promptCacheTtl":"5m"}"#);
        write(&managed, r#"{"promptCacheTtl":"1h"}"#);
        let profile = claude(&discover(&options(&w)).unwrap()).clone();
        assert_eq!(profile.ttl.main.value, Some(Ttl::OneHour));
        assert_eq!(
            profile.ttl.main.owner.to_string(),
            format!("{managed}:promptCacheTtl")
        );
        write(&managed, r#"{"env":{"FORCE_PROMPT_CACHING_5M":"1"}}"#);
        let profile = claude(&discover(&options(&w)).unwrap()).clone();
        assert_eq!(profile.ttl.main.value, Some(Ttl::FiveMinutes));
        assert_eq!(
            profile.ttl.main.owner.to_string(),
            format!("{managed}:env.FORCE_PROMPT_CACHING_5M")
        );
        write(&managed, "{}");
        write(w.claude.join("settings.json"), "{}");
        let data = discover(&DiscoveryOptions {
            env: env(&[("ANTHROPIC_API_KEY", "SYNTHETIC_TEST_KEY")]),
            ..options(&w)
        })
        .unwrap();
        assert_eq!(claude(&data).ttl.main.value, None);
        assert_eq!(claude(&data).ttl.subagent.value, Some(Ttl::FiveMinutes));
    }

    // Automatic discovery ignores a symlinked Claude config file.
    #[cfg(unix)]
    #[test]
    fn symlinked_config_files_are_not_profiles() {
        let w = Workspace::new();
        let file = w.home.join("account.json");
        write(&file, "{}");
        std::os::unix::fs::symlink(&file, w.home.join(".claude.json")).unwrap();
        assert_eq!(discover(&options(&w)).unwrap().profiles.len(), 2);
        let error = discover(&DiscoveryOptions {
            claude_dirs: vec![native_path(&file)],
            ..options(&w)
        })
        .unwrap_err();
        assert_eq!(error.message, "selected root is missing or inaccessible");
    }

    // Managed file locations match the supported host platforms.
    #[test]
    fn managed_file_locations_match_platforms() {
        assert_eq!(
            managed_settings_path("macos"),
            "/Library/Application Support/ClaudeCode/managed-settings.json"
        );
        assert_eq!(
            managed_settings_path("linux"),
            "/etc/claude-code/managed-settings.json"
        );
        assert_eq!(
            managed_settings_path("windows"),
            "C:\\Program Files\\ClaudeCode\\managed-settings.json"
        );
    }

    // Shared directories are read once, preserve profile aliases, and include nested subagents.
    #[cfg(unix)]
    #[test]
    fn shared_directories_are_snapshotted_once_and_explicit_roots_exclude_others() {
        let w = Workspace::new();
        let alternate = w.home.join(".claude-work");
        fs::create_dir_all(&alternate).unwrap();
        std::os::unix::fs::symlink(w.claude.join("projects"), alternate.join("projects")).unwrap();
        write(
            alternate.join("settings.json"),
            r#"{"promptCacheTtl":"1h"}"#,
        );
        w.fixture(w.claude.join("projects/project/main.jsonl"), "claude.jsonl");
        write(
            w.claude.join("projects/project/main/subagents/agent.jsonl"),
            "{}\n",
        );
        let data = discover(&options(&w)).unwrap();
        assert_eq!(data.snapshots.len(), 2);
        assert!(data.snapshots.iter().all(|s| s.profiles.len() == 2));
        let selected = discover(&DiscoveryOptions {
            claude_dirs: vec![native_path(&alternate)],
            ..options(&w)
        })
        .unwrap();
        assert_eq!(selected.profiles.len(), 1);
        assert!(
            selected
                .roots
                .iter()
                .any(|r| r.path == native_path(&w.claude)
                    && r.status == RootState::Excluded
                    && r.origin == RootOrigin::Default)
        );
        assert_eq!(selected.profiles[0].ttl.main.value, Some(Ttl::OneHour));
    }

    // All lengths freeze before reading, and a shrunk snapshot fails.
    #[test]
    fn lengths_freeze_at_discovery_and_missing_explicit_roots_fail() {
        let w = Workspace::new();
        let file = w.claude.join("projects/project/active.jsonl");
        write(
            &file,
            "{\"type\":\"custom-title\"}\n{\"private\":\"SYNTHETIC",
        );
        let data = discover(&options(&w)).unwrap();
        let snapshot = &data.snapshots[0];
        let size = fs::metadata(&file).unwrap().len();
        assert_eq!(snapshot.bytes, size);
        assert_eq!((snapshot.lines, snapshot.deferred_bytes), (0, 0));
        assert_eq!(snapshot.file, canonical(&file));
        fs::write(&file, "{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n").unwrap();
        assert_eq!(snapshot.bytes, size);
        let absent = w.home.join("absent");
        let error = discover(&DiscoveryOptions {
            claude_dirs: vec![native_path(&absent)],
            ..options(&w)
        })
        .unwrap_err();
        assert_eq!(error.message, "selected root is missing or inaccessible");
        assert_eq!(&*error.location.unwrap().file, native_path(&absent));
    }

    #[cfg(unix)]
    #[test]
    fn walks_skip_loops_dedupe_links_and_sort_by_utf16() {
        let w = Workspace::new();
        let project = w.claude.join("projects/project");
        for name in [
            "b.jsonl",
            "a.jsonl",
            "\u{ff21}.jsonl",
            "\u{1f600}.jsonl",
            "notes.txt",
        ] {
            write(project.join(name), "{}\n");
        }
        write(project.join("sub/c.jsonl"), "{}\n");
        std::os::unix::fs::symlink(project.join("a.jsonl"), project.join("link.jsonl")).unwrap();
        fs::hard_link(project.join("b.jsonl"), project.join("hard.jsonl")).unwrap();
        std::os::unix::fs::symlink("..", project.join("sub/loop")).unwrap();
        let data = discover(&options(&w)).unwrap();
        let names: Vec<&str> = data
            .snapshots
            .iter()
            .map(|s| s.file.rsplit('/').next().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "a.jsonl",
                "b.jsonl",
                "c.jsonl",
                "\u{1f600}.jsonl",
                "\u{ff21}.jsonl"
            ]
        );
        std::os::unix::fs::symlink(project.join("absent"), project.join("dangling.jsonl")).unwrap();
        let error = discover(&options(&w)).unwrap_err();
        assert_eq!(error.message, "cannot snapshot selected history");
    }

    // Discovery retains only whitelisted compaction controls and malformed selected limits fail.
    #[test]
    fn discovery_keeps_whitelisted_compaction_controls_and_rejects_malformed_limits() {
        let w = Workspace::new();
        write(
            w.claude.join("settings.json"),
            r#"{"modelSettings":{"claude-opus-5-5":{"autoCompactWindow":400000,"privateText":"PRIVATE"}}}"#,
        );
        write(
            w.codex.join("config.toml"),
            "model_auto_compact_token_limit = 240000\nmodel_auto_compact_token_limit_scope = 'body_after_prefix'\n",
        );
        let data = discover(&options(&w)).unwrap();
        assert_eq!(
            crate::controls::window_control(&claude(&data).compaction, Some("claude-opus-5-5"))
                .value,
            Some(400_000)
        );
        let codex = data
            .profiles
            .iter()
            .find(|p| p.harness == Harness::Codex)
            .unwrap();
        assert_eq!(codex.compaction.default.value, Some(240_000));
        assert!(!codex.compaction.default.applicable);
        assert!(!format!("{:?}", data.profiles).contains("PRIVATE"));
        write(
            w.codex.join("config.toml"),
            "model_auto_compact_token_limit = 'bad'\n",
        );
        let error = discover(&options(&w)).unwrap_err();
        assert_eq!(error.message, "invalid compaction token limit");
        write(w.codex.join("config.toml"), "");
        write(
            w.claude.join("settings.json"),
            r#"{"modelSettings":{"opus[1m]":null}}"#,
        );
        let error = discover(&options(&w)).unwrap_err();
        assert_eq!(error.message, "invalid per-model settings");
    }

    #[test]
    fn a_turn_end_threshold_another_file_can_set_is_unresolved() {
        let w = Workspace::new();
        let config = w.codex.join("config.toml");
        let key = TURN_END_KEY;
        let resolve = || {
            let mut d = discover(&options(&w)).unwrap();
            let codex = |d: &Discovery| {
                d.profiles
                    .iter()
                    .find(|p| p.harness == Harness::Codex)
                    .unwrap()
                    .clone()
            };
            let r = {
                let mut built = request(&codex(&d), Some(&w.home.join("repo")));
                built.harness = Harness::Codex;
                built
            };
            codex_controls(&options(&w), &mut d.profiles, std::slice::from_ref(&r)).unwrap();
            codex(&d).turn_end.unwrap()
        };
        let unset = resolve();
        assert_eq!(
            (unset.percent, unset.unset, &unset.unresolved),
            (0, true, &None)
        );
        write(&config, &format!("{key} = 60\n"));
        let set = resolve();
        assert_eq!(
            (set.percent, set.unset, &set.unresolved),
            (60, false, &None)
        );
        assert_eq!(
            set.owner.to_string(),
            format!("{}:{key}", canonical(&config))
        );

        // A table of profiles, a named profile's file and a project's config can each set it.
        write(
            &config,
            &format!("{key} = 60\n[profiles.work]\n{key} = 80\n"),
        );
        assert!(resolve().unresolved.unwrap().contains(":profiles.work"));
        write(&config, &format!("{key} = 60\n"));
        let named = w.codex.join("work.config.toml");
        write(&named, &format!("{key} = 80\n"));
        assert!(resolve().unresolved.unwrap().contains("work.config.toml"));
        fs::remove_file(&named).unwrap();
        let project = w.home.join("repo/.codex/config.toml");
        fs::create_dir_all(w.home.join("repo/.git")).unwrap();
        write(&project, &format!("{key} = 80\n"));
        let suffix = Path::new("repo").join(".codex").join("config.toml");
        assert!(
            resolve()
                .unresolved
                .unwrap()
                .contains(&*suffix.to_string_lossy())
        );
        fs::remove_file(&project).unwrap();
        assert_eq!(resolve().unresolved, None);

        write(&config, &format!("{key} = 101\n"));
        let error = discover(&options(&w)).unwrap_err();
        assert_eq!(error.message, "invalid turn-end compaction threshold");
    }

    #[test]
    fn a_codex_project_config_that_cannot_be_parsed_leaves_its_project_unresolved() {
        let w = Workspace::new();
        let repo = w.home.join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        let project = repo.join(".codex/config.toml");
        write(
            &project,
            "<<<<<<< HEAD\nmodel = \"a\"\n=======\n>>>>>>> branch\n",
        );
        let file = native_path(&project);
        for defaults in [false, true] {
            let mut o = options(&w);
            o.defaults = defaults;
            let mut d = discover(&o).unwrap();
            let codex = |d: &Discovery| {
                d.profiles
                    .iter()
                    .find(|p| p.harness == Harness::Codex)
                    .unwrap()
                    .clone()
            };
            let mut main = request(&codex(&d), Some(&repo));
            main.harness = Harness::Codex;
            let mut subagent = main.clone();
            subagent.agent = Agent::Subagent;
            let requests = [main, subagent];
            codex_controls(&o, &mut d.profiles, &requests).unwrap();
            crate::subagents::discover(&o, &mut d.profiles, &requests, &[]).unwrap();
            let p = codex(&d);
            assert_eq!(p.unreadable_project_files, vec![file.clone()]);
            assert!(p.outranking_files.is_empty());
            let cwd = native_path(&repo);
            let speed = &p.speed_directories.as_ref().unwrap()[&cwd];
            assert!(!speed.resolved && speed.reason.contains(&file));
            assert!(
                p.background_directories[&cwd]
                    .iter()
                    .all(|c| c.value.is_none())
            );
            assert!(
                p.agents.directories[&cwd]
                    .unresolved
                    .as_ref()
                    .unwrap()
                    .contains(&file)
            );
            assert!(p.turn_end.unwrap().unresolved.unwrap().contains(&file));
            assert!(p.effort.unwrap().unresolved.unwrap().contains(&file));
        }
        // The user's own file still fails.
        write(w.codex.join("config.toml"), "<<<<<<< HEAD\n");
        assert!(discover(&options(&w)).is_err());
    }

    // Active-profile environment, managed policy and current project ownership suppress stale preferences.
    #[test]
    fn environment_managed_policy_and_project_ownership_suppress_fast_preferences() {
        let w = Workspace::new();
        let managed = native_path(w.managed_settings_file());
        write(
            w.claude.join("settings.json"),
            r#"{"model":"opus","fastMode":true}"#,
        );
        let shell = discover(&DiscoveryOptions {
            env: env(&[
                ("CLAUDE_CONFIG_DIR", &native_path(&w.claude)),
                ("CLAUDE_CODE_DISABLE_FAST_MODE", "1"),
            ]),
            ..options(&w)
        })
        .unwrap();
        let speed = claude(&shell).speed.as_ref().unwrap();
        assert_eq!(speed.value.as_deref(), Some("standard"));
        assert_eq!(speed.owner.to_string(), "CLAUDE_CODE_DISABLE_FAST_MODE");
        write(&managed, r#"{"fastMode":false}"#);
        let data = discover(&options(&w)).unwrap();
        assert_eq!(
            claude(&data).speed.as_ref().unwrap().owner.to_string(),
            format!("{managed}:fastMode")
        );
        write(&managed, "{}");
        fs::create_dir_all(w.home.join(".git")).unwrap();
        let cwd = w.home.join(".claude-project");
        fs::create_dir_all(cwd.join(".claude")).unwrap();
        // A repository rooted at home keeps the local file at the session directory.
        let local = cwd.join(".claude/settings.local.json");
        write(&local, r#"{"fastMode":false}"#);
        let mut data = discover(&options(&w)).unwrap();
        let profile = claude(&data).clone();
        assert_eq!(
            profile.speed.as_ref().unwrap().value.as_deref(),
            Some("fast")
        );
        let requests = [request(&profile, Some(&cwd))];
        discover_claude_controls(&options(&w), &mut data.profiles, &requests).unwrap();
        let directory = &claude(&data).speed_directories.as_ref().unwrap()[&native_path(&cwd)];
        assert_eq!(directory.value.as_deref(), Some("standard"));
        assert_eq!(
            directory.owner.to_string(),
            format!("{}:fastMode", native_path(&local))
        );
    }

    // The skill card's bare install reaches Codex only through a home the installer selects,
    // which reads an empty CODEX_HOME as unset, as the shell's would be.
    #[test]
    fn an_empty_codex_home_reaches_no_skills_directory() {
        let w = Workspace::new();
        let custom = w.home.join("custom-codex");
        std::fs::create_dir_all(custom.join("sessions")).unwrap();
        std::fs::remove_dir_all(&w.codex).unwrap();
        let bare = |value: &str| {
            let env = Env::from_iter([("CODEX_HOME".to_string(), value.to_string())]);
            let data = discover(&DiscoveryOptions {
                env,
                codex_dirs: vec![native_path(&custom)],
                ..options(&w)
            })
            .unwrap();
            data.profiles[0].skill.as_ref().unwrap().default
        };
        assert!(!bare(""));
        assert!(bare(&native_path(&custom)));
        // Only a report's card looks, so other commands read no skills directory.
        let data = discover(&DiscoveryOptions {
            skills: false,
            ..options(&w)
        })
        .unwrap();
        assert!(data.profiles.iter().all(|p| p.skill.is_none()));
    }

    // Codex legacy/named profiles and project selection stay advisory; local requirements can block premium.
    #[test]
    fn codex_named_profiles_stay_advisory_and_requirements_block_premium() {
        let w = Workspace::new();
        let config = w.codex.join("config.toml");
        let requirements = w.home.join("requirements.toml");
        let options = DiscoveryOptions {
            codex_dirs: vec![native_path(&w.codex)],
            ..options(&w)
        };
        let speed = || {
            discover(&options).unwrap().profiles[0]
                .speed
                .clone()
                .unwrap()
        };
        write(
            &config,
            "model=\"gpt-6.1-sol\"\nservice_tier=\"fast\"\n[profiles.special]\nservice_tier=\"default\"",
        );
        assert!(!speed().resolved);
        write(&config, "model=\"gpt-6.1-sol\"\nservice_tier=\"fast\"");
        let named = w.codex.join("special.config.toml");
        write(&named, "service_tier=\"default\"");
        let advisory = speed();
        assert!(advisory.reason.contains("--profile selection"));
        assert_eq!(
            advisory.owner.to_string(),
            format!(
                "{}; {} (--profile selection unresolved)",
                canonical(&config),
                canonical(&named)
            )
        );
        fs::remove_file(&named).unwrap();
        write(&requirements, "[features]\nfast_mode=false");
        let blocked = speed();
        assert_eq!(blocked.value.as_deref(), Some("standard"));
        assert_eq!(
            blocked.owner.to_string(),
            format!("{}:features", native_path(&requirements))
        );
        write(&config, "model=\"gpt-6.1-sol\"\nservice_tier=\"ultrafast\"");
        write(&requirements, "[features]\nultrafast_mode=false");
        assert_eq!(speed().value.as_deref(), Some("standard"));
        write(&requirements, "[features]\nultrafast_mode=\"no\"");
        let error = discover(&options).unwrap_err();
        assert_eq!(error.message, "invalid required speed feature");
    }

    // Known distinct project controls get separate cards and nearest Codex scope remains advisory owner.
    #[test]
    fn nearest_codex_project_scope_owns_speed() {
        let w = Workspace::new();
        let root = w.home.join("repo");
        let nested = root.join("nested");
        fs::create_dir_all(root.join(".git")).unwrap();
        write(root.join(".codex/config.toml"), "service_tier=\"fast\"");
        let nearest = nested.join(".codex/config.toml");
        write(&nearest, "[models.new_thread]\nmodel = 'gpt-6.2-sol'");
        let options = DiscoveryOptions {
            codex_dirs: vec![native_path(&w.codex)],
            ..options(&w)
        };
        let mut data = discover(&options).unwrap();
        let profile = data.profiles[0].clone();
        let requests = [
            {
                let mut built = Request {
                    ..request(&profile, Some(&nested))
                };
                built.harness = Harness::Codex;
                built
            },
            request(&profile, None),
        ];
        codex_controls(&options, &mut data.profiles, &requests).unwrap();
        let directories = data.profiles[0].speed_directories.as_ref().unwrap();
        assert_eq!(directories.len(), 1);
        let directory = &directories[&native_path(&nested)];
        assert_eq!(directory.owner.to_string(), native_path(&nearest));
        assert_eq!(directory.value, None);
        assert_eq!(directory.replacement, profile.speed.unwrap().replacement);
    }

    #[test]
    fn billing_asks_only_for_a_root_with_a_transcript() {
        let w = Workspace::new();
        // Workspace leaves `projects` empty, so there is nothing to ask about.
        assert!(discover(&options(&w)).unwrap().billing_roots().is_empty());
        write(w.claude.join("projects/project/session.jsonl"), "");
        assert_eq!(
            discover(&options(&w)).unwrap().billing_roots(),
            vec![canonical(&w.claude)]
        );
    }

    // A custom ANTHROPIC_BASE_URL proxy is priced as the public Anthropic API.
    #[test]
    fn an_answered_billing_sets_only_an_unset_main_ttl_on_the_anthropic_api() {
        let w = Workspace::new();
        let answered = |settings: &str, billing| {
            write(w.claude.join("settings.json"), settings);
            let mut o = options(&w);
            o.billing.insert(canonical(&w.claude), billing);
            claude(&discover(&o).unwrap()).clone()
        };
        let p = answered("{}", Billing::Plan);
        assert_eq!(p.billing, Some(Billing::Plan));
        assert_eq!(p.ttl.main.value, Some(Ttl::OneHour));
        assert_eq!(p.ttl.main.reason, TTL_PLAN_DEFAULT);
        assert_eq!(p.ttl.subagent.value, Some(Ttl::FiveMinutes));
        let p = answered("{}", Billing::Api);
        assert_eq!(p.ttl.main.value, Some(Ttl::FiveMinutes));
        assert_eq!(p.ttl.main.reason, TTL_API_DEFAULT);
        // A setting outranks the default, and the answer still picks the default compared.
        let p = answered(r#"{"promptCacheTtl":"5m"}"#, Billing::Plan);
        assert_eq!(p.ttl.main.value, Some(Ttl::FiveMinutes));
        assert_eq!(p.ttl.main.reason, "current user/managed setting");
        assert_eq!(p.billing, Some(Billing::Plan));
        // A cloud provider bills per token, whatever was answered.
        let p = answered(r#"{"env":{"CLAUDE_CODE_USE_BEDROCK":"1"}}"#, Billing::Plan);
        assert_eq!(p.billing, None);
        assert_eq!(p.ttl.main.reason, "explicit cloud-provider billing default");
        // An answer for another root changes nothing.
        write(w.claude.join("settings.json"), "{}");
        let mut o = options(&w);
        o.billing.insert("/elsewhere".into(), Billing::Plan);
        let p = claude(&discover(&o).unwrap()).clone();
        assert_eq!((p.billing, p.ttl.main.value), (None, None));
        assert_eq!(p.ttl.main.reason, TTL_BILLING_UNKNOWN);
    }

    #[test]
    fn custom_base_urls_keep_the_public_provider_while_cloud_flags_set_one() {
        let w = Workspace::new();
        write(
            w.claude.join("settings.json"),
            r#"{"env":{"ANTHROPIC_BASE_URL":"https://proxy.invalid"}}"#,
        );
        assert_eq!(claude(&discover(&options(&w)).unwrap()).provider, None);
        write(
            w.claude.join("settings.json"),
            r#"{"env":{"CLAUDE_CODE_USE_VERTEX":"1"}}"#,
        );
        assert_eq!(
            claude(&discover(&options(&w)).unwrap()).provider.as_deref(),
            Some("google-vertex-anthropic")
        );
        let mut o = options(&w);
        o.env.insert("CLAUDE_CODE_USE_VERTEX".into(), "0".into());
        let d = discover(&o).unwrap();
        let p = claude(&d);
        assert_eq!(p.provider.as_deref(), Some("google-vertex-anthropic"));
        assert_eq!(p.background[0].value, Some(false));
        // Any true value selects a provider, as the advisor card reads it: Mantle is Bedrock, and
        // Claude Platform on AWS is Anthropic's API, billed by AWS rather than a plan.
        for (file, provider) in [
            (
                r#"{"env":{"CLAUDE_CODE_USE_BEDROCK":"true"}}"#,
                "amazon-bedrock",
            ),
            (
                r#"{"env":{"CLAUDE_CODE_USE_MANTLE":"1"}}"#,
                "amazon-bedrock",
            ),
            (
                r#"{"env":{"CLAUDE_CODE_USE_ANTHROPIC_AWS":"1"}}"#,
                "anthropic",
            ),
        ] {
            write(w.claude.join("settings.json"), file);
            let d = discover(&options(&w)).unwrap();
            let p = claude(&d);
            assert_eq!(p.provider.as_deref(), Some(provider), "{file}");
            assert_eq!(p.background[0].value, Some(false), "{file}");
            assert_eq!(p.ttl.main.value, Some(Ttl::FiveMinutes), "{file}");
        }
    }

    #[test]
    fn claude_background_uses_session_project_and_root_local_env_with_managed_precedence() {
        let w = Workspace::new();
        let root = w.home.join("repo");
        let nested = root.join("nested");
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::create_dir_all(&nested).unwrap();
        write(
            w.claude.join("settings.json"),
            r#"{"promptSuggestionEnabled":false,"env":{"CLAUDE_CODE_ENABLE_AWAY_SUMMARY":"0"}}"#,
        );
        // Shared project settings come from the session directory, not the git root.
        write(
            root.join(".claude/settings.json"),
            r#"{"promptSuggestionEnabled":false,"awaySummaryEnabled":false}"#,
        );
        let project = nested.join(".claude/settings.json");
        write(
            &project,
            r#"{"promptSuggestionEnabled":true,"env":{"CLAUDE_CODE_ENABLE_AWAY_SUMMARY":"1"},"secret":"SYNTHETIC_PRIVATE"}"#,
        );
        write(
            nested.join(".claude/settings.local.json"),
            r#"{"env":{"CLAUDE_CODE_GOAL_CHECKIN_MINUTES":"3"}}"#,
        );
        let local = root.join(".claude/settings.local.json");
        write(
            &local,
            r#"{"env":{"CLAUDE_CODE_GOAL_CHECKIN_MINUTES":"7","SECRET":"SYNTHETIC_PRIVATE"}}"#,
        );
        let mut o = options(&w);
        o.env
            .insert("CLAUDE_CODE_GOAL_CHECKIN_MINUTES".into(), "9".into());
        let mut d = discover(&o).unwrap();
        let r = {
            let mut built = Request {
                ..request(claude(&d), Some(&nested))
            };
            built.client = Some("cli".into());
            built
        };
        discover_claude_controls(
            &o,
            &mut d.profiles,
            &[r.clone(), {
                let mut built = Request { ..r.clone() };
                built.cwd = None;
                built
            }],
        )
        .unwrap();
        let p = claude(&d);
        let c = &p.background_directories[&native_path(&nested)];
        assert_eq!(c[0].value, Some(true));
        assert_eq!(
            c[0].owner.to_string(),
            format!("{}:promptSuggestionEnabled", native_path(&project))
        );
        assert_eq!(c[1].value, Some(true));
        assert_eq!(
            c[1].off_file.as_deref(),
            Some(native_path(&project).as_str())
        );
        assert_eq!(
            c[1].off,
            "\"env\": {\"CLAUDE_CODE_ENABLE_AWAY_SUMMARY\": \"0\"}"
        );
        #[cfg(unix)]
        assert_eq!(
            (c[2].value, c[2].off_file.as_deref()),
            (Some(true), Some(native_path(&local).as_str()))
        );
        #[cfg(windows)]
        assert_eq!(c[2].value, Some(true));
        assert!(
            p.background_directories[""]
                .iter()
                .all(|c| c.value.is_none())
        );
        assert!(!format!("{p:?}").contains("SYNTHETIC_PRIVATE"));
        write(
            w.managed_settings_file(),
            r#"{"env":{"CLAUDE_CODE_ENABLE_AWAY_SUMMARY":"0","CLAUDE_CODE_GOAL_CHECKIN_MINUTES":"0"}}"#,
        );
        discover_claude_controls(&o, &mut d.profiles, std::slice::from_ref(&r)).unwrap();
        let c = &claude(&d).background_directories[&native_path(&nested)];
        assert_eq!((c[1].value, c[2].value), (Some(false), Some(false)));
        assert_eq!(
            c[2].off_file.as_deref(),
            Some(native_path(w.managed_settings_file()).as_str())
        );
        let hosted = {
            let mut built = Request { ..r.clone() };
            built.client = Some("desktop".into());
            built
        };
        discover_claude_controls(&o, &mut d.profiles, std::slice::from_ref(&hosted)).unwrap();
        let c = &claude(&d).background_requests[&*hosted.id];
        assert!(c.iter().all(|c| c.value.is_none()));
        assert!(c[0].reason.contains("launch precedence"));
        assert_eq!(c[0].scope.as_deref(), Some("launch environment conflict"));
    }

    #[test]
    fn claude_session_uncertainty_does_not_change_other_requests_at_the_same_directory() {
        let w = Workspace::new();
        let a = w.home.join("a");
        let b = w.home.join("b");
        fs::create_dir_all(a.join(".git")).unwrap();
        fs::create_dir_all(b.join(".git")).unwrap();
        write(
            w.claude.join("settings.json"),
            r#"{"env":{"CLAUDE_CODE_ENABLE_AWAY_SUMMARY":"0"}}"#,
        );
        let mut o = options(&w);
        o.env
            .insert("CLAUDE_CODE_ENABLE_AWAY_SUMMARY".into(), "1".into());
        let mut d = discover(&o).unwrap();
        let p = claude(&d);
        let requests: Vec<Request> = [
            ("stable", &b, Some("cli")),
            ("moving", &a, Some("cli")),
            ("moving", &b, Some("cli")),
            ("moving", &b, Some("cli")),
            ("moving", &a, Some("cli")),
            ("older", &b, None),
            ("hosted", &b, Some("desktop")),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, (session, cwd, client))| {
            let mut built = Request {
                id: format!("r{i}").into(),
                time: i as i64,
                ..request(p, Some(cwd))
            };
            built.session = session.into();
            built.client = client.map(crate::model::Text::from);
            built
        })
        .collect();
        discover_claude_controls(&o, &mut d.profiles, &requests).unwrap();
        let p = claude(&d);
        assert_eq!(
            p.background_directories[&native_path(&b)][1].value,
            Some(false)
        );
        assert!(!p.background_requests.contains_key("r0"));
        assert!(!p.background_requests.contains_key("r1"));
        for i in 2..7 {
            assert_eq!(
                p.background_requests[format!("r{i}").as_str()][1].value,
                None
            );
        }
        assert!(p.background_requests["r4"][1].reason.contains("carry-over"));
        assert_eq!(
            p.background_requests["r4"][1].scope.as_deref(),
            Some("working directory changed")
        );
        // A resolved control has no scope to name.
        assert_eq!(p.background_directories[&native_path(&b)][1].scope, None);
        assert!(
            p.background_requests["r5"][1]
                .reason
                .contains("recorded client")
        );
    }

    #[cfg(unix)]
    #[test]
    fn claude_home_repository_exception_compares_canonical_paths() {
        let w = Workspace::new();
        let alias = w.home.join("home-alias");
        std::os::unix::fs::symlink(&w.home, &alias).unwrap();
        fs::create_dir_all(w.home.join(".git")).unwrap();
        let nested = alias.join("nested");
        fs::create_dir_all(&nested).unwrap();
        write(
            w.home.join(".claude/settings.local.json"),
            r#"{"awaySummaryEnabled":false}"#,
        );
        let local = nested.join(".claude/settings.local.json");
        write(&local, r#"{"awaySummaryEnabled":true}"#);
        let o = options(&w);
        let mut d = discover(&o).unwrap();
        let r = request(claude(&d), Some(&nested));
        discover_claude_controls(&o, &mut d.profiles, &[r]).unwrap();
        let c = &claude(&d).background_directories[&native_path(&nested)][1];
        assert_eq!(c.value, Some(true));
        assert_eq!(c.off_file.as_deref(), Some(native_path(&local).as_str()));
    }

    #[cfg(unix)]
    #[test]
    fn inaccessible_recorded_scopes_fail_instead_of_returning_a_partial_report() {
        let w = Workspace::new();
        let cwd = w.home.join("loop");
        std::os::unix::fs::symlink(&cwd, &cwd).unwrap();
        let o = options(&w);
        let mut d = discover(&o).unwrap();
        let r = request(claude(&d), Some(&cwd));
        let error = discover_claude_controls(&o, &mut d.profiles, &[r]).unwrap_err();
        assert_eq!(error.message, "cannot inspect working directory");
        let p = d
            .profiles
            .iter()
            .find(|p| p.harness == Harness::Codex)
            .unwrap();
        let r = request(p, Some(&cwd));
        let error = codex_controls(&o, &mut d.profiles, &[r]).unwrap_err();
        assert_eq!(error.message, "cannot inspect working directory");
    }

    #[cfg(unix)]
    #[test]
    fn claude_worktree_local_file_belongs_to_main_checkout() {
        let w = Workspace::new();
        let main = w.home.join("main");
        let work = w.home.join("worktree");
        fs::create_dir_all(main.join(".git/worktrees/branch")).unwrap();
        fs::create_dir_all(&work).unwrap();
        write(
            work.join(".git"),
            &format!(
                "gitdir: {}\n",
                native_path(main.join(".git/worktrees/branch"))
            ),
        );
        write(main.join(".git/worktrees/branch/commondir"), "../..\n");
        let local = main.join(".claude/settings.local.json");
        write(&local, r#"{"awaySummaryEnabled":false}"#);
        write(
            work.join(".claude/settings.local.json"),
            r#"{"awaySummaryEnabled":true}"#,
        );
        let mut d = discover(&options(&w)).unwrap();
        let r = request(claude(&d), Some(&work));
        discover_claude_controls(&options(&w), &mut d.profiles, &[r]).unwrap();
        let c = &claude(&d).background_directories[&native_path(&work)][1];
        assert_eq!(c.value, Some(false));
        assert_eq!(c.off_file.as_deref(), Some(native_path(&local).as_str()));
        assert_eq!(
            fs::read_to_string(&local).unwrap(),
            r#"{"awaySummaryEnabled":false}"#
        );
    }

    #[cfg(unix)]
    #[test]
    fn claude_submodule_worktree_keeps_local_file_in_place() {
        let w = Workspace::new();
        let module = w.home.join("super/.git/modules/sub");
        let work = w.home.join("worktree");
        fs::create_dir_all(module.join("worktrees/branch")).unwrap();
        fs::create_dir_all(&work).unwrap();
        write(
            work.join(".git"),
            &format!("gitdir: {}\n", native_path(module.join("worktrees/branch"))),
        );
        write(module.join("worktrees/branch/commondir"), "../..\n");
        write(
            work.join(".claude/settings.local.json"),
            r#"{"awaySummaryEnabled":false}"#,
        );
        let mut d = discover(&options(&w)).unwrap();
        let r = request(claude(&d), Some(&work));
        discover_claude_controls(&options(&w), &mut d.profiles, &[r]).unwrap();
        let c = &claude(&d).background_directories[&native_path(&work)][1];
        assert_eq!(c.value, Some(false));
        let local = work.join(".claude/settings.local.json");
        assert_eq!(c.off_file.as_deref(), Some(native_path(&local).as_str()));
    }

    #[test]
    fn codex_project_boundaries_and_profile_selection_preserve_known_and_unknown_owners() {
        let w = Workspace::new();
        let root = w.home.join("repo");
        let cwd = root.join("nested");
        fs::create_dir_all(root.join(".boundary")).unwrap();
        write(
            root.join(".codex/config.toml"),
            "[tui]\nauto_recap = false\n",
        );
        write(cwd.join(".codex/config.toml"), "[tui]\nauto_recap = true\n");
        write(
            w.codex.join("quiet.config.toml"),
            "[tui]\nauto_recap = false\n",
        );
        write(
            w.codex.join("config.toml"),
            &format!(
                "project_root_markers = ['.boundary']\n[projects.{}]\ntrust_level = 'trusted'\n",
                serde_json::to_string(&native_path(&root)).unwrap()
            ),
        );
        let mut d = discover(&options(&w)).unwrap();
        let p = d
            .profiles
            .iter()
            .find(|p| p.harness == Harness::Codex)
            .unwrap();
        let r = {
            let mut built = Request {
                ..request(p, Some(&cwd))
            };
            built.harness = Harness::Codex;
            built
        };
        codex_controls(&options(&w), &mut d.profiles, std::slice::from_ref(&r)).unwrap();
        let p = d
            .profiles
            .iter()
            .find(|p| p.harness == Harness::Codex)
            .unwrap();
        // Trusted project overrides rank above every unobserved named profile's recap value.
        let c = &p.background_directories[&native_path(&cwd)][0];
        assert_eq!(c.value, Some(true));
        assert_eq!(
            c.off_file.as_deref(),
            Some(native_path(cwd.join(".codex/config.toml")).as_str())
        );
        write(
            w.codex.join("quiet.config.toml"),
            "project_root_markers = []\n",
        );
        codex_controls(&options(&w), &mut d.profiles, std::slice::from_ref(&r)).unwrap();
        let p = d
            .profiles
            .iter()
            .find(|p| p.harness == Harness::Codex)
            .unwrap();
        assert_eq!(p.background_directories[&native_path(&cwd)][0].value, None);
        fs::remove_file(w.codex.join("quiet.config.toml")).unwrap();
        // Empty root markers stop at cwd, including trust selection.
        write(
            w.codex.join("config.toml"),
            &format!(
                "project_root_markers = []\n[projects.{}]\ntrust_level = 'trusted'\n",
                serde_json::to_string(&native_path(&cwd)).unwrap()
            ),
        );
        codex_controls(&options(&w), &mut d.profiles, std::slice::from_ref(&r)).unwrap();
        let p = d
            .profiles
            .iter()
            .find(|p| p.harness == Harness::Codex)
            .unwrap();
        assert_eq!(
            p.background_directories[&native_path(&cwd)][0].value,
            Some(true)
        );
        // A worktree's .git file is a boundary, even inside a different trusted checkout.
        write(cwd.join(".git"), "gitdir: ../elsewhere\n");
        write(
            w.codex.join("config.toml"),
            &format!(
                "[projects.{}]\ntrust_level = 'trusted'\n",
                serde_json::to_string(&native_path(&root)).unwrap()
            ),
        );
        codex_controls(&options(&w), &mut d.profiles, std::slice::from_ref(&r)).unwrap();
        let p = d
            .profiles
            .iter()
            .find(|p| p.harness == Harness::Codex)
            .unwrap();
        assert_eq!(
            p.background_directories[&native_path(&cwd)][0].value,
            None,
            "parent checkout trust is not worktree trust"
        );
        write(
            w.codex.join("config.toml"),
            "profile = 'quiet'\n[profiles.quiet.tui]\nauto_recap = false\n",
        );
        codex_controls(&options(&w), &mut d.profiles, std::slice::from_ref(&r)).unwrap();
        let p = d
            .profiles
            .iter()
            .find(|p| p.harness == Harness::Codex)
            .unwrap();
        assert_eq!(p.background[0].value, None);
        assert!(p.background[0].reason.contains("legacy profile"));
    }

    #[test]
    fn outranking_files_hold_project_and_named_profile_layers_but_not_the_user_file() {
        let w = Workspace::new();
        let repo = w.home.join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        write(repo.join(".codex/config.toml"), "[features]\napps = true\n");
        write(
            repo.join(".claude/settings.json"),
            r#"{"enableArtifact": true}"#,
        );
        write(
            w.claude.join("settings.json"),
            r#"{"enableArtifact": true}"#,
        );
        let trust = |level: &str| {
            format!(
                "[projects.{}]\ntrust_level = '{level}'\n",
                serde_json::to_string(&native_path(&repo)).unwrap()
            )
        };
        write(w.codex.join("config.toml"), &trust("untrusted"));
        let outranking = |harness: Harness| {
            let mut d = discover(&options(&w)).unwrap();
            let p = d.profiles.iter().find(|p| p.harness == harness).unwrap();
            let requests: Vec<Request> = [&repo, &w.home]
                .into_iter()
                .map(|cwd| {
                    let mut r = request(p, Some(cwd.as_path()));
                    r.harness = harness;
                    r
                })
                .collect();
            discover_claude_controls(&options(&w), &mut d.profiles, &requests).unwrap();
            codex_controls(&options(&w), &mut d.profiles, &requests).unwrap();
            let p = d.profiles.iter().find(|p| p.harness == harness).unwrap();
            p.outranking_files.clone()
        };
        // A session in the home reads the user's own file, which never outranks itself.
        assert_eq!(
            outranking(Harness::Claude),
            [native_path(repo.join(".claude/settings.json"))]
        );
        // An untrusted project's layer is not read.
        assert!(outranking(Harness::Codex).is_empty());
        // A named profile that trusts it can apply it, so both may outrank the user file.
        write(w.codex.join("work.config.toml"), &trust("trusted"));
        assert_eq!(
            outranking(Harness::Codex),
            [
                native_path(w.codex.join("work.config.toml")),
                native_path(repo.join(".codex/config.toml")),
            ]
        );
    }

    #[test]
    fn codex_instruction_budget_reads_system_config_and_flags_other_layers() {
        let w = Workspace::new();
        let root = w.home.join("repo");
        fs::create_dir_all(root.join(".git")).unwrap();
        write(w.home.join("system.toml"), "project_doc_max_bytes = 8192\n");
        write(w.codex.join("config.toml"), "model = 'gpt-5'\n");
        let budget = |d: &Discovery| {
            let p = d
                .profiles
                .iter()
                .find(|p| p.harness == Harness::Codex)
                .unwrap();
            (
                p.settings.get("project_doc_max_bytes").cloned(),
                p.instruction_budget_unresolved.clone(),
            )
        };
        let file = |d: &Discovery| {
            d.profiles
                .iter()
                .find(|p| p.harness == Harness::Codex)
                .unwrap()
                .instruction_budget_file
                .clone()
        };
        let mut d = discover(&options(&w)).unwrap();
        assert_eq!(budget(&d).0, Some(Scalar::Number(8192.0)));
        assert_eq!(file(&d), Some(native_path(w.home.join("system.toml"))));
        // The user's own value replaces the system's.
        write(
            w.codex.join("config.toml"),
            "project_doc_max_bytes = 65536\n",
        );
        d = discover(&options(&w)).unwrap();
        assert_eq!(budget(&d).0, Some(Scalar::Number(65536.0)));
        assert_eq!(file(&d), Some(native_path(w.codex.join("config.toml"))));
        let id = d
            .profiles
            .iter()
            .find(|p| p.harness == Harness::Codex)
            .unwrap()
            .id
            .clone();
        let req = {
            let mut built = Request { ..make_request() };
            built.harness = Harness::Codex;
            built.profiles = vec![id].into();
            built.cwd = Some(native_path(&root).into());
            built
        };
        codex_controls(&options(&w), &mut d.profiles, std::slice::from_ref(&req)).unwrap();
        assert_eq!(budget(&d).1, None);
        // A project layer at a recorded directory can replace it.
        let project = root.join(".codex/config.toml");
        write(&project, "project_doc_max_bytes = 4096\n");
        codex_controls(&options(&w), &mut d.profiles, std::slice::from_ref(&req)).unwrap();
        let reason = budget(&d).1.unwrap();
        assert!(reason.starts_with(&native_path(&project)), "{reason}");
        // So can a named profile, whose selection no record names.
        fs::remove_file(&project).unwrap();
        write(
            w.codex.join("big.config.toml"),
            "project_doc_max_bytes = 1\n",
        );
        codex_controls(&options(&w), &mut d.profiles, std::slice::from_ref(&req)).unwrap();
        assert!(budget(&d).1.unwrap().contains("big.config.toml"));
        fs::remove_file(w.codex.join("big.config.toml")).unwrap();
        codex_controls(&options(&w), &mut d.profiles, std::slice::from_ref(&req)).unwrap();
        assert_eq!(budget(&d).1, None);
    }

    #[test]
    fn codex_recaps_follow_trusted_layers_and_keep_unobserved_selection_unknown() {
        let w = Workspace::new();
        let root = w.home.join("repo");
        let cwd = root.join("nested");
        fs::create_dir_all(root.join(".git")).unwrap();
        let project = root.join(".codex/config.toml");
        let nearest = cwd.join(".codex/config.toml");
        write(&project, "[tui]\nauto_recap = false\n");
        write(
            &nearest,
            "secret = 'SYNTHETIC_PRIVATE'\n[tui]\nauto_recap = true\n",
        );
        write(
            w.codex.join("config.toml"),
            &format!(
                "[tui]\nauto_recap = false\n[projects.{}]\ntrust_level = 'trusted'\n",
                serde_json::to_string(&native_path(&root)).unwrap()
            ),
        );
        let mut d = discover(&options(&w)).unwrap();
        let id = d
            .profiles
            .iter()
            .find(|p| p.harness == Harness::Codex)
            .unwrap()
            .id
            .clone();
        let req = {
            let mut built = Request { ..make_request() };
            built.harness = Harness::Codex;
            built.profiles = vec![id.clone()].into();
            built.cwd = Some(native_path(&cwd).into());
            built
        };
        let recap = |d: &Discovery| {
            d.profiles
                .iter()
                .find(|p| p.id == id)
                .unwrap()
                .background_directories[&native_path(&cwd)][0]
                .clone()
        };
        codex_controls(&options(&w), &mut d.profiles, std::slice::from_ref(&req)).unwrap();
        assert_eq!(recap(&d).value, Some(true));
        assert_eq!(
            recap(&d).off_file.as_deref(),
            Some(native_path(&nearest).as_str())
        );
        assert!(!format!("{:?}", d.profiles).contains("SYNTHETIC_PRIVATE"));
        write(w.codex.join("config.toml"), "[tui]\nauto_recap = false\n");
        codex_controls(&options(&w), &mut d.profiles, std::slice::from_ref(&req)).unwrap();
        assert_eq!(recap(&d).value, None);
        assert!(recap(&d).reason.contains("trust is unknown"));
        write(
            w.codex.join("config.toml"),
            &format!(
                "[tui]\nauto_recap = false\n[projects.{}]\ntrust_level = 'untrusted'\n",
                serde_json::to_string(&native_path(&root)).unwrap()
            ),
        );
        codex_controls(&options(&w), &mut d.profiles, std::slice::from_ref(&req)).unwrap();
        assert_eq!(recap(&d).value, Some(false));
        assert!(recap(&d).reason.contains("untrusted"));
        write(
            w.codex.join("quiet.config.toml"),
            "[tui]\nauto_recap = true\n",
        );
        codex_controls(&options(&w), &mut d.profiles, std::slice::from_ref(&req)).unwrap();
        assert_eq!(recap(&d).value, None);
        assert!(recap(&d).reason.contains("--profile"));
        let gone = {
            let mut built = Request { ..req.clone() };
            built.cwd = Some(native_path(w.home.join("gone")).into());
            built
        };
        let absent = {
            let mut built = Request { ..req };
            built.cwd = None;
            built
        };
        codex_controls(&options(&w), &mut d.profiles, &[gone.clone(), absent]).unwrap();
        let p = d.profiles.iter().find(|p| p.id == id).unwrap();
        assert!(
            p.background_directories[""]
                .iter()
                .all(|c| c.value.is_none())
        );
        assert!(
            p.background_directories[&*gone.cwd.clone().unwrap()][0]
                .value
                .is_none()
        );
    }

    #[test]
    fn a_project_on_a_cloud_provider_leaves_an_answered_plan_default_unknown() {
        let w = Workspace::new();
        let (plain, bedrock) = (w.home.join("plain"), w.home.join("bedrock"));
        for project in [&plain, &bedrock] {
            fs::create_dir_all(project.join(".git")).unwrap();
        }
        write(w.claude.join("settings.json"), "{}");
        write(
            bedrock.join(".claude/settings.json"),
            r#"{"env":{"CLAUDE_CODE_USE_BEDROCK":"1"}}"#,
        );
        let resolve = |billing, projects: &[&Path]| {
            let mut o = options(&w);
            o.billing.insert(canonical(&w.claude), billing);
            let mut data = discover(&o).unwrap();
            let requests: Vec<Request> = projects
                .iter()
                .map(|p| request(claude(&data), Some(p)))
                .collect();
            discover_claude_controls(&o, &mut data.profiles, &requests).unwrap();
            claude(&data).clone()
        };
        // Only plain projects: the plan's 1h holds everywhere.
        let p = resolve(Billing::Plan, &[&plain]);
        assert_eq!(
            (p.billing, p.ttl.main.value),
            (Some(Billing::Plan), Some(Ttl::OneHour))
        );
        // A Bedrock project defaults to 5m under the same unset setting, so neither default
        // is the profile's, as without an answer.
        let p = resolve(Billing::Plan, &[&plain, &bedrock]);
        assert_eq!((p.billing, p.ttl.main.value), (None, None));
        assert_eq!(p.ttl.main.reason, TTL_BILLING_UNKNOWN);
        let directories = p.idle_directories.as_ref().unwrap();
        let main = |d: &Path| {
            directories[&native_path(d)]
                .ttl
                .as_ref()
                .unwrap()
                .main
                .clone()
        };
        assert_eq!(main(&plain).value, None);
        assert_eq!(main(&plain).reason, TTL_BILLING_UNKNOWN);
        assert_eq!(main(&bedrock).value, Some(Ttl::FiveMinutes));
        // An API answer's 5m matches Bedrock's, so it holds.
        let p = resolve(Billing::Api, &[&plain, &bedrock]);
        assert_eq!(
            (p.billing, p.ttl.main.value),
            (Some(Billing::Api), Some(Ttl::FiveMinutes))
        );
    }

    #[test]
    fn a_ttl_resolves_for_a_profile_only_when_every_recorded_project_gets_it() {
        let w = Workspace::new();
        let (plain, pinned) = (w.home.join("plain"), w.home.join("pinned"));
        for project in [&plain, &pinned] {
            fs::create_dir_all(project.join(".git")).unwrap();
        }
        write(w.claude.join("settings.json"), r#"{"promptCacheTtl":"5m"}"#);
        write(
            pinned.join(".claude/settings.json"),
            r#"{"promptCacheTtl":"1h"}"#,
        );
        let gone = w.home.join("gone");
        let o = options(&w);
        let mut data = discover(&o).unwrap();
        // Discovery reads every recorded directory, including a deleted one's absence.
        let requests: Vec<Request> = [&plain, &pinned, &gone]
            .iter()
            .map(|p| request(claude(&data), Some(p)))
            .collect();
        discover_claude_controls(&o, &mut data.profiles, &requests).unwrap();
        // Once T3 attributes the requests, only the profile's own directories settle it.
        let settled = |projects: &[&Path]| {
            let mut p = claude(&data).clone();
            let texts: Vec<String> = projects.iter().map(native_path).collect();
            settle_ttls(&mut p, texts.iter().map(String::as_str));
            p
        };
        // A deleted project runs nothing more, so it decides no current value.
        let p = settled(&[&plain, &gone]);
        assert_eq!(p.ttl.main.one().value, Some(Ttl::FiveMinutes));
        assert_eq!(p.compaction.default.comparison_unknown, None);
        // A project's own file decides its sessions, which the user file cannot change.
        for projects in [&[pinned.as_path()][..], &[&plain, &pinned]] {
            let p = settled(projects);
            assert!(p.ttl.main.varies);
            assert_eq!(p.ttl.main.one().value, None);
            // The home's value stays for replays that read each directory's own.
            assert_eq!(p.ttl.main.value, Some(Ttl::FiveMinutes));
            assert_eq!(p.ttl.main.reason, TTL_PROJECTS_DIFFER);
            assert!(!p.ttl.subagent.varies);
            // Every check that applies one TTL across the profile goes unknown with it.
            assert_eq!(
                p.compaction.default.comparison_unknown.as_deref(),
                Some(TTL_PROJECTS_DIFFER)
            );
            let directories = p.idle_directories.as_ref().unwrap();
            let main = |d: &Path| {
                directories[&native_path(d)]
                    .ttl
                    .as_ref()
                    .unwrap()
                    .main
                    .value
            };
            assert_eq!(main(&pinned), Some(Ttl::OneHour));
        }
        // An unset main TTL with unknown billing stays pinnable across another default, such
        // as a cloud provider's, but not across a project that turns caching off.
        write(w.claude.join("settings.json"), "{}");
        let (cloud, off) = (w.home.join("cloud"), w.home.join("off"));
        for (project, env) in [
            (&cloud, "CLAUDE_CODE_USE_BEDROCK"),
            (&off, "DISABLE_PROMPT_CACHING"),
        ] {
            fs::create_dir_all(project.join(".git")).unwrap();
            write(
                project.join(".claude/settings.json"),
                &format!(r#"{{"env":{{"{env}":"1"}}}}"#),
            );
        }
        let mut data = discover(&o).unwrap();
        let requests: Vec<Request> = [&plain, &cloud, &off]
            .iter()
            .map(|p| request(claude(&data), Some(p)))
            .collect();
        discover_claude_controls(&o, &mut data.profiles, &requests).unwrap();
        let settled = |projects: &[&Path]| {
            let mut p = claude(&data).clone();
            let texts: Vec<String> = projects.iter().map(native_path).collect();
            settle_ttls(&mut p, texts.iter().map(String::as_str));
            p
        };
        let p = settled(&[&plain, &cloud]);
        assert_eq!(p.ttl.main.reason, TTL_BILLING_UNKNOWN);
        assert!(!p.ttl.main.varies);
        assert!(settled(&[&plain, &off]).ttl.main.varies);
    }

    // Native informational notices are the only parsed idle attribution; project owners and threshold floor resolve.
    #[test]
    fn project_owners_and_threshold_floor_resolve_at_recorded_directories() {
        let w = Workspace::new();
        let project = w.home.join("project");
        fs::create_dir_all(project.join(".git")).unwrap();
        fs::create_dir_all(project.join("nested")).unwrap();
        write(
            w.claude.join("settings.json"),
            r#"{"idleCompaction":true,"autoCompactWindow":400000,"promptCacheTtl":"1h"}"#,
        );
        let local = if cfg!(windows) {
            project.join("nested/.claude/settings.local.json")
        } else {
            project.join(".claude/settings.local.json")
        };
        write(
            &local,
            r#"{"idleCompaction":false,"env":{"CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS":"90000"},"promptCacheTtl":"5m"}"#,
        );
        let mut data = discover(&options(&w)).unwrap();
        let profile = claude(&data).clone();
        let gone = w.home.join("gone");
        let requests = [
            request(&profile, Some(&project.join("nested"))),
            request(&profile, Some(&gone)),
            {
                let mut built = Request {
                    ..request(&profile, None)
                };
                built.agent = crate::model::Agent::Subagent;
                built
            },
        ];
        discover_claude_controls(&options(&w), &mut data.profiles, &requests).unwrap();
        let profile = claude(&data);
        assert!(
            profile.idle.as_ref().unwrap().resolved,
            "subagent cwd is not consulted"
        );
        let directories = profile.idle_directories.as_ref().unwrap();
        let owner = &directories[&native_path(project.join("nested"))];
        assert_eq!(owner.value, Some(false));
        assert_eq!(owner.threshold, Some(100_000));
        assert_eq!(
            owner.owner.to_string(),
            format!("{}:idleCompaction", native_path(&local))
        );
        assert_eq!(
            owner.ttl.as_ref().unwrap().main.value,
            Some(Ttl::FiveMinutes)
        );
        assert_eq!(
            owner.ttl.as_ref().unwrap().main.owner.to_string(),
            format!("{}:promptCacheTtl", native_path(&local))
        );
        assert!(owner.resolved, "the nested directory exists");
        let missing = &directories[&native_path(&gone)];
        assert!(!missing.resolved);
        assert_eq!(
            missing.reason,
            "recorded working directory no longer exists; current project/local ownership is unresolved"
        );
        let speed = &profile.speed_directories.as_ref().unwrap()[&native_path(&gone)];
        assert_eq!(speed.value, None);

        let absent = [request(claude(&data), None)];
        discover_claude_controls(&options(&w), &mut data.profiles, &absent).unwrap();
        let profile = claude(&data);
        assert!(!profile.idle.as_ref().unwrap().resolved);
        assert!(profile.idle_directories.as_ref().unwrap().is_empty());
    }

    #[test]
    #[cfg(unix)]
    fn a_session_in_a_link_to_the_home_reads_the_user_file_once() {
        let w = Workspace::new();
        write(
            w.claude.join("settings.json"),
            r#"{"advisorModel":null,"model":"claude-sonnet-5-5"}"#,
        );
        let link = w.home.join("link");
        std::os::unix::fs::symlink(&w.home, &link).unwrap();
        let mut data = discover(&options(&w)).unwrap();
        let profile = claude(&data).clone();
        let requests = [request(&profile, Some(&link))];
        discover_latest_claude_controls(&options(&w), &mut data.profiles, &requests).unwrap();
        let profile = claude(&data);
        // The user's own file owns both, not the same file under the link's path.
        assert_eq!(
            profile.advisor.as_ref().unwrap().owner.to_string(),
            format!("{}:advisorModel", profile.settings_file)
        );
        assert_eq!(
            profile.effort.as_ref().unwrap().model_owner.to_string(),
            format!("{}:model", profile.settings_file)
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_file_matches_through_a_symlinked_directory() {
        let w = Workspace::new();
        let real = w.home.join("real");
        fs::create_dir_all(&real).unwrap();
        let link = w.home.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let path = |dir: &Path| native_path(dir.join("settings.json"));
        assert!(same_file(&path(&link), &path(&real)));
        assert!(!same_file(
            &path(&link),
            &native_path(real.join("other.json"))
        ));
    }

    #[test]
    fn a_managed_effort_lock_applies_only_where_its_source_is_known_to_be_in_force() {
        let w = Workspace::new();
        let managed = native_path(w.managed_settings_file());
        let plist = native_path(w.home.join("com.anthropic.claudecode.plist"));
        let o = DiscoveryOptions {
            managed_preferences: vec![plist.clone()],
            ..options(&w)
        };
        let mut data = discover(&o).unwrap();
        let root = claude(&data).root.clone();
        let remote = join(&[&root, "remote-settings.json"]);
        let user = claude(&data).settings_file.clone();
        let mut requests = [request(claude(&data), None)];
        requests[0].version = Some("2.1.340".into());
        let mut effort = |requests: &[Request]| {
            discover_latest_claude_controls(&o, &mut data.profiles, requests).unwrap();
            claude(&data).effort.clone().unwrap()
        };
        let lock = format!("{managed}:lockedEffortLevel");
        let owned = |e: &crate::model::EffortControl| {
            (
                e.effective.clone(),
                e.owner.to_string(),
                e.unresolved.clone(),
            )
        };
        let default =
            format!("{user}:modelSettings.claude-opus-5-5.effortLevel (the model's default)");
        // No managed policy anywhere keeps the existing precedence.
        assert_eq!(
            owned(&effort(&requests)),
            (Some("medium".into()), default.clone(), None)
        );
        // The managed file's lock owns the level once it is the managed source in force.
        write(&managed, r#"{"lockedEffortLevel":"low"}"#);
        assert_eq!(
            owned(&effort(&requests)),
            (Some("low".into()), lock.clone(), None)
        );
        // A Claude Code before 2.1.340 ignores it.
        requests[0].version = Some("2.1.339".into());
        assert_eq!(
            owned(&effort(&requests)),
            (Some("medium".into()), default.clone(), None)
        );
        // An unrecorded version can't tell.
        requests[0].version = None;
        let e = effort(&requests);
        assert!(
            e.unresolved
                .as_ref()
                .is_some_and(|w| w.contains("no Claude Code version")),
            "{e:?}"
        );
        requests[0].version = Some("2.1.340".into());
        // A nonempty admin-console cache is the managed source in force, so the file's lock
        // applies nowhere.
        write(&remote, r#"{"cleanupPeriodDays":30}"#);
        assert_eq!(
            owned(&effort(&requests)),
            (Some("medium".into()), default.clone(), None)
        );
        // A cache that locks the level may be stale, so it is unknown, as is one that can't
        // be read.
        for (file, cache) in [("{}", r#"{"lockedEffortLevel":"low"}"#), ("{}", "")] {
            write(&managed, file);
            write(&remote, cache);
            let e = effort(&requests);
            assert!(
                e.unresolved.as_ref().is_some_and(|w| w.contains(&remote)),
                "{cache}: {e:?}"
            );
        }
        write(&remote, r#"{"cleanupPeriodDays":30}"#);
        // Drop-ins and an MDM profile, which token-max doesn't read, may set one, unless the
        // cache outranks them.
        let drop_in = w.home.join("managed-settings.d/10-policy.json");
        write(&drop_in, "{}");
        assert_eq!(
            owned(&effort(&requests)),
            (Some("medium".into()), default.clone(), None)
        );
        fs::remove_file(&remote).unwrap();
        let e = effort(&requests);
        assert!(
            e.unresolved
                .as_ref()
                .is_some_and(|w| w.contains("managed-settings.d")),
            "{e:?}"
        );
        // A model that takes no level stays known, but the pick a card would switch it to
        // may be locked.
        let mut haiku = requests.clone();
        haiku[0].model = Some("claude-haiku-4-5".into());
        let e = effort(&haiku);
        assert_eq!((e.level.as_deref(), e.unresolved.as_deref()), (None, None));
        let picked = e.picked.expect("Haiku is off the pick");
        assert!(
            picked
                .unresolved
                .as_ref()
                .is_some_and(|w| w.contains("managed-settings.d")),
            "{picked:?}"
        );
        fs::remove_file(&drop_in).unwrap();
        write(&plist, "");
        let e = effort(&requests);
        assert!(
            e.unresolved.as_ref().is_some_and(|w| w.contains(&plist)),
            "{e:?}"
        );
        // ...unless the install predates the lock.
        requests[0].version = Some("2.1.339".into());
        assert_eq!(
            owned(&effort(&requests)),
            (Some("medium".into()), default, None)
        );
    }

    #[test]
    fn a_nonempty_admin_console_cache_drops_the_managed_file_from_every_control() {
        let w = Workspace::new();
        let managed = native_path(w.managed_settings_file());
        write(
            &managed,
            r#"{"model":"claude-sonnet-5-5","effortLevel":"low","advisorModel":"opus","autoMemoryEnabled":false,"availableModels":["sonnet","opus"]}"#,
        );
        let mut data = discover(&options(&w)).unwrap();
        let root = claude(&data).root.clone();
        let remote = join(&[&root, "remote-settings.json"]);
        let mut requests = [request(claude(&data), None)];
        requests[0].version = Some("2.1.340".into());
        let resolve = |data: &mut Discovery| {
            discover_latest_claude_controls(&options(&w), &mut data.profiles, &requests).unwrap();
            let p = claude(data);
            let effort = p.effort.clone().unwrap();
            let advisor = p.advisor.clone().unwrap();
            let memory = p.memory.clone().unwrap();
            let allowlist = match &p.allowlist {
                Some(crate::model::Allowlist::Read { owners, .. }) => owners.join(" "),
                other => format!("{other:?}"),
            };
            [
                effort.model_owner.to_string(),
                effort.owner.to_string(),
                advisor.owner.to_string(),
                memory.owner.to_string(),
                allowlist,
            ]
        };
        let from_managed = |owners: &[String; 5]| owners.clone().map(|o| o.starts_with(&managed));
        // The managed file decides each while it is the managed source in force: with no
        // cache, an empty one, or one token-max can't read.
        // An unreadable cache leaves the allowlist unknown instead.
        for (cache, expected) in [
            (None, [true; 5]),
            (Some("{}"), [true; 5]),
            (Some(""), [true, true, true, true, false]),
        ] {
            match cache {
                Some(cache) => write(&remote, cache),
                None => assert!(!Path::new(&remote).exists()),
            }
            let owners = resolve(&mut data);
            assert_eq!(from_managed(&owners), expected, "{cache:?}: {owners:?}");
        }
        // A cache that delivers any policy replaces it everywhere, T3's memory included.
        write(&remote, r#"{"cleanupPeriodDays":30}"#);
        let owners = resolve(&mut data);
        assert_eq!(from_managed(&owners), [false; 5], "{owners:?}");
        let t3 = |options: &DiscoveryOptions| {
            profile(options, Harness::Claude, root.clone(), root.clone(), "t3")
                .unwrap()
                .memory
                .unwrap()
        };
        assert!(!t3(&options(&w)).owner.to_string().starts_with(&managed));
        fs::remove_file(&remote).unwrap();
        assert!(t3(&options(&w)).owner.to_string().starts_with(&managed));
        // A cache that sets what a control reads leaves it unknown, since it may be stale.
        write(
            &remote,
            r#"{"autoMemoryEnabled":true,"advisorModel":"fable","env":{"CLAUDE_CODE_EFFORT_LEVEL":"high"}}"#,
        );
        let unknown = |why: &Option<String>| {
            why.as_ref()
                .is_some_and(|w| w.contains(&remote) && w.contains("may be stale"))
        };
        let unknown_advisor = |p: &Profile| unknown(&p.advisor.as_ref().unwrap().unresolved);
        resolve(&mut data);
        let p = claude(&data);
        assert!(unknown_advisor(p), "{p:?}");
        // The main model an advisor ranks against stays known unless the cache sets it.
        assert!(p.effort.as_ref().unwrap().model.is_some(), "{p:?}");
        assert!(unknown(&p.memory.as_ref().unwrap().unresolved), "{p:?}");
        assert!(unknown(&p.effort.as_ref().unwrap().unresolved), "{p:?}");
        assert!(unknown(&t3(&options(&w)).unresolved));
        write(&remote, r#"{"env":{"ANTHROPIC_MODEL":"opus"}}"#);
        resolve(&mut data);
        let p = claude(&data);
        assert_eq!(p.effort.as_ref().unwrap().model, None, "{p:?}");
        assert!(!unknown_advisor(p), "{p:?}");
    }

    #[test]
    fn the_allowlist_joins_user_and_project_lists_and_disables_an_advisor_it_blocks() {
        use crate::model::Allowlist;
        let w = Workspace::new();
        write(
            w.claude.join("settings.json"),
            r#"{"availableModels":["sonnet"],"advisorModel":"opus"}"#,
        );
        let repo = w.home.join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        let local = join(&[&native_path(&repo), ".claude", "settings.local.json"]);
        write(&local, r#"{"availableModels":["haiku","sonnet"]}"#);
        let mut data = discover(&options(&w)).unwrap();
        let requests = [request(claude(&data), Some(&repo))];
        let resolve = |data: &mut Discovery| {
            discover_latest_claude_controls(&options(&w), &mut data.profiles, &requests).unwrap();
            claude(data).clone()
        };
        let profile = resolve(&mut data);
        let user = profile.settings_file.clone();
        // The default card checks the files it read beside its own.
        assert!(
            profile.project_files.contains(&local),
            "{:?}",
            profile.project_files
        );
        assert_eq!(
            profile.allowlist,
            Some(Allowlist::Read {
                entries: vec!["sonnet".into(), "haiku".into()],
                owners: vec![
                    format!("{user}:availableModels"),
                    format!("{local}:availableModels")
                ],
            })
        );
        assert_eq!(
            profile.advisor.unwrap().blocked,
            Some(format!(
                "availableModels, set in {user} and {local}, excludes it"
            ))
        );
        // A managed list alone applies.
        let managed = native_path(w.managed_settings_file());
        write(&managed, r#"{"availableModels":["opus"]}"#);
        let profile = resolve(&mut data);
        assert_eq!(
            profile.allowlist,
            Some(Allowlist::Read {
                entries: vec!["opus".into()],
                owners: vec![format!("{managed}:availableModels")],
            })
        );
        assert_eq!(profile.advisor.unwrap().blocked, None);
        // The admin console's list, cached beside the user's settings, outranks it unread.
        let remote = join(&[&profile.root, "remote-settings.json"]);
        write(&remote, r#"{"availableModels":["haiku"]}"#);
        let profile = resolve(&mut data);
        assert!(
            matches!(&profile.allowlist, Some(Allowlist::Unknown(why)) if why.contains(&remote)),
            "{:?}",
            profile.allowlist
        );
        assert_eq!(profile.advisor.unwrap().blocked, None);
        // So does a cache that can't be read, rather than failing the scan.
        write(&remote, "");
        let profile = resolve(&mut data);
        assert!(
            matches!(&profile.allowlist, Some(Allowlist::Unknown(why)) if why.ends_with("can't be read")),
            "{:?}",
            profile.allowlist
        );
    }

    #[test]
    fn only_the_profiles_own_settled_latest_request_decides_its_controls() {
        let w = Workspace::new();
        let (mine, theirs) = (w.home.join("mine"), w.home.join("theirs"));
        for (dir, settings) in [
            (
                &mine,
                r#"{"advisorModel":"opus","autoMemoryEnabled":false}"#,
            ),
            (
                &theirs,
                r#"{"advisorModel":"fable","model":"claude-sonnet-5-5"}"#,
            ),
        ] {
            fs::create_dir_all(dir.join(".git")).unwrap();
            write(dir.join(".claude/settings.json"), settings);
        }
        let mut data = discover(&options(&w)).unwrap();
        let profile = claude(&data).clone();
        data.profiles.push(crate::test_support::make_t3_profile(
            "t3",
            &native_path(w.home.join("t3")),
        ));
        let mut earlier = request(&profile, Some(&mine));
        earlier.time = 1;
        // Newer, but T3 attributed it to an instance of its own.
        let mut later = request(&profile, Some(&theirs));
        later.time = 2;
        later.profiles = vec!["t3".into()].into();
        // Newest, but T3 couldn't settle its owner, so it names both: it decides for neither.
        let mut unsettled = request(&profile, Some(&theirs));
        unsettled.time = 3;
        unsettled.profiles = vec![profile.id.clone(), "t3".into()].into();
        let requests = [earlier, later, unsettled.clone()];
        discover_latest_claude_controls(&options(&w), &mut data.profiles, &requests).unwrap();
        discover_inbound(&options(&w), &mut data.profiles, &requests).unwrap();
        let directory = |data: &Discovery, id: &str| {
            let p = data.profiles.iter().find(|p| p.id == id).unwrap();
            p.inbound.as_ref().unwrap().directory.clone()
        };
        assert_eq!(directory(&data, &profile.id), Some(native_path(&mine)));
        assert_eq!(directory(&data, "t3"), Some(native_path(&theirs)));
        let profile = claude(&data);
        let advisor = profile.advisor.as_ref().unwrap();
        assert_eq!(advisor.model.as_deref(), Some("opus"));
        assert_eq!(
            advisor.owner.to_string(),
            format!(
                "{}:advisorModel",
                join(&[&native_path(&mine), ".claude", "settings.json"])
            )
        );
        let memory = profile.memory.as_ref().unwrap();
        assert_eq!(
            memory.directory.as_deref(),
            Some(native_path(&mine).as_str())
        );
        // The recorded model, not the other project's setting.
        let effort = profile.effort.as_ref().unwrap();
        assert_eq!(effort.model.as_deref(), Some("claude-opus-5-5"));

        // With only an unsettled request, the user and managed files decide.
        let requests = [unsettled];
        discover_latest_claude_controls(&options(&w), &mut data.profiles, &requests).unwrap();
        discover_inbound(&options(&w), &mut data.profiles, &requests).unwrap();
        assert_eq!(directory(&data, &claude(&data).id.clone()), None);
        assert_eq!(directory(&data, "t3"), None);
        let profile = claude(&data);
        assert_eq!(profile.memory.as_ref().unwrap().directory, None);
        let advisor = profile.advisor.as_ref().unwrap();
        assert_eq!(advisor.model, None);
        assert_eq!(
            advisor.owner.to_string(),
            format!("{}:advisorModel", profile.settings_file)
        );
        // Its recorded model is no evidence, and the reason says why rather than that none
        // was recorded.
        let effort = profile.effort.as_ref().unwrap();
        assert_eq!(effort.model, None);
        assert_eq!(
            effort.unresolved.as_deref(),
            Some(crate::effort::UNSETTLED_MODEL)
        );

        // One T3 marked unsettled decides for no one, even when it names a single candidate.
        let mut single = request(&profile.clone(), Some(&theirs));
        single.profiles = vec!["t3".into()].into();
        single.issues = vec![format!("{}: synthetic", crate::t3::UNSETTLED).into()];
        discover_inbound(&options(&w), &mut data.profiles, &[single]).unwrap();
        assert_eq!(directory(&data, "t3"), None);
    }

    #[test]
    fn only_a_codex_profiles_own_settled_latest_request_decides_its_controls() {
        let w = Workspace::new();
        let (mine, theirs) = (w.home.join("mine"), w.home.join("theirs"));
        let mut user = String::from("plan_mode_reasoning_effort = 'low'\n");
        for (dir, memories) in [(&mine, "true"), (&theirs, "false")] {
            fs::create_dir_all(dir.join(".git")).unwrap();
            write(
                dir.join(".codex/config.toml"),
                &format!(
                    "plan_mode_reasoning_effort = 'high'\n[features]\nmemories = {memories}\n"
                ),
            );
            user += &format!(
                // A TOML literal key: a Windows path's backslashes are not escapes there.
                "[projects.'{}']\ntrust_level = \"trusted\"\n",
                native_path(dir)
            );
        }
        write(w.codex.join("config.toml"), &user);
        let fresh = || {
            let mut data = discover(&options(&w)).unwrap();
            data.profiles.push(crate::test_support::make_t3_profile(
                "t3",
                &native_path(w.home.join("t3")),
            ));
            data
        };
        let mut data = fresh();
        let profile = data
            .profiles
            .iter()
            .find(|p| p.harness == Harness::Codex)
            .unwrap()
            .clone();
        let codex = |mut r: Request, time: i64, profiles: &[&str]| {
            r.harness = Harness::Codex;
            r.time = time;
            // A model of its own, so a selector reading the wrong request fails the assertion.
            r.model = Some(format!("gpt-test-{time}").into());
            r.profiles = profiles
                .iter()
                .map(|p| (*p).into())
                .collect::<Vec<_>>()
                .into();
            r
        };
        let id = profile.id.to_string();
        let earlier = codex(request(&profile, Some(&mine)), 1, &[&id]);
        // Newer, but T3 attributed it to an instance of its own.
        let later = codex(request(&profile, Some(&theirs)), 2, &["t3"]);
        // Newest, but T3 couldn't settle its owner, so it names both: it decides for neither.
        let unsettled = codex(request(&profile, Some(&theirs)), 3, &[&id, "t3"]);
        let requests = [earlier, later, unsettled.clone()];
        codex_controls(&options(&w), &mut data.profiles, &requests).unwrap();
        let native = |data: &Discovery| {
            data.profiles
                .iter()
                .find(|p| p.harness == Harness::Codex && p.t3.is_none())
                .unwrap()
                .clone()
        };
        let memory = native(&data).memory.unwrap();
        assert_eq!(
            memory.directory.as_deref(),
            Some(native_path(&mine).as_str())
        );
        assert!(memory.value);
        let plan = native(&data).plan_effort.unwrap();
        assert_eq!(plan.value, "high");
        assert_eq!(
            plan.owner.to_string(),
            format!(
                "{}:plan_mode_reasoning_effort",
                native_path(mine.join(".codex/config.toml"))
            )
        );
        let effort = native(&data).effort.unwrap();
        assert_eq!(
            effort.model,
            Some(requests[0].model.clone().unwrap().to_string())
        );

        // A session T3 started names T3 as its originator: under `--codex-dir`, which reads
        // no T3 instance, it still decides nothing for the native profile.
        let mut started = codex(request(&profile, Some(&theirs)), 4, &[&id]);
        started.client = Some(crate::t3::CODEX_CLIENT.into());
        let mut data = discover(&options(&w)).unwrap();
        codex_controls(
            &options(&w),
            &mut data.profiles,
            &[requests[0].clone(), started],
        )
        .unwrap();
        let memory = native(&data).memory.unwrap();
        assert_eq!(
            memory.directory.as_deref(),
            Some(native_path(&mine).as_str())
        );

        // With only an unsettled request, the user and system files decide.
        let mut data = fresh();
        codex_controls(&options(&w), &mut data.profiles, &[unsettled]).unwrap();
        let memory = native(&data).memory.unwrap();
        assert_eq!(memory.directory, None);
        assert!(!memory.value);
        // Its recorded model is no evidence, and the reason says why rather than that none
        // was recorded.
        let effort = native(&data).effort.unwrap();
        assert_eq!(effort.model, None);
        assert_eq!(
            effort.unresolved.as_deref(),
            Some(crate::effort::UNSETTLED_MODEL)
        );
    }
}
