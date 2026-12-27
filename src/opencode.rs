//! OpenCode: where it keeps its settings and history, and the requests its SQLite history
//! records.
//!
//! OpenCode keeps every session in one database, `opencode.db`, rather than a transcript file
//! per session. The database is read in place through a read-only snapshot, and only counts,
//! identifiers, times and names leave SQLite: `json_extract` picks them out of each row, so
//! prompt, reasoning, reply and tool text are never read. Instruction files and skill
//! listings are the exception, read only to size them, as the other harnesses' recorded
//! context is.

use crate::owner::{FileOwner, SettingOwner, Site};
use std::sync::Arc;

use jsonc_parser::cst::{CstInputValue, CstRootNode};
use rusqlite::{Row, Transaction};
use serde_json::{Map, Value};

use crate::collections::{HashMap, HashSet, IndexMap, IndexSet};
use crate::controls::{Env, members};
use crate::discovery::{join, realpath, resolve};
use crate::doctor::{Edit, Op};
use crate::model::{
    Agent, AgentControls, AgentDefinition, Api, BillingPart, CompactionControls, ContextKind,
    Control, ControlValue, Few, Harness, Location, Millis, Owned, PartKind, Profile, ProfileSource,
    Request, RequestEvidence, RequestMeta, Subagent, Text, Ttl, TtlControl, Usage, WindowControl,
};
use crate::safe::{ScanError, identity, label};
use crate::sessions::Native as Session;

/// The database every OpenCode session is kept in, in its data directory.
pub(crate) const DATABASE: &str = "opencode.db";

/// The environment variables OpenCode discovery reads by name.
pub(crate) const VARIABLES: &[&str] = &[
    "XDG_DATA_HOME",
    "XDG_CONFIG_HOME",
    "OPENCODE_CONFIG",
    "OPENCODE_CONFIG_CONTENT",
    "OPENCODE_DB",
];

/// The `Profile::settings` key present when a global config orders its permissions as an
/// OpenCode 2 `permissions` list.
pub(crate) const RULES: &str = "permissions";

/// The `Profile::settings` key present when a rule OpenCode reads after the profile's
/// settings file could allow a skill that file denies, so no skill switch is offered.
pub(crate) const REALLOWED: &str = "permissions.reallowed";

/// The `Profile::settings` key present when warming may ping Anthropic sessions. Its pings
/// keep caches warm and time themselves from `cache.ttl`, and no replay prices them, so the
/// TTL line offers no edit.
pub(crate) const WARMING: &str = "warming.anthropic";

/// The variable holding inline config, which OpenCode reads after every file.
pub(crate) const CONFIG_CONTENT: &str = "OPENCODE_CONFIG_CONTENT";

/// A managed preference or Group Policy source exists, but token-max deliberately does not
/// parse it. The marker is kept in `Profile::unresolved_settings` so every OpenCode feature
/// line can remain visible without offering an edit.
pub(crate) const MANAGED_UNRESOLVED: &str = "__opencode_managed_unresolved";

/// OpenCode's own Code Mode namespaces; any other is an MCP server's.
pub(crate) const BUILT_IN: [&str; 4] = ["automation", "browser", "machine", "opencode"];

/// What an OpenCode request's pricing assumes, since OpenCode records neither.
const STANDARD_TIER: &str =
    "OpenCode records no service tier; priced at the provider's standard catalog rate";
pub(crate) const WRITE_LIFETIME: &str = "OpenCode records one cache-write count without its lifetime; priced at the catalog's cache-write rate, Anthropic's 5-minute writes";

/// Why a step's prompt is left unpriced: OpenCode 2.4.4 and later store its prompt counts at
/// the final attempt's context size, which a route that can bill more than that leaves apart
/// from what was billed.
pub(crate) const CONTEXT_SIZED: &str = "OpenCode 2.4.4 and later may record this route's prompt at the final attempt's context size rather than as billed, so its input, cache reads and cache writes are unpriced";

/// When OpenCode began storing prompt counts at the context size
/// (<https://github.com/anomalyco/opencode/pull/67833>, merged 2026-12-02T19:49:12Z and
/// released in 2.4.4). No build before it did, so a step started earlier records them as
/// billed; a later one may come from any version, since a session records only the version
/// that created it.
const CONTEXT_SIZED_SINCE: Millis = 1_796_240_952_000;

fn xdg_dir(env: &Env, key: &str, fallback: &[&str]) -> String {
    let base = match env.get(key).filter(|d| !d.is_empty()) {
        Some(dir) => resolve(dir),
        None => join(fallback),
    };
    join(&[&base, "opencode"])
}

/// OpenCode's data directory, which holds `opencode.db`.
pub(crate) fn data_dir(home: &str, env: &Env) -> String {
    xdg_dir(env, "XDG_DATA_HOME", &[home, ".local", "share"])
}

/// OpenCode's global config directory.
pub(crate) fn config_dir(home: &str, env: &Env) -> String {
    xdg_dir(env, "XDG_CONFIG_HOME", &[home, ".config"])
}

/// The global config files OpenCode merges, lowest precedence first.
const GLOBAL_FILES: [&str; 3] = ["config.json", "opencode.json", "opencode.jsonc"];

/// The project config files OpenCode reads in each directory from a session's worktree root
/// down to its working directory, and then in each of those directories' `.opencode/`.
const PROJECT_FILES: [&str; 2] = ["opencode.json", "opencode.jsonc"];

/// The syntax OpenCode's own parser accepts: comments and trailing commas, nothing looser.
pub(crate) fn parse_options() -> jsonc_parser::ParseOptions {
    jsonc_parser::ParseOptions {
        allow_comments: true,
        allow_trailing_commas: true,
        allow_loose_object_property_names: false,
        allow_missing_commas: false,
        allow_single_quoted_strings: false,
        allow_hexadecimal_numbers: false,
        allow_unary_plus_numbers: false,
        allow_bare_decimal_point_numbers: false,
        allow_extended_string_escapes: false,
        allow_non_finite_numbers: false,
    }
}

/// A config file's text as a value; None when OpenCode would not parse it either.
pub(crate) fn parse_config(text: &str) -> Option<Value> {
    if text.trim().is_empty() {
        return Some(Value::Object(Map::new()));
    }
    jsonc_parser::parse_to_serde_value::<Value>(text, &parse_options()).ok()
}

/// Merge `top` over `base` as OpenCode merges config layers: objects merge key by key,
/// anything else replaces.
fn merge(base: &mut Map<String, Value>, top: &Map<String, Value>) {
    for (key, value) in top {
        match (base.get_mut(key), value) {
            (Some(Value::Object(below)), Value::Object(above)) => merge(below, above),
            _ => {
                base.insert(key.clone(), value.clone());
            }
        }
    }
}

/// One config layer: its file and what it sets.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Layer {
    pub file: String,
    pub config: Map<String, Value>,
}

type ManagedSource = (String, String);
type ManagedLayers = (Vec<Layer>, Option<ManagedSource>);

/// The config files of one profile, lowest precedence first: the global files, then the
/// file `OPENCODE_CONFIG` names when this shell runs this profile.
pub(crate) fn layers(
    options: &crate::discovery::DiscoveryOptions,
    env: &Env,
) -> Result<Vec<Layer>, ScanError> {
    let dir = config_dir(&options.home, env);
    let mut files: Vec<String> = GLOBAL_FILES.iter().map(|f| join(&[&dir, f])).collect();
    if let Some(custom) = env.get("OPENCODE_CONFIG").filter(|f| !f.is_empty()) {
        files.push(resolve(custom));
    }
    let mut result = vec![];
    for file in files {
        let config = options.settings(&file, Harness::OpenCode)?;
        if std::fs::metadata(&file).is_ok() {
            result.push(Layer { file, config });
        }
    }
    Ok(result)
}

/// Managed OpenCode settings load after inline and project configuration. The system directory
/// is readable JSONC. macOS preferences and Windows Group Policy are intentionally noticed only
/// because token-max cannot safely parse either source on every host.
fn managed_layers(
    options: &crate::discovery::DiscoveryOptions,
) -> Result<ManagedLayers, ScanError> {
    let mut layers = vec![];
    let mut unresolved = None;
    for name in ["opencode.json", "opencode.jsonc"] {
        let file = join(&[&options.opencode_system_dir, name]);
        match std::fs::metadata(&file) {
            Ok(_) => match crate::discovery::settings(&file, Harness::OpenCode) {
                Ok(config) => layers.push(Layer { file, config }),
                Err(_) => {
                    unresolved.get_or_insert_with(|| {
                        managed_unresolved(&file, "could not be read or parsed")
                    });
                }
            },
            Err(e) if crate::discovery::absent(e.kind()) => {}
            Err(_) => {
                unresolved
                    .get_or_insert_with(|| managed_unresolved(&file, "could not be inspected"));
            }
        }
    }
    let preference = options
        .opencode_managed_preferences
        .iter()
        .find_map(|file| match std::fs::metadata(file) {
            Ok(_) => Some(Ok(file.clone())),
            Err(e) if crate::discovery::absent(e.kind()) => None,
            Err(_) => Some(Err(managed_unresolved(file, "could not be inspected"))),
        });
    let preference = match preference {
        Some(Ok(file)) => Some(file),
        Some(Err(reason)) => {
            unresolved.get_or_insert(reason);
            None
        }
        None => None,
    };
    let registry = managed_registry_config_present();
    let unresolved = preference
        .map(|file| managed_unresolved(&file, "exists, but token-max doesn't read it"))
        .or_else(|| {
            registry.then(|| {
                managed_unresolved(
                    "HKLM\\SOFTWARE\\Policies\\opencode\\Config",
                    "exists, but token-max doesn't read it",
                )
            })
        })
        .or(unresolved);
    Ok((layers, unresolved))
}

fn managed_unresolved(file: &str, state: &str) -> ManagedSource {
    (
        file.into(),
        format!(
            "OpenCode's managed source {file} {state}, so its cache TTL, MCP and skill switches, and subagent model settings are unresolved"
        ),
    )
}

#[cfg(windows)]
fn managed_registry_config_present() -> bool {
    let root = std::env::var_os("SystemRoot")
        .or_else(|| {
            std::env::var_os("SystemDrive")
                .filter(|drive| !drive.is_empty())
                .map(|drive| format!(r"{}\Windows", drive.to_string_lossy()).into())
        })
        .unwrap_or_else(|| r"C:\Windows".into());
    std::process::Command::new(
        std::path::PathBuf::from(root)
            .join("System32")
            .join("reg.exe"),
    )
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::null())
    .args([
        "query",
        r"HKLM\SOFTWARE\Policies\opencode",
        "/v",
        "Config",
        "/reg:64",
    ])
    .status()
    .is_ok_and(|status| status.success())
}

#[cfg(not(windows))]
fn managed_registry_config_present() -> bool {
    false
}

/// The project config files OpenCode reads for a session in `cwd`, lowest precedence first:
/// from the repository root, or `cwd` itself outside one, down to `cwd`.
pub(crate) fn project_files(cwd: &str) -> Result<Vec<String>, ScanError> {
    let mut result = vec![];
    if !crate::discovery::existing_directory(cwd)? {
        return Ok(result);
    }
    let directories = crate::discovery::project_directories(cwd, &[".git".into()])?;
    // Every `.opencode/` directory's files outrank every direct one, in the same order.
    for nested in [None, Some(".opencode")] {
        for directory in directories.iter().rev() {
            for name in PROJECT_FILES {
                let file = match nested {
                    Some(nested) => join(&[directory, nested, name]),
                    None => join(&[directory, name]),
                };
                if std::fs::metadata(&file).is_ok() {
                    result.push(file);
                }
            }
        }
    }
    Ok(result)
}

/// Each of `files` as a layer, as the file really is.
pub(crate) fn real_layers(files: &[String]) -> Result<Vec<Layer>, ScanError> {
    files
        .iter()
        .map(|file| {
            Ok(Layer {
                file: file.clone(),
                config: crate::discovery::settings(file, Harness::OpenCode)?,
            })
        })
        .collect()
}

/// An OpenCode config as `--defaults` reads it: nothing but its declared MCP servers, each
/// switched on, since a server is something installed rather than a setting's value.
pub(crate) fn pretended(mut real: Map<String, Value>) -> Map<String, Value> {
    let mut pretended = Map::new();
    if let Some(Value::Object(mut mcp)) = real.remove("mcp") {
        fn switch_on(server: &mut Value) {
            if let Value::Object(server) = server {
                server.remove("enabled");
                server.remove("disabled");
            }
        }
        // OpenCode 2 reads OpenCode 1's `mcp.<name>` entries beside `mcp.servers`.
        for (name, server) in mcp.iter_mut() {
            match (name.as_str(), server) {
                ("servers", Value::Object(servers)) => servers.values_mut().for_each(switch_on),
                // OpenCode 2's `mcp.timeout` has neither switch, so it passes unchanged.
                (_, server) => switch_on(server),
            }
        }
        pretended.insert("mcp".into(), Value::Object(mcp));
    }
    pretended
}

/// Every layer merged, as OpenCode sees them.
pub(crate) fn merged(layers: &[Layer]) -> Map<String, Value> {
    let mut config = Map::new();
    for layer in layers {
        merge(&mut config, &layer.config);
    }
    config
}

/// The global file a confirmed change is written to: the highest-precedence global file
/// that exists, else `opencode.json`, which OpenCode creates.
pub(crate) fn settings_file(home: &str, env: &Env) -> String {
    let dir = config_dir(home, env);
    GLOBAL_FILES
        .iter()
        .rev()
        .map(|f| join(&[&dir, f]))
        .find(|f| std::fs::metadata(f).is_ok())
        .unwrap_or_else(|| join(&[&dir, "opencode.json"]))
}

/// One MCP server a config declares, and the path its switch lives under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Server {
    pub name: String,
    pub enabled: bool,
    /// `["mcp", "servers", name]` in OpenCode 2's shape, `["mcp", name]` in OpenCode 1's.
    pub path: Vec<String>,
}

/// The MCP servers a config declares, in both shapes OpenCode 2 accepts side by side:
/// `mcp.servers.<name>`, which wins a name both declare, and OpenCode 1's `mcp.<name>`.
pub(crate) fn servers(config: &Map<String, Value>) -> Vec<Server> {
    let mcp = members(config.get("mcp"));
    let native = members(mcp.get("servers"));
    let legacy = mcp
        .iter()
        .filter(|(name, _)| name.as_str() != "servers" && !native.contains_key(*name))
        // OpenCode 2's `mcp.timeout` settings, unless the entry is a server with a `type`.
        .filter(|(name, server)| name.as_str() != "timeout" || server.get("type").is_some());
    native
        .iter()
        .map(|entry| (entry, true))
        .chain(legacy.map(|entry| (entry, false)))
        .filter(|((_, server), _)| server.is_object())
        .map(|((name, server), native)| Server {
            name: name.clone(),
            // OpenCode 2 switches `mcp.servers` entries with `disabled` alone, OpenCode 1's
            // `mcp` entries with `enabled` alone.
            enabled: if native {
                server.get("disabled") != Some(&Value::Bool(true))
            } else {
                server.get("enabled") != Some(&Value::Bool(false))
            },
            path: if native {
                vec!["mcp".into(), "servers".into(), name.clone()]
            } else {
                vec!["mcp".into(), name.clone()]
            },
        })
        .collect()
}

/// The MCP servers project layers declare, as OpenCode resolves them, each with the file
/// whose declaration won: a later layer's declaration replaces an earlier one of the same
/// name whole.
pub(crate) fn project_servers(layers: &[Layer]) -> Vec<(&str, Server)> {
    let mut declared: IndexMap<String, (&str, Server)> = IndexMap::default();
    for layer in layers {
        for server in servers(&layer.config) {
            declared.insert(server.name.clone(), (layer.file.as_str(), server));
        }
    }
    declared.into_values().collect()
}

/// The switches project layers, read as their files really are, leave off where they
/// apply, each with the project file that decides it: a server whose winning declaration
/// is disabled, and a skill the permissions deny, owned by the last layer that sets the
/// rule list or the skill's own permission. Skills resolve over `global`'s layers and then
/// the project's, as OpenCode reads them, so a global rule can still allow one a project
/// denies, and a denial a global layer decides is no project's. A later layer that
/// declares a server again switched on leaves no reset from the file it overrides.
pub(crate) fn project_resets(global: &[Layer], project: &[Layer]) -> Vec<(FileOwner, Control)> {
    let mut result: Vec<(FileOwner, Control)> = project_servers(project)
        .into_iter()
        .filter(|(_, s)| !s.enabled)
        .map(|(file, s)| {
            (
                FileOwner {
                    path: file.to_string(),
                },
                server_off(&s),
            )
        })
        .collect();
    let layers: Vec<&Layer> = global.iter().chain(project).collect();
    let mut config = Map::new();
    for layer in &layers {
        merge(&mut config, &layer.config);
    }
    for control in switched_off(&config) {
        let decides = |l: &&&Layer| match &control.value {
            ControlValue::Rule { .. } => l.config.contains_key(RULES),
            _ => {
                let (key, rest) = control.path.split_first().expect("a skill's path");
                rest.iter()
                    .fold(l.config.get(key), |v, k| v.and_then(|v| v.get(k)))
                    .is_some()
            }
        };
        if feature(&control).is_some_and(|(kind, _)| kind == ContextKind::Skill)
            && let Some(position) = layers.iter().rposition(|l| decides(&l))
            && position >= global.len()
        {
            result.push((
                FileOwner {
                    path: layers[position].file.clone(),
                },
                control,
            ));
        }
    }
    result
}

/// The server or skill an OpenCode switch turns off, by its kind and name.
pub(crate) fn feature(control: &Control) -> Option<(ContextKind, &str)> {
    match (control.path.as_slice(), &control.value) {
        ([policies, action, resource], ControlValue::Rule { effect, .. })
            if policies == "policies" && effect == "deny" && action == "mcp.use" =>
        {
            Some((ContextKind::McpServer, resource))
        }
        ([policies, action, resource], ControlValue::Rule { effect, .. })
            if policies == "policies" && effect == "deny" && action == "skill.use" =>
        {
            Some((ContextKind::Skill, resource))
        }
        ([rules], ControlValue::Rule { resource, .. }) if rules == RULES => {
            Some((ContextKind::Skill, resource))
        }
        ([permission, skill, id], _) if permission == "permission" && skill == "skill" => {
            Some((ContextKind::Skill, id))
        }
        ([mcp, servers, name, _], _) if mcp == "mcp" && servers == "servers" => {
            Some((ContextKind::McpServer, name))
        }
        ([mcp, name, _], _) if mcp == "mcp" => Some((ContextKind::McpServer, name)),
        _ => None,
    }
}

/// A server's `Profile::mcp_servers` entry: its key path as a JSON list, since a config
/// declares servers in either of two shapes and its switch must use the same one.
fn entry(server: &Server) -> String {
    serde_json::to_string(&server.path).expect("strings serialize")
}

/// The switched-on servers a profile's `mcp_servers` entries name.
pub(crate) fn declared(entries: &[String]) -> Vec<Server> {
    entries
        .iter()
        .filter_map(|e| serde_json::from_str::<Vec<String>>(e).ok())
        .filter_map(|path| {
            Some(Server {
                name: path.last()?.clone(),
                enabled: true,
                path,
            })
        })
        .collect()
}

/// The control that turns an MCP server off: `disabled: true` in OpenCode 2's
/// `mcp.servers`, `enabled: false` in OpenCode 1's `mcp`.
pub(crate) fn server_off(server: &Server) -> Control {
    let v2 = server.path.len() == 3 && server.path[1] == "servers";
    let (key, value) = if v2 {
        ("disabled", true)
    } else {
        ("enabled", false)
    };
    Control {
        path: server.path.iter().cloned().chain([key.into()]).collect(),
        value: ControlValue::Bool(value),
        append: false,
    }
}

/// The control that hides a skill from every agent, which OpenCode lists only while its
/// permission is not deny: a `deny` rule appended to OpenCode 2's ordered `permissions`,
/// where the last matching rule wins, when the config keeps `rules` there; else OpenCode 1's
/// `permission.skill.<id>`, which OpenCode 1 also reads.
pub(crate) fn skill_off(id: &str, rules: bool) -> Control {
    if rules {
        Control {
            path: vec![RULES.into()],
            value: ControlValue::Rule {
                action: "skill".into(),
                resource: id.into(),
                effect: "deny".into(),
            },
            append: true,
        }
    } else {
        Control {
            path: vec!["permission".into(), "skill".into(), id.into()],
            value: ControlValue::Text("deny".into()),
            append: false,
        }
    }
}

/// The MCP servers and skills a config turns off, as the report names their switches.
pub(crate) fn switched_off(config: &Map<String, Value>) -> Vec<Control> {
    let mut result: Vec<Control> = servers(config)
        .iter()
        .filter(|s| !s.enabled)
        .map(server_off)
        .collect();
    let rules = skill_rules(config.get(RULES));
    let named: IndexMap<&str, ()> = rules
        .iter()
        .filter(|rule| !rule.resource.contains(['*', '?']))
        .map(|rule| (rule.resource, ()))
        .collect();
    // OpenCode 2 reads the ordered rules after `permission`, so a legacy denial holds only
    // where no rule could match the skill; else the rules decide, and a wildcard deny among
    // them keeps it off, switched by a rule of its own.
    let skills = config.get("permission").and_then(|p| p.get("skill"));
    let mut ruled = vec![];
    for (id, value) in members(skills) {
        if value.as_str() != Some("deny") || id.contains('*') {
            continue;
        }
        if rules.iter().all(|r| glob(r.resource, id) == Some(false)) {
            result.push(skill_off(id, false));
        } else if !named.contains_key(id.as_str()) {
            ruled.push(id.as_str());
        }
    }
    // A skill the last rule matching it denies, a wildcard's included.
    for id in named.keys().copied().chain(ruled) {
        if effect(&rules, id) == Some("deny") {
            result.push(skill_off(id, true));
        }
    }
    result
}

/// A policy statement in the form OpenCode accepts. Legacy `integration.use` statements
/// carrying an `mcp:` or `skill:` resource were renamed by OpenCode and retain that meaning.
fn policy_statement(value: &Value) -> Option<(&str, &str, &str)> {
    let action = value.get("action")?.as_str()?;
    let resource = value.get("resource")?.as_str()?;
    let effect = value.get("effect")?.as_str()?;
    let (action, resource) = match (action, resource.split_once(':')) {
        ("integration.use", Some((kind, resource))) => match kind {
            "mcp" => ("mcp.use", resource),
            "skill" => ("skill.use", resource),
            _ => (action, resource),
        },
        _ => (action, resource),
    };
    Some((action, resource, effect))
}

/// OpenCode's policy decision, with the file that owns it. Policies from the earliest loaded
/// layer win, while the last matching statement inside that layer wins as in OpenCode.
fn policy_decision(layers: &[Layer], action: &str, resource: &str) -> Option<(String, String)> {
    for layer in layers {
        let found = layer
            .config
            .get("policies")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(policy_statement)
            .rfind(|(a, pattern, _)| *a == action && glob(pattern, resource) == Some(true));
        if let Some((_, _, effect)) = found {
            return Some((effect.to_string(), layer.file.clone()));
        }
    }
    None
}

/// The denied resource patterns in a policy source, retaining only entries whose effective
/// decision is still a denial after earlier sources have been considered.
fn policy_denials(layers: &[Layer], action: &str) -> Vec<(String, String)> {
    let mut result = vec![];
    for layer in layers {
        let entries: Vec<(&str, &str, &str)> = layer
            .config
            .get("policies")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(policy_statement)
            .filter(|(a, _, _)| *a == action)
            .collect();
        for (_, resource, _) in entries.iter().copied().filter(|(_, _, e)| *e == "deny") {
            if policy_decision(layers, action, resource).is_some_and(|(winner, _)| winner == "deny")
            {
                result.push((resource.to_string(), layer.file.clone()));
            }
        }
    }
    result
}

/// Managed policy controls for the features a profile's effective config declares. The control
/// is the same one a user file would use, so defaults and report ownership can share it.
fn managed_policy_controls(
    layers: &[Layer],
    config: &Map<String, Value>,
) -> Vec<(String, Control)> {
    let mut result = vec![];
    let mut names: IndexSet<(String, String)> = IndexSet::default();
    let mut patterns: IndexSet<(String, String, String)> = IndexSet::default();
    for server in servers(config) {
        names.insert(("mcp.use".into(), server.name));
    }
    for (resource, file) in policy_denials(layers, "mcp.use") {
        if resource.contains(['*', '?']) {
            patterns.insert(("mcp.use".into(), resource, file));
        } else {
            names.insert(("mcp.use".into(), resource));
        }
    }
    let mut skills: IndexSet<String> = IndexSet::default();
    for control in switched_off(config) {
        if let Some((ContextKind::Skill, id)) = feature(&control) {
            skills.insert(id.to_string());
        }
    }
    for (resource, file) in policy_denials(layers, "skill.use") {
        if resource.contains(['*', '?']) {
            patterns.insert(("skill.use".into(), resource, file));
        } else {
            skills.insert(resource);
        }
    }
    for id in skills {
        names.insert(("skill.use".into(), id));
    }
    for (action, resource) in &names {
        if let Some((effect, file)) = policy_decision(layers, action, resource)
            && effect == "deny"
        {
            result.push((file, policy_off(action, resource)));
        }
    }
    // Keep wildcard controls even when concrete names exist. `policy_file_covers` evaluates each
    // concrete name across both managed files, so an earlier named allow still wins while the
    // wildcard remains available for project-declared servers and discovered skills.
    for (action, resource, file) in patterns {
        result.push((file, policy_off(&action, &resource)));
    }
    result
}

/// Managed switches from the effective system files, retaining the last managed file that
/// actually declares each switch off. A later file that turns it back on therefore removes the
/// earlier switch instead of leaving a stale policy row.
fn managed_switches(layers: &[Layer], config: &Map<String, Value>) -> Vec<(String, Control)> {
    switched_off(config)
        .into_iter()
        .filter_map(|control| {
            layers.iter().rev().find_map(|layer| {
                switched_off(&layer.config)
                    .into_iter()
                    .find(|candidate| crate::defaults::same_switch(candidate, &control))
                    .map(|candidate| (layer.file.clone(), candidate))
            })
        })
        .collect()
}

/// The effective server declarations from machine-managed files alone. Project files cannot
/// override a declaration the machine layer makes, even when they repeat the server name.
pub(crate) fn managed_server_states(
    options: &crate::discovery::DiscoveryOptions,
) -> IndexMap<String, bool> {
    managed_layers(options)
        .ok()
        .map(|(layers, _)| {
            servers(&merged(&layers))
                .into_iter()
                .map(|server| (server.name, server.enabled))
                .collect()
        })
        .unwrap_or_default()
}

/// Whether a policy control owned by `file` denies this concrete feature name. The owner file is
/// used to locate the managed directory. Policy precedence is evaluated across both managed files
/// so an allow in an earlier file is not mistaken for a deny in the wildcard's owner.
pub(crate) fn policy_file_covers(file: &str, control: &Control, name: &str) -> bool {
    let Some((kind, _)) = feature(control) else {
        return false;
    };
    let action = match kind {
        ContextKind::McpServer => "mcp.use",
        ContextKind::Skill => "skill.use",
        _ => return false,
    };
    let Some(directory) = std::path::Path::new(file).parent() else {
        return false;
    };
    let layers: Vec<Layer> = ["opencode.json", "opencode.jsonc"]
        .into_iter()
        .map(|name| directory.join(name).to_string_lossy().into_owned())
        .filter(|path| std::fs::metadata(path).is_ok())
        .filter_map(|path| {
            crate::discovery::settings(&path, Harness::OpenCode)
                .ok()
                .map(|config| Layer { file: path, config })
        })
        .collect();
    policy_decision(&layers, action, name).is_some_and(|(effect, _)| effect == "deny")
}

/// A managed policy denial, kept as a switch-shaped control so reports can name its owner while
/// never offering an edit to the policy itself.
fn policy_off(action: &str, resource: &str) -> Control {
    Control {
        path: vec!["policies".into(), action.into(), resource.into()],
        value: ControlValue::Rule {
            action: action.into(),
            resource: resource.into(),
            effect: "deny".into(),
        },
        append: false,
    }
}

/// Resolve a namespace still in a recorded Code Mode catalog after its server
/// was turned off. A wildcard needs the concrete name for the precedence check.
pub(crate) fn disabled_server(profile: &Profile, name: &str) -> Option<Control> {
    let server = |c: &Control| feature(c) == Some((ContextKind::McpServer, name));
    for (file, switch) in &profile.policy_off {
        if switch.path.first().is_some_and(|key| key == "policies") {
            let target = policy_off("mcp.use", name);
            if crate::defaults::managed_covers(file, switch, &target) {
                return Some(target);
            }
        } else if server(switch) {
            return Some(switch.clone());
        }
    }
    profile
        .switched_off
        .iter()
        .find(|c| server(c) && !crate::doctor::outranked(profile, c))
        .cloned()
}

/// The concrete resource a managed denial matches. A nested skill supplies two
/// controls, so `mcp.use` checks the resolved server and `skill.use` the full name.
pub(crate) fn policy_target<'a>(policy: &Control, control: &'a Control) -> Option<&'a str> {
    if policy.path.first()?.as_str() != "policies" {
        return None;
    }
    let (policy_kind, pattern) = feature(policy)?;
    let (kind, name) = feature(control)?;
    (policy_kind == kind && glob(pattern, name) == Some(true)).then_some(name)
}

/// A rule of a `permissions` list that can match the `skill` action.
#[derive(Clone, Copy, Debug)]
struct SkillRule<'a> {
    resource: &'a str,
    effect: &'a str,
    /// Whether its action matches `skill`; None for one too long to tell.
    skill: Option<bool>,
}

/// Each rule of a `permissions` list that can match the `skill` action, a wildcard
/// action's included, in order.
fn skill_rules(rules: Option<&Value>) -> Vec<SkillRule<'_>> {
    let rules = rules.and_then(Value::as_array);
    rules
        .into_iter()
        .flatten()
        .filter_map(|rule| {
            let field = |key: &str| rule.get(key).and_then(Value::as_str);
            let skill = glob(field("action")?, "skill");
            // One too long to match could be a skill rule.
            (skill != Some(false)).then_some(SkillRule {
                resource: field("resource")?,
                effect: field("effect")?,
                skill,
            })
        })
        .collect()
}

/// The effect of the last rule whose pattern matches `id`; OpenCode's last match wins.
/// None when no rule matches, a later one's pattern is too long to tell, or the deciding
/// rule's action is too long to tell is `skill`.
fn effect<'a>(rules: &[SkillRule<'a>], id: &str) -> Option<&'a str> {
    let rule = last_match(rules.iter().rev(), |rule| glob(rule.resource, id))?;
    rule.skill.map(|_| rule.effect)
}

/// The first of `items` that `matches`, or None at the first it can't tell.
fn last_match<T>(
    mut items: impl Iterator<Item = T>,
    matches: impl Fn(&T) -> Option<bool>,
) -> Option<T> {
    items.find_map(|item| match matches(&item) {
        Some(true) => Some(Some(item)),
        Some(false) => None,
        None => Some(None),
    })?
}

/// Whether `text` matches `pattern` as OpenCode's permission wildcards do: `*` matches any
/// run of characters and `?` any one; None when either is past [`MAX_GLOB`], since the
/// match takes time in proportion to the product of their lengths and a project's config
/// is anyone's to write. It backtracks only to the last `*`, never exponentially.
fn glob(pattern: &str, text: &str) -> Option<bool> {
    if pattern.len() > MAX_GLOB || text.len() > MAX_GLOB {
        return None;
    }
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0, 0);
    // The last `*` seen, and the text position its run now ends at.
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        match pattern.get(p) {
            Some('*') => {
                star = Some((p, t));
                p += 1;
            }
            Some(&c) if c == '?' || c == text[t] => {
                p += 1;
                t += 1;
            }
            // Let the last `*` take one more character and retry from after it.
            _ => match star {
                Some((s, run)) => {
                    star = Some((s, run + 1));
                    p = s + 1;
                    t = run + 1;
                }
                None => return Some(false),
            },
        }
    }
    Some(pattern[p..].iter().all(|c| *c == '*'))
}

/// The longest permission pattern or name matched, in bytes; any real one is far shorter.
const MAX_GLOB: usize = 4096;

/// Without a global file yet, every loaded layer comes from OPENCODE_CONFIG.
fn later_layers<'a>(layers: &'a [Layer], file: &str) -> &'a [Layer] {
    let start = layers
        .iter()
        .position(|l| l.file == file)
        .map_or(0, |i| i + 1);
    &layers[start..]
}

/// Appending to an empty file would shadow an inherited list. A later list would
/// replace the edit altogether, and an agent's own rules can allow the skill again.
fn skills_reallowed(layers: &[Layer], file: &str) -> bool {
    layers.iter().any(|l| agents_reallow(&l.config))
        || layers
            .iter()
            .rev()
            .find(|l| l.config.contains_key(RULES))
            .is_some_and(|l| l.file != file)
}

/// Whether a list of `permissions` holds a skill rule that is not a denial.
fn allows(rules: Option<&Value>) -> bool {
    skill_rules(rules).iter().any(|rule| rule.effect != "deny")
}

/// Whether an agent a config defines has its own rule that could allow a skill.
fn agents_reallow(config: &Map<String, Value>) -> bool {
    ["agent", "agents"].iter().any(|key| {
        members(config.get(*key))
            .values()
            .any(|agent| allows(agent.get(RULES)))
    })
}

/// A project list replaces the global one, even if it names no skills.
pub(crate) fn reallows(config: &Map<String, Value>) -> bool {
    config.contains_key(RULES) || agents_reallow(config)
}

/// An OpenCode config with `edits` applied and the keys at `removals` deleted, keeping its
/// comments, order and formatting.
pub(crate) fn edit(text: &str, edits: &[Edit], removals: &[&[String]]) -> Result<String, String> {
    let source = if text.trim().is_empty() { "{}\n" } else { text };
    let root = CstRootNode::parse(source, &parse_options())
        .map_err(|_| "the file is not valid JSONC".to_string())?;
    let object = root
        .object_value()
        .ok_or_else(|| "the file does not hold a JSON object".to_string())?;
    let removed = removals.iter().map(|path| Edit {
        path: path.to_vec(),
        value: Value::Null,
        op: Op::Remove,
    });
    for edit in edits.iter().cloned().chain(removed) {
        let (last, parents) = edit.path.split_last().expect("edits name a setting");
        if edit.op == Op::Remove {
            let mut node = Some(object.clone());
            for key in parents {
                node = node.and_then(|n| n.object_value(key));
            }
            if let Some(prop) = node.and_then(|n| n.get(last)) {
                prop.remove();
            }
            continue;
        }
        let mut node = object.clone();
        for (i, key) in parents.iter().enumerate() {
            node = node
                .object_value_or_create(key)
                .ok_or_else(|| format!("{} is not an object", edit.path[..=i].join(".")))?;
        }
        match edit.op {
            Op::Set => match node.get(last) {
                Some(prop) => prop.set_value(input(&edit.value)),
                None => {
                    node.append(last, input(&edit.value));
                }
            },
            Op::Append => {
                let list = node
                    .array_value_or_create(last)
                    .ok_or_else(|| format!("{} is not a list", edit.path.join(".")))?;
                let elements: Vec<Value> = list
                    .elements()
                    .iter()
                    .filter_map(|e| parse_config(&e.to_string()))
                    .collect();
                fn text<'v>(v: &'v Value, key: &str) -> Option<&'v str> {
                    v.get(key).and_then(Value::as_str)
                }
                let held =
                    match (text(&edit.value, "action"), text(&edit.value, "resource")) {
                        // A permission rule is in force when the last rule matching its action
                        // and resource, a wildcard's included, has its effect; one too long to
                        // tell leaves it to be appended again.
                        (Some(action), Some(resource)) => last_match(elements.iter().rev(), |v| {
                            match (text(v, "action"), text(v, "resource")) {
                                (Some(a), Some(r)) => Some(glob(a, action)? && glob(r, resource)?),
                                _ => Some(false),
                            }
                        })
                        .is_some_and(|v| text(v, "effect") == text(&edit.value, "effect")),
                        _ => elements.contains(&edit.value),
                    };
                if !held {
                    list.append(input(&edit.value));
                }
            }
            Op::Remove => unreachable!("removals are handled above"),
        }
    }
    Ok(root.to_string())
}

/// A JSON value as the CST inserts it.
fn input(value: &Value) -> CstInputValue {
    match value {
        Value::Null => CstInputValue::Null,
        Value::Bool(b) => CstInputValue::Bool(*b),
        Value::Number(n) => CstInputValue::Number(n.to_string()),
        Value::String(s) => CstInputValue::String(s.clone()),
        Value::Array(items) => CstInputValue::Array(items.iter().map(input).collect()),
        Value::Object(map) => {
            CstInputValue::Object(map.iter().map(|(k, v)| (k.clone(), input(v))).collect())
        }
    }
}

/// A model selection, in either form OpenCode 2 accepts.
struct Selection {
    provider: Option<String>,
    model: String,
    variant: Option<String>,
}

/// Read a model selection: `provider/model#variant`, where the model ID may hold more
/// slashes and the variant is optional, or `{"providerID", "model", "variant"}`.
fn model_reference(value: &Value) -> Option<Selection> {
    if let Some(selection) = value.as_object() {
        let field = |key: &str| selection.get(key).and_then(Value::as_str).map(String::from);
        return Some(Selection {
            provider: field("providerID"),
            model: field("model")?,
            variant: field("variant"),
        });
    }
    let reference = value.as_str()?;
    let (model, variant) = match reference.split_once('#') {
        Some((model, variant)) => (model, Some(variant.to_string())),
        None => (reference, None),
    };
    let (provider, model) = match model.split_once('/') {
        Some((provider, model)) => (Some(provider.to_string()), model),
        None => (None, model),
    };
    Some(Selection {
        provider,
        model: model.to_string(),
        variant,
    })
}

/// Subagent model and effort controls: each `agents.<name>` (OpenCode 2) or `agent.<name>`
/// (OpenCode 1) entry's `model` and variant, and the top-level `model` a subagent without
/// one runs on when its parent's is unrecorded.
fn agent_controls(layers: &[Layer]) -> AgentControls {
    let mut definitions: IndexMap<String, AgentDefinition> = IndexMap::default();
    let mut session = None;
    for layer in layers {
        if let Some(selection) = layer.config.get("model").and_then(model_reference) {
            session = Some(Owned {
                value: selection.model,
                owner: SettingOwner::key(&layer.file, "model"),
            });
        }
        for key in ["agent", "agents"] {
            for (name, agent) in members(layer.config.get(key)) {
                let entry = definitions
                    .entry(name.clone())
                    .or_insert_with(|| AgentDefinition {
                        name: name.clone(),
                        file: layer.file.clone(),
                        project: None,
                        model: None,
                        effort: None,
                        modified: None,
                        key: Some(key.into()),
                        provider: None,
                    });
                if let Some(selection) = agent.get("model").and_then(model_reference) {
                    entry.model = Some(selection.model);
                    entry.provider = selection.provider;
                    entry.file = layer.file.clone();
                    entry.modified = crate::subagents::modified(&layer.file);
                    entry.key = Some(key.into());
                    if selection.variant.is_some() {
                        entry.effort = selection.variant;
                    }
                }
                if let Some(variant) = agent.get("variant").and_then(Value::as_str) {
                    entry.effort = Some(variant.into());
                }
            }
        }
    }
    AgentControls {
        session,
        definitions: definitions.into_values().collect(),
        ..AgentControls::default()
    }
}

/// The provider ID OpenCode records for requests sent straight to Anthropic, whose prompt
/// cache lifetime `cache.ttl` sets and token-max replays.
pub(crate) const ANTHROPIC: &str = "anthropic";

/// The key that sets the Anthropic provider's prompt cache lifetime, which OpenCode sends on
/// every `cache_control` marker of the provider's requests.
pub(crate) const TTL_KEY: &str = "providers.anthropic.settings.cache.ttl";

/// Whether OpenCode sent a request straight to Anthropic, whose cache lifetime its
/// `cache.ttl` sets.
pub(crate) fn anthropic(r: &Request) -> bool {
    r.harness == Harness::OpenCode && r.provider.as_deref() == Some(ANTHROPIC)
}

/// A `cache.ttl` value as Anthropic takes it; None for any other, which OpenCode still sends
/// as given and Anthropic rejects.
fn anthropic_lifetime(value: &Value) -> Option<Ttl> {
    match value.as_str()? {
        "5m" => Some(Ttl::FiveMinutes),
        "1h" => Some(Ttl::OneHour),
        _ => None,
    }
}

/// Whether a config sets an Anthropic model's own `cache.ttl`, which outranks the provider's.
fn model_ttl(config: &Map<String, Value>) -> bool {
    let anthropic = members(config.get("providers")).get(ANTHROPIC);
    members(anthropic.and_then(|a| a.get("models")))
        .values()
        .any(|model| {
            model
                .pointer("/settings/cache/ttl")
                .is_some_and(|ttl| !ttl.is_null())
        })
}

/// A file or the final inline config in OpenCode's cache settings.
enum CacheLayer<'a> {
    File(&'a Layer),
    Inline(&'a Site, &'a Map<String, Value>),
}

impl CacheLayer<'_> {
    fn config(&self) -> &Map<String, Value> {
        match self {
            Self::File(layer) => &layer.config,
            Self::Inline(_, config) => config,
        }
    }

    fn owner(&self, key: &str) -> SettingOwner {
        match self {
            Self::File(layer) => SettingOwner::key(&layer.file, key),
            Self::Inline(source, _) => SettingOwner::new(Site::Inline {
                source: Box::new((*source).clone()),
                key: key.into(),
            }),
        }
    }
}

/// Whether the layers leave warming on for some Anthropic model: the last `warming` each
/// level sets, a model's outranking the provider's and the provider's the top-level one,
/// set to anything but `false`.
fn warms_anthropic(layers: &[CacheLayer<'_>]) -> bool {
    let last = |pointer: &str| {
        layers.iter().rev().find_map(|l| {
            let anthropic = members(l.config().get("providers")).get(ANTHROPIC);
            let value = match pointer.strip_prefix("/models/") {
                Some(model) => anthropic?
                    .get("models")?
                    .get(model)?
                    .pointer("/settings/cache/warming"),
                None if pointer.is_empty() => l.config().get("warming"),
                None => anthropic?.pointer(pointer),
            };
            value.filter(|v| !v.is_null())
        })
    };
    let on = |value: Option<&Value>| value.is_some_and(|v| *v != Value::Bool(false));
    let provider = last("/settings/cache/warming").or_else(|| last(""));
    on(provider)
        || layers
            .iter()
            .flat_map(|l| {
                let anthropic = members(l.config().get("providers")).get(ANTHROPIC);
                members(anthropic.and_then(|a| a.get("models"))).keys()
            })
            .any(|model| on(last(&format!("/models/{model}"))))
}

/// The environment OpenCode runs with for the data directory at `root`: the shell's overrides
/// belong only to the directory this shell's OpenCode uses.
fn shell_env(options: &crate::discovery::DiscoveryOptions, root: &str) -> Env {
    let active = data_dir(&options.home, &options.env);
    let active = realpath(&active).unwrap_or(active);
    if active == root {
        options.env.clone()
    } else {
        Env::default()
    }
}

/// Only what a layer sets for the Anthropic prompt cache, so a kept stack holds none of the
/// keys or headers the rest of its file may.
fn cache_only(settings: &Map<String, Value>) -> Map<String, Value> {
    let object = |key: &str, value: Value| Value::Object(Map::from_iter([(key.into(), value)]));
    let cache = |settings: &Value| {
        let cache = settings.pointer("/settings/cache")?.clone();
        Some(object("settings", object("cache", cache)))
    };
    let mut config = Map::new();
    if let Some(warming) = settings.get("warming") {
        config.insert("warming".into(), warming.clone());
    }
    let anthropic = members(settings.get("providers")).get(ANTHROPIC);
    let mut kept = anthropic
        .and_then(cache)
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let models: Map<String, Value> = members(anthropic.and_then(|a| a.get("models")))
        .iter()
        .filter_map(|(id, model)| Some((id.clone(), cache(model)?)))
        .collect();
    if !models.is_empty() {
        kept.insert("models".into(), Value::Object(models));
    }
    if !kept.is_empty() {
        config.insert("providers".into(), object(ANTHROPIC, Value::Object(kept)));
    }
    config
}

/// Where a profile's `OPENCODE_CONFIG_CONTENT` comes from.
pub(crate) struct Inline<'a> {
    /// The owner its settings are named under, such as a T3 instance's environment entry.
    pub owner: SettingOwner,
    /// Why its value can't be read, as a T3 instance's secret value can't.
    pub secret: Option<&'a str>,
}

impl Inline<'_> {
    /// The shell's own variable, as native OpenCode reads it.
    pub(crate) fn shell() -> Inline<'static> {
        Inline {
            owner: SettingOwner::env(CONFIG_CONTENT),
            secret: None,
        }
    }
}

/// The layers a data directory's shell reads for the Anthropic prompt cache, around whichever
/// project's files a session's directory adds.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CacheStack {
    files: Vec<Layer>,
    managed: Vec<Layer>,
    /// `OPENCODE_CONFIG_CONTENT`'s layer, read after every file, or why what it sets is
    /// unknown.
    inline: Result<Option<Map<String, Value>>, String>,
    /// The owner that names the inline layer's settings.
    inline_owner: SettingOwner,
    settings_file: String,
}

impl CacheStack {
    /// The stack `files` and `env`'s inline config, from `source`, make, with user settings in
    /// `settings_file`.
    fn of(
        files: &[Layer],
        managed: &[Layer],
        env: &Env,
        settings_file: &str,
        source: &Inline<'_>,
    ) -> Self {
        let content = env.get(CONFIG_CONTENT).filter(|c| !c.is_empty());
        let inline = match (source.secret, content.map(|c| parse_config(c))) {
            (Some(why), _) => Err(format!("{why}, so the cache.ttl it may set is unknown")),
            (None, Some(Some(Value::Object(config)))) => Ok(Some(cache_only(&config))),
            (None, Some(_)) => Err(format!(
                "{} is not a JSONC object, so the cache.ttl it may set is unknown",
                source.owner
            )),
            (None, None) => Ok(None),
        };
        Self {
            files: files
                .iter()
                .map(|l| Layer {
                    file: l.file.clone(),
                    config: cache_only(&l.config),
                })
                .collect(),
            managed: managed
                .iter()
                .map(|l| Layer {
                    file: l.file.clone(),
                    config: cache_only(&l.config),
                })
                .collect(),
            inline,
            inline_owner: source.owner.clone(),
            settings_file: settings_file.into(),
        }
    }

    /// Every layer in OpenCode's order with `project`'s between the files and the inline one.
    /// Or why the inline layer is unknown.
    fn with<'a>(&'a self, project: &'a [Layer]) -> Result<Vec<CacheLayer<'a>>, &'a str> {
        let inline = self.inline.as_ref().map_err(String::as_str)?;
        Ok(self
            .files
            .iter()
            .chain(project)
            .map(CacheLayer::File)
            .chain(
                inline
                    .iter()
                    .map(|config| CacheLayer::Inline(&self.inline_owner.site, config)),
            )
            .chain(self.managed.iter().map(CacheLayer::File))
            .collect())
    }

    /// The Anthropic cache lifetime sessions under `project` run with.
    pub(crate) fn ttl(&self, project: &[Layer]) -> TtlControl {
        let layers = match self.with(project) {
            Ok(layers) => layers,
            Err(reason) => {
                return TtlControl {
                    value: None,
                    owner: self.inline_owner.clone(),
                    reason: reason.into(),
                    varies: false,
                };
            }
        };
        // Inline config is read last, but a per-model TTL in any layer still wins.
        if let Some(layer) = layers.iter().rev().find(|l| model_ttl(l.config())) {
            return TtlControl {
                value: None,
                owner: layer.owner("providers.anthropic.models"),
                reason: "an Anthropic model sets its own cache.ttl, which outranks the provider's"
                    .into(),
                varies: false,
            };
        }
        let Some((layer, ttl)) = layers
            .iter()
            .rev()
            .find_map(|l| Some((l, provider_ttl(l.config())?)))
        else {
            return TtlControl {
                value: Some(Ttl::FiveMinutes),
                owner: SettingOwner::key(&self.settings_file, TTL_KEY),
                reason: "OpenCode sends no cache lifetime while cache.ttl is unset, so Anthropic keeps its 5m default".into(),
                varies: false,
            };
        };
        let value = anthropic_lifetime(ttl);
        TtlControl {
            value,
            owner: layer.owner(TTL_KEY),
            reason: match value {
                Some(_) => "current user setting".into(),
                None => {
                    "Anthropic takes only 5m or 1h, and OpenCode sends any other value as given"
                        .into()
                }
            },
            varies: false,
        }
    }

    /// Whether `project` changes the lifetime or the setting that owns it, which an edit
    /// outside it would then not reach.
    pub(crate) fn ttl_varies(&self, project: &[Layer]) -> bool {
        let (here, global) = (self.ttl(project), self.ttl(&[]));
        here.value != global.value || here.owner != global.owner
    }

    /// Whether warming may ping sessions under `project`; unknown inline content may.
    pub(crate) fn warms(&self, project: &[Layer]) -> bool {
        self.with(project)
            .map_or(true, |layers| warms_anthropic(&layers))
    }
}

/// The Anthropic provider's `cache.ttl` a config sets.
fn provider_ttl(config: &Map<String, Value>) -> Option<&Value> {
    config
        .get("providers")?
        .get(ANTHROPIC)?
        .pointer("/settings/cache/ttl")
        .filter(|ttl| !ttl.is_null())
}

/// One OpenCode data directory's current settings, without reading its history, with its
/// `OPENCODE_CONFIG_CONTENT` from `inline`.
pub(crate) fn profile(
    options: &crate::discovery::DiscoveryOptions,
    canonical: String,
    alias: String,
    key: &str,
    inline: &Inline<'_>,
) -> Result<Profile, ScanError> {
    let env = &shell_env(options, &canonical);
    let layers = layers(options, env)?;
    let (managed, managed_unresolved) = managed_layers(options)?;
    let mut all_layers = layers.clone();
    all_layers.extend(managed.clone());
    let config = merged(&all_layers);
    // Managed policies are evaluated before all file-backed user and project policies even
    // though their settings load last and override the merged config.
    let mut policy_layers = managed.clone();
    policy_layers.extend(layers.clone());
    let managed_files: HashSet<&str> = managed.iter().map(|l| l.file.as_str()).collect();
    let mut policy_off: Vec<(String, Control)> = managed_policy_controls(&policy_layers, &config)
        .into_iter()
        .filter(|(file, _)| managed_files.contains(file.as_str()))
        .collect();
    policy_off.extend(managed_switches(&managed, &config));
    let settings_file = settings_file(&options.home, env);
    // `OPENCODE_DB` names another database, relative to the data directory; `:memory:` keeps
    // none.
    let database = match env.get("OPENCODE_DB").filter(|d| !d.is_empty()) {
        Some(d) if d == ":memory:" => None,
        Some(d) if std::path::Path::new(d).is_absolute() => Some(d.clone()),
        Some(d) => Some(join(&[&canonical, d])),
        None => Some(join(&[&canonical, DATABASE])),
    };
    let histories = match database.as_deref().map(realpath) {
        None => vec![],
        Some(Ok(database)) => vec![database],
        Some(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => vec![],
        Some(Err(_)) => {
            return Err(crate::discovery::error(
                "cannot inspect OpenCode database",
                database.as_deref().unwrap_or_default(),
                0,
            ));
        }
    };
    // `OPENCODE_CONFIG_CONTENT` is read after every file, so it outranks them.
    let cache = CacheStack::of(&layers, &managed, env, &settings_file, inline);
    // One lifetime covers every agent, so both buckets hold it; the TTL line reads the main.
    let mut ttl = cache.ttl(&[]);
    let warms = cache.warms(&[]);
    if let Some((source, reason)) = &managed_unresolved {
        ttl = TtlControl {
            value: None,
            owner: SettingOwner::key(source, TTL_KEY),
            reason: reason.clone(),
            varies: false,
        };
    }
    let user = all_layers
        .iter()
        .find(|l| l.file == settings_file)
        .map_or_else(Map::new, |l| l.config.clone());
    // `OPENCODE_CONFIG`'s file, which overrides the global one changes are written to.
    let outranking_files = later_layers(&all_layers, &settings_file)
        .iter()
        .filter(|l| !l.config.is_empty())
        .map(|l| l.file.clone())
        .collect();
    let mut pretended_on = vec![];
    if options.defaults {
        let real = crate::discovery::settings(&settings_file, Harness::OpenCode)?;
        pretended_on = switched_off(&real)
            .into_iter()
            .filter(|control| {
                !policy_off
                    .iter()
                    .any(|(file, policy)| crate::defaults::managed_covers(file, policy, control))
            })
            .map(|control| (settings_file.clone(), control))
            .collect();
    }
    let reallowed = skills_reallowed(&all_layers, &settings_file);
    // A project's skill switches resolve over these, as the files really are.
    let real_global = match options.defaults {
        true => real_layers(
            &all_layers
                .iter()
                .map(|l| l.file.clone())
                .collect::<Vec<_>>(),
        )?,
        false => vec![],
    };
    let source = ProfileSource {
        id: identity(key),
        harness: Harness::OpenCode,
        root: canonical,
        alias,
        histories,
        settings_file,
    };
    let compaction = CompactionControls {
        default: WindowControl {
            value: None,
            owner: SettingOwner::default(),
            reason: "OpenCode's compaction is not replayed".into(),
            applicable: false,
            minimum_claude_patch: None,
            comparison_unknown: None,
            unset: true,
            setting: None,
        },
        models: IndexMap::default(),
        capped: false,
        declared: None,
        tuned: IndexMap::default(),
        contexts: IndexMap::default(),
        percent: None,
        layers: None,
        antigravity: None,
    };
    let mut agents = agent_controls(&all_layers);
    let mut unresolved_settings = IndexMap::default();
    if let Some((_, reason)) = managed_unresolved {
        unresolved_settings.insert(MANAGED_UNRESOLVED.into(), reason.clone());
        agents.model = None;
        agents.effort = None;
        agents.unresolved = Some(reason.clone());
        agents.effort_unresolved = Some(reason);
    }
    let profile = Profile {
        settings: [
            (
                RULES,
                all_layers
                    .iter()
                    .any(|l| l.config.get(RULES).is_some_and(Value::is_array)),
            ),
            (REALLOWED, reallowed),
            (WARMING, warms),
        ]
        .into_iter()
        .filter(|(_, set)| *set)
        .map(|(key, _)| (key.to_string(), crate::model::Scalar::Bool(true)))
        .collect(),
        mcp_servers: servers(&config)
            .iter()
            .filter(|s| {
                s.enabled
                    && !policy_decision(&policy_layers, "mcp.use", &s.name)
                        .is_some_and(|(effect, _)| effect == "deny")
            })
            .map(entry)
            .collect(),
        agents,
        outranking_files,
        switched_off: switched_off(&user),
        pretended_on,
        real_global,
        policy_off,
        unresolved_settings,
        cache_stack: Some(cache),
        ..Profile::new(source, ttl, compaction)
    };
    Ok(profile)
}

/// What one tool call in a request was, by name only, never its input or output.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Use {
    /// The `skill` tool loading a skill, by its ID.
    Skill(String),
    /// A Code Mode `execute` script calling `server.tool`.
    Mcp { server: String, tool: String },
    /// Any other tool, which an MCP server configured as `server` owns when named `server_tool`.
    Tool(String),
    /// A person picking a skill for a turn, with `@` or as a skill message, by its ID.
    Selected(String),
}

/// One tool call, by name, and whether it failed.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Call {
    pub session: Text,
    /// Unique within the database: its message's ID and the call's own.
    pub id: String,
    pub time: Millis,
    pub what: Use,
    pub failed: bool,
}

/// One OpenCode database's requests and sessions, ready for the reader.
#[derive(Debug, Default)]
pub(crate) struct History {
    pub requests: Vec<Request>,
    pub sessions: Vec<Session>,
    pub subagents: Vec<Subagent>,
    pub calls: Vec<Call>,
    /// Coverage notes for records that could not be interpreted.
    pub issues: Vec<String>,
    /// What each session last sent besides the conversation, by session key.
    pub contexts: IndexMap<Text, Context>,
}

/// One session's recorded instructions, skill listing and Code Mode catalog, rendered as
/// OpenCode 2 renders them into its prompt.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Context {
    /// Each instruction file's path, and its text as `Instructions from: <path>` and content.
    pub instructions: Vec<(String, String)>,
    /// The skill listing's whole text, and each skill's ID and entry within it.
    pub skills: Option<(String, Vec<(String, String)>)>,
    /// Each Code Mode namespace's name and its catalog lines.
    pub namespaces: Vec<(String, String)>,
    /// Text a host app adds under its own key, such as T3 Code's `api/t3-code`.
    pub apps: Vec<(String, String)>,
}

/// A token count or time: a non-negative integer no larger than 2^53 - 1; None when absent or out of range.
fn number(row: &Row, index: usize) -> rusqlite::Result<Option<i64>> {
    use rusqlite::types::Value as Sql;
    match row.get::<_, Sql>(index)? {
        Sql::Null => Ok(None),
        Sql::Integer(n) if (0..=crate::safe::MAX_SAFE_INTEGER).contains(&n) => Ok(Some(n)),
        Sql::Real(f)
            if f >= 0.0 && f.fract() == 0.0 && f <= crate::safe::MAX_SAFE_INTEGER as f64 =>
        {
            Ok(Some(f as i64))
        }
        // A bad count leaves just that component unknown, like an absent one.
        Sql::Integer(_) | Sql::Real(_) => Ok(None),
        _ => Err(rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Text,
            "invalid token count or time".into(),
        )),
    }
}

/// A short label, such as a model or provider ID; None when absent or not one.
fn name(row: &Row, index: usize) -> rusqlite::Result<Option<String>> {
    use rusqlite::types::Value as Sql;
    Ok(match row.get::<_, Sql>(index)? {
        Sql::Text(text) => label(&Value::String(text)),
        _ => None,
    })
}

/// The tables the database has.
fn tables(tx: &Transaction) -> rusqlite::Result<HashSet<String>> {
    let mut statement = tx.prepare("SELECT name FROM sqlite_master WHERE type = 'table'")?;
    let names = statement.query_map([], |row| row.get::<_, String>(0))?;
    names.collect()
}

/// One assistant step's recorded usage and model, before it becomes a request.
struct Step {
    line: u64,
    id: String,
    session: String,
    time: Millis,
    end: Millis,
    provider: Option<String>,
    model: Option<String>,
    variant: Option<String>,
    agent: Option<String>,
    summary: bool,
    /// Input, output, reasoning, cache reads and cache writes, as OpenCode counts them.
    tokens: [Option<i64>; 5],
    prompt: Prompt,
}

/// What a step's recorded prompt counts measure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Prompt {
    /// What the provider billed, which also filled the window.
    Billed,
    /// How much of the window the final attempt filled; what was billed is not recorded.
    ContextSized,
}

impl Prompt {
    /// What the counts of a step started at `time` on `provider`'s `model` measure. OpenCode
    /// 2.4.4 stores a context size the provider reports in place of the billed prompt, and only
    /// two routes report one: Anthropic Messages, larger when Anthropic answered through its
    /// refusal fallback, and Google Interactions, whose server-side continuation rebills the
    /// prompt. Nothing a step records says which route sent it or whether either happened, so
    /// a Claude or Gemini model, which a gateway such as OpenCode's own can route to either,
    /// or a provider that can route to either, may have been rewritten.
    fn of(time: Millis, provider: Option<&str>, model: Option<&str>) -> Self {
        let anthropic = matches!(provider, Some("anthropic" | "google-vertex-anthropic"))
            || model.is_some_and(|m| m.contains("claude"));
        let google = matches!(
            provider,
            Some("google" | "google-vertex" | "google-ai-plan")
        ) || model.is_some_and(|m| m.contains("gemini"));
        if time >= CONTEXT_SIZED_SINCE && (anthropic || google) {
            Self::ContextSized
        } else {
            Self::Billed
        }
    }
}

/// The usage OpenCode records, normalized: its input excludes cache reads and writes, and its
/// output excludes reasoning, so both are added back. A context-sized prompt fills the window
/// but leaves the billed input, cache reads and writes unknown; output and reasoning are
/// billed either way.
fn usage(tokens: [Option<i64>; 5], prompt: Prompt) -> Usage {
    let [input, output, reasoning, read, write] = tokens;
    let sum = |a: Option<i64>, b: Option<i64>| Some(a? + b?);
    let total = sum(sum(input, read), write);
    let output = sum(output, reasoning);
    match prompt {
        Prompt::Billed => Usage {
            input: total,
            output,
            read,
            write,
            reasoning,
            ..Usage::default()
        },
        Prompt::ContextSized => Usage {
            output,
            reasoning,
            context: total,
            ..Usage::default()
        },
    }
}

/// Assistant steps in OpenCode 2's `session_message`, one request each, and the compactions it
/// records as messages of their own, whose usage is the summary request's.
const V2_STEPS: &str = "SELECT m.rowid, m.id, m.session_id, m.time_created,
    json_extract(m.data, '$.model.providerID'), json_extract(m.data, '$.model.id'),
    json_extract(m.data, '$.model.variant'), json_extract(m.data, '$.agent'),
    json_extract(m.data, '$.time.created'), json_extract(m.data, '$.time.completed'),
    json_type(m.data, '$.tokens'),
    json_extract(m.data, '$.tokens.input'), json_extract(m.data, '$.tokens.output'),
    json_extract(m.data, '$.tokens.reasoning'), json_extract(m.data, '$.tokens.cache.read'),
    json_extract(m.data, '$.tokens.cache.write'),
    json_extract(m.data, '$.summary') IS 1 OR m.type = 'compaction'
  FROM session_message m WHERE m.type IN ('assistant', 'compaction')
  ORDER BY m.session_id, m.seq";

/// Steps in OpenCode 1's `part` table: each `step-finish` part is one request of the
/// assistant message it belongs to, and records only when it finished.
const V1_STEPS: &str = "SELECT p.rowid, p.id, p.session_id, p.time_created,
    json_extract(m.data, '$.providerID'), json_extract(m.data, '$.modelID'),
    json_extract(m.data, '$.variant'),
    coalesce(json_extract(m.data, '$.agent'), json_extract(m.data, '$.mode')),
    p.time_created, p.time_created,
    json_type(p.data, '$.tokens'),
    json_extract(p.data, '$.tokens.input'), json_extract(p.data, '$.tokens.output'),
    json_extract(p.data, '$.tokens.reasoning'), json_extract(p.data, '$.tokens.cache.read'),
    json_extract(p.data, '$.tokens.cache.write'), json_extract(m.data, '$.summary') IS 1
  FROM part p JOIN message m ON m.id = p.message_id
  WHERE json_extract(p.data, '$.type') = 'step-finish'
    AND json_extract(m.data, '$.role') = 'assistant'
  ORDER BY p.session_id, p.id";

/// Where OpenCode 1's rows are numbered, apart from OpenCode 2's in the same database.
const V1_LINES: u64 = 1 << 40;

/// One step row; None for a step OpenCode recorded no usage for, which failed before the
/// provider answered or is still running, so is no billed request yet. `v2` is whether
/// OpenCode 2 wrote it, the only version that can record a context-sized prompt.
fn step(row: &Row, offset: u64, v2: bool) -> rusqlite::Result<Option<Step>> {
    if row.get::<_, Option<String>>(10)?.as_deref() != Some("object") {
        return Ok(None);
    }
    let rowid: i64 = row.get(0)?;
    let time = match number(row, 8)? {
        Some(time) => time,
        None => number(row, 3)?.unwrap_or(0),
    };
    let provider = name(row, 4)?;
    let model = name(row, 5)?;
    let prompt = if v2 {
        Prompt::of(time, provider.as_deref(), model.as_deref())
    } else {
        Prompt::Billed
    };
    Ok(Some(Step {
        line: offset + rowid as u64,
        id: row.get(1)?,
        session: row.get(2)?,
        time,
        end: number(row, 9)?.unwrap_or(time).max(time),
        provider,
        model,
        prompt,
        variant: name(row, 6)?,
        agent: name(row, 7)?,
        summary: row.get(16)?,
        tokens: [
            number(row, 11)?,
            number(row, 12)?,
            number(row, 13)?,
            number(row, 14)?,
            number(row, 15)?,
        ],
    }))
}

/// Tool calls in OpenCode 2's assistant content, by name and skill ID only.
const V2_CALLS: &str = "SELECT m.session_id,
    coalesce(json_extract(m.data, '$.time.created'), m.time_created),
    m.id || ':' || coalesce(json_extract(c.value, '$.id'), c.key),
    json_extract(c.value, '$.name'), json_extract(c.value, '$.state.status'),
    json_extract(c.value, '$.state.input.id')
  FROM session_message m, json_each(m.data, '$.content') c
  WHERE m.type = 'assistant' AND json_extract(c.value, '$.type') = 'tool'";

/// The tools Code Mode scripts called, each named `server.tool`.
const V2_SCRIPT_CALLS: &str = "SELECT m.session_id,
    coalesce(json_extract(m.data, '$.time.created'), m.time_created),
    m.id || ':' || coalesce(json_extract(c.value, '$.id'), c.key) || ':' || t.key,
    json_extract(t.value, '$.tool'), json_extract(t.value, '$.status')
  FROM session_message m, json_each(m.data, '$.content') c,
    json_each(c.value, '$.state.metadata.toolCalls') t
  WHERE m.type = 'assistant' AND json_extract(c.value, '$.type') = 'tool'
    AND json_extract(c.value, '$.name') = 'execute'";

/// Skills a person picked: each `@` skill of a user message, and each skill message.
const V2_SELECTED: &str = "SELECT m.session_id,
    coalesce(json_extract(m.data, '$.time.created'), m.time_created),
    m.id || ':' || s.key, json_extract(s.value, '$.id')
  FROM session_message m, json_each(m.data, '$.skills') s
  WHERE m.type = 'user'
  UNION ALL
  SELECT m.session_id, coalesce(json_extract(m.data, '$.time.created'), m.time_created),
    m.id, json_extract(m.data, '$.skill')
  FROM session_message m WHERE m.type = 'skill'";

/// Tool parts in OpenCode 1's `part` table.
const V1_CALLS: &str = "SELECT p.session_id, p.time_created,
    p.message_id || ':' || coalesce(json_extract(p.data, '$.callID'), p.id),
    json_extract(p.data, '$.tool'), json_extract(p.data, '$.state.status'),
    json_extract(p.data, '$.state.input.name')
  FROM part p WHERE json_extract(p.data, '$.type') = 'tool'";

/// Each session's latest recorded instructions, skills, Code Mode catalog and app text.
const CONTEXTS: &str = "SELECT s.session_id, j.key, b.value
  FROM instruction_state s, json_each(s.current_values) j
  JOIN instruction_blob b ON b.hash = j.value
  WHERE j.key IN ('core/instructions', 'core/skill-guidance', 'core/codemode')
    OR j.key LIKE 'api/%'
  ORDER BY s.session_id, j.key";

/// The skill listing as OpenCode 2 renders it, and each skill's entry in it.
fn skill_listing(skills: &[Value]) -> Option<(String, Vec<(String, String)>)> {
    let mut entries = vec![];
    for skill in skills {
        let field = |key: &str| skill.get(key).and_then(Value::as_str);
        let (id, name, description) = (field("id")?, field("name")?, field("description")?);
        entries.push((
            id.to_string(),
            format!(
                "  <skill>\n    <id>{id}</id>\n    <name>{name}</name>\n    <description>{description}</description>\n  </skill>"
            ),
        ));
    }
    let mut lines = vec![
        "Skills provide specialized instructions and workflows for specific tasks.",
        "Use the skill tool to load a skill when a task matches its description.",
        "The user may also invoke a skill directly. When that happens, its instructions appear in the conversation as a <skill_content> block, the same shape the skill tool returns. A skill that is already present this way does not need to be invoked again.",
    ];
    if entries.is_empty() {
        lines.push("No skills are currently available.");
    } else {
        lines.push("<available_skills>");
        lines.extend(entries.iter().map(|(_, entry)| entry.as_str()));
        lines.push("</available_skills>");
    }
    Some((lines.join("\n"), entries))
}

/// One Code Mode namespace's catalog lines as OpenCode 2 renders them: a heading naming its
/// tool count, then each listed tool's line.
fn namespace(value: &Value) -> Option<(String, String)> {
    let name = value.get("name")?.as_str()?;
    let entries = value.get("entries")?.as_array()?;
    let shown = entries.len() as u64;
    let total = value.get("count").and_then(Value::as_u64).unwrap_or(shown);
    let tools = if total == 1 {
        "1 tool".to_string()
    } else {
        format!("{total} tools")
    };
    let count = if shown == total {
        tools
    } else if shown == 0 {
        format!("{tools}, none shown")
    } else {
        format!("{tools}, {shown} shown")
    };
    let description = value
        .get("description")
        .and_then(Value::as_str)
        .map_or(String::new(), |d| format!(" // {d}"));
    let mut lines = vec![format!("- {name} ({count}){description}")];
    for entry in entries {
        lines.push(entry.get("line")?.as_str()?.to_string());
    }
    Some((server_name(name), lines.join("\n")))
}

/// A Code Mode catalog's server lines, from either OpenCode's legacy or block form.
///
/// The block form identifies ownership by its path. Looking at the rendered text would
/// confuse names such as `github-enterprise` with a `github` server.
fn catalog(value: &Value) -> Option<Vec<(String, String)>> {
    if value.get("header").is_some() || value.get("blocks").is_some() {
        let _header = value.get("header")?.as_str()?;
        let blocks = value.get("blocks")?.as_array()?;
        let mut servers: IndexMap<String, Vec<String>> = IndexMap::default();
        for block in blocks {
            let tag = block.get("_tag")?.as_str()?;
            let text = block.get("text")?.as_str()?;
            let path = match tag {
                "tool" | "namespace" | "unlisted" => block
                    .get("path")?
                    .as_array()?
                    .iter()
                    .map(Value::as_str)
                    .collect::<Option<Vec<_>>>()?,
                "other" | "more" => vec![],
                _ => return None,
            };
            let server = match tag {
                // A namespace always names its owning server by its first path segment.
                "namespace" => path.first().copied(),
                // Any nested block belongs to the server named by its first path segment.
                // Top-level tools and unlisted tools are OpenCode's own.
                _ if path.len() > 1 => path.first().copied(),
                _ => None,
            };
            if let Some(server) = server {
                servers
                    .entry(server_name(server))
                    .or_default()
                    .push(text.to_string());
            }
        }
        return Some(
            servers
                .into_iter()
                .map(|(server, blocks)| (server, blocks.join("\n")))
                .collect(),
        );
    }
    let namespaces = value.get("namespaces")?.as_array()?;
    namespaces.iter().map(namespace).collect()
}

/// A Code Mode namespace's server, without the suffix T3 adds to the MCP server it gives
/// each thread, `t3-code-<16 hex digits>`, so that server is one row.
fn server_name(name: &str) -> String {
    match name.strip_prefix("t3-code-") {
        Some(rest) if rest.len() == 16 && rest.bytes().all(|b| b.is_ascii_hexdigit()) => {
            "t3-code".into()
        }
        _ => name.into(),
    }
}

/// Read one OpenCode database through a read-only snapshot, as the profiles `profiles` share it.
pub(crate) fn read(file: &str, profiles: &[String]) -> Result<History, ScanError> {
    crate::sqlite::Store::OpenCode.read(file, |tx| read_snapshot(tx, file, profiles))
}

/// Every session, request, call and context the snapshot holds.
fn read_snapshot(tx: &Transaction, file: &str, profiles: &[String]) -> rusqlite::Result<History> {
    let tables = tables(tx)?;
    let mut history = History::default();
    // A database OpenCode 2 is still migrating holds sessions in both tables; OpenCode 2's
    // row wins for one in both.
    let session_tables: Vec<&str> = ["session", "session_v2"]
        .into_iter()
        .filter(|t| tables.contains(*t))
        .collect();
    if session_tables.is_empty() {
        return Ok(history);
    }
    let mut sessions: IndexMap<String, Session> = IndexMap::default();
    for session_table in session_tables {
        let mut statement = tx.prepare(&format!(
            "SELECT id, parent_id, directory, version, time_created FROM {session_table}"
        ))?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let cwd: Option<String> = row.get(2)?;
            sessions.insert(
                id.clone(),
                Session {
                    key: identity(&id).into(),
                    id,
                    parent: row.get(1)?,
                    cwd: cwd.filter(|c| crate::safe::is_absolute(c)).map(Text::from),
                    version: name(row, 3)?.map(Text::from),
                    created: number(row, 4)?.unwrap_or(0),
                },
            );
        }
    }
    sessions.sort_by(|_, a, _, b| (a.created, &a.id).cmp(&(b.created, &b.id)));
    let v2 = tables.contains("session_message");
    let v1 = tables.contains("message") && tables.contains("part");
    let mut steps: Vec<Step> = vec![];
    if v2 {
        let mut statement = tx.prepare(V2_STEPS)?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            steps.extend(step(row, 0, true)?);
        }
    }
    // OpenCode 2 imports OpenCode 1's sessions into its own table, so a session holding
    // OpenCode 2 messages is read from those alone.
    let imported: HashSet<String> = if v2 {
        let mut statement = tx.prepare("SELECT DISTINCT session_id FROM session_message")?;
        let ids = statement.query_map([], |row| row.get::<_, String>(0))?;
        ids.collect::<rusqlite::Result<_>>()?
    } else {
        HashSet::default()
    };
    if v1 {
        let mut statement = tx.prepare(V1_STEPS)?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            if let Some(step) = step(row, V1_LINES, false)?
                && !imported.contains(&step.session)
            {
                steps.push(step);
            }
        }
    }
    let location_file: Text = file.into();
    let profiles: crate::model::Profiles = profiles.into();
    // A subagent session's first recorded agent names its kind.
    let mut kinds: HashMap<String, Option<String>> = HashMap::default();
    for step in steps {
        // A message whose session is gone has nowhere to belong.
        let Some(session) = sessions.get(&step.session) else {
            continue;
        };
        if session.parent.is_some() {
            kinds
                .entry(step.session.clone())
                .or_insert_with(|| step.agent.clone());
        }
        let compaction = step.summary || step.agent.as_deref() == Some("compaction");
        let model: Option<Text> = step.model.map(Text::from);
        history.requests.push(Request {
            evidence: RequestEvidence::Measured,
            id: format!("opencode:{}", identity(&step.id)).into(),
            time: step.time,
            end_time: step.end,
            reference: None,
            turn: None,
            parts: vec![BillingPart {
                kind: if compaction {
                    PartKind::Compaction
                } else {
                    PartKind::Message
                },
                model: model.clone(),
                usage: usage(step.tokens, step.prompt),
                tier: Some("standard".into()),
                speed: None,
                geo: None,
            }],
            locations: Few::One(Location {
                file: location_file.clone(),
                line: step.line,
            }),
            t3: None,
            meta: Arc::new(RequestMeta {
                harness: Harness::OpenCode,
                session: session.key.clone(),
                agent: if session.parent.is_some() {
                    Agent::Subagent
                } else {
                    Agent::Main
                },
                mode: step.agent.as_deref().map(Text::from),
                model,
                provider: step.provider.map(Text::from),
                api: Api::Unknown,
                source: compaction.then(|| "compaction".into()),
                trigger: None,
                version: session.version.clone(),
                client: None,
                cwd: session.cwd.clone(),
                // `default` is the model's own default effort, which OpenCode leaves unnamed.
                effort: step.variant.filter(|v| v != "default").map(Text::from),
                server_tools: None,
                profiles: profiles.clone(),
                attempt: None,
                reply_tier: None,
                requested_speed: None,
                requested_ttl: None,
                issues: match step.prompt {
                    Prompt::Billed => vec![STANDARD_TIER.into(), WRITE_LIFETIME.into()],
                    Prompt::ContextSized => {
                        vec![
                            STANDARD_TIER.into(),
                            WRITE_LIFETIME.into(),
                            CONTEXT_SIZED.into(),
                        ]
                    }
                },
            }),
        });
    }
    for session in sessions.values() {
        let Some(parent) = &session.parent else {
            continue;
        };
        history.subagents.push(Subagent {
            harness: Harness::OpenCode,
            session: session.key.clone(),
            parent: Some(identity(parent).into()),
            kind: kinds
                .get(&session.id)
                .cloned()
                .flatten()
                .unwrap_or_else(|| crate::reader::UNRECORDED.into()),
            built_in: None,
            fork: false,
            native: false,
            model: None,
            effort: None,
        });
    }
    let key = |session: &str| -> Text {
        sessions
            .get(session)
            .map_or_else(|| identity(session).into(), |s| s.key.clone())
    };
    for (query, present, v1_rows) in [(V2_CALLS, v2, false), (V1_CALLS, v1, true)] {
        if !present {
            continue;
        }
        let mut statement = tx.prepare(query)?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let session: String = row.get(0)?;
            if v1_rows && imported.contains(&session) {
                continue;
            }
            let Some(tool) = name(row, 3)? else {
                continue;
            };
            let what = match (tool.as_str(), name(row, 5)?) {
                ("skill", Some(skill)) => Use::Skill(skill),
                // A script's calls are read on their own, by the tools they name.
                ("execute", _) if !v1_rows => continue,
                _ => Use::Tool(tool),
            };
            history.calls.push(Call {
                session: key(&session),
                id: row.get(2)?,
                time: number(row, 1)?.unwrap_or(0),
                what,
                failed: row.get::<_, Option<String>>(4)?.as_deref() == Some("error"),
            });
        }
    }
    if v2 {
        let mut statement = tx.prepare(V2_SCRIPT_CALLS)?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let session: String = row.get(0)?;
            // A script calls `server.tool`; a bare name is one of OpenCode's own tools.
            let Some((server, tool)) = name(row, 3)?.and_then(|t| {
                let (server, tool) = t.split_once('.')?;
                Some((server_name(server), tool.to_string()))
            }) else {
                continue;
            };
            history.calls.push(Call {
                session: key(&session),
                id: row.get(2)?,
                time: number(row, 1)?.unwrap_or(0),
                what: Use::Mcp { server, tool },
                failed: row.get::<_, Option<String>>(4)?.as_deref() == Some("error"),
            });
        }
        let mut statement = tx.prepare(V2_SELECTED)?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let session: String = row.get(0)?;
            let Some(skill) = name(row, 3)? else {
                continue;
            };
            history.calls.push(Call {
                session: key(&session),
                id: row.get(2)?,
                time: number(row, 1)?.unwrap_or(0),
                what: Use::Selected(skill),
                failed: false,
            });
        }
    }
    if tables.contains("instruction_state") && tables.contains("instruction_blob") {
        let mut statement = tx.prepare(CONTEXTS)?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let session: String = row.get(0)?;
            let kind: String = row.get(1)?;
            let Some(text) = row.get::<_, Option<String>>(2)? else {
                continue;
            };
            let value: Value = serde_json::from_str(&text).map_err(|_| {
                rusqlite::Error::FromSqlConversionFailure(
                    2,
                    rusqlite::types::Type::Text,
                    "invalid recorded instructions".into(),
                )
            })?;
            let context = history.contexts.entry(key(&session)).or_default();
            match kind.as_str() {
                "core/instructions" => {
                    for file in value.as_array().into_iter().flatten() {
                        let path = file.get("path").and_then(Value::as_str);
                        let content = file.get("content").and_then(Value::as_str);
                        if let (Some(path), Some(content)) = (path, content) {
                            context.instructions.push((
                                path.to_string(),
                                format!("Instructions from: {path}\n{content}"),
                            ));
                        }
                    }
                }
                "core/skill-guidance" => {
                    context.skills = value.as_array().and_then(|s| skill_listing(s));
                }
                "core/codemode" => {
                    if let Some(namespaces) = catalog(&value) {
                        context.namespaces = namespaces;
                    } else {
                        history.issues.push(
                            "OpenCode Code Mode catalog has an unknown shape, so its MCP server schemas are unreadable"
                                .into(),
                        );
                    }
                }
                app => {
                    if let Some(text) = value.as_str() {
                        context.apps.push((app.to_string(), text.to_string()));
                    }
                }
            }
        }
    }
    history.sessions = sessions.into_values().collect();
    Ok(history)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ContextKind, Verdict};
    use crate::test_support::sqlite_writer;
    use crate::test_support::{OPENCODE_START, Workspace, opencode_database, prices};
    use serde_json::json;

    fn text(path: &std::path::Path) -> String {
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn globs_match_as_the_recursive_definition_does() {
        // The definition, which takes exponential time on repeated stars.
        fn reference(pattern: &[u8], text: &[u8]) -> bool {
            match pattern.split_first() {
                None => text.is_empty(),
                Some((b'*', rest)) => (0..=text.len()).any(|i| reference(rest, &text[i..])),
                Some((&c, rest)) => text
                    .split_first()
                    .is_some_and(|(&t, tail)| (c == b'?' || c == t) && reference(rest, tail)),
            }
        }
        // Every pattern over `a`, `*` and `?` up to five long, against every text over `a`
        // and `b` up to five long.
        let all = |alphabet: &[u8]| {
            let mut words: Vec<Vec<u8>> = vec![vec![]];
            let mut last = words.clone();
            for _ in 0..5 {
                last = last
                    .iter()
                    .flat_map(|w| alphabet.iter().map(move |c| [w.as_slice(), &[*c]].concat()))
                    .collect();
                words.extend(last.iter().cloned());
            }
            words
        };
        for pattern in all(b"a*?") {
            for text in all(b"ab") {
                let (p, t) = (
                    str::from_utf8(&pattern).unwrap(),
                    str::from_utf8(&text).unwrap(),
                );
                assert_eq!(glob(p, t), Some(reference(&pattern, &text)), "{p:?} {t:?}");
            }
        }
        assert_eq!(
            (glob("é?", "éa"), glob("?", "éa")),
            (Some(true), Some(false))
        );
        // Repeated stars against a long miss finish at once rather than backtracking forever.
        let stars = "a*".repeat(200) + "b";
        assert_eq!(glob(&stars, &"a".repeat(4000)), Some(false));
        assert_eq!(glob(&stars, &("a".repeat(4000) + "b")), Some(true));
        // Past the cap the match is unknown, and a later rule too long to tell leaves the
        // effect unknown rather than letting an earlier rule's stand.
        let long = "*".repeat(MAX_GLOB + 1);
        assert_eq!(glob(&long, "a"), None);
        let rules = serde_json::json!([
            {"action": "skill", "resource": "s", "effect": "allow"},
            {"action": "skill", "resource": long, "effect": "deny"},
        ]);
        let rules = skill_rules(Some(&rules));
        assert_eq!(effect(&rules, "s"), None);
        assert_eq!(effect(&rules[..1], "s"), Some("allow"));
        // So does a deciding rule whose action can't be told to match `skill`, rather than
        // standing as a definite deny that may not apply.
        let rules = serde_json::json!([
            {"action": "skill", "resource": "s", "effect": "allow"},
            {"action": long, "resource": "s", "effect": "deny"},
        ]);
        let rules = skill_rules(Some(&rules));
        assert_eq!(rules.len(), 2);
        assert_eq!(effect(&rules, "s"), None);
    }

    #[test]
    fn managed_config_outranks_inline_and_user_layers() {
        let w = Workspace::new();
        let data = w.home.join(".local/share/opencode");
        std::fs::create_dir_all(&data).unwrap();
        let root = realpath(&text(&data)).unwrap();
        let config = w.home.join(".config/opencode");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(
            config.join("opencode.json"),
            r#"{"model":"user/model","mcp":{"servers":{"docs":{"type":"remote"}}},"providers":{"anthropic":{"settings":{"cache":{"ttl":"5m"}}}},"agents":{"explore":{"model":"user/explore"}}}"#,
        )
        .unwrap();
        let managed = w.home.join("managed-opencode");
        std::fs::create_dir_all(&managed).unwrap();
        std::fs::write(
            managed.join("opencode.json"),
            r#"{"model":"managed/model","mcp":{"servers":{"docs":{"type":"remote","disabled":true}}},"providers":{"anthropic":{"settings":{"cache":{"ttl":"1h"}}}},"agents":{"explore":{"model":"managed/explore"}}}"#,
        )
        .unwrap();
        let mut options = w.scan_options().discovery;
        options.opencode_system_dir = text(&managed);
        options.env.insert(
            CONFIG_CONTENT.into(),
            r#"{"providers":{"anthropic":{"settings":{"cache":{"ttl":"5m"}}}}}"#.into(),
        );
        let profile = profile(&options, root.clone(), root, "managed", &Inline::shell()).unwrap();
        assert_eq!(profile.ttl.main.value, Some(Ttl::OneHour));
        assert!(
            profile
                .ttl
                .main
                .owner
                .to_string()
                .starts_with(&text(&managed))
        );
        assert!(profile.mcp_servers.is_empty());
        assert_eq!(profile.agents.session.as_ref().unwrap().value, "model");
        assert_eq!(
            profile.agents.definitions[0].model.as_deref(),
            Some("explore")
        );
    }

    #[test]
    fn managed_policy_is_earlier_than_a_user_allow_and_keeps_a_server_off() {
        let w = Workspace::new();
        let data = w.home.join(".local/share/opencode");
        std::fs::create_dir_all(&data).unwrap();
        let root = realpath(&text(&data)).unwrap();
        let config = w.home.join(".config/opencode");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(
            config.join("opencode.json"),
            r#"{"mcp":{"servers":{"docs":{"type":"remote"}}},"policies":[{"action":"mcp.use","resource":"docs","effect":"allow"}]}"#,
        )
        .unwrap();
        let managed = w.home.join("managed-opencode");
        std::fs::create_dir_all(&managed).unwrap();
        std::fs::write(
            managed.join("opencode.json"),
            r#"{"policies":[{"action":"mcp.use","resource":"docs","effect":"deny"}]}"#,
        )
        .unwrap();
        let mut options = w.scan_options().discovery;
        options.opencode_system_dir = text(&managed);
        let profile = profile(&options, root.clone(), root, "policy", &Inline::shell()).unwrap();
        assert!(profile.mcp_servers.is_empty());
        assert!(profile.policy_off.iter().any(|(file, control)| {
            file == &text(&managed.join("opencode.json"))
                && feature(control) == Some((ContextKind::McpServer, "docs"))
        }));
    }

    #[test]
    fn an_earlier_managed_allow_beats_a_later_wildcard_deny() {
        let w = Workspace::new();
        let skills = json!([
            {"id":"docs:deploy", "name":"deploy", "description":"Deploy docs"},
            {"id":"other:deploy", "name":"deploy", "description":"Deploy other"},
            {"id":"browser:help", "name":"help", "description":"Open help"}
        ]);
        let db = sqlite_writer(opencode_database(&w.home));
        db.execute(
            "UPDATE instruction_blob SET value = ?1 WHERE hash = 'h2'",
            [skills.to_string()],
        )
        .unwrap();
        let catalog = json!({"namespaces":[
            {"name":"docs","entries":[{"line":"- read","path":"docs.read"}],"count":1},
            {"name":"browser","entries":[{"line":"- open","path":"browser.open"}],"count":1}
        ]});
        db.execute(
            "UPDATE instruction_blob SET value = ?1 WHERE hash = 'h3'",
            [catalog.to_string()],
        )
        .unwrap();
        drop(db);
        let config = w.home.join(".config/opencode");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(
            config.join("opencode.json"),
            r#"{"mcp":{"servers":{"docs":{"type":"remote"}}}}"#,
        )
        .unwrap();
        let managed = w.home.join("managed-opencode");
        std::fs::create_dir_all(&managed).unwrap();
        std::fs::write(
            managed.join("opencode.json"),
            r#"{"policies":[{"action":"mcp.use","resource":"docs","effect":"allow"}]}"#,
        )
        .unwrap();
        std::fs::write(
            managed.join("opencode.jsonc"),
            r#"{"policies":[{"action":"mcp.use","resource":"*","effect":"deny"}]}"#,
        )
        .unwrap();
        let mut options = w.scan_options();
        options.discovery.defaults = true;
        options.discovery.opencode_system_dir = text(&managed);
        let replay = |options: &crate::reader::ScanOptions| {
            crate::replay::analyze(crate::replay::AnalyzeOptions {
                scan: crate::reader::scan(options).unwrap(),
                catalog: &prices(),
                since: None,
                now: OPENCODE_START + 60_000,
                max_cost_per_use_usd: 1.0,
                reading: None,
            })
            .unwrap()
        };
        let report = replay(&options);
        let profile = report
            .scan
            .profiles
            .iter()
            .find(|p| p.harness == Harness::OpenCode)
            .unwrap();
        assert_eq!(declared(&profile.mcp_servers)[0].name, "docs");
        assert!(
            !profile
                .policy_off
                .iter()
                .any(|(_, control)| { feature(control) == Some((ContextKind::McpServer, "docs")) })
        );
        for name in ["docs:deploy", "other:deploy", "browser:help"] {
            let cost = report
                .context
                .iter()
                .flat_map(|c| std::iter::once(c).chain(&c.details))
                .find(|c| c.name == name)
                .unwrap();
            // Only docs has a declared parent. An unowned skill also stays
            // visible under a wildcard server denial.
            assert_eq!(cost.opencode_parent.is_some(), name == "docs:deploy");
            assert!(cost.current, "{name}");
            assert!(
                crate::defaults::applied(&report.scan.profiles, cost).is_none(),
                "{name}"
            );
        }
        // Scan the unchanged history after policy, then the user's switch, turns
        // the server off. Only docs had an MCP namespace in the recorded catalog.
        std::fs::write(managed.join("opencode.json"), "{}").unwrap();
        for managed_deny in [true, false] {
            if !managed_deny {
                std::fs::write(managed.join("opencode.jsonc"), "{}").unwrap();
                std::fs::write(config.join("opencode.json"),
                    r#"{"mcp":{"servers":{"docs":{"type":"remote","disabled":true},"other":{"type":"remote","disabled":true}}}}"#).unwrap();
                options.discovery.defaults = false;
            }
            let report = replay(&options);
            let docs = report.context.iter().find(|c| c.name == "docs").unwrap();
            let deploy = docs
                .details
                .iter()
                .find(|c| c.name == "docs:deploy")
                .unwrap();
            let denial = crate::defaults::applied(&report.scan.profiles, deploy).unwrap();
            assert_eq!(feature(denial), Some((ContextKind::McpServer, "docs")));
            assert_eq!(denial.path[0] == "policies", managed_deny);
            assert_eq!(deploy.verdict, None);
            for name in ["other:deploy", "browser:help"] {
                let other = report.context.iter().find(|c| c.name == name).unwrap();
                assert!(crate::defaults::applied(&report.scan.profiles, other).is_none());
                assert_eq!(other.verdict, Some(Verdict::Off));
            }
        }
    }

    #[test]
    fn legacy_managed_skill_policy_becomes_a_switch() {
        let w = Workspace::new();
        let data = w.home.join(".local/share/opencode");
        std::fs::create_dir_all(&data).unwrap();
        let root = realpath(&text(&data)).unwrap();
        let managed = w.home.join("managed-opencode");
        std::fs::create_dir_all(&managed).unwrap();
        std::fs::write(
            managed.join("opencode.json"),
            r#"{"policies":[{"action":"integration.use","resource":"skill:review","effect":"deny"}]}"#,
        )
        .unwrap();
        let mut options = w.scan_options().discovery;
        options.opencode_system_dir = text(&managed);
        let profile = profile(
            &options,
            root.clone(),
            root,
            "skill-policy",
            &Inline::shell(),
        )
        .unwrap();
        assert!(
            profile
                .policy_off
                .iter()
                .any(|(_, control)| { feature(control) == Some((ContextKind::Skill, "review")) })
        );
    }

    #[test]
    fn managed_policy_wildcards_cover_servers_and_skills() {
        let layers = [Layer {
            file: "/etc/opencode/opencode.json".into(),
            config: json!({
                "policies": [
                    {"action": "mcp.use", "resource": "docs-*", "effect": "deny"},
                    {"action": "mcp.use", "resource": "docs-admin", "effect": "deny"},
                    {"action": "skill.use", "resource": "internal-*", "effect": "deny"}
                ]
            })
            .as_object()
            .unwrap()
            .clone(),
        }];
        let controls = managed_policy_controls(
            &layers,
            &json!({"mcp": {"servers": {"docs-search": {"type": "remote"}}}})
                .as_object()
                .unwrap()
                .clone(),
        );
        let mcp = controls
            .iter()
            .find(|(_, control)| feature(control) == Some((ContextKind::McpServer, "docs-search")))
            .unwrap();
        assert!(
            controls.iter().any(|(_, control)| {
                feature(control) == Some((ContextKind::McpServer, "docs-*"))
            })
        );
        assert!(controls.iter().any(|(_, control)| {
            feature(control) == Some((ContextKind::McpServer, "docs-admin"))
        }));
        let skill = controls
            .iter()
            .find(|(_, control)| feature(control) == Some((ContextKind::Skill, "internal-*")))
            .unwrap();
        let server = |name: &str| {
            server_off(&Server {
                name: name.into(),
                enabled: true,
                path: vec!["mcp".into(), name.into()],
            })
        };
        assert_eq!(
            policy_target(&mcp.1, &server("docs-search")),
            Some("docs-search")
        );
        assert_eq!(
            policy_target(&mcp.1, &skill_off("docs-search:deploy", false)),
            None
        );
        assert_eq!(
            policy_target(&skill.1, &skill_off("internal-review", true)),
            Some("internal-review")
        );
        assert_eq!(policy_target(&mcp.1, &server("other")), None);
        assert_eq!(
            policy_target(&mcp.1, &skill_off("other:deploy", true)),
            None
        );
    }

    #[test]
    fn unreadable_managed_preferences_leave_opencode_controls_unresolved() {
        let w = Workspace::new();
        let data = w.home.join(".local/share/opencode");
        std::fs::create_dir_all(&data).unwrap();
        let root = realpath(&text(&data)).unwrap();
        let plist = w.home.join("ai.opencode.managed.plist");
        std::fs::write(&plist, "not parsed").unwrap();
        let mut options = w.scan_options().discovery;
        options.opencode_managed_preferences = vec![text(&plist)];
        let profile =
            profile(&options, root.clone(), root, "unresolved", &Inline::shell()).unwrap();
        let reason = profile.unresolved_settings.get(MANAGED_UNRESOLVED).unwrap();
        assert!(reason.contains(&text(&plist)));
        assert!(profile.ttl.main.value.is_none());
        assert!(profile.agents.unresolved.is_some());
    }

    #[test]
    fn invalid_counts_leave_other_database_steps_priced() {
        let w = Workspace::new();
        let file = opencode_database(&w.home);
        sqlite_writer(&file).execute(
            "UPDATE session_message SET data = json_set(data, '$.tokens.input', 9007199254740992) WHERE id = 'msg_1'", []).unwrap();
        let history = read(&text(&file), &["p".into()]).unwrap();
        assert_eq!(history.requests.len(), 3);
        assert_eq!(history.requests[0].parts[0].usage.input, None);
        assert!(history.requests[1].parts[0].usage.input.is_some());
    }

    #[test]
    fn skill_edits_respect_permissions_outside_the_target_file() {
        let w = Workspace::new();
        let data = w.home.join(".local/share/opencode");
        std::fs::create_dir_all(&data).unwrap();
        let root = realpath(&text(&data)).unwrap();
        let dir = w.home.join(".config/opencode");
        std::fs::create_dir_all(&dir).unwrap();
        let mut options = w.scan_options().discovery;
        let load = |o| profile(o, root.clone(), root.clone(), "k", &Inline::shell()).unwrap();
        let custom = w.home.join("custom.json");
        std::fs::write(
            &custom,
            r#"{"permissions":[{"action":"skill","resource":"*","effect":"allow"}]}"#,
        )
        .unwrap();
        options.env.insert("OPENCODE_CONFIG".into(), text(&custom));
        let p = load(&options);
        assert_eq!(p.outranking_files, [text(&custom)]);
        assert!(p.settings.contains_key(REALLOWED));
        let options = w.scan_options().discovery;
        std::fs::write(
            dir.join("config.json"),
            r#"{"permissions":[{"action":"bash","effect":"deny"}]}"#,
        )
        .unwrap();
        std::fs::write(dir.join("opencode.json"), "{}").unwrap();
        assert!(load(&options).settings.contains_key(REALLOWED));
    }

    #[test]
    fn a_database_yields_steps_calls_and_the_context_each_session_last_sent() {
        let w = Workspace::new();
        let file = text(&opencode_database(&w.home));
        let db = sqlite_writer(&file);
        db.execute(
            "INSERT INTO session_v2 VALUES ('ses_catalog', NULL, '/work/repo', '2.6.0', ?1)",
            [OPENCODE_START + 10_000],
        )
        .unwrap();
        db.execute(
            "INSERT INTO instruction_state VALUES ('ses_catalog', ?1)",
            [json!({"core/codemode": "h4"}).to_string()],
        )
        .unwrap();
        drop(db);
        let history = read(&file, &["profile".into()]).unwrap();
        // Two priced main steps and the subagent's; the running step and the user message
        // are no requests.
        assert_eq!(history.requests.len(), 3);
        let first = &history.requests[0];
        assert_eq!(first.time, OPENCODE_START + 1_000);
        assert_eq!(first.end_time, OPENCODE_START + 1_500);
        // OpenCode's input leaves out cache reads and writes, and its output reasoning.
        let u = &first.parts[0].usage;
        assert_eq!(
            (u.input, u.output, u.read, u.write),
            (Some(3000), Some(150), Some(0), Some(2000))
        );
        assert_eq!(first.effort.as_deref(), Some("high"));
        assert_eq!(first.provider.as_deref(), Some("opencode"));
        assert_eq!(first.agent, Agent::Main);
        let sub = &history.requests[2];
        assert_eq!(sub.agent, Agent::Subagent);
        assert_eq!(history.subagents.len(), 1);
        assert_eq!(history.subagents[0].kind, "explore");
        assert_eq!(
            history.subagents[0].parent.as_deref(),
            Some(&*identity("ses_main"))
        );
        let calls: Vec<&Use> = history.calls.iter().map(|c| &c.what).collect();
        assert_eq!(
            calls,
            [
                &Use::Skill("used-skill".into()),
                &Use::Mcp {
                    server: "t3-code".into(),
                    tool: "thread_list".into()
                }
            ]
        );
        let context = &history.contexts[&*identity("ses_main")];
        assert_eq!(
            context.instructions,
            [(
                "/work/repo/AGENTS.md".to_string(),
                "Instructions from: /work/repo/AGENTS.md\nBe brief.\n".to_string()
            )]
        );
        let (listing, skills) = context.skills.as_ref().unwrap();
        let ids: Vec<&str> = skills.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["used-skill", "idle-skill"]);
        assert!(skills.iter().all(|(_, entry)| listing.contains(entry)));
        assert_eq!(
            context.namespaces,
            [(
                "t3-code".to_string(),
                "- t3-code-0123456789abcdef (1 tool) // T3\n- thread_list".to_string()
            )]
        );
        assert_eq!(
            history.contexts[&*identity("ses_catalog")].namespaces,
            context.namespaces
        );
        // Nothing a person typed survives the read.
        assert!(!format!("{history:?}").contains("SYNTHETIC_PROMPT"));
    }

    #[test]
    fn an_unknown_codemode_shape_is_a_coverage_issue() {
        let w = Workspace::new();
        let file = opencode_database(&w.home);
        sqlite_writer(&file)
            .execute(
                "UPDATE instruction_blob SET value = ?1 WHERE hash = 'h4'",
                [json!({"header": "# Code Mode", "blocks": [{"_tag": "future"}]}).to_string()],
            )
            .unwrap();
        let db = sqlite_writer(&file);
        db.execute(
            "INSERT INTO session_v2 VALUES ('ses_catalog', NULL, '/work/repo', '2.6.0', ?1)",
            [OPENCODE_START + 10_000],
        )
        .unwrap();
        db.execute(
            "INSERT INTO instruction_state VALUES ('ses_catalog', ?1)",
            [json!({"core/codemode": "h4"}).to_string()],
        )
        .unwrap();
        drop(db);
        let scan = crate::reader::scan(&w.scan_options()).unwrap();
        assert!(scan.coverage.issues.iter().any(|issue| {
            issue.contains("Code Mode catalog") && issue.contains("unknown shape")
        }));
    }

    #[test]
    fn codemode_blocks_use_path_segments_for_server_ownership() {
        let catalog = json!({
            "header": "# Code Mode",
            "blocks": [
                {"_tag": "tool", "path": ["github-enterprise"], "text": "top-level"},
                {"_tag": "unlisted", "path": ["standalone"], "text": "unlisted"},
                {"_tag": "unlisted", "path": ["github-enterprise", "search"], "text": "nested-unlisted"},
                {"_tag": "other", "text": "other"},
                {"_tag": "more", "text": "more"},
                {"_tag": "namespace", "path": ["github-enterprise", "issues"], "text": "namespace"},
                {"_tag": "tool", "path": ["github-enterprise", "issues", "list"], "text": "nested"}
            ]
        });
        assert_eq!(
            super::catalog(&catalog),
            Some(vec![(
                "github-enterprise".into(),
                "nested-unlisted\nnamespace\nnested".into()
            )])
        );
    }

    #[test]
    fn opencode_1_sessions_are_read_once_beside_opencode_2s_imports() {
        let w = Workspace::new();
        let file = w.home.join("opencode.db");
        let db = sqlite_writer(&file);
        db.execute_batch(
            "CREATE TABLE session (id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT NOT NULL,
               version TEXT NOT NULL, time_created INTEGER NOT NULL);
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
               time_created INTEGER, time_updated INTEGER, data TEXT NOT NULL);
             CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT NOT NULL,
               session_id TEXT NOT NULL, time_created INTEGER, time_updated INTEGER,
               data TEXT NOT NULL);
             CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
               type TEXT NOT NULL, seq INTEGER NOT NULL, time_created INTEGER NOT NULL,
               data TEXT NOT NULL);
             CREATE TABLE session_v2 (id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT NOT NULL,
               version TEXT NOT NULL, time_created INTEGER NOT NULL);
             INSERT INTO session VALUES ('ses_a', NULL, '/work', '1.14.0', 1),
               ('ses_b', NULL, '/work', '1.14.0', 2);
             -- Mid-migration: OpenCode 2 has copied ses_a's session row, not ses_b's.
             INSERT INTO session_v2 VALUES ('ses_a', NULL, '/work', '2.2.0', 1);",
        )
        .unwrap();
        let tokens =
            json!({"input": 10, "output": 1, "reasoning": 0, "cache": {"read": 0, "write": 0}});
        let assistant = json!({"role": "assistant", "providerID": "opencode",
            "modelID": "zen-flash", "mode": "build"});
        let finish = json!({"type": "step-finish", "tokens": tokens}).to_string();
        for (message, session) in [("msg_a", "ses_a"), ("msg_b", "ses_b")] {
            db.execute(
                "INSERT INTO message VALUES (?1, ?2, 1, 1, ?3)",
                rusqlite::params![message, session, assistant.to_string()],
            )
            .unwrap();
        }
        for (part, message, session) in [
            ("prt_a1", "msg_a", "ses_a"),
            ("prt_b1", "msg_b", "ses_b"),
            ("prt_b2", "msg_b", "ses_b"),
        ] {
            db.execute(
                "INSERT INTO part VALUES (?1, ?2, ?3, 5, 5, ?4)",
                rusqlite::params![part, message, session, finish],
            )
            .unwrap();
        }
        // OpenCode 2 imported ses_a into its own table, so its OpenCode 1 step is read no more.
        let step =
            json!({"model": {"id": "zen-flash", "providerID": "opencode"}, "tokens": tokens});
        db.execute(
            "INSERT INTO session_message VALUES ('msg_a2', 'ses_a', 'assistant', 1, 3, ?1)",
            [step.to_string()],
        )
        .unwrap();
        drop(db);
        let history = read(&text(&file), &["profile".into()]).unwrap();
        let versions: Vec<Option<&str>> = history
            .sessions
            .iter()
            .map(|s| s.version.as_deref())
            .collect();
        assert_eq!(versions, [Some("2.2.0"), Some("1.14.0")]);
        let sessions: Vec<&str> = history.requests.iter().map(|r| &*r.session).collect();
        assert_eq!(
            sessions,
            [
                &*identity("ses_a"),
                &*identity("ses_b"),
                &*identity("ses_b")
            ]
        );
        // The two numbering schemes never collide.
        assert!(
            history.requests[1]
                .locations
                .iter()
                .all(|l| l.line > V1_LINES)
        );
    }

    #[test]
    fn an_edit_keeps_the_files_comments_and_layout() {
        let text =
            "{\n  // Mine.\n  \"permission\": {\n    \"skill\": { \"a\": \"deny\", },\n  },\n}\n";
        let edits = [
            Edit {
                path: vec!["permission".into(), "skill".into(), "b".into()],
                value: json!("deny"),
                op: Op::Set,
            },
            Edit {
                path: vec!["mcp".into(), "docs".into(), "enabled".into()],
                value: json!(false),
                op: Op::Set,
            },
            Edit {
                path: vec!["plugin".into()],
                value: json!("x"),
                op: Op::Append,
            },
        ];
        let removal = ["gone".to_string()];
        let edited = edit(text, &edits, &[&removal[..]]).unwrap();
        assert!(edited.contains("// Mine."), "{edited}");
        assert_eq!(
            parse_config(&edited).unwrap(),
            json!({
                "permission": {"skill": {"a": "deny", "b": "deny"}},
                "mcp": {"docs": {"enabled": false}},
                "plugin": ["x"],
            })
        );
        // Adding a member twice adds it once.
        assert_eq!(edit(&edited, &edits, &[]).unwrap(), edited);
        assert!(edit("{ \"mcp\": 1 }", &edits[1..2], &[]).is_err());
        assert!(edit("{ 'single': 1 }", &edits, &[]).is_err());
    }

    #[test]
    fn a_server_is_switched_off_in_the_shape_its_config_declares_it() {
        let v1 =
            json!({"mcp": {"timeout": 5, "docs": {"type": "local"}, "off": {"enabled": false}}});
        let v2 =
            json!({"mcp": {"servers": {"docs": {"type": "remote"}, "off": {"disabled": true}}}});
        let path = |config: &Value| -> Vec<Vec<String>> {
            let entries: Vec<String> = servers(config.as_object().unwrap())
                .iter()
                .filter(|s| s.enabled)
                .map(entry)
                .collect();
            declared(&entries)
                .iter()
                .map(|s| server_off(s).path)
                .collect()
        };
        assert_eq!(path(&v1), [["mcp", "docs", "enabled"]]);
        // OpenCode 2 ignores `enabled` under `mcp.servers`.
        assert_eq!(path(&v2), [["mcp", "servers", "docs", "disabled"]]);
        // It reads OpenCode 1's entries beside its own, and its own wins a shared name.
        let mixed = json!({"mcp": {"timeout": {"catalog": 5}, "servers": {"docs": {"type": "remote"}},
            "docs": {"type": "local", "enabled": false}, "old": {"type": "local"}}});
        assert_eq!(
            path(&mixed),
            [
                vec!["mcp", "servers", "docs", "disabled"],
                vec!["mcp", "old", "enabled"]
            ]
        );
        // A flat server named `timeout` declares its `type`; OpenCode 2's timeouts don't.
        let named = json!({"mcp": {"timeout": {"type": "local"}}});
        assert_eq!(path(&named), [["mcp", "timeout", "enabled"]]);
        assert_eq!(
            switched_off(v2.as_object().unwrap()),
            [Control {
                path: vec![
                    "mcp".into(),
                    "servers".into(),
                    "off".into(),
                    "disabled".into()
                ],
                value: ControlValue::Bool(true),
                append: false,
            }]
        );
        assert_eq!(
            switched_off(v1.as_object().unwrap()),
            [server_off(&Server {
                name: "off".into(),
                enabled: false,
                path: vec!["mcp".into(), "off".into()],
            })]
        );
    }

    #[test]
    fn a_skill_picked_with_at_or_a_skill_message_is_a_use() {
        let w = Workspace::new();
        let file = opencode_database(&w.home);
        let db = sqlite_writer(&file);
        let picked = json!({"text": "SYNTHETIC_PROMPT", "skills": [{"id": "picked"}]});
        let typed = json!({"skill": "typed", "name": "typed", "text": "SYNTHETIC_SKILL"});
        for (id, kind, data) in [("msg_u2", "user", picked), ("msg_s", "skill", typed)] {
            db.execute(
                "INSERT INTO session_message VALUES (?1, 'ses_main', ?2, 9, 1, ?3)",
                rusqlite::params![id, kind, data.to_string()],
            )
            .unwrap();
        }
        drop(db);
        let history = read(&text(&file), &["profile".into()]).unwrap();
        let selected: Vec<&Use> = history
            .calls
            .iter()
            .map(|c| &c.what)
            .filter(|u| matches!(u, Use::Selected(_)))
            .collect();
        assert_eq!(
            selected,
            [
                &Use::Selected("picked".into()),
                &Use::Selected("typed".into())
            ]
        );
        assert!(!format!("{history:?}").contains("SYNTHETIC_"));
    }

    /// A summary step, or one the compaction agent ran, is a compaction request, which the
    /// compaction checks price apart from the turns.
    #[test]
    fn a_summary_or_compaction_agent_step_is_a_compaction() {
        let w = Workspace::new();
        let file = opencode_database(&w.home);
        let db = sqlite_writer(&file);
        let tokens =
            json!({"input": 10, "output": 1, "reasoning": 0, "cache": {"read": 0, "write": 0}});
        let model = json!({"id": "zen-flash", "providerID": "opencode"});
        for (id, seq, data) in [
            (
                "msg_summary",
                4,
                json!({"model": model, "agent": "build", "summary": true, "tokens": tokens}),
            ),
            (
                "msg_compaction",
                5,
                json!({"model": model, "agent": "compaction", "tokens": tokens}),
            ),
        ] {
            db.execute(
                "INSERT INTO session_message VALUES (?1, 'ses_main', 'assistant', ?2, 1, ?3)",
                rusqlite::params![id, seq, data.to_string()],
            )
            .unwrap();
        }
        drop(db);
        let history = read(&text(&file), &["profile".into()]).unwrap();
        let kinds: Vec<(&str, PartKind, Option<&str>)> = history
            .requests
            .iter()
            .map(|r| (&*r.id, r.parts[0].kind, r.source.as_deref()))
            .collect();
        let id = |message: &str| format!("opencode:{}", identity(message));
        let compaction = (PartKind::Compaction, Some("compaction"));
        for message in ["msg_summary", "msg_compaction"] {
            let found = kinds.iter().find(|(i, ..)| *i == id(message)).unwrap();
            assert_eq!((found.1, found.2), compaction, "{message}");
        }
        let turn = kinds.iter().find(|(i, ..)| *i == id("msg_1")).unwrap();
        assert_eq!((turn.1, turn.2), (PartKind::Message, None));
    }

    #[test]
    fn opencode_2_rules_deny_a_skill_by_the_last_rule_naming_it() {
        let config = json!({"permissions": [
            {"action": "skill", "resource": "*", "effect": "allow"},
            {"action": "skill", "resource": "a", "effect": "deny"},
            {"action": "skill", "resource": "b", "effect": "deny"},
            {"action": "skill", "resource": "b", "effect": "allow"},
            {"action": "skill", "resource": "d", "effect": "deny"},
            {"action": "skill", "resource": "d*", "effect": "ask"},
        ]});
        // The last matching rule decides, a later wildcard's included.
        assert_eq!(
            switched_off(config.as_object().unwrap()),
            [skill_off("a", true)]
        );
        // A legacy denial the rules read after it allow again is not off; one no rule
        // matches still is.
        let mut mixed = config.as_object().unwrap().clone();
        mixed.insert(
            "permission".into(),
            json!({"skill": {"b": "deny", "z": "deny"}}),
        );
        let mut narrow = mixed.clone();
        narrow.insert(
            RULES.into(),
            json!([{"action": "skill", "resource": "b", "effect": "allow"}]),
        );
        assert_eq!(switched_off(&mixed), [skill_off("a", true)]);
        assert_eq!(switched_off(&narrow), [skill_off("z", false)]);
        // A legacy denial a wildcard deny rule also matches stays off, by a rule.
        let mut wildcard = mixed.clone();
        wildcard.insert(
            RULES.into(),
            json!([{"action": "skill", "resource": "*", "effect": "deny"}]),
        );
        assert_eq!(
            switched_off(&wildcard),
            [skill_off("b", true), skill_off("z", true)]
        );
        // The rule is appended after the file's own, where it wins, once.
        let off = skill_off("c", true);
        let edits = [Edit {
            path: off.path.clone(),
            value: crate::context::json_value(&off.value),
            op: Op::Append,
        }];
        let text = "{\n  // Mine.\n  \"permissions\": [\n    { \"action\": \"skill\", \"resource\": \"*\", \"effect\": \"allow\" },\n  ],\n}\n";
        let edited = edit(text, &edits, &[]).unwrap();
        assert!(edited.contains("// Mine."), "{edited}");
        let rules = parse_config(&edited).unwrap()["permissions"].clone();
        assert_eq!(
            rules[1],
            json!({"action": "skill", "resource": "c", "effect": "deny"})
        );
        assert_eq!(edit(&edited, &edits, &[]).unwrap(), edited);
        // A wildcard action's allow outranks the denial too.
        let any_action = "{ \"permissions\": [{ \"action\": \"skill\", \"resource\": \"c\", \"effect\": \"deny\" }, { \"action\": \"*\", \"resource\": \"?\", \"effect\": \"allow\" }] }";
        let rules = parse_config(&edit(any_action, &edits, &[]).unwrap()).unwrap();
        assert_eq!(rules["permissions"].as_array().unwrap().len(), 3);
        assert_eq!(
            (glob("do?s", "docs"), glob("*", ""), glob("do?s", "dos")),
            (Some(true), Some(true), Some(false))
        );
        // A later wildcard allow outranks the denial, so it is appended again.
        let wildcard = "{ \"permissions\": [{ \"action\": \"skill\", \"resource\": \"c\", \"effect\": \"deny\" }, { \"action\": \"skill\", \"resource\": \"c*\", \"effect\": \"allow\" }] }";
        let rules = parse_config(&edit(wildcard, &edits, &[]).unwrap()).unwrap();
        assert_eq!(rules["permissions"].as_array().unwrap().len(), 3);
        // A denial an allow follows is no longer in force, so it is appended again.
        let allowed = "{ \"permissions\": [{ \"action\": \"skill\", \"resource\": \"c\", \"effect\": \"deny\" }, { \"action\": \"skill\", \"resource\": \"c\", \"effect\": \"allow\" }] }";
        let rules = parse_config(&edit(allowed, &edits, &[]).unwrap()).unwrap();
        assert_eq!(rules["permissions"].as_array().unwrap().len(), 3);
        assert_eq!(skill_off("c", false).path, ["permission", "skill", "c"]);
    }

    #[test]
    fn a_rule_read_after_the_settings_file_leaves_skills_to_the_person() {
        let layer = |file: &str, config: Value| Layer {
            file: file.into(),
            config: config.as_object().unwrap().clone(),
        };
        let allow = json!([{"action": "skill", "resource": "*", "effect": "allow"}]);
        let global = layer("/g/opencode.jsonc", json!({"permissions": allow.clone()}));
        assert!(!skills_reallowed(
            std::slice::from_ref(&global),
            &global.file
        ));
        let custom = layer("/c.json", json!({"permissions": allow.clone()}));
        assert!(skills_reallowed(&[global.clone(), custom], &global.file));
        let agent = layer(
            "/g/opencode.jsonc",
            json!({"agents": {"build": {"permissions": allow}}}),
        );
        assert!(skills_reallowed(&[agent], &global.file));
    }

    #[test]
    fn opencode_2_agents_name_their_variant_after_the_model() {
        let layers = [Layer {
            file: "/g/opencode.json".into(),
            config: json!({"model": "openrouter/vendor/zen-flash#low",
                    "agent": {"plan": {"model": "openai/m1", "variant": "high"}},
                    "agents": {"explore": {"model": "opencode/zen-flash#max"},
                        "review": {"model": {"providerID": "openai", "model": "m2",
                            "variant": "low"}}}})
            .as_object()
            .unwrap()
            .clone(),
        }];
        let controls = agent_controls(&layers);
        assert_eq!(controls.session.unwrap().value, "vendor/zen-flash");
        let found: Vec<[Option<&str>; 4]> = controls
            .definitions
            .iter()
            .map(|d| {
                [
                    Some(d.name.as_str()),
                    d.model.as_deref(),
                    d.effort.as_deref(),
                    d.key.as_deref(),
                ]
            })
            .collect();
        assert_eq!(
            found,
            [
                [Some("plan"), Some("m1"), Some("high"), Some("agent")],
                [
                    Some("explore"),
                    Some("zen-flash"),
                    Some("max"),
                    Some("agents")
                ],
                [Some("review"), Some("m2"), Some("low"), Some("agents")],
            ]
        );
    }

    #[test]
    fn opencode_db_names_the_database_a_profile_reads() {
        let w = Workspace::new();
        let data = w.home.join(".local/share/opencode");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("other.db"), "").unwrap();
        let canonical = realpath(&text(&data)).unwrap();
        let histories = |database: &str| {
            let mut options = w.scan_options().discovery;
            options.env.insert("OPENCODE_DB".into(), database.into());
            profile(
                &options,
                canonical.clone(),
                canonical.clone(),
                "k",
                &Inline::shell(),
            )
            .unwrap()
            .histories
        };
        assert_eq!(
            histories("other.db"),
            [realpath(&text(&data.join("other.db"))).unwrap()]
        );
        assert!(histories(":memory:").is_empty());
    }

    #[test]
    fn a_project_s_opencode_directories_outrank_its_direct_files() {
        let w = Workspace::new();
        let repo = w.home.join("repo");
        let sub = repo.join("sub");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let mut want = vec![];
        for nested in [false, true] {
            for directory in [&repo, &sub] {
                let directory = if nested {
                    directory.join(".opencode")
                } else {
                    directory.clone()
                };
                std::fs::create_dir_all(&directory).unwrap();
                let file = directory.join("opencode.json");
                std::fs::write(&file, "{}").unwrap();
                want.push(text(&file));
            }
        }
        assert_eq!(project_files(&text(&sub)).unwrap(), want);
    }

    #[test]
    fn a_model_priced_without_cache_reads_prices_a_request_that_read_none() {
        let catalog = prices();
        let mut r = crate::test_support::make_request();
        r.harness = Harness::OpenCode;
        r.provider = Some("opencode".into());
        let part = |read| crate::model::BillingPart {
            model: Some("zen-plain".into()),
            usage: usage(
                [Some(1000), Some(10), Some(0), Some(read), Some(0)],
                Prompt::Billed,
            ),
            ..r.parts[0].clone()
        };
        assert_eq!(
            crate::prices::prefix_spans(&catalog, &r, &part(0)),
            Some(vec![(0.0, 0.0), (f64::INFINITY, 1.0 / 1e6)])
        );
        assert_eq!(crate::prices::prefix_spans(&catalog, &r, &part(5)), None);
    }

    /// Add a main session of `steps` sent straight to Anthropic: each step's minutes after
    /// the start, and its cache reads and writes.
    fn anthropic_session(file: &std::path::Path, cwd: &str, steps: &[(i64, i64, i64)]) {
        let db = sqlite_writer(file);
        db.execute(
            "INSERT INTO session_v2 VALUES ('ses_anthropic', NULL, ?1, '2.4.1', ?2)",
            rusqlite::params![cwd, OPENCODE_START],
        )
        .unwrap();
        for (i, &(minutes, read, write)) in steps.iter().enumerate() {
            let time = OPENCODE_START + minutes * 60_000;
            let step = json!({"model": {"id": "claude-opus-5-5", "providerID": "anthropic"},
                "agent": "build", "time": {"created": time, "completed": time + 1_000},
                "tokens": {"input": 100, "output": 50, "reasoning": 0,
                    "cache": {"read": read, "write": write}}});
            db.execute(
                "INSERT INTO session_message VALUES (?1, 'ses_anthropic', 'assistant', ?2, ?3, ?4)",
                rusqlite::params![format!("msg_a{i}"), i as i64, time, step.to_string()],
            )
            .unwrap();
        }
    }

    /// The report's Anthropic TTL check for a scan of `w`'s home.
    fn anthropic_check(w: &Workspace) -> (crate::model::Report, crate::model::TtlCheck) {
        scanned_anthropic_check(&w.scan_options())
    }

    /// The report's Anthropic TTL check for a scan with `options`.
    fn scanned_anthropic_check(
        options: &crate::reader::ScanOptions,
    ) -> (crate::model::Report, crate::model::TtlCheck) {
        let catalog = prices();
        let report = crate::replay::analyze(crate::replay::AnalyzeOptions {
            scan: crate::reader::scan(options).unwrap(),
            catalog: &catalog,
            since: None,
            now: OPENCODE_START + 3_600_000,
            max_cost_per_use_usd: 1.0,
            reading: None,
        })
        .unwrap();
        let check = report
            .checks
            .iter()
            .find_map(|c| match c {
                crate::model::CheckResult::Ttl(t) if t.harness == Harness::OpenCode => {
                    Some(t.clone())
                }
                _ => None,
            })
            .expect("an Anthropic TTL line");
        (report, check)
    }

    #[test]
    fn anthropic_requests_replay_the_cache_ttl_and_offer_its_jsonc_edit() {
        let w = Workspace::new();
        let file = opencode_database(&w.home);
        // Each request comes back after the 5m cache expired, within the 1h one.
        anthropic_session(
            &file,
            "/work/repo",
            &[(0, 0, 10_000), (20, 0, 10_500), (40, 0, 11_000)],
        );
        let config = w
            .home
            .join(".config")
            .join("opencode")
            .join("opencode.jsonc");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(&config, "{\n  // Mine.\n}\n").unwrap();
        let (report, check) = anthropic_check(&w);
        // Only the Anthropic session's requests: OpenCode's own provider has no TTL to set.
        assert_eq!(check.base.requests, 3);
        assert_eq!(check.base.current, Some(Ttl::FiveMinutes));
        assert_eq!(check.base.recommended, Some(Ttl::OneHour));
        assert_eq!(check.base.action, crate::model::Action::Change);
        // At 5m every request writes its whole prefix at 1.25x input, $5/M; at 1h the later
        // two read the earlier prefix at $0.20/M and write the rest at 2x input, $8/M.
        let five = (10_000.0 + 10_500.0 + 11_000.0) * 5.0 / 1e6;
        let hour = (10_000.0 * 8.0 + 2.0 * 500.0 * 8.0 + (10_000.0 + 10_500.0) * 0.2) / 1e6;
        assert!((check.one_hour_savings_usd - (five - hour)).abs() < 1e-9);
        assert!(check.base.sources[0].contains("opencode.ai"));
        let profile = report
            .scan
            .profiles
            .iter()
            .find(|p| p.harness == Harness::OpenCode)
            .unwrap();
        let how = crate::doctor::check_how(&crate::model::CheckResult::Ttl(check), profile);
        let crate::doctor::How::Edit(patch) = how else {
            panic!("no edit: {how:?}");
        };
        assert_eq!(patch.file, text(&config));
        let edited = edit("{\n  // Mine.\n}\n", &patch.edits, &[]).unwrap();
        assert!(edited.contains("// Mine."), "{edited}");
        assert_eq!(
            parse_config(&edited).unwrap(),
            json!({"providers": {"anthropic": {"settings": {"cache": {"ttl": "1h"}}}}})
        );
    }

    /// A session OpenCode 2.4.3 created before OpenCode began storing context sizes, with
    /// steps from `(id, time, provider, model)`, each recording 100 input, 1,000 cache reads,
    /// 200 cache writes, 40 output and 10 reasoning.
    fn resumed_session(file: &std::path::Path, steps: &[(&str, Millis, &str, &str)]) {
        let db = sqlite_writer(file);
        db.execute(
            "INSERT INTO session_v2 VALUES ('ses_resumed', NULL, '/work/repo', '2.4.3', ?1)",
            [CONTEXT_SIZED_SINCE - 86_400_000],
        )
        .unwrap();
        for (seq, &(id, time, provider, model)) in steps.iter().enumerate() {
            let step = json!({"model": {"id": model, "providerID": provider}, "agent": "build",
                "time": {"created": time, "completed": time + 1_000},
                "tokens": {"input": 100, "output": 40, "reasoning": 10,
                    "cache": {"read": 1000, "write": 200}}});
            db.execute(
                "INSERT INTO session_message VALUES (?1, 'ses_resumed', 'assistant', ?2, ?3, ?4)",
                rusqlite::params![id, seq as i64, time, step.to_string()],
            )
            .unwrap();
        }
    }

    #[test]
    fn a_route_that_can_rebill_leaves_a_later_steps_prompt_unpriced_but_its_window_known() {
        let w = Workspace::new();
        let file = opencode_database(&w.home);
        // When OpenCode's change merged: 2026-12-02T19:49:12Z.
        let after = 1_796_240_952_000;
        resumed_session(
            &file,
            &[
                ("msg_before", after - 1, "anthropic", "claude-opus-5-5"),
                ("msg_after", after, "anthropic", "claude-opus-5-5"),
                ("msg_zen_claude", after, "opencode", "claude-opus-5-5"),
                ("msg_gemini", after, "google", "gemini-4-neon"),
                ("msg_zen_gemini", after, "opencode", "gemini-4-neon"),
                ("msg_zen", after, "opencode", "zen-flash"),
            ],
        );
        let history = read(&text(&file), &["profile".into()]).unwrap();
        let request = |id: &str| {
            let id = format!("opencode:{}", identity(id));
            history
                .requests
                .iter()
                .find(|r| *r.id == *id)
                .unwrap_or_else(|| panic!("no {id}"))
        };
        let billed = Usage {
            input: Some(1300),
            output: Some(50),
            read: Some(1000),
            write: Some(200),
            reasoning: Some(10),
            ..Usage::default()
        };
        let context_sized = Usage {
            output: Some(50),
            reasoning: Some(10),
            context: Some(1300),
            ..Usage::default()
        };
        for (id, usage) in [
            // Started before any OpenCode stored context sizes, so billed.
            ("msg_before", billed),
            ("msg_after", context_sized),
            // OpenCode's own gateway sends Claude through Anthropic Messages too.
            ("msg_zen_claude", context_sized),
            ("msg_gemini", context_sized),
            // And Gemini through Google Interactions.
            ("msg_zen_gemini", context_sized),
            // No other route reports a context size, so its counts stay billed.
            ("msg_zen", billed),
        ] {
            let r = request(id);
            assert_eq!(r.parts[0].usage, usage, "{id}");
            assert_eq!(r.parts[0].usage.window(), Some(1300), "{id}");
            assert_eq!(
                r.issues.iter().any(|i| &**i == CONTEXT_SIZED),
                usage == context_sized,
                "{id}"
            );
        }
        let catalog = prices();
        let before = crate::prices::price_request(&catalog, request("msg_before"));
        // 100 input at $4/M, 1,000 reads at $0.20/M, 200 writes at $5/M and 50 output at $20/M.
        let output = 50.0 * 20.0 / 1e6;
        let whole = (100.0 * 4.0 + 1000.0 * 0.2 + 200.0 * 5.0) / 1e6 + output;
        assert!((before.total_usd.unwrap().to_f64() - whole).abs() < 1e-12);
        // Only the output was billed as recorded, so only it is priced.
        let after = crate::prices::price_request(&catalog, request("msg_after"));
        assert_eq!(after.total_usd, None);
        assert!((after.known_usd.to_f64() - output).abs() < 1e-12);
        assert!(after.assumptions.iter().any(|a| a == CONTEXT_SIZED));
    }

    #[test]
    fn the_cache_ttl_replay_extrapolates_over_steps_whose_billed_prompt_is_unknown() {
        let w = Workspace::new();
        let file = opencode_database(&w.home);
        let since = 1_796_240_952_000;
        let minutes = |m: i64| since + m * 60_000;
        resumed_session(
            &file,
            &[
                ("msg_r1", minutes(-40), "anthropic", "claude-opus-5-5"),
                ("msg_r2", minutes(-20), "anthropic", "claude-opus-5-5"),
                ("msg_r3", minutes(0), "anthropic", "claude-opus-5-5"),
                ("msg_r4", minutes(20), "anthropic", "claude-opus-5-5"),
            ],
        );
        let catalog = prices();
        let scan = crate::reader::scan(&w.scan_options()).unwrap();
        // Their output and window are recorded, so they are not requests with no usage.
        assert_eq!(scan.coverage.missing_usage, 0);
        let report = crate::replay::analyze(crate::replay::AnalyzeOptions {
            scan,
            catalog: &catalog,
            since: None,
            now: minutes(60),
            max_cost_per_use_usd: 1.0,
            reading: None,
        })
        .unwrap();
        let check = report
            .checks
            .iter()
            .find_map(|c| match c {
                crate::model::CheckResult::Ttl(t) if t.harness == Harness::OpenCode => Some(t),
                _ => None,
            })
            .expect("an Anthropic TTL line");
        // The two later steps are counted but not priced, so the line extrapolates over them
        // from the two it priced, with a margin of error.
        assert_eq!(check.base.requests, 4);
        let coverage = check.base.coverage.as_ref().unwrap();
        assert_eq!((coverage.priced, coverage.total), (2, 4));
        assert_eq!(check.base.evidence, crate::model::Evidence::Estimated);
        assert!(check.base.margin.is_some());
        assert_eq!(check.base.recommended, Some(Ttl::OneHour));
    }

    #[test]
    fn opencode_1_steps_stay_billed_whenever_they_ran() {
        let w = Workspace::new();
        let file = w.home.join("opencode.db");
        let db = sqlite_writer(&file);
        db.execute_batch(
            "CREATE TABLE session (id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT NOT NULL,
               version TEXT NOT NULL, time_created INTEGER NOT NULL);
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
               time_created INTEGER, time_updated INTEGER, data TEXT NOT NULL);
             CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT NOT NULL,
               session_id TEXT NOT NULL, time_created INTEGER, time_updated INTEGER,
               data TEXT NOT NULL);
             INSERT INTO session VALUES ('ses_a', NULL, '/work', '1.14.0', 1);",
        )
        .unwrap();
        let assistant = json!({"role": "assistant", "providerID": "anthropic",
            "modelID": "claude-opus-5-5", "mode": "build"});
        db.execute(
            "INSERT INTO message VALUES ('msg_a', 'ses_a', 1, 1, ?1)",
            [assistant.to_string()],
        )
        .unwrap();
        let finish = json!({"type": "step-finish", "tokens":
            {"input": 10, "output": 1, "reasoning": 0, "cache": {"read": 0, "write": 0}}});
        db.execute(
            "INSERT INTO part VALUES ('prt_a', 'msg_a', 'ses_a', ?1, ?1, ?2)",
            rusqlite::params![CONTEXT_SIZED_SINCE + 1, finish.to_string()],
        )
        .unwrap();
        drop(db);
        let history = read(&text(&file), &["profile".into()]).unwrap();
        assert_eq!(history.requests[0].parts[0].usage.input, Some(10));
        assert_eq!(history.requests[0].parts[0].usage.context, None);
    }

    #[test]
    fn a_later_session_on_another_provider_shows_the_installed_version() {
        let w = Workspace::new();
        let file = opencode_database(&w.home);
        anthropic_session(&file, "/work/repo", &[(0, 0, 10_000), (20, 0, 10_500)]);
        let db = sqlite_writer(&file);
        db.execute(
            "UPDATE session_v2 SET version = '1.14.0' WHERE id = 'ses_anthropic'",
            [],
        )
        .unwrap();
        // A later session that never reached Anthropic ran on the upgraded install.
        let time = OPENCODE_START + 30 * 60_000;
        db.execute(
            "INSERT INTO session_v2 VALUES ('ses_other', NULL, '/work/repo', ?1, ?2)",
            rusqlite::params!["2.4.1", time],
        )
        .unwrap();
        let step = json!({"model": {"id": "gpt-6.2-sol", "providerID": "openai"},
            "agent": "build", "time": {"created": time, "completed": time + 1_000},
            "tokens": {"input": 100, "output": 50, "reasoning": 0,
                "cache": {"read": 0, "write": 0}}});
        db.execute(
            "INSERT INTO session_message VALUES ('msg_o0', 'ses_other', 'assistant', 0, ?1, ?2)",
            rusqlite::params![time, step.to_string()],
        )
        .unwrap();
        let (_, check) = anthropic_check(&w);
        assert_eq!(check.base.upgrade, None);
        assert!(
            !check
                .base
                .uncertainty
                .iter()
                .any(|u| u.contains("predates TTL controls")),
            "{:?}",
            check.base.uncertainty
        );
        // Before that upgrade, the line advises it.
        db.execute(
            "UPDATE session_v2 SET version = '1.14.0' WHERE id = 'ses_other'",
            [],
        )
        .unwrap();
        let (_, check) = anthropic_check(&w);
        let upgrade = check.base.upgrade.expect("an upgrade");
        assert_eq!(upgrade.ran.as_deref(), Some("1.14.0"));
        // A session records the version that created it, so resuming one created before the
        // upgrade does not make the older version the latest.
        db.execute_batch(
            "UPDATE session_v2 SET version = '2.4.1' WHERE id = 'ses_anthropic';
             UPDATE session_v2 SET time_created = 0 WHERE id = 'ses_other';",
        )
        .unwrap();
        let (_, check) = anthropic_check(&w);
        assert_eq!(check.base.upgrade, None);
        assert!(
            !check
                .base
                .uncertainty
                .iter()
                .any(|u| u.contains("predates TTL controls"))
        );
    }

    #[test]
    fn a_project_or_model_cache_ttl_leaves_the_anthropic_line_advisory() {
        let w = Workspace::new();
        let file = opencode_database(&w.home);
        let repo = w.home.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        anthropic_session(&file, &text(&repo), &[(0, 0, 10_000), (20, 0, 10_500)]);
        std::fs::write(
            repo.join("opencode.json"),
            r#"{"providers": {"anthropic": {"settings": {"cache": {"ttl": "1h"}}}}}"#,
        )
        .unwrap();
        let (_, check) = anthropic_check(&w);
        assert_eq!(check.base.current, None);
        assert_eq!(check.base.action, crate::model::Action::Advisory);
        std::fs::remove_file(repo.join("opencode.json")).unwrap();
        let config = w
            .home
            .join(".config")
            .join("opencode")
            .join("opencode.json");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(
            &config,
            r#"{"providers": {"anthropic": {"models": {"claude-opus-5-5": {"settings": {"cache": {"ttl": "1h"}}}}}}}"#,
        )
        .unwrap();
        let (_, check) = anthropic_check(&w);
        assert_eq!(check.base.current, None);
        assert_eq!(check.base.action, crate::model::Action::Advisory);
        assert!(
            check
                .base
                .owner
                .to_string()
                .ends_with(":providers.anthropic.models")
        );
    }

    #[test]
    fn config_content_outranks_project_files_and_warming_leaves_the_line_advisory() {
        let w = Workspace::new();
        let file = opencode_database(&w.home);
        let repo = w.home.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        anthropic_session(&file, &text(&repo), &[(0, 0, 10_000), (20, 0, 10_500)]);
        std::fs::write(
            repo.join("opencode.json"),
            r#"{"providers": {"anthropic": {"settings": {"cache": {"ttl": "5m"}}}}}"#,
        )
        .unwrap();
        let config = w
            .home
            .join(".config")
            .join("opencode")
            .join("opencode.json");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(&config, r#"{"warming": {"duration": "30 minutes"}}"#).unwrap();
        // Warming pings no replay prices, so its line only advises.
        let (_, check) = anthropic_check(&w);
        assert_eq!(check.base.action, crate::model::Action::Advisory);
        assert!(check.base.uncertainty.iter().any(|u| u.contains("warming")));
        // The shell's config content is read after every file, the project's included, so
        // what it sets is the current lifetime and warming everywhere.
        let mut options = w.scan_options();
        options.discovery.env.insert(
            "OPENCODE_CONFIG_CONTENT".into(),
            r#"{"warming": false, "providers": {"anthropic": {"settings": {"cache": {"ttl": "1h"}}}}}"#.into(),
        );
        let (_, check) = scanned_anthropic_check(&options);
        assert_eq!(check.base.current, Some(Ttl::OneHour));
        assert!(
            check
                .base
                .owner
                .to_string()
                .starts_with("OPENCODE_CONFIG_CONTENT:")
        );
        assert_eq!(check.base.action, crate::model::Action::Keep);
    }

    #[test]
    fn a_cache_layer_keeps_only_the_anthropic_cache_settings() {
        let layer = Layer {
            file: "/c/opencode.json".into(),
            config: json!({"warming": false,
                "mcp": {"servers": {"docs": {"headers": {"Authorization": "Bearer SECRET"}}}},
                "providers": {"anthropic": {"settings": {"apiKey": "SECRET",
                    "cache": {"ttl": "1h"}},
                    "models": {"m": {"settings": {"apiKey": "SECRET", "cache": {"warming": {}}}},
                        "n": {"settings": {"apiKey": "SECRET"}}}}}})
            .as_object()
            .unwrap()
            .clone(),
        };
        assert_eq!(
            Value::Object(cache_only(&layer.config)),
            json!({"warming": false, "providers": {"anthropic": {
                "settings": {"cache": {"ttl": "1h"}},
                "models": {"m": {"settings": {"cache": {"warming": {}}}}}}}})
        );
    }

    #[test]
    fn warming_counts_only_where_the_anthropic_sessions_ran() {
        let w = Workspace::new();
        let file = opencode_database(&w.home);
        let repo = w.home.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        anthropic_session(&file, &text(&repo), &[(0, 0, 10_000), (20, 0, 10_500)]);
        let config = w
            .home
            .join(".config")
            .join("opencode")
            .join("opencode.json");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(&config, r#"{"warming": {"duration": "30 minutes"}}"#).unwrap();
        // The project turns the global warming off, so its sessions never warm.
        std::fs::write(repo.join("opencode.json"), r#"{"warming": false}"#).unwrap();
        let (_, check) = anthropic_check(&w);
        assert_eq!(check.base.action, crate::model::Action::Change);
        assert!(!check.base.uncertainty.iter().any(|u| u.contains("warming")));
    }

    #[test]
    fn a_compaction_from_any_provider_restarts_the_anthropic_cache() {
        let w = Workspace::new();
        let file = opencode_database(&w.home);
        anthropic_session(&file, "/work/repo", &[(0, 0, 10_000), (20, 0, 10_500)]);
        let db = sqlite_writer(&file);
        let time = OPENCODE_START + 10 * 60_000;
        let compaction = json!({"status": "completed", "reason": "auto",
            "model": {"id": "zen-flash", "providerID": "opencode"},
            "summary": "", "time": {"created": time},
            "tokens": {"input": 500, "output": 80, "reasoning": 0,
                "cache": {"read": 0, "write": 0}}});
        db.execute(
            "INSERT INTO session_message VALUES ('msg_c', 'ses_anthropic', 'compaction', 9, ?1, ?2)",
            rusqlite::params![time, compaction.to_string()],
        )
        .unwrap();
        drop(db);
        let (_, check) = anthropic_check(&w);
        // The summary is OpenCode's own, so only the two Anthropic requests are priced, and
        // at 1h the second reads nothing the first cached: both write their whole prefix.
        assert_eq!(check.base.requests, 2);
        let five = (10_000.0 + 10_500.0) * 5.0 / 1e6;
        let hour = (10_000.0 + 10_500.0) * 8.0 / 1e6;
        assert!((check.one_hour_savings_usd - (five - hour)).abs() < 1e-9);
    }

    #[test]
    fn a_compaction_message_is_its_summary_request() {
        let w = Workspace::new();
        let file = opencode_database(&w.home);
        let db = sqlite_writer(&file);
        let compaction = json!({"status": "completed", "reason": "auto",
            "model": {"id": "zen-flash", "providerID": "opencode"},
            "summary": "SYNTHETIC_SUMMARY", "time": {"created": OPENCODE_START + 3_000},
            "tokens": {"input": 500, "output": 80, "reasoning": 0,
                "cache": {"read": 4000, "write": 0}}});
        let running = json!({"status": "running", "reason": "auto", "summary": "",
            "time": {"created": OPENCODE_START + 4_000}});
        for (id, seq, data) in [("msg_c", 4, compaction), ("msg_r", 5, running)] {
            db.execute(
                "INSERT INTO session_message VALUES (?1, 'ses_main', 'compaction', ?2, 1, ?3)",
                rusqlite::params![id, seq, data.to_string()],
            )
            .unwrap();
        }
        drop(db);
        let history = read(&text(&file), &["profile".into()]).unwrap();
        // The running compaction has recorded no usage yet.
        let summaries: Vec<&Request> = history
            .requests
            .iter()
            .filter(|r| r.parts[0].kind == PartKind::Compaction)
            .collect();
        assert_eq!(summaries.len(), 1);
        let summary = summaries[0];
        assert_eq!(summary.time, OPENCODE_START + 3_000);
        assert_eq!(summary.source.as_deref(), Some("compaction"));
        assert_eq!(summary.parts[0].model.as_deref(), Some("zen-flash"));
        let u = &summary.parts[0].usage;
        assert_eq!(
            (u.input, u.output, u.read),
            (Some(4500), Some(80), Some(4000))
        );
        assert!(!format!("{history:?}").contains("SYNTHETIC_SUMMARY"));
    }

    #[test]
    fn a_later_project_layer_replaces_a_server_whole() {
        let layer = |file: &str, config: Value| Layer {
            file: file.into(),
            config: config.as_object().unwrap().clone(),
        };
        let layers = [
            layer(
                "/r/opencode.json",
                json!({"mcp": {"servers": {"docs": {"type": "remote", "disabled": true}}}}),
            ),
            layer(
                "/r/opencode.jsonc",
                json!({"mcp": {"servers": {"docs": {"type": "remote"}}}}),
            ),
        ];
        let found: Vec<(String, bool)> = project_servers(&layers)
            .into_iter()
            .map(|(_, s)| (s.name, s.enabled))
            .collect();
        assert_eq!(found, [("docs".to_string(), true)]);
        // Re-enabled there, `docs` leaves no reset from the file it overrides.
        assert_eq!(project_resets(&[], &layers), []);
    }

    #[test]
    fn a_project_reset_belongs_to_the_file_that_decides_it() {
        let layer = |file: &str, config: Value| Layer {
            file: file.into(),
            config: config.as_object().unwrap().clone(),
        };
        let layers = [
            layer(
                "/r/opencode.json",
                json!({"mcp": {"servers": {"docs": {"type": "remote"}}, "old": {"enabled": false}},
                    "permission": {"skill": {"kept": "deny", "lifted": "deny"}}}),
            ),
            layer(
                "/r/sub/opencode.json",
                json!({"mcp": {"servers": {"docs": {"type": "remote", "disabled": true}}},
                    "permission": {"skill": {"lifted": "allow"}},
                    "permissions": [{"action": "skill", "resource": "ruled", "effect": "deny"}]}),
            ),
        ];
        let resets = project_resets(&[], &layers);
        let named: Vec<(&str, ContextKind, &str)> = resets
            .iter()
            .map(|(f, c)| {
                let (kind, name) = feature(c).unwrap();
                (f.path.as_str(), kind, name)
            })
            .collect();
        assert_eq!(
            named,
            [
                ("/r/sub/opencode.json", ContextKind::McpServer, "docs"),
                ("/r/opencode.json", ContextKind::McpServer, "old"),
                ("/r/opencode.json", ContextKind::Skill, "kept"),
                ("/r/sub/opencode.json", ContextKind::Skill, "ruled"),
            ]
        );
        assert_eq!(resets[0].1, server_off(&servers(&layers[1].config)[0]));
    }

    #[test]
    fn a_project_skill_switch_resolves_over_the_global_files() {
        let layer = |file: &str, config: Value| Layer {
            file: file.into(),
            config: config.as_object().unwrap().clone(),
        };
        let global = [layer(
            "/g/opencode.json",
            json!({"permissions": [
                {"action": "skill", "resource": "allowed", "effect": "allow"},
                {"action": "skill", "resource": "global", "effect": "deny"},
            ]}),
        )];
        let project = [layer(
            "/r/opencode.json",
            json!({"permission": {"skill": {"allowed": "deny", "global": "deny", "own": "deny"}}}),
        )];
        let resets = project_resets(&global, &project);
        let named: Vec<(&str, ContextKind, &str)> = resets
            .iter()
            .map(|(f, c)| {
                let (kind, name) = feature(c).unwrap();
                (f.path.as_str(), kind, name)
            })
            .collect();
        // The global rule read after it allows `allowed`, and the global file, not the
        // project's, decides `global`; only `own` is the project file's.
        assert_eq!(named, [("/r/opencode.json", ContextKind::Skill, "own")]);
    }

    #[test]
    fn a_server_a_project_redeclares_keeps_no_global_switch() {
        let w = Workspace::new();
        let file = opencode_database(&w.home);
        let repo = w.home.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(
            repo.join("opencode.json"),
            r#"{"permissions":[{"action":"bash","effect":"deny"}],"mcp": {"servers": {"docs": {"type": "remote", "url": "https://p"}, "local": {"type": "remote", "url": "https://l"}}}}"#,
        )
        .unwrap();
        let db = sqlite_writer(&file);
        db.execute(
            "INSERT INTO session_v2 VALUES ('ses_repo', NULL, ?1, '2.2.0', 1)",
            [text(&repo)],
        )
        .unwrap();
        // `docs_x_find` is `docs_x`'s outside the repository, and could be `docs`'s too in it.
        let step = |id: &str| {
            json!({"model": {"id": "zen-flash", "providerID": "opencode"},
                "time": {"created": OPENCODE_START + 9_000},
                "tokens": {"input": 1, "output": 1, "reasoning": 0, "cache": {"read": 0, "write": 0}},
                "content": [{"type": "tool", "id": id, "name": "docs_x_find",
                    "state": {"status": "completed"}}]})
            .to_string()
        };
        // A project that switches `docs` off leaves `docs_x` the only owner.
        let off = w.home.join("off");
        std::fs::create_dir_all(off.join(".git")).unwrap();
        std::fs::write(
            off.join("opencode.json"),
            r#"{"mcp": {"servers": {"docs": {"type": "remote", "url": "https://p", "disabled": true}}}}"#,
        )
        .unwrap();
        db.execute(
            "INSERT INTO session_v2 VALUES ('ses_off', NULL, ?1, '2.2.0', 1)",
            [text(&off)],
        )
        .unwrap();
        for (id, session) in [
            ("msg_outside", "ses_main"),
            ("msg_inside", "ses_repo"),
            ("msg_off", "ses_off"),
        ] {
            db.execute(
                "INSERT INTO session_message VALUES (?1, ?2, 'assistant', 9, ?3, ?4)",
                rusqlite::params![id, session, OPENCODE_START + 9_000, step(id)],
            )
            .unwrap();
        }
        drop(db);
        let config = w.home.join(".config/opencode/opencode.json");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(
            &config,
            r#"{"mcp": {"servers": {"local": {"type": "remote", "url": "https://g"}, "docs_x": {"type": "remote", "url": "https://x"}, "kept": {"type": "remote", "url": "https://k"}}}}"#,
        )
        .unwrap();
        let mut options = w.scan_options();
        // OpenCode's data directory under an XDG variable that names no OpenCode directory
        // is a default one, skipped.
        options
            .discovery
            .env
            .insert("XDG_DATA_HOME".into(), text(&w.home.join("missing")));
        let scan = crate::reader::scan(&options).unwrap();
        let profile = scan
            .profiles
            .iter()
            .find(|p| p.harness == Harness::OpenCode)
            .unwrap();
        let names: Vec<String> = declared(&profile.mcp_servers)
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(names, ["docs_x", "kept"]);
        assert!(profile.settings.contains_key(REALLOWED));
        let calls: Vec<(&str, u64)> = scan
            .exposure
            .tool_calls
            .iter()
            .map(|c| (c.name.as_str(), c.calls))
            .filter(|(name, _)| name.contains("docs"))
            .collect();
        assert_eq!(calls, [("mcp__docs_x__find", 2)]);
        // A project whose settings cannot be read leaves OpenCode's switches to the person
        // and says why, without failing the scan.
        let broken = w.home.join("broken");
        std::fs::create_dir_all(&broken).unwrap();
        std::fs::write(broken.join("opencode.json"), "{ nope").unwrap();
        let db = sqlite_writer(&file);
        db.execute(
            "INSERT INTO session_v2 VALUES ('ses_broken', NULL, ?1, '2.2.0', 1)",
            [text(&broken)],
        )
        .unwrap();
        drop(db);
        let scan = crate::reader::scan(&options).unwrap();
        let profile = scan
            .profiles
            .iter()
            .find(|p| p.harness == Harness::OpenCode)
            .unwrap();
        assert!(profile.mcp_servers.is_empty());
        assert!(profile.settings.contains_key(REALLOWED));
        assert!(
            scan.coverage
                .issues
                .iter()
                .any(|i| i.contains("could not be read"))
        );
    }

    #[test]
    fn a_scan_prices_opencode_and_judges_its_skills_by_their_calls() {
        let w = Workspace::new();
        opencode_database(&w.home);
        let config = w
            .home
            .join(".config")
            .join("opencode")
            .join("opencode.jsonc");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(
            &config,
            "{\n  // Synthetic.\n  \"model\": \"opencode/zen-flash\",\n}\n",
        )
        .unwrap();
        let scan = crate::reader::scan(&w.scan_options()).unwrap();
        let profile = scan
            .profiles
            .iter()
            .find(|p| p.harness == Harness::OpenCode)
            .unwrap();
        assert_eq!(profile.settings_file, text(&config));
        assert_eq!(scan.requests.len(), 3);
        let catalog = prices();
        let first = crate::prices::price_request(&catalog, &scan.requests[0]);
        // 1,000 ordinary input, 2,000 written at the catalog's write rate, and 150 output.
        let want = (1000.0 * 1.0 + 2000.0 * 1.25 + 150.0 * 4.0) / 1e6;
        assert!((first.total_usd.unwrap().to_f64() - want).abs() < 1e-9);
        let report = crate::replay::analyze(crate::replay::AnalyzeOptions {
            scan,
            catalog: &catalog,
            since: None,
            now: OPENCODE_START + 60_000,
            max_cost_per_use_usd: 1.0,
            reading: None,
        })
        .unwrap();
        let row = |name: &str| {
            report
                .context
                .iter()
                .flat_map(|c| std::iter::once(c).chain(&c.details))
                .find(|c| c.name == name)
                .unwrap_or_else(|| panic!("no {name} row"))
        };
        let idle = row("idle-skill");
        assert_eq!(idle.kind, ContextKind::Skill);
        assert_eq!(idle.calls, Some(0));
        assert_eq!(idle.verdict, Some(Verdict::Off));
        assert_eq!(
            idle.control.as_ref().unwrap().path,
            ["permission", "skill", "idle-skill"]
        );
        let used = row("used-skill");
        assert_eq!(used.calls, Some(1));
        assert_eq!(used.verdict, Some(Verdict::Keep));
        let t3 = row("t3-code");
        assert_eq!(t3.calls, Some(1));
        assert_eq!(row("/work/repo/AGENTS.md").kind, ContextKind::Instructions);
        assert!(report.context.iter().all(|c| c.priced > 0));
    }

    #[test]
    fn a_block_catalog_server_uses_its_opencode_switch() {
        let w = Workspace::new();
        opencode_database(&w.home);
        let file = w.home.join(".local/share/opencode/opencode.db");
        let db = sqlite_writer(&file);
        db.execute(
            "UPDATE instruction_blob SET value = (SELECT value FROM instruction_blob WHERE hash = 'h4') WHERE hash = 'h3'",
            [],
        )
        .unwrap();
        drop(db);
        let config = w.home.join(".config/opencode/opencode.jsonc");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(
            &config,
            r#"{"mcp":{"servers":{"t3-code":{"type":"remote","url":"https://example.invalid"}}}}"#,
        )
        .unwrap();
        let scan = crate::reader::scan(&w.scan_options()).unwrap();
        let report = crate::replay::analyze(crate::replay::AnalyzeOptions {
            scan,
            catalog: &prices(),
            since: None,
            now: OPENCODE_START + 60_000,
            max_cost_per_use_usd: 1.0,
            reading: None,
        })
        .unwrap();
        let t3 = report
            .context
            .iter()
            .flat_map(|c| std::iter::once(c).chain(&c.details))
            .find(|c| c.name == "t3-code")
            .expect("the block catalog server row");
        assert_eq!(t3.calls, Some(1));
        assert!(t3.tokens.is_some());
        assert_eq!(
            t3.control.as_ref().unwrap().path,
            ["mcp", "servers", "t3-code", "disabled"]
        );
    }
}
