//! Antigravity: where its CLI (`agy`) and its ACP server keep their history, the requests
//! their transcripts record, and the MCP servers, skills and rule files it offers.
//!
//! Both keep their state under a Gemini directory: the CLI in `~/.gemini/antigravity-cli/`, and
//! the ACP server T3 Code runs in `antigravity-acp/` under the `--gemini-dir` T3 gives it. agy
//! ignores the `GEMINI_HOME` variable (1.5.17 and 1.5.20 write to `~/.gemini` with it set). Each conversation keeps a transcript of
//! its steps, `brain/<id>/.system_generated/logs/transcript.jsonl`, and every step that called
//! a model records its model and token counts there. Only each step's type, index, time, model,
//! counts and tool names, with the path of a Markdown file it read, are read; its prompt,
//! thinking, reply and tool text are skipped unread. `conversation_summaries.db` names each
//! conversation's workspace and, for a subagent, the conversation that started it and its agent.

use std::io::{BufRead, Read};
use std::sync::Arc;

use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::collections::{HashMap, HashSet, IndexMap, IndexSet};
use crate::controls::Env;
use crate::discovery::{absent, error, join};
use crate::model::{
    Agent, AgentControls, AgentDefinition, AgyCompaction, Api, BillingPart, CompactionControls,
    ContextKind, EffortControl, EventKind, EventMeta, Few, Harness, IdleAttribution, Location,
    Millis, Origin, PartKind, PerBucket, Profile, Request, RequestEvidence, RequestMeta, Snapshot,
    StructuralEvent, Subagent, Text, TtlControl, Usage, WindowControl,
};
use crate::safe::{ScanError, count, digest, identity, label, parse_instant};
use crate::sessions::Native;
use crate::version::Needs;

/// The CLI's directory under the Gemini directory.
pub(crate) const CLI: &str = "antigravity-cli";

/// The environment variables Antigravity discovery reads by name: the compaction threshold.
pub(crate) const VARIABLES: &[&str] = &[OVERRIDE];

/// The ACP server's directory under the `--gemini-dir` T3 Code gives each instance.
pub(crate) const ACP: &str = "antigravity-acp";

/// The models.dev provider Antigravity's Gemini models are priced under.
pub(crate) const PROVIDER: &str = "google";

/// The models.dev provider of the Google Cloud catalog that serves the Claude and GPT-OSS
/// models Antigravity also offers, which `google` lacks.
const PARTNER: &str = "google-vertex";

/// The reasoning efforts a recorded model slug can end in, such as `gemini-4-neon-high`;
/// `--effort` takes `max` too.
const EFFORTS: [&str; 6] = ["minimal", "low", "medium", "high", "xhigh", "max"];

/// The Gemini models Antigravity's [model docs](https://antigravity.google/docs/models)
/// list, checked 2026-11-30, by their `google` catalog IDs; a subagent line compares with the
/// cheapest of them.
pub(crate) const OFFERED: [&str; 7] = [
    "gemini-4-neon",
    "gemini-4-carbon",
    "gemini-4-argon",
    "gemini-4-hydrogen",
    "gemini-3.8-flash",
    "gemini-3.7-flash",
    "gemini-3.6-flash",
];

/// Antigravity's documentation of what chooses the main session's model and effort.
pub(crate) const EFFORT_SOURCES: [&str; 3] = [
    "https://antigravity.google/docs/cli/reference (2026-11-30)",
    "https://antigravity.google/docs/cli/commands/effort (2026-11-30)",
    "https://antigravity.google/docs/models#orchestrator (2026-11-30)",
];

/// Why the main-session default is unknown when `settings.json` names no model.
const NO_MODEL: &str = "no setting names the model, so Antigravity runs the default model and effort the account's plan gives, which no local file records";

/// The database that names each conversation's workspace and parent, in the root.
const SUMMARIES: &str = "conversation_summaries.db";

/// What an Antigravity request's pricing assumes, since Antigravity records no tier.
const STANDARD_TIER: &str =
    "Antigravity records no service tier; priced at Google's standard catalog rate";

/// Why a request with no recorded model is priced at its conversation's.
const CACHED_MODEL: &str = "Antigravity recorded no model for this request; it read the conversation's cache, which Gemini keeps per model, and every earlier request in the conversation ran one model, so it is priced at that model";

/// The CLI's root, which holds its conversations: `~/.gemini/antigravity-cli`, whatever
/// `GEMINI_HOME` says, since agy reads only its `--gemini-dir` flag, which `agy acp` takes.
pub(crate) fn cli_root(home: &str) -> String {
    join(&[home, ".gemini", CLI])
}

/// Every conversation's transcript under `root`, in path order.
fn transcripts(root: &str) -> Result<Vec<String>, ScanError> {
    let brain = join(&[root, "brain"]);
    let entries = match std::fs::read_dir(&brain) {
        Ok(entries) => entries,
        Err(e) if absent(e.kind()) => return Ok(vec![]),
        Err(_) => return Err(error("cannot list Antigravity conversations", &brain, 0)),
    };
    let mut files = vec![];
    for entry in entries {
        let entry = entry.map_err(|_| error("cannot list Antigravity conversations", &brain, 0))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let file = join(&[
            &brain,
            &name,
            ".system_generated",
            "logs",
            "transcript.jsonl",
        ]);
        match std::fs::metadata(&file) {
            Ok(info) if info.is_file() => files.push(file),
            Ok(_) => {}
            Err(e) if absent(e.kind()) => {}
            Err(_) => return Err(error("cannot inspect Antigravity transcript", &file, 0)),
        }
    }
    files.sort();
    Ok(files)
}

/// The line a run's log opens with, naming its agy version.
const VERSION_LINE: &[u8] = b"Language server version: ";

/// The line a run's log writes when it opens or resumes a conversation, before its ID.
const OPENED_LINE: &[u8] = b"Starting conversation update stream for ";

/// One run's log in `log/`, such as `cli-20261123_155835.log` or
/// `acp-server-20261122_074523-3091207.log`, by the local time its name says it started.
struct RunLog {
    file: String,
    /// `YYYYMMDD_HHMMSS`, which orders runs.
    started: String,
}

/// Every run's log in the root, oldest first; none when it keeps no `log/`.
fn run_logs(root: &str) -> Result<Vec<RunLog>, ScanError> {
    let dir = join(&[root, "log"]);
    let mut logs: Vec<RunLog> = entries(&dir, false)?
        .into_iter()
        .filter_map(|name| {
            let stem = name.strip_suffix(".log")?;
            let started = stem.split('-').find(|part| {
                let b = part.as_bytes();
                b.len() == 15
                    && b[8] == b'_'
                    && b.iter()
                        .enumerate()
                        .all(|(i, c)| i == 8 || c.is_ascii_digit())
            })?;
            Some(RunLog {
                started: started.into(),
                file: join(&[&dir, &name]),
            })
        })
        .collect();
    logs.sort_by(|a, b| a.started.cmp(&b.started).then_with(|| a.file.cmp(&b.file)));
    Ok(logs)
}

/// The version a log line names after `VERSION_LINE`, when it is a plain release label.
fn logged_version(rest: &[u8]) -> Option<Text> {
    let text = std::str::from_utf8(rest).ok()?.trim_end();
    let valid = (1..=32).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b));
    valid.then(|| text.into())
}

/// Read `log` line by line, handing each line to `visit` until it returns false.
fn each_line(log: &str, mut visit: impl FnMut(&[u8]) -> bool) -> Result<(), ScanError> {
    let unreadable = || error("cannot read Antigravity log", log, 0);
    let handle = match std::fs::File::open(log) {
        Ok(handle) => handle,
        // A log rotated away since the listing has nothing left to say.
        Err(e) if absent(e.kind()) => return Ok(()),
        Err(_) => return Err(unreadable()),
    };
    let mut reader = std::io::BufReader::new(handle);
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader
            .read_until(b'\n', &mut line)
            .map_err(|_| unreadable())?
            == 0
        {
            return Ok(());
        }
        if !visit(&line) {
            return Ok(());
        }
    }
}

/// The version the root's newest logged run logged, which the next run most likely matches.
fn newest_run(root: &str) -> Result<Option<Text>, ScanError> {
    let Some(log) = run_logs(root)?.pop() else {
        return Ok(None);
    };
    let mut version = None;
    each_line(&log.file, |line| {
        if let Some(at) = memchr::memmem::find(line, VERSION_LINE) {
            version = logged_version(&line[at + VERSION_LINE.len()..]);
            return false;
        }
        true
    })?;
    Ok(version)
}

/// When a log line was written, from its glog prefix (`I1123 15:58:37.651683`) in local time
/// and the year its run started in, rolling over to the next year when the month falls back.
fn logged_time(line: &[u8], started: &str) -> Option<Millis> {
    // ASCII, so every slice below falls on a character boundary.
    let prefix = std::str::from_utf8(line.get(..21)?)
        .ok()
        .filter(|p| p.is_ascii())?;
    let (month, day, time) = (&prefix[1..3], &prefix[3..5], &prefix[6..21]);
    let shaped = matches!(line[0], b'I' | b'W' | b'E' | b'F')
        && line[5] == b' '
        && month.bytes().chain(day.bytes()).all(|b| b.is_ascii_digit());
    if !shaped {
        return None;
    }
    let year: i32 = started.get(..4)?.parse().ok()?;
    let year = if month < started.get(4..6)? {
        year + 1
    } else {
        year
    };
    parse_instant(&format!("{year:04}-{month}-{day}T{time}"))
}

/// When a logged run opened or resumed a conversation, and the version it logged.
type Run = (Millis, Option<Text>);

/// A conversation's [`Run`]s, in time order.
type Runs = Vec<Run>;

/// When each conversation was opened or resumed by a logged run, and that run's version, in
/// time order, from the root's run logs. Only those two lines are read from a log.
fn opens(root: &str) -> Result<HashMap<String, Runs>, ScanError> {
    let mut found: HashMap<String, Runs> = HashMap::default();
    for log in run_logs(root)? {
        let mut version: Option<Text> = None;
        each_line(&log.file, |line| {
            if version.is_none()
                && let Some(at) = memchr::memmem::find(line, VERSION_LINE)
            {
                version = logged_version(&line[at + VERSION_LINE.len()..]);
            } else if let Some(at) = memchr::memmem::find(line, OPENED_LINE) {
                let rest = &line[at + OPENED_LINE.len()..];
                let end = rest
                    .iter()
                    .position(|b| !(b.is_ascii_alphanumeric() || *b == b'-'))
                    .unwrap_or(rest.len());
                if let (Ok(id), Some(time)) = (
                    std::str::from_utf8(&rest[..end]),
                    logged_time(line, &log.started),
                ) && !id.is_empty()
                {
                    found
                        .entry(id.into())
                        .or_default()
                        .push((time, version.clone()));
                }
            }
            true
        })?;
    }
    for list in found.values_mut() {
        list.sort_by_key(|(time, _)| *time);
    }
    Ok(found)
}

/// The variable that sets Antigravity's compaction threshold, which no settings file holds.
pub(crate) const OVERRIDE: &str = "AGY_CLI_AUTO_COMPACT_OVERRIDE";

/// The release from which [`OVERRIDE`] applies to every eligible model; before it, only to
/// some.
pub(crate) const OVERRIDE_SINCE: Needs = Needs::antigravity(5, 15);

/// What an unset [`OVERRIDE`] leaves the threshold at: the 1.5.20 binary's `/context` has an
/// "Auto-compact at server default" row, and its harness configuration, which Google's server
/// sends, carries a `compaction_threshold`.
pub(crate) const SERVER_DEFAULT: &str =
    "so agy compacts at a default its server sends, which no record shows";

/// Why a window waits when a request its replay changes may not have honored [`OVERRIDE`].
pub(crate) const STALE: &str = "a request whose replay this window or the current one changes ran agy before 1.5.15, when AGY_CLI_AUTO_COMPACT_OVERRIDE applied only to some models, or on a version its logs don't show";

/// Where an Antigravity profile's [`OVERRIDE`] is set, and its value there: None when it is
/// unset, `Some(None)` when it is a secret or a value token-max doesn't read.
pub(crate) struct Override<'a> {
    pub owner: String,
    pub value: Option<Option<&'a str>>,
}

impl<'a> Override<'a> {
    /// The override as the environment token-max runs in sets it, for the CLI.
    pub(crate) fn shell(env: &'a Env) -> Self {
        Override {
            owner: OVERRIDE.into(),
            value: env.get(OVERRIDE).map(|v| Some(v.as_str())),
        }
    }
}

/// A threshold [`OVERRIDE`] sets, as agy reads it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Threshold {
    Tokens(i64),
    /// A percentage of the model's context window, above zero and at most 100.
    Percent(f64),
}

/// A plain decimal: digits, with at most one point between digits.
fn decimal(text: &str) -> Option<f64> {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, "0"));
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !(digits(whole) && digits(fraction)) {
        return None;
    }
    text.parse().ok()
}

/// The threshold `text` sets: a token count (`700000`), a `K` or `M` shorthand (`800K`,
/// `0.5M`) or a percentage (`80%`), as agy's changelog spells them; None for anything else.
fn threshold(text: &str) -> Option<Threshold> {
    if let Some(number) = text.strip_suffix('%') {
        return decimal(number)
            .filter(|&p| p > 0.0 && p <= 100.0)
            .map(Threshold::Percent);
    }
    let (number, scale) = match (text.strip_suffix('K'), text.strip_suffix('M')) {
        (Some(number), _) => (number, 1e3),
        (_, Some(number)) => (number, 1e6),
        // A bare count is whole: only a shorthand takes a fraction.
        _ if text.contains('.') => return None,
        _ => (text, 1.0),
    };
    let tokens = (decimal(number)? * scale).floor();
    // A count past a trillion is no context window.
    (1.0..1e12)
        .contains(&tokens)
        .then_some(Threshold::Tokens(tokens as i64))
}

/// An Antigravity profile's compaction controls: the threshold `source` sets. The reader fills
/// in the version its newest logged run logged, which [`OVERRIDE_SINCE`] gates, for a report.
fn compaction(source: Override<'_>) -> CompactionControls {
    let Override { owner, value } = source;
    let unset = value.is_none();
    let (value, percent, reason) = match value {
        None => (None, None, format!("{OVERRIDE} is unset, {SERVER_DEFAULT}")),
        Some(None) => (
            None,
            None,
            format!(
                "{owner} is a secret or a value token-max doesn't read, so the trigger is unresolved"
            ),
        ),
        Some(Some(text)) => match threshold(text) {
            Some(Threshold::Tokens(n)) => (
                Some(n),
                None,
                format!("{owner} sets the threshold at {n} tokens"),
            ),
            Some(Threshold::Percent(p)) => (
                None,
                Some(p),
                format!("{owner} sets the threshold at {p}% of each model's context window"),
            ),
            None => (
                None,
                None,
                format!("{owner} is not a threshold agy documents, so the trigger is unresolved"),
            ),
        },
    };
    CompactionControls {
        default: WindowControl {
            value,
            owner,
            reason,
            applicable: value.is_some() || percent.is_some(),
            minimum_claude_patch: None,
            comparison_unknown: None,
            unset,
            setting: None,
        },
        models: IndexMap::default(),
        capped: false,
        declared: None,
        tuned: IndexMap::default(),
        contexts: IndexMap::default(),
        percent: None,
        layers: None,
        antigravity: Some(AgyCompaction {
            percent,
            newest: None,
        }),
    }
}

/// The window `model`'s requests compact at under `compaction`: a percentage override
/// resolves against the model's context window, which every provider in `providers` that
/// priced it must agree on.
pub(crate) fn window_control<'p>(
    compaction: &CompactionControls,
    model: Option<&str>,
    providers: impl IntoIterator<Item = &'p str>,
    catalog: &crate::prices::Catalog,
) -> WindowControl {
    let mut control = compaction.default.clone();
    let Some(percent) = compaction.antigravity.as_ref().and_then(|a| a.percent) else {
        return control;
    };
    let contexts: HashSet<Option<u64>> = providers
        .into_iter()
        .map(|provider| catalog.context(provider, model?))
        .collect();
    let mut contexts = contexts.into_iter();
    let context = match (contexts.next(), contexts.next()) {
        (Some(Some(context)), None) => Some(context),
        _ => None,
    };
    // A percentage that floors below one token names no window, as a count of zero doesn't.
    let window = context.map(|context| (context as f64 * percent / 100.0).floor() as i64);
    match (context, window) {
        (Some(context), Some(window)) if window >= 1 => {
            control.value = Some(window);
            control.reason = format!(
                "{}, so this {context}-token context compacts at {window} tokens",
                control.reason
            );
        }
        (Some(context), _) => {
            control.applicable = false;
            control.reason = format!(
                "{}, which is under one token of this {context}-token context, so the trigger is unresolved",
                control.reason
            );
        }
        _ => {
            control.applicable = false;
            control.reason = format!(
                "{}, and the price catalog gives no one context window for this model, so the trigger is unresolved",
                control.reason
            );
        }
    }
    control
}

/// One Antigravity root's profile: its transcripts, and the compaction threshold `threshold`
/// sets, the only setting token-max changes, since no record says what else Antigravity sent
/// besides the conversation.
pub(crate) fn profile(
    canonical: String,
    alias: String,
    key: &str,
    threshold: Override<'_>,
) -> Result<Profile, ScanError> {
    let histories = transcripts(&canonical)?;
    let unset = |reason: &str| TtlControl {
        value: None,
        owner: String::new(),
        reason: reason.into(),
        varies: false,
    };
    Ok(Profile {
        id: identity(key),
        harness: Harness::Antigravity,
        settings_file: join(&[&canonical, "settings.json"]),
        root: canonical,
        aliases: vec![alias],
        histories,
        ttl: PerBucket {
            main: unset("Antigravity's cache lifetime is not replayed"),
            subagent: unset("Antigravity's cache lifetime is not replayed"),
        },
        provider: None,
        billing: None,
        settings: Default::default(),
        mcp_servers: vec![],
        compaction: compaction(threshold),
        idle: None,
        speed: None,
        bash: None,
        retention: None,
        turn_end: None,
        effort: None,
        advisor: None,
        allowlist: None,
        project_files: vec![],
        speed_directories: None,
        idle_directories: None,
        background: vec![],
        background_directories: IndexMap::default(),
        background_requests: IndexMap::default(),
        memory: None,
        inbound: None,
        t3: None,
        plugins: None,
        skill: None,
        agents: AgentControls::default(),
        instruction_budget_file: None,
        instruction_budget_unresolved: None,
        outranking_files: vec![],
        unreadable_project_files: vec![],
        ttl_directories: IndexMap::default(),
        claude_config: None,
        updater: None,
        codex_system_config: None,
        switched_off: vec![],
        pretended_on: vec![],
        policy_off: vec![],
        cache_stack: None,
    })
}

/// One root's requests, conversations and subagents, ready for the reader.
#[derive(Debug, Default)]
pub(crate) struct History {
    pub requests: Vec<Request>,
    /// A compaction boundary for each checkpoint, linked to its request.
    pub events: Vec<StructuralEvent>,
    /// Each conversation, with its transcript.
    pub sessions: Vec<(Native, Text)>,
    pub subagents: Vec<Subagent>,
    /// Each transcript as read, with the unfinished last line it left unread.
    pub snapshots: Vec<Snapshot>,
    /// Every tool call the transcripts record.
    pub calls: Vec<Call>,
    /// The version the root's newest logged run logged, read only with versions.
    pub newest: Option<Text>,
}

/// One tool call a transcript records: its tool, and the Markdown file it read, if any, such
/// as a skill's `SKILL.md` or a rule file.
#[derive(Debug)]
pub(crate) struct Call {
    pub time: Millis,
    pub tool: String,
    pub read: Option<String>,
}

/// What `conversation_summaries.db` says about one conversation.
#[derive(Debug, Default, PartialEq)]
struct Summary {
    cwd: Option<Text>,
    parent: Option<String>,
    agent: Option<String>,
}

/// The local path a `file://` URI names, when it is absolute and UTF-8.
fn file_path(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("file://")?;
    let bytes = rest.as_bytes();
    let mut path = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            path.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            path.push(bytes[i]);
            i += 1;
        }
    }
    let path = String::from_utf8(path).ok()?;
    // `file:///C:/work` names `C:/work` on Windows.
    let path = match path.strip_prefix('/') {
        Some(drive) if cfg!(windows) && drive.as_bytes().get(1) == Some(&b':') => drive.into(),
        _ => path,
    };
    crate::safe::is_absolute(&path).then_some(path)
}

/// Why the summaries could not be read, without their contents.
fn unreadable(file: &str, e: rusqlite::Error) -> ScanError {
    let reason = match e {
        rusqlite::Error::SqliteFailure(e, _)
            if matches!(
                e.code,
                rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
            ) =>
        {
            "Antigravity conversation summaries are locked"
        }
        rusqlite::Error::SqliteFailure(_, _) => "cannot read Antigravity conversation summaries",
        _ => "unexpected Antigravity conversation summaries shape",
    };
    error(reason, file, 0)
}

/// Each conversation's workspace, parent and agent, by conversation ID; empty when the root
/// keeps no summaries.
fn summaries(root: &str) -> Result<HashMap<String, Summary>, ScanError> {
    let file = join(&[root, SUMMARIES]);
    match std::fs::metadata(&file) {
        Ok(_) => {}
        Err(e) if absent(e.kind()) => return Ok(HashMap::default()),
        Err(_) => {
            return Err(error(
                "cannot inspect Antigravity conversation summaries",
                &file,
                0,
            ));
        }
    }
    let fail = |e| unreadable(&file, e);
    let mut db = Connection::open_with_flags(
        &file,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(fail)?;
    // Antigravity writes while it runs; a reader waits out a write briefly, then fails loud.
    db.busy_timeout(std::time::Duration::from_secs(5))
        .map_err(fail)?;
    db.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF;")
        .map_err(fail)?;
    let tx = db.transaction().map_err(fail)?;
    let mut found = HashMap::default();
    {
        // Titles, previews and summaries stay in SQLite.
        let mut statement = tx
            .prepare(
                "SELECT conversation_id, workspace_uris, agent_name, parent_conversation_id
                 FROM conversation_summaries",
            )
            .map_err(fail)?;
        let mut rows = statement.query([]).map_err(fail)?;
        while let Some(row) = rows.next().map_err(fail)? {
            let Some(id) = row.get::<_, Option<String>>(0).map_err(fail)? else {
                continue;
            };
            let uris: Option<String> = row.get(1).map_err(fail)?;
            let cwd = uris
                .and_then(|u| serde_json::from_str::<Vec<String>>(&u).ok())
                .and_then(|u| u.first().and_then(|u| file_path(u)))
                .map(Text::from);
            let name = |index| -> Result<Option<String>, ScanError> {
                let text: Option<String> = row.get(index).map_err(fail)?;
                Ok(text.and_then(|t| label(&Value::from(t))))
            };
            found.insert(
                id,
                Summary {
                    cwd,
                    agent: name(2)?,
                    parent: name(3)?,
                },
            );
        }
    }
    tx.rollback().map_err(fail)?;
    Ok(found)
}

/// One transcript step, by the fields token-max reads; its text is skipped unread.
#[derive(Deserialize)]
struct Step {
    #[serde(rename = "type")]
    kind: Option<String>,
    step_index: Option<u64>,
    created_at: Option<String>,
    model: Option<String>,
    input_tokens: Option<Value>,
    cache_read_tokens: Option<Value>,
    output_tokens: Option<Value>,
    tool_calls: Option<Vec<StepCall>>,
}

/// One tool call in a step, by its name and the file it reads; its other arguments are
/// skipped unread.
#[derive(Deserialize)]
struct StepCall {
    name: Option<Value>,
    args: Option<CallArgs>,
}

/// The one argument read: the file `read_file` reads.
#[derive(Deserialize)]
struct CallArgs {
    #[serde(rename = "Path")]
    path: Option<Value>,
}

/// The tool that reads a file, which is how Antigravity loads a skill's `SKILL.md` and a rule
/// file the model chooses to.
const READ_FILE: &str = "read_file";

/// A recorded model slug as its model and effort: `gemini-4-neon-high` is `gemini-4-neon` at
/// `high`.
fn split_model(slug: &str) -> (String, Option<String>) {
    match slug.rsplit_once('-') {
        Some((model, effort)) if !model.is_empty() && EFFORTS.contains(&effort) => {
            (model.into(), Some(effort.into()))
        }
        _ => (slug.into(), None),
    }
}

/// A saved `model` as its model and effort. `/model` and `/effort` save a model's label,
/// such as `Gemini 4 Neon (High)`, whose parenthesized effort is split off, and `--model`
/// takes a slug, such as `gemini-4-neon-high`, which is split as a recorded one is. A label
/// with no effort, such as `Gemini 3.8 Flash`, keeps none.
fn split_saved(value: &str) -> (String, Option<String>) {
    if !value.contains(char::is_whitespace) {
        return split_model(value);
    }
    let effort = value
        .strip_suffix(')')
        .and_then(|v| v.rsplit_once(" ("))
        .map(|(model, effort)| (model, effort.to_ascii_lowercase()))
        .filter(|(model, effort)| !model.is_empty() && EFFORTS.contains(&effort.as_str()));
    match effort {
        Some((model, effort)) => (catalog_id(model.trim()), Some(effort)),
        None => (value.into(), None),
    }
}

/// A Gemini label's catalog ID where Antigravity offers it, such as `gemini-4-neon` for
/// `Gemini 4 Neon`, so the default reads as the recorded runs do; else the label.
fn catalog_id(label: &str) -> String {
    let id = label.to_ascii_lowercase().replace(' ', "-");
    if OFFERED.contains(&id.as_str()) {
        id
    } else {
        label.into()
    }
}

/// Whether a saved model is an Orchestrator one, which plans and executes on two models
/// whose efforts `orchestrator` sets: `Orchestrator (Neon)` by label, or
/// `gemini-pro-orchestrator` and its planner variants by slug.
fn orchestrator(value: &str) -> bool {
    let value = value.to_ascii_lowercase();
    value.starts_with("orchestrator") || value.starts_with("gemini-pro-orchestrator")
}

/// A native profile's main-session default from its `settings.json`, `file`: `model`, which
/// `/model` and `/effort` save and whose label carries the effort, and for an Orchestrator
/// model, `orchestrator`'s `planner` and `executor`, which set its roles' models and
/// efforts. A session's `--model` and `--effort` aren't saved.
pub(crate) fn effort(settings: Result<Map<String, Value>, ScanError>, file: &str) -> EffortControl {
    let model_owner = format!("{file}:model");
    let control =
        |model: Option<String>, level: Option<String>, owner: String, why: Option<String>| {
            EffortControl {
                model,
                model_owner: model_owner.clone(),
                effective: level.clone(),
                level,
                owner,
                lowered: None,
                caps: vec![],
                default: None,
                unresolved: why,
                picked: None,
                provider: None,
            }
        };
    // A file token-max can't read leaves only this line unknown: the transcripts, which
    // every other line and the session export read, don't depend on it.
    let settings = match settings {
        Ok(settings) => settings,
        Err(e) => {
            let why = format!("{file} cannot be read as JSON: {e}");
            return control(None, None, model_owner.clone(), Some(why));
        }
    };
    let value = match settings.get("model") {
        // Antigravity saves no key for its default, the empty string.
        None => "",
        Some(Value::String(value)) => value.trim(),
        Some(_) => {
            let why = format!("model in {file} is not a string");
            return control(None, None, model_owner.clone(), Some(why));
        }
    };
    if value.is_empty() {
        return control(None, None, model_owner.clone(), Some(NO_MODEL.into()));
    }
    if orchestrator(value) {
        let key = "orchestrator";
        // agy 1.5.15 and later default both roles to `high`, which the reader gates on the
        // newest logged run (see [`gate_effort`]).
        return match settings.get(key) {
            None => control(
                Some(value.into()),
                Some("high".into()),
                format!("{file}:{key}{}", crate::effort::MODEL_DEFAULT),
                None,
            ),
            Some(roles) => match orchestrated(roles, file) {
                Ok((model, level)) => EffortControl {
                    model_owner: roles_owner(file),
                    ..control(Some(model), Some(level), roles_owner(file), None)
                },
                Err(why) => control(Some(value.into()), None, roles_owner(file), Some(why)),
            },
        };
    }
    match split_saved(value) {
        (model, Some(level)) => control(Some(model), Some(level), model_owner.clone(), None),
        (model, None) => control(
            Some(model),
            None,
            format!("{model_owner}{}", crate::effort::MODEL_DEFAULT),
            Some(format!(
                "{value} names no effort, so it runs at the server's default for that model, which no local file records"
            )),
        ),
    }
}

/// The keys `/model` saves an Orchestrator's roles in, each a label such as
/// `Gemini 4 Carbon (Medium)`, as `model` is (agy 1.5.20, checked 2026-11-30).
const ROLES: [&str; 2] = ["planner", "executor"];

/// The setting that names an Orchestrator's roles: both keys, under `orchestrator` in `file`.
fn roles_owner(file: &str) -> String {
    format!("{file}:orchestrator.planner and orchestrator.executor")
}

/// The models and efforts an Orchestrator's saved `orchestrator`, `roles`, sets, such as
/// `gemini-4-carbon plans, gemini-4-neon executes` at `medium planning, low executing`, or
/// one level when both roles share it; else why they can't be named. `model` keeps a label
/// such as `Orchestrator (Neon)` whatever planner is picked, so the roles name the models.
fn orchestrated(roles: &Value, file: &str) -> Result<(String, String), String> {
    let Some(roles) = roles.as_object() else {
        return Err(format!("orchestrator in {file} is not an object"));
    };
    let mut pairs = vec![];
    for role in ROLES {
        let value = match roles.get(role) {
            Some(Value::String(value)) if !value.trim().is_empty() => value.trim(),
            Some(_) => {
                return Err(format!(
                    "orchestrator.{role} in {file} is not a model label"
                ));
            }
            None => return Err(format!("orchestrator in {file} names no {role}")),
        };
        match split_saved(value) {
            (model, Some(level)) => pairs.push((model, level)),
            (_, None) => {
                return Err(format!(
                    "orchestrator.{role} in {file}, {value}, names no effort, so it runs at the server's default for that model, which no local file records"
                ));
            }
        }
    }
    let [(planner, plans), (executor, executes)] = <[_; 2]>::try_from(pairs).expect("two roles");
    let model = format!("Orchestrator ({planner} plans, {executor} executes)");
    let level = if plans == executes {
        plans
    } else {
        format!("{plans} planning, {executes} executing")
    };
    Ok((model, level))
}

/// The release from which both Orchestrator roles default to `high`; before it, each
/// defaulted to its model family's highest level.
const ORCHESTRATOR_HIGH_SINCE: Needs = Needs::antigravity(5, 15);

/// Leave an Orchestrator default of `high` unknown unless the newest logged run, `newest`,
/// shows a release that defaults to it.
pub(crate) fn gate_effort(effort: &mut EffortControl, newest: Option<&str>) {
    let defaulted = effort.level.is_some()
        && effort
            .owner
            .ends_with(&format!(":orchestrator{}", crate::effort::MODEL_DEFAULT));
    if defaulted && !ORCHESTRATOR_HIGH_SINCE.met(newest) {
        let ran = newest.map_or("no version its logs show".to_string(), |v| {
            format!("agy {v}")
        });
        effort.level = None;
        effort.effective = None;
        effort.unresolved = Some(format!(
            "agy before {} defaulted each Orchestrator role to its family's highest level, and the newest logged run was {ran}",
            ORCHESTRATOR_HIGH_SINCE.number()
        ));
    }
}

/// Whether a model is Claude, whose cache bills writes Antigravity doesn't record.
fn claude(model: &str) -> bool {
    model.starts_with("claude-")
}

/// Where a model is priced: its models.dev provider and its ID there. Google Cloud lists
/// `claude-sonnet-5-5` as `claude-sonnet-5-5@default` and `gpt-oss-120b` as
/// `openai/gpt-oss-120b-maas`.
fn catalog_entry(model: &str) -> (&'static str, String) {
    if claude(model) {
        (PARTNER, format!("{model}@default"))
    } else if model.starts_with("gpt-oss-") {
        (PARTNER, format!("openai/{model}-maas"))
    } else {
        (PROVIDER, model.into())
    }
}

/// `r` priced in Gemini's catalog, to compare its recorded tokens on a Gemini model: its
/// uncached input is ordinary, since Gemini's implicit cache bills no writes.
pub(crate) fn as_gemini(r: &Request) -> Request {
    let mut r = r.clone();
    Arc::make_mut(&mut r.meta).provider = Some(PROVIDER.into());
    for p in &mut r.parts {
        p.usage.write = Some(0);
    }
    r
}

/// The usage Antigravity records, normalized: its input excludes cache reads, which are
/// added back, and its output already counts thinking. Gemini's implicit cache and
/// GPT-OSS's bill no writes. Claude's bill writes Antigravity doesn't record, which pricing
/// assumes (see [`crate::prices::UNRECORDED_WRITES`]).
fn usage(input: Option<i64>, read: Option<i64>, output: Option<i64>, claude: bool) -> Usage {
    Usage {
        input: input.zip(read).map(|(input, read)| input + read),
        output,
        read,
        write: if claude { None } else { Some(0) },
        ..Usage::default()
    }
}

/// A request's ID, its step zero-padded so requests created in the same second, which tie on
/// time, sort by step.
fn request_id(session: &str, step: u64) -> Text {
    format!("antigravity:{session}:{step:020}").into()
}

/// The conversation a transcript belongs to: the `brain/<id>` directory it is under.
fn conversation(file: &str) -> Option<&str> {
    let mut parts = file.rsplit(['/', '\\']);
    let _ = (parts.next()?, parts.next()?, parts.next()?);
    parts.next().filter(|id| !id.is_empty())
}

/// Every request, conversation and subagent `root`'s transcripts record. `profiles` are the
/// profiles that read the root; with `versions`, each request's agy version and the newest
/// run's come from the run logs.
pub(crate) fn read(
    root: &str,
    files: &[String],
    profiles: &[String],
    versions: bool,
) -> Result<History, ScanError> {
    let summaries = summaries(root)?;
    // Only a report weighs versions, so a session export reads no run log.
    let (opens, newest) = if versions {
        (opens(root)?, newest_run(root)?)
    } else {
        Default::default()
    };
    let profiles: crate::model::Profiles = profiles.into();
    let mut history = History {
        newest,
        ..History::default()
    };
    for file in files {
        let Some(id) = conversation(file) else {
            return Err(error("unexpected Antigravity transcript path", file, 0));
        };
        let summary = summaries.get(id);
        let key: Text = identity(id).into();
        let parent = summary.and_then(|s| s.parent.clone());
        let agent = summary.and_then(|s| s.agent.clone());
        let cwd = summary.and_then(|s| s.cwd.clone());
        let shared = RequestMeta {
            harness: Harness::Antigravity,
            session: key.clone(),
            agent: if parent.is_some() {
                Agent::Subagent
            } else {
                Agent::Main
            },
            mode: agent.as_deref().map(Text::from),
            model: None,
            provider: Some(PROVIDER.into()),
            api: Api::Unknown,
            source: None,
            trigger: None,
            version: None,
            client: None,
            cwd: cwd.clone(),
            effort: None,
            server_tools: None,
            profiles: profiles.clone(),
            attempt: None,
            reply_tier: None,
            requested_speed: None,
            issues: vec![STANDARD_TIER.into()],
        };
        // A subagent runs in its parent's process, whose log may name only the parent.
        let mut runs = &[][..];
        let mut at = Some(id);
        for _ in 0..=summaries.len() {
            let Some(conversation) = at else { break };
            if let Some(found) = opens.get(conversation) {
                runs = found.as_slice();
                break;
            }
            at = summaries
                .get(conversation)
                .and_then(|s| s.parent.as_deref());
        }
        let (created, snapshot) = read_transcript(file, &shared, runs, &mut history)?;
        history.snapshots.push(snapshot);
        if let Some(parent) = &parent {
            history.subagents.push(Subagent {
                harness: Harness::Antigravity,
                session: key.clone(),
                parent: Some(identity(parent).into()),
                kind: agent.unwrap_or_else(|| crate::reader::UNRECORDED.into()),
                built_in: None,
                fork: false,
                native: false,
                model: None,
                effort: None,
            });
        }
        let native = Native {
            key,
            id: id.into(),
            parent,
            cwd,
            version: None,
            created: created.unwrap_or(0),
        };
        history.sessions.push((native, file.as_str().into()));
    }
    Ok(history)
}

/// The version of the run whose logged open or resume of a conversation most recently
/// precedes `time`, from `runs`, in time order; None when no logged one does. Transcripts
/// record whole seconds, so an open counts from the start of its second.
fn version_at(runs: &[Run], time: Millis) -> Option<Text> {
    let after = runs.partition_point(|(open, _)| open - open.rem_euclid(1000) <= time);
    runs[..after]
        .last()
        .and_then(|(_, version)| version.clone())
}

/// Add one transcript's requests to `history`, each sharing `shared` but for its model,
/// effort, source and version, which `runs` ties it to, with a compaction event for each
/// checkpoint and its tool calls, and return when the conversation began and what was read.
fn read_transcript(
    file: &str,
    shared: &RequestMeta,
    runs: &[Run],
    history: &mut History,
) -> Result<(Option<Millis>, Snapshot), ScanError> {
    let requests = &mut history.requests;
    let handle = crate::safe::open_regular(file)
        .map_err(|_| error("cannot read Antigravity transcript", file, 0))?;
    let unreadable = |_| error("cannot read Antigravity transcript", file, 0);
    let (device, inode) = crate::reader::file_identity(&handle).map_err(unreadable)?;
    let bytes = handle.metadata().map_err(unreadable)?.len();
    // Read only the bytes the snapshot names, whatever Antigravity appends meanwhile.
    let mut reader = std::io::BufReader::new(handle).take(bytes);
    let mut snapshot = Snapshot {
        file: file.into(),
        harness: Harness::Antigravity,
        profiles: shared.profiles.iter().map(|p| p.to_string()).collect(),
        bytes,
        device,
        inode,
        deferred_bytes: 0,
        skipped_lines: 0,
        unreadable: Default::default(),
        lines: 0,
    };
    let location_file: Text = file.into();
    let mut created: Option<Millis> = None;
    // The one model every recorded request so far ran, or None once two differ.
    let mut only: Option<Option<String>> = None;
    let mut line = Vec::new();
    loop {
        let line_number = snapshot.lines + 1;
        let read = crate::reader::read_line(&mut reader, &mut line, crate::reader::MAX_LINE)
            .map_err(|_| error("cannot read Antigravity transcript", file, line_number))?;
        if read.bytes == 0 {
            break;
        }
        if !read.oversized && line.iter().all(u8::is_ascii_whitespace) {
            snapshot.lines = line_number;
            continue;
        }
        // A line past the cap reads as one that doesn't parse.
        let parsed = match read.oversized {
            true => None,
            false => serde_json::from_slice::<Step>(&line).ok(),
        };
        let step = match parsed {
            Some(step) => step,
            // A last line without its newline that doesn't parse is still being written: it
            // is left for a later read, and leaves the conversation's export incomplete. A
            // copied transcript's complete last record may lack the newline, so it parses.
            None if !read.finished => {
                snapshot.deferred_bytes = read.bytes;
                break;
            }
            // A finished line that doesn't parse, such as a fragment a crash left that the
            // next write continued, is skipped as the transcript reader skips one, leaving
            // the conversation's export incomplete. It may have held a request on another
            // model, so it too ends the proof that one model filled the cache.
            None => {
                snapshot.lines = line_number;
                snapshot.skipped_lines += 1;
                only = Some(None);
                continue;
            }
        };
        snapshot.lines = line_number;
        let invalid = |_| error("invalid Antigravity token count", file, line_number);
        let time = step.created_at.as_deref().and_then(parse_instant);
        if let Some(time) = time {
            created = Some(created.map_or(time, |c| c.min(time)));
        }
        for call in step.tool_calls.iter().flatten() {
            // A name the model wrote that is no identifier names no feature.
            let Some(tool) = call.name.as_ref().and_then(label) else {
                continue;
            };
            let read = call
                .args
                .as_ref()
                .filter(|_| tool == READ_FILE)
                .and_then(|a| a.path.as_ref()?.as_str())
                // Antigravity records each argument as JSON text, such as `"\"/a/SKILL.md\""`.
                .map(|p| serde_json::from_str::<String>(p).unwrap_or_else(|_| p.into()))
                // Only a Markdown file can be a skill or rule file.
                .filter(|p| p.ends_with(".md"));
            history.calls.push(Call {
                time: time.or(created).unwrap_or(0),
                tool,
                read,
            });
        }
        let input = count(step.input_tokens.as_ref()).map_err(invalid)?;
        let read = count(step.cache_read_tokens.as_ref()).map_err(invalid)?;
        let output = count(step.output_tokens.as_ref()).map_err(invalid)?;
        if input.is_none() && read.is_none() && output.is_none() {
            continue;
        }
        let recorded = step
            .model
            .as_deref()
            .and_then(|m| label(&Value::from(m)))
            .map(|m| split_model(&m));
        let mut meta = shared.clone();
        let model = match recorded {
            Some((model, effort)) => {
                only = match only {
                    None => Some(Some(model.clone())),
                    Some(Some(previous)) if previous == model => Some(Some(previous)),
                    Some(_) => Some(None),
                };
                meta.effort = effort.map(Text::from);
                Some(model)
            }
            // Gemini caches per model, so a read of this conversation's cache came from the
            // model every earlier request ran. A partner model's first request already reads
            // a cache other conversations filled, so its reads prove no model.
            None => match (&only, read) {
                (Some(Some(model)), Some(read))
                    if read > 0 && catalog_entry(model).0 == PROVIDER =>
                {
                    meta.issues.push(CACHED_MODEL.into());
                    Some(model.clone())
                }
                // A request on an unknown model could have filled the cache a later one reads.
                _ => {
                    only = Some(None);
                    None
                }
            },
        };
        let claude = model.as_deref().is_some_and(claude);
        let priced = model.as_deref().map(|m| {
            let (provider, id) = catalog_entry(m);
            meta.provider = Some(provider.into());
            Text::from(id)
        });
        meta.model = model.map(Text::from);
        let compaction = step.kind.as_deref() == Some("CHECKPOINT");
        if compaction {
            meta.source = Some("compaction".into());
        }
        let step_index = step.step_index.unwrap_or(line_number - 1);
        let time = time.or(created).unwrap_or(0);
        meta.version = version_at(runs, time);
        let id = request_id(&shared.session, step_index);
        let location = Location {
            file: location_file.clone(),
            line: line_number,
        };
        let usage = usage(input, read, output, claude);
        // A checkpoint is the summary pass and the boundary the next request resumes after.
        if compaction {
            history.events.push(StructuralEvent {
                id: digest(&format!("antigravity:compaction:{id}")),
                origins: Few::One(Origin {
                    session: shared.session.clone(),
                    location: location.clone(),
                }),
                time,
                kind: EventKind::Compaction,
                location: location.clone(),
                request: Some(id.clone()),
                tool_id: None,
                settings: Default::default(),
                idle_attribution: IdleAttribution::Unknown,
                shell: None,
                file: None,
                bytes: None,
                meta: Arc::new(EventMeta {
                    harness: Harness::Antigravity,
                    session: shared.session.clone(),
                    profiles: shared.profiles.clone(),
                    model: priced.clone(),
                    version: meta.version.clone(),
                    client: None,
                    cwd: shared.cwd.clone(),
                    trigger: None,
                    pre_tokens: usage.input,
                    post_tokens: None,
                    tool: None,
                    usable_window: None,
                    pricing: None,
                    t3: None,
                    thread: None,
                }),
            });
        }
        requests.push(Request {
            evidence: RequestEvidence::Measured,
            id,
            time,
            end_time: time,
            reference: None,
            turn: None,
            parts: vec![BillingPart {
                kind: if compaction {
                    PartKind::Compaction
                } else {
                    PartKind::Message
                },
                model: priced,
                usage,
                tier: Some("standard".into()),
                speed: None,
                geo: None,
            }],
            locations: Few::One(location),
            t3: None,
            meta: Arc::new(meta),
        });
    }
    Ok((created, snapshot))
}

/// When Antigravity loads a rule file, by the `trigger` in its frontmatter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    /// `always_on`, as every `GEMINI.md` and `AGENTS.md` is: in every turn of each
    /// conversation it applies to.
    AlwaysOn,
    /// `model_decision`: the model reads it when it judges it relevant.
    ModelDecision,
    /// `glob`: when the conversation touches a file its globs match.
    Glob,
    /// `manual`: when the user mentions it.
    Manual,
}

impl Trigger {
    /// The trigger a frontmatter value names; none for any other, which Antigravity never loads.
    fn named(value: &str) -> Option<Self> {
        match value {
            "always_on" => Some(Self::AlwaysOn),
            "model_decision" => Some(Self::ModelDecision),
            "glob" => Some(Self::Glob),
            "manual" => Some(Self::Manual),
            _ => None,
        }
    }
}

/// One MCP server, skill or rule file an Antigravity profile offers, with the uses its
/// transcripts record over the window. What it cost is unmeasured: no transcript records the
/// prompt that carried it.
#[derive(Clone, Debug, PartialEq)]
pub struct Feature {
    /// [`ContextKind::McpServer`], [`ContextKind::Skill`] or [`ContextKind::Instructions`].
    pub kind: ContextKind,
    /// The server's or skill's name, or the rule file's path.
    pub name: String,
    pub profiles: Vec<String>,
    /// What adds it: the settings that declare a server; a skill's `SKILL.md` files, or the
    /// manifest that lists one; and the plugin manifest or the manifest that adds a rule file.
    /// Empty for a server only the client that started Antigravity supplies, such as T3
    /// Code's, and for a rule file found where Antigravity looks for one.
    pub sources: Vec<String>,
    /// Calls to a server's tools, reads of a skill's `SKILL.md` or of a `model_decision` rule
    /// file, or the window's conversations an `always_on` rule file applies to now. Zero for a
    /// `glob` or `manual` rule file, whose loads no transcript records.
    pub uses: u64,
    pub last_used: Option<Millis>,
    /// A rule file's trigger; `manual` for a skill only the user's `/name` loads, as
    /// `disable-model-invocation: true` makes one; none for a server or another skill.
    pub trigger: Option<Trigger>,
    /// A server's tools that Antigravity sends in every prompt rather than loading on use.
    pub eager: Vec<String>,
    /// A rule file's size on disk, before any `@[label](path)` include is expanded; none for
    /// a server or skill.
    pub bytes: Option<u64>,
    /// A skill known only from transcripts' reads of its `SKILL.md`, as in a workspace that
    /// no longer exists, so whether Antigravity listed it for the model is unverified.
    pub read_only: bool,
}

/// Where an Antigravity root's features are read from, and for whom.
#[derive(Clone, Copy)]
pub(crate) struct Inventory<'a> {
    /// The root, as its profiles read it.
    pub root: &'a str,
    /// Each Gemini directory the root was selected under: the parent of each path that names it,
    /// before any symlink is resolved.
    pub homes: &'a [String],
    /// The user's home directory, which holds `~/.agents/skills` and which a manifest's `~/`
    /// names.
    pub user_home: &'a str,
    pub profiles: &'a [String],
    /// Count only uses from here on.
    pub since: Option<Millis>,
    /// `--defaults`, which reads no `config.json`.
    pub defaults: bool,
}

/// The rule files Antigravity loads from a directory, always on and without frontmatter.
const RULES: [&str; 2] = ["GEMINI.md", "AGENTS.md"];

/// The customization directories Antigravity reads in each directory from a workspace up to
/// its repository's root.
const DOT_DIRS: [&str; 4] = [".agents", ".agent", "_agents", "_agent"];

/// Where a plugin's manifest may sit in its directory, in the order Antigravity looks.
const PLUGIN_MANIFESTS: [&str; 3] = [
    "plugin.json",
    ".antigravity-plugin/plugin.json",
    ".gemini-plugin/plugin.json",
];

/// How an Agent Plugins manifest's `$schema` starts. Such a plugin declares its servers in
/// `mcp.json`, and the fields Agent Plugins can't express in its Antigravity namespace's
/// `mcp_config.json`.
const AGENT_PLUGINS: &str = "https://agent-plugins.org/schemas/";

/// Antigravity's namespace in an Agent Plugins plugin.
const NAMESPACE: &str = "com.google.antigravity";

/// The most of a Markdown file read for its frontmatter; Antigravity caps a rule file at 24 KB.
const FRONTMATTER_BYTES: u64 = 64 * 1024;

/// The object a JSON config file holds; empty when the file is missing or blank, as
/// Antigravity leaves `mcp_config.json` until a server is added. Comments, trailing commas
/// and a byte order mark are accepted, as Antigravity accepts them.
fn config(file: &str) -> Result<Map<String, Value>, ScanError> {
    let text = match crate::safe::read_regular_capped(file, crate::safe::MAX_CONFIG_BYTES) {
        Ok(bytes) => String::from_utf8(bytes)
            .map_err(|_| error("cannot read Antigravity config", file, 0))?,
        Err(e) if absent(e.kind()) => return Ok(Map::new()),
        Err(_) => return Err(error("cannot read Antigravity config", file, 0)),
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    match crate::opencode::parse_config(text) {
        Some(Value::Object(map)) => Ok(map),
        _ => Err(error("invalid Antigravity config", file, 0)),
    }
}

/// The names of the entries in `dir` that are directories, or else files, in order; none
/// when it is missing.
fn entries(dir: &str, directories: bool) -> Result<Vec<String>, ScanError> {
    let listed = match std::fs::read_dir(dir) {
        Ok(listed) => listed,
        Err(e) if absent(e.kind()) => return Ok(vec![]),
        Err(_) => return Err(error("cannot list Antigravity directory", dir, 0)),
    };
    let mut names = vec![];
    for entry in listed {
        let entry = entry.map_err(|_| error("cannot list Antigravity directory", dir, 0))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        // Followed through a symlink, as Antigravity follows it.
        match std::fs::metadata(entry.path()) {
            Ok(info) if info.is_dir() == directories => names.push(name),
            Ok(_) => {}
            Err(e) if absent(e.kind()) => {}
            Err(_) => {
                return Err(error(
                    "cannot inspect Antigravity file",
                    &join(&[dir, &name]),
                    0,
                ));
            }
        }
    }
    names.sort();
    Ok(names)
}

/// The size of the file at `path`, following a symlink as Antigravity does; none once it is
/// gone.
fn size(path: &str) -> Result<Option<u64>, ScanError> {
    match std::fs::metadata(path) {
        Ok(info) => Ok(Some(info.len())),
        Err(e) if absent(e.kind()) => Ok(None),
        Err(_) => Err(error("cannot inspect Antigravity file", path, 0)),
    }
}

/// Whether `path` is a file.
fn is_file(path: &str) -> Result<bool, ScanError> {
    match std::fs::metadata(path) {
        Ok(info) => Ok(info.is_file()),
        Err(e) if absent(e.kind()) => Ok(false),
        Err(_) => Err(error("cannot inspect Antigravity file", path, 0)),
    }
}

/// A path's last component, ignoring any trailing separator.
fn base(path: &str) -> &str {
    let path = path.trim_end_matches(['/', '\\']);
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// The value top-level `key` has in a Markdown file's leading `---` frontmatter, as a YAML
/// scalar without its comment; none unless the frontmatter closes. Reading stops at the
/// frontmatter's end, so no body is read.
fn frontmatter(file: &str, key: &str) -> Result<Option<String>, ScanError> {
    let handle = match crate::safe::open_regular(file) {
        Ok(handle) => handle,
        Err(e) if absent(e.kind()) => return Ok(None),
        Err(_) => return Err(error("cannot read Antigravity file", file, 0)),
    };
    let mut reader = std::io::BufReader::new(handle.take(FRONTMATTER_BYTES));
    let mut line = Vec::new();
    let mut first = true;
    let mut found = None;
    loop {
        line.clear();
        let read = reader
            .read_until(b'\n', &mut line)
            .map_err(|_| error("cannot read Antigravity file", file, 0))?;
        if read == 0 {
            return Ok(None);
        }
        let text = String::from_utf8_lossy(&line);
        let text = text.trim_start_matches('\u{feff}').trim_end();
        if std::mem::take(&mut first) {
            if text != "---" {
                return Ok(None);
            }
            continue;
        }
        if text == "---" {
            return Ok(found);
        }
        // An indented line belongs to another field's value.
        if found.is_none()
            && !text.starts_with(char::is_whitespace)
            && let Some((name, value)) = text.split_once(':')
            && name.trim_end() == key
        {
            found = Some(crate::subagents::scalar(value).to_string());
        }
    }
}

/// A kind of customization Antigravity finds in a folder of its name or lists in a manifest.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Skill,
    Rule,
    Agent,
    Plugin,
}

impl Kind {
    /// The folder that holds this kind in a customization root.
    fn folder(self) -> &'static str {
        match self {
            Self::Skill => "skills",
            Self::Rule => "rules",
            Self::Agent => "agents",
            Self::Plugin => "plugins",
        }
    }

    /// The manifest that lists this kind beside that folder.
    fn manifest(self) -> &'static str {
        match self {
            Self::Skill => "skills.json",
            Self::Rule => "rules.json",
            Self::Agent => "agents.json",
            Self::Plugin => "plugins.json",
        }
    }
}

/// One customization found, by the file or directory that is it.
#[derive(Debug, PartialEq)]
enum Item {
    /// A skill, by the name Antigravity gives it, its `SKILL.md`, and whether the model is
    /// offered it rather than only the user's `/name`.
    Skill {
        name: String,
        file: String,
        listed: bool,
    },
    /// A rule file Antigravity loads, and when.
    Rule { file: String, trigger: Trigger },
    /// A custom agent, by its frontmatter's name, and its file.
    Agent { name: String, file: String },
    /// A plugin's directory.
    Plugin { dir: String },
}

impl Item {
    /// The directory or file the item is, which a manifest's `include_only` and `exclude` name.
    fn path(&self) -> &str {
        match self {
            Self::Skill { file, .. } => crate::discovery::dirname(file),
            Self::Rule { file, .. } | Self::Agent { file, .. } => file,
            Self::Plugin { dir } => dir,
        }
    }

    /// The file Antigravity reads for the item: a skill's `SKILL.md`, a rule or agent file,
    /// or a plugin's directory, whose manifest its plugin's reading checks.
    fn file(&self) -> &str {
        match self {
            Self::Skill { file, .. } | Self::Rule { file, .. } | Self::Agent { file, .. } => file,
            Self::Plugin { dir } => dir,
        }
    }
}

/// The plugin manifest in `dir`, if it is a plugin.
fn plugin_manifest(dir: &str) -> Result<Option<String>, ScanError> {
    for name in PLUGIN_MANIFESTS {
        let file = join(&[dir, name]);
        if is_file(&file)? {
            return Ok(Some(file));
        }
    }
    Ok(None)
}

/// The item of `kind` that `path` is, if any: a skill's directory, a rule file with a valid
/// trigger, an agent's file, or a plugin's directory.
fn item(kind: Kind, path: &str, place: &Place<'_>) -> Result<Option<Item>, ScanError> {
    Ok(match kind {
        Kind::Skill => {
            let file = join(&[path, "SKILL.md"]);
            // A workspace's skill outside its bound is not read.
            match is_file(&file)? && place.allows(&file) {
                true => Some(Item::Skill {
                    name: skill_name(&file)?.unwrap_or_else(|| base(path).into()),
                    listed: offered(&file)?,
                    file,
                }),
                false => None,
            }
        }
        Kind::Rule if path.ends_with(".md") && is_file(path)? => {
            let trigger = match RULES.contains(&base(path)) {
                true => Some(Trigger::AlwaysOn),
                false => frontmatter(path, "trigger")?
                    .as_deref()
                    .and_then(Trigger::named),
            };
            trigger.map(|trigger| Item::Rule {
                file: path.into(),
                trigger,
            })
        }
        Kind::Rule => None,
        Kind::Agent => {
            // An agent is a Markdown file, or a directory holding its `AGENT.md`.
            let mut file = None;
            if path.ends_with(".md") && is_file(path)? {
                file = Some(path.to_string());
            } else {
                for name in ["AGENT.md", "agent.md"] {
                    let inner = join(&[path, name]);
                    if is_file(&inner)? {
                        file = Some(inner);
                        break;
                    }
                }
            }
            match file {
                // A workspace's agent file outside its bound is not read.
                Some(file) if !place.allows(&file) => None,
                // Antigravity skips an agent whose frontmatter names none.
                Some(file) => frontmatter(&file, "name")?
                    .and_then(|n| label(&Value::from(n)))
                    .map(|name| Item::Agent { name, file }),
                None => None,
            }
        }
        Kind::Plugin => plugin_manifest(path)?.map(|_| Item::Plugin { dir: path.into() }),
    })
}

/// One `entries` or `inherits` element of a `skills.json`, `rules.json`, `agents.json` or
/// `plugins.json`.
#[derive(Default, Deserialize)]
struct Entry {
    path: String,
    /// The only items to load, by their paths under `path`, which may name nested ones.
    #[serde(default)]
    include_only: Option<Vec<String>>,
    /// Items to skip, by name.
    #[serde(default)]
    exclude: Vec<String>,
}

impl Entry {
    /// Whether this entry's filters keep the item at `path`.
    fn keeps(&self, path: &str) -> bool {
        let name = base(path);
        !self.exclude.iter().any(|x| x == name)
            && self
                .include_only
                .as_ref()
                .filter(|only| !only.is_empty())
                .is_none_or(|only| only.iter().any(|o| base(o) == name))
    }
}

/// A customization manifest: directories to scan, and other manifests to take entries from.
#[derive(Deserialize)]
struct Manifest {
    #[serde(default)]
    entries: Vec<Entry>,
    #[serde(default)]
    inherits: Vec<Entry>,
}

/// Where a manifest's paths resolve, and where a workspace's may lead.
#[derive(Clone, Copy)]
struct Place<'a> {
    /// The directory a relative path resolves against.
    base: &'a str,
    /// Where a relative path resolves when nothing exists under `base`: a workspace's root.
    fallback: Option<&'a str>,
    /// The resolved directory a workspace's items must stay inside, through any symlink.
    bound: Option<&'a str>,
    user_home: &'a str,
}

impl Place<'_> {
    /// The path an entry's `path` names.
    fn resolve(&self, raw: &str) -> String {
        if let Some(rest) = raw.strip_prefix("~/") {
            return join(&[self.user_home, rest]);
        }
        if crate::safe::is_absolute(raw) {
            return raw.into();
        }
        let here = join(&[self.base, raw]);
        match self.fallback {
            Some(root) if std::fs::symlink_metadata(&here).is_err() => join(&[root, raw]),
            _ => here,
        }
    }

    /// Whether Antigravity loads `path` from here: anywhere, or for a workspace, only inside
    /// its bound once every symlink resolves.
    fn allows(&self, path: &str) -> bool {
        self.bound.is_none_or(|bound| {
            crate::discovery::realpath(path)
                .is_ok_and(|real| std::path::Path::new(&real).starts_with(bound))
        })
    }
}

/// The items of `kind` in `dir`: the one it is, else those directly inside it, or only the
/// nested ones `entry` names, that `entry` keeps and `place` allows.
fn items(kind: Kind, dir: &str, entry: &Entry, place: &Place<'_>) -> Result<Vec<Item>, ScanError> {
    if !place.allows(dir) {
        return Ok(vec![]);
    }
    if let Some(one) = item(kind, dir, place)? {
        let kept = entry.keeps(dir) && place.allows(one.file());
        return Ok(if kept { vec![one] } else { vec![] });
    }
    let names = match entry.include_only.as_ref().filter(|o| !o.is_empty()) {
        Some(only) => only.clone(),
        None => {
            let mut names = entries(dir, true)?;
            names.extend(entries(dir, false)?);
            names
        }
    };
    let mut found = vec![];
    for name in names {
        let path = join(&[dir, &name]);
        if entry.keeps(&path)
            && place.allows(&path)
            && let Some(item) = item(kind, &path, place)?
            && place.allows(item.file())
        {
            found.push(item);
        }
    }
    Ok(found)
}

/// The items of `kind` the manifest `file` lists, and those of the manifests it inherits,
/// each read once and resolving its own relative paths. A workspace's manifest that leaves
/// its bound or does not parse lists nothing, as Antigravity ignores it.
fn listed(
    kind: Kind,
    file: &str,
    place: &Place<'_>,
    seen: &mut HashSet<String>,
) -> Result<Vec<Item>, ScanError> {
    let real = crate::discovery::realpath(file).unwrap_or_else(|_| file.into());
    if !seen.insert(real) || !place.allows(file) {
        return Ok(vec![]);
    }
    let lenient = place.bound.is_some();
    let map = match config(file) {
        Ok(map) => map,
        Err(_) if lenient => return Ok(vec![]),
        Err(e) => return Err(e),
    };
    if map.is_empty() {
        return Ok(vec![]);
    }
    let manifest: Manifest = match serde_json::from_value(Value::Object(map)) {
        Ok(manifest) => manifest,
        Err(_) if lenient => return Ok(vec![]),
        Err(_) => return Err(error("invalid Antigravity config", file, 0)),
    };
    let mut found = vec![];
    for parent in &manifest.inherits {
        let path = place.resolve(&parent.path);
        let inherited = Place {
            base: crate::discovery::dirname(&path),
            ..*place
        };
        for item in listed(kind, &path, &inherited, seen)? {
            if parent.keeps(item.path()) {
                found.push(item);
            }
        }
    }
    for entry in &manifest.entries {
        found.extend(items(kind, &place.resolve(&entry.path), entry, place)?);
    }
    Ok(found)
}

/// An MCP server found, by the settings that declare it and its eager tools.
#[derive(Default)]
struct Server {
    sources: IndexSet<String>,
    eager: IndexSet<String>,
}

/// A skill found, by its `SKILL.md` files and what adds each.
#[derive(Default)]
struct Skill {
    files: IndexSet<String>,
    sources: IndexSet<String>,
    /// Whether any of its files is offered to the model, not only to the user's `/name`.
    listed: bool,
    /// Known only from transcripts' reads of its `SKILL.md`, not found where Antigravity looks.
    read_only: bool,
}

/// A rule file found, by when it loads and what adds it.
struct Rule {
    trigger: Trigger,
    sources: IndexSet<String>,
}

/// Every server, skill, rule file and custom agent an Antigravity root offers.
#[derive(Default)]
struct Found {
    servers: IndexMap<String, Server>,
    skills: IndexMap<String, Skill>,
    /// Each rule file by the path it was first found at.
    rules: IndexMap<String, Rule>,
    /// Each custom agent's files, by name, for the model settings to name each one's model:
    /// those every conversation finds, and those each workspace adds, by its directory.
    agents: IndexMap<String, IndexSet<String>>,
    workspace_agents: IndexMap<String, IndexMap<String, IndexSet<String>>>,
    /// The rule files every conversation loads.
    global: Vec<String>,
    /// The rule files each workspace loads, by its directory.
    workspaces: HashMap<String, Vec<String>>,
    /// The servers a setting turns off, which a tool cache must not bring back.
    disabled: HashSet<String>,
}

/// A plugin's rule files, and its agents by name and file.
type Bundle = (Vec<String>, Vec<(String, String)>);

/// What finds an Antigravity root's features.
struct Finder<'a> {
    user_home: &'a str,
    /// `--defaults`, which reads every server as on.
    defaults: bool,
    /// The resolved root a workspace being read must stay inside; none for the Gemini directory.
    bound: Option<String>,
    /// Each plugin's choice in `config.json`, by its directory's name.
    choices: Map<String, Value>,
    found: Found,
    /// Each rule file's key by its resolved path, so one reached twice is one rule.
    real: HashMap<String, String>,
    /// The rule files and agents each plugin bundles, by the bound it was read in and its
    /// resolved directory, once it was read.
    plugins: HashMap<(Option<String>, String), Bundle>,
    /// The agents the plugin being read adds, by name and file, to replay where another
    /// workspace reaches it.
    bundled: Option<Vec<(String, String)>>,
    /// The workspace being read, whose conversations alone find the agents it adds.
    workspace: Option<String>,
}

impl Finder<'_> {
    /// A config file's object, as [`config`] reads it; a workspace's that does not parse
    /// declares nothing, as Antigravity ignores it, rather than failing the scan.
    fn config(&self, file: &str) -> Result<Map<String, Value>, ScanError> {
        match config(file) {
            Err(_) if self.bound.is_some() => Ok(Map::new()),
            read => read,
        }
    }

    /// Record `item`, added by `source` when not its own file, and the rule file it is into
    /// `scope`. A plugin's own components are recorded with it.
    fn add(
        &mut self,
        item: Item,
        source: Option<&str>,
        scope: &mut Vec<String>,
    ) -> Result<(), ScanError> {
        match item {
            Item::Skill { name, file, listed } => {
                let skill = self.found.skills.entry(name).or_default();
                skill
                    .sources
                    .insert(source.map_or_else(|| file.clone(), String::from));
                skill.files.insert(file);
                skill.listed |= listed;
            }
            Item::Rule { file, trigger } => {
                let real = crate::discovery::realpath(&file).unwrap_or_else(|_| file.clone());
                let key = self.real.entry(real).or_insert(file).clone();
                let rule = self.found.rules.entry(key.clone()).or_insert(Rule {
                    trigger,
                    sources: IndexSet::default(),
                });
                rule.sources.extend(source.map(String::from));
                scope.push(key);
            }
            Item::Agent { name, file } => {
                if let Some(bundled) = &mut self.bundled {
                    bundled.push((name.clone(), file.clone()));
                }
                let agents = match &self.workspace {
                    Some(cwd) => self.found.workspace_agents.entry(cwd.clone()).or_default(),
                    None => &mut self.found.agents,
                };
                agents.entry(name).or_default().insert(file);
            }
            Item::Plugin { dir } => self.plugin(&dir, scope)?,
        }
        Ok(())
    }

    /// Record the items of `kind` in a customization root `dir`'s folder for it and in its
    /// manifest, the latter resolved at `place`. A folder's rule files are added by `owner`
    /// when a plugin bundles them, and a plugin's folders stay inside `place`'s bound too.
    fn root(
        &mut self,
        dir: &str,
        place: &Place<'_>,
        owner: Option<&str>,
        scope: &mut Vec<String>,
    ) -> Result<(), ScanError> {
        let folders = match owner {
            Some(_) => *place,
            None => Place {
                bound: None,
                ..*place
            },
        };
        for kind in [Kind::Skill, Kind::Rule, Kind::Agent, Kind::Plugin] {
            // A plugin's plugins are not read.
            if kind == Kind::Plugin && owner.is_some() {
                continue;
            }
            let folder = join(&[dir, kind.folder()]);
            for item in items(kind, &folder, &Entry::default(), &folders)? {
                let source = (kind == Kind::Rule).then_some(owner).flatten();
                self.add(item, source, scope)?;
            }
            let manifest = join(&[dir, kind.manifest()]);
            for item in listed(kind, &manifest, place, &mut HashSet::default())? {
                self.add(item, Some(&manifest), scope)?;
            }
        }
        Ok(())
    }

    /// Record the servers an `mcp_config.json` or `mcp.json` declares, each with the setting
    /// that declares it, unless it is `disabled`, and the tools it loads eagerly. `extra`
    /// adds fields to the servers `file` declares, as an Agent Plugins plugin's namespace
    /// does. A file outside `place`'s bound is not read.
    fn servers(
        &mut self,
        file: &str,
        extra: Option<&str>,
        place: &Place<'_>,
    ) -> Result<(), ScanError> {
        if !place.allows(file) {
            return Ok(());
        }
        let Some(Value::Object(servers)) = self.config(file)?.remove("mcpServers") else {
            return Ok(());
        };
        let mut more = match extra.filter(|extra| place.allows(extra)) {
            Some(extra) => match self.config(extra)?.remove("mcpServers") {
                Some(Value::Object(more)) => more,
                _ => Map::new(),
            },
            None => Map::new(),
        };
        for (name, server) in servers {
            let mut server = match server {
                Value::Object(server) => server,
                _ => Map::new(),
            };
            if let Some(Value::Object(fields)) = more.remove(&name) {
                server.extend(fields);
            }
            // `--defaults` reads a server the user turned off as on.
            if !self.defaults && server.get("disabled").and_then(Value::as_bool) == Some(true) {
                self.found.disabled.insert(name);
                continue;
            }
            let found = self.found.servers.entry(name.clone()).or_default();
            found.sources.insert(format!("{file}:mcpServers.{name}"));
            found.eager.extend(eager(&server));
        }
        Ok(())
    }

    /// Record an enabled plugin's servers, skills, rule files and agents; its rule files go
    /// into `scope`. A plugin is on unless `config.json` turns it off or, with no entry there,
    /// its manifest ships it `disabled`. A workspace's plugin whose manifest leaves its bound
    /// or doesn't parse is skipped, as Antigravity skips it.
    fn plugin(&mut self, dir: &str, scope: &mut Vec<String>) -> Result<(), ScanError> {
        let chosen = self
            .choices
            .get(base(dir))
            .and_then(|c| c.get("enabled"))
            .and_then(Value::as_bool);
        // A plugin turned off is not read, so its manifest can't fail the scan.
        if chosen == Some(false) {
            return Ok(());
        }
        let bound = self.bound.clone();
        let place = Place {
            base: dir,
            fallback: None,
            bound: bound.as_deref(),
            user_home: self.user_home,
        };
        let file = match plugin_manifest(dir)? {
            Some(file) if place.allows(&file) => file,
            _ => return Ok(()),
        };
        let manifest = match config(&file) {
            Ok(manifest) => manifest,
            Err(_) if place.bound.is_some() => return Ok(()),
            Err(e) => return Err(e),
        };
        let on = chosen
            .unwrap_or_else(|| manifest.get("disabled").and_then(Value::as_bool) != Some(true));
        if !on {
            return Ok(());
        }
        // Read once per bound: another workspace may reach the same plugin but not its files.
        let real = crate::discovery::realpath(dir).unwrap_or_else(|_| dir.into());
        let key = (bound.clone(), real);
        if let Some((rules, agents)) = self.plugins.get(&key).cloned() {
            scope.extend(rules);
            for (name, file) in agents {
                self.add(Item::Agent { name, file }, None, scope)?;
            }
            return Ok(());
        }
        let mut rules = vec![];
        let spec = manifest
            .get("$schema")
            .and_then(Value::as_str)
            .is_some_and(|s| s.starts_with(AGENT_PLUGINS));
        match spec {
            true => self.servers(
                &join(&[dir, "mcp.json"]),
                Some(&join(&[dir, NAMESPACE, "mcp_config.json"])),
                &place,
            )?,
            false => self.servers(&join(&[dir, "mcp_config.json"]), None, &place)?,
        }
        self.bundled = Some(vec![]);
        let read = self.root(dir, &place, Some(&file), &mut rules);
        let agents = self.bundled.take().unwrap_or_default();
        read?;
        self.plugins.insert(key, (rules.clone(), agents));
        scope.extend(rules);
        Ok(())
    }

    /// Record what the Gemini directory offers every conversation, and the root's built-in skills and
    /// plugins.
    fn global(&mut self, home: &str, root: &str) -> Result<(), ScanError> {
        let config_dir = join(&[home, "config"]);
        let place = Place {
            base: &config_dir,
            fallback: None,
            bound: None,
            user_home: self.user_home,
        };
        self.servers(&join(&[&config_dir, "mcp_config.json"]), None, &place)?;
        let mut scope = vec![];
        for dir in [home, &config_dir] {
            for name in RULES {
                let file = join(&[dir, name]);
                if is_file(&file)? {
                    let item = Item::Rule {
                        file,
                        trigger: Trigger::AlwaysOn,
                    };
                    self.add(item, None, &mut scope)?;
                }
            }
        }
        self.root(&config_dir, &place, None, &mut scope)?;
        let builtin = join(&[root, "builtin"]);
        for kind in [Kind::Skill, Kind::Plugin] {
            for item in items(
                kind,
                &join(&[&builtin, kind.folder()]),
                &Entry::default(),
                &place,
            )? {
                self.add(item, None, &mut scope)?;
            }
        }
        for item in items(
            Kind::Skill,
            &join(&[home, CLI, "skills"]),
            &Entry::default(),
            &place,
        )? {
            self.add(item, None, &mut scope)?;
        }
        self.found.global.extend(scope);
        Ok(())
    }

    /// Record what a workspace offers its conversations: the rule files and customization
    /// roots in each directory from it up to its repository's root. A manifest there loads
    /// nothing from outside that root.
    fn workspace(&mut self, cwd: &str) -> Result<(), ScanError> {
        let dirs = crate::discovery::project_directories(cwd, &[".git".into()])?;
        let top = dirs.last().map_or(cwd, String::as_str);
        let bound = crate::discovery::realpath(top).ok();
        let mut scope = vec![];
        self.bound = bound.clone();
        self.workspace = Some(cwd.into());
        for dir in &dirs {
            for name in RULES {
                let file = join(&[dir, name]);
                if is_file(&file)? {
                    let item = Item::Rule {
                        file,
                        trigger: Trigger::AlwaysOn,
                    };
                    self.add(item, None, &mut scope)?;
                }
            }
            // With no bound to check against, a workspace's manifests load nothing.
            let Some(bound) = bound.as_deref() else {
                continue;
            };
            let place = Place {
                base: dir,
                fallback: Some(top),
                bound: Some(bound),
                user_home: self.user_home,
            };
            for dot in DOT_DIRS {
                let custom = join(&[dir, dot]);
                if crate::discovery::existing_directory(&custom)? {
                    self.root(&custom, &place, None, &mut scope)?;
                }
            }
        }
        self.bound = None;
        self.workspace = None;
        self.found.workspaces.insert(cwd.into(), scope);
        Ok(())
    }
}

/// A server's tools that its `tools.<tool>.eager` sends in every prompt, among its
/// `enabledTools` when it lists them.
fn eager(server: &Map<String, Value>) -> Vec<String> {
    let enabled: Option<Vec<&str>> = server
        .get("enabledTools")
        .and_then(Value::as_array)
        .map(|tools| tools.iter().filter_map(Value::as_str).collect());
    let Some(Value::Object(tools)) = server.get("tools") else {
        return vec![];
    };
    tools
        .iter()
        .filter(|(_, config)| config.get("eager").and_then(Value::as_bool) == Some(true))
        .map(|(tool, _)| tool)
        .filter(|tool| enabled.as_ref().is_none_or(|e| e.contains(&tool.as_str())))
        .cloned()
        .collect()
}

/// The name a skill's frontmatter gives it, which Antigravity lists it by; none when the
/// frontmatter names none, so the skill takes its directory's name.
fn skill_name(file: &str) -> Result<Option<String>, ScanError> {
    Ok(frontmatter(file, "name")?.and_then(|n| label(&Value::from(n))))
}

/// Whether Antigravity offers the model the skill whose `SKILL.md` is `file`: unless its
/// frontmatter's `disable-model-invocation` leaves only the user's `/name` to load it.
fn offered(file: &str) -> Result<bool, ScanError> {
    Ok(frontmatter(file, "disable-model-invocation")?
        .is_none_or(|v| !v.eq_ignore_ascii_case("true")))
}

/// The skill a `SKILL.md` in a project's `.agents/skills`, or another customization root's,
/// is, and whether the model is offered it: by its frontmatter, or by its directory's name
/// and as offered, since the model read it, when the file can't be read, as in a workspace
/// that no longer exists.
fn project_skill(path: &str) -> Option<(String, bool)> {
    let mut parts = path.rsplit(['/', '\\']);
    let (file, name, skills, agents) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    if file != "SKILL.md" || skills != "skills" || !DOT_DIRS.contains(&agents) || name.is_empty() {
        return None;
    }
    // A transcript names the path, so one that can't be read is a gone file, not an error.
    Some((
        skill_name(path)
            .ok()
            .flatten()
            .unwrap_or_else(|| name.into()),
        offered(path).unwrap_or(true),
    ))
}

/// The server of `servers` whose tool `tool` is: Antigravity names one `mcp_<server>_<tool>`.
/// A name two servers could own goes to the one that cached such a tool, else to neither.
fn server_of<'a>(
    tool: &str,
    servers: &[&'a str],
    cached: &HashMap<String, HashSet<String>>,
) -> Option<&'a str> {
    let rest = tool.strip_prefix("mcp_")?;
    let owners: Vec<(&str, &str)> = servers
        .iter()
        .filter_map(|&s| {
            let own = rest.strip_prefix(s)?.strip_prefix('_')?;
            (!own.is_empty()).then_some((s, own))
        })
        .collect();
    match owners.as_slice() {
        [(server, _)] => Some(server),
        _ => {
            let mut sure = owners
                .iter()
                .filter(|(s, own)| cached.get(*s).is_some_and(|t| t.contains(*own)));
            match (sure.next(), sure.next()) {
                (Some((server, _)), None) => Some(server),
                _ => None,
            }
        }
    }
}

/// Everything `at` offers: what each Gemini directory and the root offer every conversation, and
/// what each conversation's workspace offers its own.
fn find(at: &Inventory<'_>, history: &History) -> Result<Found, ScanError> {
    let mut finder = global(at)?;
    let mut workspaces: IndexSet<&str> = IndexSet::default();
    for (session, _) in &history.sessions {
        if let Some(cwd) = session.cwd.as_deref()
            && workspaces.insert(cwd)
            && crate::discovery::existing_directory(cwd)?
        {
            finder.workspace(cwd)?;
        }
    }
    Ok(finder.found)
}

/// The `SKILL.md` files Antigravity loads for the user skill `name` in every conversation of
/// `at`'s root: those its `GEMINI_HOME`s, their plugins and the root offer, else
/// `~/.agents/skills`'.
pub(crate) fn user_skill(at: &Inventory<'_>, name: &str) -> Result<Vec<String>, ScanError> {
    let found = global(at)?.found;
    Ok(found
        .skills
        .get(name)
        .map(|skill| skill.files.iter().cloned().collect())
        .unwrap_or_default())
}

/// What each of `at`'s `GEMINI_HOME`s and its root offer every conversation, with the user's
/// cross-tool skills.
fn global<'a>(at: &Inventory<'a>) -> Result<Finder<'a>, ScanError> {
    // Each home's plugin choices in its `config.json`, which holds credentials too; only
    // `plugins` is kept. `--defaults` reads none.
    let mut chosen: Vec<Map<String, Value>> = vec![];
    for home in at.homes {
        let choices = match at.defaults {
            true => None,
            false => config(&join(&[home, "config", "config.json"]))?.remove("plugins"),
        };
        chosen.push(match choices {
            Some(Value::Object(choices)) => choices,
            _ => Map::new(),
        });
    }
    let mut finder = Finder {
        user_home: at.user_home,
        defaults: at.defaults,
        bound: None,
        choices: Map::new(),
        found: Found::default(),
        real: HashMap::default(),
        plugins: HashMap::default(),
        workspace: None,
        bundled: None,
    };
    // Each home's plugins follow its own choices.
    for (home, choices) in at.homes.iter().zip(&chosen) {
        finder.choices = choices.clone();
        finder.global(home, at.root)?;
    }
    // A workspace's plugins follow the first home's choice for each.
    finder.choices = Map::new();
    for choices in &chosen {
        for (name, choice) in choices {
            finder
                .choices
                .entry(name.clone())
                .or_insert_with(|| choice.clone());
        }
    }
    // The user's cross-tool skills, unless the Gemini directory or the root, which is all that was
    // read so far, offers one by the name, wherever its manifest lists it from.
    let shared = join(&[at.user_home, ".agents", "skills"]);
    let place = Place {
        base: at.user_home,
        fallback: None,
        bound: None,
        user_home: at.user_home,
    };
    for item in items(Kind::Skill, &shared, &Entry::default(), &place)? {
        if let Item::Skill { name, .. } = &item
            && !finder.found.skills.contains_key(name)
        {
            finder.add(item, None, &mut vec![])?;
        }
    }
    Ok(finder)
}

/// Each MCP server, skill and rule file `at` names offers, with the uses `history` records
/// from its `since` on.
///
/// Servers are those the config's `mcp_config.json` and each enabled plugin's declare, and
/// those whose tools Antigravity cached under the root's `mcp/`, as the server T3 Code
/// supplies is. Skills, rule files and plugins are those in the Gemini directory and its `config`,
/// the root's built-in ones, `~/.agents/skills`, each enabled plugin's, and each customization
/// root and manifest in each directory from a conversation's workspace up to its repository's
/// root, with the rule files `GEMINI.md` and `AGENTS.md` there. Beside them, each custom
/// agent file found the same way, with the model tier its frontmatter names, those a
/// workspace adds in its directory's controls.
pub(crate) fn features(
    at: &Inventory<'_>,
    history: &History,
) -> Result<(Vec<Feature>, AgentControls), ScanError> {
    let windowed = |time: Millis| at.since.is_none_or(|since| time >= since);
    let mut found = find(at, history)?;
    let definitions = |agents: &IndexMap<String, IndexSet<String>>, project: Option<&str>| {
        let mut definitions = vec![];
        for (name, files) in agents {
            for file in files {
                definitions.push(AgentDefinition {
                    name: name.clone(),
                    file: file.clone(),
                    project: project.map(String::from),
                    model: frontmatter(file, "model")?.filter(|m| !m.is_empty()),
                    effort: None,
                    modified: crate::subagents::modified(file),
                    key: None,
                    provider: None,
                });
            }
        }
        Ok::<_, ScanError>(definitions)
    };
    // A workspace's conversations find its own agents first, then every conversation's.
    let mut agents = AgentControls {
        definitions: definitions(&found.agents, None)?,
        ..AgentControls::default()
    };
    for (cwd, own) in &found.workspace_agents {
        let mut scoped = definitions(own, Some(cwd))?;
        scoped.extend(agents.definitions.iter().cloned());
        agents.directories.insert(
            cwd.clone(),
            AgentControls {
                definitions: scoped,
                ..AgentControls::default()
            },
        );
    }
    // Servers whose tools Antigravity cached, as the one T3 Code supplies is known.
    let cache = join(&[at.root, "mcp"]);
    let mut cached: HashMap<String, HashSet<String>> = HashMap::default();
    for server in entries(&cache, true)? {
        let tools = entries(&join(&[&cache, &server]), false)?
            .into_iter()
            .filter_map(|file| file.strip_suffix(".json").map(String::from))
            .collect();
        // A server a setting turned off stays off, whatever tools it left cached.
        if !found.disabled.contains(&server) {
            found.servers.entry(server.clone()).or_default();
        }
        cached.insert(server, tools);
    }

    // Each feature's uses and when it was last used, by kind and name.
    let mut used: HashMap<(ContextKind, String), (u64, Millis)> = HashMap::default();
    let mut credit = |kind, name: &str, time: Millis| {
        let entry = used.entry((kind, name.to_string())).or_insert((0, time));
        entry.0 += 1;
        entry.1 = entry.1.max(time);
    };
    // Each skill's and rule file's key by its path as found and as resolved, since a
    // transcript may name it through a symlink or its target.
    let mut files: HashMap<String, (ContextKind, String)> = HashMap::default();
    let mut index = |file: &str, kind, name: &str| {
        files.insert(file.into(), (kind, name.into()));
        if let Ok(real) = crate::discovery::realpath(file) {
            files.insert(real, (kind, name.into()));
        }
    };
    for (name, skill) in &found.skills {
        for file in &skill.files {
            index(file, ContextKind::Skill, name);
        }
    }
    for (file, rule) in &found.rules {
        // Only a rule the model reads on its own judgment counts its reads as uses.
        if rule.trigger == Trigger::ModelDecision {
            index(file, ContextKind::Instructions, file);
        }
    }
    // A project skill read from a workspace that no longer exists is still its skill.
    let mut read: Vec<(String, String, bool)> = vec![];
    // A server turned off still owns its tools' names, so another server's that share its
    // prefix aren't credited with them. A name one config enables and another disables is
    // one candidate.
    let servers: Vec<&str> = (found.servers.keys())
        .chain(
            found
                .disabled
                .iter()
                .filter(|d| !found.servers.contains_key(*d)),
        )
        .map(String::as_str)
        .collect();
    for call in history.calls.iter().filter(|c| windowed(c.time)) {
        if let Some(server) = server_of(&call.tool, &servers, &cached)
            && found.servers.contains_key(server)
        {
            credit(ContextKind::McpServer, server, call.time);
        }
        let Some(path) = call.read.as_deref() else {
            continue;
        };
        let known = files.get(path).cloned().or_else(|| {
            let real = crate::discovery::realpath(path).ok()?;
            files.get(&real).cloned()
        });
        match known {
            Some((kind, name)) => credit(kind, &name, call.time),
            None => {
                if let Some((name, offered)) = project_skill(path) {
                    credit(ContextKind::Skill, &name, call.time);
                    read.push((name, path.into(), offered));
                }
            }
        }
    }
    // A skill found where Antigravity looks keeps what its files say; one known only by
    // reads is offered when any read file offers it, whatever their order.
    let inventoried: HashSet<String> = found.skills.keys().cloned().collect();
    for (name, path, offered) in read {
        let only_read = !inventoried.contains(&name);
        let skill = found.skills.entry(name).or_default();
        if only_read {
            skill.listed |= offered;
            skill.read_only = true;
        }
        skill.sources.insert(path.clone());
        skill.files.insert(path);
    }

    // The window's conversations, and those each always-on rule file applies to.
    let active: IndexSet<&str> = history
        .requests
        .iter()
        .filter(|r| windowed(r.time))
        .map(|r| &*r.session)
        .collect();
    let mut applies: HashMap<&str, IndexSet<&str>> = HashMap::default();
    for file in &found.global {
        applies
            .entry(file)
            .or_default()
            .extend(active.iter().copied());
    }
    for (session, _) in &history.sessions {
        let Some(rules) = session
            .cwd
            .as_deref()
            .and_then(|cwd| found.workspaces.get(cwd))
        else {
            continue;
        };
        for file in rules {
            let sessions = applies.entry(file).or_default();
            if active.contains(&*session.key) {
                sessions.insert(&*session.key);
            }
        }
    }

    let feature = |kind, name: String, sources: IndexSet<String>| {
        let (uses, last) = used.get(&(kind, name.clone())).copied().unwrap_or_default();
        Feature {
            kind,
            name,
            profiles: at.profiles.to_vec(),
            sources: sources.into_iter().collect(),
            uses,
            last_used: (uses > 0).then_some(last),
            trigger: None,
            eager: vec![],
            bytes: None,
            read_only: false,
        }
    };
    let mut features: Vec<Feature> = vec![];
    for (name, server) in found.servers {
        features.push(Feature {
            eager: server.eager.into_iter().collect(),
            ..feature(ContextKind::McpServer, name, server.sources)
        });
    }
    for (name, skill) in found.skills {
        let mut line = feature(ContextKind::Skill, name, skill.sources);
        line.trigger = (!skill.listed).then_some(Trigger::Manual);
        line.read_only = skill.read_only;
        features.push(line);
    }
    for (file, rule) in found.rules {
        let mut line = feature(ContextKind::Instructions, file, rule.sources);
        line.trigger = Some(rule.trigger);
        line.bytes = size(&line.name)?;
        // Only the file as it is now is known, not when it was added. A `glob` or `manual`
        // rule's loads are recorded nowhere, so it has no uses to count.
        if rule.trigger == Trigger::AlwaysOn {
            line.uses = applies
                .get(line.name.as_str())
                .map_or(0, |s| s.len() as u64);
        }
        features.push(line);
    }
    Ok((features, agents))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_saved_model_names_the_default_and_its_effort() {
        use serde_json::json;
        const FILE: &str = "/agy/settings.json";
        let resolve = |settings: Value| {
            let c = effort(Ok(settings.as_object().unwrap().clone()), FILE);
            (c.model, c.level, c.owner, c.unresolved.is_some())
        };
        let model = format!("{FILE}:model");
        // `/model` and `/effort` save a label; `--model`'s slug form is read too.
        // A label Antigravity offers reads as its catalog ID, as the recorded runs do.
        for value in ["Gemini 4 Neon (High)", "gemini-4-neon-high"] {
            assert_eq!(
                resolve(json!({"model": value})),
                (
                    Some("gemini-4-neon".into()),
                    Some("high".into()),
                    model.clone(),
                    false
                )
            );
        }
        assert_eq!(
            resolve(json!({"model": "Gemini 4 Neon (XHigh)"}))
                .1
                .as_deref(),
            Some("xhigh")
        );
        // A label with no effort runs at the server's default, which no file records.
        let (name, level, owner, unknown) = resolve(json!({"model": "Claude Opus 5.5 (thinking)"}));
        assert_eq!(
            (name.as_deref(), level, unknown),
            (Some("Claude Opus 5.5 (thinking)"), None, true)
        );
        assert_eq!(owner, format!("{model}{}", crate::effort::MODEL_DEFAULT));
        // No saved model, or the empty default, leaves the plan's default unknown.
        for settings in [json!({}), json!({"model": ""})] {
            assert_eq!(resolve(settings), (None, None, model.clone(), true));
        }
        // Orchestrator's roles default to high until `orchestrator` sets them.
        let orchestrated = resolve(json!({"model": "Orchestrator (Neon)"}));
        assert_eq!(orchestrated.1.as_deref(), Some("high"));
        assert_eq!(
            orchestrated.2,
            format!("{FILE}:orchestrator{}", crate::effort::MODEL_DEFAULT)
        );
        // `/model` saves each role as a label, in the shape agy 1.5.20 wrote; `model` keeps
        // naming Neon whatever planner is picked.
        let roles = format!("{FILE}:orchestrator.planner and orchestrator.executor");
        let set = |planner: &str, executor: &str| {
            let settings = json!({
                "model": "Orchestrator (Neon)",
                "orchestrator": {"planner": planner, "executor": executor},
            });
            let c = effort(Ok(settings.as_object().unwrap().clone()), FILE);
            // Named roles name the models too; else `model` does.
            assert_eq!(c.model_owner == c.owner, c.unresolved.is_none());
            (c.model, c.level, c.owner, c.unresolved.is_some())
        };
        assert_eq!(
            set("Gemini 4 Carbon (Medium)", "Gemini 4 Neon (Low)"),
            (
                Some("Orchestrator (gemini-4-carbon plans, gemini-4-neon executes)".into()),
                Some("medium planning, low executing".into()),
                roles.clone(),
                false
            )
        );
        assert_eq!(
            set("Gemini 4 Neon (High)", "Gemini 4 Hydrogen (High)")
                .1
                .as_deref(),
            Some("high")
        );
        // A role with no effort, or a shape agy didn't write, leaves the line unknown.
        let unknown = set("Gemini 3.8 Flash", "Gemini 4 Neon (Low)");
        assert_eq!(
            (unknown.1, unknown.2, unknown.3),
            (None, roles.clone(), true)
        );
        for orchestrator in [
            json!({}),
            json!({"planner": "Gemini 4 Neon (High)"}),
            json!([]),
        ] {
            let settings =
                json!({"model": "gemini-pro-orchestrator", "orchestrator": orchestrator});
            let c = effort(Ok(settings.as_object().unwrap().clone()), FILE);
            assert_eq!(
                (c.level, c.unresolved.is_some()),
                (None, true),
                "{orchestrator}"
            );
        }
        // A model of another type, or a file that doesn't parse, leaves only this line unknown.
        assert_eq!(
            resolve(json!({"model": 1})),
            (None, None, model.clone(), true)
        );
        let unreadable = effort(
            Err(crate::discovery::error("invalid settings file", FILE, 1)),
            FILE,
        );
        assert!(unreadable.unresolved.unwrap().contains("cannot be read"));
        // The Orchestrator default holds only from agy 1.5.15.
        for (newest, holds) in [
            (Some("1.5.15"), true),
            (Some("1.5.14"), false),
            (None, false),
        ] {
            let mut c = effort(
                Ok(json!({"model": "Orchestrator (Neon)"})
                    .as_object()
                    .unwrap()
                    .clone()),
                FILE,
            );
            gate_effort(&mut c, newest);
            assert_eq!(c.level.is_some(), holds, "{newest:?}");
            assert_eq!(c.unresolved.is_none(), holds, "{newest:?}");
        }
    }

    #[test]
    fn a_slug_splits_off_only_a_known_effort() {
        assert_eq!(
            split_model("gemini-4-neon-high"),
            ("gemini-4-neon".into(), Some("high".into()))
        );
        assert_eq!(
            split_model("gemini-4-carbon-xhigh"),
            ("gemini-4-carbon".into(), Some("xhigh".into()))
        );
        assert_eq!(split_model("gemini-4-neon"), ("gemini-4-neon".into(), None));
        assert_eq!(
            split_model("gemini-2.5-pro"),
            ("gemini-2.5-pro".into(), None)
        );
        assert_eq!(split_model("-high"), ("-high".into(), None));
    }

    #[test]
    fn workspace_uris_name_absolute_decoded_paths() {
        if cfg!(windows) {
            assert_eq!(
                file_path("file:///C:/my%20work").as_deref(),
                Some("C:/my work")
            );
        } else {
            assert_eq!(
                file_path("file:///my%20work/repo").as_deref(),
                Some("/my work/repo")
            );
        }
        assert_eq!(file_path("https://example.com/x"), None);
        assert_eq!(file_path("file://relative"), None);
        assert_eq!(file_path("file:///bad%zz"), None);
        assert_eq!(file_path("file:///bad%ff"), None);
    }

    #[test]
    fn a_percentage_resolves_through_the_bundled_catalog() {
        let catalog = crate::prices::load_prices(None).unwrap();
        assert!(catalog.bundled);
        let controls = compaction(Override {
            owner: OVERRIDE.into(),
            value: Some(Some("80%")),
        });
        let (provider, model) = catalog_entry("gemini-2.5-flash");
        let context = catalog.context(provider, &model).unwrap();
        let control = window_control(&controls, Some(&model), [provider], &catalog);
        assert_eq!(control.value, Some((context as f64 * 0.8).floor() as i64));
        // A percentage under one token of the context names no window.
        let tiny = compaction(Override {
            owner: OVERRIDE.into(),
            value: Some(Some("0.00001%")),
        });
        let control = window_control(&tiny, Some(&model), [provider], &catalog);
        assert_eq!((control.value, control.applicable), (None, false));
    }

    #[test]
    fn the_override_takes_only_the_spellings_agy_documents() {
        assert_eq!(threshold("700000"), Some(Threshold::Tokens(700_000)));
        assert_eq!(threshold("800K"), Some(Threshold::Tokens(800_000)));
        assert_eq!(threshold("0.5M"), Some(Threshold::Tokens(500_000)));
        assert_eq!(threshold("80%"), Some(Threshold::Percent(80.0)));
        assert_eq!(threshold("12.5%"), Some(Threshold::Percent(12.5)));
        for bad in [
            "", "0", "800k", "0.5m", "-5", "101%", "0%", "80 %", " 80%", "1.2.3", "1e6", "K",
            ".5M", "700000.9",
        ] {
            assert_eq!(threshold(bad), None, "{bad:?}");
        }
        let controls = |value| {
            compaction(Override {
                owner: OVERRIDE.into(),
                value,
            })
        };
        let tokens = controls(Some(Some("800K")));
        assert_eq!(
            (tokens.default.value, tokens.default.applicable),
            (Some(800_000), true)
        );
        // A percentage waits for each model's context window.
        let percent = controls(Some(Some("80%")));
        assert_eq!(percent.default.value, None);
        assert_eq!(percent.antigravity.unwrap().percent, Some(80.0));
        // Unset, secret or unreadable, no threshold is known.
        for value in [None, Some(None), Some(Some("lots"))] {
            let c = controls(value);
            assert_eq!((c.default.value, c.default.applicable), (None, false));
        }
    }

    #[test]
    fn requests_take_the_version_of_the_run_that_last_opened_their_conversation() {
        use serde_json::json;
        let w = crate::test_support::Workspace::new();
        let root = w.home.join(".gemini").join(CLI);
        let db = root.join(SUMMARIES);
        std::fs::create_dir_all(&root).unwrap();
        rusqlite::Connection::open(&db)
            .unwrap()
            .execute_batch(
                "CREATE TABLE conversation_summaries (conversation_id TEXT, workspace_uris TEXT,
                   agent_name TEXT, parent_conversation_id TEXT);
                 INSERT INTO conversation_summaries VALUES ('child', '[]', 'research', 'c1');",
            )
            .unwrap();
        let transcript = |id: &str, times: &[&str]| {
            let dir = root.join("brain").join(id).join(".system_generated/logs");
            std::fs::create_dir_all(&dir).unwrap();
            let lines: Vec<String> = times
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    json!({"step_index": i, "type": "PLANNER_RESPONSE", "created_at": t,
                           "model": "gemini-4-neon", "input_tokens": 10,
                           "cache_read_tokens": 0, "output_tokens": 1})
                    .to_string()
                        + "\n"
                })
                .collect();
            std::fs::write(dir.join("transcript.jsonl"), lines.concat()).unwrap();
        };
        // Days apart, so a local log time falls between them in every time zone.
        transcript("c1", &["2026-01-01T00:00:00Z", "2026-01-03T00:00:00Z"]);
        transcript("c2", &["2026-01-02T12:00:00Z"]);
        transcript("child", &["2026-01-04T00:00:00Z"]);
        transcript("lost", &["2026-01-04T00:00:00Z"]);
        let log = root.join("log");
        std::fs::create_dir_all(&log).unwrap();
        // The first run started on December 31, so its January line is in the next year.
        std::fs::write(
            log.join("cli-20251231_000000.log"),
            "I1231 00:00:00.000000       1 server.go:2840] Language server version: 1.5.14\n\
             noise without a prefix\n\
             I€ä 00:00:01.000000 not a glog prefix; Starting conversation update stream for lost\n\
             I1231 00:00:01.000000       1 server.go:1287] Starting conversation update stream for c1\n\
             I0101 00:00:01.000000       1 server.go:1287] Starting conversation update stream for c2\n",
        )
        .unwrap();
        std::fs::write(
            log.join("cli-20260102_000000.log"),
            "I0102 00:00:00.000000       1 server.go:2840] Language server version: 1.5.17\n\
             I0102 00:00:01.000000       1 server.go:1287] Starting conversation update stream for c1\n",
        )
        .unwrap();
        // A newer ACP run that opened nothing is still the newest run.
        std::fs::write(
            log.join("acp-server-20260110_000000-42.log"),
            "I0110 00:00:00.000000       1 server.go:2711] Language server version: 1.5.20\n",
        )
        .unwrap();
        let root = root.to_string_lossy().into_owned();
        let unset = Override {
            owner: OVERRIDE.into(),
            value: None,
        };
        let profile = profile(root.clone(), root.clone(), "key", unset).unwrap();
        let ids = std::slice::from_ref(&profile.id);
        // A session export reads no run log.
        let export = read(&root, &profile.histories, ids, false).unwrap();
        assert_eq!(export.newest, None);
        assert!(export.requests.iter().all(|r| r.version.is_none()));
        let history = read(&root, &profile.histories, ids, true).unwrap();
        assert_eq!(history.newest.as_deref(), Some("1.5.20"));
        let versions = |id: &str| -> Vec<Option<&str>> {
            let key = identity(id);
            history
                .requests
                .iter()
                .filter(|r| *r.session == *key)
                .map(|r| r.version.as_deref())
                .collect()
        };
        assert_eq!(versions("c1"), [Some("1.5.14"), Some("1.5.17")]);
        assert_eq!(versions("c2"), [Some("1.5.14")]);
        // A subagent runs in its parent's process.
        assert_eq!(versions("child"), [Some("1.5.17")]);
        assert_eq!(versions("lost"), [None]);
    }

    #[test]
    fn requests_tied_on_time_sort_by_step() {
        let (nine, ten) = (request_id("c", 9), request_id("c", 10));
        assert_eq!(
            crate::discovery::locale_compare(&nine, &ten),
            std::cmp::Ordering::Less
        );
    }

    #[test]
    fn a_transcript_names_its_conversation() {
        let file =
            "/home/u/.gemini/antigravity-cli/brain/abc/.system_generated/logs/transcript.jsonl";
        assert_eq!(conversation(file), Some("abc"));
        assert_eq!(conversation("transcript.jsonl"), None);
    }

    /// The synthetic root's history, read as one profile.
    fn synthetic(w: &crate::test_support::Workspace) -> (String, History) {
        let root = w.home.join(".gemini").join(CLI);
        crate::test_support::antigravity_root(&root);
        let root = root.to_string_lossy().into_owned();
        let unset = Override {
            owner: OVERRIDE.into(),
            value: None,
        };
        let profile = profile(root.clone(), root.clone(), "key", unset).unwrap();
        assert_eq!(profile.histories.len(), 2);
        let history = read(
            &root,
            &profile.histories,
            std::slice::from_ref(&profile.id),
            true,
        )
        .unwrap();
        (root, history)
    }

    #[test]
    fn transcripts_become_priced_requests_conversations_and_subagents_without_text() {
        let w = crate::test_support::Workspace::new();
        let (_, history) = synthetic(&w);
        assert!(!format!("{history:?}").contains("SYNTHETIC_PRIVATE"));
        let catalog = crate::test_support::prices();
        let cost = |r: &Request| crate::prices::price_request(&catalog, r).total_usd;
        let main = identity("main-id");
        let requests: Vec<&Request> = history
            .requests
            .iter()
            .filter(|r| *r.session == *main)
            .collect();
        // The user step records no usage.
        assert_eq!(requests.len(), 3);
        let first = requests[0];
        assert_eq!(first.model.as_deref(), Some("gemini-4-neon"));
        assert_eq!(first.effort.as_deref(), Some("high"));
        assert_eq!(first.agent, Agent::Main);
        assert_eq!(first.provider.as_deref(), Some(PROVIDER));
        // Recorded input is uncached; the normalized input adds the cache reads back.
        let second = &requests[1].parts[0].usage;
        assert_eq!(
            (second.input, second.read, second.write, second.output),
            (Some(1_500), Some(1_000), Some(0), Some(50))
        );
        // 500 uncached at $3, 1,000 cached at $0.15 and 50 output at $15 per million.
        assert!((cost(requests[1]).unwrap().to_f64() - 0.0024).abs() < 1e-12);
        // The checkpoint read the cache only gemini-4-neon held.
        let checkpoint = requests[2];
        assert_eq!(checkpoint.parts[0].kind, PartKind::Compaction);
        assert_eq!(checkpoint.source.as_deref(), Some("compaction"));
        assert_eq!(checkpoint.model.as_deref(), Some("gemini-4-neon"));
        assert_eq!(checkpoint.effort, None);
        assert!(checkpoint.issues.iter().any(|i| &**i == CACHED_MODEL));
        assert!(cost(checkpoint).is_some());
        let sub = history
            .requests
            .iter()
            .find(|r| *r.session == *identity("sub-id"))
            .unwrap();
        assert_eq!(sub.agent, Agent::Subagent);
        assert_eq!(sub.mode.as_deref(), Some("research"));
        assert_eq!(sub.effort.as_deref(), Some("medium"));
        assert_eq!(history.subagents.len(), 1);
        let subagent = &history.subagents[0];
        assert_eq!(subagent.kind, "research");
        assert_eq!(subagent.parent.as_deref(), Some(&*main));
        let (session, file) = history
            .sessions
            .iter()
            .find(|(s, _)| s.id == "sub-id")
            .unwrap();
        assert_eq!(session.parent.as_deref(), Some("main-id"));
        assert!(file.ends_with("transcript.jsonl"));
        if cfg!(unix) {
            assert_eq!(session.cwd.as_deref(), Some("/work/repo"));
        }
    }

    #[test]
    fn claude_and_gpt_oss_requests_are_priced_at_google_clouds_catalog() {
        let w = crate::test_support::Workspace::new();
        let root = w.home.join(".gemini").join(CLI);
        let dir = root.join("brain/partner/.system_generated/logs");
        std::fs::create_dir_all(&dir).unwrap();
        let step = |index: u64, model: &str, [input, read, output]: [u64; 3]| {
            serde_json::json!({"step_index": index, "type": "PLANNER_RESPONSE",
                "created_at": "2026-01-01T00:00:01Z", "model": model, "input_tokens": input,
                "cache_read_tokens": read, "output_tokens": output})
            .to_string()
                + "\n"
        };
        // Sonnet's and GPT-OSS's are the counts `agy` recorded for a one-line prompt on each.
        let lines = [
            step(0, "claude-sonnet-5-5-low", [11_230, 8_581, 4]),
            "{\"step_index\":1,\"type\":\"CHECKPOINT\",\"input_tokens\":100,\
             \"cache_read_tokens\":19000,\"output_tokens\":10}\n"
                .into(),
            step(2, "gpt-oss-120b-medium", [8_037, 3_264, 27]),
            step(3, "claude-opus-5-5-high", [100, 0, 10]),
        ];
        let file = dir.join("transcript.jsonl");
        std::fs::write(&file, lines.concat()).unwrap();
        let root = root.to_string_lossy().into_owned();
        let files = [file.to_string_lossy().into_owned()];
        let history = read(&root, &files, &["key".into()], true).unwrap();
        let catalog = crate::test_support::prices();
        let cost = |r: &Request| crate::prices::price_request(&catalog, r).total_usd;
        let [claude, checkpoint, oss, opus] = &history.requests[..] else {
            panic!("four requests");
        };
        // Claude's first request reads a cache other conversations filled, so a later
        // model-less read proves no model.
        assert_eq!(checkpoint.model, None);
        assert_eq!(cost(checkpoint), None);
        assert_eq!(claude.provider.as_deref(), Some(PARTNER));
        assert_eq!(claude.model.as_deref(), Some("claude-sonnet-5-5"));
        assert_eq!(claude.effort.as_deref(), Some("low"));
        assert_eq!(
            claude.parts[0].model.as_deref(),
            Some("claude-sonnet-5-5@default")
        );
        // Writes stay unrecorded; pricing assumes them.
        let u = &claude.parts[0].usage;
        assert_eq!((u.input, u.write), (Some(19_811), None));
        let writes = |r: &Request| {
            let priced = crate::prices::price_request(&catalog, r);
            priced
                .assumptions
                .iter()
                .any(|a| a == crate::prices::UNRECORDED_WRITES)
        };
        assert!(writes(claude));
        // 11,230 written at $2.50, 8,581 read at $0.20 and 4 output at $10 per million.
        assert!((cost(claude).unwrap().to_f64() - 0.029_831_2).abs() < 1e-12);
        // On Gemini the same tokens bill no writes: 11,230 uncached at $3, 8,581 cached at
        // $0.15 and 4 output at $15 per million.
        let mut gemini = as_gemini(claude);
        gemini.parts[0].model = Some("gemini-4-neon".into());
        assert!((cost(&gemini).unwrap().to_f64() - 0.035_037_15).abs() < 1e-12);
        assert_eq!(
            oss.parts[0].model.as_deref(),
            Some("openai/gpt-oss-120b-maas")
        );
        assert!(!writes(oss));
        let u = &oss.parts[0].usage;
        assert_eq!(
            (u.input, u.read, u.write),
            (Some(11_301), Some(3_264), Some(0))
        );
        // The catalog has no cache-read rate, so all 11,301 input at $0.10 and 27 output at
        // $0.40 per million.
        let priced = crate::prices::price_request(&catalog, oss);
        assert!((priced.total_usd.unwrap().to_f64() - 0.001_140_9).abs() < 1e-12);
        assert!(
            priced
                .assumptions
                .iter()
                .any(|a| a.contains("GPT-OSS 120B"))
        );
        // The catalog has no entry for Opus.
        assert_eq!(
            opus.parts[0].model.as_deref(),
            Some("claude-opus-5-5@default")
        );
        assert_eq!(cost(opus), None);
    }

    #[test]
    fn a_request_without_a_model_is_priced_only_when_the_conversations_cache_proves_it() {
        let w = crate::test_support::Workspace::new();
        let (root, _) = synthetic(&w);
        let file = |id: &str| {
            join(&[
                &root,
                "brain",
                id,
                ".system_generated",
                "logs",
                "transcript.jsonl",
            ])
        };
        let step = |model: Option<&str>, read: u64| {
            serde_json::json!({"type": "PLANNER_RESPONSE", "created_at": "2026-01-01T00:00:00Z",
                "model": model, "input_tokens": 10, "cache_read_tokens": read,
                "output_tokens": 1})
            .to_string()
        };
        // A first request with no model has no cache to prove one.
        let cold = [step(None, 0)].join("\n") + "\n";
        // Two models ran, so a cache read proves neither.
        let mixed = [
            step(Some("gemini-4-neon-high"), 0),
            step(Some("gemini-4-carbon-high"), 0),
            step(None, 100),
        ]
        .join("\n")
            + "\n";
        // A request on an unknown model could have filled the cache the next one reads.
        let gap = [
            step(Some("gemini-4-neon-high"), 0),
            step(None, 0),
            step(None, 100),
        ]
        .join("\n")
            + "\n";
        // So could a line that doesn't parse.
        let skipped = [
            step(Some("gemini-4-neon-high"), 0),
            "{\"type\":".into(),
            step(None, 100),
        ]
        .join("\n")
            + "\n";
        let ids = ["cold", "mixed", "gap", "skipped"];
        for (id, text) in ids.into_iter().zip([cold, mixed, gap, skipped]) {
            std::fs::create_dir_all(crate::discovery::dirname(&file(id))).unwrap();
            std::fs::write(file(id), text).unwrap();
        }
        let files: Vec<String> = ids.into_iter().map(file).collect();
        let history = read(&root, &files, &["p".into()], true).unwrap();
        let unknown: Vec<&Request> = history
            .requests
            .iter()
            .filter(|r| r.model.is_none())
            .collect();
        assert_eq!(unknown.len(), 5);
        let catalog = crate::test_support::prices();
        for r in unknown {
            assert_eq!(crate::prices::price_request(&catalog, r).total_usd, None);
        }
    }

    /// The synthetic root, plus config, plugins, cached MCP tools, skills, rule files and a
    /// conversation `tools-id` in a checkout's `repo/sub` that calls tools at noon on January
    /// 2 and 3; returns its root, home and workspace.
    fn customized(w: &crate::test_support::Workspace) -> (String, String, String) {
        use serde_json::json;
        let home = w.home.join(".gemini").to_string_lossy().into_owned();
        let root = join(&[&home, CLI]);
        crate::test_support::antigravity_root(std::path::Path::new(&root));
        let write = |parts: &[&str], text: &str| {
            let file = join(parts);
            std::fs::create_dir_all(crate::discovery::dirname(&file)).unwrap();
            std::fs::write(&file, text).unwrap();
        };
        let servers = |names: &[&str]| {
            let servers: Map<String, Value> = names
                .iter()
                .map(|n| (n.to_string(), json!({"command": "x"})))
                .collect();
            json!({ "mcpServers": servers }).to_string()
        };
        write(
            &[&home, "config", "mcp_config.json"],
            &servers(&["docs", "a", "a_b"]),
        );
        // Credentials sit beside the plugin choices; `kit` is turned off here.
        write(
            &[&home, "config", "config.json"],
            &json!({"auth": "SYNTHETIC_PRIVATE", "plugins": {"kit": {"enabled": false}}})
                .to_string(),
        );
        write(&[&home, "config", "plugins", "kit", "plugin.json"], "{}");
        write(
            &[&home, "config", "plugins", "kit", "mcp_config.json"],
            &servers(&["kit-server"]),
        );
        write(
            &[
                &home,
                "config",
                "plugins",
                "kit",
                "skills",
                "kit-skill",
                "SKILL.md",
            ],
            "x",
        );
        write(
            &[&home, "config", "plugins", "kit", "rules", "AGENTS.md"],
            "x",
        );
        write(
            &[&root, "builtin", "plugins", "shipped-off", "plugin.json"],
            r#"{"disabled": true}"#,
        );
        write(
            &[
                &root,
                "builtin",
                "plugins",
                "shipped-off",
                "mcp_config.json",
            ],
            &servers(&["hidden"]),
        );
        write(&[&root, "mcp", "t3-code", "thread_list.json"], "{}");
        write(&[&root, "mcp", "a_b", "y.json"], "{}");
        write(&[&home, "config", "skills", "notes", "SKILL.md"], "x");
        write(&[&root, "builtin", "skills", "guide", "SKILL.md"], "x");
        // Named by its frontmatter, and offered only to the user's `/swarm`.
        write(
            &[&root, "builtin", "skills", "native_swarm", "SKILL.md"],
            "---\nname: swarm\ndisable-model-invocation: true\n---\nSYNTHETIC_PRIVATE\n",
        );
        write(&[&home, "GEMINI.md"], "x");
        let repo = join(&[&w.home.to_string_lossy(), "repo"]);
        std::fs::create_dir_all(join(&[&repo, ".git"])).unwrap();
        write(&[&repo, "AGENTS.md"], "x");
        let sub = join(&[&repo, "sub"]);
        write(&[&sub, "GEMINI.md"], "x");
        write(
            &[&sub, ".agents", "skills", "lint", "SKILL.md"],
            "---\nname: linter\n---\n",
        );
        // A project skill read outside any conversation's workspace takes its frontmatter's name.
        let other = join(&[&w.home.to_string_lossy(), "other"]);
        let formatter = join(&[&other, ".agents", "skills", "fmt", "SKILL.md"]);
        write(&[&formatter], "---\nname: formatter\n---\n");
        let solo = join(&[&other, ".agents", "skills", "solo", "SKILL.md"]);
        write(&[&solo], "---\ndisable-model-invocation: true\n---\n");
        // Two copies of `dup`, read user-only first: the other still offers it.
        let dup_solo = join(&[&other, ".agents", "skills", "dup-a", "SKILL.md"]);
        write(
            &[&dup_solo],
            "---\nname: dup\ndisable-model-invocation: true\n---\n",
        );
        let dup = join(&[&other, ".agents", "skills", "dup-b", "SKILL.md"]);
        write(&[&dup], "---\nname: dup\n---\n");
        let uri = match cfg!(windows) {
            true => format!("file:///{}", sub.replace('\\', "/")),
            false => format!("file://{sub}"),
        };
        let db = rusqlite::Connection::open(join(&[&root, SUMMARIES])).unwrap();
        db.execute(
            "INSERT INTO conversation_summaries VALUES ('tools-id', '', ?1, '', '')",
            [json!([uri]).to_string()],
        )
        .unwrap();
        let guide = join(&[&root, "builtin", "skills", "guide", "SKILL.md"]);
        let calls = |day: u32, calls: Value| {
            json!({"type": "PLANNER_RESPONSE", "created_at": format!("2026-01-0{day}T12:00:00Z"),
                   "model": "gemini-4-neon-high", "input_tokens": 10, "cache_read_tokens": 0,
                   "output_tokens": 1, "tool_calls": calls})
            .to_string()
        };
        let path = |p: &str| json!({ "Path": json!(p).to_string() });
        let steps = [
            calls(2, json!([{"name": "mcp_docs_search", "args": {}}])),
            calls(
                3,
                json!([
                    {"name": "mcp_docs_search", "args": {"Query": "SYNTHETIC_PRIVATE"}},
                    {"name": "mcp_t3-code_thread_list", "args": {}},
                    // `a` and `a_b` could both own these; only `a_b` cached `y`.
                    {"name": "mcp_a_b_x", "args": {}},
                    {"name": "mcp_a_b_y", "args": {}},
                    {"name": "read_file", "args": path(&guide)},
                    // A project skill whose workspace is gone is still its skill.
                    {"name": "read_file", "args": path("/gone/.agents/skills/deploy/SKILL.md")},
                    {"name": "read_file", "args": path(&formatter)},
                    {"name": "read_file", "args": path(&solo)},
                    {"name": "read_file", "args": path(&dup_solo)},
                    {"name": "read_file", "args": path(&dup)},
                    {"name": "read_file", "args": path("/gone/notes.md")},
                    {"name": "SYNTHETIC PRIVATE", "args": {}},
                ]),
            ),
        ];
        write(
            &[
                &root,
                "brain",
                "tools-id",
                ".system_generated",
                "logs",
                "transcript.jsonl",
            ],
            &(steps.join("\n") + "\n"),
        );
        let sub = match cfg!(windows) {
            true => sub.replace('\\', "/"),
            false => sub,
        };
        (root, home, sub)
    }

    #[test]
    fn features_count_their_recorded_uses_in_the_window() {
        let w = crate::test_support::Workspace::new();
        let (root, home, sub) = customized(&w);
        let user_home = w.home.to_string_lossy().into_owned();
        let ids = vec!["p".to_string()];
        let files = transcripts(&root).unwrap();
        let history = read(&root, &files, &ids, true).unwrap();
        assert!(!format!("{history:?}").contains("SYNTHETIC"));
        let found = |since, defaults| {
            let at = Inventory {
                root: &root,
                homes: std::slice::from_ref(&home),
                user_home: &user_home,
                profiles: &ids,
                since,
                defaults,
            };
            features(&at, &history)
                .unwrap()
                .0
                .into_iter()
                .map(|f| ((f.kind, f.name), (f.uses, f.sources)))
                .collect::<IndexMap<_, _>>()
        };
        let all = found(None, false);
        let get = |kind, name: &str| all[&(kind, name.to_string())].clone();
        let config = join(&[&home, "config", "mcp_config.json"]);
        assert_eq!(
            get(ContextKind::McpServer, "docs"),
            (2, vec![format!("{config}:mcpServers.docs")])
        );
        // A call two servers could own goes to the one that cached the tool, else neither.
        assert_eq!(get(ContextKind::McpServer, "a").0, 0);
        assert_eq!(get(ContextKind::McpServer, "a_b").0, 1);
        // T3's server is known only by the tools Antigravity cached.
        assert_eq!(get(ContextKind::McpServer, "t3-code"), (1, vec![]));
        assert_eq!(get(ContextKind::Skill, "guide").0, 1);
        assert_eq!(get(ContextKind::Skill, "notes").0, 0);
        assert_eq!(
            get(ContextKind::Skill, "linter"),
            (
                0,
                vec![join(&[&sub, ".agents", "skills", "lint", "SKILL.md"])]
            )
        );
        assert_eq!(get(ContextKind::Skill, "formatter").0, 1);
        assert_eq!(
            get(ContextKind::Skill, "swarm"),
            (
                0,
                vec![join(&[
                    &root,
                    "builtin",
                    "skills",
                    "native_swarm",
                    "SKILL.md"
                ])]
            )
        );
        assert_eq!(
            get(ContextKind::Skill, "deploy"),
            (1, vec!["/gone/.agents/skills/deploy/SKILL.md".to_string()])
        );
        // Only `disable-model-invocation: true` keeps a skill off the model's list.
        let at = Inventory {
            root: &root,
            homes: std::slice::from_ref(&home),
            user_home: &user_home,
            profiles: &ids,
            since: None,
            defaults: false,
        };
        let triggers: HashMap<String, (Option<Trigger>, bool)> = features(&at, &history)
            .unwrap()
            .0
            .into_iter()
            .filter(|f| f.kind == ContextKind::Skill)
            .map(|f| (f.name, (f.trigger, f.read_only)))
            .collect();
        assert_eq!(triggers["swarm"], (Some(Trigger::Manual), false));
        assert_eq!(triggers["guide"], (None, false));
        assert_eq!(triggers["formatter"], (None, true));
        // A read doesn't make a user-only skill one the model is offered.
        assert_eq!(triggers["solo"], (Some(Trigger::Manual), true));
        assert_eq!(triggers["dup"], (None, true));
        assert_eq!(triggers["deploy"], (None, true));
        assert_eq!(triggers["linter"], (None, false));
        // A rule file applies to every conversation under its directory.
        assert_eq!(
            get(ContextKind::Instructions, &join(&[&home, "GEMINI.md"])).0,
            3
        );
        assert_eq!(
            get(ContextKind::Instructions, &join(&[&sub, "GEMINI.md"])).0,
            1
        );
        let repo = crate::discovery::dirname(&sub);
        assert_eq!(
            get(ContextKind::Instructions, &join(&[repo, "AGENTS.md"])).0,
            1
        );
        // `config.json` turns `kit` off, and `shipped-off` ships off.
        let names: Vec<&str> = all.keys().map(|(_, n)| n.as_str()).collect();
        for absent in [
            "kit-server",
            "kit-skill",
            "hidden",
            "lint",
            "native_swarm",
            "fmt",
        ] {
            assert!(!names.contains(&absent), "{absent}");
        }
        // `--defaults` reads no `config.json`, so `kit` is on as its manifest ships it.
        let defaults = found(None, true);
        assert!(defaults.contains_key(&(ContextKind::McpServer, "kit-server".into())));
        assert!(defaults.contains_key(&(ContextKind::Skill, "kit-skill".into())));
        let kit_rules = join(&[&home, "config", "plugins", "kit", "rules", "AGENTS.md"]);
        assert_eq!(defaults[&(ContextKind::Instructions, kit_rules)].0, 3);
        assert!(!defaults.contains_key(&(ContextKind::McpServer, "hidden".into())));
        // Only the window's calls and conversations count.
        let since = parse_instant("2026-01-03T00:00:00Z");
        let window = found(since, false);
        assert_eq!(window[&(ContextKind::McpServer, "docs".into())].0, 1);
        let global = (ContextKind::Instructions, join(&[&home, "GEMINI.md"]));
        assert_eq!(window[&global].0, 1);
        // The scan carries them for the report.
        let scan = crate::reader::scan(&w.scan_options()).unwrap();
        assert_eq!(scan.exposure.antigravity.len(), all.len());
    }

    /// Every rule, skill, plugin, server and agent source Antigravity loads is found, each
    /// naming what adds it; a workspace manifest loads nothing from outside its repository, and
    /// a rule counts uses only as its trigger lets a transcript record them.
    #[test]
    fn every_source_antigravity_loads_is_found_with_what_adds_it() {
        use serde_json::json;
        let w = crate::test_support::Workspace::new();
        let (root, home, sub) = customized(&w);
        let user_home = w.home.to_string_lossy().into_owned();
        let repo = crate::discovery::dirname(&sub).to_string();
        let config = join(&[&home, "config"]);
        let write = |parts: &[&str], text: &str| {
            let file = join(parts);
            std::fs::create_dir_all(crate::discovery::dirname(&file)).unwrap();
            std::fs::write(&file, text).unwrap();
        };
        let skill = |dir: &[&str]| write(&[&join(dir), "SKILL.md"], "SYNTHETIC_PRIVATE");
        // `off` is turned off; of `docs`'s eager tools, only `search` is enabled.
        let servers = json!({"mcpServers": {
            "docs": {"command": "x", "enabledTools": ["search", "list"], "tools": {
                "search": {"eager": true}, "fetch": {"eager": true}, "list": {"eager": false}}},
            "off": {"command": "x", "disabled": true},
            "docs_old": {"command": "x", "disabled": true},
            "twice": {"command": "x", "disabled": true},
        }});
        // Comments and trailing commas parse, as Antigravity's own parser takes them.
        write(
            &[&config, "mcp_config.json"],
            &format!(
                "// servers\n{},}}",
                servers.to_string().strip_suffix('}').unwrap()
            ),
        );
        let front = |trigger: &str| format!("---\ntrigger: {trigger}\n---\nSYNTHETIC_PRIVATE\n");
        write(&[&config, "rules", "always.md"], &front("always_on"));
        write(&[&config, "rules", "chosen.md"], &front("model_decision"));
        write(&[&config, "rules", "rust.md"], &front("\"glob\""));
        // A rule file with no valid trigger never loads.
        write(&[&config, "rules", "never.md"], "SYNTHETIC_PRIVATE\n");
        write(&[&config, "rules", "bogus.md"], &front("sometimes"));
        // A trailing comment is no part of the value; an indented key belongs to another
        // field, and a value in frontmatter that never closes is none.
        write(
            &[&config, "rules", "commented.md"],
            &front("always_on # every turn"),
        );
        write(
            &[&config, "rules", "nested.md"],
            "---\ndescription: |\n  trigger: always_on\n---\n",
        );
        write(
            &[&config, "rules", "open.md"],
            "---\ntrigger: always_on\nSYNTHETIC_PRIVATE\n",
        );
        write(&[&user_home, "team", "rules", "team.md"], &front("manual"));
        write(
            &[&config, "rules.json"],
            &json!({"entries": [{"path": "~/team/rules"}]}).to_string(),
        );
        // A skills manifest inherits another's entries, less what it excludes, each resolving
        // its relative paths under its own directory.
        skill(&[&user_home, "team", "skills", "keep"]);
        skill(&[&user_home, "team", "skills", "skip"]);
        write(
            &[&user_home, "team", "skills.json"],
            &json!({"entries": [{"path": "skills"}]}).to_string(),
        );
        write(
            &[&config, "skills.json"],
            &json!({"inherits": [{"path": "~/team/skills.json", "exclude": ["skip"]}]}).to_string(),
        );
        // `notes` is in the config's skills and `keep` in a manifest it inherits, so the
        // cross-tool ones are not loaded.
        skill(&[&user_home, ".agents", "skills", "notes"]);
        skill(&[&user_home, ".agents", "skills", "keep"]);
        skill(&[&user_home, ".agents", "skills", "shared"]);
        write(
            &[&config, "agents", "reviewer.md"],
            "---\nname: reviewer\ndescription: d\nmodel: flash # fast\n---\nSYNTHETIC_PRIVATE\n",
        );
        write(
            &[&config, "agents", "nameless.md"],
            "---\ndescription: d\n---\n",
        );
        write(&[&sub, ".agents", "rules", "local.md"], &front("always_on"));
        // A workspace manifest's entry is scanned one level deep, `include_only` reaches a
        // nested skill, and an entry outside the repository is skipped.
        skill(&[&repo, "tools", "skills", "top"]);
        skill(&[&repo, "tools", "skills", "lib", "deep"]);
        skill(&[&user_home, "outside", "evil"]);
        let entries = json!({"entries": [
            {"path": "tools/skills", "exclude": ["top"]},
            {"path": "tools/skills", "include_only": ["lib/deep"]},
            {"path": "../outside"},
            {"path": join(&[&user_home, "outside"])},
        ]});
        write(&[&repo, ".agents", "skills.json"], &entries.to_string());
        // An entry naming one item directly still applies its filters, and a trailing
        // separator still names the directory.
        write(
            &[&repo, "tools", "rules", "dropped.md"],
            &front("always_on"),
        );
        write(&[&repo, "tools", "rules", "kept.md"], &front("always_on"));
        let rules = json!({"entries": [
            {"path": "tools/rules/dropped.md", "exclude": ["dropped.md"]},
            {"path": "tools/rules/kept.md"},
        ]});
        write(&[&repo, ".agents", "rules.json"], &rules.to_string());
        skill(&[&repo, "tools", "slashed"]);
        // A workspace manifest that doesn't parse loads nothing rather than failing the scan.
        write(&[&repo, ".agents", "agents.json"], r#"{"entries": ["x"]}"#);
        write(
            &[&sub, ".agents", "agents", "local.md"],
            "---\nname: local\ndescription: d\nmodel: pro\n---\n",
        );
        write(
            &[&repo, "_agents", "skills.json"],
            &json!({"entries": [{"path": "tools/slashed/"}]}).to_string(),
        );
        // A workspace plugin in the Agent Plugins format keeps its servers in `mcp.json`, with
        // Antigravity's own fields in its namespace.
        let plugin = join(&[&repo, "plugins", "kit2"]);
        let schema = "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json";
        write(
            &[&plugin, "plugin.json"],
            &json!({"$schema": schema, "name": "kit2"}).to_string(),
        );
        // `twice` is on here though the config turns it off, so its calls are still its own.
        let spec_servers = json!({"mcpServers": {
            "spec-server": {"type": "stdio", "command": "x"},
            "twice": {"type": "stdio", "command": "x"},
        }});
        write(&[&plugin, "mcp.json"], &spec_servers.to_string());
        write(
            &[&plugin, "mcp_config.json"],
            &json!({"mcpServers": {"unread": {"command": "x"}}}).to_string(),
        );
        write(
            &[&plugin, NAMESPACE, "mcp_config.json"],
            &json!({"mcpServers": {"spec-server": {"tools": {"go": {"eager": true}}}}}).to_string(),
        );
        write(&[&plugin, "rules", "AGENTS.md"], "SYNTHETIC_PRIVATE");
        skill(&[&plugin, "more", "extra"]);
        write(
            &[&plugin, "skills.json"],
            &json!({"entries": [{"path": "more"}, {"path": "~/team/skills"}]}).to_string(),
        );
        write(
            &[&repo, ".agents", "plugins.json"],
            &json!({"entries": [{"path": "plugins/kit2"}]}).to_string(),
        );
        // A workspace plugin whose manifest doesn't parse is skipped, bundled rules and all.
        write(&[&repo, ".agents", "plugins", "broken", "plugin.json"], "{");
        write(
            &[&repo, ".agents", "plugins", "broken", "rules", "b.md"],
            &front("always_on"),
        );
        let chosen = join(&[&config, "rules", "chosen.md"]);
        let step = json!({"type": "PLANNER_RESPONSE", "created_at": "2026-01-04T00:00:00Z",
            "model": "gemini-4-neon-high", "input_tokens": 10, "cache_read_tokens": 0,
            "output_tokens": 1, "tool_calls": [
                {"name": "read_file", "args": {"Path": json!(chosen).to_string()}},
                {"name": "mcp_docs_old_t", "args": {}},
                {"name": "mcp_twice_go", "args": {}}]});
        let transcript = join(&[
            &root,
            "brain",
            "tools-id",
            ".system_generated",
            "logs",
            "transcript.jsonl",
        ]);
        let text = std::fs::read_to_string(&transcript).unwrap();
        std::fs::write(&transcript, format!("{text}{step}\n")).unwrap();
        #[cfg(unix)]
        {
            // The config's `AGENTS.md` is the home's `GEMINI.md`, so it is one rule.
            std::os::unix::fs::symlink(join(&[&home, "GEMINI.md"]), join(&[&config, "AGENTS.md"]))
                .unwrap();
            // A symlink inside the repository that leads out of it is skipped too.
            std::os::unix::fs::symlink(
                join(&[&user_home, "outside"]),
                join(&[&repo, "tools", "linked"]),
            )
            .unwrap();
            let linked = json!({"entries": [{"path": "tools/linked"}]});
            write(&[&repo, ".agent", "skills.json"], &linked.to_string());
            // So is a manifest that is itself a symlink out of it.
            let away = join(&[&user_home, "away-rules.json"]);
            write(
                &[&away],
                &json!({"entries": [{"path": join(&[&user_home, "team", "rules"])}]}).to_string(),
            );
            write(&[&repo, "_agent", "keep.txt"], "");
            std::os::unix::fs::symlink(&away, join(&[&repo, "_agent", "rules.json"])).unwrap();
            // A workspace plugin's own files that lead out of the repository aren't read: its
            // servers, its bundled rules, nor an agent directory.
            let kit3 = join(&[&repo, ".agents", "plugins", "kit3"]);
            write(&[&kit3, "plugin.json"], "{}");
            let mcp = join(&[&user_home, "away-mcp.json"]);
            write(
                &[&mcp],
                &json!({"mcpServers": {"away": {"command": "x"}}}).to_string(),
            );
            std::os::unix::fs::symlink(&mcp, join(&[&kit3, "mcp_config.json"])).unwrap();
            write(&[&kit3, "rules", "keep.txt"], "");
            std::os::unix::fs::symlink(
                join(&[&user_home, "team", "rules", "team.md"]),
                join(&[&kit3, "rules", "team.md"]),
            )
            .unwrap();
            write(&[&user_home, "spy", "AGENT.md"], "---\nname: spy\n---\n");
            write(&[&kit3, "agents", "keep.txt"], "");
            std::os::unix::fs::symlink(join(&[&user_home, "spy"]), join(&[&kit3, "agents", "spy"]))
                .unwrap();
        }
        // A server turned off keeps its tools' names, so `docs` isn't credited with them.
        write(&[&root, "mcp", "docs_old", "t.json"], "{}");
        // A server turned off stays off though its tools are cached.
        write(&[&root, "mcp", "off", "t.json"], "{}");
        // `kit` is turned off, so its manifest is never read and can't fail the scan.
        write(&[&config, "plugins", "kit", "plugin.json"], "{");

        let ids = vec!["p".to_string()];
        let history = read(&root, &transcripts(&root).unwrap(), &ids, true).unwrap();
        assert!(!format!("{history:?}").contains("SYNTHETIC"));
        let at = Inventory {
            root: &root,
            homes: std::slice::from_ref(&home),
            user_home: &user_home,
            profiles: &ids,
            since: None,
            defaults: false,
        };
        let (all, agents) = features(&at, &history).unwrap();
        let all: IndexMap<(ContextKind, String), Feature> = all
            .into_iter()
            .map(|f| ((f.kind, f.name.clone()), f))
            .collect();
        assert!(!format!("{all:?}").contains("SYNTHETIC"));
        let get = |kind, name: &str| all.get(&(kind, name.to_string()));
        let server = |name| get(ContextKind::McpServer, name);
        let docs = server("docs").unwrap();
        assert_eq!(docs.eager, ["search"]);
        assert!(server("off").is_none());
        assert!(server("docs_old").is_none());
        assert!(server("away").is_none());
        assert_eq!(server("twice").unwrap().uses, 1);
        assert_eq!(docs.uses, 2);
        let spec = server("spec-server").unwrap();
        assert_eq!(
            spec.sources,
            [format!(
                "{}:mcpServers.spec-server",
                join(&[&plugin, "mcp.json"])
            )]
        );
        assert_eq!(spec.eager, ["go"]);
        assert!(server("unread").is_none());

        let skill = |name| get(ContextKind::Skill, name).map(|f| f.sources.clone());
        assert_eq!(
            skill("notes").unwrap(),
            [join(&[&config, "skills", "notes", "SKILL.md"])]
        );
        assert_eq!(
            skill("shared").unwrap(),
            [join(&[
                &user_home, ".agents", "skills", "shared", "SKILL.md"
            ])]
        );
        assert_eq!(skill("keep").unwrap(), [join(&[&config, "skills.json"])]);
        assert_eq!(
            skill("deep").unwrap(),
            [join(&[&repo, ".agents", "skills.json"])]
        );
        assert_eq!(skill("extra").unwrap(), [join(&[&plugin, "skills.json"])]);
        for absent in ["skip", "top", "evil"] {
            assert!(skill(absent).is_none(), "{absent}");
        }

        let rule = |file: &str| get(ContextKind::Instructions, file);
        let rules = |dir: &str, name: &str| rule(&join(&[&config, dir, name]));
        // The window holds three conversations, one in the workspace.
        let always = rules("rules", "always.md").unwrap();
        assert_eq!((always.trigger, always.uses), (Some(Trigger::AlwaysOn), 3));
        let read = rules("rules", "chosen.md").unwrap();
        assert_eq!((read.trigger, read.uses), (Some(Trigger::ModelDecision), 1));
        assert_eq!(read.last_used, parse_instant("2026-01-04T00:00:00Z"));
        let glob = rules("rules", "rust.md").unwrap();
        assert_eq!((glob.trigger, glob.uses), (Some(Trigger::Glob), 0));
        for absent in ["never.md", "bogus.md", "nested.md", "open.md"] {
            assert!(rules("rules", absent).is_none(), "{absent}");
        }
        let commented = rules("rules", "commented.md").unwrap();
        assert_eq!(commented.trigger, Some(Trigger::AlwaysOn));
        // Only the config's manifest adds the team's rules, not the one that leaves the repo.
        let team = rule(&join(&[&user_home, "team", "rules", "team.md"])).unwrap();
        assert_eq!(team.trigger, Some(Trigger::Manual));
        assert_eq!(team.sources, [join(&[&config, "rules.json"])]);
        assert!(rule(&join(&[&repo, "tools", "rules", "dropped.md"])).is_none());
        let kept = rule(&join(&[&repo, "tools", "rules", "kept.md"])).unwrap();
        assert_eq!(kept.sources, [join(&[&repo, ".agents", "rules.json"])]);
        assert_eq!(
            skill("slashed").unwrap(),
            [join(&[&repo, "_agents", "skills.json"])]
        );
        let local = rule(&join(&[&sub, ".agents", "rules", "local.md"])).unwrap();
        assert_eq!((local.uses, local.sources.len()), (1, 0));
        let bundled = rule(&join(&[&plugin, "rules", "AGENTS.md"])).unwrap();
        assert_eq!(bundled.uses, 1);
        assert_eq!(bundled.sources, [join(&[&plugin, "plugin.json"])]);
        // A rule file's size is its bytes on disk, which only `vibes`' size card reads.
        assert_eq!(bundled.bytes, Some("SYNTHETIC_PRIVATE".len() as u64));
        assert_eq!(server("docs").unwrap().bytes, None);
        assert!(
            rule(&join(&[
                &repo, ".agents", "plugins", "broken", "rules", "b.md"
            ]))
            .is_none()
        );
        if cfg!(unix) {
            assert!(rules("", "AGENTS.md").is_none());
            assert_eq!(rule(&join(&[&home, "GEMINI.md"])).unwrap().uses, 3);
        }

        // Custom agents are found for the model settings to name, each with the tier its
        // frontmatter names; one with no name never loads. A workspace's own agents apply
        // only to its conversations, ahead of every conversation's.
        let names = |defs: &[AgentDefinition]| -> Vec<(String, Option<String>)> {
            defs.iter()
                .map(|a| (a.file.clone(), a.model.clone()))
                .collect()
        };
        let reviewer = (
            join(&[&config, "agents", "reviewer.md"]),
            Some("flash".into()),
        );
        assert_eq!(names(&agents.definitions), std::slice::from_ref(&reviewer));
        let local = (
            join(&[&sub, ".agents", "agents", "local.md"]),
            Some("pro".into()),
        );
        let scoped: Vec<_> = agents.directories.values().collect();
        assert_eq!(scoped.len(), 1);
        assert_eq!(names(&scoped[0].definitions), [local, reviewer]);
        assert!(agents.directories.contains_key(&sub));

        // `--defaults` reads a server the user turned off as on, and turns `kit` back on.
        write(&[&config, "plugins", "kit", "plugin.json"], "{}");
        let defaults = Inventory {
            defaults: true,
            ..at
        };
        let names: Vec<String> = features(&defaults, &history)
            .unwrap()
            .0
            .into_iter()
            .filter(|f| f.kind == ContextKind::McpServer)
            .map(|f| f.name)
            .collect();
        assert!(names.contains(&"off".to_string()));
        assert!(names.contains(&"kit-server".to_string()));
    }

    /// A plugin two workspaces reach is read again for each: one whose bound it leaves, or
    /// that names it where its manifest's `disabled` default applies, gets none of its rules.
    #[cfg(unix)]
    #[test]
    fn a_plugin_read_for_one_workspace_is_judged_again_for_another() {
        let w = crate::test_support::Workspace::new();
        let home = w.home.to_string_lossy().into_owned();
        let write = |parts: &[&str], text: &str| {
            let file = join(parts);
            std::fs::create_dir_all(crate::discovery::dirname(&file)).unwrap();
            std::fs::write(&file, text).unwrap();
        };
        let link = |target: &str, parts: &[&str]| {
            let file = join(parts);
            std::fs::create_dir_all(crate::discovery::dirname(&file)).unwrap();
            std::os::unix::fs::symlink(target, file).unwrap();
        };
        let repo = |name: &str| {
            let repo = join(&[&home, name]);
            std::fs::create_dir_all(join(&[&repo, ".git"])).unwrap();
            repo
        };
        // `p` sits in `mine`; `theirs` links to it from outside its own repository.
        let (mine, theirs) = (repo("mine"), repo("theirs"));
        let p = join(&[&mine, ".agents", "plugins", "p"]);
        write(&[&p, "plugin.json"], "{}");
        write(&[&p, "rules", "AGENTS.md"], "x");
        link(&p, &[&theirs, ".agents", "plugins", "p"]);
        // `shared` ships off; `on` turns it on for workspace `a`, while `b` names it `plain`.
        let both = repo("both");
        let shared = join(&[&both, "shared"]);
        write(&[&shared, "plugin.json"], r#"{"disabled": true}"#);
        write(&[&shared, "rules", "AGENTS.md"], "x");
        link(&shared, &[&both, "a", ".agents", "plugins", "on"]);
        link(&shared, &[&both, "b", ".agents", "plugins", "plain"]);
        let Value::Object(choices) = serde_json::json!({"on": {"enabled": true}}) else {
            unreachable!()
        };
        let mut finder = Finder {
            user_home: &home,
            defaults: false,
            bound: None,
            choices,
            found: Found::default(),
            real: HashMap::default(),
            plugins: HashMap::default(),
            workspace: None,
            bundled: None,
        };
        // A repository's plugin bundles an agent every workspace under it finds.
        let two = repo("two");
        let kit = join(&[&two, ".agents", "plugins", "kit"]);
        write(&[&kit, "plugin.json"], "{}");
        write(&[&kit, "agents", "helper.md"], "---\nname: helper\n---\n");
        let (x, y) = (join(&[&two, "x"]), join(&[&two, "y"]));
        std::fs::create_dir_all(&x).unwrap();
        std::fs::create_dir_all(&y).unwrap();
        let (a, b) = (join(&[&both, "a"]), join(&[&both, "b"]));
        for cwd in [&mine, &theirs, &a, &b, &x, &y] {
            finder.workspace(cwd).unwrap();
        }
        let rules = |cwd: &str| finder.found.workspaces[cwd].len();
        assert_eq!([&mine, &theirs, &a, &b].map(|cwd| rules(cwd)), [1, 0, 1, 0]);
        for cwd in [&x, &y] {
            let agents = &finder.found.workspace_agents[cwd.as_str()];
            assert_eq!(agents["helper"].len(), 1, "{cwd}");
        }
    }

    /// A root selected through a symlink reads the settings of the home it was selected in,
    /// and a skill read by its resolved path is still the skill its home lists.
    #[cfg(unix)]
    #[test]
    fn a_symlinked_root_reads_the_home_it_was_selected_in() {
        use serde_json::json;
        let w = crate::test_support::Workspace::new();
        let (root, _, _) = customized(&w);
        let linked = w.home.join("linked");
        std::fs::create_dir_all(linked.join("config")).unwrap();
        std::fs::write(
            linked.join("config/mcp_config.json"),
            r#"{"mcpServers": {"linked": {}}}"#,
        )
        .unwrap();
        std::os::unix::fs::symlink(&root, linked.join(CLI)).unwrap();
        let real = w.home.join("real-skills");
        std::fs::create_dir_all(real.join("x")).unwrap();
        std::fs::write(real.join("x/SKILL.md"), "x").unwrap();
        std::os::unix::fs::symlink(&real, linked.join("config/skills")).unwrap();
        let step = json!({"type": "PLANNER_RESPONSE", "created_at": "2026-01-04T00:00:00Z",
            "model": "gemini-4-neon-high", "input_tokens": 10, "cache_read_tokens": 0,
            "output_tokens": 1, "tool_calls": [{"name": "read_file", "args": {
                "Path": json!(real.join("x/SKILL.md")).to_string()}}]});
        let file = join(&[
            &root,
            "brain",
            "tools-id",
            ".system_generated",
            "logs",
            "transcript.jsonl",
        ]);
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, format!("{text}{step}\n")).unwrap();
        let mut options = w.scan_options();
        options.discovery.antigravity_dirs = vec![linked.join(CLI).to_string_lossy().into_owned()];
        let scan = crate::reader::scan(&options).unwrap();
        let uses = |kind, name: &str| {
            scan.exposure
                .antigravity
                .iter()
                .find(|f| f.kind == kind && f.name == name)
                .map(|f| f.uses)
        };
        assert_eq!(uses(ContextKind::McpServer, "linked"), Some(0));
        // `~/.gemini`'s config is not the home this root was selected in.
        assert_eq!(uses(ContextKind::McpServer, "docs"), None);
        assert_eq!(uses(ContextKind::Skill, "x"), Some(1));
    }

    #[test]
    fn a_malformed_config_fails_loud_and_a_blank_one_declares_nothing() {
        let w = crate::test_support::Workspace::new();
        let (root, home, _) = customized(&w);
        let file = join(&[&home, "config", "mcp_config.json"]);
        std::fs::write(&file, "\n").unwrap();
        let history = History::default();
        let user_home = w.home.to_string_lossy().into_owned();
        let at = Inventory {
            root: &root,
            homes: std::slice::from_ref(&home),
            user_home: &user_home,
            profiles: &[],
            since: None,
            defaults: false,
        };
        let servers: Vec<String> = features(&at, &history)
            .unwrap()
            .0
            .into_iter()
            .filter(|f| f.kind == ContextKind::McpServer)
            .map(|f| f.name)
            .collect();
        assert_eq!(servers, ["a_b", "t3-code"]);
        std::fs::write(&file, "{").unwrap();
        let error = features(&at, &history).unwrap_err();
        assert!(
            error.to_string().contains("invalid Antigravity config"),
            "{error}"
        );
        // A session export reads no settings, so the config can't stop it.
        let export = crate::reader::ScanOptions {
            reach: crate::reader::Reach::Window,
            ..w.scan_options()
        };
        let scan = crate::reader::scan(&export).unwrap();
        assert!(!scan.requests.is_empty());
        assert!(scan.exposure.antigravity.is_empty());
    }

    #[test]
    fn the_cli_is_read_from_the_users_gemini_directory() {
        let w = crate::test_support::Workspace::new();
        let moved = w.home.join("gemini");
        crate::test_support::antigravity_root(&moved.join(CLI));
        let default = w.home.join(".gemini").join(CLI);
        crate::test_support::antigravity_root(&default);
        let antigravity = |options: &crate::discovery::DiscoveryOptions| -> Vec<String> {
            crate::discovery::discover(options)
                .unwrap()
                .profiles
                .into_iter()
                .filter(|p| p.harness == Harness::Antigravity)
                .map(|p| p.root)
                .collect()
        };
        // agy ignores `GEMINI_HOME`, so no reader takes it and the directory it would name
        // holds no CLI history.
        assert!(!crate::controls::readable("GEMINI_HOME"));
        let mut options = w.scan_options().discovery;
        let default = crate::discovery::realpath(&default.to_string_lossy()).unwrap();
        assert_eq!(antigravity(&options), [default]);
        // The audit reads no Antigravity history.
        options.unreplayed = false;
        assert!(antigravity(&options).is_empty());
    }

    #[test]
    fn the_shell_override_reaches_only_the_users_gemini_directory() {
        let w = crate::test_support::Workspace::new();
        let other = w.home.join("gemini").join(CLI);
        let default = w.home.join(".gemini").join(CLI);
        crate::test_support::antigravity_root(&other);
        crate::test_support::antigravity_root(&default);
        let mut options = w.scan_options().discovery;
        options.antigravity_dirs = [&other, &default]
            .map(|d| d.to_string_lossy().into_owned())
            .into();
        options.env.insert(OVERRIDE.into(), "25K".into());
        let other = crate::discovery::realpath(&other.to_string_lossy()).unwrap();
        let thresholds: Vec<(bool, Option<i64>)> = crate::discovery::discover(&options)
            .unwrap()
            .profiles
            .iter()
            .filter(|p| p.harness == Harness::Antigravity)
            .map(|p| (p.root == other, p.compaction.default.value))
            .collect();
        assert_eq!(thresholds.len(), 2, "{thresholds:?}");
        for (other, value) in thresholds {
            assert_eq!(value, (!other).then_some(25_000));
        }
    }

    #[test]
    fn a_malformed_line_is_skipped_and_only_an_unfinished_last_line_waits() {
        let w = crate::test_support::Workspace::new();
        let (root, _) = synthetic(&w);
        let file = join(&[
            &root,
            "brain",
            "main-id",
            ".system_generated",
            "logs",
            "transcript.jsonl",
        ]);
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, format!("{text}{{\"type\":\"PLANNER_RES")).unwrap();
        let history = read(&root, std::slice::from_ref(&file), &["p".into()], true).unwrap();
        assert_eq!(history.requests.len(), 3);
        // Left for a later read, it leaves the conversation's export incomplete.
        let deferred = "{\"type\":\"PLANNER_RES".len() as u64;
        assert_eq!(history.snapshots[0].deferred_bytes, deferred);
        // A copied transcript's complete last record may lack its newline.
        std::fs::write(&file, text.trim_end()).unwrap();
        let copied = read(&root, std::slice::from_ref(&file), &["p".into()], true).unwrap();
        assert_eq!(copied.requests.len(), 3);
        let s = &copied.snapshots[0];
        assert_eq!((s.deferred_bytes, s.skipped_lines), (0, 0));
        // A finished line that doesn't parse, last or not, is skipped and the rest kept.
        for text in [format!("{text}{{\"type\":\n"), format!("{{\"type\":{text}")] {
            std::fs::write(&file, text).unwrap();
            let history = read(&root, std::slice::from_ref(&file), &["p".into()], true).unwrap();
            assert_eq!(history.requests.len(), 3);
            let s = &history.snapshots[0];
            assert_eq!((s.deferred_bytes, s.skipped_lines), (0, 1));
        }
        // A blank line is no record, and nothing is skipped.
        std::fs::write(&file, format!("\n{text}")).unwrap();
        let history = read(&root, std::slice::from_ref(&file), &["p".into()], true).unwrap();
        assert_eq!(history.requests.len(), 3);
        assert_eq!(history.snapshots[0].skipped_lines, 0);
        // A record that parses but counts tokens in no whole number fails the read at its line,
        // rather than pricing a guess.
        assert!(text.contains("\"input_tokens\":1000,"));
        for count in ["1.5", "-1", "\"1000\""] {
            let bad = text.replacen(
                "\"input_tokens\":1000,",
                &format!("\"input_tokens\":{count},"),
                1,
            );
            std::fs::write(&file, bad).unwrap();
            let error = read(&root, std::slice::from_ref(&file), &["p".into()], true).unwrap_err();
            assert_eq!(error.message, "invalid Antigravity token count", "{count}");
            assert_eq!(error.location.unwrap().line, 2, "{count}");
        }
    }
}
