//! `token-max audit slice`: the transcript lines `token-max audit` points at, each reduced to
//! its structure, for the `token-audit` skill to read without any prompt, reply or tool text
//! reaching the agent.
//!
//! The file must be a Claude Code or Codex transcript that discovery finds under one of its
//! history directories, with every link resolved first, so neither a path nor a link planted
//! in a transcript directory reads any other file. Over `--ssh`, the destination checks the
//! file against its own discovery and sends the lines redacted, so no raw line leaves it even
//! to whoever runs its side by hand; this host redacts them again with [`again`], which leaves
//! a redacted record as it is, so a destination's reply can show no more than a transcript.

use std::io::{BufReader, ErrorKind};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::discovery::{CODEX_ARCHIVE, Discovery, basename, dirname, join, realpath};
use crate::model::Harness;
use crate::reader::OpenError;
use crate::safe::{FailureKind, ScanError, display};

/// The most lines one slice reads, enough for every window an audit points at.
pub const MAX_LINES: u64 = 1000;

/// One inclusive, 1-based range of lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Range {
    pub first: u64,
    pub last: u64,
}

/// What to read: a transcript, as the audit named it, and its line ranges, sorted and merged.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub file: String,
    pub lines: Vec<Range>,
}

/// One line as printed: its number and its record, redacted.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct Line {
    pub line: u64,
    pub record: Value,
}

/// Parse `--lines`, such as `120-140,300-310` or `42`, into sorted, merged ranges.
pub fn ranges(value: &str) -> Result<Vec<Range>, ScanError> {
    let invalid = || {
        ScanError::new(
            "--lines requires comma-separated line numbers or ranges from 1, such as 120-140,300-310",
        )
    };
    let number = |text: &str| {
        text.parse::<u64>()
            .ok()
            .filter(|&n| n > 0 && text.bytes().all(|b| b.is_ascii_digit()))
            .ok_or_else(invalid)
    };
    let mut ranges = vec![];
    for part in value.split(',') {
        let (first, last) = match part.split_once('-') {
            Some((first, last)) => (number(first)?, number(last)?),
            None => (number(part)?, number(part)?),
        };
        if last < first {
            return Err(invalid());
        }
        ranges.push(Range { first, last });
    }
    ranges.sort_by_key(|r| r.first);
    let mut merged: Vec<Range> = vec![];
    for range in ranges {
        match merged.last_mut() {
            Some(previous) if range.first <= previous.last.saturating_add(1) => {
                previous.last = previous.last.max(range.last);
            }
            _ => merged.push(range),
        }
    }
    let total: u64 = merged.iter().map(|r| r.last - r.first + 1).sum();
    if total > MAX_LINES {
        return Err(ScanError::new(format!(
            "--lines selects {total} lines; a slice reads at most {MAX_LINES}"
        )));
    }
    Ok(merged)
}

/// Whether `ranges` is what [`ranges`] makes: nonempty, sorted, apart and within the limit.
fn well_formed(ranges: &[Range]) -> bool {
    let total: Option<u64> = ranges.iter().try_fold(0u64, |total, r| {
        (r.first >= 1 && r.first <= r.last).then(|| total.saturating_add(r.last - r.first + 1))
    });
    !ranges.is_empty()
        && total.is_some_and(|t| t <= MAX_LINES)
        && ranges
            .windows(2)
            .all(|w| w[1].first > w[0].last.saturating_add(1))
}

/// Read and redact `request`'s lines from a transcript `discovery` found, refusing any other
/// file.
pub fn read(discovery: &Discovery, request: &Request) -> Result<Vec<Line>, ScanError> {
    if !well_formed(&request.lines) {
        return Err(ScanError::new("the line ranges are not ones --lines makes")
            .with_kind(FailureKind::InvalidRanges));
    }
    let shown = display(&request.file);
    let refused = || {
        ScanError::new(format!(
            "{shown} is not a Claude Code or Codex transcript token-max found on this host; audit slice reads only those"
        ))
        .with_kind(FailureKind::NotTranscript)
    };
    // Every link and `..` resolved before the check, so the path read is the one checked.
    let canonical = match realpath(&request.file) {
        Ok(canonical) => canonical,
        // One archived since discovery is still known by the path discovery found it at.
        Err(e) if e.kind() == ErrorKind::NotFound => {
            if Path::new(&request.file)
                .components()
                .any(|c| matches!(c, Component::ParentDir))
            {
                return Err(refused());
            }
            let parent = realpath(dirname(&request.file));
            let moved = parent
                .ok()
                .map(|parent| join(&[&parent, basename(&request.file)]));
            let direct = moved.as_deref().and_then(|canonical| {
                discovery
                    .snapshots
                    .iter()
                    .find(|s| s.file == canonical)
                    .filter(|_| {
                        discovery
                            .profiles
                            .iter()
                            .flat_map(|p| &p.histories)
                            .any(|history| Path::new(canonical).starts_with(history))
                    })
            });
            if let Some(snapshot) = direct {
                return read_snapshot(request, snapshot, &shown);
            }
            let snapshot = archived_snapshot(discovery, &request.file).ok_or_else(refused)?;
            return read_snapshot(request, snapshot, &shown);
        }
        Err(_) => return Err(refused()),
    };
    if Path::new(&request.file)
        .components()
        .any(|c| matches!(c, Component::ParentDir))
        && discovery.profiles.iter().any(|p| {
            p.harness == Harness::Codex
                && p.histories
                    .iter()
                    .any(|h| Path::new(&canonical).starts_with(h))
        })
    {
        return Err(refused());
    }
    let inside = discovery
        .profiles
        .iter()
        .flat_map(|p| &p.histories)
        .any(|history| Path::new(&canonical).starts_with(history));
    let snapshot = discovery
        .snapshots
        .iter()
        .find(|s| s.file == canonical)
        .filter(|_| inside)
        .ok_or_else(refused)?;
    read_snapshot(request, snapshot, &shown)
}

fn archived_snapshot<'a>(
    discovery: &'a Discovery,
    file: &str,
) -> Option<&'a crate::model::Snapshot> {
    let path = Path::new(file);
    if file.ends_with('/')
        || file.ends_with('\\')
        || !path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with(".jsonl"))
        || path.components().any(|c| matches!(c, Component::ParentDir))
    {
        return None;
    }
    let mut current = PathBuf::from(file);
    let mut tail = Vec::new();
    let canonical = loop {
        match current.to_str().and_then(|p| realpath(p).ok()) {
            Some(existing) => {
                tail.reverse();
                break join(
                    &std::iter::once(existing.as_str())
                        .chain(tail.iter().map(String::as_str))
                        .collect::<Vec<_>>(),
                );
            }
            None => {
                tail.push(current.file_name()?.to_str()?.to_owned());
                if !current.pop() {
                    return None;
                }
            }
        }
    };
    let mut found = Vec::new();
    for profile in discovery
        .profiles
        .iter()
        .filter(|p| p.harness == Harness::Codex)
    {
        let sessions = realpath(&join(&[&profile.root, "sessions"]))
            .unwrap_or_else(|_| join(&[&profile.root, "sessions"]));
        if Path::new(&canonical) == Path::new(&sessions)
            || !Path::new(&canonical).starts_with(&sessions)
        {
            continue;
        }
        let archive_lexical = join(&[&profile.root, CODEX_ARCHIVE]);
        let Some(archive) = profile.histories.iter().find(|h| *h == &archive_lexical) else {
            continue;
        };
        let expected = join(&[archive, basename(file)]);
        for snapshot in &discovery.snapshots {
            if snapshot.harness == Harness::Codex
                && snapshot.file == expected
                && Path::new(&snapshot.file).starts_with(archive)
            {
                found.push((profile.id.as_str(), snapshot));
            }
        }
    }
    found.sort_by_key(|(_, s)| s.file.as_str());
    found.dedup_by(|(ap, a), (bp, b)| ap == bp && a.file == b.file);
    if found.len() != 1 || found.windows(2).any(|w| w[0].0 != w[1].0) {
        return None;
    }
    found.into_iter().next().map(|(_, s)| s)
}

fn read_snapshot(
    request: &Request,
    snapshot: &crate::model::Snapshot,
    shown: &str,
) -> Result<Vec<Line>, ScanError> {
    let unreadable = || {
        ScanError::new(format!("cannot read {shown}")).with_kind(FailureKind::UnreadableTranscript)
    };
    // The file opened must be the one discovery found, not one swapped in since.
    let file = crate::reader::open_snapshot(snapshot).map_err(|e| match e {
        OpenError::Missing | OpenError::Unopenable => unreadable(),
        OpenError::Uninspectable | OpenError::Changed => ScanError::new(format!(
            "{shown} changed while it was read; run audit slice again"
        ))
        .with_kind(FailureKind::ChangedTranscript),
    })?;
    let end = request.lines.last().map_or(0, |r| r.last);
    let mut reader = BufReader::new(file);
    let mut lines = vec![];
    let mut buffer = vec![];
    let mut number = 0;
    while number < end {
        let wanted = request
            .lines
            .iter()
            .any(|r| (r.first..=r.last).contains(&(number + 1)));
        // A line not asked for is consumed without being held, as is one past the cap.
        let max = if wanted { crate::reader::MAX_LINE } else { 0 };
        let read =
            crate::reader::read_line(&mut reader, &mut buffer, max).map_err(|_| unreadable())?;
        if read.bytes == 0 {
            break;
        }
        number += 1;
        if !wanted {
            continue;
        }
        let record = match read.oversized {
            true => json!({"oversized": read.bytes}),
            false => {
                let text = buffer.strip_suffix(b"\r").unwrap_or(&buffer);
                redact(&String::from_utf8_lossy(text))
            }
        };
        lines.push(Line {
            line: number,
            record,
        });
    }
    if let Some(past) = request.lines.iter().find(|r| r.first > number) {
        return Err(ScanError::new(format!(
            "{shown} has {number} lines, so line {} is past its end",
            past.first
        ))
        .with_kind(FailureKind::PastEnd));
    }
    Ok(lines)
}

/// Check a destination's lines against what was asked: every requested line up to the file's
/// end, in order, once.
pub fn check(request: &Request, lines: &[Line]) -> Result<(), &'static str> {
    // A local read returns every requested line up to the file's end, and fails when a range
    // starts past it, so the reply is the requested lines up to its last, each range begun.
    let end = lines.last().map_or(0, |l| l.line);
    let expected = request.lines.iter().flat_map(|r| r.first..=r.last.min(end));
    if !lines.iter().map(|l| l.line).eq(expected) {
        return Err("sent lines other than the requested ones up to the file's end");
    }
    if request.lines.iter().any(|r| r.first > end) {
        return Err("sent no line of a requested range");
    }
    Ok(())
}

/// A destination's record redacted again, as hostile input: a record [`redact`] made comes
/// back as it was, and anything else shows no more than a transcript line would.
pub fn again(record: Value) -> Value {
    safe(record, &[], Source::Destination, 0)
}

/// A transcript line's structure without its text. A line that is not JSON, such as one torn
/// mid-write, becomes `{"unparsed": N}`, its length in characters.
pub fn redact(text: &str) -> Value {
    match serde_json::from_str::<Value>(text) {
        Ok(value) => safe(value, &[], Source::Transcript, 0),
        Err(_) => json!({"unparsed": text.chars().count()}),
    }
}

/// Where a record's own fields sit, as a path of keys from the line's root, skipping array
/// indexes. Their keys are Claude Code's and Codex's, never data.
const ENVELOPE: &[&[&str]] = &[
    &[],
    &["message"],
    &["message", "content"],
    &["message", "usage"],
    &["attachment"],
    &["payload"],
    &["payload", "content"],
    &["payload", "item"],
    &["payload", "invocation"],
];

/// Where a tool call's input sits, whose keys its schema names.
const INPUTS: &[&[&str]] = &[
    &["message", "content", "input"],
    &["payload", "arguments"],
    &["payload", "invocation", "arguments"],
    &["payload", "item", "parsed_cmd"],
];

/// A record's string fields kept whole, up to 200 characters.
const RECORD: &[&str] = &[
    "type",
    "subtype",
    "role",
    "name",
    "tool",
    "model",
    "effort",
    "status",
    "phase",
    "timestamp",
    "sessionId",
    "session_id",
    "id",
    "call_id",
    "tool_use_id",
    "file_path",
    "path",
    "notebook_path",
    "cwd",
    "workdir",
    "exit_code",
    "is_error",
    "stop_reason",
    "service_tier",
    "speed",
];

/// An attachment can carry a server's name, so it keeps only these.
const ATTACHMENT: &[&str] = &["type", "timestamp"];

/// A tool input's string fields kept: its paths.
const PATHS: &[&str] = &["file_path", "path", "notebook_path", "cwd", "workdir"];

/// Fields dropped whole: opaque blobs, policies and links between records.
const DROPPED: &[&str] = &[
    "internal_chat_message_metadata_passthrough",
    "permission_profile",
    "sandbox_policy",
    "rate_limits",
    "encrypted_content",
    "signature",
    "betas",
    "annotations",
    "logprobs",
    "text_elements",
    "parentUuid",
    "uuid",
    "promptId",
];

/// Claude Code's and Codex's built-in tool parameters, which a tool input may show by name.
const PARAMS: &[&str] = &[
    "file_path",
    "path",
    "notebook_path",
    "cwd",
    "workdir",
    "command",
    "cmd",
    "description",
    "timeout",
    "timeout_ms",
    "yield_time_ms",
    "max_output_tokens",
    "run_in_background",
    "offset",
    "limit",
    "pages",
    "pattern",
    "glob",
    "type",
    "output_mode",
    "head_limit",
    "multiline",
    "old_string",
    "new_string",
    "replace_all",
    "content",
    "edits",
    "cell_id",
    "new_source",
    "edit_mode",
    "url",
    "query",
    "max_results",
    "prompt",
    "subagent_type",
    "model",
    "skill",
    "args",
    "questions",
    "todos",
    "plan",
    "explanation",
    "input",
    "justification",
    "sandbox_permissions",
    "shell",
    "session_id",
    "chars",
];

/// A parameter name, or a one-letter flag such as Grep's `-n`.
fn param(key: &str) -> bool {
    PARAMS.contains(&key) || matches!(key.as_bytes(), [b'-', c] if c.is_ascii_alphabetic())
}

/// The string fields kept at `at`, or None where every key is data.
fn kept(at: &[&str]) -> Option<&'static [&'static str]> {
    if at == ["attachment"] {
        Some(ATTACHMENT)
    } else if ENVELOPE.contains(&at) {
        Some(RECORD)
    } else if INPUTS.contains(&at) {
        Some(PATHS)
    } else {
        None
    }
}

/// What [`safe`] reads: a transcript's line, or a destination's record [`redact`] made there,
/// whose command shapes are shaped again rather than read as a command's arguments.
#[derive(Clone, Copy, PartialEq)]
enum Source {
    Transcript,
    Destination,
}

/// `value` at `at` with its text replaced by lengths: a record's own fields and a tool call's
/// paths and command shape stay; a key that could be data shows as its length and position;
/// arrays keep their first 20 items. What it makes it leaves as it is, so it can run again on
/// a destination's records.
fn safe(value: Value, at: &[&str], source: Source, depth: usize) -> Value {
    // Markers this made are left as they are only in a destination's record; a transcript's
    // own text shaped like one is measured like any other.
    let made = source == Source::Destination;
    match value {
        // Deeper containers show as their length, leaving the wire's envelope room within
        // serde_json's nesting limit.
        Value::Object(_) | Value::Array(_) if depth >= DEPTH => length(&value.to_string()),
        Value::Object(map) => {
            let keep = kept(at);
            let envelope = ENVELOPE.contains(&at);
            let mut out = Map::new();
            let entries = map
                .into_iter()
                .filter(|(k, _)| !DROPPED.contains(&k.as_str()));
            for (index, (key, value)) in entries.enumerate() {
                // Data can key itself by text, as AskUserQuestion keys answers by question,
                // and a tool's schema can take any key, so only a record's keys and known
                // parameter names stay.
                let field = |k: &str| FIELDS.contains(&k) || RECORD.contains(&k);
                let key = if (envelope && field(&key))
                    || (INPUTS.contains(&at) && param(&key))
                    || (made && hidden_key(&key))
                {
                    key
                } else {
                    format!("<{} chars, #{index}>", key.chars().count())
                };
                let value = match value {
                    Value::String(text) if made && hidden(&text) => Value::String(text),
                    Value::String(text) if key == "arguments" => {
                        match serde_json::from_str::<Value>(&text) {
                            Ok(parsed) => {
                                safe(parsed, &[at, &["arguments"]].concat(), source, depth + 1)
                            }
                            Err(_) => length(&text),
                        }
                    }
                    Value::String(text) if keep.is_some() && command(&key) => script(&text),
                    Value::Array(items) if keep.is_some() && command(&key) => argv(items, source),
                    Value::String(text) if keep.is_some_and(|k| k.contains(&key.as_str())) => {
                        Value::String(text.chars().take(200).collect())
                    }
                    value => safe(value, &[at, &[key.as_str()]].concat(), source, depth + 1),
                };
                out.insert(key, value);
            }
            Value::Object(out)
        }
        Value::Array(mut items) => {
            let count = items.len();
            // A list this made already ends with what it cut.
            let cut = match items.get(20) {
                Some(Value::String(text)) if made && count == 21 && more(text) => items.pop(),
                _ => (count > 20).then(|| Value::String(format!("+{} more", count - 20))),
            };
            let mut out: Vec<Value> = items
                .into_iter()
                .take(20)
                .map(|v| safe(v, at, source, depth + 1))
                .collect();
            out.extend(cut);
            Value::Array(out)
        }
        Value::String(text) if made && hidden(&text) => Value::String(text),
        Value::String(text) => length(&text),
        other => other,
    }
}

/// How deep [`safe`] keeps containers: serde_json reads 128 levels, and the wire's envelope
/// around a record takes a few of them.
const DEPTH: usize = 100;

/// The keys Claude Code and Codex write where a record's own fields sit that [`safe`] shows
/// beside [`RECORD`]'s: its containers and the fields the audit's pointers lead to. Any other key there shows
/// as its length, as one at a path of data does.
const FIELDS: &[&str] = &[
    // Claude Code's records.
    "type",
    "subtype",
    "level",
    "timestamp",
    "sessionId",
    "session_id",
    "cwd",
    "version",
    "gitBranch",
    "entrypoint",
    "userType",
    "isSidechain",
    "isMeta",
    "isCompactSummary",
    "isApiErrorMessage",
    "requestId",
    "agentId",
    "toolUseID",
    "sourceToolUseID",
    "toolUseResult",
    "mcpMeta",
    "compactMetadata",
    "permissionMode",
    "content",
    "message",
    "attachment",
    "error",
    // Its messages and their content blocks.
    "id",
    "role",
    "model",
    "usage",
    "stop_reason",
    "stop_sequence",
    "container",
    "context_management",
    "name",
    "input",
    "text",
    "thinking",
    "tool_use_id",
    "is_error",
    "caller",
    "source",
    // Usage.
    "input_tokens",
    "output_tokens",
    "cache_creation_input_tokens",
    "cache_read_input_tokens",
    "cache_creation",
    "service_tier",
    "server_tool_use",
    "speed",
    "iterations",
    // Attachments.
    "hookName",
    "hookEvent",
    "exitCode",
    "durationMs",
    "command",
    "stdout",
    "stderr",
    // A queued command's, as `reader` reads it.
    "prompt",
    "origin",
    // Codex's records, their payloads and items.
    "payload",
    "item",
    "invocation",
    "arguments",
    "call_id",
    "output",
    "status",
    "summary",
    "info",
    "effort",
    "phase",
    "turn_id",
    "thread_id",
    "cli_version",
    "originator",
    "model_provider",
    "approval_policy",
    "collaboration_mode_kind",
    "last_agent_message",
    "turn_token_usage",
    "thread_token_usage",
    "started_at",
    "completed_at",
    "duration_ms",
    "server",
    "tool",
    "result",
    "exit_code",
    "parsed_cmd",
    "aggregated_output",
    "process_id",
    "duration",
    "path",
    "workdir",
    "stop_details",
    // What [`read`] writes for a line it can't show.
    "unparsed",
    "oversized",
];

fn length(text: &str) -> Value {
    Value::String(format!("<{} chars>", text.chars().count()))
}

fn digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// Whether `text` is `prefix`, digits, then `suffix`.
fn shaped(text: &str, prefix: &str, suffix: &str) -> bool {
    text.strip_prefix(prefix)
        .and_then(|rest| rest.strip_suffix(suffix))
        .is_some_and(digits)
}

/// A string [`length`] made, such as `<12 chars>`.
fn hidden(text: &str) -> bool {
    shaped(text, "<", " chars>")
}

/// A key [`safe`] made from data, such as `<4 chars, #2>`.
fn hidden_key(key: &str) -> bool {
    key.strip_prefix('<')
        .and_then(|rest| rest.strip_suffix('>'))
        .and_then(|rest| rest.split_once(" chars, #"))
        .is_some_and(|(count, index)| digits(count) && digits(index))
}

/// The note [`safe`] ends a cut list with, such as `+5 more`.
fn more(text: &str) -> bool {
    shaped(text, "+", " more")
}

fn command(key: &str) -> bool {
    key == "command" || key == "cmd"
}

/// An argument list's shape: its program, a known tool's subcommand and flags without values,
/// or for `sh -c` and its kin, its script's. A transcript's list holding lists or objects is
/// data, such as an MCP tool's rows, so it shows as its length. A destination's list is a
/// shape [`redact`] made there, a script's list of commands or one command's, each shaped
/// again but never read as a shell's arguments.
fn argv(items: Vec<Value>, source: Source) -> Value {
    if source == Source::Destination {
        if !items.is_empty() && items.iter().all(Value::is_array) {
            let shapes: Vec<Vec<String>> = items
                .into_iter()
                .take(4)
                .map(|shape| simple(&words(shape)))
                .collect();
            return json!(shapes);
        }
        return json!(simple(&words(Value::Array(items))));
    }
    if items.iter().any(|v| v.is_array() || v.is_object()) {
        return length(&Value::Array(items).to_string());
    }
    let words = words(Value::Array(items));
    // A shell given only a command string, as in `bash -lc 'make test'`, shows that
    // script's shape.
    if let [program, flag, text] = words.as_slice()
        && shell(program)
        && flag.len() >= 2
        && flag.starts_with('-')
        && flag.ends_with('c')
        // `o` takes an option's name, which zsh lets it carry attached, as in `-onoc`.
        && flag[1..].bytes().all(|b| b.is_ascii_lowercase() && b != b'o')
    {
        return script(text);
    }
    json!(simple(&words))
}

/// Whether `program` is `sh` or a kin whose `-c` takes a script.
fn shell(program: &str) -> bool {
    matches!(
        program.rsplit('/').next(),
        Some("sh" | "bash" | "zsh" | "dash")
    )
}

/// The name of `program` when it is any shell, Windows' included, by any path or case.
fn any_shell(program: &str) -> Option<String> {
    let name = program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(program)
        .to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    (shell(name) || matches!(name, "cmd" | "powershell" | "pwsh")).then(|| name.into())
}

/// A list's items as words, any that isn't text as its JSON.
fn words(list: Value) -> Vec<String> {
    let Value::Array(items) = list else {
        return vec![list.to_string()];
    };
    items
        .into_iter()
        .map(|v| match v {
            Value::String(text) => text,
            other => other.to_string(),
        })
        .collect()
}

/// Whether `c` reads the same in `sh`, PowerShell and `cmd` and starts nothing that can hold
/// data: no quote of any kind, escape, substitution, expansion, grouping, redirection from a
/// heredoc or here-string, or comment. Any other character ends what a script shows.
fn plain(c: char) -> bool {
    c.is_ascii_alphanumeric() || " \t\r\n-_./:=,+@%~*?!>&|;".contains(c)
}

/// A shell script's first four commands, each by [`simple`], read only up to the first
/// character that isn't [`plain`]: what follows it may be quoted text that `sh` and
/// PowerShell delimit differently, such as PowerShell's `"C:\dir\"` or its curly quotes, so
/// nothing past it is read as commands.
fn script(text: &str) -> Value {
    // PowerShell passes everything after `--%` to the program as it is, `&` and `;` included.
    let end = text.find(|c: char| !plain(c)).unwrap_or(text.len());
    let end = text[..end].find("--%").unwrap_or(end);
    let code = &text[..end];
    let bytes = code.as_bytes();
    let mut commands = vec![];
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        // `2>&1` and `&>` redirect; any other `&` ends a command.
        let separator = match b {
            b';' | b'\n' | b'\r' | b'|' => true,
            b'&' => !(i > 0 && bytes[i - 1] == b'>') && bytes.get(i + 1) != Some(&b'>'),
            _ => false,
        };
        if separator {
            commands.push(&code[start..i]);
            start = i + 1;
        }
    }
    commands.push(&code[start..]);
    let shapes: Vec<Vec<String>> = commands
        .into_iter()
        .map(|c| c.split_whitespace().map(str::to_string).collect::<Vec<_>>())
        .filter(|words| !words.is_empty())
        .map(|words| simple(&words))
        .take(4)
        .collect();
    json!(shapes)
}

/// Tools whose second word is a subcommand worth keeping, such as `git commit`.
const TOOLS: &[&str] = &[
    "git",
    "gh",
    "cargo",
    "rustup",
    "go",
    "npm",
    "pnpm",
    "yarn",
    "bun",
    "uv",
    "pip",
    "nix",
    "docker",
    "kubectl",
    "just",
    "quest",
    "token-max",
];

/// One command's shape: its variable assignments' names, its program, a known tool's
/// subcommand, and its flags without values.
fn simple(words: &[String]) -> Vec<String> {
    let assignment = |word: &str| {
        let (name, _) = word.split_once('=')?;
        let mut chars = name.chars();
        (chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .then(|| format!("{name}="))
    };
    let mut out: Vec<String> = words.iter().map_while(|w| assignment(w)).collect();
    let rest = &words[out.len()..];
    let Some(first) = rest.first() else {
        return out;
    };
    let program = program(first);
    let subcommand = rest.get(1).filter(|word| {
        TOOLS.contains(&program.as_str())
            && word.len() <= 31
            && word.starts_with(|c: char| c.is_ascii_lowercase())
            && word
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    });
    // Shells read their arguments each their own way, any of which can be a script, so
    // none is shown.
    if let Some(name) = any_shell(first) {
        out.push(name);
        if rest.len() > 1 {
            out.push("?".into());
        }
        return out;
    }
    out.push(program);
    let flags = match subcommand {
        Some(subcommand) => {
            out.push(subcommand.clone());
            &rest[2..]
        }
        None => &rest[1..],
    };
    out.extend(flags.iter().filter_map(|w| flag(w)));
    out
}

/// A program's file name, or `?` for one that could be anything else.
fn program(word: &str) -> String {
    let name = word.rsplit('/').next().unwrap_or(word);
    let plain = !word.contains('%')
        && (1..=40).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "_.+-".contains(c));
    if plain { name.into() } else { "?".into() }
}

/// A flag without its value. A short option past three letters may be an attached value, as
/// in `mysql -pSECRET`, so only its first letter stays.
fn flag(word: &str) -> Option<String> {
    let body = word.strip_prefix("--").or_else(|| word.strip_prefix('-'))?;
    let (name, value) = match body.split_once('=') {
        Some((name, _)) => (name, "="),
        None => (body, ""),
    };
    let valid = name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if !valid {
        return None;
    }
    let short = !word.starts_with("--");
    Some(if short && name.len() > 3 {
        word[..2].to_string()
    } else {
        format!("{}{name}{value}", if short { "-" } else { "--" })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_sort_merge_and_stay_within_the_limit() {
        let r = |first, last| Range { first, last };
        assert_eq!(ranges("42").unwrap(), vec![r(42, 42)]);
        assert_eq!(
            ranges("300-310,120-140,139-150,151").unwrap(),
            vec![r(120, 151), r(300, 310)]
        );
        for bad in ["", "0", "5-3", "1-", "-4", "a", "1,,2", "+3", "1 - 2", "１"] {
            assert!(ranges(bad).is_err(), "{bad:?}");
        }
        assert!(ranges(&format!("1-{MAX_LINES}")).is_ok());
        let error = ranges(&format!("1-{}", MAX_LINES + 1)).unwrap_err();
        assert!(error.message.contains("at most"), "{}", error.message);
        assert!(ranges("1-18446744073709551615").is_err());
        assert!(well_formed(&ranges("1-3,9").unwrap()));
        assert!(!well_formed(&[]) && !well_formed(&[r(0, 1)]) && !well_formed(&[r(3, 2)]));
        assert!(!well_formed(&[r(1, 4), r(5, 6)]) && !well_formed(&[r(5, 6), r(1, 2)]));
        assert!(!well_formed(&[r(1, u64::MAX)]));
    }

    #[test]
    fn a_destination_may_send_only_requested_lines_in_order() {
        let request = Request {
            file: "/t.jsonl".into(),
            lines: ranges("2-3,9").unwrap(),
        };
        let line = |line| Line {
            line,
            record: Value::Null,
        };
        assert!(check(&request, &[line(2), line(3), line(9)]).is_ok());
        // A file ending inside a range ends the reply there; one ending before a range fails.
        assert!(check(&request, &[line(2)]).is_err());
        let open = Request {
            file: "/t.jsonl".into(),
            lines: ranges("2-3,9-12").unwrap(),
        };
        assert!(check(&open, &[line(2), line(3), line(9), line(10)]).is_ok());
        assert!(check(&open, &[line(2), line(3), line(10)]).is_err());
        assert!(check(&request, &[]).is_err());
        assert!(check(&request, &[line(3)]).is_err());
        assert!(check(&request, &[line(2), line(9)]).is_err());
        assert!(check(&request, &[line(3), line(2)]).is_err());
        assert!(check(&request, &[line(2), line(2)]).is_err());
        assert!(check(&request, &[line(2), line(3), line(4)]).is_err());
    }

    /// Redact `value` as a whole line, check no private marker survives, and that redacting
    /// the result again, as a destination's record is, leaves it as it is.
    fn shown(value: Value) -> Value {
        let out = redact(&value.to_string());
        let text = out.to_string().to_lowercase();
        assert!(
            !text.contains("synthetic_private") && !text.contains("synthetic-private"),
            "{out}"
        );
        assert_eq!(again(out.clone()), out);
        out
    }

    #[test]
    fn a_destinations_record_shows_no_more_than_a_transcript_line() {
        // Text anywhere is a length again; only what redaction makes passes as it is.
        let sent = json!({
            "type": "user",
            "message": {"content": "SYNTHETIC_PRIVATE", "<4 chars, #0>": "<3 chars>"},
            "toolUseResult": {"<9 chars, #0>": "SYNTHETIC_PRIVATE", "SYNTHETIC_PRIVATE": 1, "<x chars, #0>": 2},
            "command": [["SYNTHETIC_PRIVATE words"], ["git", "status", "SYNTHETIC_PRIVATE"]],
            "list": ["SYNTHETIC_PRIVATE", "+1 more", "+SYNTHETIC_PRIVATE more"],
        });
        let out = again(sent).to_string();
        assert!(!out.contains("SYNTHETIC_PRIVATE"), "{out}");
        assert_eq!(
            again(json!({"toolUseResult": {"<9 chars, #0>": "x", "<x chars, #0>": 2}})),
            json!({"toolUseResult": {"<9 chars, #0>": "<1 chars>", "<13 chars, #1>": 2}})
        );
        assert_eq!(
            again(json!({"command": [["git", "status", "x"], ["Words"]]})),
            json!({"command": [["git", "status"], ["?"]]})
        );
        // A cut list keeps its note only where redaction puts one.
        let cut: Vec<Value> = (0..20).map(Value::from).chain([json!("+5 more")]).collect();
        assert_eq!(again(json!(cut)), json!(cut));
        assert_eq!(again(json!([1, "+5 more"])), json!([1, "<7 chars>"]));
        let long: Vec<Value> = (0..22).map(Value::from).collect();
        assert_eq!(again(json!(long)).as_array().unwrap()[20], "+2 more");
        // A transcript's own text shaped like a marker is measured, and a record's key that
        // neither harness writes shows as its length, however it is spelled.
        let marked =
            shown(json!({"message": {"content": "<123456 chars>"}, "synthetic_private key": 1}));
        assert_eq!(marked["message"]["content"], "<14 chars>");
        assert_eq!(marked["<21 chars, #1>"], 1);
        let unknown = shown(json!({"type": "user", "synthetic_private_identifier": 1}));
        assert_eq!(unknown["<28 chars, #1>"], 1);
        // A program's option name is shown only in a tool call's input.
        let flagged = shown(json!({"message": {"-n": 1}, "type": "user"}));
        assert_eq!(flagged["message"]["<2 chars, #0>"], 1);
        let queued = shown(json!({"attachment": {
            "type": "queued_command",
            "prompt": "synthetic private",
            "origin": {"kind": "peer"},
        }}));
        assert_eq!(queued["attachment"]["prompt"], "<17 chars>");
        assert!(queued["attachment"]["origin"].is_object());
        // Containers past the depth limit show as their length, so the wire's envelope still
        // parses.
        let mut deep = json!("synthetic_private");
        for _ in 0..120 {
            deep = json!([deep]);
        }
        let record = shown(json!({"toolUseResult": deep}));
        let sent = json!({"Slice": {"lines": [{"line": 1, "record": record}]}}).to_string();
        assert!(serde_json::from_str::<Value>(&sent).is_ok());
        // A transcript's list of lists is data, not a script's shapes.
        assert_eq!(
            shown(json!({"command": [["synthetic-private-slug", 1]]}))["command"],
            "<30 chars>"
        );
        // A shell shows none of its arguments, in either pass, unless it is given only a
        // command string, whose shape shows.
        let shell = |argv: Value| shown(json!({"command": argv}))["command"].clone();
        for argv in [
            json!(["bash", "-c", "make", "$0", "-v"]),
            json!(["/bin/sh", "-eflc", "--synthetic-private", "x"]),
            json!(["zsh", "-c", "+-", "--synthetic-private"]),
            json!(["zsh", "-osynthetic_private", "run.zsh", "synthetic_private"]),
            json!(["bash", "-s", "--", "--synthetic-private"]),
            json!(["bash", "task.sh", "-c", "--verbose"]),
            json!(["zsh", "-onoc", "synthetic_private.zsh"]),
            json!(["cmd.exe", "/c", "dir", "--synthetic-private"]),
            json!([
                "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe",
                "-Command",
                "--synthetic-private"
            ]),
        ] {
            let name = any_shell(argv[0].as_str().unwrap()).unwrap();
            assert_eq!(shell(argv), json!([name, "?"]));
        }
        assert_eq!(shell(json!(["bash"])), json!(["bash"]));
        assert_eq!(shell(json!(["bash", "-lc", "make x"])), json!([["make"]]));
        assert_eq!(
            again(json!({"command": ["bash", "-lc", "--synthetic-private"]})),
            json!({"command": ["bash", "?"]})
        );
    }

    fn commands(text: &str) -> Value {
        shown(json!({"command": text}))["command"].clone()
    }

    #[test]
    fn records_keep_their_fields_and_a_tool_input_its_paths_and_command_shape() {
        let claude = shown(json!({
            "type": "assistant", "uuid": "SYNTHETIC_PRIVATE", "timestamp": "2026-11-02T00:00:00Z",
            "message": {"model": "claude-opus-5-5", "role": "assistant", "usage": {"input_tokens": 3}, "content": [
                {"type": "text", "text": "SYNTHETIC_PRIVATE_REPLY"},
                {"type": "tool_use", "id": "toolu_1", "name": "mcp__notes__save", "input": {
                    "name": "SYNTHETIC_PRIVATE_NAME", "status": "SYNTHETIC_PRIVATE_STATUS",
                    "file_path": "/notes.md", "tags": {"synthetic_private_tag": true},
                    "command": "echo synthetic-private-note A=1; RUST_LOG=debug cargo test --release"
                }}
            ]}
        }));
        assert_eq!(
            claude,
            json!({
                "type": "assistant", "timestamp": "2026-11-02T00:00:00Z",
                "message": {"model": "claude-opus-5-5", "role": "assistant", "usage": {"input_tokens": 3}, "content": [
                    {"type": "text", "text": "<23 chars>"},
                    {"type": "tool_use", "id": "toolu_1", "name": "mcp__notes__save", "input": {
                        "<4 chars, #0>": "<22 chars>", "<6 chars, #1>": "<24 chars>",
                        "file_path": "/notes.md", "<4 chars, #3>": {"<21 chars, #0>": true},
                        "command": [["echo"], ["RUST_LOG=", "cargo", "test", "--release"]]
                    }}
                ]}
            })
        );
        // Codex's arguments are JSON in a string, parsed and kept as a tool input; `bash -lc`
        // is read as its script.
        let arguments = json!({"command": ["bash", "-lc", "SECRET=SYNTHETIC_PRIVATE_TOKEN cargo test --features=SYNTHETIC_PRIVATE_ARGS SYNTHETIC_PRIVATE_ARGS && git commit -m \"synthetic_private\""], "workdir": "/w"});
        let codex = shown(
            json!({"type": "response_item", "payload": {"type": "function_call", "name": "shell", "arguments": arguments.to_string()}}),
        );
        assert_eq!(
            codex["payload"]["arguments"],
            json!({"command": [["SECRET=", "cargo", "test", "--features="], ["git", "commit", "-m"]], "workdir": "/w"})
        );
        let unparsable = shown(json!({"payload": {"arguments": "{synthetic-private"}}));
        assert_eq!(unparsable["payload"]["arguments"], "<18 chars>");
        // An argument list keeps its program and flags; a value keeps none of its lines.
        let argv = shown(
            json!({"payload": {"arguments": {"command": ["bash", "run.sh", "synthetic-private-arg"], "cmd": ["KEY=x\nsynthetic-private", "upload", "--payload=x\nsynthetic-private", "-x\nsynthetic-private", 3]}}}),
        );
        assert_eq!(
            argv["payload"]["arguments"],
            json!({"command": ["bash", "?"], "cmd": ["KEY=", "upload", "--payload="]})
        );
        // A tool's result and a server's data keep nothing but numbers, even under a field
        // the records use, and AskUserQuestion's answers are keyed by question.
        let result = shown(
            json!({"type": "user", "toolUseResult": {"answers": {"SYNTHETIC_PRIVATE_QUESTION?": "SYNTHETIC_PRIVATE_ANSWER"}}, "mcpMeta": {"structuredContent": {"path": "/synthetic-private", "count": 2}}}),
        );
        assert_eq!(
            result,
            json!({"type": "user", "toolUseResult": {"<7 chars, #0>": {"<27 chars, #0>": "<24 chars>"}}, "mcpMeta": {"<17 chars, #0>": {"<4 chars, #0>": "<18 chars>", "<5 chars, #1>": 2}}})
        );
        let mcp = shown(
            json!({"type": "event_msg", "payload": {"type": "mcp_tool_call_end", "invocation": {"server": "notes", "tool": "save", "arguments": {"file_path": "/n.md"}}, "result": {"Ok": {"name": "SYNTHETIC_PRIVATE"}}}}),
        );
        assert_eq!(
            mcp["payload"]["invocation"],
            json!({"server": "<5 chars>", "tool": "save", "arguments": {"file_path": "/n.md"}})
        );
        // An attachment keeps only its type and time; dropped fields go whole; arrays keep 20.
        let attachment = shown(
            json!({"attachment": {"type": "mcp", "name": "SYNTHETIC_PRIVATE", "timestamp": "t"}, "signature": "SYNTHETIC_PRIVATE", "toolUseResult": (0..25).collect::<Vec<_>>()}),
        );
        assert_eq!(
            attachment["attachment"],
            json!({"type": "mcp", "name": "<17 chars>", "timestamp": "t"})
        );
        assert!(attachment.get("signature").is_none());
        assert_eq!(attachment["toolUseResult"].as_array().unwrap().len(), 21);
        assert_eq!(attachment["toolUseResult"][20], "+5 more");
        // A kept field keeps 200 characters.
        let long = shown(json!({"cwd": "x".repeat(300)}));
        assert_eq!(long["cwd"].as_str().unwrap().len(), 200);
        // A torn line is its length.
        assert_eq!(
            redact(r#"{"type": "user", "message": {"content": "synthetic-private"#),
            json!({"unparsed": 58})
        );
        // A destination's markers for lines it couldn't show arrive as they are.
        for marker in [json!({"unparsed": 58}), json!({"oversized": 300})] {
            assert_eq!(again(marker.clone()), marker);
        }
        assert_eq!(redact("\"synthetic-private\""), json!("<17 chars>"));
    }

    #[test]
    fn a_script_shows_only_what_precedes_its_first_quote_or_metacharacter() {
        let c = commands;
        assert_eq!(
            c("git status -sb && cargo test --release 2>&1 | tail -20; just check &>log & ls"),
            json!([
                ["git", "status", "-sb"],
                ["cargo", "test", "--release"],
                ["tail"],
                ["just", "check"]
            ])
        );
        // Quotes of every kind, in sh or PowerShell, end it: PowerShell's backslash is no
        // escape, and it reads curly quotes as quotes.
        assert_eq!(
            c("git commit -m 'fix; synthetic-private word' && git push"),
            json!([["git", "commit", "-m"]])
        );
        assert_eq!(
            c("$p = \"C:\\dir\\\" + \"; synthetic-private words\"; git status"),
            json!([])
        );
        assert_eq!(
            c("Write-Host x + \"C:\\dir\\\" + \"; synthetic-private words\""),
            json!([["?"]])
        );
        for quote in ['‘', '’', '‚', '‛', '“', '”', '„'] {
            assert_eq!(
                c(&format!("echo {quote}x; synthetic-private words{quote}")),
                json!([["echo"]]),
                "{quote}"
            );
        }
        // Heredocs, here-strings, comments, substitutions, conditionals, arithmetic, escapes
        // and continuations end it too.
        for text in [
            "cat <<EOF\nsynthetic-private prose\nEOF",
            "$t = @'\nit's synthetic-private\n'@",
            "<#\nsynthetic-private\n#>",
            "# don't\nsynthetic-private words",
            "KEY=$(echo synthetic-private-sub x) cargo build",
            "[[ $x == a || synthetic-private == $x ]] && cargo build",
            "(( x == 0 || synthetic_private == x ))",
            "api_key\\=synthetic-private-key; git status",
            "echo `synthetic-private`",
            "cargo test \\\nsynthetic-private",
            "diff <(synthetic-private) b",
            "& { synthetic-private }",
            "cmd /c echo x ^& synthetic-private",
        ] {
            let shape = c(text).to_string();
            assert!(!shape.contains("synthetic"), "{text:?}: {shape}");
        }
        assert_eq!(c("KEY=$(x) cargo build"), json!([["KEY="]]));
        // PowerShell passes what follows `--%` as it is, `&` included.
        assert_eq!(
            c("icacls x --% /grant a & synthetic-private"),
            json!([["icacls"]])
        );
        // A short option's attached value is no flag, and a fifth command is dropped.
        assert_eq!(
            c("mysql -psyntheticprivate -u; a; b; c; d"),
            json!([["mysql", "-p", "-u"], ["a"], ["b"], ["c"]])
        );
        // A program name that could be prose is `?`.
        assert_eq!(
            c("Synthetic-Private x; /usr/bin/rg -n x"),
            json!([["?"], ["rg", "-n"]])
        );
        // A command that is neither text nor a list is kept as any other value.
        let input = shown(json!({"payload": {"arguments": {"cmd": 3}}}));
        assert_eq!(input["payload"]["arguments"]["cmd"], json!(3));
    }

    #[test]
    fn flags_keep_names_without_values() {
        let f = |w: &str| flag(w);
        assert_eq!(f("--release"), Some("--release".into()));
        assert_eq!(f("--features=x"), Some("--features=".into()));
        assert_eq!(f("-n"), Some("-n".into()));
        assert_eq!(f("-abc"), Some("-abc".into()));
        assert_eq!(f("-abcd"), Some("-a".into()));
        assert_eq!(f("-p=secret"), Some("-p=".into()));
        assert_eq!(f("-psecret=x"), Some("-p".into()));
        for word in ["-", "--", "-1", "--=x", "x", "-x\ny", "--a_b", "-é"] {
            assert_eq!(f(word), None, "{word:?}");
        }
    }
}
