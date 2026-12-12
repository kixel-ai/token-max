//! Where an MCP server is configured, so `token-max doctor` can offer to remove one that
//! is off: Claude Code's user- and local-scope servers in its state file, such as
//! `~/.claude.json`, and Codex's `[mcp_servers.<id>]` tables in `config.toml`.
//!
//! A project's `.mcp.json` is shared with everyone who uses the project, and a plugin's
//! server, a claude.ai connector, or one from `--mcp-config` or `managed-mcp.json` is not
//! in any file token-max edits. Claude Code's `deniedMcpServers` blocks each of them by
//! name instead, where its name can be spelled exactly and the Claude Code in use matches
//! it; otherwise it is a step by hand.

use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::collections::IndexSet;
use crate::controls::members;
use crate::discovery::{join, realpath, settings};
use crate::model::{Control, Harness, Profile};

/// One place an MCP server is configured.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Definition {
    /// An entry token-max can delete.
    Entry(Entry),
    /// What to do by hand, and why token-max cannot.
    Manual { step: String, reason: String },
    /// A server token-max cannot remove, which a `deniedMcpServers` entry blocks.
    Deny(Deny),
}

/// A server `deniedMcpServers` blocks by name, and what to do by hand where it cannot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Deny {
    /// The name its entry matches, such as `claude.ai Slack` or `plugin:github:github`.
    pub name: String,
    /// The first Claude Code, as 2.`minor`.`patch`, whose name entry blocks just this server.
    pub since: (u64, u64),
    /// What to do by hand before that version.
    pub step: String,
    /// Why token-max cannot remove it.
    pub reason: String,
}

impl Deny {
    /// Its step by hand, since `why` also keeps token-max from blocking it.
    pub fn by_hand(self, why: &str) -> Definition {
        Definition::Manual {
            step: self.step,
            reason: format!("{}, and {why}", self.reason),
        }
    }
}

/// Versions measured by loading each kind of server under a name entry: a plugin's
/// server from 2.1.182 and an `--mcp-config` one from 2.1.83, while a project's
/// `.mcp.json` and `managed-mcp.json` already matched in 2.1.0, the oldest tried. Before
/// 2.1.330, a connector's name entry also hid other connectors at its URL.
const PLUGIN: (u64, u64) = (1, 182);
const CONNECTOR: (u64, u64) = (1, 330);
const PROJECT: (u64, u64) = (1, 0);
const ELSEWHERE: (u64, u64) = (1, 83);

/// A server's entry in a configuration file: the key at `path`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Entry {
    /// The server's name as its file declares it.
    pub server: String,
    pub file: String,
    pub harness: Harness,
    pub path: Vec<String>,
}

impl Entry {
    /// The entry as a person finds it in its file, such as `mcpServers.docs` or
    /// `[mcp_servers.docs]`.
    pub fn text(&self) -> String {
        match (self.harness, self.path.as_slice()) {
            (Harness::Claude, [_, project, _, key]) => {
                format!("mcpServers.{key} of project {project}")
            }
            (Harness::Claude, _) => format!("mcpServers.{}", self.server),
            (Harness::Codex, _) => {
                let key = toml_edit::Key::new(self.server.as_str());
                format!("[mcp_servers.{}]", key.display_repr())
            }
            (Harness::OpenCode, path) => path.join("."),
            (Harness::Antigravity, _) => unreachable!("Antigravity's servers take no switch"),
        }
    }

    /// Whether Claude Code rewrites its file while it runs, so a write takes its lock.
    pub fn live(&self) -> bool {
        self.harness == Harness::Claude
    }
}

/// Where a server that was never used, named as its tools name it, is configured for
/// `profiles`, the profiles whose settings `control` turns it off in. None when the server
/// has no configuration of its own, such as Codex's apps.
pub fn definitions(
    server: &str,
    control: &Control,
    profiles: &[&Profile],
    launchers: &[&Profile],
) -> Vec<Definition> {
    let Some(profile) = profiles.first() else {
        return vec![];
    };
    // OpenCode's switch is the server's own `enabled` key, and deniedMcpServers and the
    // other places below are Claude Code's, which OpenCode never reads.
    if matches!(profile.harness, Harness::OpenCode | Harness::Antigravity) {
        return vec![];
    }
    if profile.harness == Harness::Codex {
        let [table, id, _] = control.path.as_slice() else {
            return vec![];
        };
        if table != "mcp_servers" {
            return vec![];
        }
        let file = &profile.settings_file;
        let step = format!("remove [mcp_servers.{id}] from {file}");
        // The scan saw the table, but the file may have changed since; with no table to
        // remove, removing the path would also undo the turn-off edit it follows.
        let declared = settings(file, Harness::Codex)
            .map(|user| members(user.get("mcp_servers")).contains_key(id.as_str()));
        if !matches!(declared, Ok(true)) {
            return vec![Definition::Manual {
                step: "remove it where it is configured, such as a -c override or a project's config.toml".into(),
                reason: match declared {
                    Err(e) => e.message,
                    _ => format!("{file} does not declare [mcp_servers.{id}]"),
                },
            }];
        }
        // Every profile on the line shares the file but may outrank it with layers of its own.
        let layers = profiles.iter().try_fold(vec![], |mut all: Vec<String>, p| {
            for layer in codex_layers(p, id)? {
                if !all.contains(&layer) {
                    all.push(layer);
                }
            }
            Ok::<_, crate::safe::ScanError>(all)
        });
        return match layers {
            Ok(layers) if layers.is_empty() => vec![Definition::Entry(Entry {
                server: id.clone(),
                file: file.clone(),
                harness: Harness::Codex,
                path: vec![table.clone(), id.clone()],
            })],
            Ok(layers) => vec![Definition::Manual {
                step,
                reason: format!(
                    "{} also declares it, which removing this table would leave in effect",
                    layers.join(", ")
                ),
            }],
            Err(e) => vec![Definition::Manual {
                step,
                reason: format!(
                    "{}, so whether another layer relies on it is unknown",
                    e.message
                ),
            }],
        };
    }
    // A plugin's server and a claude.ai connector live in no file token-max reads, but a
    // declared key may spell the same prefix.
    let source = if let Some(rest) = server.strip_prefix("plugin_") {
        // Each profile, or launcher with its own plugins directory, installs its own plugins,
        // and another may share this one, so the step names how to start the Claude Code whose
        // settings turn the server off.
        let places: IndexSet<String> = launchers
            .iter()
            .map(|p| {
                let app = match &p.t3 {
                    Some(t3) => format!("the Claude Code T3 instance {} starts", t3.instance),
                    None => "Claude Code".into(),
                };
                match &p.plugins {
                    // A relative cache depends on where Claude Code starts, which no step knows.
                    Some(plugins)
                        if plugins.dir.is_some()
                            && plugins
                                .cache_dir
                                .as_deref()
                                .is_none_or(|d| Path::new(d).is_absolute()) =>
                    {
                        format!(
                            "in {app} with {}",
                            crate::lsp::variables(
                                plugins.named,
                                &p.root,
                                plugins.cache_dir.as_deref()
                            )
                        )
                    }
                    // A plugins directory token-max could not read, or a report that read none.
                    _ => format!("in {app} for {}, started the way it usually is", p.root),
                }
            })
            .collect();
        let step = format!(
            "uninstall or disable the plugin that provides it with /plugin {}",
            places.into_iter().collect::<Vec<_>>().join(", and again ")
        );
        let reason = "a plugin adds it";
        // Claude Code names it `plugin:<plugin>:<server>`, whose colons its tools carry as
        // `_`; with no other `_` in the prefix, neither name held one or a character read
        // as one.
        Some(match rest.split_once('_') {
            Some((plugin, name))
                if !plugin.is_empty() && !name.is_empty() && !name.contains('_') =>
            {
                Definition::Deny(Deny {
                    name: format!("plugin:{plugin}:{name}"),
                    since: PLUGIN,
                    step: step.clone(),
                    reason: reason.into(),
                })
            }
            _ => Definition::Manual {
                step,
                reason: format!("{reason}, and its tools' prefix does not spell its name"),
            },
        })
    } else if server.starts_with("claude_ai_") {
        Some(connector(server, &state_files(profiles)))
    } else {
        None
    };
    let mut found = vec![];
    let mut files = vec![];
    for file in state_files(profiles) {
        let config = match crate::discovery::state(&file) {
            Ok(config) => config,
            Err(e) => {
                found.push(Definition::Manual {
                    step: format!("remove it from {file}"),
                    reason: format!("{} ({file})", e.message),
                });
                continue;
            }
        };
        found.extend(
            entries(&file, &config)
                .into_iter()
                .filter(|e| tool_name(&e.server) == server)
                .map(Definition::Entry),
        );
        for project in members(config.get("projects")).keys() {
            let shared = join(&[project, ".mcp.json"]);
            // A project that no longer parses has nothing Claude Code would start.
            let Ok(config) = settings(&shared, Harness::Claude) else {
                continue;
            };
            // Each key its tools' prefix may have come from.
            for key in members(config.get("mcpServers"))
                .keys()
                .filter(|k| tool_name(k) == server)
            {
                found.push(Definition::Deny(Deny {
                    name: key.clone(),
                    since: PROJECT,
                    step: format!("remove it from {shared}"),
                    reason: "a project's .mcp.json is shared with everyone who uses the project"
                        .into(),
                }));
            }
        }
        files.push(file);
    }
    if let Some(source) = source {
        if found.is_empty() {
            return vec![source];
        }
        // Either may have given its tools this prefix, so no name is known to block them.
        let why = "a declared server and a plugin or connector give their tools the same prefix";
        found.push(source);
        return found
            .into_iter()
            .map(|d| match d {
                Definition::Deny(deny) => deny.by_hand(why),
                d => d,
            })
            .collect();
    }
    if found.is_empty() {
        let searched = if files.is_empty() {
            "a project's .mcp.json".to_string()
        } else {
            format!("{} or a project's .mcp.json", files.join(", "))
        };
        let step =
            "remove it where it is configured, such as a --mcp-config file or managed-mcp.json";
        let reason = format!("token-max did not find it in {searched}");
        // Only a prefix with no `_` is the name it came from, unchanged.
        found.push(if server.contains('_') {
            Definition::Manual {
                step: step.into(),
                reason: format!("{reason}, and its tools' prefix does not spell its name"),
            }
        } else {
            Definition::Deny(Deny {
                name: server.into(),
                since: ELSEWHERE,
                step: step.into(),
                reason,
            })
        });
    }
    found
}

/// A claude.ai connector, named as its tools name it: blocked by the one display name, such
/// as `claude.ai Slack`, that a state file records it connected under and that gives its
/// tools this prefix.
fn connector(server: &str, files: &[String]) -> Definition {
    let step = "disconnect it at claude.ai, under Settings > Connectors";
    let reason = "it is a claude.ai connector";
    let mut names: IndexSet<String> = IndexSet::default();
    for file in files {
        let state = match crate::discovery::state(file) {
            Ok(state) => state,
            Err(e) => {
                return Definition::Manual {
                    step: step.into(),
                    reason: format!("{reason}, and {} ({file})", e.message),
                };
            }
        };
        let connected = state
            .get("claudeAiMcpEverConnected")
            .and_then(Value::as_array);
        names.extend(
            connected
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|name| tool_name(name) == server)
                .map(String::from),
        );
    }
    let mut names = names.into_iter();
    match (names.next(), names.next()) {
        (Some(name), None) => Definition::Deny(Deny {
            name,
            since: CONNECTOR,
            step: step.into(),
            reason: reason.into(),
        }),
        (None, _) => Definition::Manual {
            step: step.into(),
            reason: format!("{reason} whose name no state file records"),
        },
        (Some(_), Some(_)) => Definition::Manual {
            step: step.into(),
            reason: format!(
                "{reason}, and more than one of its recorded names gives its tools' prefix"
            ),
        },
    }
}

/// Servers configured for `profiles` whose tools are all off already: a Claude server
/// whose tools the user's `permissions.deny` denies, or one a project turned off with
/// `/mcp`, and a Codex server with `enabled = false`. A file that cannot be read is a step
/// by hand.
pub fn turned_off(profiles: &[Profile]) -> Vec<Definition> {
    let mut found: IndexSet<Entry> = IndexSet::default();
    // Codex tables some profile sharing their file keeps, by the file's resolved path:
    // another layer of that profile declares the server, or its layers cannot be read.
    let mut kept: IndexSet<(String, String)> = IndexSet::default();
    let resolved = |file: &str| realpath(file).unwrap_or_else(|_| file.to_string());
    let mut manual = vec![];
    let mut unreadable = |file: &str, e: crate::safe::ScanError| {
        let at = e.location.as_ref().map_or(file, |l| &*l.file);
        manual.push(Definition::Manual {
            step: format!("look in {file} for MCP servers that are off"),
            reason: format!("{} ({at})", e.message),
        })
    };
    for profile in profiles {
        let config = match settings(&profile.settings_file, profile.harness) {
            Ok(config) => config,
            Err(e) => {
                unreadable(&profile.settings_file, e);
                continue;
            }
        };
        if profile.harness == Harness::Codex {
            for (id, table) in members(config.get("mcp_servers")) {
                if table.get("enabled") != Some(&Value::Bool(false)) {
                    continue;
                }
                // Another layer that declares it may turn it back on, or start it once this
                // table is gone.
                match codex_layers(profile, id) {
                    Ok(layers) if layers.is_empty() => {}
                    Ok(_) => {
                        kept.insert((resolved(&profile.settings_file), id.clone()));
                        continue;
                    }
                    Err(e) => {
                        kept.insert((resolved(&profile.settings_file), id.clone()));
                        unreadable(&profile.settings_file, e);
                        continue;
                    }
                }
                found.insert(Entry {
                    server: id.clone(),
                    file: profile.settings_file.clone(),
                    harness: Harness::Codex,
                    path: vec!["mcp_servers".into(), id.clone()],
                });
            }
            continue;
        }
        let denied: Vec<&str> = members(config.get("permissions"))
            .get("deny")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let denies = |server: &str| {
            let name = tool_name(server);
            denied
                .iter()
                .any(|rule| *rule == format!("mcp__{name}") || *rule == format!("mcp__{name}__*"))
        };
        for file in state_files(&[profile]) {
            let state = match crate::discovery::state(&file) {
                Ok(state) => state,
                Err(e) => {
                    unreadable(&file, e);
                    continue;
                }
            };
            let projects = members(state.get("projects"));
            for entry in entries(&file, &state) {
                // A local-scope server can be turned off in its project alone.
                let off_here = match entry.path.as_slice() {
                    [_, project, _, key] => members(projects.get(project))
                        .get("disabledMcpServers")
                        .and_then(Value::as_array)
                        .is_some_and(|list| list.iter().any(|s| s.as_str() == Some(key))),
                    _ => false,
                };
                if off_here || denies(&entry.server) {
                    found.insert(entry);
                }
            }
        }
    }
    found
        .into_iter()
        .filter(|e| {
            e.harness != Harness::Codex || !kept.contains(&(resolved(&e.file), e.path[1].clone()))
        })
        .map(Definition::Entry)
        .chain(manual)
        .collect()
}

/// The other Codex layers that declare the server `id`: those that outrank the profile's
/// `config.toml` for some recorded session, a project's or named profile's file or a named
/// profile table in `config.toml` itself, which may rely on the user's table, and the
/// system `config.toml` below it, whose declaration would take effect once the user's
/// table that turns it off is gone.
fn codex_layers(profile: &Profile, id: &str) -> Result<Vec<String>, crate::safe::ScanError> {
    let declares =
        |config: &Map<String, Value>| members(config.get("mcp_servers")).contains_key(id);
    let mut layers = vec![];
    for file in profile
        .outranking_files
        .iter()
        .chain(&profile.codex_system_config)
    {
        if declares(&settings(file, Harness::Codex)?) {
            layers.push(file.clone());
        }
    }
    let user = settings(&profile.settings_file, Harness::Codex)?;
    for (name, table) in members(user.get("profiles")) {
        if declares(members(Some(table))) {
            layers.push(format!("{}:profiles.{name}", profile.settings_file));
        }
    }
    Ok(layers)
}

/// Each Claude Code state file the profiles use, once.
fn state_files(profiles: &[&Profile]) -> Vec<String> {
    let mut files: IndexSet<String> = IndexSet::default();
    let mut seen: IndexSet<String> = IndexSet::default();
    for file in profiles.iter().filter_map(|p| p.claude_config.as_ref()) {
        if seen.insert(realpath(file).unwrap_or_else(|_| file.clone())) {
            files.insert(file.clone());
        }
    }
    files.into_iter().collect()
}

/// The user- and local-scope servers a Claude Code state file declares.
fn entries(file: &str, config: &Map<String, Value>) -> Vec<Entry> {
    let entry = |path: Vec<String>, server: &str| Entry {
        server: server.into(),
        file: file.into(),
        harness: Harness::Claude,
        path,
    };
    let mut found: Vec<Entry> = members(config.get("mcpServers"))
        .keys()
        .map(|k| entry(vec!["mcpServers".into(), k.clone()], k))
        .collect();
    for (project, state) in members(config.get("projects")) {
        for key in members(state.get("mcpServers")).keys() {
            let path = vec![
                "projects".into(),
                project.clone(),
                "mcpServers".into(),
                key.clone(),
            ];
            found.push(entry(path, key));
        }
    }
    found
}

/// A Claude server's name as its tools carry it, `mcp__<name>__<tool>`. A claude.ai
/// connector's, such as `claude.ai Slack (2)`, also collapses runs of `_` and trims them
/// from its ends, to `claude_ai_Slack_2`, as Claude Code does. Its JavaScript writes a `_`
/// for each UTF-16 unit, so a character outside the BMP, such as an emoji, gives two.
pub(crate) fn tool_name(server: &str) -> String {
    let mut name = String::with_capacity(server.len());
    for c in server.chars() {
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            name.push(c);
        } else {
            name.extend(std::iter::repeat_n('_', c.len_utf16()));
        }
    }
    if !server.starts_with("claude.ai ") {
        return name;
    }
    let mut collapsed = String::with_capacity(name.len());
    for c in name.chars() {
        if !(c == '_' && collapsed.ends_with('_')) {
            collapsed.push(c);
        }
    }
    collapsed.trim_matches('_').into()
}

/// Claude Code's lock on its state file, held while token-max rewrites it. Claude Code
/// saves the file under the same lock, re-reading it first, so a removal made under it
/// survives sessions that are running. Like Claude Code's lock library, it refreshes the
/// lock's time while held, so no one takes it over as stale, and releases it only while
/// it is still the one that set that time.
pub(crate) struct Lock {
    dir: PathBuf,
    /// The time this holder last gave the lock; None once another holder replaced it.
    owned: Arc<Mutex<Option<SystemTime>>>,
    refresher: Option<std::thread::JoinHandle<()>>,
    stop: Arc<AtomicBool>,
}

/// A lock not refreshed for this long belongs to a process that exited, as Claude Code's
/// lock library treats it.
const STALE: Duration = Duration::from_secs(10);

/// How often a held lock's time is refreshed, well within `STALE`.
const REFRESH: Duration = Duration::from_secs(1);

/// How long to wait for a Claude Code session to finish its save.
pub(crate) const WAIT: Duration = Duration::from_secs(5);

impl Lock {
    /// Take the lock beside `file`, waiting up to `wait` for a session that holds it.
    pub(crate) fn take(file: &Path, wait: Duration) -> io::Result<Lock> {
        let mut name = file.as_os_str().to_owned();
        name.push(".lock");
        let dir = PathBuf::from(name);
        let started = SystemTime::now();
        loop {
            match fs::create_dir(&dir) {
                Ok(()) => return Lock::hold(dir),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
            if started.elapsed().unwrap_or_default() >= wait {
                // A stale lock is left for Claude Code's own lock library to take over:
                // removing it here could remove a fresh one another contender just made.
                let stale = modified(&dir).is_ok_and(|at| at.elapsed().unwrap_or_default() > STALE);
                let held = if stale {
                    "is left from a process that exited; remove it if no Claude Code is running"
                        .to_string()
                } else {
                    format!(
                        "was held by Claude Code for over {} seconds",
                        wait.as_secs()
                    )
                };
                return Err(io::Error::other(format!("{} {held}", dir.display())));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Hold the lock directory just made, refreshing its time until it is dropped.
    fn hold(dir: PathBuf) -> io::Result<Lock> {
        let set = match touch(&dir) {
            Ok(set) => set,
            Err(e) => {
                let _ = fs::remove_dir(&dir);
                return Err(e);
            }
        };
        let owned = Arc::new(Mutex::new(Some(set)));
        let stop = Arc::new(AtomicBool::new(false));
        let refresher = {
            let (dir, owned, stop) = (dir.clone(), owned.clone(), stop.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    std::thread::park_timeout(REFRESH);
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    let mut owned = owned.lock().unwrap_or_else(|e| e.into_inner());
                    let ours = owned.is_some() && modified(&dir).ok() == *owned;
                    *owned = if ours { touch(&dir).ok() } else { None };
                    if owned.is_none() {
                        break;
                    }
                }
            })
        };
        Ok(Lock {
            dir,
            owned,
            refresher: Some(refresher),
            stop,
        })
    }

    /// Whether this holder still has the lock: it refreshed it in time, and no one
    /// replaced it.
    pub(crate) fn held(&self) -> bool {
        let owned = self.owned.lock().unwrap_or_else(|e| e.into_inner());
        owned.is_some_and(|set| {
            modified(&self.dir).ok() == Some(set) && set.elapsed().unwrap_or_default() < STALE
        })
    }
}

/// Set the lock directory's time to now, returning the time it reads back.
fn touch(dir: &Path) -> io::Result<SystemTime> {
    #[cfg(windows)]
    let handle = {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_BACKUP_SEMANTICS, which opening a directory needs.
        fs::OpenOptions::new()
            .write(true)
            .custom_flags(0x0200_0000)
            .open(dir)?
    };
    #[cfg(not(windows))]
    let handle = fs::File::open(dir)?;
    handle.set_modified(SystemTime::now())?;
    modified(dir)
}

fn modified(dir: &Path) -> io::Result<SystemTime> {
    fs::metadata(dir)?.modified()
}

impl Drop for Lock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(refresher) = self.refresher.take() {
            refresher.thread().unpark();
            let _ = refresher.join();
        }
        // A lock someone else took over is theirs to release.
        let owned = *self.owned.lock().unwrap_or_else(|e| e.into_inner());
        if owned.is_some() && modified(&self.dir).ok() == owned {
            let _ = fs::remove_dir(&self.dir);
        }
    }
}

#[cfg(test)]
mod test;
