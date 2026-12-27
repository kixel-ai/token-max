//! What each subagent type or agent role cost, which model it ran on and why.
//!
//! The lines are evidence only. A cheaper model trades capability, and the parent's extra
//! work after a weaker subagent lands in requests no transcript attributes to it, so no
//! saving can be claimed and nothing is recommended.

use crate::owner::SettingOwner;
use std::fs;
use std::time::UNIX_EPOCH;

use serde_json::Value;

use crate::collections::{HashMap, IndexMap, IndexSet};
use crate::controls::{Env, SettingsScope, js_string, members, scoped_environment};
use crate::discovery::{
    DiscoveryOptions, codex_markers, codex_trust, directories, error, existing_directory, join,
    named_profile_files, project_directories, realpath, resolve, settings,
};
use crate::model::{
    Agent, AgentControls, AgentDefinition, Harness, Millis, ModelSource, Owned, Profile,
    Replacement, Request, Scan, Share, SourceShare, Subagent, SubagentCost,
};
use crate::prices::{Catalog, Sample, Sum, price_part, price_request, server_cost};
use crate::reader::UNRECORDED;
use crate::rows::Key;
use crate::safe::{ScanError, label};
use crate::version::{Needs, plain};

/// Claude Code 2.1.198 made the built-in Explore inherit the main model; it ran on Haiku before.
const EXPLORE_INHERITS: Needs = Needs::claude(1, 198);

/// The environment variables subagent controls read by name.
pub(crate) const VARIABLES: &[&str] = &[
    "CLAUDE_CONFIG_DIR",
    "CLAUDE_CODE_SUBAGENT_MODEL",
    "CLAUDE_CODE_SUBAGENT_EFFORT",
    "CLAUDE_CODE_SUBAGENT_MODEL_FORCE",
    "CLAUDE_CODE_DISABLE_EXPLORE_INHERIT_CAP",
];

/// Model families that rank above Opus, whose Explore runs are capped at Opus.
const ABOVE_OPUS: [&str; 2] = ["fable", "mythos"];

/// Codex 0.167's built-in agent roles, none of which sets a model.
const CODEX_ROLES: [&str; 3] = ["default", "explorer", "worker"];

/// Claude model family aliases a definition or call can name.
const FAMILIES: [&str; 5] = ["haiku", "sonnet", "opus", "fable", "mythos"];

/// What a built-in Claude agent's definition sets, as read from Claude Code 2.1.322.
struct BuiltIn {
    name: &'static str,
    /// The definition's model: an alias, `inherit`, or None to take the subagent setting.
    model: Option<&'static str>,
    /// What a same-named replacement must restate to keep behaving like it.
    replacement: &'static str,
}

const BUILT_INS: [BuiltIn; 6] = [
    BuiltIn {
        name: "Explore",
        model: Some("inherit"),
        replacement: "its read-only tool restriction and system prompt, and set omitClaudeMd: true",
    },
    BuiltIn {
        name: "Plan",
        model: Some("inherit"),
        replacement: "its read-only tool restriction and system prompt, and set omitClaudeMd: true",
    },
    BuiltIn {
        name: "general-purpose",
        model: None,
        replacement: "its system prompt",
    },
    BuiltIn {
        name: "statusline-setup",
        model: Some("sonnet"),
        replacement: "its tool restriction and system prompt",
    },
    BuiltIn {
        name: "claude-code-guide",
        model: Some("haiku"),
        replacement: "its tool restriction and system prompt",
    },
    // Haiku where Claude Code enables it for the main model, otherwise inherited.
    BuiltIn {
        name: "web-fetch",
        model: Some("haiku"),
        replacement: "its WebFetch-only tool restriction and system prompt, and set omitClaudeMd: true",
    },
];

fn built_in(kind: &str) -> Option<&'static BuiltIn> {
    BUILT_INS.iter().find(|b| b.name == kind)
}

/// Milliseconds since the epoch at which a file last changed.
pub(crate) fn modified(path: &str) -> Option<Millis> {
    let time = fs::metadata(path).ok()?.modified().ok()?;
    Some(time.duration_since(UNIX_EPOCH).ok()?.as_millis() as Millis)
}

/// Files under `dir` with `extension`, sorted; a missing directory has none.
fn files(dir: &str, extension: &str) -> Result<Vec<String>, ScanError> {
    let mut found = vec![];
    let mut pending = vec![dir.to_string()];
    while let Some(dir) = pending.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if crate::discovery::absent(e.kind()) => continue,
            Err(_) => return Err(error("cannot read agent directory", &dir, 0)),
        };
        for entry in entries {
            let entry = entry.map_err(|_| error("cannot read agent directory", &dir, 0))?;
            let path = join(&[&dir, &entry.file_name().to_string_lossy()]);
            let kind = entry
                .file_type()
                .map_err(|_| error("cannot read agent directory", &dir, 0))?;
            if kind.is_dir() {
                pending.push(path);
            } else if path.ends_with(extension) {
                found.push(path);
            }
        }
    }
    found.sort();
    Ok(found)
}

/// A Claude agent file's frontmatter `name`, `model` and `effort`, never its prompt;
/// none without the `description` Claude Code requires.
fn frontmatter(text: &str) -> Option<(String, Option<String>, Option<String>)> {
    let mut lines = text.trim_start_matches('\u{feff}').lines();
    if lines.next()?.trim_end() != "---" {
        return None;
    }
    let (mut name, mut model, mut effort, mut described) = (None, None, None, false);
    // A description whose value starts on the next line, indented or as a `|` or `>` block.
    let mut continued = false;
    for line in lines {
        let line = line.trim_end();
        if line == "---" {
            // Claude Code skips an agent file without a description.
            return name.filter(|_| described).map(|name| (name, model, effort));
        }
        // A blank line can open a block value, so it leaves a pending description open.
        if line.is_empty() {
            continue;
        }
        if line.starts_with(char::is_whitespace) {
            described |= continued;
            continue;
        }
        continued = false;
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        // A block indicator is read before unquoting: `"> text"` is a quoted string.
        let block = value.trim_start().starts_with(['|', '>']);
        let value = scalar(value);
        let labelled = label(&Value::from(value));
        match key.trim() {
            "name" => name = labelled,
            // Claude Code accepts a long-context model such as `opus[1m]`.
            "model" => {
                model = match value.strip_suffix("[1m]") {
                    Some(id) => label(&Value::from(id)).map(|id| format!("{id}[1m]")),
                    None => labelled,
                }
            }
            "effort" => effort = labelled,
            "description" => {
                continued = value.is_empty() || block;
                described = !continued;
            }
            _ => {}
        }
    }
    None
}

/// A YAML plain or quoted scalar without its trailing comment.
pub(crate) fn scalar(value: &str) -> &str {
    let value = value.trim();
    for quote in ['"', '\''] {
        if let Some(rest) = value.strip_prefix(quote) {
            return rest.split(quote).next().unwrap_or_default();
        }
    }
    // A comment starts at a `#` that begins the value or follows whitespace.
    let end = value
        .char_indices()
        .find(|&(i, c)| c == '#' && (i == 0 || value[..i].ends_with(char::is_whitespace)))
        .map_or(value.len(), |(i, _)| i);
    value[..end].trim_end()
}

/// Claude agent files under `dir`; files without frontmatter define no agent.
fn claude_definitions(dir: &str, project: Option<&str>) -> Result<Vec<AgentDefinition>, ScanError> {
    let mut definitions = vec![];
    for file in files(dir, ".md")? {
        let text = crate::safe::read_regular_capped(&file, crate::safe::MAX_CONFIG_BYTES)
            .map_err(|_| error("cannot read agent file", &file, 0))?;
        let Some((name, model, effort)) = frontmatter(&String::from_utf8_lossy(&text)) else {
            continue;
        };
        definitions.push(AgentDefinition {
            name,
            key: None,
            provider: None,
            modified: modified(&file),
            file,
            project: project.map(str::to_string),
            model,
            effort,
        });
    }
    Ok(definitions)
}

/// Whether an optional role text field is set; None where Codex rejects it as blank or not a
/// string. The text itself is never kept.
fn present(value: Option<&Value>) -> Option<bool> {
    match value {
        None => Some(false),
        Some(Value::String(text)) => (!text.trim().is_empty()).then_some(true),
        Some(_) => None,
    }
}

/// One Codex agent role while its config layers merge.
#[derive(Clone)]
struct Role {
    /// Its role file's model and effort; None for a declaration without a file.
    definition: Option<AgentDefinition>,
    /// The config file that declares it, or its role file when discovered under `agents/`.
    owner: String,
    /// Whether it has the description Codex requires of every role.
    described: bool,
}

/// A Codex role file's name, whether it describes the role, and its model and effort. None
/// where Codex ignores it: it is missing, unreadable or malformed, has a blank field, or was
/// discovered without its own `name` and `developer_instructions`. The file's own `name`
/// overrides the name it was declared under.
fn codex_role_file(file: &str, declared: Option<&str>) -> Option<(String, bool, AgentDefinition)> {
    if !fs::metadata(file).is_ok_and(|m| m.is_file()) {
        return None;
    }
    let role = settings(file, Harness::Codex).ok()?;
    let described = present(role.get("description"))?;
    if !present(role.get("developer_instructions"))? && declared.is_none() {
        return None;
    }
    let name = match role.get("name") {
        Some(Value::String(name)) if !name.trim().is_empty() => label(&Value::from(name.trim()))?,
        None | Some(Value::String(_)) => declared?.to_string(),
        Some(_) => return None,
    };
    let definition = AgentDefinition {
        name: name.clone(),
        file: file.to_string(),
        project: None,
        model: role.get("model").and_then(label),
        effort: role.get("model_reasoning_effort").and_then(label),
        modified: modified(file),
        key: None,
        provider: None,
    };
    Some((name, described, definition))
}

/// Apply one Codex config layer over the lower ones, as Codex 0.167 loads them: its settings
/// replace earlier values key by key, and each role it defines replaces an earlier role of
/// that name, keeping the earlier role file when it names none. Within a layer, a role
/// declared in `[agents]` wins over a file discovered under `agents/`.
fn codex_layer(
    controls: &mut AgentControls,
    roles: &mut IndexMap<String, Role>,
    config: &serde_json::Map<String, Value>,
    file: &str,
    folder: &str,
) -> Result<(), ScanError> {
    let owned = |value: Option<&Value>, key: &str| {
        value.and_then(label).map(|value| Owned {
            value,
            owner: SettingOwner::key(file, key),
        })
    };
    let agents = members(config.get("agents"));
    for (slot, value, key) in [
        (
            &mut controls.review,
            config.get("review_model"),
            "review_model",
        ),
        (
            &mut controls.model,
            agents.get("default_subagent_model"),
            "agents.default_subagent_model",
        ),
        (
            &mut controls.effort,
            agents.get("default_subagent_reasoning_effort"),
            "agents.default_subagent_reasoning_effort",
        ),
    ] {
        if let Some(owned) = owned(value, key) {
            *slot = Some(owned);
        }
    }
    let mut layer: IndexMap<String, Role> = IndexMap::default();
    let mut declared = IndexSet::default();
    for (name, role) in agents {
        let Value::Object(role) = role else { continue };
        let Some(described) = present(role.get("description")) else {
            continue;
        };
        let (name, role) = match role.get("config_file") {
            None => (
                name.clone(),
                Role {
                    definition: None,
                    owner: file.to_string(),
                    described,
                },
            ),
            Some(Value::String(path)) => {
                let path = if crate::safe::is_absolute(path) {
                    path.clone()
                } else {
                    join(&[folder, path])
                };
                declared.insert(path.clone());
                let Some((name, own, definition)) = codex_role_file(&path, Some(name)) else {
                    continue;
                };
                (
                    name,
                    Role {
                        definition: Some(definition),
                        owner: file.to_string(),
                        described: described || own,
                    },
                )
            }
            Some(_) => continue,
        };
        layer.entry(name).or_insert(role);
    }
    for path in files(&join(&[folder, "agents"]), ".toml")? {
        if declared.contains(&path) {
            continue;
        }
        if let Some((name, described, definition)) = codex_role_file(&path, None) {
            layer.entry(name).or_insert(Role {
                definition: Some(definition),
                owner: path,
                described,
            });
        }
    }
    for (name, mut role) in layer {
        if let Some(earlier) = roles.get(&name) {
            role.described |= earlier.described;
            if role.definition.is_none() {
                role.definition.clone_from(&earlier.definition);
            }
        }
        // Codex ignores a role without a description, keeping any earlier one.
        if role.described {
            roles.insert(name, role);
        }
    }
    controls.definitions = roles
        .values()
        .filter_map(|r| r.definition.clone())
        .collect();
    controls.declared = roles
        .iter()
        .filter(|(_, r)| r.definition.is_none())
        .map(|(name, r)| (name.clone(), r.owner.clone()))
        .collect();
    Ok(())
}

/// Whether an environment value turns a Claude Code flag on.
fn enabled(value: Option<&Value>) -> bool {
    value.and_then(crate::controls::env_flag) == Some(true)
}

/// Claude's subagent controls from settings scopes, lowest precedence first, and the
/// launching environment.
fn claude_controls(
    scopes: &[SettingsScope],
    env: &Env,
    definitions: Vec<AgentDefinition>,
    t3: Option<&crate::model::T3Instance>,
) -> AgentControls {
    let environment = scoped_environment(scopes, env);
    let owned = |key: &str| {
        let value = js_string(environment.values.get(key));
        (environment.values.contains_key(key) && !value.is_empty() && value != "inherit").then(
            || Owned {
                value,
                owner: environment.owners[key].clone(),
            },
        )
    };
    let mut controls = AgentControls {
        model: owned("CLAUDE_CODE_SUBAGENT_MODEL"),
        effort: owned("CLAUDE_CODE_SUBAGENT_EFFORT"),
        force: enabled(environment.values.get("CLAUDE_CODE_SUBAGENT_MODEL_FORCE")),
        explore_uncapped: enabled(
            environment
                .values
                .get("CLAUDE_CODE_DISABLE_EXPLORE_INHERIT_CAP"),
        ),
        definitions,
        ..AgentControls::default()
    };
    if let Some(t3) = t3 {
        t3_owned(&mut controls, t3, &environment.owners);
    }
    controls
}

/// Name the T3 settings entry that sets a subagent variable from the instance's own
/// environment, which otherwise reads as an exported variable.
fn t3_owned(
    controls: &mut AgentControls,
    t3: &crate::model::T3Instance,
    owners: &HashMap<String, SettingOwner>,
) {
    let file = join(&[&t3.state, "settings.json"]);
    // An entry the instance sets with no readable value, such as a secret or one under
    // settings that don't resolve, unless a settings file's `env`, which wins, sets it too,
    // even to `inherit` or empty. The merged environment owns every key it can read.
    let (effort, secret): (Vec<&str>, Vec<&str>) = t3
        .environment
        .iter()
        .map(String::as_str)
        .filter(|key| crate::t3::SUBAGENT_ENVIRONMENT.contains(key) && !owners.contains_key(*key))
        .partition(|key| *key == "CLAUDE_CODE_SUBAGENT_EFFORT");
    let unreadable = |keys: &[&str]| match t3.env {
        Some(_) => format!(
            "T3 instance {} sets {} with a value token-max cannot read",
            t3.instance,
            keys.join(", ")
        ),
        None => format!(
            "T3 instance {} sets {}, but its settings do not resolve",
            t3.instance,
            keys.join(", ")
        ),
    };
    // A secret effort leaves only the effort unknown; the others decide the model.
    if !effort.is_empty() && controls.effort_unresolved.is_none() {
        controls.effort_unresolved = Some(unreadable(&effort));
    }
    if !secret.is_empty() && controls.unresolved.is_none() {
        controls.unresolved = Some(unreadable(&secret));
    }
    for owned in [&mut controls.model, &mut controls.effort]
        .into_iter()
        .flatten()
    {
        if let Some(variable) = owned.owner.variable()
            && t3.environment.iter().any(|v| v == variable)
        {
            owned.owner = SettingOwner::instance_env(&file, &t3.instance, variable);
        }
    }
}

/// Resolve every profile's current subagent model and effort controls, and how the project
/// settings and agent files at each recorded subagent directory change them. A directory
/// that no longer exists keeps the profile's controls; the recorded model still has to
/// match them for a source to be named.
pub fn discover(
    options: &DiscoveryOptions,
    profiles: &mut [Profile],
    requests: &[Request],
    earlier: &[Request],
) -> Result<(), ScanError> {
    let env = &options.env;
    let empty = Env::default();
    let default_root = join(&[&options.home, ".claude"]);
    let configured = env.get("CLAUDE_CONFIG_DIR").unwrap_or(&default_root);
    let active = realpath(&resolve(configured)).unwrap_or_default();
    let mut project_agents: HashMap<String, Vec<AgentDefinition>> = HashMap::default();
    for profile in profiles.iter_mut() {
        let cwds: Vec<String> = directories(
            requests
                .iter()
                .chain(earlier)
                .filter(|r| r.agent == Agent::Subagent && r.profiles.contains(&profile.id)),
        )
        .into_iter()
        .map(str::to_string)
        .collect();
        let mut existing = vec![];
        let mut scoped_dirs: IndexMap<String, AgentControls> = IndexMap::default();
        for cwd in cwds {
            if existing_directory(&cwd)? {
                existing.push(cwd);
            }
        }
        let mut agents = match profile.harness {
            Harness::Claude => {
                let user = options.settings(&profile.settings_file, Harness::Claude)?;
                let managed_file = options.managed_settings_file.as_str();
                let policy = crate::discovery::Policy::read(options, &profile.root)?;
                // A T3 instance launches Claude Code under its own environment.
                let local_env = match &profile.t3 {
                    Some(t3) => t3.env.as_ref().unwrap_or(&empty),
                    None if active == profile.root => env,
                    None => &empty,
                };
                let resolve = |scopes: &[SettingsScope], definitions| {
                    let mut agents =
                        claude_controls(scopes, local_env, definitions, profile.t3.as_ref());
                    if let Some(why) = policy.sets(
                        &[],
                        &[
                            "CLAUDE_CODE_SUBAGENT_MODEL",
                            "CLAUDE_CODE_SUBAGENT_MODEL_FORCE",
                            "CLAUDE_CODE_DISABLE_EXPLORE_INHERIT_CAP",
                        ],
                    ) {
                        agents.model = None;
                        agents.unresolved = Some(why);
                    }
                    if let Some(why) = policy.sets(&[], &["CLAUDE_CODE_SUBAGENT_EFFORT"]) {
                        agents.effort = None;
                        agents.effort_unresolved = Some(why);
                    }
                    agents
                };
                let user_scope = SettingsScope {
                    config: &user,
                    file: &profile.settings_file,
                };
                let managed_scope = SettingsScope {
                    config: &policy.managed,
                    file: managed_file,
                };
                let own = claude_definitions(&join(&[&profile.root, "agents"]), None)?;
                let agents = resolve(&[user_scope, managed_scope], own.clone());
                for cwd in existing {
                    let [
                        (project_file, project),
                        (legacy_file, legacy),
                        (local_file, local),
                    ] = match crate::discovery::claude_project_settings(
                        &cwd,
                        options,
                        &mut profile.unreadable_project_files,
                    )? {
                        Ok(read) => read,
                        Err(broken) => {
                            let unresolved = AgentControls {
                                unresolved: Some(crate::discovery::unreadable_project(&broken)),
                                ..agents.clone()
                            };
                            scoped_dirs.insert(cwd, unresolved);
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
                    let mut definitions = own.clone();
                    for dir in project_directories(&cwd, &[".git".into()])? {
                        if !project_agents.contains_key(&dir) {
                            let found = claude_definitions(
                                &join(&[&dir, ".claude", "agents"]),
                                Some(&dir),
                            )?;
                            project_agents.insert(dir.clone(), found);
                        }
                        definitions.extend(project_agents[&dir].iter().cloned());
                    }
                    let scoped = resolve(&scopes, definitions);
                    if scoped != agents {
                        scoped_dirs.insert(cwd, scoped);
                    }
                }
                agents
            }
            // Discovery read OpenCode's global layers, and the scan Antigravity's agent
            // files with each workspace's own; OpenCode's project layers do not change agents yet.
            Harness::OpenCode | Harness::Antigravity => {
                scoped_dirs = profile.agents.directories.clone();
                profile.agents.clone()
            }
            Harness::Codex => {
                let system_file = options.codex_system_config_file.as_str();
                let system = settings(system_file, Harness::Codex)?;
                let user = options.settings(&profile.settings_file, Harness::Codex)?;
                let mut agents = AgentControls::default();
                let mut roles = IndexMap::default();
                for (config, file) in [(&system, system_file), (&user, &*profile.settings_file)] {
                    let folder = crate::discovery::dirname(file);
                    codex_layer(&mut agents, &mut roles, config, file, folder)?;
                }
                // A profile chosen with --profile, which no record names, can replace them.
                let overrides = |config: &serde_json::Map<String, Value>| {
                    ["agents", "review_model", "project_root_markers", "projects"]
                        .iter()
                        .any(|key| config.contains_key(*key))
                };
                let mut selectable: Vec<String> = members(user.get("profiles"))
                    .iter()
                    .filter(|(_, p)| p.as_object().is_some_and(overrides))
                    .map(|(name, _)| format!("{}:profiles.{name}", profile.settings_file))
                    .collect();
                if profile.t3.is_none() {
                    for name in named_profile_files(options, &profile.root)? {
                        let file = join(&[&profile.root, &name]);
                        if overrides(&options.settings(&file, Harness::Codex)?) {
                            selectable.push(file);
                        }
                    }
                }
                if !selectable.is_empty() {
                    agents.unresolved = Some(format!(
                        "{} can override subagent settings, but which profile a run selected is not recorded",
                        selectable.join(", ")
                    ));
                }
                let scopes = [
                    SettingsScope {
                        config: &system,
                        file: system_file,
                    },
                    SettingsScope {
                        config: &user,
                        file: &profile.settings_file,
                    },
                ];
                let session = |layers: &[SettingsScope]| {
                    crate::controls::codex_default(layers, "model").and_then(
                        |(value, file, key)| {
                            Some(Owned {
                                value: label(value)?,
                                owner: SettingOwner::key(file, key),
                            })
                        },
                    )
                };
                agents.session = session(&scopes);
                let markers = codex_markers(&scopes, &profile.settings_file)?;
                for cwd in existing {
                    let paths = project_directories(&cwd, &markers)?;
                    let root = paths.last().expect("cwd is included");
                    let trust = codex_trust(&scopes, &cwd, root);
                    if trust == Some("untrusted") {
                        continue;
                    }
                    let mut scoped = agents.clone();
                    let mut scoped_roles = roles.clone();
                    let mut broken = vec![];
                    let mut projects = Vec::new();
                    // The project root's layer first, the working directory's last.
                    for path in paths.iter().rev() {
                        let folder = join(&[path, ".codex"]);
                        let file = join(&[&folder, "config.toml"]);
                        match options.project_settings(
                            &file,
                            Harness::Codex,
                            &mut profile.unreadable_project_files,
                        ) {
                            Some(config) => {
                                codex_layer(
                                    &mut scoped,
                                    &mut scoped_roles,
                                    &config,
                                    &file,
                                    &folder,
                                )?;
                                projects.push((file, config));
                            }
                            None => broken.push(file),
                        }
                    }
                    if !broken.is_empty() {
                        let unresolved = AgentControls {
                            unresolved: Some(crate::discovery::unreadable_project(&broken)),
                            ..agents.clone()
                        };
                        scoped_dirs.insert(cwd, unresolved);
                        continue;
                    }
                    let mut layers = scopes.to_vec();
                    layers.extend(
                        projects
                            .iter()
                            .map(|(file, config)| SettingsScope { file, config }),
                    );
                    scoped.session = session(&layers);
                    if scoped == agents {
                        continue;
                    }
                    if trust != Some("trusted") {
                        scoped = AgentControls {
                            unresolved: Some(format!(
                                "project config under {root} changes subagent settings, but whether Codex trusts that project is not established"
                            )),
                            ..agents.clone()
                        };
                    }
                    scoped_dirs.insert(cwd, scoped);
                }
                agents
            }
        };
        scoped_dirs.sort_keys();
        agents.directories = scoped_dirs;
        profile.agents = agents;
    }
    Ok(())
}

/// The family alias a Claude model ID belongs to.
fn family(model: &str) -> Option<&'static str> {
    FAMILIES.into_iter().find(|f| model.contains(f))
}

/// What a run's model should be under one rule, checked against what it recorded.
enum Expect<'a> {
    /// A model ID or family alias.
    Model(&'a str),
    /// The parent's model.
    Parent,
    /// Explore's inheritance, capped at Opus above it.
    Capped,
    /// Either of two rules, such as web-fetch's conditional Haiku.
    Either(&'a str),
}

/// One run's recorded facts.
struct Run<'a> {
    subagent: Option<&'a Subagent>,
    model: Option<&'a str>,
    /// The provider its requests recorded, where the harness records one.
    provider: Option<&'a str>,
    parent: Option<&'a str>,
    version: Option<&'a str>,
    cwd: Option<&'a str>,
    start: Millis,
}

impl Run<'_> {
    fn matches(&self, expect: &Expect<'_>) -> bool {
        let Some(model) = self.model else {
            return false;
        };
        let named = |name: &str| {
            let name = name.trim_end_matches("[1m]");
            if FAMILIES.contains(&name) {
                return model.contains(name);
            }
            // An ID also names its dated snapshots, never another model it prefixes.
            model.strip_prefix(name).is_some_and(|rest| {
                rest.is_empty() || {
                    let date = rest.strip_prefix('-').unwrap_or_default().as_bytes();
                    let digits =
                        |range: std::ops::Range<usize>| date[range].iter().all(u8::is_ascii_digit);
                    match date.len() {
                        8 => digits(0..8),
                        10 => {
                            digits(0..4)
                                && date[4] == b'-'
                                && digits(5..7)
                                && date[7] == b'-'
                                && digits(8..10)
                        }
                        _ => false,
                    }
                }
            })
        };
        match expect {
            Expect::Model(name) => named(name),
            Expect::Parent => self.parent == Some(model),
            Expect::Capped => {
                self.parent == Some(model)
                    || (self
                        .parent
                        .and_then(family)
                        .is_some_and(|f| ABOVE_OPUS.contains(&f))
                        && family(model) == Some("opus"))
            }
            Expect::Either(name) => named(name) || self.parent == Some(model),
        }
    }
}

/// The agent definition a run of `kind` used: the closest project file, else the profile's.
/// Directory controls hold only the project files that apply there.
fn definition<'a>(controls: &'a AgentControls, kind: &str) -> Option<&'a AgentDefinition> {
    controls
        .definitions
        .iter()
        .filter(|d| d.name == kind)
        .max_by_key(|d| d.project.as_ref().map_or(0, String::len))
}

/// The controls that decided a run's model in `cwd`, without its effort.
fn model_controls(controls: &AgentControls, cwd: Option<&str>) -> AgentControls {
    AgentControls {
        effort: None,
        effort_unresolved: None,
        directories: IndexMap::default(),
        ..scoped(controls, cwd).clone()
    }
}

/// The controls a run in `cwd` used: its directory's, else the profile's.
fn scoped<'a>(controls: &'a AgentControls, cwd: Option<&str>) -> &'a AgentControls {
    cwd.and_then(|cwd| controls.directories.get(cwd))
        .unwrap_or(controls)
}

/// Where a Claude run's model came from, or why that is unknown.
fn claude_source(run: &Run<'_>, controls: &AgentControls, kind: &str) -> (ModelSource, String) {
    let unknown = |reason: String| (ModelSource::Unknown, reason);
    let Some(recorded) = run.model else {
        return unknown("no model was recorded".into());
    };
    let decided = |(source, detail, expect): (ModelSource, String, Expect<'_>)| {
        if run.matches(&expect) {
            (source, detail)
        } else if matches!(expect, Expect::Parent | Expect::Capped) && run.parent.is_none() {
            unknown(format!(
                "{detail}, but the main model at spawn is not recorded"
            ))
        } else {
            unknown(format!(
                "ran on {recorded}, which current settings do not give ({detail})"
            ))
        }
    };
    let subagent = run.subagent;
    if subagent.is_some_and(|s| s.fork) {
        return decided((
            ModelSource::Inherited,
            "a fork always runs on the main model".into(),
            Expect::Parent,
        ));
    }
    let setting = controls.model.as_ref().map(|m| {
        (
            ModelSource::Setting,
            format!("{}={}", m.owner, m.value),
            Expect::Model(&m.value),
        )
    });
    let inherited = || {
        (
            ModelSource::Inherited,
            "inherits the main model".to_string(),
            Expect::Parent,
        )
    };
    if controls.force {
        // The forced setting replaces call and definition models; Explore keeps its cap
        // only while no subagent model is set.
        if let Some(setting) = setting {
            return decided(setting);
        }
    } else if let Some(call) = subagent.and_then(|s| s.model.as_deref()) {
        return decided(if call == "inherit" {
            (
                ModelSource::Inherited,
                "the Agent call asked to inherit the main model".into(),
                Expect::Parent,
            )
        } else {
            (
                ModelSource::Call,
                format!("the Agent call asked for {call}"),
                Expect::Model(call),
            )
        });
    }
    let definition =
        definition(controls, kind).filter(|_| subagent.is_none_or(|s| s.built_in != Some(true)));
    if let Some(file) = definition {
        if file.modified.is_none_or(|m| m > run.start) {
            return unknown(format!("{} changed after this run started", file.file));
        }
        if !controls.force {
            match file.model.as_deref() {
                Some("inherit") => {
                    return decided((
                        ModelSource::Inherited,
                        format!("model: inherit in {}", file.file),
                        Expect::Parent,
                    ));
                }
                Some(model) => {
                    return decided((
                        ModelSource::Definition,
                        format!("model: {model} in {}", file.file),
                        Expect::Model(model),
                    ));
                }
                None => {}
            }
        }
        return decided(setting.unwrap_or_else(inherited));
    }
    let Some(builtin) =
        built_in(kind).filter(|_| subagent.is_none_or(|s| s.built_in != Some(false)))
    else {
        return match subagent {
            None => unknown("no transcript metadata names its type".into()),
            Some(_) => unknown("no current agent file defines it".into()),
        };
    };
    if builtin.name == "Explore" {
        return match run.version.filter(|v| plain(v).is_some()) {
            None => unknown("the Claude Code version is not recorded as plain digits".into()),
            Some(v) if !EXPLORE_INHERITS.met(Some(v)) => decided((
                ModelSource::Definition,
                "built-in Explore ran on Haiku before Claude Code 2.1.198".into(),
                Expect::Model("haiku"),
            )),
            Some(_) if controls.explore_uncapped => decided((
                ModelSource::Inherited,
                "built-in Explore inherits the main model; CLAUDE_CODE_DISABLE_EXPLORE_INHERIT_CAP lifts its Opus cap".into(),
                Expect::Parent,
            )),
            Some(_) => decided((
                ModelSource::Inherited,
                "built-in Explore inherits the main model, capped at Opus".into(),
                Expect::Capped,
            )),
        };
    }
    match builtin.model {
        _ if controls.force => decided(setting.unwrap_or_else(inherited)),
        Some("inherit") => decided((
            ModelSource::Inherited,
            format!("built-in {kind} inherits the main model"),
            Expect::Parent,
        )),
        Some(alias) if builtin.name == "web-fetch" => {
            let source = if run.matches(&Expect::Model(alias)) {
                ModelSource::Definition
            } else {
                ModelSource::Inherited
            };
            decided((
                source,
                format!(
                    "built-in {kind} runs on {alias} where Claude Code enables it, otherwise inherits the main model"
                ),
                Expect::Either(alias),
            ))
        }
        Some(alias) => decided((
            ModelSource::Definition,
            format!("built-in {kind} runs on {alias}"),
            Expect::Model(alias),
        )),
        None => decided(setting.unwrap_or_else(inherited)),
    }
}

/// Where a Codex run's model came from, or why that is unknown.
fn codex_source(run: &Run<'_>, controls: &AgentControls, kind: &str) -> (ModelSource, String) {
    let Some(recorded) = run.model else {
        return (ModelSource::Unknown, "no model was recorded".into());
    };
    let native = run.subagent.is_some_and(|s| s.native);
    let unknown = |reason: String| (ModelSource::Unknown, reason);
    if native && kind != "review" {
        return unknown(format!(
            "Codex chooses the {kind} subagent's model itself; token-max does not model it"
        ));
    }
    let role = definition(controls, kind).filter(|_| !native);
    if let Some(file) = role
        && file.modified.is_none_or(|m| m > run.start)
    {
        return unknown(format!("{} changed after this run started", file.file));
    }
    // A custom role no layer defines any more may have set a model that is gone now.
    if !native
        && role.is_none()
        && !CODEX_ROLES.contains(&kind)
        && !controls.declared.contains_key(kind)
    {
        return unknown(match kind {
            UNRECORDED => "no record names its agent role".into(),
            _ => format!("no current role file defines {kind}"),
        });
    }
    let (source, detail, expect) = if native {
        // A review that records no parent thread runs on the configured session model.
        match (&controls.review, &controls.session) {
            (Some(review), _) => (
                ModelSource::Setting,
                format!("{}={}", review.owner, review.value),
                Expect::Model(&review.value),
            ),
            (None, Some(session)) if run.parent.is_none() => (
                ModelSource::Inherited,
                format!(
                    "without review_model a review runs on the session model, {}={}",
                    session.owner, session.value
                ),
                Expect::Model(&session.value),
            ),
            (None, _) => (
                ModelSource::Inherited,
                "without review_model a review runs on the session model".into(),
                Expect::Parent,
            ),
        }
    } else if let Some((file, model)) = role.and_then(|d| Some((d, d.model.as_deref()?))) {
        (
            ModelSource::Definition,
            format!("model = {model} in {}", file.file),
            Expect::Model(model),
        )
    } else if let Some(model) = &controls.model {
        (
            ModelSource::Setting,
            format!("{}={}", model.owner, model.value),
            Expect::Model(&model.value),
        )
    } else {
        (
            ModelSource::Inherited,
            "inherits the parent thread's model".into(),
            Expect::Parent,
        )
    };
    if run.matches(&expect) {
        (source, detail)
    } else if matches!(expect, Expect::Parent) && run.parent.is_none() {
        (
            ModelSource::Unknown,
            format!("{detail}, but the parent's model is not recorded"),
        )
    } else {
        // Only a spawned role has a spawn_agent call that could have named another model.
        let call = if native {
            ""
        } else {
            "; the spawn_agent call may have asked for it"
        };
        (
            ModelSource::Unknown,
            format!("ran on {recorded}, which current settings do not give ({detail}){call}"),
        )
    }
}

/// Where an OpenCode subagent run's model came from: its agent's `model`, else the model of
/// the session that started it.
fn opencode_source(run: &Run<'_>, controls: &AgentControls, kind: &str) -> (ModelSource, String) {
    let Some(recorded) = run.model else {
        return (ModelSource::Unknown, "no model was recorded".into());
    };
    let defined = definition(controls, kind).and_then(|d| Some((d, d.model.as_deref()?)));
    if let Some((file, _)) = defined
        && file.modified.is_none_or(|m| m > run.start)
    {
        return (
            ModelSource::Unknown,
            format!("{} changed after this run started", file.file),
        );
    }
    let (source, detail, expect) = match defined {
        Some((file, model)) => (
            ModelSource::Definition,
            format!(
                "{}.{kind}.model = {model} in {}",
                file.key.as_deref().unwrap_or("agents"),
                file.file
            ),
            Expect::Model(model),
        ),
        None => (
            ModelSource::Inherited,
            "inherits the model of the session that started it".into(),
            Expect::Parent,
        ),
    };
    // The same model ID through another provider, or an unrecorded one, is not shown to be
    // the one the definition selects.
    let provider = defined.and_then(|(d, _)| d.provider.as_deref());
    let other_provider = provider.is_some_and(|want| run.provider != Some(want));
    if run.matches(&expect) && !other_provider {
        (source, detail)
    } else if matches!(expect, Expect::Parent) && run.parent.is_none() {
        (
            ModelSource::Unknown,
            format!("{detail}, but the parent's model is not recorded"),
        )
    } else {
        (
            ModelSource::Unknown,
            format!(
                "ran on {}{recorded}, which current settings do not give ({detail})",
                run.provider.map_or(String::new(), |p| format!("{p}/"))
            ),
        )
    }
}

/// Antigravity's built-in subagents; `pro` and `flash` run the model tier of their name, and
/// `self` clones the agent that started it.
const ANTIGRAVITY_BUILT_INS: [&str; 6] = [
    "pro",
    "flash",
    "self",
    "research",
    "browser",
    "image-generator",
];

/// The Antigravity agent files named `kind`, from any customization root the scan found.
fn antigravity_files<'a>(
    controls: &'a AgentControls,
    kind: &'a str,
) -> impl Iterator<Item = &'a AgentDefinition> {
    controls.definitions.iter().filter(move |d| d.name == kind)
}

/// Where an Antigravity run's model came from: an agent file's `model:` tier, `flash` or
/// `pro`, or its default, `inherit`, the parent's model; the built-in `pro` or `flash`, which
/// run their own tier; or the built-in `self`, which clones the agent that started it. A
/// tier's model changes as Antigravity's catalog does, so only an inherited one is checked
/// against the recorded model.
fn antigravity_source(
    run: &Run<'_>,
    controls: &AgentControls,
    kind: &str,
) -> (ModelSource, String) {
    let Some(recorded) = run.model else {
        return (ModelSource::Unknown, "no model was recorded".into());
    };
    let files: Vec<&AgentDefinition> = antigravity_files(controls, kind).collect();
    if let Some(changed) = files
        .iter()
        .find(|d| d.modified.is_none_or(|m| m > run.start))
    {
        return (
            ModelSource::Unknown,
            format!("{} changed after this run started", changed.file),
        );
    }
    let tiers: IndexSet<String> = files
        .iter()
        .map(|d| d.model.as_deref().unwrap_or("inherit").to_ascii_lowercase())
        .collect();
    let detail = match (files.as_slice(), tiers.first()) {
        (_, _) if tiers.len() > 1 => {
            let files: Vec<&str> = files.iter().map(|d| d.file.as_str()).collect();
            return (
                ModelSource::Unknown,
                format!(
                    "agent files named {kind} give different models: {}",
                    files.join(", ")
                ),
            );
        }
        ([file, ..], Some(tier)) if tier == "inherit" => match file.model {
            Some(_) => format!("model: inherit in {}, the parent's model", file.file),
            None => format!("{} names no model:, so it inherits the parent's", file.file),
        },
        ([file, ..], Some(tier)) if tier == "flash" || tier == "pro" => {
            return (
                ModelSource::Definition,
                format!("model: {tier} in {}", file.file),
            );
        }
        ([file, ..], Some(tier)) => {
            return (
                ModelSource::Unknown,
                format!(
                    "model: {tier} in {} is none of the tiers Antigravity documents, inherit, flash or pro",
                    file.file
                ),
            );
        }
        _ if kind == "pro" || kind == "flash" => {
            return (
                ModelSource::Definition,
                format!("the built-in {kind} runs the {kind} tier"),
            );
        }
        _ if kind == "self" => "the built-in self clones the agent that started it".into(),
        _ if kind == UNRECORDED => {
            return (
                ModelSource::Unknown,
                "Antigravity recorded no agent name".into(),
            );
        }
        _ if ANTIGRAVITY_BUILT_INS.contains(&kind) => {
            return (
                ModelSource::Unknown,
                format!("Antigravity documents no model for the built-in {kind}"),
            );
        }
        _ => {
            return (
                ModelSource::Unknown,
                format!("no agent file named {kind} was found"),
            );
        }
    };
    if run.matches(&Expect::Parent) {
        (ModelSource::Inherited, detail)
    } else if run.parent.is_none() {
        (
            ModelSource::Unknown,
            format!("{detail}, but the parent's model is not recorded"),
        )
    } else {
        (
            ModelSource::Unknown,
            format!("ran on {recorded}, which current settings do not give ({detail})"),
        )
    }
}

/// The file a Codex setting's owner names, else `fallback`.
fn owner_file<'a>(owned: Option<&'a Owned>, fallback: &'a str) -> &'a str {
    owned
        .and_then(|o| o.owner.setting())
        .map_or(fallback, |(file, _)| file)
}

/// The settings that change a type's model and effort under one directory's controls.
fn settings_text(
    profile: &Profile,
    controls: &AgentControls,
    kind: &str,
    fork: bool,
    native: bool,
) -> (String, String) {
    let mut texts = match profile.harness {
        Harness::Antigravity => {
            let files: Vec<&str> = antigravity_files(controls, kind)
                .map(|d| d.file.as_str())
                .collect();
            let model = if !files.is_empty() {
                format!("model: in {}", files.join(" and "))
            } else if kind == UNRECORDED {
                "model: in the agent file of the agent that ran".into()
            } else if ANTIGRAVITY_BUILT_INS.contains(&kind) {
                format!("none; the built-in {kind} chooses its own model")
            } else {
                format!("model: in an agent file named {kind}, which token-max did not find")
            };
            (
                model,
                "none; an agent file names only a model tier, and each request records the effort it ran at".into(),
            )
        }
        Harness::OpenCode => {
            let defined = definition(controls, kind);
            let file = defined.map_or(&*profile.settings_file, |d| &d.file);
            match defined.and_then(|d| d.key.as_deref()) {
                Some("agent") => (
                    format!("agent.{kind}.model in {file}"),
                    format!("agent.{kind}.variant in {file}"),
                ),
                _ => (
                    format!("agents.{kind}.model in {file}"),
                    format!("the variant in agents.{kind}.model in {file}"),
                ),
            }
        }
        Harness::Claude if fork => (
            "none; a fork always runs on the main model".into(),
            "none; a fork runs at the main conversation's effort".into(),
        ),
        Harness::Claude if kind == UNRECORDED => (
            "the Agent call's model, the agent file's model:, or CLAUDE_CODE_SUBAGENT_MODEL".into(),
            "the Agent call's effort, the agent file's effort:, or CLAUDE_CODE_SUBAGENT_EFFORT"
                .into(),
        ),
        Harness::Claude => {
            let defined = definition(controls, kind);
            let file = defined.map_or_else(
                || join(&[&profile.root, "agents", &format!("{kind}.md")]),
                |d| d.file.clone(),
            );
            let builtin = built_in(kind).filter(|_| defined.is_none());
            let mut model = format!("model: in {file}");
            // The variable reaches only agents whose definition names no model.
            let unset = match builtin {
                Some(b) => b.model.is_none(),
                None => defined.is_none_or(|d| d.model.is_none()),
            };
            if unset {
                model += ", or CLAUDE_CODE_SUBAGENT_MODEL";
            }
            if let Some(b) = builtin {
                model += &format!(
                    "; that file replaces the built-in {kind}, so it must restate {}",
                    b.replacement
                );
            }
            let mut effort = format!("effort: in {file}");
            if defined.is_none_or(|d| d.effort.is_none()) {
                effort += ", or CLAUDE_CODE_SUBAGENT_EFFORT";
            }
            (model, effort)
        }
        Harness::Codex if native && kind != "review" => (
            format!("none that token-max models for Codex {kind} subagents"),
            format!("none that token-max models for Codex {kind} subagents"),
        ),
        Harness::Codex if native => (
            format!(
                "review_model in {}",
                owner_file(controls.review.as_ref(), &profile.settings_file)
            ),
            "shared with its session (models.new_thread.model_reasoning_effort, else model_reasoning_effort)".into(),
        ),
        Harness::Codex => {
            let model_file = owner_file(controls.model.as_ref(), &profile.settings_file);
            let effort_file = owner_file(controls.effort.as_ref(), &profile.settings_file);
            match definition(controls, kind) {
                Some(role) => (
                    format!(
                        "model in {}, else [agents] default_subagent_model in {model_file}",
                        role.file
                    ),
                    format!(
                        "model_reasoning_effort in {}, else [agents] default_subagent_reasoning_effort in {effort_file}",
                        role.file
                    ),
                ),
                None => (
                    match controls.declared.get(kind) {
                        // A declaration hides a discovered file of its name in the same layer.
                        Some(file) => format!(
                            "model in a role file named by config_file under [agents.{kind}] in {file}, else [agents] default_subagent_model in {model_file}"
                        ),
                        None => format!(
                            "model in a role file named {kind} under {}, else [agents] default_subagent_model in {model_file}",
                            join(&[&profile.root, "agents"])
                        ),
                    },
                    format!(
                        "model_reasoning_effort in that role file, else [agents] default_subagent_reasoning_effort in {effort_file}"
                    ),
                ),
            }
        }
    };
    // The forced variable replaces the Agent call's and the agent file's model.
    if profile.harness == Harness::Claude && controls.force && !fork {
        texts.0 = match &controls.model {
            Some(setting) => format!(
                "{}, which CLAUDE_CODE_SUBAGENT_MODEL_FORCE applies over the Agent call and agent files",
                setting.owner
            ),
            None => "CLAUDE_CODE_SUBAGENT_MODEL; CLAUDE_CODE_SUBAGENT_MODEL_FORCE ignores the Agent call's and agent files' model".into(),
        };
    }
    // An untrusted project or a selectable profile may override the files named above.
    if let Some(reason) = &controls.unresolved {
        for text in [&mut texts.0, &mut texts.1] {
            *text += &format!("; unresolved: {reason}");
        }
    }
    if let Some(reason) = &controls.effort_unresolved {
        texts.1 += &format!("; unresolved: {reason}");
    }
    texts
}

/// Count values, most common first, ties in first-seen order.
fn shares<'a>(values: impl Iterator<Item = &'a str>) -> Vec<Share> {
    let mut counts: IndexMap<&str, u64> = IndexMap::default();
    for value in values {
        *counts.entry(value).or_default() += 1;
    }
    let mut shares: Vec<Share> = counts
        .into_iter()
        .map(|(name, count)| Share {
            name: name.to_string(),
            count,
        })
        .collect();
    shares.sort_by_key(|s| std::cmp::Reverse(s.count));
    shares
}

/// Price a request's recorded tokens as if every part ran on `model`.
fn reprice(catalog: &Catalog, r: &Request, model: &str) -> crate::model::Cost {
    let mut sum = Sum::new();
    for p in &r.parts {
        if p.model.as_deref() == Some(model) {
            sum.add(&price_part(catalog, r, p));
        } else {
            let mut part = p.clone();
            part.model = Some(model.into());
            sum.add(&price_part(catalog, r, &part));
        }
    }
    sum.add(&server_cost(r));
    sum.cost()
}

/// One line per subagent type or agent role and the settings files its profiles share, most
/// expensive first.
pub fn subagent_costs(scan: &Scan, catalog: &Catalog, at: Millis) -> Vec<SubagentCost> {
    let spawns: HashMap<&str, &Subagent> =
        scan.subagents.iter().map(|s| (&*s.session, s)).collect();
    // Each conversation's requests over time, including those before the report window: a
    // subagent's spawn and a parent's model at that time can precede the window.
    let mut history: HashMap<&str, Vec<&Request>> = HashMap::default();
    let context = &scan.cache_context;
    for r in context
        .requests
        .iter()
        .chain(&context.codex)
        .chain(&scan.requests)
    {
        history.entry(&*r.session).or_default().push(r);
    }
    for requests in history.values_mut() {
        requests.sort_by_key(|r| r.time);
    }
    let parent_model = |session: &str, time: Millis| {
        let models: Vec<(Millis, &str)> = history
            .get(session)?
            .iter()
            .filter_map(|r| Some((r.time, r.model.as_deref()?)))
            .collect();
        let at = models.partition_point(|(t, _)| *t <= time);
        models[..at].last().or(models.first()).map(|(_, m)| *m)
    };
    // Profiles whose agent files and settings one home holds share its lines; a removed T3
    // instance, which no current file controls, keeps its own.
    let files: HashMap<&str, _> = scan
        .profiles
        .iter()
        .map(|p| (p.id.as_str(), crate::rows::settings_key(p)))
        .collect();
    // A Codex source such as `review` never shares a line with a role of the same name.
    let mut groups: IndexMap<_, Vec<&Request>> = IndexMap::default();
    for r in scan.requests.iter().filter(|r| r.agent == Agent::Subagent) {
        let spawn = spawns.get(&*r.session);
        let kind = spawn.map_or(UNRECORDED, |s| s.kind.as_str());
        let native = spawn.is_some_and(|s| s.native);
        let mut keys: Vec<_> = r
            .profiles
            .iter()
            .map(|p| {
                files
                    .get(p.as_str())
                    .cloned()
                    .unwrap_or_else(|| Key::Profile(p.clone()))
            })
            .collect();
        keys.sort();
        keys.dedup();
        groups
            .entry((r.harness, keys, kind, native))
            .or_default()
            .push(r);
    }
    let mut lines = vec![];
    for ((harness, _, kind, native), requests) in groups {
        let mut profiles: Vec<String> = requests
            .iter()
            .flat_map(|r| r.profiles.iter().cloned())
            .collect::<IndexSet<_>>()
            .into_iter()
            .collect();
        profiles.sort();
        let owners: Vec<&Profile> = scan
            .profiles
            .iter()
            .filter(|p| profiles.contains(&p.id))
            .collect();
        let mut runs: IndexMap<&str, Vec<&Request>> = IndexMap::default();
        for r in &requests {
            runs.entry(&*r.session).or_default().push(r);
        }
        let fork = runs.keys().all(|s| spawns.get(s).is_some_and(|s| s.fork)) && !runs.is_empty();
        let mut sources: IndexMap<(ModelSource, String), u64> = IndexMap::default();
        let mut model_settings: IndexSet<String> = IndexSet::default();
        let mut effort_settings: IndexSet<String> = IndexSet::default();
        // Whether an agent file of this name would replace a Claude built-in.
        let replaces = harness == Harness::Claude && !fork && built_in(kind).is_some();
        let mut built_in = true;
        let (mut missing, mut present) = (IndexSet::default(), IndexSet::default());
        let mut forced = false;
        let mut unresolved: IndexSet<String> = IndexSet::default();
        for session in runs.keys() {
            let subagent = spawns.get(session).copied();
            let all = &history[session];
            let start = all[0].time;
            // The model and the provider it came through, from one request.
            let first = all.iter().find(|r| r.model.is_some());
            let run = Run {
                subagent,
                model: first.and_then(|r| r.model.as_deref()),
                provider: first.and_then(|r| r.provider.as_deref()),
                parent: subagent
                    .and_then(|s| s.parent.as_deref())
                    .and_then(|p| parent_model(p, start)),
                version: all.iter().find_map(|r| r.version.as_deref()),
                cwd: all.iter().find_map(|r| r.cwd.as_deref()),
                start,
            };
            // Profiles sharing the run agree on its model when their controls in its
            // directory differ only in effort, wherever else their settings differ.
            let sharing: Vec<&Profile> = owners
                .iter()
                .copied()
                .filter(|p| all.iter().any(|r| r.profiles.contains(&p.id)))
                .collect();
            let shared = sharing.first().filter(|first| {
                let first = model_controls(&first.agents, run.cwd);
                sharing
                    .iter()
                    .all(|p| model_controls(&p.agents, run.cwd) == first)
            });
            let source = match shared {
                None => (
                    ModelSource::Unknown,
                    "profiles sharing this history have different agent settings".into(),
                ),
                Some(profile) => {
                    let controls = scoped(&profile.agents, run.cwd);
                    match (&controls.unresolved, harness) {
                        (Some(reason), _) => (ModelSource::Unknown, reason.clone()),
                        (None, Harness::Claude) => claude_source(&run, controls, kind),
                        (None, Harness::Codex) => codex_source(&run, controls, kind),
                        (None, Harness::OpenCode) => opencode_source(&run, controls, kind),
                        (None, Harness::Antigravity) => antigravity_source(&run, controls, kind),
                    }
                }
            };
            *sources.entry(source).or_default() += 1;
            // Each run's own profile names its agent file; members can hold different ones.
            let own = sharing.first();
            // A run whose metadata doesn't say is built in only when no agent file of its
            // name replaces the built-in, as its model source decides.
            built_in &= subagent.is_some_and(|s| {
                s.built_in.unwrap_or_else(|| {
                    own.is_some_and(|p| definition(scoped(&p.agents, run.cwd), kind).is_none())
                })
            });
            // Each profile sharing the run names its own settings, which can differ.
            for &profile in &sharing {
                let controls = scoped(&profile.agents, run.cwd);
                let (model, effort) = settings_text(profile, controls, kind, fork, native);
                model_settings.insert(model);
                effort_settings.insert(effort);
            }
            // Profiles sharing the history each record the run, and each needs its own file.
            for profile in sharing.iter().filter(|_| replaces) {
                let controls = scoped(&profile.agents, run.cwd);
                forced |= controls.force;
                if let Some(d) = definition(controls, kind) {
                    present.insert(d.file.clone());
                } else if let Some(reason) = &controls.unresolved {
                    // An unreadable value may force the subagent model, dropping a file's.
                    unresolved.insert(reason.clone());
                } else if !controls.force {
                    // Where the subagent model is forced, a new file's model would be dropped.
                    // Claude Code names an agent by its frontmatter, so any unused `.md` file name works.
                    missing.insert(join(&[&profile.root, "agents"]));
                }
            }
        }
        let mut sources: Vec<SourceShare> = sources
            .into_iter()
            .map(|((source, detail), runs)| SourceShare {
                source,
                detail,
                runs,
            })
            .collect();
        sources.sort_by_key(|s| std::cmp::Reverse(s.runs));
        // Runs in different projects can be set by different files; name each.
        let joined = |settings: IndexSet<String>| {
            let settings: Vec<String> = settings.into_iter().collect();
            if settings.is_empty() {
                "unknown".to_string()
            } else {
                settings.join("; for other runs or profiles, ")
            }
        };
        let (model_setting, effort_setting) = (joined(model_settings), joined(effort_settings));
        let mut cost = Sum::new();
        let mut sample = Sample::default();
        for r in &requests {
            let c = price_request(catalog, r);
            sample.add_cost(&c);
            cost.add(&c);
        }
        // Google's catalogs list models Antigravity can't run, so its subagents compare with
        // the cheapest Gemini model it offers, each Claude or GPT-OSS request's tokens priced
        // as Gemini's.
        let (provider, offered) = match harness {
            Harness::Antigravity => (
                Some(crate::antigravity::PROVIDER),
                Some(&crate::antigravity::OFFERED[..]),
            ),
            _ => (requests.iter().find_map(|r| r.provider.as_deref()), None),
        };
        let cheapest = provider.and_then(|p| catalog.cheapest(p, offered, at));
        let on_cheapest = |r: &&Request| {
            cheapest.is_some_and(|c| r.parts.iter().all(|p| p.model.as_deref() == Some(c)))
        };
        let reprice = cheapest
            .filter(|_| !requests.iter().all(on_cheapest))
            .map(|model| {
                let mut sum = Sum::new();
                let mut sample = Sample::default();
                for r in &requests {
                    let cost = if r.provider.as_deref() == provider {
                        reprice(catalog, r, model)
                    } else if harness == Harness::Antigravity {
                        reprice(catalog, &crate::antigravity::as_gemini(r), model)
                    } else {
                        crate::prices::unknown_cost(
                            "a request from another provider has no cheapest model to compare",
                        )
                    };
                    sample.add_cost(&cost);
                    sum.add(&cost);
                }
                (sum.cost(), sample.estimate(requests.len() as u64))
            });
        lines.push(SubagentCost {
            harness,
            profiles,
            kind: kind.to_string(),
            native,
            fork,
            built_in: harness == Harness::Claude && built_in,
            runs: runs.len() as u64,
            requests: requests.len() as u64,
            priced: sample.priced(),
            cost: cost.cost(),
            estimate: sample.estimate(requests.len() as u64),
            models: shares(
                requests
                    .iter()
                    .map(|r| r.model.as_deref().unwrap_or(UNRECORDED)),
            ),
            efforts: shares(
                requests
                    .iter()
                    .map(|r| r.effort.as_deref().unwrap_or(UNRECORDED)),
            ),
            sources,
            cheapest: cheapest.map(str::to_string),
            reprice_estimate: reprice.as_ref().and_then(|r| r.1),
            reprice: reprice.map(|r| r.0),
            model_setting,
            effort_setting,
            replacement: Replacement {
                missing: missing.into_iter().collect(),
                present: present.into_iter().collect(),
                forced,
                unresolved: unresolved.into_iter().collect(),
            },
        });
    }
    lines.sort_by(|a, b| {
        b.cost
            .known_usd
            .partial_cmp(&a.cost.known_usd)
            .expect("finite costs")
    });
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CacheContext, ExposureScan, ScanCoverage};
    use crate::test_support::{Workspace, make_profile, make_request, prices};
    use serde_json::Map;

    #[test]
    fn a_t3_instances_own_variable_names_its_settings_entry() {
        let profile = crate::test_support::make_t3_profile("agent", "/root");
        let mut t3 = profile.t3.clone().expect("a T3 instance");
        t3.environment = vec!["CLAUDE_CODE_SUBAGENT_EFFORT".into()];
        // The shell T3 started from sets the model, which its settings don't own.
        let env: Env = [
            ("CLAUDE_CODE_SUBAGENT_EFFORT", "max"),
            ("CLAUDE_CODE_SUBAGENT_MODEL", "sonnet"),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect();
        let none = Map::new();
        let file = "/root/settings.json";
        let scope = |config| [SettingsScope { config, file }];
        let controls = claude_controls(&scope(&none), &env, vec![], Some(&t3));
        assert_eq!(
            controls.effort.unwrap().owner.to_string(),
            format!(
                "{}:providerInstances.agent.environment.CLAUDE_CODE_SUBAGENT_EFFORT",
                join(&[&t3.state, "settings.json"])
            )
        );
        assert_eq!(
            controls.model.unwrap().owner.to_string(),
            "CLAUDE_CODE_SUBAGENT_MODEL"
        );
        // A key the instance sets that its readable environment lacks is a secret. When the
        // model and effort are both secret, the effort text names both entries.
        t3.environment = crate::t3::SUBAGENT_ENVIRONMENT
            .iter()
            .map(|k| (*k).into())
            .collect();
        t3.env = Some(Env::default());
        let empty = Env::default();
        let secret = claude_controls(&scope(&none), &empty, vec![], Some(&t3));
        let (model, effort) = settings_text(&profile, &secret, "Explore", false, false);
        assert!(
            model.contains("sets CLAUDE_CODE_SUBAGENT_MODEL, CLAUDE_CODE_SUBAGENT_MODEL_FORCE"),
            "{model}"
        );
        assert!(
            !model.contains("sets CLAUDE_CODE_SUBAGENT_EFFORT"),
            "{model}"
        );
        for key in ["CLAUDE_CODE_SUBAGENT_MODEL", "CLAUDE_CODE_SUBAGENT_EFFORT"] {
            assert!(effort.contains(key), "{effort}");
        }
        // A settings file's `env` wins over every secret it sets, even to `inherit`, empty
        // or a disabled flag, whether or not the instance's own settings resolve.
        let overrides: Map<String, Value> = serde_json::from_value(serde_json::json!({"env": {
            "CLAUDE_CODE_SUBAGENT_EFFORT": "high",
            "CLAUDE_CODE_SUBAGENT_MODEL": "inherit",
            "CLAUDE_CODE_SUBAGENT_MODEL_FORCE": "",
            "CLAUDE_CODE_DISABLE_EXPLORE_INHERIT_CAP": "0",
        }}))
        .unwrap();
        for env in [Some(Env::default()), None] {
            t3.env = env;
            let overridden = claude_controls(&scope(&overrides), &empty, vec![], Some(&t3));
            assert_eq!(overridden.effort_unresolved, None);
            assert_eq!(overridden.unresolved, None);
        }
        // One the settings file leaves unset stays unread.
        let mut partial = overrides.clone();
        partial["env"]
            .as_object_mut()
            .unwrap()
            .remove("CLAUDE_CODE_DISABLE_EXPLORE_INHERIT_CAP");
        let unread = claude_controls(&scope(&partial), &empty, vec![], Some(&t3));
        assert_eq!(unread.effort_unresolved, None);
        assert!(unread.unresolved.is_some_and(|why| why.contains(
            "sets CLAUDE_CODE_DISABLE_EXPLORE_INHERIT_CAP, but its settings do not resolve"
        )));
    }

    fn spawn(kind: &str) -> Subagent {
        Subagent {
            harness: Harness::Claude,
            session: "child".into(),
            parent: Some("parent".into()),
            kind: kind.into(),
            built_in: None,
            fork: false,
            native: false,
            model: None,
            effort: None,
        }
    }

    fn run<'a>(subagent: &'a Subagent, model: &'a str, parent: &'a str) -> Run<'a> {
        Run {
            subagent: Some(subagent),
            model: Some(model),
            provider: None,
            parent: Some(parent),
            version: Some("2.1.322"),
            cwd: Some("/work/project/src"),
            start: 1_000,
        }
    }

    fn defined(name: &str, model: Option<&str>, project: Option<&str>) -> AgentDefinition {
        AgentDefinition {
            name: name.into(),
            file: format!("{}/{name}.md", project.unwrap_or("/home/.claude/agents")),
            project: project.map(str::to_string),
            model: model.map(str::to_string),
            effort: None,
            modified: Some(0),
            key: None,
            provider: None,
        }
    }

    fn source(run: &Run<'_>, controls: &AgentControls, kind: &str) -> ModelSource {
        claude_source(run, controls, kind).0
    }

    #[test]
    fn an_opencode_definition_owns_its_model_only_through_its_provider() {
        let subagent = spawn("explore");
        let mut definition = defined("explore", Some("gpt-5"), None);
        definition.provider = Some("openai".into());
        let controls = AgentControls {
            definitions: vec![definition],
            ..AgentControls::default()
        };
        let mut through = run(&subagent, "gpt-5", "parent-model");
        through.provider = Some("openai");
        assert_eq!(
            opencode_source(&through, &controls, "explore").0,
            ModelSource::Definition
        );
        // No recorded provider shows nothing about which one the run used.
        through.provider = None;
        assert_eq!(
            opencode_source(&through, &controls, "explore").0,
            ModelSource::Unknown
        );
        through.provider = Some("openrouter");
        let (source, detail) = opencode_source(&through, &controls, "explore");
        assert_eq!(source, ModelSource::Unknown);
        assert!(detail.starts_with("ran on openrouter/gpt-5"), "{detail}");
    }

    #[test]
    fn an_antigravity_run_takes_its_model_from_its_agent_file_tier_or_built_in() {
        let controls = |defs: Vec<AgentDefinition>| AgentControls {
            definitions: defs,
            ..AgentControls::default()
        };
        let case = |kind: &str, model: &str, defs: Vec<AgentDefinition>| {
            let subagent = spawn(kind);
            antigravity_source(
                &run(&subagent, model, "gemini-4-neon"),
                &controls(defs),
                kind,
            )
        };
        // A tier's model changes with Antigravity's catalog, so it isn't checked.
        let (source, detail) = case(
            "scout",
            "gemini-3.8-flash",
            vec![defined("scout", Some("flash"), None)],
        );
        assert_eq!(source, ModelSource::Definition);
        assert_eq!(detail, "model: flash in /home/.claude/agents/scout.md");
        // No model: and `inherit` both run on the parent's model, which the run must match.
        for model in [None, Some("inherit")] {
            let defs = vec![defined("helper", model, None)];
            assert_eq!(
                case("helper", "gemini-4-neon", defs.clone()).0,
                ModelSource::Inherited
            );
            let (source, detail) = case("helper", "gemini-4-argon", defs);
            assert_eq!(source, ModelSource::Unknown);
            assert!(detail.starts_with("ran on gemini-4-argon"), "{detail}");
        }
        assert_eq!(
            case("pro", "gemini-4-argon", vec![]).0,
            ModelSource::Definition
        );
        assert_eq!(
            case("self", "gemini-4-neon", vec![]).0,
            ModelSource::Inherited
        );
        for kind in ["research", UNRECORDED, "missing"] {
            assert_eq!(
                case(kind, "gemini-4-neon", vec![]).0,
                ModelSource::Unknown,
                "{kind}"
            );
        }
        // Files of one name that disagree, or one changed since the run, settle nothing.
        let disagree = vec![
            defined("scout", Some("flash"), None),
            defined("scout", Some("pro"), Some("/work")),
        ];
        assert_eq!(
            case("scout", "gemini-3.8-flash", disagree).0,
            ModelSource::Unknown
        );
        let other = vec![defined("scout", Some("gpt-oss"), None)];
        assert_eq!(
            case("scout", "gemini-4-neon", other).0,
            ModelSource::Unknown
        );
        let mut changed = defined("scout", Some("flash"), None);
        changed.modified = Some(2_000);
        assert_eq!(
            case("scout", "gemini-3.8-flash", vec![changed]).0,
            ModelSource::Unknown
        );
    }

    #[test]
    fn frontmatter_keeps_only_labels_and_never_the_prompt() {
        let text = "\u{feff}---\nname: reviewer\ndescription: SYNTHETIC_PRIVATE text\nmodel: \"haiku\"\neffort: low\ntools:\n  - Read\n---\nmodel: opus\n";
        assert_eq!(
            frontmatter(text),
            Some(("reviewer".into(), Some("haiku".into()), Some("low".into())))
        );
        assert_eq!(
            frontmatter(
                "---\nname: scout # quick\ndescription: x\nmodel: haiku # cheaper\neffort: 'low' # x\n---\n"
            ),
            Some(("scout".into(), Some("haiku".into()), Some("low".into())))
        );
        assert_eq!(
            frontmatter("---\nname: \"a\" # quoted\ndescription: x\nmodel: # none\n---\n"),
            Some(("a".into(), None, None))
        );
        // A long-context model keeps its suffix.
        assert_eq!(
            frontmatter("---\nname: deep\ndescription: x\nmodel: opus[1m]\n---\n"),
            Some(("deep".into(), Some("opus[1m]".into()), None))
        );
        assert_eq!(frontmatter("name: reviewer\n"), None);
        assert_eq!(frontmatter("---\nmodel: haiku\n---\n"), None);
        assert_eq!(frontmatter("---\nname: unterminated\n"), None);
    }

    #[test]
    fn explore_inherits_capped_at_opus_after_2_1_198_and_ran_on_haiku_before() {
        let none = AgentControls::default();
        let explore = spawn("Explore");
        let capped = run(&explore, "claude-opus-5-5", "claude-opus-5-5");
        assert_eq!(source(&capped, &none, "Explore"), ModelSource::Inherited);
        let above = run(&explore, "claude-opus-5-5", "claude-fable-5-2");
        assert_eq!(source(&above, &none, "Explore"), ModelSource::Inherited);
        let uncapped = AgentControls {
            explore_uncapped: true,
            ..AgentControls::default()
        };
        assert_eq!(source(&above, &uncapped, "Explore"), ModelSource::Unknown);
        // Forcing without a subagent model changes nothing, so the cap stays.
        let forced = AgentControls {
            force: true,
            ..AgentControls::default()
        };
        assert_eq!(source(&above, &forced, "Explore"), ModelSource::Inherited);
        let mut older = run(&explore, "claude-haiku-4-5", "claude-opus-4-8");
        older.version = Some("2.1.197");
        assert_eq!(source(&older, &none, "Explore"), ModelSource::Definition);
        older.version = None;
        assert_eq!(source(&older, &none, "Explore"), ModelSource::Unknown);
        // A version that is not plain digits establishes no release, so it is never an older one.
        older.version = Some("2.1.197-beta");
        assert_eq!(source(&older, &none, "Explore"), ModelSource::Unknown);
        // A model no current rule gives is never guessed.
        let odd = run(&explore, "claude-sonnet-5-5", "claude-opus-5-5");
        assert_eq!(source(&odd, &none, "Explore"), ModelSource::Unknown);
    }

    #[test]
    fn the_call_then_the_definition_then_the_setting_then_the_parent_choose_the_model() {
        let mut call = spawn("general-purpose");
        call.model = Some("haiku".into());
        let none = AgentControls::default();
        let on =
            |s: &Subagent, model: &str| source(&run(s, model, "claude-opus-5-5"), &none, &s.kind);
        assert_eq!(on(&call, "claude-haiku-5-5"), ModelSource::Call);
        assert_eq!(on(&call, "claude-opus-5-5"), ModelSource::Unknown);
        let mut fork = spawn("fork");
        fork.fork = true;
        assert_eq!(on(&fork, "claude-opus-5-5"), ModelSource::Inherited);
        let general = spawn("general-purpose");
        assert_eq!(on(&general, "claude-opus-5-5"), ModelSource::Inherited);
        let setting = AgentControls {
            model: Some(Owned {
                value: "sonnet".into(),
                owner: SettingOwner::key("settings.json", "env.CLAUDE_CODE_SUBAGENT_MODEL"),
            }),
            ..AgentControls::default()
        };
        let sonnet = run(&general, "claude-sonnet-5-5", "claude-opus-5-5");
        assert_eq!(
            source(&sonnet, &setting, "general-purpose"),
            ModelSource::Setting
        );
        // The setting never reaches Explore, whose definition says inherit.
        let explore = spawn("Explore");
        let inherited = run(&explore, "claude-opus-5-5", "claude-opus-5-5");
        assert_eq!(
            source(&inherited, &setting, "Explore"),
            ModelSource::Inherited
        );
        // Forcing it replaces the call's model.
        let forced = AgentControls {
            force: true,
            ..setting.clone()
        };
        let sonnet_call = run(&call, "claude-sonnet-5-5", "claude-opus-5-5");
        assert_eq!(
            source(&sonnet_call, &forced, "general-purpose"),
            ModelSource::Setting
        );
        // So the guidance names the forced setting, not the agent file it overrides.
        let profile = make_profile("profile", "/home/.claude");
        let (model, _) = settings_text(&profile, &forced, "Explore", false, false);
        assert!(
            model.starts_with("settings.json:env.CLAUDE_CODE_SUBAGENT_MODEL,")
                && !model.contains("model: in"),
            "{model}"
        );
    }

    #[test]
    fn custom_agents_use_the_closest_unchanged_definition() {
        let custom = spawn("reviewer");
        let r = run(&custom, "claude-haiku-5-5", "claude-opus-5-5");
        let none = AgentControls::default();
        assert_eq!(source(&r, &none, "reviewer"), ModelSource::Unknown);
        let mut controls = AgentControls {
            definitions: vec![
                defined("reviewer", Some("opus"), None),
                defined("reviewer", Some("sonnet"), Some("/work")),
                defined("reviewer", Some("haiku"), Some("/work/project")),
            ],
            ..AgentControls::default()
        };
        let (found, detail) = claude_source(&r, &controls, "reviewer");
        assert_eq!(found, ModelSource::Definition);
        assert!(detail.contains("/work/project/reviewer.md"), "{detail}");
        controls.definitions[2].modified = Some(r.start + 1);
        let (changed, detail) = claude_source(&r, &controls, "reviewer");
        assert_eq!(changed, ModelSource::Unknown);
        assert!(
            detail.contains("changed after this run started"),
            "{detail}"
        );
        // A user file of a built-in's name replaces it.
        let mut replaced = spawn("Explore");
        replaced.built_in = Some(false);
        let controls = AgentControls {
            definitions: vec![defined("Explore", Some("haiku"), None)],
            ..AgentControls::default()
        };
        let r = run(&replaced, "claude-haiku-5-5", "claude-opus-5-5");
        assert_eq!(source(&r, &controls, "Explore"), ModelSource::Definition);
    }

    #[test]
    fn codex_roles_use_their_file_then_the_default_setting_then_the_parent() {
        let role = Subagent {
            harness: Harness::Codex,
            ..spawn("explorer")
        };
        let r = run(&role, "gpt-6-luna", "gpt-6.1-sol");
        let mut controls = AgentControls::default();
        assert_eq!(
            codex_source(&r, &controls, "explorer").0,
            ModelSource::Unknown
        );
        controls.model = Some(Owned {
            value: "gpt-6-luna".into(),
            owner: SettingOwner::key("config.toml", "agents.default_subagent_model"),
        });
        assert_eq!(
            codex_source(&r, &controls, "explorer").0,
            ModelSource::Setting
        );
        // A setting names its dated snapshots, but not another model its ID prefixes.
        let dated = run(&role, "gpt-6-luna-2026-10-01", "gpt-6.1-sol");
        assert_eq!(
            codex_source(&dated, &controls, "explorer").0,
            ModelSource::Setting
        );
        let mini = run(&role, "gpt-6-luna-mini", "gpt-6.1-sol");
        assert_eq!(
            codex_source(&mini, &controls, "explorer").0,
            ModelSource::Unknown
        );
        controls.definitions = vec![defined("explorer", Some("gpt-6-luna"), None)];
        assert_eq!(
            codex_source(&r, &controls, "explorer").0,
            ModelSource::Definition
        );
        // A role file changed since the run, even to drop its model, explains nothing.
        controls.definitions = vec![defined("explorer", None, None)];
        controls.definitions[0].modified = Some(r.start + 1);
        assert_eq!(
            codex_source(&r, &controls, "explorer").0,
            ModelSource::Unknown
        );
        let parent = run(&role, "gpt-6.1-sol", "gpt-6.1-sol");
        let mut controls = AgentControls::default();
        assert_eq!(
            codex_source(&parent, &controls, "explorer").0,
            ModelSource::Inherited
        );
        // A custom role no current file defines may have had a model; it stays unknown.
        assert_eq!(
            codex_source(&parent, &controls, "checker").0,
            ModelSource::Unknown
        );
        // One a config layer still declares without a role file runs on the fallbacks.
        controls
            .declared
            .insert("checker".into(), "config.toml".into());
        assert_eq!(
            codex_source(&parent, &controls, "checker").0,
            ModelSource::Inherited
        );
        controls.declared.clear();
        // A review records no parent, so the configured session model stands in.
        let review_mode = Subagent {
            native: true,
            ..role.clone()
        };
        let mut review = run(&review_mode, "gpt-6.1-sol", "unused");
        review.parent = None;
        assert_eq!(
            codex_source(&review, &controls, "review").0,
            ModelSource::Unknown
        );
        controls.session = Some(Owned {
            value: "gpt-6.1-sol".into(),
            owner: SettingOwner::key("config.toml", "model"),
        });
        assert_eq!(
            codex_source(&review, &controls, "review").0,
            ModelSource::Inherited
        );
        // A role named review is a role, not Codex's review mode.
        let named = run(&role, "gpt-6-luna", "gpt-6.1-sol");
        let reviewer = AgentControls {
            definitions: vec![defined("review", Some("gpt-6-luna"), None)],
            ..controls.clone()
        };
        assert_eq!(
            codex_source(&named, &reviewer, "review").0,
            ModelSource::Definition
        );
        let mut compact = run(&review_mode, "gpt-6.1-sol", "gpt-6.1-sol");
        compact.parent = None;
        assert_eq!(
            codex_source(&compact, &controls, "compact").0,
            ModelSource::Unknown
        );
    }

    fn scan(requests: Vec<Request>, subagents: Vec<Subagent>) -> Scan {
        Scan {
            subagents,
            snapshot_started_at: String::new(),
            snapshot_finished_at: String::new(),
            since: None,
            roots: vec![],
            profiles: vec![make_profile("profile", "/home/.claude")],
            snapshots: vec![],
            requests,
            events: vec![],
            exposure: ExposureScan::default(),
            cache_context: CacheContext::default(),
            coverage: ScanCoverage::default(),
            t3: vec![],
            sessions: Default::default(),
            defaults: false,
        }
    }

    #[test]
    fn each_type_reports_its_cost_models_efforts_and_a_cheapest_model_reprice() {
        let main = {
            let mut built = Request {
                id: "main".into(),
                ..make_request()
            };
            built.session = "parent".into();
            built
        };
        let child = |id: &str, session: &str, model: &str, effort: Option<&str>| {
            let mut r = {
                let mut built = Request {
                    id: id.into(),
                    time: 10,
                    ..make_request()
                };
                built.session = session.into();
                built.agent = Agent::Subagent;
                built.effort = effort.map(Into::into);
                built
            };
            r.model = Some(model.into());
            r.parts[0].model = Some(model.into());
            r
        };
        let mut haiku = spawn("web-fetch");
        haiku.session = "fetch".into();
        let lines = subagent_costs(
            &scan(
                vec![
                    main.clone(),
                    child("a", "child", "claude-opus-5-5", Some("medium")),
                    child("b", "child", "claude-opus-5-5", None),
                    child("c", "fetch", "claude-haiku-5-5", Some("low")),
                    child("d", "orphan", "claude-opus-5-5", None),
                ],
                vec![spawn("Explore"), haiku],
            ),
            &prices(),
            Millis::MAX,
        );
        let kinds: Vec<&str> = lines.iter().map(|l| l.kind.as_str()).collect();
        assert_eq!(kinds, ["Explore", UNRECORDED, "web-fetch"]);
        let explore = &lines[0];
        assert_eq!((explore.runs, explore.requests, explore.priced), (1, 2, 2));
        assert_eq!(explore.models.len(), 1);
        let efforts: Vec<(&str, u64)> = explore
            .efforts
            .iter()
            .map(|e| (e.name.as_str(), e.count))
            .collect();
        assert_eq!(efforts, [("medium", 1), (UNRECORDED, 1)]);
        assert_eq!(explore.sources[0].source, ModelSource::Inherited);
        assert_eq!(explore.cheapest.as_deref(), Some("claude-haiku-5-5"));
        let recorded = explore.cost.total_usd.unwrap().to_f64();
        let cheaper = explore
            .reprice
            .as_ref()
            .unwrap()
            .total_usd
            .unwrap()
            .to_f64();
        assert!(
            cheaper > 0.0 && cheaper < recorded,
            "{cheaper} vs {recorded}"
        );
        assert!(explore.model_setting.contains("omitClaudeMd: true"));
        assert_eq!(lines[1].sources[0].source, ModelSource::Unknown);
        // Profiles sharing the history that differ only in effort, such as a T3 instance's
        // secret effort, keep the model's attribution; a different model setting doesn't.
        let mut shared = scan(
            vec![
                main.clone(),
                child("a", "child", "claude-opus-5-5", Some("medium")),
            ],
            vec![spawn("Explore")],
        );
        for r in &mut shared.requests {
            r.profiles = vec!["profile".into(), "t3".into()].into();
        }
        let mut t3 = make_profile("t3", "/home/.claude-t3");
        t3.agents.effort_unresolved = Some("T3 instance t3 sets a secret".into());
        t3.agents.unresolved = Some("T3 instance t3 sets another secret".into());
        shared.profiles.push(t3);
        shared.profiles[0].agents.effort = Some(Owned {
            value: "max".into(),
            owner: SettingOwner::env("CLAUDE_CODE_SUBAGENT_EFFORT"),
        });
        let source =
            |scan: &Scan| subagent_costs(scan, &prices(), Millis::MAX)[0].sources[0].source;
        assert_eq!(source(&shared), ModelSource::Unknown);
        shared.profiles[1].agents.unresolved = None;
        assert_eq!(source(&shared), ModelSource::Inherited);
        // The row names each sharing profile's effort setting, not only the first's.
        let effort = subagent_costs(&shared, &prices(), Millis::MAX)[0]
            .effort_setting
            .clone();
        assert!(
            effort.contains("CLAUDE_CODE_SUBAGENT_EFFORT")
                && effort.contains("T3 instance t3 sets a secret"),
            "{effort}"
        );
        // Each run compares the controls of its own directory: an effort-only override in
        // another project leaves its model attributed; a model override where it ran doesn't.
        for r in &mut shared.requests {
            r.cwd = Some("/synthetic/run".into());
        }
        let mut elsewhere = shared.profiles[0].agents.clone();
        elsewhere.effort = Some(Owned {
            value: "low".into(),
            owner: SettingOwner::file("/synthetic/other/.claude/settings.json"),
        });
        shared.profiles[0]
            .agents
            .directories
            .insert("/synthetic/other".into(), elsewhere.clone());
        assert_eq!(source(&shared), ModelSource::Inherited);
        elsewhere.model = Some(Owned {
            value: "claude-haiku-5-5".into(),
            owner: SettingOwner::file("/synthetic/run/.claude/settings.json"),
        });
        shared.profiles[0]
            .agents
            .directories
            .insert("/synthetic/run".into(), elsewhere);
        assert_eq!(source(&shared), ModelSource::Unknown);
        shared.profiles[0].agents.directories.clear();
        shared.profiles[1].agents.model = Some(Owned {
            value: "claude-haiku-5-5".into(),
            owner: SettingOwner::env("CLAUDE_CODE_SUBAGENT_MODEL"),
        });
        assert_eq!(source(&shared), ModelSource::Unknown);
        // Already on the cheapest model: nothing to reprice.
        assert_eq!(lines[2].reprice, None);
        // With no agent file of its name, an unflagged run is the built-in; an unrecorded
        // type is not known to be.
        assert!(explore.built_in);
        assert!(!lines[1].built_in);
        // A run recorded as a user agent, or one an agent file of its name replaces, is not.
        let mut user = spawn("Explore");
        user.built_in = Some(false);
        let run = || vec![child("a", "child", "claude-opus-5-5", None)];
        let lines = subagent_costs(&scan(run(), vec![user]), &prices(), Millis::MAX);
        assert!(!lines[0].built_in);
        let mut defined_scan = scan(run(), vec![spawn("Explore")]);
        defined_scan.profiles[0].agents.definitions = vec![defined("Explore", Some("opus"), None)];
        assert!(!subagent_costs(&defined_scan, &prices(), Millis::MAX)[0].built_in);
        // A run recorded as the built-in can predate an agent file of its name: today's
        // settings for its own directory say which file it needs or has, and whether the
        // forced subagent model would drop that file's model.
        let mut recorded = spawn("Explore");
        recorded.built_in = Some(true);
        let replacement = |scan: &Scan| {
            subagent_costs(scan, &prices(), Millis::MAX)[0]
                .replacement
                .clone()
        };
        let mut plain = scan(run(), vec![recorded.clone()]);
        assert_eq!(
            replacement(&plain),
            Replacement {
                missing: vec![join(&["/home/.claude", "agents"])],
                ..Replacement::default()
            }
        );
        // A file of another name, or one Claude Code skips for want of a description,
        // doesn't replace it.
        let skipped = "---\nname: Explore\nmodel: haiku\n---\n";
        assert_eq!(frontmatter(skipped), None);
        assert_eq!(frontmatter("---\nname: x\ndescription:\n---\n"), None);
        assert_eq!(
            frontmatter("---\nname: x\ndescription: |\nmodel: y\n---\n"),
            None
        );
        for described in [
            "description:\n  Search code",
            "description: >-\n  Search\n  code",
            "description: |\n\n  Search code",
            "description: \"> Search code\"",
            "description: '| Search code'",
        ] {
            let text = format!("---\nname: x\n{described}\nmodel: haiku\n---\n");
            assert_eq!(
                frontmatter(&text),
                Some(("x".into(), Some("haiku".into()), None))
            );
        }
        let mut occupied = defined("reviewer", None, None);
        occupied.file = "/home/.claude/agents/Explore.md".into();
        plain.profiles[0].agents.definitions = vec![occupied];
        assert_eq!(
            replacement(&plain).missing,
            [join(&["/home/.claude", "agents"])]
        );
        // Where the subagent model is forced, a file's model would be dropped: none is asked for.
        plain.profiles[0].agents.force = true;
        assert_eq!(
            replacement(&plain),
            Replacement {
                forced: true,
                ..Replacement::default()
            }
        );
        // Profiles sharing the history each record the run: each is checked, not the first,
        // and force in one asks for no file there.
        let mut shared = run();
        shared[0].profiles = vec!["profile".into(), "work".into()].into();
        let mut shared = scan(shared, vec![recorded.clone()]);
        shared.profiles[0].agents.force = true;
        shared
            .profiles
            .push(make_profile("work", "/home/.claude-work"));
        assert_eq!(
            replacement(&shared),
            Replacement {
                missing: vec![join(&["/home/.claude-work", "agents"])],
                forced: true,
                ..Replacement::default()
            }
        );
        // An unreadable value may force the model, so no file is asked for there either.
        let mut unreadable = shared.clone();
        unreadable.profiles[0].agents.force = false;
        unreadable.profiles[0].agents.unresolved = Some("synthetic secret".into());
        assert_eq!(
            replacement(&unreadable),
            Replacement {
                missing: vec![join(&["/home/.claude-work", "agents"])],
                unresolved: vec!["synthetic secret".into()],
                ..Replacement::default()
            }
        );
        shared.profiles[1].agents.definitions = vec![defined("Explore", Some("haiku"), None)];
        assert_eq!(
            replacement(&shared),
            Replacement {
                present: vec!["/home/.claude/agents/Explore.md".into()],
                forced: true,
                ..Replacement::default()
            }
        );
        let project = "/synthetic/project";
        let mut in_project = run();
        in_project[0].cwd = Some(project.into());
        let mut scoped = scan(in_project, vec![recorded]);
        let file = defined("Explore", Some("haiku"), Some(project));
        scoped.profiles[0].agents.directories.insert(
            project.into(),
            AgentControls {
                definitions: vec![file.clone()],
                ..AgentControls::default()
            },
        );
        let found = subagent_costs(&scoped, &prices(), Millis::MAX).remove(0);
        assert!(found.built_in);
        assert_eq!(
            found.replacement,
            Replacement {
                present: vec![file.file],
                ..Replacement::default()
            }
        );
        // Only a Claude built-in can be replaced this way.
        assert_eq!(
            subagent_costs(
                &scan(run(), vec![spawn("log-reader")]),
                &prices(),
                Millis::MAX
            )[0]
            .replacement,
            Replacement::default()
        );
    }

    #[test]
    fn discovery_reads_agent_files_and_settings_without_their_prompts() {
        let w = Workspace::new();
        let write = |path: std::path::PathBuf, text: &str| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write(
            w.claude.join("agents/nested/reviewer.md"),
            "---\nname: reviewer\ndescription: x\nmodel: haiku\neffort: low\n---\nSYNTHETIC_PRIVATE prompt\n",
        );
        write(w.claude.join("agents/notes.md"), "no frontmatter\n");
        write(
            w.claude.join("settings.json"),
            r#"{"env":{"CLAUDE_CODE_SUBAGENT_MODEL":"sonnet","CLAUDE_CODE_SUBAGENT_MODEL_FORCE":"1"}}"#,
        );
        write(
            w.codex.join("config.toml"),
            "model = 'old'\nreview_model = \"gpt-6-luna\"\n[models.new_thread]\nmodel = 'new'\n[agents]\ndefault_subagent_model = \"gpt-6-luna\"\n[agents.checker]\ndescription = \"x\"\nconfig_file = \"roles/checker.toml\"\n",
        );
        write(
            w.codex.join("roles/checker.toml"),
            "model = \"gpt-6-luna\"\nmodel_reasoning_effort = \"low\"\ndeveloper_instructions = \"SYNTHETIC_PRIVATE\"\n",
        );
        write(
            w.codex.join("agents/worker.toml"),
            "name = \"builder\"\ndescription = \"SYNTHETIC_PRIVATE\"\ndeveloper_instructions = \"SYNTHETIC_PRIVATE\"\nmodel_reasoning_effort = \"high\"\n",
        );
        // Codex ignores a discovered role file without its own name and instructions.
        write(
            w.codex.join("agents/unnamed.toml"),
            "model = \"gpt-6-luna\"\n",
        );
        write(w.claude.join("projects/project/main.jsonl"), "");
        let data = crate::reader::scan(&w.scan_options()).unwrap();
        let claude = data
            .profiles
            .iter()
            .find(|p| p.harness == Harness::Claude)
            .unwrap();
        let agents = &claude.agents;
        assert_eq!(agents.model.as_ref().unwrap().value, "sonnet");
        assert!(agents.force);
        let names: Vec<(&str, Option<&str>)> = agents
            .definitions
            .iter()
            .map(|d| (d.name.as_str(), d.model.as_deref()))
            .collect();
        assert_eq!(names, [("reviewer", Some("haiku"))]);
        let codex = data
            .profiles
            .iter()
            .find(|p| p.harness == Harness::Codex)
            .unwrap();
        let agents = &codex.agents;
        assert_eq!(agents.model.as_ref().unwrap().value, "gpt-6-luna");
        assert_eq!(agents.review.as_ref().unwrap().value, "gpt-6-luna");
        assert_eq!(agents.session.as_ref().unwrap().value, "new");
        let roles: Vec<(&str, Option<&str>, Option<&str>)> = agents
            .definitions
            .iter()
            .map(|d| (d.name.as_str(), d.model.as_deref(), d.effort.as_deref()))
            .collect();
        assert_eq!(
            roles,
            [
                ("checker", Some("gpt-6-luna"), Some("low")),
                ("builder", None, Some("high")),
            ]
        );
        assert!(!format!("{data:?}").contains("SYNTHETIC_PRIVATE"));
    }

    fn put(path: std::path::PathBuf, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn path(p: &std::path::Path) -> String {
        p.to_string_lossy().into_owned()
    }

    /// Re-discover one harness's profile with subagent requests in `cwds`.
    fn discover_in(w: &Workspace, harness: Harness, cwds: &[&std::path::Path]) -> Profile {
        let options = w.scan_options();
        let mut data = crate::reader::scan(&options).unwrap();
        let id = data
            .profiles
            .iter()
            .find(|p| p.harness == harness)
            .unwrap()
            .id
            .clone();
        let requests: Vec<Request> = cwds
            .iter()
            .map(|cwd| {
                let mut built = Request { ..make_request() };
                built.harness = harness;
                built.agent = Agent::Subagent;
                built.cwd = Some(path(cwd).into());
                built.profiles = vec![id.clone()].into();
                built
            })
            .collect();
        discover(&options.discovery, &mut data.profiles, &requests, &[]).unwrap();
        data.profiles.into_iter().find(|p| p.id == id).unwrap()
    }

    #[test]
    fn project_settings_and_agent_files_apply_in_their_own_directories() {
        let w = Workspace::new();
        let project = w.home.join("project");
        let other = w.home.join("other");
        std::fs::create_dir_all(project.join(".git")).unwrap();
        std::fs::create_dir_all(other.join(".git")).unwrap();
        put(
            project.join(".claude/settings.json"),
            r#"{"env":{"CLAUDE_CODE_SUBAGENT_MODEL":"haiku"}}"#,
        );
        put(
            project.join(".claude/agents/reviewer.md"),
            "---\nname: reviewer\ndescription: x\nmodel: sonnet\n---\n",
        );
        put(
            w.claude.join("agents/reviewer.md"),
            "---\nname: reviewer\ndescription: x\nmodel: opus\n---\n",
        );
        put(w.claude.join("projects/project/main.jsonl"), "");
        let profile = discover_in(&w, Harness::Claude, &[&project, &other]);
        let agents = &profile.agents;
        assert_eq!(agents.model, None);
        // A directory without project settings or agents keeps the profile's controls.
        assert_eq!(agents.directories.len(), 1);
        let inside = scoped(agents, Some(&path(&project)));
        let setting = inside.model.as_ref().unwrap();
        assert_eq!(setting.value, "haiku");
        let file = path(&project.join(".claude").join("settings.json"));
        assert!(setting.owner.to_string().starts_with(&file), "{setting:?}");
        assert_eq!(
            definition(inside, "reviewer").unwrap().model.as_deref(),
            Some("sonnet")
        );
        let outside = scoped(agents, Some(&path(&other)));
        assert_eq!(
            definition(outside, "reviewer").unwrap().model.as_deref(),
            Some("opus")
        );
        // The guidance names the file that applies where the run happened.
        let (model, _) = settings_text(&profile, inside, "reviewer", false, false);
        let file = path(&project.join(".claude").join("agents").join("reviewer.md"));
        assert!(model.contains(&file), "{model}");
    }

    #[test]
    fn a_codex_profile_that_can_replace_subagent_settings_leaves_them_unresolved() {
        let w = Workspace::new();
        let project = w.home.join("project");
        std::fs::create_dir_all(&project).unwrap();
        put(w.codex.join("fast.config.toml"), "model = \"gpt-6-luna\"\n");
        let profile = discover_in(&w, Harness::Codex, &[&project]);
        assert_eq!(profile.agents.unresolved, None);
        put(
            w.codex.join("config.toml"),
            "[profiles.legacy]\nreview_model = \"gpt-6-luna\"\n",
        );
        put(
            w.codex.join("cheap.config.toml"),
            "[agents]\ndefault_subagent_model = \"gpt-6-luna\"\n",
        );
        // Root markers change which project layers apply.
        put(
            w.codex.join("flat.config.toml"),
            "project_root_markers = []\n",
        );
        let profile = discover_in(&w, Harness::Codex, &[&project]);
        let reason = profile.agents.unresolved.clone().unwrap();
        let named = path(&w.codex.join("cheap.config.toml"));
        assert!(
            reason.contains(&named)
                && reason.contains("flat.config.toml")
                && reason.contains("profiles.legacy"),
            "{reason}"
        );
        assert!(!reason.contains("fast.config.toml"), "{reason}");
        let (model, effort) = settings_text(&profile, &profile.agents, "review", false, true);
        assert!(
            model.contains(&named) && effort.contains(&named),
            "{model} {effort}"
        );
    }

    #[test]
    fn codex_role_layers_follow_codex_precedence_and_project_trust() {
        let w = Workspace::new();
        let trusted = w.home.join("trusted");
        let unknown = w.home.join("unknown");
        std::fs::create_dir_all(trusted.join(".git")).unwrap();
        std::fs::create_dir_all(unknown.join(".git")).unwrap();
        let role = |name: &str, model: &str| {
            format!(
                "name = \"{name}\"\ndescription = \"SYNTHETIC_PRIVATE\"\ndeveloper_instructions = \"SYNTHETIC_PRIVATE\"\nmodel = \"{model}\"\n"
            )
        };
        // The system and user layers both discover `dup`; the user's layer wins.
        put(w.home.join("agents/dup.toml"), &role("dup", "gpt-system"));
        put(w.codex.join("agents/dup.toml"), &role("dup", "gpt-user"));
        // A role file's own name overrides the name it is declared under.
        put(
            w.codex.join("config.toml"),
            &format!(
                "[agents.legacy]\ndescription = \"x\"\nconfig_file = \"roles/legacy.toml\"\n[agents.checker]\ndescription = \"x\"\n[agents.ghost]\nnickname_candidates = []\n[projects.{}]\ntrust_level = \"trusted\"\n",
                serde_json::to_string(&path(&trusted)).unwrap()
            ),
        );
        put(
            w.codex.join("roles/legacy.toml"),
            "name = \"reviewer\"\nmodel = \"gpt-legacy\"\n",
        );
        put(
            trusted.join(".codex/config.toml"),
            "review_model = \"gpt-6-luna\"\n",
        );
        put(
            unknown.join(".codex/config.toml"),
            "review_model = \"gpt-6-luna\"\n",
        );
        let profile = discover_in(&w, Harness::Codex, &[&trusted, &unknown]);
        let agents = &profile.agents;
        let model = |name: &str| definition(agents, name).and_then(|d| d.model.as_deref());
        assert_eq!(model("dup"), Some("gpt-user"));
        assert_eq!(model("reviewer"), Some("gpt-legacy"));
        assert_eq!(model("legacy"), None);
        // A declaration without a role file is a role; one without a description is not.
        let declared: Vec<&str> = agents.declared.keys().map(String::as_str).collect();
        assert_eq!(declared, ["checker"]);
        let (setting, _) = settings_text(&profile, agents, "checker", false, false);
        assert!(setting.contains("[agents.checker]"), "{setting}");
        assert_eq!(agents.review, None);
        let inside = scoped(agents, Some(&path(&trusted)));
        assert_eq!(inside.review.as_ref().unwrap().value, "gpt-6-luna");
        assert_eq!(inside.unresolved, None);
        let untrusted = scoped(agents, Some(&path(&unknown)));
        assert!(
            untrusted
                .unresolved
                .as_deref()
                .is_some_and(|r| r.contains("trust")),
            "{untrusted:?}"
        );
        assert!(!format!("{profile:?}").contains("SYNTHETIC_PRIVATE"));
    }

    #[test]
    fn a_run_keeps_its_start_and_its_parent_from_before_the_window() {
        let request = |id: &str, session: &str, time: Millis, model: &str| {
            let mut r = {
                let mut built = Request {
                    id: id.into(),
                    time,
                    ..make_request()
                };
                built.session = session.into();
                built.agent = Agent::Subagent;
                built
            };
            r.model = Some(model.into());
            r.parts[0].model = Some(model.into());
            r
        };
        // A reviewer run started before its agent file changed and the window began.
        let mut data = scan(
            vec![
                request("late", "child", 100, "claude-haiku-5-5"),
                request("nested", "grandchild", 100, "claude-opus-5-5"),
            ],
            vec![
                spawn("reviewer"),
                Subagent {
                    session: "grandchild".into(),
                    parent: Some("middle".into()),
                    ..spawn("general-purpose")
                },
            ],
        );
        data.cache_context.requests = vec![request("early", "child", 10, "claude-haiku-5-5")];
        // The grandchild's parent is itself a subagent, known only from its earlier Codex-style
        // start record.
        data.cache_context.codex = vec![request("middle", "middle", 20, "claude-opus-5-5")];
        let mut file = defined("reviewer", Some("haiku"), None);
        file.modified = Some(50);
        data.profiles[0].agents.definitions = vec![file];
        let lines = subagent_costs(&data, &prices(), Millis::MAX);
        let line = |kind: &str| lines.iter().find(|l| l.kind == kind).unwrap();
        let reviewer = line("reviewer");
        assert_eq!(reviewer.requests, 1);
        assert_eq!(reviewer.sources[0].source, ModelSource::Unknown);
        assert!(
            reviewer.sources[0].detail.contains("changed after"),
            "{:?}",
            reviewer.sources
        );
        assert_eq!(
            line("general-purpose").sources[0].source,
            ModelSource::Inherited
        );
    }
}
