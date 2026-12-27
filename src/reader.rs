//! Stream frozen transcript snapshots into deduplicated requests and structural events.
//!
//! Raw records live only while one line is normalized; retained data holds counts, opaque
//! identities, times and whitelisted structural metadata.

use crate::collections::{HashMap, HashSet, IndexMap, IndexSet};
use std::fs::File;
use std::hash::BuildHasher;
use std::io::{ErrorKind, Read};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::controls::js_string;
use crate::discovery::{
    Discovery, DiscoveryOptions, discover, discover_claude_controls, discover_codex_controls,
    structural_settings,
};
use crate::evidence::{self, Encoder, Entry};
use crate::exposure::{ExposureCollector, ExposureReader, is_subagent, js_entries, js_space};
use crate::model::{
    Agent, Api, Attempt, BillingPart, CacheContext, EventKind, EventMeta, Few, Harness, Id,
    IdleAttribution, Interner, Location, Millis, Origin, Origins, PartKind, Pricing, Profile,
    Profiles, Request, RequestEvidence, RequestMeta, RequestedSpeed, Scan, ScanCoverage, Settings,
    ShellCall, Snapshot, StructuralEvent, Subagent, Text, Usage,
};
use crate::prices::{Catalog, NO_LINKED_USAGE, NO_REQUEST_DELTA, USAGE_ABSENT};
use crate::safe::{
    MAX_SAFE_INTEGER, ScanError, count, digest, id, identity, iso, label, object, timestamp, truthy,
};
use crate::sessions::{Names, Record, Sessions};
use crate::t3::{Native, NativeIds};
use crate::tally::{Basis, Tally};
use crate::totals::{Checked, Counts};
use crate::unreadable::ToolIds;

/// Select a time window and local roots.
#[derive(Clone, Debug)]
pub struct ScanOptions {
    /// Where discovery looks.
    pub discovery: DiscoveryOptions,
    /// Records whose timestamp proves they precede this instant stay outside selected billing.
    pub since: Option<Millis>,
    /// Which transcripts to read.
    pub reach: Reach,
    /// Where the scan counts the transcript bytes it has read, for a progress line.
    pub reading: Option<Arc<Reading>>,
    /// The directory where the scan keeps what it read from each transcript, to reuse while
    /// the transcript is unchanged; None reads every transcript.
    pub cache: Option<std::path::PathBuf>,
    /// The directory where a window keeps which records and identifiers each transcript
    /// holds, to choose the transcripts it reads without reading the unchanged ones again;
    /// None reads every transcript to choose.
    pub summaries: Option<std::path::PathBuf>,
    /// With a window reach, read only what these native session IDs depend on: the Claude
    /// Code and Codex transcripts naming them or joined to those, and the Antigravity
    /// conversations they name. Other sessions may then be partial or missing; None reads
    /// every session.
    pub sessions: Option<Vec<String>>,
    /// Include conversations spawned by the selected sessions.
    pub descendants: bool,
}

/// Which transcripts a scan reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// Every transcript, since checks read the history before the window too.
    History,
    /// Only transcripts the window's requests and sessions depend on.
    Window,
    /// The transcripts [`Reach::Window`] reads, with every record in them kept as if in the
    /// window, so an audit can compare the window's first request with the one before it
    /// however old. A malformed record before the window cannot fail the scan; it becomes a
    /// request of unknown usage, so no comparison crosses it.
    Replay,
}

/// How far a scan has read its transcripts and what it has counted, which another thread may
/// watch; a scan given one also counts as it reads.
#[derive(Debug, Default)]
pub struct Reading {
    /// Bytes in every transcript the scan reads; zero until it knows which those are.
    pub total: AtomicU64,
    /// Bytes in the transcripts read so far.
    pub read: AtomicU64,
    /// What the requests read so far count to, as the report's header would count them,
    /// until the analysis replaces it with the header's own; None until the scan counts.
    pub counts: Mutex<Option<Counts>>,
    /// Public prices once they load, which the scan prices what it has read with.
    pub catalog: OnceLock<Catalog>,
    /// The counts when reading ended, before the full recount after reconciliation replaces
    /// them, so a test can check what was counted as the scan read.
    #[cfg(test)]
    read_end: Mutex<Option<Counts>>,
    /// Count after every record, so a test sees each change the tally must catch.
    #[cfg(test)]
    every_record: bool,
    /// A step the scan takes after reading, and when it began, while it runs.
    pub step: Mutex<Option<(&'static str, Instant)>>,
    /// What the analysis has checked so far; None until it starts checking.
    pub checked: Mutex<Option<Checked>>,
}

impl Reading {
    /// Whether the counts hold a spend.
    pub(crate) fn priced(&self) -> bool {
        self.counts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some_and(|counts| counts.spend.is_some())
    }

    /// Show `step` on the progress line from now, or clear it.
    fn step(&self, step: Option<&'static str>) {
        *self.step.lock().unwrap_or_else(PoisonError::into_inner) =
            step.map(|step| (step, Instant::now()));
    }
}

/// When the scan next brings a [`Reading`]'s counts up to date: as often as the line redraws,
/// but never so often that counting, whose cost grows with what was read, takes more than a
/// small share of the scan; and at once when prices load, so the spend shows without waiting.
struct Pace {
    next: Instant,
    /// Whether the last count had prices.
    priced: bool,
}

impl Pace {
    /// The progress line's redraw interval.
    const EVERY: Duration = Duration::from_millis(100);
    /// The time spent reading for each unit of time spent counting, at least.
    const READ_PER_COUNT: u32 = 9;

    fn new(now: Instant) -> Self {
        Self {
            next: now + Self::EVERY,
            priced: false,
        }
    }

    /// Whether to count at `now`, with prices loaded or not.
    fn due(&self, now: Instant, prices: bool) -> bool {
        now >= self.next || prices && !self.priced
    }

    /// Schedule the next count after one that ran from `started` to `now`, with prices or not.
    fn counted(&mut self, started: Instant, now: Instant, prices: bool) {
        self.next = now + Self::EVERY.max((now - started) * Self::READ_PER_COUNT);
        self.priced = prices;
    }
}

/// Bytes read per system call; lines longer than this are assembled across chunks.
const CHUNK: usize = 1 << 20;

/// The longest transcript line held to parse; a longer one is unreadable. A request's body is
/// capped far below it, so only a corrupt or hostile file holds one, and it must not exhaust
/// memory.
#[cfg(not(test))]
pub(crate) const MAX_LINE: usize = 256 << 20;
/// Small enough that a test can write a line past it through a whole scan.
#[cfg(test)]
pub(crate) const MAX_LINE: usize = 4 << 20;

/// What [`read_line`] read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Line {
    /// Bytes consumed, the newline included; 0 at the end of input.
    pub bytes: u64,
    /// Whether a newline ended it, rather than the end of input.
    pub finished: bool,
    /// Whether it ran past the cap, so the buffer holds none of it.
    pub oversized: bool,
}

/// Read one line into `line`, without its newline, holding at most `max` bytes of it: past
/// that the rest is consumed unread and `line` left empty.
pub(crate) fn read_line(
    reader: &mut impl std::io::BufRead,
    line: &mut Vec<u8>,
    max: usize,
) -> std::io::Result<Line> {
    line.clear();
    let mut read = Line {
        bytes: 0,
        finished: false,
        oversized: false,
    };
    loop {
        let available = match reader.fill_buf() {
            Ok(available) => available,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if available.is_empty() {
            return Ok(read);
        }
        let newline = memchr::memchr(b'\n', available);
        let part = &available[..newline.unwrap_or(available.len())];
        if !read.oversized {
            if line.len() + part.len() > max {
                read.oversized = true;
                *line = Vec::new();
            } else {
                line.extend_from_slice(part);
            }
        }
        let used = part.len() + usize::from(newline.is_some());
        reader.consume(used);
        read.bytes += used as u64;
        if newline.is_some() {
            read.finished = true;
            return Ok(read);
        }
    }
}

static NULL: Value = Value::Null;

/// A member of a JSON object, with absent members reading as null.
fn member<'a>(map: &'a Map<String, Value>, key: &str) -> &'a Value {
    map.get(key).unwrap_or(&NULL)
}

/// A nested object, with anything else reading as empty.
fn nested<'a>(map: &'a Map<String, Value>, key: &str) -> &'a Map<String, Value> {
    object(member(map, key))
}

/// `a`, or `b` when `a` is null or absent.
fn coalesce<'a>(a: Option<&'a Value>, b: Option<&'a Value>) -> Option<&'a Value> {
    a.filter(|v| !v.is_null()).or(b)
}

/// Claude rewrites the session ID on inherited records, even across multiple forks.
fn copied_prefix(raw: &Map<String, Value>) -> bool {
    string(nested(raw, "forkedFrom"), "sessionId").is_some_and(|id| !id.is_empty())
}

/// A Claude reply's identity, `message.id` then `requestId` then `requestRef`; snapshots
/// sharing it merge into one request.
fn reply_key<'a>(raw: &'a Map<String, Value>, m: &'a Map<String, Value>) -> Option<&'a Value> {
    coalesce(
        coalesce(m.get("id"), raw.get("requestId")),
        raw.get("requestRef"),
    )
}

/// A member that is a string.
fn string<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key).and_then(Value::as_str)
}

/// A member that is the string `expected`.
fn is(map: &Map<String, Value>, key: &str, expected: &str) -> bool {
    string(map, key) == Some(expected)
}

/// A member that is the boolean `true`.
fn is_true(map: &Map<String, Value>, key: &str) -> bool {
    map.get(key) == Some(&Value::Bool(true))
}

/// A recorded string ID, which must be non-empty, as its opaque identity.
fn opaque(map: &Map<String, Value>, key: &str) -> Result<Option<String>, ScanError> {
    match map.get(key) {
        Some(value @ Value::String(_)) => id(value).map(Some),
        _ => Ok(None),
    }
}

/// An internal lookup key; only equality matters, so raw digests save memory over hex.
type Key = [u8; 32];

/// A Claude record's lineage key within its conversation.
fn lineage(session: &str, uuid: &str) -> Key {
    Sha256::digest(format!("{session}:{}", identity(uuid)).as_bytes()).into()
}

fn sum(values: &[Option<i64>]) -> Result<Option<i64>, ScanError> {
    let mut total = 0;
    for value in values {
        let Some(value) = value else { return Ok(None) };
        total += value;
    }
    if total > MAX_SAFE_INTEGER {
        return Err(ScanError::new("token count sum exceeds safe integer range"));
    }
    Ok(Some(total))
}

/// Normalize usage without treating missing billing counters as zero.
pub fn usage(value: &Value, harness: Harness) -> Result<Usage, ScanError> {
    usage_of(object(value), harness)
}

fn usage_of(u: &Map<String, Value>, harness: Harness) -> Result<Usage, ScanError> {
    let claude = harness == Harness::Claude;
    let details = nested(u, "input_tokens_details");
    let creation = nested(u, "cache_creation");
    let writes = nested(details, "cache_write_tokens_details");
    let read = count(if claude {
        u.get("cache_read_input_tokens")
    } else {
        coalesce(u.get("cached_input_tokens"), details.get("cached_tokens"))
    })?;
    let write = count(if claude {
        u.get("cache_creation_input_tokens")
    } else {
        coalesce(
            u.get("cache_write_input_tokens"),
            details.get("cache_write_tokens"),
        )
    })?;
    let lifetime = |map: &Map<String, Value>, key: &str, wanted: bool| {
        if wanted {
            count(map.get(key))
        } else {
            Ok(None)
        }
    };
    let mut write5m = lifetime(creation, "ephemeral_5m_input_tokens", claude)?;
    let mut write1h = lifetime(creation, "ephemeral_1h_input_tokens", claude)?;
    // Some gateways (seen with `devin/claude-*` models) zero both lifetimes under a nonzero
    // write total; that split was never recorded, so it is unknown rather than contradictory.
    if write.is_some_and(|w| w > 0) && write5m == Some(0) && write1h == Some(0) {
        (write5m, write1h) = (None, None);
    }
    let write30m = lifetime(writes, "ttl_30m_tokens", !claude)?;
    let write12h = lifetime(writes, "ttl_12h_tokens", !claude)?;
    let input = count(u.get("input_tokens"))?;
    let input = if claude {
        sum(&[input, read, write])?
    } else {
        input
    };
    let output = count(u.get("output_tokens"))?;
    let output_details = nested(u, "output_tokens_details");
    let reasoning = count(coalesce(
        coalesce(
            u.get("reasoning_output_tokens"),
            output_details.get("reasoning_tokens"),
        ),
        output_details.get("thinking_tokens"),
    ))?;
    // Claude Code copies a compacted subagent's tail into the next transcript with the top-level
    // counters zeroed but their breakdowns kept; the original record holds the real counts.
    let zeroed = [input, read, write, output].iter().all(|c| *c == Some(0));
    let detailed = [reasoning, write5m, write1h]
        .iter()
        .any(|c| c.is_some_and(|c| c > 0));
    if claude && zeroed && detailed {
        return Ok(Usage::default());
    }
    if input.is_some_and(|input| read.unwrap_or(0) + write.unwrap_or(0) > input) {
        return Err(ScanError::new("cache subsets exceed total input"));
    }
    if output.is_some_and(|output| reasoning.unwrap_or(0) > output) {
        return Err(ScanError::new("reasoning subset exceeds output"));
    }
    let split = if claude {
        sum(&[write5m, write1h])?
    } else {
        sum(&[write30m, write12h])?
    };
    if let (Some(split), Some(write)) = (split, write)
        && split != write
    {
        return Err(ScanError::new(
            "cache write lifetime counts disagree with total",
        ));
    }
    Ok(Usage {
        input,
        output,
        read,
        write,
        write5m,
        write1h,
        write30m,
        write12h,
        reasoning,
        context: None,
    })
}

/// Keep known counters from an earlier snapshot of the same streamed part.
fn fill(usage: &mut Usage, old: &Usage) {
    let keep = |value: &mut Option<i64>, old: Option<i64>| {
        let filled = value.is_none() && old.is_some();
        if filled {
            *value = old;
        }
        filled
    };
    keep(&mut usage.input, old.input);
    keep(&mut usage.output, old.output);
    let read = keep(&mut usage.read, old.read);
    let write = keep(&mut usage.write, old.write);
    let reasoning = keep(&mut usage.reasoning, old.reasoning);
    // A subset filled beside another snapshot's total may exceed it; it stays unknown then,
    // as `usage_of` would refuse the merged counters.
    if usage
        .input
        .is_some_and(|input| usage.read.unwrap_or(0) + usage.write.unwrap_or(0) > input)
    {
        if read {
            usage.read = None;
        }
        if write {
            usage.write = None;
        }
    }
    if reasoning
        && usage
            .output
            .is_some_and(|output| usage.reasoning.unwrap_or(0) > output)
    {
        usage.reasoning = None;
    }
    // A lifetime split belongs to its write total: one copied beside a different total
    // would price only part of the writes, so it stays unknown instead.
    // Even then, a pair completed from both snapshots must still sum to that total.
    if usage.write == old.write {
        for (a, b, old_a, old_b) in [
            (
                &mut usage.write5m,
                &mut usage.write1h,
                old.write5m,
                old.write1h,
            ),
            (
                &mut usage.write30m,
                &mut usage.write12h,
                old.write30m,
                old.write12h,
            ),
        ] {
            let filled = (keep(a, old_a), keep(b, old_b));
            if let (Some(x), Some(y), Some(write)) = (*a, *b, usage.write)
                && x + y != write
            {
                if filled.0 {
                    *a = None;
                }
                if filled.1 {
                    *b = None;
                }
            }
        }
    }
}

/// What a Codex `session_meta` says about its thread, parsed once for the report and the
/// session export.
pub(crate) struct CodexThread<'a> {
    pub id: Option<&'a str>,
    /// The thread it was spawned from: a spawn's immediate parent, or the root that a native
    /// source such as `review` names as `session_id`.
    pub parent: Option<&'a str>,
    /// Set when a subagent source spawned it.
    pub spawn: Option<CodexSpawn>,
}

/// How a Codex subagent was spawned.
pub(crate) struct CodexSpawn {
    /// Its agent role (`default` when unnamed) or, when native, its source such as `review`.
    pub kind: Option<String>,
    /// A subagent source such as `review`, which no agent role defines.
    pub native: bool,
}

impl<'a> CodexThread<'a> {
    pub(crate) fn parse(meta: &'a Map<String, Value>) -> Self {
        let str = |v: Option<&'a Value>| v.and_then(Value::as_str).filter(|s| !s.is_empty());
        let id = str(meta.get("id")).or_else(|| str(meta.get("session_id")));
        let source = member(meta, "source");
        let subagent = object(source).get("subagent");
        let thread_spawn = subagent
            .and_then(Value::as_object)
            .and_then(|s| s.get("thread_spawn"));
        let spawn_map = object(thread_spawn.unwrap_or(&NULL));
        // `session_id` is the root thread, so a nested spawn's own parent comes first; older
        // spawns name it at the top level.
        let parent = str(spawn_map.get("parent_thread_id"))
            .or_else(|| str(meta.get("parent_thread_id")))
            .or_else(|| str(meta.get("session_id")).filter(|root| Some(*root) != id));
        let spawn = truthy(subagent).then(|| {
            let native = thread_spawn.is_none();
            let kind = if native {
                let subagent = subagent.unwrap_or(&NULL);
                label(subagent).or_else(|| label(member(object(subagent), "other")))
            } else {
                match coalesce(spawn_map.get("agent_role"), spawn_map.get("agent_type")) {
                    None | Some(Value::Null) => Some("default".into()),
                    Some(role) => label(role),
                }
            };
            CodexSpawn { kind, native }
        });
        Self { id, parent, spawn }
    }
}

/// A safe label as a shared string.
fn text(value: &Value) -> Option<Text> {
    label(value).map(Text::from)
}

fn part(
    u: &Map<String, Value>,
    model: Option<Text>,
    kind: PartKind,
) -> Result<BillingPart, ScanError> {
    Ok(BillingPart {
        kind,
        model: text(member(u, "model")).or(model),
        usage: usage_of(u, Harness::Claude)?,
        tier: text(member(u, "service_tier")),
        speed: text(member(u, "speed")),
        geo: text(member(u, "inference_geo")),
    })
}

fn claude_parts(raw: &Value, model: Option<Text>) -> Result<Vec<BillingPart>, ScanError> {
    let u = object(raw);
    let iterations = match u.get("iterations") {
        None | Some(Value::Null) => return Ok(vec![part(u, model, PartKind::Message)?]),
        Some(Value::Array(items)) if items.is_empty() => {
            return Ok(vec![part(u, model, PartKind::Message)?]);
        }
        Some(Value::Array(items)) => items,
        Some(_) => return Err(ScanError::new("invalid usage iterations")),
    };
    // Top-level totals overlap executor iterations and omit compaction/advisor usage.
    iterations
        .iter()
        .map(|value| {
            let iteration = object(value);
            let kind = match string(iteration, "type") {
                Some("compaction") => PartKind::Compaction,
                Some("advisor_message") => PartKind::Advisor,
                Some("message") => PartKind::Message,
                _ => PartKind::Unknown,
            };
            let advisor = kind == PartKind::Advisor;
            // An advisor runs on its own model, never the executor's, so one it doesn't
            // record stays unknown.
            let fallback = if advisor { None } else { model.clone() };
            let mut p = part(iteration, fallback, kind)?;
            if p.tier.is_none() && !advisor {
                p.tier = text(member(u, "service_tier"));
            }
            if p.speed.is_none() && !advisor {
                p.speed = text(member(u, "speed"));
            }
            if p.geo.is_none() {
                p.geo = text(member(u, "inference_geo"));
            }
            Ok(p)
        })
        .collect()
}

fn numeric_tools(raw: Option<&Value>) -> Result<Option<IndexMap<String, i64>>, ScanError> {
    let map = match raw {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Object(map)) => map,
        Some(_) => return Err(ScanError::new("invalid server tool usage")),
    };
    let mut result = IndexMap::default();
    for (key, value) in js_entries(map) {
        if let Some(name) = label(&Value::String(key.to_string())) {
            let requests = count(Some(value))?
                .ok_or_else(|| ScanError::new("missing server-tool request count"))?;
            result.insert(name, requests);
        }
    }
    Ok(Some(result))
}

/// The text Claude Code opens a cross-session idle notice with, which records no origin.
const PEER_IDLE_NOTICE: &str = "[Cross-session idle notice]";

/// Whether a user record or queued command delivers what `crossSessionInbound` gates: a
/// message from another session, or an idle notice one sent. A subagent's message to its own
/// session is a peer too, but carries `senderTaskId` and passes no gate.
fn delivered(record: &Map<String, Value>, content: Option<&Value>) -> bool {
    match record.get("origin") {
        Some(origin) => {
            let origin = object(origin);
            is(origin, "kind", "peer") && !origin.contains_key("senderTaskId")
        }
        None => {
            is_true(record, "isMeta")
                && matches!(content, Some(Value::String(s)) if s.starts_with(PEER_IDLE_NOTICE))
        }
    }
}

/// The exact native idle notice text; any other informational notice is ignored.
fn idle_notice(text: &str) -> bool {
    const NOTICES: [&str; 2] = [
        "Compacted while idle, before the prompt cache expired",
        "Compacted using a summary written while you were away",
    ];
    const SUFFIX: &str = "turn off with \"idleCompaction\": false in settings.json";
    NOTICES.iter().any(|notice| {
        text.strip_prefix(notice)
            .and_then(|rest| rest.strip_prefix(" ·"))
            .is_some_and(|rest| rest.trim_start_matches(js_space) == SUFFIX)
    })
}

/// Whether a shell command sleeps inside a loop, judged from its words and never retained.
fn polling_loop(command: &str) -> bool {
    let words: Vec<&str> = command
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .collect();
    let has = |word: &str| words.contains(&word);
    has("sleep") && has("do") && (has("while") || has("until") || has("for"))
}

/// The bytes of text a tool result holds, counted without keeping any of it: a string, or
/// the `text` of each content block. Images and other media are not text and count nothing.
fn text_bytes(value: &Value) -> u32 {
    fn walk(value: &Value) -> u64 {
        match value {
            Value::String(text) => text.len() as u64,
            Value::Array(items) => items.iter().map(walk).sum(),
            Value::Object(block) => block
                .get("text")
                .or_else(|| block.get("content"))
                .or_else(|| block.get("output"))
                .map_or(0, walk),
            _ => 0,
        }
    }
    u32::try_from(walk(value)).unwrap_or(u32::MAX)
}

fn kind_name(kind: EventKind) -> &'static str {
    match kind {
        EventKind::Compaction => "compaction",
        EventKind::TurnStart => "turn-start",
        EventKind::TurnEnd => "turn-end",
        EventKind::ToolStart => "tool-start",
        EventKind::ToolEnd => "tool-end",
        EventKind::Settings => "settings",
        EventKind::Client => "client",
        EventKind::IdleNotice => "idle-notice",
        EventKind::PeerTurn => "peer-turn",
        EventKind::PeerMessage => "peer-message",
        EventKind::AutoTurn => "auto-turn",
        EventKind::ToolDone => "tool-done",
    }
}

#[cfg(unix)]
pub(crate) fn file_identity(file: &File) -> std::io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let info = file.metadata()?;
    Ok((info.dev(), info.ino()))
}

/// The volume serial number and file index, which discovery records for Windows snapshots.
#[cfg(windows)]
pub(crate) fn file_identity(file: &File) -> std::io::Result<(u64, u64)> {
    let info = winapi_util::file::information(file)?;
    Ok((info.volume_serial_number(), info.file_index()))
}

/// Discovery records no device or inode without them.
#[cfg(not(any(unix, windows)))]
pub(crate) fn file_identity(_file: &File) -> std::io::Result<(u64, u64)> {
    Ok((0, 0))
}

/// Why a snapshot's transcript could not be opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OpenError {
    /// No file is at its path, nor at any its Codex home would archive it to.
    Missing,
    Unopenable,
    Uninspectable,
    /// The file there is another one, or shorter than the snapshot froze it.
    Changed,
}

/// Open the file `snapshot` froze, following a Codex rollout archived since.
pub(crate) fn open_snapshot(snapshot: &Snapshot) -> Result<File, OpenError> {
    let open = |path: &str| {
        let file = crate::safe::open_regular(path).map_err(|e| match e.kind() {
            ErrorKind::NotFound => OpenError::Missing,
            _ => OpenError::Unopenable,
        })?;
        let info = file.metadata().map_err(|_| OpenError::Uninspectable)?;
        let identity = file_identity(&file).map_err(|_| OpenError::Uninspectable)?;
        if identity != (snapshot.device, snapshot.inode) || info.len() < snapshot.bytes {
            return Err(OpenError::Changed);
        }
        Ok(file)
    };
    let opened = open(&snapshot.file);
    // Without a recorded identity, nothing shows that an archived file is this one.
    if !matches!(opened, Err(OpenError::Missing)) || (snapshot.device, snapshot.inode) == (0, 0) {
        return opened;
    }
    let name = crate::discovery::basename(&snapshot.file);
    snapshot
        .archives
        .iter()
        .map(|archive| open(&crate::discovery::join(&[archive, name])))
        .find(|opened| !matches!(opened, Err(OpenError::Missing)))
        .unwrap_or(opened)
}

/// Complete newline-terminated records of one snapshot, up to its frozen byte boundary.
///
/// Iterating counts lines and unreadable lines on the snapshot; reaching the boundary records
/// the unterminated final line's size as deferred bytes.
pub struct Records<'a, P = fn(&[u8]) -> Option<Map<String, Value>>> {
    snapshot: &'a mut Snapshot,
    /// Reads one complete line; None counts it unreadable.
    parse: P,
    /// One shared name for every location in this file.
    file: Text,
    handle: File,
    position: u64,
    buffer: Vec<u8>,
    start: usize,
    end: usize,
    /// The start of a line that continues in the next chunk.
    pending: Vec<u8>,
    /// The bytes so far of a line longer than `max_line`, which is never held whole.
    oversized: Option<u64>,
    max_line: usize,
    /// Lines past the cap drained so far.
    drained: u64,
    done: bool,
}

/// Open a snapshot for reading only newline-terminated records within its frozen byte boundary.
pub fn read_snapshot(snapshot: &mut Snapshot) -> Result<Records<'_>, ScanError> {
    read_lines(snapshot, parse, vec![])
}

/// Open a snapshot as [`read_snapshot`] does, reading each line with `parse` into `buffer`,
/// which [`Records::into_buffer`] gives back for the next snapshot.
pub(crate) fn read_lines<T, P: FnMut(&[u8]) -> Option<T>>(
    snapshot: &mut Snapshot,
    parse: P,
    mut buffer: Vec<u8>,
) -> Result<Records<'_, P>, ScanError> {
    let file = Text::from(snapshot.file.as_str());
    let handle = open_snapshot(snapshot).map_err(|e| {
        let message = match e {
            OpenError::Missing | OpenError::Unopenable => "cannot open snapshotted transcript",
            OpenError::Uninspectable => "cannot inspect snapshotted transcript",
            OpenError::Changed => "transcript changed identity or shrank after snapshot",
        };
        ScanError::at(
            message,
            Location {
                file: file.clone(),
                line: 0,
            },
        )
    })?;
    buffer.resize(snapshot.bytes.min(CHUNK as u64) as usize, 0);
    Ok(Records {
        snapshot,
        parse,
        file,
        handle,
        position: 0,
        buffer,
        start: 0,
        end: 0,
        pending: Vec::new(),
        oversized: None,
        max_line: MAX_LINE,
        drained: 0,
        done: false,
    })
}

impl<P> Records<'_, P> {
    /// The open transcript, which is the snapshot's file.
    pub(crate) fn handle(&self) -> &std::fs::File {
        &self.handle
    }

    /// The read buffer, to reuse for another snapshot.
    pub(crate) fn into_buffer(self) -> Vec<u8> {
        self.buffer
    }

    fn fail(&mut self, message: &str) -> ScanError {
        self.done = true;
        ScanError::at(
            message,
            Location {
                file: self.file.clone(),
                line: self.snapshot.lines + 1,
            },
        )
    }
}

impl<T, P: FnMut(&[u8]) -> Option<T>> Iterator for Records<'_, P> {
    type Item = Result<(T, Location), ScanError>;

    fn next(&mut self) -> Option<Self::Item> {
        while !self.done {
            if self.start < self.end {
                let rest = &self.buffer[self.start..self.end];
                let newline = memchr::memchr(b'\n', rest);
                let part = &rest[..newline.unwrap_or(rest.len())];
                // A line past the cap is drained unread and unreadable; it could have
                // mentioned any feature, which then can't count as unused.
                if self.oversized.is_some() || self.pending.len() + part.len() > self.max_line {
                    let held = std::mem::take(&mut self.pending).len() as u64;
                    let so_far = self.oversized.unwrap_or(held);
                    self.oversized = Some(so_far + part.len() as u64);
                    match newline {
                        Some(index) => {
                            self.start += index + 1;
                            self.oversized = None;
                            self.snapshot.lines += 1;
                            self.snapshot.skipped_lines += 1;
                            self.snapshot.unreadable.unsearched();
                            self.drained += 1;
                        }
                        None => self.start = self.end,
                    }
                    continue;
                }
                let Some(index) = newline else {
                    self.pending.extend_from_slice(rest);
                    self.start = self.end;
                    continue;
                };
                let line = &rest[..index];
                let record = if self.pending.is_empty() {
                    let record = (self.parse)(line);
                    if record.is_none() {
                        self.snapshot.unreadable.observe(line);
                    }
                    record
                } else {
                    self.pending.extend_from_slice(line);
                    let record = (self.parse)(&self.pending);
                    if record.is_none() {
                        self.snapshot.unreadable.observe(&self.pending);
                    }
                    self.pending.clear();
                    record
                };
                self.start += index + 1;
                self.snapshot.lines += 1;
                match record {
                    Some(raw) => {
                        let location = Location {
                            file: self.file.clone(),
                            line: self.snapshot.lines,
                        };
                        return Some(Ok((raw, location)));
                    }
                    // Harnesses leave truncated or interleaved lines after crashes and concurrent writes.
                    None => self.snapshot.skipped_lines += 1,
                }
            } else if self.position >= self.snapshot.bytes {
                self.snapshot.deferred_bytes = self.oversized.unwrap_or(self.pending.len() as u64);
                self.done = true;
            } else {
                let wanted = (self.snapshot.bytes - self.position).min(self.buffer.len() as u64);
                match self.handle.read(&mut self.buffer[..wanted as usize]) {
                    Ok(0) => return Some(Err(self.fail("transcript shrank during scan"))),
                    Ok(read) => {
                        self.position += read as u64;
                        self.start = 0;
                        self.end = read;
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => {}
                    Err(_) => return Some(Err(self.fail("cannot read snapshotted transcript"))),
                }
            }
        }
        None
    }
}

/// Parse one line as strict UTF-8 JSON; non-objects are unreadable.
pub(crate) fn parse(line: &[u8]) -> Option<Map<String, Value>> {
    // A leading byte order mark is not part of the JSON.
    let line = line.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(line);
    let value = match serde_json::from_slice(line) {
        Ok(value) => value,
        Err(_) => {
            // Escaped lone surrogates are accepted, since JavaScript writers emit them for
            // truncated text. U+FFFD is what hashing such a string in UTF-8 sees anyway.
            let text = std::str::from_utf8(line).ok()?;
            serde_json::from_str(&replace_lone_surrogates(text)?).ok()?
        }
    };
    match value {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

/// Replace `\uD800`-`\uDFFF` escapes that are not part of a pair, or None when there are none.
fn replace_lone_surrogates(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let unit = |at: usize| -> Option<u16> {
        let digits = bytes.get(at..at + 6)?;
        if digits[0] != b'\\' || digits[1] != b'u' {
            return None;
        }
        u16::from_str_radix(std::str::from_utf8(&digits[2..]).ok()?, 16).ok()
    };
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut replaced = false;
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'\\' {
            index += 1;
            continue;
        }
        let Some(code) = unit(index) else {
            // Skip the escaped character so `\\u` is not read as an escape.
            index += 2;
            continue;
        };
        let high = (0xd800..0xdc00).contains(&code);
        let low = (0xdc00..0xe000).contains(&code);
        if high && unit(index + 6).is_some_and(|next| (0xdc00..0xe000).contains(&next)) {
            index += 12;
        } else if high || low {
            out.push_str(&text[copied..index]);
            out.push_str("\\ufffd");
            index += 6;
            copied = index;
            replaced = true;
        } else {
            index += 6;
        }
    }
    replaced.then(|| {
        out.push_str(&text[copied..]);
        out
    })
}

/// The kind of a subagent no record names.
pub const UNRECORDED: &str = "unrecorded";

/// Metadata established by earlier records of the same file.
/// Fields every structural event copies are shared, since a history holds millions of events.
struct Context {
    session: Text,
    agent: Agent,
    model: Option<Text>,
    provider: Option<Text>,
    client: Option<Text>,
    version: Option<Text>,
    turn: Option<Text>,
    trigger: Option<Text>,
    tier: Option<Text>,
    source: Option<Text>,
    cwd: Option<Text>,
    effort: Option<Text>,
    /// The context window Codex last recorded as usable.
    usable_window: Option<i64>,
    pricing: Option<Arc<Pricing>>,
    profiles: Profiles,
}

impl Context {
    /// Forget what earlier records established that prices a later one, except the last
    /// recorded provider: later Codex records rarely restate it, so forgetting it would leave
    /// the rest of the session unpriced.
    fn forget_pricing(&mut self) {
        self.model = None;
        self.tier = None;
        self.effort = None;
        self.usable_window = None;
        self.pricing = None;
    }
}

/// Replace `slot` only when the value changes, so unchanged records keep sharing one copy.
fn set(slot: &mut Option<Text>, value: Option<&str>) {
    if slot.as_deref() != value {
        *slot = value.map(Text::from);
    }
}

/// Per-file reading state.
struct FileState {
    context: Context,
    /// The last native session ids read for T3, and the session they were read in.
    native: Option<(String, Option<String>)>,
    subagent: bool,
    /// The raw Claude session ID that `context.session` was derived from.
    session_raw: Option<String>,
    previous_total: Option<Usage>,
    /// The model of the last pre-window Codex request kept; None before the first.
    earlier_model: Option<Option<Text>>,
    /// The thread total of the last pre-window Codex `token_usage_record`, which the
    /// `token_count` that follows it repeats.
    earlier_modern: Option<Usage>,
    /// A Claude subagent transcript's spawn metadata, read from the file beside it.
    spawn: Option<Spawn>,
}

/// What a Claude subagent's `agent-*.meta.json` records about its spawn, never its task.
#[derive(Clone, Debug, Default)]
struct Spawn {
    kind: Option<String>,
    built_in: Option<bool>,
    fork: bool,
    model: Option<String>,
    effort: Option<String>,
}

impl Spawn {
    /// Read the metadata beside a subagent transcript; an absent or unreadable file records nothing.
    fn read(transcript: &str) -> Self {
        let Some(stem) = transcript.strip_suffix(".jsonl") else {
            return Self::default();
        };
        let Some(meta) = crate::safe::read_regular_capped(
            format!("{stem}.meta.json"),
            crate::safe::MAX_CONFIG_BYTES,
        )
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok()) else {
            return Self::default();
        };
        let meta = object(&meta);
        Self {
            kind: label(member(meta, "agentType")),
            built_in: meta.get("isBuiltIn").and_then(Value::as_bool),
            fork: is_true(meta, "isFork"),
            model: label(member(meta, "model")),
            effort: label(member(meta, "effort")),
        }
    }
}

impl FileState {
    fn new(snapshot: &Snapshot, strings: &mut Interner) -> Self {
        let subagent = is_subagent(&snapshot.file);
        Self {
            context: Context {
                session: identity(&snapshot.file).into(),
                agent: match (snapshot.harness, subagent) {
                    (Harness::Claude, true) => Agent::Subagent,
                    (Harness::Claude, false) => Agent::Main,
                    (Harness::Codex, _) => Agent::Unknown,
                    (Harness::OpenCode | Harness::Antigravity, _) => {
                        unreachable!("OpenCode and Antigravity are read by their own modules")
                    }
                },
                model: None,
                provider: None,
                client: None,
                version: None,
                turn: None,
                trigger: None,
                tier: None,
                source: None,
                cwd: None,
                effort: None,
                usable_window: None,
                pricing: None,
                profiles: strings.profiles(&snapshot.profiles),
            },
            spawn: (subagent && snapshot.harness == Harness::Claude)
                .then(|| Spawn::read(&snapshot.file)),
            subagent,
            native: None,
            earlier_model: None,
            earlier_modern: None,
            session_raw: None,
            previous_total: None,
        }
    }
}

/// A structural event identified by its recorded string key, else by its file and line.
fn event(
    snapshot: &Snapshot,
    location: &Location,
    context: &Context,
    time: Millis,
    kind: EventKind,
    key: Option<&str>,
) -> StructuralEvent {
    let harness = snapshot.harness.as_str();
    let kind_text = kind_name(kind);
    let id = match key {
        Some(key) => digest(&format!("{harness}:{kind_text}:{key}")),
        None => digest(&format!(
            "{harness}:{kind_text}:{}:{}",
            snapshot.file, location.line
        )),
    };
    StructuralEvent {
        id,
        origins: Origins::One(Origin {
            session: context.session.clone(),
            location: location.clone(),
        }),
        time,
        kind,
        location: location.clone(),
        request: None,
        tool_id: None,
        settings: Settings::default(),
        idle_attribution: IdleAttribution::Unknown,
        shell: None,
        file: None,
        bytes: None,
        meta: EventMeta {
            harness: snapshot.harness,
            session: context.session.clone(),
            profiles: context.profiles.clone(),
            model: context.model.clone(),
            version: context.version.clone(),
            client: context.client.clone(),
            cwd: context.cwd.clone(),
            trigger: None,
            pre_tokens: None,
            post_tokens: None,
            usable_window: context.usable_window,
            tool: None,
            t3: None,
            thread: None,
            pricing: context.pricing.clone(),
        }
        .into(),
    }
}

/// A measured request named by an opaque identity.
fn request(
    snapshot: &Snapshot,
    location: &Location,
    context: &Context,
    time: Millis,
    identity: String,
) -> Request {
    Request {
        evidence: RequestEvidence::Measured,
        id: format!("{}:{identity}", snapshot.harness.as_str()).into(),
        time,
        end_time: time,
        reference: None,
        turn: context.turn.clone(),
        parts: vec![],
        locations: Few::One(location.clone()),
        t3: None,
        meta: RequestMeta {
            harness: snapshot.harness,
            session: context.session.clone(),
            agent: context.agent,
            mode: None,
            model: context.model.clone(),
            provider: context.provider.clone(),
            api: match snapshot.harness {
                Harness::Claude => Api::Messages,
                Harness::Codex => Api::Responses,
                Harness::OpenCode | Harness::Antigravity => {
                    unreachable!("OpenCode and Antigravity are read by their own modules")
                }
            },
            source: context.source.clone(),
            trigger: context.trigger.clone(),
            version: context.version.clone(),
            client: context.client.clone(),
            cwd: context.cwd.clone(),
            effort: context.effort.clone(),
            server_tools: None,
            profiles: context.profiles.clone(),
            attempt: None,
            reply_tier: None,
            requested_speed: Some(RequestedSpeed {
                tier: context.tier.clone(),
                speed: None,
            }),
            requested_ttl: None,
            issues: vec![],
        }
        .into(),
    }
}

/// `[...new Set([...target, ...items])]` for the few issues a record carries.
///
/// Targets are built duplicate-free, so appending unseen items gives the same order.
fn union(target: &mut Vec<Text>, items: Vec<Text>) {
    for item in items {
        if !target.contains(&item) {
            target.push(item);
        }
    }
}

/// A parsed file location, used when a record has no usable identity.
fn line_key(snapshot: &Snapshot, location: &Location) -> String {
    format!("{}:{}", snapshot.file, location.line)
}

/// A compaction lineage link; conflicting copies leave the record unlinked.
#[derive(PartialEq, serde::Serialize, serde::Deserialize)]
struct Link {
    parent: Option<Key>,
    boundary: Option<Id>,
}

/// Requests in first-seen order, and each one's position by id, so the scan can take the
/// list without copying it.
#[derive(Default)]
struct Requests {
    list: Vec<Request>,
    ids: HashMap<Text, usize>,
    /// What the list counts to so far, when a progress line shows it.
    tally: Option<Tally>,
}

/// Each event's position by id without a second copy of the id: a position is found by the
/// id's hash and confirmed against the event, and ids sharing a hash fall back to a map.
#[derive(Default)]
struct EventIndex {
    hasher: foldhash::fast::RandomState,
    by_hash: HashMap<u64, usize>,
    collisions: HashMap<Id, usize>,
}

impl EventIndex {
    fn get(&self, events: &[StructuralEvent], id: &Id) -> Option<usize> {
        match self.by_hash.get(&self.hasher.hash_one(id)) {
            Some(&index) if events[index].id == *id => Some(index),
            Some(_) => self.collisions.get(id).copied(),
            None => None,
        }
    }

    /// Record a new event's position; its id must not be indexed yet.
    fn insert(&mut self, id: &Id, index: usize) {
        match self.by_hash.entry(self.hasher.hash_one(id)) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(index);
            }
            std::collections::hash_map::Entry::Occupied(_) => {
                self.collisions.insert(id.clone(), index);
            }
        }
    }
}

/// What an API request record adds to the requests that answer it.
struct RefFacts {
    source: Option<Text>,
    effort: Option<Text>,
    attempt: Option<Attempt>,
    requested_speed: Option<RequestedSpeed>,
    time: Millis,
    profiles: Profiles,
}

impl RefFacts {
    fn of(r: &Request) -> Self {
        Self {
            source: r.source.clone(),
            effort: r.effort.clone(),
            attempt: r.attempt.clone(),
            requested_speed: r.requested_speed.clone(),
            time: r.time,
            profiles: r.profiles.clone(),
        }
    }
}

/// The last API request record read for one reference.
enum Ref {
    /// No request answers it yet, so it may become a request itself.
    Pending(Box<Request>),
    /// A request answers it, so only what the record adds to that request is kept.
    Linked(RefFacts),
}

impl Ref {
    fn profiles(&self) -> &Profiles {
        match self {
            Ref::Pending(r) => &r.profiles,
            Ref::Linked(facts) => &facts.profiles,
        }
    }
}

/// API request records by reference, and the references stored requests answer.
#[derive(Default)]
struct Refs {
    records: IndexMap<Text, Ref>,
    answered: HashSet<Text>,
}

impl Refs {
    /// Keep the latest record for `reference`, reduced once a request answers it.
    fn record(&mut self, reference: Text, r: Request) {
        let record = if self.answered.contains(&reference) {
            Ref::Linked(RefFacts::of(&r))
        } else {
            Ref::Pending(Box::new(r))
        };
        self.records.insert(reference, record);
    }

    /// Note that a stored request answers `reference`.
    fn answer(&mut self, reference: Option<Text>) {
        let Some(reference) = reference else { return };
        if let Some(record) = self.records.get_mut(&reference)
            && let Ref::Pending(r) = record
        {
            let facts = RefFacts::of(r);
            *record = Ref::Linked(facts);
        }
        self.answered.insert(reference);
    }
}

impl Requests {
    #[cfg(test)]
    fn get(&self, id: &str) -> Option<&Request> {
        self.ids.get(id).map(|&index| &self.list[index])
    }
}

/// State shared across every file of one scan.
struct Reader {
    since: Option<Millis>,
    exposure: ExposureCollector,
    native_ids: NativeIds,
    strings: Interner,
    requests: Requests,
    // Events in arrival order, and each one's position by id.
    events: Vec<StructuralEvent>,
    event_ids: EventIndex,
    // Only explicit compaction lineage can connect a notice to its boundary.
    // Ordinary messages stop the walk; a missing parent is not a historical match.
    compact_parents: HashMap<Key, Option<Link>>,
    notice_parents: HashMap<Id, HashSet<Option<Key>>>,
    refs: Refs,
    issues: IndexSet<Text>,
    modern_totals: HashSet<String>,
    legacy: Vec<(Request, String)>,
    subagents: IndexMap<Text, Subagent>,
    earlier: Vec<Request>,
    sessions: Sessions,
    /// Each Antigravity MCP server, skill and rule file, with its window's uses.
    antigravity: Vec<crate::antigravity::Feature>,
    /// Under `--defaults`, each OpenCode session directory's project files as they really
    /// are, whose switches reach a profile only once T3 has settled who ran its requests.
    opencode_projects: HashMap<String, Vec<crate::opencode::Layer>>,
}

/// Per-transcript reading: what a transcript's own records establish, which never depends on
/// another transcript. Its effects on the cross-transcript state wait in `effects`.
struct Normalizer {
    since: Option<Millis>,
    /// Keep records before `since` too, as [`Reach::Replay`] reads them.
    replay: bool,
    /// Whether T3 joins its metadata on native ids, which are read only then.
    t3: bool,
    exposure: ExposureReader,
    /// Whether the cache keeps the current transcript's effects.
    keep: bool,
    /// Shares each transcript's profiles and, when kept, its records' metadata.
    strings: Interner,
    effects: Vec<Effect>,
}

/// One change a transcript's records make to what the scan holds across transcripts, in
/// record order. A transcript's effects come from its own bytes alone, so applying them
/// again in discovery order rebuilds what reading it would have.
#[derive(serde::Serialize, serde::Deserialize)]
enum Effect {
    Issue(Text),
    Request(Request, bool),
    Event(StructuralEvent),
    /// An API request record by its reference.
    Ref(Text, Request, bool),
    Spawned(Subagent),
    /// A type a subagent's records name, which fills only one its metadata left unrecorded.
    SubagentKind(Text, String),
    CompactParent(Key, Link),
    NoticeParent(Id, Option<Key>),
    ModernTotal(String),
    Earlier(Request),
    Legacy(Request, String),
    Session(crate::sessions::Record),
    Native(crate::t3::Native),
    Exposure(crate::exposure::Effect),
}

impl Reader {
    /// The request held under `id`.
    fn request(&self, id: &Text) -> Option<&Request> {
        let index = *self.requests.ids.get(id)?;
        Some(&self.requests.list[index])
    }

    /// Whether what a transcript's effects read from earlier transcripts still holds.
    fn holds(&self, lookups: &crate::exposure::Lookups) -> bool {
        self.exposure.holds(lookups)
            && lookups
                .replies
                .iter()
                .all(|(id, prior)| self.request(id) == prior.as_ref())
    }

    /// Apply one transcript effect to what every transcript read so far holds.
    fn apply(&mut self, file: &Text, effect: Effect) {
        match effect {
            Effect::Issue(issue) => {
                self.issues.insert(issue);
            }
            Effect::Request(r, copied) => {
                if r.harness == Harness::Claude {
                    let prior = self
                        .requests
                        .ids
                        .get(&r.id)
                        .map(|&i| &self.requests.list[i]);
                    self.sessions.occurrence(&r, copied, prior);
                }
                self.add(r);
            }
            Effect::Event(e) => self.add_event(e),
            Effect::Ref(reference, mut pending, copied) => {
                let prior = match self.refs.records.get(&reference) {
                    Some(Ref::Pending(r)) => Some(r.as_ref()),
                    _ => None,
                };
                self.sessions.occurrence(&pending, copied, prior);
                if let Some(prior) = self.refs.records.get(&reference) {
                    pending.profiles = self.strings.union(prior.profiles(), &pending.profiles);
                }
                self.strings.request(&mut pending);
                self.refs.record(reference, pending);
            }
            Effect::Spawned(subagent) => self.spawned(subagent),
            Effect::SubagentKind(session, kind) => {
                if let Some(known) = self.subagents.get_mut(&session)
                    && known.kind == UNRECORDED
                {
                    known.kind = kind;
                }
            }
            Effect::CompactParent(record, link) => match self.compact_parents.get_mut(&record) {
                Some(existing) if existing.as_ref() != Some(&link) => *existing = None,
                _ => {
                    self.compact_parents.insert(record, Some(link));
                }
            },
            Effect::NoticeParent(notice, parent) => {
                self.notice_parents
                    .entry(notice)
                    .or_default()
                    .insert(parent);
            }
            Effect::ModernTotal(total) => {
                self.modern_totals.insert(total);
            }
            Effect::Earlier(mut r) => {
                self.strings.request(&mut r);
                self.earlier.push(r);
            }
            Effect::Legacy(mut r, total) => {
                self.strings.request(&mut r);
                self.legacy.push((r, total));
            }
            Effect::Session(record) => self.sessions.observe(file, record),
            Effect::Native(native) => self.native_ids.apply(native),
            Effect::Exposure(effect) => self.exposure.apply(file, effect),
        }
    }
}

impl Reader {
    /// Record a subagent session once; a later copy can only name a type the first left unrecorded.
    fn spawned(&mut self, mut subagent: Subagent) {
        subagent.session = self.strings.text(&subagent.session);
        self.strings.share(&mut subagent.parent);
        match self.subagents.get_mut(&subagent.session) {
            Some(known) if known.kind == UNRECORDED => {
                known.kind = subagent.kind;
                known.native = subagent.native;
            }
            Some(_) => {}
            None => {
                self.subagents.insert(subagent.session.clone(), subagent);
            }
        }
    }

    /// Bring `reading`'s counts up to date with the requests read so far, priced at `catalog`
    /// when it has loaded.
    fn count(&mut self, reading: &Reading, catalog: Option<&Catalog>, profiles: &[Profile]) {
        let Some(tally) = &mut self.requests.tally else {
            return;
        };
        let counts = tally.count(
            &mut self.requests.list,
            &Basis {
                since: self.since,
                subagents: &self.subagents,
                profiles: Some(profiles),
                catalog,
            },
        );
        *reading
            .counts
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(counts);
    }

    /// Read every OpenCode database once, as the profiles that share it.
    fn opencode(
        &mut self,
        profiles: &mut [Profile],
        options: &crate::discovery::DiscoveryOptions,
        native: &mut crate::t3::NativeIds,
        exposure: &mut ExposureReader,
    ) -> Result<(), ScanError> {
        let mut databases: IndexMap<String, Vec<String>> = IndexMap::default();
        for p in profiles.iter().filter(|p| p.harness == Harness::OpenCode) {
            for history in &p.histories {
                databases
                    .entry(history.clone())
                    .or_default()
                    .push(p.id.clone());
            }
        }
        for (file, ids) in databases {
            let history = crate::opencode::read(&file, &ids)?;
            for issue in &history.issues {
                self.issues.insert(issue.clone().into());
            }
            let file: Text = file.into();
            for session in &history.sessions {
                self.sessions.recorded(Harness::OpenCode, session, &file);
                native.opencode(&session.key, &session.id, session.parent.as_deref());
            }
            // The project files each session's directory reads. A server one declares replaces
            // the global one there, and a skill rule one sets follows the global ones, so a
            // switch in the global file would not reach either.
            let mut projects: HashMap<&str, Vec<crate::opencode::Server>> = HashMap::default();
            let mut unresolved: Vec<&str> = vec![];
            let mut reallowed = false;
            // Each project's files, which sit between the global ones and the shell's inline
            // config for the Anthropic cache lifetime and warming.
            let mut project_files: HashMap<&str, Vec<crate::opencode::Layer>> = HashMap::default();
            for cwd in history.sessions.iter().filter_map(|s| s.cwd.as_deref()) {
                if projects.contains_key(cwd) || unresolved.contains(&cwd) {
                    continue;
                }
                // Each file is read once: `--defaults` pretends its switches away, and what it
                // really leaves off is kept beside it.
                let layers = crate::opencode::project_files(cwd)
                    .and_then(|files| crate::opencode::real_layers(&files))
                    .map(|real| match options.defaults {
                        false => real,
                        true => {
                            let pretended = real
                                .iter()
                                .map(|l| crate::opencode::Layer {
                                    config: crate::opencode::pretended(l.config.clone()),
                                    file: l.file.clone(),
                                })
                                .collect();
                            self.opencode_projects.insert(cwd.into(), real);
                            pretended
                        }
                    });
                match layers {
                    Ok(layers) => {
                        reallowed |= layers.iter().any(|l| crate::opencode::reallows(&l.config));
                        // A project's declaration replaces the global one by name.
                        let declared = crate::opencode::project_servers(&layers)
                            .into_iter()
                            .map(|(_, s)| s)
                            .collect();
                        projects.insert(cwd, declared);
                        project_files.insert(cwd, layers);
                    }
                    Err(_) => unresolved.push(cwd),
                }
            }
            // Where each session sent straight to Anthropic ran, which sets the cache lifetime
            // and warming it ran with.
            let anthropic: HashSet<&str> = history
                .requests
                .iter()
                .filter(|r| crate::opencode::anthropic(r))
                .map(|r| &*r.session)
                .collect();
            let anthropic_dirs: IndexSet<Option<&str>> = history
                .sessions
                .iter()
                .filter(|s| anthropic.contains(&*s.key))
                .map(|s| s.cwd.as_deref())
                .collect();
            for cwd in &unresolved {
                self.issues.insert(
                    format!(
                        "OpenCode project settings under {cwd} could not be read, so OpenCode's MCP servers and skills there offer no switch"
                    )
                    .into(),
                );
            }
            let global: Vec<String> = profiles
                .iter()
                .filter(|p| ids.contains(&p.id))
                .flat_map(|p| crate::opencode::declared(&p.mcp_servers))
                .map(|s| s.name)
                .collect();
            let managed_servers = crate::opencode::managed_server_states(options);
            let denied: HashSet<String> = profiles
                .iter()
                .filter(|p| ids.contains(&p.id))
                .flat_map(|p| p.policy_off.iter())
                .filter_map(|(_, control)| {
                    crate::opencode::feature(control).and_then(|(kind, name)| {
                        (kind == crate::model::ContextKind::McpServer).then(|| name.to_string())
                    })
                })
                .collect();
            let policy_denied: Vec<(String, crate::model::Control)> = profiles
                .iter()
                .filter(|p| ids.contains(&p.id))
                .flat_map(|p| p.policy_off.iter())
                .filter(|(_, control)| control.path.first().is_some_and(|key| key == "policies"))
                .map(|(file, control)| (file.clone(), control.clone()))
                .collect();
            let denied_by_policy = |name: &str| {
                policy_denied.iter().any(|(file, control)| {
                    crate::opencode::feature(control).is_some_and(|(kind, _)| {
                        kind == crate::model::ContextKind::McpServer
                            && crate::opencode::policy_file_covers(file, control, name)
                    })
                })
            };
            for p in profiles.iter_mut().filter(|p| ids.contains(&p.id)) {
                if !unresolved.is_empty() {
                    p.mcp_servers.clear();
                } else {
                    p.mcp_servers.retain(|entry| {
                        crate::opencode::declared(std::slice::from_ref(entry))
                            .iter()
                            .all(|s| !projects.values().flatten().any(|n| n.name == s.name))
                    });
                }
                // A project that changes the Anthropic cache lifetime, or the file that sets
                // it, runs at its own, which no global edit reaches; warming left on where a
                // session ran pings it at times no replay prices. An unreadable project may
                // do either. The profile's own stack carries the environment it runs with,
                // such as a T3 instance's.
                let stacks = || {
                    anthropic_dirs.iter().map(|cwd| match cwd {
                        Some(cwd) => project_files.get(cwd).map(Vec::as_slice),
                        None => Some(&[][..]),
                    })
                };
                let (varies, warms) = p.cache_stack.as_ref().map_or((false, false), |cache| {
                    (
                        stacks().any(|l| l.is_none_or(|l| cache.ttl_varies(l))),
                        stacks().any(|l| l.is_none_or(|l| cache.warms(l))),
                    )
                });
                if varies {
                    p.ttl.main.varies = true;
                    p.ttl.subagent.varies = true;
                }
                if warms {
                    p.settings.insert(
                        crate::opencode::WARMING.into(),
                        crate::model::Scalar::Bool(true),
                    );
                } else {
                    p.settings.shift_remove(crate::opencode::WARMING);
                }
                if reallowed || !unresolved.is_empty() {
                    p.settings.insert(
                        crate::opencode::REALLOWED.into(),
                        crate::model::Scalar::Bool(true),
                    );
                }
            }
            // The servers each session could call: the global ones its project leaves alone,
            // and those its project declares switched on.
            let servers: HashMap<Text, Vec<String>> = history
                .sessions
                .iter()
                .map(|s| {
                    let own: &[crate::opencode::Server] = s
                        .cwd
                        .as_deref()
                        .and_then(|cwd| projects.get(cwd))
                        .map_or(&[], Vec::as_slice);
                    let kept = global
                        .iter()
                        .filter(|name| own.iter().all(|o| o.name != **name))
                        .cloned();
                    let enabled = own
                        .iter()
                        .filter(|o| {
                            managed_servers.get(&o.name).copied().unwrap_or(o.enabled)
                                && !denied.contains(&o.name)
                                && !denied_by_policy(&o.name)
                        })
                        .map(|o| o.name.clone());
                    (s.key.clone(), kept.chain(enabled).collect())
                })
                .collect();
            exposure.opencode(&file, &ids, &servers, &history);
            for effect in exposure.effects.drain(..) {
                self.exposure.apply(&file, effect);
            }
            for subagent in history.subagents {
                self.spawned(subagent);
            }
            for r in history.requests {
                self.add(r);
            }
        }
        Ok(())
    }

    /// Read every Antigravity root's transcripts once, as the profiles that read it, and for a
    /// report, given `--defaults`, the MCP servers, skills, rule files and custom agents each
    /// root offers, the agents into its profiles' controls. A T3 instance's root is its own,
    /// so its sessions need no join to T3's threads.
    fn antigravity(
        &mut self,
        profiles: &mut [Profile],
        home: &str,
        snapshots: &mut Vec<Snapshot>,
        report: Option<bool>,
        conversations: Option<(&[String], bool)>,
    ) -> Result<(), ScanError> {
        // Each root's transcripts, every Gemini directory a path its profiles were selected by sits
        // in, and the profiles that read it.
        type Root<'a> = (&'a [String], IndexSet<String>, Vec<String>);
        let mut roots: IndexMap<&str, Root<'_>> = IndexMap::default();
        for p in profiles
            .iter()
            .filter(|p| p.harness == Harness::Antigravity)
        {
            let entry = roots
                .entry(&p.root)
                .or_insert_with(|| (&p.histories, IndexSet::default(), vec![]));
            let homes = p
                .aliases
                .iter()
                .map(|a| crate::discovery::dirname(a).to_string());
            entry.1.extend(homes);
            entry.2.push(p.id.clone());
        }
        let mut agents: Vec<(Vec<String>, crate::model::AgentControls)> = vec![];
        // Each root's newest run version, for its profiles once the roots are read.
        let mut newest: Vec<(String, Option<Text>)> = vec![];
        for (root, (files, homes, ids)) in roots {
            let homes: Vec<String> = homes.into_iter().collect();
            let history =
                crate::antigravity::read(root, files, &ids, report.is_some(), conversations)?;
            newest.push((root.to_string(), history.newest.clone()));
            // Only a report lists the features; a session export reads no settings.
            if let Some(defaults) = report {
                let at = crate::antigravity::Inventory {
                    root,
                    homes: &homes,
                    user_home: home,
                    profiles: &ids,
                    since: self.since,
                    defaults,
                };
                let (features, controls) = crate::antigravity::features(&at, &history)?;
                self.antigravity.extend(features);
                agents.push((ids, controls));
            }
            self.sessions.antigravity_links(history.links);
            for (session, file) in &history.sessions {
                self.sessions.recorded(Harness::Antigravity, session, file);
            }
            for subagent in history.subagents {
                self.spawned(subagent);
            }
            for r in history.requests {
                self.add(r);
            }
            for e in history.events {
                self.add_event(e);
            }
            snapshots.extend(history.snapshots);
        }
        // Antigravity's agent controls are only these files, which `subagents::discover`
        // reads after the transcripts.
        for (ids, controls) in agents {
            for p in profiles.iter_mut().filter(|p| ids.contains(&p.id)) {
                p.agents.clone_from(&controls);
            }
        }
        for p in profiles.iter_mut() {
            if let Some((_, version)) = newest.iter().find(|(root, _)| *root == p.root) {
                if let Some(agy) = p.compaction.antigravity.as_mut() {
                    agy.newest = version.clone();
                }
                if let Some(effort) = p.effort.as_mut() {
                    crate::antigravity::gate_effort(effort, version.as_deref());
                }
            }
        }
        Ok(())
    }

    fn add(&mut self, mut r: Request) -> &Request {
        self.strings.request(&mut r);
        let (index, answered) = add(&mut self.requests, &mut self.strings, r);
        self.refs.answer(answered);
        &self.requests.list[index]
    }

    fn add_event(&mut self, mut e: StructuralEvent) {
        match self.event_ids.get(&self.events, &e.id) {
            Some(index) => {
                let previous = &mut self.events[index];
                let profiles = self.strings.union(&previous.profiles, &e.profiles);
                if !Arc::ptr_eq(&profiles, &previous.profiles) {
                    previous.profiles = profiles;
                    self.strings.event_meta(&mut previous.meta);
                }
                for origin in &mut e.origins {
                    origin.session = self.strings.text(&origin.session);
                }
                previous.origins.extend(e.origins);
            }
            None => {
                self.strings.event(&mut e);
                self.event_ids.insert(&e.id, self.events.len());
                self.events.push(e);
            }
        }
    }
}

/// One record of a transcript being read, and where it is.
struct RecordAt<'a> {
    snapshot: &'a Snapshot,
    raw: &'a Map<String, Value>,
    location: &'a Location,
    time: Option<Millis>,
}

/// Apply one effect, keeping it for the transcript's entry; an effect the entry can't encode
/// drops the entry.
fn emit(reader: &mut Reader, kept: &mut Option<Encoder>, file: &Text, effect: Effect) {
    if let Some(encoder) = kept
        && encoder.push(&effect).is_err()
    {
        *kept = None;
    }
    reader.apply(file, effect);
}

/// A speculative file sees no earlier files. It needs only its own merged replies to
/// price later records. A streaming file applies each record to the live scan immediately.
enum Destination<'a, 'p> {
    Buffer(&'a ExposureCollector, &'a mut Requests),
    Stream(
        &'a mut Reader,
        &'a mut Option<Encoder>,
        &'a mut Progress<'p>,
    ),
}

struct Progress<'a> {
    reading: Option<&'a Reading>,
    profiles: &'a [Profile],
    finished: u64,
    pace: Pace,
}

impl Progress<'_> {
    fn update(&mut self, reader: &mut Reader, position: u64) {
        let Some(reading) = self.reading else { return };
        reading
            .read
            .store(self.finished + position, Ordering::Relaxed);
        let now = Instant::now();
        let catalog = reading.catalog.get();
        #[cfg(not(test))]
        let every_record = false;
        #[cfg(test)]
        let every_record = reading.every_record;
        if every_record || self.pace.due(now, catalog.is_some()) {
            reader.count(reading, catalog, self.profiles);
            self.pace.counted(now, Instant::now(), catalog.is_some());
        }
    }
}

impl Normalizer {
    fn new(options: &evidence::Reading, profiles: &[Profile]) -> Self {
        let mut exposure = ExposureReader::new(options.since);
        exposure.roots(profiles);
        Self {
            since: options.since,
            replay: options.replay,
            t3: options.t3,
            exposure,
            keep: false,
            strings: Interner::default(),
            effects: vec![],
        }
    }

    fn flush(&mut self, reader: &mut Reader, kept: &mut Option<Encoder>, file: &Text) {
        for effect in self.effects.drain(..) {
            emit(reader, kept, file, effect);
        }
    }

    /// A Claude reply prices later records with its merged billing. Keep the original
    /// effect in the same position regardless of where the merge takes place.
    fn reply<'r>(
        &mut self,
        dest: &'r mut Destination<'_, '_>,
        file: &Text,
        r: Request,
        copied: bool,
    ) -> &'r Request {
        let id = r.id.clone();
        self.stage(dest, r, copied);
        match dest {
            Destination::Buffer(_, replies) => &replies.list[replies.ids[&id]],
            Destination::Stream(reader, kept, _) => {
                self.flush(reader, kept, file);
                reader.request(&id).expect("an applied request is held")
            }
        }
    }

    /// Queue a request a later reply in this transcript can merge into, recording what the
    /// scan held under its id before this transcript's own copies reached it.
    fn stage(&mut self, dest: &mut Destination<'_, '_>, mut r: Request, copied: bool) {
        if self.keep {
            self.strings.request(&mut r);
        }
        let prior = self.exposure.lookups.replies.entry(r.id.clone());
        match dest {
            Destination::Buffer(_, replies) => {
                // Even an uncached result depends on this id being new to the scan.
                prior.or_insert(None);
                self.effects.push(Effect::Request(r.clone(), copied));
                add(replies, &mut self.strings, r);
            }
            Destination::Stream(reader, kept, _) => {
                if kept.is_some() {
                    prior.or_insert_with(|| reader.request(&r.id).cloned());
                }
                self.effects.push(Effect::Request(r, copied));
            }
        }
    }

    // Shared within a transcript the cache keeps, so its entry stores each shared value once.
    fn add(&mut self, mut r: Request) {
        if self.keep {
            self.strings.request(&mut r);
        }
        self.effects.push(Effect::Request(r, false));
    }

    fn add_event(&mut self, mut e: StructuralEvent) {
        if self.keep {
            self.strings.event(&mut e);
        }
        self.effects.push(Effect::Event(e));
    }

    fn spawned(&mut self, subagent: Subagent) {
        self.effects.push(Effect::Spawned(subagent));
    }

    /// Keep a pre-window Codex request, without usage, when it starts its transcript or changes
    /// its model: subagent attribution needs a run's start and its parent's model at spawn.
    /// `recorded` is the model the request's own record names, over the turn's.
    fn earlier(
        &mut self,
        snapshot: &Snapshot,
        file: &mut FileState,
        location: &Location,
        time: Option<Millis>,
        recorded: Option<Text>,
    ) {
        let Some(time) = time else { return };
        let model = recorded.or_else(|| file.context.model.clone());
        if file.earlier_model.as_ref() == Some(&model) {
            return;
        }
        file.earlier_model = Some(model.clone());
        let mut r = request(snapshot, location, &file.context, time, String::new());
        r.model = model;
        r.requested_speed = None;
        self.effects.push(Effect::Earlier(r));
    }

    fn consume(
        &mut self,
        dest: &mut Destination<'_, '_>,
        snapshot: &Snapshot,
        file: &mut FileState,
        raw: &Map<String, Value>,
        location: &Location,
    ) -> Result<(), ScanError> {
        let time = timestamp(member(raw, "timestamp"));
        let selected = match (time, self.since) {
            (Some(time), Some(since)) => time >= since,
            _ => true,
        };
        let shared = match dest {
            Destination::Buffer(shared, _) => *shared,
            Destination::Stream(reader, ..) => &reader.exposure,
        };
        let observed = self.exposure.observe(raw, snapshot, location, shared);
        self.effects
            .extend(self.exposure.effects.drain(..).map(Effect::Exposure));
        if let Err(error) = observed {
            if selected {
                return Err(error);
            }
            self.exposure.invalidate();
            self.effects.push(Effect::Issue(
                "invalid pre-window component metadata; subsequent exposure is incomplete".into(),
            ));
        }
        let retained = selected || self.replay;
        let read = match snapshot.harness {
            Harness::Claude => {
                let at = RecordAt {
                    snapshot,
                    raw,
                    location,
                    time,
                };
                self.claude(dest, file, at, retained)
            }
            Harness::Codex => self.codex(snapshot, file, raw, location, time, retained),
            Harness::OpenCode | Harness::Antigravity => {
                unreachable!("OpenCode and Antigravity are read by their own modules")
            }
        };
        if let Err(error) = read {
            // Only a replay keeps records before the window; any other scan fails on one.
            if selected || !self.replay {
                return Err(error);
            }
            // A record with no time is selected, so this one has a time.
            let time = time.expect("a record before the window has a time");
            let mut r = request(
                snapshot,
                location,
                &file.context,
                time,
                identity(&line_key(snapshot, location)),
            );
            r.parts = vec![part(&Map::new(), None, PartKind::Unknown)?];
            r.evidence = RequestEvidence::Unknown;
            r.issues
                .push("pre-window record is invalid; cache predecessor remains unknown".into());
            // A later reply naming this record's location shares its id.
            self.stage(dest, r, copied_prefix(raw));
        }
        self.effects.push(Effect::Session(Record {
            session: file.context.session.clone(),
            subagent: file.subagent,
            cwd: file.context.cwd.clone(),
            time,
            selected,
            names: Names::of(raw, snapshot.harness),
        }));
        if self.t3
            && let Some(mut native) = Native::of(raw, snapshot.harness, &file.context.session)
            && !native.repeats(&mut file.native)
        {
            self.effects.push(Effect::Native(native));
        }
        Ok(())
    }

    fn claude(
        &mut self,
        dest: &mut Destination<'_, '_>,
        file: &mut FileState,
        at: RecordAt,
        selected: bool,
    ) -> Result<(), ScanError> {
        let RecordAt {
            snapshot,
            raw,
            location,
            time,
        } = at;
        let subagent = file.subagent;
        let context = &mut file.context;
        if let Some(cwd) = string(raw, "cwd")
            && crate::safe::is_absolute(cwd)
        {
            set(&mut context.cwd, Some(cwd));
        }
        if let Some(value) = raw.get("sessionId") {
            let session = value
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ScanError::new("missing request or session identity"))?;
            // Hashing every record's session would dominate reading; it rarely changes.
            if file.session_raw.as_deref() != Some(session) {
                let opaque = identity(session);
                context.session = if subagent {
                    let name = snapshot.file.rsplit(['/', '\\']).next().unwrap_or_default();
                    identity(&format!("{opaque}:{name}"))
                } else {
                    opaque.clone()
                }
                .into();
                file.session_raw = Some(session.to_string());
                if let Some(spawn) = file.spawn.clone() {
                    self.spawned(Subagent {
                        harness: Harness::Claude,
                        session: context.session.clone(),
                        parent: Some(opaque.into()),
                        kind: spawn.kind.unwrap_or_else(|| UNRECORDED.into()),
                        built_in: spawn.built_in,
                        fork: spawn.fork,
                        native: false,
                        model: spawn.model,
                        effort: spawn.effort,
                    });
                }
            }
        }
        // Transcripts without a metadata file still name their agent type on records.
        if file.spawn.as_ref().is_some_and(|s| s.kind.is_none())
            && let Some(kind) = label(member(raw, "attributionAgent")).or_else(|| {
                string(raw, "querySource")
                    .and_then(|s| s.strip_prefix("agent:builtin:"))
                    .and_then(|kind| label(&Value::from(kind)))
            })
        {
            self.effects
                .push(Effect::SubagentKind(context.session.clone(), kind));
        }
        if let Some(version) = label(member(raw, "version")) {
            set(&mut context.version, Some(&version));
        }
        if let Some(client) = label(member(raw, "entrypoint")) {
            set(&mut context.client, Some(&client));
        }
        let kind = string(raw, "type");
        let uuid = string(raw, "uuid");
        let parent = string(raw, "parentUuid");
        if uuid == Some("") || parent == Some("") {
            return Err(ScanError::new("missing request or session identity"));
        }
        let compact_boundary = kind == Some("system") && is(raw, "subtype", "compact_boundary");
        if let Some(uuid) = uuid
            && (is_true(raw, "isCompactSummary") || kind == Some("attachment") || compact_boundary)
        {
            let record = lineage(&context.session, uuid);
            let link = Link {
                parent: parent.map(|parent| lineage(&context.session, parent)),
                boundary: (kind == Some("system"))
                    .then(|| digest(&format!("claude:compaction:{uuid}"))),
            };
            self.effects.push(Effect::CompactParent(record, link));
        }
        if kind == Some("api-request") {
            let time = time.ok_or_else(|| ScanError::new("missing request timestamp"))?;
            let recorded = string(raw, "id").filter(|s| !s.is_empty());
            let reference = match recorded {
                None if !selected => identity(&line_key(snapshot, location)),
                _ => id(member(raw, "id"))?,
            };
            let mut pending = request(snapshot, location, context, time, reference.clone());
            let reference = Text::from(reference);
            pending.reference = recorded.map(|_| reference.clone());
            pending.agent = if is_true(raw, "isSidechain") || subagent {
                Agent::Subagent
            } else {
                Agent::Main
            };
            pending.source = text(member(raw, "querySource"));
            let params = nested(raw, "params");
            pending.model = text(member(params, "model"));
            pending.effort = text(member(nested(params, "output_config"), "effort"));
            pending.attempt = Some(Attempt {
                max_output_tokens: match count(params.get("max_tokens")) {
                    Ok(budget) => budget,
                    Err(error) if selected => return Err(error),
                    Err(_) => {
                        pending.issues.push(
                            "pre-window output budget is invalid; no budget estimate retained"
                                .into(),
                        );
                        None
                    }
                },
            });
            pending.requested_speed = Some(RequestedSpeed {
                tier: text(member(params, "service_tier")),
                speed: text(member(params, "speed")),
            });
            // Attempt parameters are requested, not proof of the billed tier/speed.
            pending.parts = vec![BillingPart {
                kind: PartKind::Message,
                model: pending.model.clone(),
                usage: Usage::default(),
                tier: None,
                speed: None,
                geo: text(member(params, "inference_geo")),
            }];
            pending.evidence = RequestEvidence::Unknown;
            pending.issues.push(NO_LINKED_USAGE.into());
            if self.keep {
                self.strings.request(&mut pending);
            }
            self.effects
                .push(Effect::Ref(reference, pending, copied_prefix(raw)));
            return Ok(());
        }
        let assistant = kind == Some("assistant") && !is_true(raw, "isApiErrorMessage");
        let notice = kind == Some("system")
            && is(raw, "subtype", "informational")
            && is(raw, "level", "notice")
            && string(raw, "content").is_some_and(idle_notice);
        // Earlier user turns still count toward thresholds such as a recap's three turns, and an
        // earlier idle notice still marks its boundary as no window trigger.
        if !selected && !matches!(kind, Some("assistant" | "user")) && !compact_boundary && !notice
        {
            return Ok(());
        }
        let context = &mut file.context;
        if kind == Some("assistant") {
            let m = nested(raw, "message");
            if !assistant || is(m, "model", "<synthetic>") {
                return Ok(());
            }
            let time = time.ok_or_else(|| ScanError::new("missing request timestamp"))?;
            if selected && m.is_empty() {
                return Err(ScanError::new("missing assistant message"));
            }
            let recorded = reply_key(raw, m);
            let name = match recorded {
                Some(Value::String(s)) if !s.is_empty() => identity(s),
                _ if !selected => identity(&line_key(snapshot, location)),
                _ => id(recorded.unwrap_or(&NULL))?,
            };
            let mut r = request(snapshot, location, context, time, name);
            r.model = text(member(m, "model"));
            r.effort = text(member(raw, "effort"));
            r.reference = opaque(raw, "requestRef")?.map(Text::from);
            r.source = text(member(raw, "querySource"));
            r.agent = if is_true(raw, "isSidechain") || subagent {
                Agent::Subagent
            } else {
                Agent::Main
            };
            r.requested_ttl = string(raw, "promptCacheRequested").and_then(|ttl| match ttl {
                "5m" => Some(crate::model::Ttl::FiveMinutes),
                "1h" => Some(crate::model::Ttl::OneHour),
                _ => None,
            });
            let usage = member(m, "usage");
            r.reply_tier = text(member(object(usage), "service_tier"));
            match claude_parts(usage, r.model.clone()) {
                Ok(parts) => r.parts = parts,
                Err(error) if selected => return Err(error),
                Err(_) => {
                    r.parts = vec![part(&Map::new(), None, PartKind::Unknown)?];
                    r.evidence = RequestEvidence::Unknown;
                    r.issues.push(
                        "pre-window usage is invalid; cache predecessor remains unknown".into(),
                    );
                }
            }
            r.server_tools = if selected {
                numeric_tools(object(usage).get("server_tool_use"))?
                    .map(|tools| tools.into_iter().collect())
            } else {
                None
            };
            if !truthy(m.get("usage")) {
                r.evidence = RequestEvidence::Unknown;
                r.issues.push(USAGE_ABSENT.into());
            }
            let request_id = r.id.clone();
            let merged = self.reply(dest, &location.file, r, copied_prefix(raw));
            // A later boundary uses the reply's merged billing metadata, even before --since.
            let mut pricing = crate::prices::claude_proxy_pricing(merged);
            context.model = pricing.model.clone();
            pricing.provider = context.provider.clone();
            if context.pricing.as_deref() != Some(&pricing) {
                context.pricing = Some(Arc::new(pricing));
            }
            if selected && let Some(Value::Array(content)) = m.get("content") {
                for block in content {
                    let b = object(block);
                    if is(b, "type", "tool_use") {
                        let mut e = event(
                            snapshot,
                            location,
                            context,
                            time,
                            EventKind::ToolStart,
                            string(b, "id"),
                        );
                        e.tool = text(member(b, "name"));
                        e.tool_id = opaque(b, "id")?.map(Id::from);
                        e.request = Some(request_id.clone());
                        let input = nested(b, "input");
                        // Only the language is kept, never the path.
                        e.file =
                            crate::lsp::File::call(string(b, "name"), string(input, "file_path"));
                        if is(b, "name", "Bash") {
                            e.shell = Some(ShellCall {
                                background: is_true(input, "run_in_background"),
                                polls: string(input, "command").is_some_and(polling_loop),
                                timed_out: false,
                            });
                        }
                        self.add_event(e);
                    }
                }
            }
        } else if compact_boundary {
            let time = time.ok_or_else(|| ScanError::new("missing compaction timestamp"))?;
            let meta = nested(raw, "compactMetadata");
            let mut e = event(
                snapshot,
                location,
                context,
                time,
                EventKind::Compaction,
                uuid,
            );
            e.trigger = string(meta, "trigger")
                .filter(|t| *t == "auto" || *t == "manual")
                .map(str::to_string);
            if selected {
                e.pre_tokens = count(meta.get("preTokens"))?;
                e.post_tokens = count(meta.get("postTokens"))?;
            } else {
                // A pre-window trigger still shows the current window; its other counts are never read.
                e.pre_tokens = count(meta.get("preTokens")).ok().flatten();
            }
            e.request = if let Some(reference) = opaque(raw, "requestRef")? {
                Some(format!("ref:{reference}").into())
            } else {
                opaque(meta, "requestId")?.map(|r| format!("claude:{r}").into())
            };
            self.add_event(e);
        } else if notice {
            let time = time.ok_or_else(|| ScanError::new("missing idle notice timestamp"))?;
            let mut e = event(
                snapshot,
                location,
                context,
                time,
                EventKind::IdleNotice,
                uuid,
            );
            e.idle_attribution = IdleAttribution::Notice;
            let notice = e.id.clone();
            self.add_event(e);
            self.effects.push(Effect::NoticeParent(
                notice,
                parent.map(|parent| lineage(&context.session, parent)),
            ));
        } else if kind == Some("user") {
            let Some(time) = time else { return Ok(()) };
            let m = nested(raw, "message");
            let mut tool_result = false;
            if let Some(Value::Array(content)) = m.get("content") {
                // The message-level result belongs to its block only when there is one.
                let results = content
                    .iter()
                    .filter(|block| is(object(block), "type", "tool_result"))
                    .count();
                let timed_out = results == 1
                    && nested(raw, "toolUseResult")
                        .get("timedOutAfterMs")
                        .is_some_and(Value::is_number);
                for block in content {
                    let b = object(block);
                    if is(b, "type", "tool_result") {
                        tool_result = true;
                        // Earlier tool results are not retained, so their metadata cannot fail the scan.
                        if !selected {
                            continue;
                        }
                        let mut e = event(
                            snapshot,
                            location,
                            context,
                            time,
                            EventKind::ToolEnd,
                            string(b, "tool_use_id"),
                        );
                        e.tool_id = opaque(b, "tool_use_id")?.map(Id::from);
                        e.file = (!is_true(b, "is_error")).then_some(crate::lsp::File::Done);
                        e.bytes = Some(text_bytes(member(b, "content")));
                        if timed_out {
                            e.shell = Some(ShellCall {
                                timed_out,
                                ..ShellCall::default()
                            });
                        }
                        self.add_event(e);
                    }
                }
            }
            // A compaction summary carries its turn's origin but continues that turn.
            let turn = if tool_result || is_true(raw, "isCompactSummary") {
                None
            } else if delivered(raw, m.get("content")) {
                // Claude Code marks deliveries meta; one that is not stays a prompt as well.
                if !is_true(raw, "isMeta") {
                    let e = event(
                        snapshot,
                        location,
                        context,
                        time,
                        EventKind::TurnStart,
                        uuid,
                    );
                    self.add_event(e);
                }
                selected.then_some(EventKind::PeerTurn)
            } else if !is_true(raw, "isMeta") {
                Some(EventKind::TurnStart)
            } else if selected
                && (raw.contains_key("turnOrigin") || is(nested(raw, "origin"), "kind", "peer"))
            {
                Some(EventKind::AutoTurn)
            } else {
                None
            };
            if let Some(turn) = turn {
                let e = event(snapshot, location, context, time, turn, uuid);
                self.add_event(e);
            }
        } else if kind == Some("attachment") {
            let a = nested(raw, "attachment");
            if is(a, "type", "queued_command") && delivered(a, a.get("prompt")) {
                let time =
                    time.ok_or_else(|| ScanError::new("missing message delivery timestamp"))?;
                let e = event(
                    snapshot,
                    location,
                    context,
                    time,
                    EventKind::PeerMessage,
                    uuid,
                );
                self.add_event(e);
            }
        } else if kind == Some("system")
            && is(raw, "subtype", "turn_duration")
            && let Some(time) = time
        {
            self.add_event(event(
                snapshot,
                location,
                context,
                time,
                EventKind::TurnEnd,
                uuid,
            ));
        }
        Ok(())
    }

    fn codex(
        &mut self,
        snapshot: &Snapshot,
        file: &mut FileState,
        raw: &Map<String, Value>,
        location: &Location,
        time: Option<Millis>,
        selected: bool,
    ) -> Result<(), ScanError> {
        let p = nested(raw, "payload");
        let kind = string(raw, "type");
        let payload_kind = string(p, "type");
        let context = &mut file.context;
        let absolute_cwd = string(p, "cwd").filter(|cwd| crate::safe::is_absolute(cwd));
        if kind == Some("session_meta") {
            if let Some(cwd) = absolute_cwd {
                set(&mut context.cwd, Some(cwd));
            }
            context.session =
                id(coalesce(p.get("id"), p.get("session_id")).unwrap_or(&NULL))?.into();
            context.provider = text(member(p, "model_provider"));
            let source = member(p, "source");
            set(
                &mut context.client,
                // The source is not a client: T3 runs the app-server, whose default is `vscode`.
                crate::safe::originator(member(p, "originator")).as_deref(),
            );
            let spawned = truthy(object(source).get("subagent"));
            context.source = text(source).or_else(|| spawned.then(|| "subagent".into()));
            set(
                &mut context.version,
                label(member(p, "cli_version")).as_deref(),
            );
            context.agent = match source {
                Value::Object(_) if spawned => Agent::Subagent,
                Value::String(_) => Agent::Main,
                _ => Agent::Unknown,
            };
            let thread = CodexThread::parse(p);
            if let Some(spawn) = thread.spawn {
                let CodexSpawn { kind, native } = spawn;
                let parent = match thread.parent {
                    Some(parent) => Some(id(&Value::from(parent))?.into()),
                    None => None,
                };
                let session = context.session.clone();
                self.spawned(Subagent {
                    harness: Harness::Codex,
                    session,
                    parent,
                    kind: kind.unwrap_or_else(|| UNRECORDED.into()),
                    built_in: None,
                    fork: false,
                    native,
                    model: None,
                    effort: None,
                });
            }
            if let Some(time) = time
                && selected
            {
                let session = context.session.clone();
                let e = event(
                    snapshot,
                    location,
                    context,
                    time,
                    EventKind::Client,
                    Some(&session),
                );
                self.add_event(e);
            }
        } else if kind == Some("turn_context") {
            if let Some(cwd) = absolute_cwd {
                set(&mut context.cwd, Some(cwd));
            }
            let model = context.model.clone();
            set(&mut context.model, label(member(p, "model")).as_deref());
            // A window was recorded for the model that ran then, not for the one that runs now.
            if context.model != model {
                context.usable_window = None;
            }
            let mode = nested(nested(p, "collaboration_mode"), "settings");
            set(
                &mut context.effort,
                label(coalesce(p.get("effort"), mode.get("reasoning_effort")).unwrap_or(&NULL))
                    .as_deref(),
            );
            context.turn = opaque(p, "turn_id")?.map(Text::from);
            context.tier = text(member(p, "service_tier"));
            if let Some(time) = time
                && selected
            {
                let mut e = event(
                    snapshot,
                    location,
                    context,
                    time,
                    EventKind::Settings,
                    string(p, "turn_id"),
                );
                e.settings = structural_settings(p).into();
                self.add_event(e);
            }
        } else if kind == Some("token_usage_record") {
            // Codex 0.174.0 names the model that served each response (the turn-start model
            // for a compaction), which can differ from the turn's after a mid-turn switch.
            let recorded = text(member(p, "model"));
            if !selected {
                let total = nested(p, "thread_token_usage");
                file.earlier_modern = (!total.is_empty())
                    .then(|| usage_of(total, Harness::Codex).ok())
                    .flatten();
                self.earlier(snapshot, file, location, time, recorded);
                return Ok(());
            }
            let time = time.ok_or_else(|| ScanError::new("missing request timestamp"))?;
            let mut r = request(
                snapshot,
                location,
                context,
                time,
                id(member(p, "response_id"))?,
            );
            r.turn = match opaque(p, "turn_id")? {
                Some(turn) => Some(turn.into()),
                None => context.turn.clone(),
            };
            if recorded.is_some() {
                r.model = recorded;
            }
            r.parts = vec![BillingPart {
                kind: PartKind::Message,
                model: r.model.clone(),
                usage: usage(member(p, "usage"), Harness::Codex)?,
                // Native TokenUsageRecord has no billed service-tier field.
                tier: None,
                speed: None,
                geo: None,
            }];
            let total = nested(p, "thread_token_usage");
            if !total.is_empty() {
                let total = usage_of(total, Harness::Codex)?;
                let total = format!(
                    "{}:{}",
                    context.session,
                    serde_json::to_string(&total).expect("usage serializes")
                );
                self.effects.push(Effect::ModernTotal(total));
            }
            self.add(r);
        } else if kind == Some("event_msg") && payload_kind == Some("token_count") {
            let info = nested(p, "info");
            if info.is_empty() {
                return Ok(());
            }
            // Codex records the window less the share it reserves, which is what a turn-end
            // threshold is a percentage of.
            if let Some(window) = info.get("model_context_window").and_then(Value::as_i64) {
                context.usable_window = Some(window).filter(|w| *w > 0);
            }
            // A replay reads past a failure here, so the baseline never spans this record: a
            // delta across it would bill usage from before it.
            let total = match usage(member(info, "total_token_usage"), Harness::Codex) {
                Ok(total) => total,
                Err(_) if !selected => {
                    file.previous_total = None;
                    self.earlier(snapshot, file, location, time, None);
                    return Ok(());
                }
                Err(error) => {
                    file.previous_total = None;
                    return Err(error);
                }
            };
            let total_json = serde_json::to_string(&total).expect("usage serializes");
            let total_key = format!("{}:{total_json}", context.session);
            let repeated = file.previous_total == Some(total);
            if !selected {
                file.previous_total = Some(total);
                // The modern record it repeats already kept the request, on its own model.
                if file.earlier_modern != Some(total) {
                    self.earlier(snapshot, file, location, time, None);
                }
                return Ok(());
            }
            let mut u = if !nested(info, "last_token_usage").is_empty() {
                Some(
                    usage(member(info, "last_token_usage"), Harness::Codex)
                        .inspect_err(|_| file.previous_total = Some(total))?,
                )
            } else if let Some(previous) = file.previous_total {
                let delta = |a: Option<i64>, b: Option<i64>| Some(a? - b?);
                let difference = Usage {
                    input: delta(total.input, previous.input),
                    output: delta(total.output, previous.output),
                    read: delta(total.read, previous.read),
                    write: delta(total.write, previous.write),
                    write5m: delta(total.write5m, previous.write5m),
                    write1h: delta(total.write1h, previous.write1h),
                    write30m: delta(total.write30m, previous.write30m),
                    write12h: delta(total.write12h, previous.write12h),
                    reasoning: delta(total.reasoning, previous.reasoning),
                    context: None,
                };
                let fields = [
                    difference.input,
                    difference.output,
                    difference.read,
                    difference.write,
                    difference.write5m,
                    difference.write1h,
                    difference.write30m,
                    difference.write12h,
                    difference.reasoning,
                ];
                (!fields.iter().any(|v| v.is_some_and(|v| v < 0))).then_some(difference)
            } else {
                None
            };
            file.previous_total = Some(total);
            if repeated {
                return Ok(());
            }
            let time = time.ok_or_else(|| ScanError::new("missing usage timestamp"))?;
            let scope = context.turn.as_deref().unwrap_or(&context.session);
            let mut r = request(
                snapshot,
                location,
                context,
                time,
                identity(&format!("{scope}:{time}:{total_json}")),
            );
            let last = truthy(info.get("last_token_usage"));
            r.evidence = if last {
                RequestEvidence::Measured
            } else {
                RequestEvidence::Estimated
            };
            if u.is_none() {
                u = Some(Usage::default());
                r.evidence = RequestEvidence::Unknown;
                r.issues.push(NO_REQUEST_DELTA.into());
            }
            r.parts = vec![BillingPart {
                kind: PartKind::Message,
                model: r.model.clone(),
                usage: u.unwrap_or_default(),
                tier: None,
                speed: None,
                geo: None,
            }];
            self.effects.push(Effect::Legacy(r, total_key));
        } else if kind == Some("compacted") && selected {
            let time = time.ok_or_else(|| ScanError::new("missing compaction timestamp"))?;
            let fallback = format!("{}:{time}", context.session);
            let key = match coalesce(p.get("compaction_response_id"), p.get("window_id")) {
                Some(Value::Null) | None => Some(fallback.as_str()),
                Some(value) => value.as_str(),
            };
            let mut e = event(
                snapshot,
                location,
                context,
                time,
                EventKind::Compaction,
                key,
            );
            e.request = opaque(p, "compaction_response_id")?.map(|r| format!("codex:{r}").into());
            self.add_event(e);
        } else if kind == Some("event_msg")
            && matches!(
                js_string(p.get("type")).as_str(),
                "task_started" | "task_complete" | "thread_settings_applied"
            )
        {
            if payload_kind == Some("task_started") {
                if let Some(turn) = opaque(p, "turn_id")? {
                    context.turn = Some(turn.into());
                }
                context.trigger = text(member(p, "turn_trigger"))
                    .or_else(|| text(member(nested(p, "turn_attribution"), "turn_trigger")));
            }
            let applied = nested(p, "thread_settings");
            let settings_applied = payload_kind == Some("thread_settings_applied");
            if settings_applied {
                if let Some(tier) = label(member(applied, "service_tier"))
                    .or_else(|| label(member(p, "service_tier")))
                {
                    context.tier = Some(tier.into());
                }
                if let Some(model) = label(member(applied, "model")) {
                    let before = context.model.clone();
                    set(&mut context.model, Some(&model));
                    if context.model != before {
                        context.usable_window = None;
                    }
                }
                if let Some(effort) = label(member(applied, "reasoning_effort")) {
                    set(&mut context.effort, Some(&effort));
                }
                if let Some(provider) = label(member(applied, "model_provider_id")) {
                    context.provider = Some(provider.into());
                }
            }
            if let Some(time) = time
                && selected
            {
                let fallback = format!("{}:{time}", context.session);
                let key = match p.get("turn_id") {
                    Some(Value::Null) | None => Some(fallback.as_str()),
                    Some(value) => value.as_str(),
                };
                let kind = match payload_kind {
                    Some("task_started") => EventKind::TurnStart,
                    Some("task_complete") => EventKind::TurnEnd,
                    _ => EventKind::Settings,
                };
                let mut e = event(snapshot, location, context, time, kind, key);
                e.settings = structural_settings(if settings_applied { applied } else { p }).into();
                self.add_event(e);
            }
        } else if kind == Some("event_msg")
            && payload_kind == Some("item_completed")
            && selected
            && let Some(time) = time
        {
            // A finished tool's status, the only error flag Codex records; its ID names the
            // process or call, never the tool call the model made.
            let item = nested(p, "item");
            if matches!(
                string(item, "type"),
                Some("CommandExecution" | "McpToolCall" | "FileChange")
            ) {
                let failed = string(item, "status") == Some("failed")
                    || item
                        .get("exit_code")
                        .and_then(Value::as_i64)
                        .is_some_and(|code| code != 0)
                    || nested(item, "result").get("isError") == Some(&Value::Bool(true));
                let mut e = event(
                    snapshot,
                    location,
                    context,
                    time,
                    EventKind::ToolDone,
                    string(item, "id"),
                );
                e.file = (!failed).then_some(crate::lsp::File::Done);
                // A rollout may also record another thread's completion, such as a
                // subagent's, so the thread it names owns it rather than the earliest holder.
                if let Some(thread) = p.get("thread_id").filter(|t| !t.is_null()) {
                    e.thread = Some(id(thread)?.into());
                }
                self.add_event(e);
            }
        } else if kind == Some("response_item")
            && selected
            && let Some(time) = time
        {
            let item = js_string(p.get("type"));
            if matches!(
                item.as_str(),
                "function_call"
                    | "custom_tool_call"
                    | "function_call_output"
                    | "custom_tool_call_output"
            ) {
                let kind = if item.ends_with("output") {
                    EventKind::ToolEnd
                } else {
                    EventKind::ToolStart
                };
                let mut e = event(
                    snapshot,
                    location,
                    context,
                    time,
                    kind,
                    string(p, "call_id"),
                );
                // Named as its MCP server or namespace qualifies it, as exposure names it.
                e.tool = string(p, "name").and_then(|bare| {
                    let name = crate::exposure::codex_tool_name(bare, string(p, "namespace"));
                    text(&Value::from(name))
                });
                e.tool_id = opaque(p, "call_id")?.map(Id::from);
                if kind == EventKind::ToolEnd {
                    e.bytes = Some(text_bytes(member(p, "output")));
                }
                self.add_event(e);
            }
        }
        Ok(())
    }
}

/// Whether two snapshots' parts at one position are the same part: one kind, and one model
/// unless either snapshot omits it.
fn same_part(a: &BillingPart, b: &BillingPart) -> bool {
    a.kind == b.kind && (a.model == b.model || a.model.is_none() || b.model.is_none())
}

/// Merge an interned request into its earlier copy. Return its index and newly answered reference.
fn add(requests: &mut Requests, strings: &mut Interner, r: Request) -> (usize, Option<Text>) {
    let Some(&index) = requests.ids.get(&r.id) else {
        let answered = r.reference.clone();
        if let Some(tally) = &mut requests.tally {
            tally.touch(requests.list.len());
        }
        let index = requests.list.len();
        requests.ids.insert(r.id.clone(), index);
        requests.list.push(r);
        return (index, answered);
    };
    if let Some(tally) = &mut requests.tally {
        tally.touch(index);
    }
    let Request {
        evidence,
        time,
        end_time,
        reference,
        mut parts,
        mut locations,
        meta: incoming,
        ..
    } = r;
    let previous = &mut requests.list[index];
    // The shared fields are copied once here and shared again below.
    let meta = Arc::make_mut(&mut previous.meta);
    meta.profiles = strings.union(&meta.profiles, &incoming.profiles);
    if meta.requested_ttl.is_none() {
        meta.requested_ttl = incoming.requested_ttl;
    } else if incoming.requested_ttl.is_some() && meta.requested_ttl != incoming.requested_ttl {
        meta.requested_ttl = None;
    }
    previous.locations.append(&mut locations);
    previous.time = previous.time.min(time);
    previous.end_time = previous.end_time.max(end_time);
    if meta.harness == Harness::Codex {
        let conflict = |a: &Option<Text>, b: &Option<Text>| {
            a.as_ref()
                .zip(b.as_ref())
                .is_some_and(|(a, b)| crate::prices::tier_name(a) != crate::prices::tier_name(b))
        };
        if previous
            .parts
            .iter()
            .zip(&parts)
            .any(|(a, b)| a.kind == b.kind && a.model == b.model && conflict(&a.tier, &b.tier))
        {
            union(
                &mut meta.issues,
                vec![strings.text("conflicting effective service tiers")],
            );
        }
        if let (Some(a), Some(b)) = (&meta.requested_speed, &incoming.requested_speed)
            && (conflict(&a.tier, &b.tier) || conflict(&a.speed, &b.speed))
        {
            union(
                &mut meta.issues,
                vec![strings.text("conflicting requested service tiers")],
            );
        }
        if meta.requested_speed.is_none() {
            meta.requested_speed = incoming.requested_speed.clone();
        } else if let (Some(old), Some(new)) =
            (&mut meta.requested_speed, &incoming.requested_speed)
        {
            if old.tier.is_none() {
                old.tier = new.tier.clone();
            }
            if old.speed.is_none() {
                old.speed = new.speed.clone();
            }
        }
        for (old, new) in previous.parts.iter_mut().zip(&parts) {
            if old.kind == new.kind && old.model == new.model && old.tier.is_none() {
                old.tier = new.tier.clone();
            }
        }
    }
    // A streamed message's usage is a running snapshot, never an increment.
    let output =
        |parts: &[BillingPart]| -> i64 { parts.iter().map(|p| p.usage.output.unwrap_or(0)).sum() };
    let old_output = output(&previous.parts);
    let new_output = output(&parts);
    if parts.len() > previous.parts.len()
        || (parts.len() == previous.parts.len()
            && new_output >= old_output
            && end_time >= previous.end_time)
    {
        for (index, p) in parts.iter_mut().enumerate() {
            if let Some(old) = previous.parts.get(index)
                && same_part(old, p)
            {
                fill_part(p, old, meta.harness);
            }
        }
        previous.parts = parts;
        previous.evidence = evidence;
        if incoming.reply_tier.is_some() {
            meta.reply_tier = incoming.reply_tier.clone();
        }
        if incoming.server_tools.is_some() {
            meta.server_tools = incoming.server_tools.clone();
        }
    } else {
        // An older snapshot read after a newer one still fills what the newer omitted: a
        // billing field or a counter.
        for (old, new) in previous.parts.iter_mut().zip(&parts) {
            if same_part(old, new) {
                fill_part(old, new, meta.harness);
            }
        }
    }
    let mut answered = None;
    if previous.reference.is_none() {
        previous.reference = reference;
        answered = previous.reference.clone();
    }
    if meta.reply_tier.is_none() {
        meta.reply_tier = incoming.reply_tier.clone();
    }
    if meta.model.is_none() {
        meta.model = incoming.model.clone();
    }
    if meta.source.is_none() {
        meta.source = incoming.source.clone();
    }
    if meta.effort.is_none() {
        meta.effort = incoming.effort.clone();
    }
    if meta.provider.is_none() {
        meta.provider = incoming.provider.clone();
    }
    union(&mut meta.issues, incoming.issues.clone());
    strings.meta(&mut previous.meta);
    (index, answered)
}

fn fill_part(part: &mut BillingPart, other: &BillingPart, harness: Harness) {
    fill(&mut part.usage, &other.usage);
    part.model = part.model.take().or_else(|| other.model.clone());
    part.tier = part.tier.take().or_else(|| other.tier.clone());
    if harness == Harness::Claude {
        part.speed = part.speed.take().or_else(|| other.speed.clone());
        part.geo = part.geo.take().or_else(|| other.geo.clone());
    }
}

/// Profiles sharing a transcript must agree on its directory's catalog. An
/// implicit Anthropic API and an explicit Anthropic route share prices.
fn agreed<'a>(
    profiles: &'a [Profile],
    ids: &[String],
    cwd: Option<&str>,
    projects: &crate::discovery::ProjectProviders,
) -> Option<Option<&'a str>> {
    let mut matching = profiles.iter().filter(|p| ids.contains(&p.id));
    let provider = |p: &'a Profile| {
        use crate::discovery::ProjectProvider;
        if p.provider_unresolved {
            return None;
        }
        match cwd.and_then(|dir| projects.get(&p.id)?.get(dir)) {
            Some(ProjectProvider::Resolved(value)) => Some(*value),
            Some(ProjectProvider::Unknown) => None,
            None => Some(p.provider.as_deref()),
        }
    };
    // A removed T3 owner has no current profile. As in the live tally, Claude
    // still has a public API equivalent and other harnesses keep no default.
    let Some(first) = matching.next() else {
        return Some(None);
    };
    let mut choice = provider(first)?;
    for p in matching {
        let other = provider(p)?;
        if choice != other {
            if first.harness != Harness::Claude
                || choice.unwrap_or("anthropic") != other.unwrap_or("anthropic")
            {
                return None;
            }
            choice = Some("anthropic");
        }
    }
    Some(choice)
}

pub(crate) fn now() -> Millis {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after 1970")
        .as_millis() as Millis
}

/// Bound both the input retained indirectly by effects and the effect slots themselves.
/// Dense files can produce a session effect for every few bytes of input.
const SPECULATE_BYTES: u64 = 16 << 20;
const EFFECT_LIMIT: usize = (4 << 20) / std::mem::size_of::<Effect>();

enum Source {
    Cached(Entry<Effect>),
    Fresh(Entry<Effect>, File),
    Failed(ScanError, crate::exposure::Lookups),
    Stream,
}

impl Normalizer {
    fn speculate(&mut self, mut snapshot: Snapshot) -> Source {
        let dest = Destination::Buffer(&ExposureCollector::new(), &mut Requests::default());
        let result = self.read(&mut snapshot, dest);
        let lookups = std::mem::take(&mut self.exposure.lookups);
        let effects = std::mem::take(&mut self.effects);
        match result {
            Ok(Some(handle)) => Source::Fresh(
                Entry {
                    counts: evidence::Counts::of(&snapshot),
                    lookups,
                    effects,
                },
                handle,
            ),
            Ok(None) => Source::Stream,
            Err(error) => Source::Failed(error, lookups),
        }
    }

    /// None hands an oversized result back to the streaming path.
    fn read(
        &mut self,
        snapshot: &mut Snapshot,
        mut dest: Destination<'_, '_>,
    ) -> Result<Option<File>, ScanError> {
        self.strings = Interner::default();
        // Records update the snapshot's counters while records are consumed against its metadata.
        let view = snapshot.clone();
        let mut file = FileState::new(&view, &mut self.strings);
        let mut ids = ToolIds::default();
        let mut records = read_snapshot(snapshot)?;
        let mut drained = 0;
        while let Some(record) = records.next() {
            let (raw, location) = record?;
            // A line too long to read could have changed what prices the records after it,
            // which then stay unpriced rather than inherit an earlier model.
            if records.drained != drained {
                drained = records.drained;
                file.context.forget_pricing();
            }
            self.consume(&mut dest, &view, &mut file, &raw, &location)
                .map_err(|error| ScanError::at(error.message, location.clone()))?;
            ids.observe(&raw, view.harness);
            match &mut dest {
                Destination::Buffer(..) if self.effects.len() > EFFECT_LIMIT => return Ok(None),
                Destination::Buffer(..) => {}
                Destination::Stream(reader, kept, progress) => {
                    self.flush(reader, kept, &location.file);
                    progress.update(reader, records.position);
                }
            }
        }
        let handle = records.handle;
        snapshot.unreadable.finish(&ids, snapshot.skipped_lines);
        Ok(Some(handle))
    }
}

/// Parse request and structural metadata, deduplicating streams and inherited history.
pub fn scan(options: &ScanOptions) -> Result<Scan, ScanError> {
    #[cfg(test)]
    if options.reading.as_ref().is_some_and(|r| r.every_record) {
        return scan_with_limit(options, 0);
    }
    scan_with_limit(options, SPECULATE_BYTES)
}

fn scan_with_limit(options: &ScanOptions, limit: u64) -> Result<Scan, ScanError> {
    let since = options.since;
    // A reused counter shows no progress from an earlier scan.
    if let Some(reading) = &options.reading {
        reading.total.store(0, Ordering::Relaxed);
        reading.read.store(0, Ordering::Relaxed);
        *reading
            .counts
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
    }
    let snapshot_started_at = iso(now());
    let Discovery {
        roots,
        mut profiles,
        mut snapshots,
        mut t3,
    } = discover(&options.discovery)?;
    let snapshot_finished_at = iso(now());
    // A session selection seeds alone, so a wide window adds no unrelated transcript; the
    // window then bounds the requests read from the selected ones.
    let seed = match (options.reach, &options.sessions, since) {
        (Reach::History, ..) | (_, None, None) => None,
        (_, Some(ids), _) => Some(crate::window::Seed::Sessions(ids)),
        (_, None, Some(since)) => Some(crate::window::Seed::Since(since)),
    };
    if let Some(seed) = seed {
        let mut reads =
            crate::window::reads(&snapshots, seed, options.summaries.as_deref())?.into_iter();
        snapshots.retain(|_| reads.next().expect("one per snapshot"));
    }
    // Counted after the window drops transcripts, so the total is what this pass reads.
    if let Some(reading) = &options.reading {
        let total = snapshots.iter().map(|s| s.bytes).sum();
        reading.total.store(total, Ordering::Relaxed);
    }
    let mut reader = Reader {
        since,
        exposure: ExposureCollector::new(),
        native_ids: NativeIds::default(),
        strings: Interner::default(),
        requests: Requests {
            tally: options.reading.as_ref().map(|_| Tally::default()),
            ..Requests::default()
        },
        events: vec![],
        event_ids: EventIndex::default(),
        compact_parents: HashMap::default(),
        notice_parents: HashMap::default(),
        refs: Refs::default(),
        issues: IndexSet::default(),
        modern_totals: HashSet::default(),
        legacy: vec![],
        subagents: IndexMap::default(),
        earlier: vec![],
        sessions: Sessions::default(),
        antigravity: vec![],
        opencode_projects: HashMap::default(),
    };
    let profile_roots: HashMap<String, Vec<String>> = profiles
        .iter()
        .map(|p| {
            let roots = std::iter::once(&p.root).chain(&p.aliases).cloned();
            (p.id.clone(), roots.collect())
        })
        .collect();
    let keyed = Arc::new(evidence::Reading {
        since,
        replay: options.reach == Reach::Replay,
        t3: profiles.iter().any(|p| p.t3.is_some()),
        roots: profile_roots,
    });
    let mut cache = options.cache.clone().map(evidence::Cache::new);
    let started = SystemTime::now();
    let mut normalizer = Normalizer::new(&keyed, &profiles);
    let mut progress = Progress {
        reading: options.reading.as_deref(),
        profiles: &profiles,
        finished: 0,
        pace: Pace::new(Instant::now()),
    };
    let mut ahead = evidence::Ahead::new(snapshots.clone(), || {
        let mut loader = cache.as_ref().map(evidence::Cache::loader);
        let mut worker = Normalizer::new(&keyed, &profiles);
        let keyed = keyed.clone();
        move |snapshot| {
            let key = loader
                .as_ref()
                .and_then(|_| evidence::Stat::of(snapshot))
                .map(|stat| evidence::Key::of(snapshot, &keyed, stat));
            let hit = key.as_ref().and_then(|key| loader.as_mut()?.load(key));
            let source = match hit {
                Some(entry) => Source::Cached(entry),
                None if snapshot.bytes <= limit => {
                    worker.keep = key.as_ref().is_some_and(|key| key.settled(started));
                    worker.speculate(snapshot.clone())
                }
                None => Source::Stream,
            };
            (key, source)
        }
    });
    for snapshot in &mut snapshots {
        let (key, source) = ahead.next().expect("one read per transcript");
        if let (Some(cache), Some(key)) = (&mut cache, &key) {
            cache.used(key);
        }
        let file = Text::from(snapshot.file.as_str());
        let mut kept = key
            .as_ref()
            .filter(|key| key.settled(started))
            .map(|_| Encoder::default());
        let fresh = match source {
            Source::Cached(entry) if reader.holds(&entry.lookups) => {
                #[cfg(test)]
                evidence::HITS.with(|h| h.set(h.get() + 1));
                for effect in entry.effects {
                    reader.apply(&file, effect);
                }
                entry.counts.restore(snapshot);
                None
            }
            Source::Fresh(entry, handle) if reader.holds(&entry.lookups) => {
                for effect in entry.effects {
                    emit(&mut reader, &mut kept, &file, effect);
                }
                entry.counts.restore(snapshot);
                Some((entry.lookups, handle))
            }
            Source::Failed(error, lookups) if reader.holds(&lookups) => return Err(error),
            // No speculative effects or counts have reached the scan. Read once against
            // the actual preceding transcripts, including on a stale cache hit.
            stale => {
                drop(stale);
                normalizer.keep = kept.is_some();
                let dest = Destination::Stream(&mut reader, &mut kept, &mut progress);
                let handle = normalizer
                    .read(snapshot, dest)?
                    .expect("streaming never buffers");
                Some((std::mem::take(&mut normalizer.exposure.lookups), handle))
            }
        };
        // Kept only when the reading handle shows the same file, unchanged, from discovery
        // through reading, so a replacement since discovery can't stand in.
        if let (Some(cache), Some(key), Some(kept), Some((lookups, handle))) =
            (&mut cache, &key, kept, fresh)
            && evidence::Stat::of_file(&handle, snapshot)
                .is_some_and(|read| evidence::Key::of(snapshot, &keyed, read) == *key)
        {
            let counts = evidence::Counts::of(snapshot);
            cache.store(key, &counts, &lookups, kept);
        }
        progress.finished += snapshot.bytes;
        progress.update(&mut reader, 0);
    }
    drop(ahead);
    if let Some(cache) = cache {
        cache.collect();
    }
    // The transcript audit, the only replay-reach scan, covers Claude Code and Codex alone.
    let unreplayed = options.reach != Reach::Replay;
    let any = |profiles: &[Profile], harness| {
        profiles
            .iter()
            .any(|p| p.harness == harness && !p.histories.is_empty())
    };
    let mut native_ids = std::mem::take(&mut reader.native_ids);
    if unreplayed {
        if let Some(reading) = &options.reading
            && any(&profiles, Harness::OpenCode)
        {
            reading.step(Some("Reading OpenCode's database"));
        }
        reader.opencode(
            &mut profiles,
            &options.discovery,
            &mut native_ids,
            &mut normalizer.exposure,
        )?;
        if let Some(reading) = &options.reading
            && any(&profiles, Harness::Antigravity)
        {
            reading.step(Some("Reading Antigravity's transcripts"));
        }
        // A report reads every transcript; its features read `--defaults`.
        let report = (options.reach == Reach::History).then_some(options.discovery.defaults);
        // Each conversation is its own transcript, which no other session's requests join.
        let conversations = options
            .sessions
            .as_deref()
            .filter(|_| options.reach != Reach::History);
        reader.antigravity(
            &mut profiles,
            &options.discovery.home,
            &mut snapshots,
            report,
            conversations.map(|ids| (ids, options.descendants)),
        )?;
    }
    if let Some(reading) = &options.reading {
        reading.step(None);
    }
    let Reader {
        exposure,
        mut strings,
        mut requests,
        mut events,
        event_ids,
        compact_parents,
        notice_parents,
        mut refs,
        mut issues,
        modern_totals,
        legacy,
        subagents,
        earlier,
        sessions,
        antigravity,
        opencode_projects,
        ..
    } = reader;
    for (r, total_key) in legacy {
        if !modern_totals.contains(&total_key) {
            let (_, answered) = add(&mut requests, &mut strings, r);
            refs.answer(answered);
        }
    }
    // Records no request answers become requests themselves.
    let Refs {
        records: mut refs,
        answered,
    } = refs;
    drop(answered);
    let mut unanswered = vec![];
    for record in refs.values_mut() {
        if let Ref::Pending(r) = record {
            let facts = RefFacts::of(r);
            let Ref::Pending(r) = std::mem::replace(record, Ref::Linked(facts)) else {
                unreachable!("matched as pending")
            };
            unanswered.push(*r);
        }
    }
    for r in unanswered {
        add(&mut requests, &mut strings, r);
    }
    // Legacy records and unanswered request records are requests now, so count them as such,
    // pricing everything if prices loaded since the last count. What changes after this, the
    // analysis settles with the header's own counts.
    if let (Some(reading), Some(tally)) = (&options.reading, &mut requests.tally) {
        let counts = tally.count(
            &mut requests.list,
            &Basis {
                since,
                subagents: &subagents,
                profiles: Some(&profiles),
                catalog: reading.catalog.get(),
            },
        );
        #[cfg(test)]
        {
            *reading.read_end.lock().unwrap() = Some(counts);
        }
        *reading
            .counts
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(counts);
    }
    let Requests {
        list: mut requests,
        ids,
        tally,
    } = requests;
    drop((ids, tally));
    let mut ref_to_request: HashMap<Text, Text> = HashMap::default();
    for r in &mut requests {
        if let Some(reference) = &r.reference {
            ref_to_request.insert(reference.clone(), r.id.clone());
            if let Some(Ref::Linked(found)) = refs.get(reference) {
                if r.source.is_none() {
                    r.source = found.source.clone();
                }
                r.attempt = found.attempt.clone();
                if r.effort.is_none() {
                    r.effort = found.effort.clone();
                }
                if found.requested_speed.is_some() {
                    r.requested_speed = found.requested_speed.clone();
                }
                r.time = r.time.min(found.time);
                r.profiles = strings.union(&r.profiles, &found.profiles);
            }
        }
        if r.source.as_deref().is_some_and(|s| s.starts_with("agent:")) {
            r.agent = Agent::Subagent;
        }
        if matches!(r.source.as_deref(), Some("compact" | "compaction")) {
            r.mark_compaction(true);
        }
        r.locations.shrink_to_fit();
    }
    for e in &mut events {
        if let Some(reference) = e.request.as_deref().and_then(|r| r.strip_prefix("ref:")) {
            e.request = ref_to_request.get(reference).cloned();
        }
    }
    attribute_idle(&mut events, &event_ids, &compact_parents, &notice_parents);
    drop((
        event_ids,
        compact_parents,
        notice_parents,
        refs,
        ref_to_request,
    ));
    // A replay keeps every record it read, so nothing after reading splits at the window,
    // except instruction discovery, which reads only the window's directories.
    let window = since;
    let since = since.filter(|_| options.reach != Reach::Replay);
    // Every request and event stays in memory, so sort in place: a stable slice sort would
    // buffer half of them, and splitting at the window keeps the selected part where it is.
    // Request IDs are a harness name and a hex digest, where byte order is locale order.
    requests.sort_by_cached_key(|r| (r.time, r.id.clone()));
    events.sort_by_cached_key(|e| e.time);
    let projects = discover_claude_controls(&options.discovery, &mut profiles, &requests)?;
    discover_codex_controls(&options.discovery, &mut profiles, &requests)?;
    crate::subagents::discover(&options.discovery, &mut profiles, &requests, &earlier)?;
    // T3's database is read by the sessions the transcripts name, so only after them.
    if let Some(reading) = &options.reading
        && crate::t3::reads_database(&t3)
    {
        reading.step(Some("Reading T3 Code's database"));
    }
    let unplaced = crate::t3::enrich(
        &mut t3,
        &mut profiles,
        &mut requests,
        &mut events,
        &native_ids,
        &snapshot_finished_at,
        since,
    );
    // A project's switches reach the profiles that ran its sessions in the window, as T3
    // settled them, each resolved over that profile's own global files.
    let mut ran: IndexSet<(usize, &str)> = IndexSet::default();
    for r in requests
        .iter()
        .filter(|r| r.harness == Harness::OpenCode && window.is_none_or(|since| r.time >= since))
    {
        let Some((cwd, _)) = r
            .cwd
            .as_deref()
            .and_then(|cwd| opencode_projects.get_key_value(cwd))
        else {
            continue;
        };
        for (i, _) in profiles
            .iter()
            .enumerate()
            .filter(|(_, p)| r.profiles.contains(&p.id))
        {
            ran.insert((i, cwd.as_str()));
        }
    }
    for (i, cwd) in ran {
        let p = &mut profiles[i];
        for (file, control) in
            crate::opencode::project_resets(&p.real_global, &opencode_projects[cwd])
        {
            if p.policy_off.iter().any(|(policy_file, policy)| {
                if policy.path.first().is_some_and(|key| key == "policies") {
                    crate::opencode::feature(&control).is_some_and(|(kind, name)| {
                        crate::opencode::feature(policy).is_some_and(|(policy_kind, _)| {
                            policy_kind == kind
                                && crate::opencode::policy_file_covers(policy_file, policy, name)
                        })
                    })
                } else {
                    crate::defaults::covers(policy, &control)
                }
            }) {
                continue;
            }
            p.project_resets.push(crate::model::ProjectReset {
                directory: cwd.into(),
                file,
                control,
            });
        }
    }
    drop(opencode_projects);
    // Resolve the catalog only after T3 has narrowed the possible owners.
    for r in &mut requests {
        if r.provider.is_some() {
            continue;
        }
        let (provider, issue) = match agreed(&profiles, &r.profiles, r.cwd.as_deref(), &projects) {
            Some(Some(p)) => (
                Some(p),
                "provider inferred from current profile settings applied to history",
            ),
            Some(None) if r.harness == Harness::Claude => (
                Some("anthropic"),
                "public Anthropic API equivalent; historical endpoint not recorded",
            ),
            None if r.harness == Harness::Claude => (
                None,
                "current provider settings conflict or cannot be resolved; historical endpoint unknown",
            ),
            _ => continue,
        };
        r.provider = provider.map(|p| strings.text(p));
        r.issues.push(strings.text(issue));
        strings.meta(&mut r.meta);
    }
    // The provider an event's pricing is filled with depends only on its shared fields, so
    // fill each shared copy once. Each entry keeps its source alive, so no other copy can
    // reuse the address it is keyed by.
    let mut filled: HashMap<usize, (Arc<EventMeta>, Arc<EventMeta>)> = HashMap::default();
    for e in &mut events {
        if e.harness == Harness::Claude
            && let Some(pricing) = &e.pricing
            && pricing.provider.is_none()
            && let Some(provider) = agreed(&profiles, &e.profiles, e.cwd.as_deref(), &projects)
        {
            let (_, shared) = filled
                .entry(Arc::as_ptr(&e.meta) as usize)
                .or_insert_with(|| {
                    let provider = provider.unwrap_or("anthropic");
                    let mut meta = (*e.meta).clone();
                    meta.pricing = Some(Arc::new(Pricing {
                        provider: Some(strings.text(provider)),
                        ..(**pricing).clone()
                    }));
                    let mut shared = Arc::new(meta);
                    strings.event_meta(&mut shared);
                    (e.meta.clone(), shared)
                });
            e.meta = shared.clone();
        }
    }
    drop(filled);
    if let Some(reading) = &options.reading {
        reading.step(None);
        // Linking request records can move a request's time or profiles, and T3 can move a
        // shared request to another profile, which changes the group its spend is extrapolated
        // in, so count the window once more as the header will, with prices that may have
        // loaded since the last count.
        let split = requests.partition_point(|r| since.is_some_and(|since| r.time < since));
        crate::tally::recount(reading, &mut requests[split..], &subagents);
    }
    // After T3 attribution, so each instance reads its own sessions' directory.
    crate::discovery::discover_inbound(&options.discovery, &mut profiles, &requests)?;
    crate::discovery::discover_latest_claude_controls(
        &options.discovery,
        &mut profiles,
        &requests,
    )?;
    crate::discovery::discover_latest_codex_controls(&options.discovery, &mut profiles, &requests)?;
    crate::discovery::discover_instructions(&mut profiles, &requests, window)?;
    // Share the fields linked records, provider inference and T3 attribution changed.
    for r in &mut requests {
        if Arc::strong_count(&r.meta) == 1 {
            strings.meta(&mut r.meta);
        }
    }
    for e in &mut events {
        if Arc::strong_count(&e.meta) == 1 {
            strings.event_meta(&mut e.meta);
        }
    }
    let before = |time: Millis| since.is_some_and(|since| time < since);
    let split = requests.partition_point(|r| before(r.time));
    let context_requests: Vec<Request> = requests.drain(..split).collect();
    requests.shrink_to_fit();
    let split = events.partition_point(|e| before(e.time));
    let context_events: Vec<StructuralEvent> = events
        .drain(..split)
        .filter(|e| matches!(e.kind, EventKind::Compaction | EventKind::TurnStart))
        .collect();
    events.shrink_to_fit();
    for r in &requests {
        for issue in &r.issues {
            if !issues.contains(issue) {
                issues.insert(issue.clone());
            }
        }
    }
    let unreadable_projects: IndexMap<&str, Harness> = profiles
        .iter()
        .flat_map(|p| {
            p.unreadable_project_files
                .iter()
                .map(|f| (f.as_str(), p.harness))
        })
        .collect();
    for (file, harness) in &unreadable_projects {
        issues.insert(
            format!(
                "{} project settings {file} could not be read or parsed, so it is left out: its project's requests are priced from their transcripts, and what its settings decide there is unresolved",
                harness.product()
            )
            .into(),
        );
    }
    if events
        .iter()
        .any(|e| e.kind == EventKind::Compaction && e.harness != Harness::Antigravity)
    {
        issues.insert(
            "only native informational idle notices attribute applied idle compaction; precomputed alone and final missing boundaries do not establish summary generation or absence"
                .into(),
        );
    }
    let coverage = ScanCoverage {
        t3_unattributed: unplaced.unattributed,
        t3_removed: unplaced.removed,
        unreadable_project_files: unreadable_projects.len() as u64,
        requests: requests.len() as u64,
        source_known: requests
            .iter()
            .filter(|r| r.source.is_some() || r.trigger.is_some())
            .count() as u64,
        tier_known: requests
            .iter()
            .filter(|r| {
                r.parts
                    .iter()
                    .all(|p| p.tier.is_some() && !crate::prices::conditional_tier(r, p))
            })
            .count() as u64,
        missing_usage: requests
            .iter()
            .filter(|r| {
                r.parts
                    .iter()
                    .any(|p| p.usage.window().is_none() || p.usage.output.is_none())
            })
            .count() as u64,
        deferred_files: snapshots.iter().filter(|s| s.deferred_bytes > 0).count() as u64,
        skipped_lines: snapshots.iter().map(|s| s.skipped_lines).sum(),
        skipped_files: snapshots.iter().filter(|s| s.skipped_lines > 0).count() as u64,
        issues: issues.into_iter().map(|issue| issue.to_string()).collect(),
    };
    // Prices that loaded since the last count price the window's requests now.
    if let Some(reading) = &options.reading
        && reading.catalog.get().is_some()
        && !reading.priced()
    {
        crate::tally::recount(reading, &mut requests, &subagents);
    }
    Ok(Scan {
        snapshot_started_at,
        snapshot_finished_at,
        since,
        roots,
        profiles,
        snapshots,
        exposure: crate::model::ExposureScan {
            antigravity,
            ..exposure.finish(&requests, &context_requests, since)
        },
        requests,
        events,
        cache_context: CacheContext {
            requests: context_requests,
            codex: earlier,
            prompts: context_events
                .iter()
                .filter(|e| e.kind == EventKind::TurnStart)
                .cloned()
                .collect(),
            boundaries: context_events
                .into_iter()
                .filter(|e| e.kind == EventKind::Compaction)
                .collect(),
        },
        coverage,
        subagents: subagents.into_values().collect(),
        t3,
        sessions,
        defaults: options.discovery.defaults,
    })
}

/// Mark automatic boundaries that an idle notice reaches through explicit compaction lineage.
///
/// Attribution only ever sets `notice`, so the order notices are visited in does not matter.
fn attribute_idle(
    events: &mut [StructuralEvent],
    ids: &EventIndex,
    compact_parents: &HashMap<Key, Option<Link>>,
    notice_parents: &HashMap<Id, HashSet<Option<Key>>>,
) {
    let notices: Vec<(Millis, Vec<String>, Option<Key>)> = events
        .iter()
        .filter(|e| e.kind == EventKind::IdleNotice)
        .map(|e| {
            let parents = notice_parents.get(&e.id);
            let parent = match parents {
                Some(parents) if parents.len() == 1 => *parents.iter().next().unwrap(),
                _ => None,
            };
            let sessions = e.origins.iter().map(|o| o.session.to_string()).collect();
            (e.time, sessions, parent)
        })
        .collect();
    for (time, sessions, mut parent) in notices {
        let mut visited = HashSet::default();
        while let Some(current) = parent
            && visited.insert(current)
        {
            let Some(Some(link)) = compact_parents.get(&current) else {
                break;
            };
            if let Some(boundary) = &link.boundary {
                if let Some(boundary) = ids.get(events, boundary)
                    && let boundary = &mut events[boundary]
                    && boundary.trigger.as_deref() == Some("auto")
                    && boundary.time <= time
                    && boundary.idle_attribution != IdleAttribution::Notice
                    && boundary
                        .origins
                        .iter()
                        .any(|o| sessions.iter().any(|s| **s == *o.session))
                {
                    boundary.idle_attribution = IdleAttribution::Notice;
                }
                break;
            }
            parent = link.parent;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{Workspace, native_path};
    use serde_json::json;
    use std::path::Path;

    fn options(w: &Workspace) -> ScanOptions {
        w.scan_options()
    }

    #[test]
    fn copied_codex_tier_evidence_is_preserved_or_marked_conflicting() {
        let mut r = crate::test_support::make_request();
        r.harness = Harness::Codex;
        r.parts[0].tier = Some("priority".into());
        let mut missing = r.clone();
        missing.parts[0].tier = None;
        let s = &mut Interner::default();
        let mut requests = Requests::default();
        add(&mut requests, s, r.clone());
        add(&mut requests, s, missing.clone());
        let id = r.id.clone();
        let get = |requests: &Requests| requests.get(&id).unwrap().clone();
        assert_eq!(get(&requests).parts[0].tier.as_deref(), Some("priority"));
        requests = Requests::default();
        add(&mut requests, s, missing);
        add(&mut requests, s, r.clone());
        assert_eq!(get(&requests).parts[0].tier.as_deref(), Some("priority"));
        r.parts[0].tier = Some("default".into());
        add(&mut requests, s, r.clone());
        add(&mut requests, s, r.clone());
        assert_eq!(
            get(&requests)
                .issues
                .iter()
                .filter(|s| &***s == "conflicting effective service tiers")
                .count(),
            1
        );
        assert!(
            get(&requests)
                .issues
                .iter()
                .any(|s| &**s == "conflicting effective service tiers")
        );
        requests = Requests::default();
        r.parts[0].tier = None;
        r.requested_speed = Some(RequestedSpeed {
            tier: Some("fast".into()),
            speed: None,
        });
        add(&mut requests, s, r.clone());
        r.requested_speed.as_mut().unwrap().tier = Some("priority".into());
        add(&mut requests, s, r.clone());
        assert!(get(&requests).issues.is_empty());
        r.requested_speed.as_mut().unwrap().tier = Some("default".into());
        add(&mut requests, s, r.clone());
        assert!(
            get(&requests)
                .issues
                .iter()
                .any(|s| &**s == "conflicting requested service tiers")
        );
        requests = Requests::default();
        r.requested_speed = None;
        r.parts[0].tier = Some("priority".into());
        add(&mut requests, s, r.clone());
        let mut summary = r.clone();
        summary.parts[0].kind = PartKind::Compaction;
        summary.parts[0].tier = Some("default".into());
        add(&mut requests, s, summary);
        assert!(get(&requests).issues.is_empty());
    }

    fn since(options: ScanOptions, instant: &str) -> ScanOptions {
        let instant: jiff::Timestamp = instant.parse().unwrap();
        ScanOptions {
            since: Some(instant.as_millisecond()),
            ..options
        }
    }

    fn write(path: impl AsRef<Path>, contents: impl AsRef<[u8]>) {
        let path = path.as_ref();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    fn append(path: impl AsRef<Path>, contents: &str) {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        file.write_all(contents.as_bytes()).unwrap();
    }

    fn jsonl(records: &[Value]) -> String {
        records.iter().map(|r| format!("{r}\n")).collect()
    }

    /// One Codex rollout line.
    fn line(kind: &str, time: &str, payload: Value) -> Value {
        json!({ "type": kind, "timestamp": time, "payload": payload })
    }

    /// A CLI thread `id` on OpenAI that starts at midnight with `turn`, then `records`.
    fn codex_thread(id: &str, turn: Value, records: &[Value]) -> String {
        let time = "2026-11-01T00:00:00Z";
        let meta = json!({ "id": id, "source": "cli", "model_provider": "openai" });
        let start = [
            line("session_meta", time, meta),
            line("turn_context", time, turn),
        ];
        jsonl(&[&start, records].concat())
    }

    fn private(scan: &Scan) -> bool {
        format!("{scan:?}").contains("SYNTHETIC_PRIVATE")
    }

    fn assistant(session: &str, message: &str) -> Value {
        json!({
            "type": "assistant",
            "sessionId": session,
            "timestamp": "2026-11-01T00:00:00Z",
            "cwd": "/synthetic/project",
            "message": {
                "id": message,
                "model": "claude-opus-5-5",
                "usage": {
                    "input_tokens": 1,
                    "output_tokens": 2,
                    "cache_read_input_tokens": 0,
                    "cache_creation_input_tokens": 0,
                },
            },
        })
    }

    #[test]
    fn a_reused_reading_counter_starts_from_zero_even_when_nothing_is_read() {
        let w = Workspace::new();
        let reading = std::sync::Arc::new(Reading::default());
        reading.total.store(7, Ordering::Relaxed);
        reading.read.store(5, Ordering::Relaxed);
        scan(&ScanOptions {
            reading: Some(reading.clone()),
            ..options(&w)
        })
        .unwrap();
        let progress = |n: &AtomicU64| n.load(Ordering::Relaxed);
        assert_eq!((progress(&reading.total), progress(&reading.read)), (0, 0));
    }

    #[test]
    fn counting_waits_for_the_redraw_and_stays_a_small_share_of_the_scan() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut pace = Pace::new(start);
        assert!(!pace.due(at(99), false));
        assert!(pace.due(at(100), false));
        // A quick count waits only for the next redraw.
        pace.counted(at(100), at(101), false);
        assert!(!pace.due(at(200), false));
        assert!(pace.due(at(201), false));
        // A slow one waits nine times as long as it took, unless prices load meanwhile.
        pace.counted(at(201), at(251), false);
        assert!(!pace.due(at(700), false));
        assert!(pace.due(at(252), true));
        pace.counted(at(252), at(302), true);
        assert!(!pace.due(at(751), true));
        assert!(pace.due(at(752), true));
    }

    /// What a scan counts as it reads, against what the header counts once the scan is
    /// analyzed: across streamed chunks, profiles sharing a history, a subagent's session
    /// and the window, priced at prices that loaded before reading.
    #[test]
    fn the_counts_read_so_far_end_on_the_headers() {
        use crate::replay::{AnalyzeOptions, analyze};
        let w = Workspace::new();
        let projects = w.claude.join("projects/project");
        w.fixture(projects.join("main.jsonl"), "claude.jsonl");
        w.fixture(w.codex.join("sessions/main.jsonl"), "codex.jsonl");
        write(
            projects.join("parent.jsonl"),
            jsonl(&[assistant("parent", "parent-message")]),
        );
        write(
            projects.join("parent/subagents/agent-a.jsonl"),
            jsonl(&[assistant("parent", "child-message")]),
        );
        write(
            projects.join("parent/subagents/agent-a.meta.json"),
            json!({ "agentType": "Explore" }).to_string(),
        );
        let mut old = assistant("old", "old-message");
        old["timestamp"] = json!("2026-10-01T00:00:00Z");
        write(projects.join("old.jsonl"), jsonl(&[old]));
        // A fork whose legacy counter comes before the modern record that supersedes it.
        let codex = std::fs::read_to_string(crate::test_support::fixture_path("codex.jsonl"))
            .unwrap()
            .replace("thread-a", "thread-b");
        let mut lines: Vec<&str> = codex.lines().collect();
        lines.swap(4, 5);
        write(w.codex.join("sessions/copy.jsonl"), lines.join("\n") + "\n");
        // A legacy session, which only counters record.
        let counter = |minute: u32, total: i64| {
            let u = json!({ "input_tokens": total, "cached_input_tokens": 0, "output_tokens": 1 });
            line(
                "event_msg",
                &format!("2026-11-01T00:0{minute}:00Z"),
                json!({ "type": "token_count", "info": { "total_token_usage": u, "last_token_usage": u } }),
            )
        };
        write(
            w.codex.join("sessions/legacy.jsonl"),
            codex_thread(
                "legacy",
                json!({ "model": "gpt-6.1-sol" }),
                &[counter(1, 100), counter(2, 300)],
            ),
        );
        #[cfg(unix)]
        {
            let alternate = w.home.join(".claude-work");
            std::fs::create_dir(&alternate).unwrap();
            std::os::unix::fs::symlink(w.claude.join("projects"), alternate.join("projects"))
                .unwrap();
        }
        let since = timestamp(&json!("2026-10-15T00:00:00Z"));
        let reading = Arc::new(Reading {
            every_record: true,
            ..Reading::default()
        });
        let catalog = crate::test_support::prices();
        reading.catalog.set(catalog.clone()).unwrap();
        let data = scan(&ScanOptions {
            since,
            reading: Some(reading.clone()),
            ..options(&w)
        })
        .unwrap();
        // The counts the scan kept as it read, counting after every record, before the recount
        // after reconciliation could rebuild them: nothing here moves in reconciliation, so
        // they already end on the header's.
        let read = reading.read_end.lock().unwrap().unwrap();
        let counts = || reading.counts.lock().unwrap().unwrap();
        assert_eq!(counts(), read);
        let report = analyze(AnalyzeOptions {
            scan: data,
            catalog: &catalog,
            since,
            now: timestamp(&json!("2026-11-02T00:00:00Z")).unwrap(),
            max_cost_per_use_usd: 1.0,
            reading: Some(&reading),
        })
        .unwrap();
        let settled = counts();
        assert_eq!(
            settled,
            crate::totals::Totals::new(&report, &[], None).counts()
        );
        // The analysis counted every check it ran.
        let checked = reading.checked.lock().unwrap().clone().unwrap();
        assert!(checked.of > 0 && checked.done == checked.of, "{checked:?}");
        // Two Claude requests, one streamed in chunks, a subagent's in its parent's session,
        // Codex's once across its copy, and two legacy counters; the old one is before the
        // window.
        assert_eq!((settled.requests, settled.sessions), (7, 4));
        assert_eq!(
            (read.requests, read.tokens, read.sessions),
            (settled.requests, settled.tokens, settled.sessions)
        );
        assert!(read.spend.is_some() && settled.spend.is_some());
    }

    #[test]
    fn claude_streams_deduplicate_link_source_and_keep_only_structural_metadata() {
        let w = Workspace::new();
        w.fixture(w.claude.join("projects/project/main.jsonl"), "claude.jsonl");
        let data = scan(&options(&w)).unwrap();
        assert_eq!(data.requests.len(), 2);
        assert_eq!(data.requests[0].parts[0].usage.output, Some(20));
        assert_eq!(data.requests[0].source.as_deref(), Some("sdk"));
        assert_eq!(data.requests[0].locations.len(), 2);
        assert_eq!(data.events[0].idle_attribution, IdleAttribution::Unknown);
        assert_eq!(data.events[0].pre_tokens, Some(1100));
        assert_eq!(data.events[0].post_tokens, Some(100));
        assert!(!private(&data));
    }

    #[test]
    fn a_later_copy_of_a_request_fills_its_unrecorded_effort() {
        let w = Workspace::new();
        let mut later = assistant("session", "message");
        later["effort"] = json!("high");
        write(
            w.claude.join("projects/project/main.jsonl"),
            jsonl(&[assistant("session", "message"), later]),
        );
        let data = scan(&options(&w)).unwrap();
        assert_eq!(data.requests.len(), 1);
        assert_eq!(data.requests[0].effort.as_deref(), Some("high"));
    }

    #[test]
    fn a_lifetime_split_fills_in_only_beside_its_own_write_total() {
        let old = Usage {
            write: Some(100),
            write5m: Some(100),
            ..Usage::default()
        };
        let mut same = Usage {
            write: Some(100),
            ..Usage::default()
        };
        fill(&mut same, &old);
        assert_eq!(same.write5m, Some(100));
        let mut other = Usage {
            write: Some(200),
            ..Usage::default()
        };
        fill(&mut other, &old);
        assert_eq!((other.write, other.write5m), (Some(200), None));
        let mut unset = Usage::default();
        fill(&mut unset, &old);
        assert_eq!((unset.write, unset.write5m), (Some(100), Some(100)));
        // A pair completed from two snapshots that no longer sums to the total gives way.
        let mut half = Usage {
            write: Some(100),
            write5m: Some(100),
            ..Usage::default()
        };
        let other_split = Usage {
            write: Some(100),
            write5m: Some(0),
            write1h: Some(100),
            ..Usage::default()
        };
        fill(&mut half, &other_split);
        assert_eq!((half.write5m, half.write1h), (Some(100), None));
        let mut empty = Usage {
            write: Some(100),
            ..Usage::default()
        };
        fill(&mut empty, &other_split);
        assert_eq!((empty.write5m, empty.write1h), (Some(0), Some(100)));
    }

    #[test]
    fn a_filled_subset_never_exceeds_its_total() {
        let old = Usage {
            input: Some(300),
            read: Some(200),
            write: Some(0),
            output: Some(9),
            reasoning: Some(5),
            ..Usage::default()
        };
        let mut new = Usage {
            input: Some(100),
            output: Some(2),
            ..Usage::default()
        };
        fill(&mut new, &old);
        assert_eq!((new.read, new.write, new.reasoning), (None, None, None));
        let mut fits = Usage {
            input: Some(250),
            write: Some(50),
            output: Some(5),
            ..Usage::default()
        };
        fill(&mut fits, &old);
        assert_eq!(
            (fits.read, fits.write, fits.reasoning),
            (Some(200), Some(50), Some(5))
        );
    }

    #[test]
    fn snapshots_of_one_request_keep_what_either_recorded_in_either_order() {
        let w = Workspace::new();
        // The earlier snapshot alone records a cache counter and the tier, the later one the
        // final output, and either one the advisor's model.
        let snapshot = |early: bool, model_early: bool| {
            let mut advisor = json!({"type": "advisor_message", "input_tokens": 9, "output_tokens": if early { 1 } else { 3 }, "cache_creation_input_tokens": 0});
            let mut record = assistant("session", "message");
            if early {
                advisor["cache_read_input_tokens"] = 4.into();
                record["message"]["usage"]["service_tier"] = "standard".into();
            }
            if early == model_early {
                advisor["model"] = "claude-fable-5-2".into();
            }
            record["message"]["usage"]["iterations"] = json!([
                {"type": "message", "input_tokens": 1, "output_tokens": 2, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0},
                advisor,
            ]);
            record
        };
        // In either order, as copies of a transcript may be read.
        for records in [true, false].into_iter().flat_map(|m| {
            [
                [snapshot(true, m), snapshot(false, m)],
                [snapshot(false, m), snapshot(true, m)],
            ]
        }) {
            write(
                w.claude.join("projects/project/main.jsonl"),
                jsonl(&records),
            );
            let data = scan(&options(&w)).unwrap();
            assert_eq!(data.requests.len(), 1);
            let parts = &data.requests[0].parts;
            assert_eq!(parts[0].tier.as_deref(), Some("standard"));
            let advisor = &parts[1];
            assert_eq!(
                (
                    advisor.model.as_deref(),
                    advisor.usage.output,
                    advisor.usage.read
                ),
                (Some("claude-fable-5-2"), Some(3), Some(4))
            );
        }
    }

    #[test]
    fn a_compact_request_keeps_its_advisor_call() {
        let w = Workspace::new();
        let mut record = assistant("session", "message");
        record["querySource"] = "compact".into();
        record["message"]["usage"]["iterations"] = json!([
            {"type": "message", "input_tokens": 1, "output_tokens": 2},
            {"type": "advisor_message", "model": "claude-fable-5-2", "input_tokens": 9, "output_tokens": 1},
            {"type": "future_kind", "input_tokens": 5, "output_tokens": 1},
        ]);
        write(
            w.claude.join("projects/project/main.jsonl"),
            jsonl(&[record]),
        );
        let data = scan(&options(&w)).unwrap();
        let kinds: Vec<_> = data.requests[0].parts.iter().map(|p| p.kind).collect();
        assert_eq!(
            kinds,
            [
                PartKind::Compaction,
                PartKind::Advisor,
                PartKind::UnknownCompaction
            ]
        );
    }

    #[test]
    fn codex_response_usage_replaces_overlapping_totals_and_duplicate_response_ids() {
        let w = Workspace::new();
        w.fixture(w.codex.join("sessions/main.jsonl"), "codex.jsonl");
        let data = scan(&options(&w)).unwrap();
        assert_eq!(data.requests.len(), 1);
        assert_eq!(data.requests[0].parts[0].usage.input, Some(1000));
        assert_eq!(data.requests[0].parts[0].usage.reasoning, Some(20));
        assert_eq!(data.requests[0].evidence, RequestEvidence::Measured);
        assert_eq!(data.events.last().unwrap().kind, EventKind::TurnEnd);
        assert!(!private(&data));
    }

    // Creating the shared directory needs a symlink, which Windows reserves for privileged users.
    #[cfg(unix)]
    #[test]
    fn shared_directories_are_read_once_keep_profile_aliases_and_include_nested_subagents() {
        use crate::model::{RootState, Ttl};
        let w = Workspace::new();
        let alternate = w.home.join(".claude-work");
        std::fs::create_dir(&alternate).unwrap();
        std::os::unix::fs::symlink(w.claude.join("projects"), alternate.join("projects")).unwrap();
        write(
            alternate.join("settings.json"),
            json!({ "promptCacheTtl": "1h" }).to_string(),
        );
        w.fixture(w.claude.join("projects/project/main.jsonl"), "claude.jsonl");
        write(
            w.claude.join("projects/project/main/subagents/agent.jsonl"),
            jsonl(&[assistant("child", "child-message")]),
        );
        let data = scan(&options(&w)).unwrap();
        assert_eq!(data.snapshots.len(), 2);
        assert_eq!(data.requests.len(), 3);
        assert!(data.requests.iter().all(|r| r.profiles.len() == 2));
        let subagents = data.requests.iter().filter(|r| r.agent == Agent::Subagent);
        assert_eq!(subagents.count(), 1);
        let mut selected = options(&w);
        selected.discovery.claude_dirs = vec![native_path(&alternate)];
        let selected = scan(&selected).unwrap();
        assert_eq!(selected.profiles.len(), 1);
        assert!(
            selected
                .roots
                .iter()
                .any(|r| r.path == native_path(&w.claude) && r.status == RootState::Excluded)
        );
        assert_eq!(selected.profiles[0].ttl.main.value, Some(Ttl::OneHour));
    }

    #[test]
    fn subagent_types_come_from_metadata_or_records_and_never_keep_the_task() {
        let w = Workspace::new();
        let dir = w.claude.join("projects/project/parent/subagents");
        let mut explore = assistant("parent", "explore-message");
        explore["effort"] = json!("medium");
        write(dir.join("agent-a.jsonl"), jsonl(&[explore]));
        write(
            dir.join("agent-a.meta.json"),
            json!({
                "agentType": "Explore",
                "isBuiltIn": true,
                "model": "haiku",
                "effort": "low",
                "description": "SYNTHETIC_PRIVATE task",
            })
            .to_string(),
        );
        // No metadata file: the records name the type.
        let mut older = assistant("parent", "older-message");
        older["attributionAgent"] = json!("reviewer");
        write(dir.join("agent-b.jsonl"), jsonl(&[older]));
        // Unreadable metadata records nothing rather than failing the scan.
        write(
            dir.join("agent-c.jsonl"),
            jsonl(&[assistant("parent", "c")]),
        );
        write(dir.join("agent-c.meta.json"), "{");
        let data = scan(&options(&w)).unwrap();
        let kinds: Vec<(&str, Option<&str>, Option<&str>)> = data
            .subagents
            .iter()
            .map(|s| (s.kind.as_str(), s.model.as_deref(), s.effort.as_deref()))
            .collect();
        assert_eq!(
            kinds,
            [
                ("Explore", Some("haiku"), Some("low")),
                ("reviewer", None, None),
                (UNRECORDED, None, None),
            ]
        );
        let first = &data.subagents[0];
        assert_eq!(first.built_in, Some(true));
        assert_eq!(first.parent.as_deref(), Some(identity("parent").as_str()));
        let explore = data
            .requests
            .iter()
            .find(|r| r.session == first.session)
            .unwrap();
        assert_eq!(explore.effort.as_deref(), Some("medium"));
        assert!(!private(&data));
    }

    #[test]
    fn codex_subagents_are_named_by_role_or_source_with_their_effort() {
        let w = Workspace::new();
        let thread = |id: &str, source: Value| {
            let mut meta = line(
                "session_meta",
                "2026-11-01T00:00:00Z",
                json!({ "id": id, "source": source, "model_provider": "openai" }),
            );
            // Every thread names its root; a review names no other parent.
            meta["payload"]["session_id"] = json!("thread-root");
            meta
        };
        let spawn = |role: Value| {
            json!({ "subagent": { "thread_spawn": {
            "parent_thread_id": "thread-a", "depth": 1, "agent_role": role,
        } } })
        };
        let turn = line(
            "turn_context",
            "2026-11-01T00:00:00Z",
            json!({ "turn_id": "turn-x", "model": "gpt-6.1-sol", "effort": "low" }),
        );
        for (name, source) in [
            ("default", spawn(Value::Null)),
            ("explorer", spawn(json!("explorer"))),
            ("review", json!({ "subagent": "review" })),
        ] {
            let usage = json!({
                "type": "token_usage_record",
                "timestamp": "2026-11-01T00:00:01Z",
                "payload": { "response_id": format!("response-{name}"), "turn_id": "turn-x",
                    "usage": { "input_tokens": 10, "output_tokens": 1 } },
            });
            write(
                w.codex.join(format!("sessions/{name}.jsonl")),
                jsonl(&[
                    thread(&format!("thread-{name}"), source),
                    turn.clone(),
                    usage,
                ]),
            );
        }
        let data = scan(&options(&w)).unwrap();
        let mut kinds: Vec<(&str, bool)> = data
            .subagents
            .iter()
            .map(|s| (s.kind.as_str(), s.native))
            .collect();
        kinds.sort();
        assert_eq!(
            kinds,
            [("default", false), ("explorer", false), ("review", true)]
        );
        // Spawns keep their immediate parent; only the review falls back to the root.
        let parent = |thread: &str| Some(Text::from(id(&json!(thread)).unwrap()));
        for s in &data.subagents {
            let expected = if s.native { "thread-root" } else { "thread-a" };
            assert_eq!(s.parent, parent(expected), "{}", s.kind);
        }
        assert!(
            data.requests
                .iter()
                .all(|r| r.agent == Agent::Subagent && r.effort.as_deref() == Some("low"))
        );
    }

    #[test]
    fn a_line_past_the_cap_leaves_later_requests_unpriced_until_a_readable_model() {
        let w = Workspace::new();
        let line = |kind: &str, second: u32, payload: Value| {
            line(kind, &format!("2026-11-01T00:00:0{second}Z"), payload)
        };
        let usage = |id: &str, second| {
            line(
                "token_usage_record",
                second,
                json!({ "response_id": id, "usage": { "input_tokens": 10, "cached_input_tokens": 0, "output_tokens": 1 } }),
            )
        };
        // A model change too long to read, which must not leave "a2" priced as the old model.
        let unread = line(
            "turn_context",
            2,
            json!({ "model": "gpt-5.6", "pad": "x".repeat(MAX_LINE) }),
        );
        write(
            w.codex.join("sessions/long.jsonl"),
            jsonl(&[
                line(
                    "session_meta",
                    0,
                    json!({ "id": "thread-a", "source": "cli", "model_provider": "openai" }),
                ),
                line("turn_context", 0, json!({ "model": "gpt-5.4" })),
                usage("a1", 1),
                unread,
                usage("a2", 3),
                line("turn_context", 4, json!({ "model": "gpt-5.4" })),
                usage("a3", 5),
            ]),
        );
        let data = scan(&options(&w)).unwrap();
        let models: Vec<Option<&str>> = data.requests.iter().map(|r| r.model.as_deref()).collect();
        assert_eq!(models, [Some("gpt-5.4"), None, Some("gpt-5.4")]);
        assert_eq!(data.coverage.skipped_lines, 1);
        // The session's provider outlives the reset, so a readable model prices again.
        let catalog = crate::test_support::prices();
        let priced: Vec<bool> = data
            .requests
            .iter()
            .map(|r| {
                crate::prices::price_request(&catalog, r)
                    .total_usd
                    .is_some()
            })
            .collect();
        assert_eq!(priced, [true, false, true]);
    }

    #[test]
    fn codex_keeps_pre_window_starts_and_model_changes_without_usage() {
        let w = Workspace::new();
        let usage = |id: &str, time: &str| {
            line(
                "token_usage_record",
                time,
                json!({ "response_id": id, "usage": { "input_tokens": 10, "output_tokens": 1 } }),
            )
        };
        write(
            w.codex.join("sessions/parent.jsonl"),
            jsonl(&[
                line(
                    "session_meta",
                    "2026-10-01T00:00:00Z",
                    json!({ "id": "thread-a", "source": "cli" }),
                ),
                line(
                    "turn_context",
                    "2026-10-01T00:00:00Z",
                    json!({ "model": "gpt-6-luna" }),
                ),
                usage("a1", "2026-10-01T00:00:01Z"),
                usage("a2", "2026-10-01T00:00:02Z"),
                line(
                    "turn_context",
                    "2026-10-02T00:00:00Z",
                    json!({ "model": "gpt-6.1-sol" }),
                ),
                usage("a3", "2026-10-02T00:00:01Z"),
                // A mid-turn switch the record names, then a record that names none.
                line(
                    "token_usage_record",
                    "2026-10-02T00:00:02Z",
                    json!({ "response_id": "a4", "model": "gpt-6.2-astra",
                        "usage": { "input_tokens": 10, "output_tokens": 1 },
                        "thread_token_usage": { "input_tokens": 40, "output_tokens": 4 } }),
                ),
                // The token_count Codex writes after it repeats it, not a switch back.
                line(
                    "event_msg",
                    "2026-10-02T00:00:02Z",
                    json!({ "type": "token_count", "info": {
                        "total_token_usage": { "input_tokens": 40, "output_tokens": 4 },
                        "last_token_usage": { "input_tokens": 10, "output_tokens": 1 } } }),
                ),
                usage("a5", "2026-10-02T00:00:03Z"),
                usage("a6", "2026-11-02T00:00:01Z"),
            ]),
        );
        let data = scan(&since(options(&w), "2026-11-01T00:00:00Z")).unwrap();
        assert_eq!(data.requests.len(), 1);
        // The transcript's first request and its model change, but not their cost.
        let earlier: Vec<(Millis, Option<&str>, usize)> = data
            .cache_context
            .codex
            .iter()
            .map(|r| (r.time, r.model.as_deref(), r.parts.len()))
            .collect();
        let at = |t: &str| crate::safe::parse_instant(t).unwrap();
        assert_eq!(
            earlier,
            [
                (at("2026-10-01T00:00:01Z"), Some("gpt-6-luna"), 0),
                (at("2026-10-02T00:00:01Z"), Some("gpt-6.1-sol"), 0),
                (at("2026-10-02T00:00:02Z"), Some("gpt-6.2-astra"), 0),
                (at("2026-10-02T00:00:03Z"), Some("gpt-6.1-sol"), 0),
            ]
        );
        assert!(data.cache_context.requests.is_empty());
    }

    #[test]
    fn lengths_freeze_before_reading_and_unterminated_records_and_appends_are_deferred() {
        let w = Workspace::new();
        let file = w.claude.join("projects/project/active.jsonl");
        write(
            &file,
            "{\"type\":\"custom-title\"}\n{\"private\":\"SYNTHETIC_PRIVATE",
        );
        let mut discovery = discover(&options(&w).discovery).unwrap();
        let snapshot = &mut discovery.snapshots[0];
        append(&file, "_REPLY\"}\n{\"type\":\"new\"}\n");
        let records = read_snapshot(snapshot).unwrap().map(Result::unwrap).count();
        assert_eq!(records, 1);
        assert!(snapshot.deferred_bytes > 0);
        assert_eq!(snapshot.lines, 1);
        assert!(std::fs::metadata(&file).unwrap().len() > snapshot.bytes);
    }

    #[test]
    fn a_line_past_the_cap_is_unreadable_without_being_held_whole() {
        let w = Workspace::new();
        let file = w.claude.join("projects/project/long.jsonl");
        // A long line within one chunk, one across chunks, and a long unterminated last one.
        let long = format!("{{\"mcp__long__tool\":\"{}\"}}", "x".repeat(CHUNK));
        write(
            &file,
            format!("{{}}\n{}\n{{}}\n{long}\n{{}}\n{long}", "y".repeat(40)),
        );
        let mut discovery = discover(&options(&w).discovery).unwrap();
        let snapshot = &mut discovery.snapshots[0];
        let mut records = read_snapshot(snapshot).unwrap();
        records.max_line = 32;
        let lines: Vec<u64> = records.map(|r| r.unwrap().1.line).collect();
        assert_eq!(lines, [1, 3, 5]);
        assert_eq!((snapshot.lines, snapshot.skipped_lines), (5, 2));
        assert_eq!(snapshot.deferred_bytes, long.len() as u64);
        // A line too long to search could have named anything.
        assert!(snapshot.unreadable.unsearched_line());
        assert!(snapshot.unreadable.names_every("absent"));

        // `read_line` holds at most the cap, consuming the rest of the line.
        let mut line = vec![];
        let mut input = std::io::BufReader::with_capacity(4, &b"abc\nabcdefgh\nab"[..]);
        let mut read = || read_line(&mut input, &mut line, 4).unwrap();
        let line_of = |bytes, finished, oversized| Line {
            bytes,
            finished,
            oversized,
        };
        assert_eq!(read(), line_of(4, true, false));
        assert_eq!(read(), line_of(9, true, true));
        assert_eq!(read(), line_of(2, false, false));
        assert_eq!(read(), line_of(0, false, false));
    }

    #[test]
    fn invalid_selected_usage_fails_safely_while_unreadable_lines_are_counted_and_skipped() {
        let w = Workspace::new();
        let file = w.claude.join("projects/project/bad.jsonl");
        write(
            &file,
            "{\"timestamp\":\"2020-01-01T00:00:00Z\",\"type\":\"assistant\",\"message\":{\"usage\":{\"input_tokens\":\"bad\"}}}\n",
        );
        let windowed = since(options(&w), "2026-01-01T00:00:00Z");
        assert_eq!(scan(&windowed).unwrap().requests.len(), 0);
        append(
            &file,
            "{\"type\":\"assistant\",\"private\":\"SYNTHETIC_PRIVATE_REPLY\", broken}\n[1]\n",
        );
        let error = scan(&options(&w)).unwrap_err();
        assert_eq!(error.location.as_ref().map(|l| l.line), Some(1));
        assert!(!error.message.contains("SYNTHETIC_PRIVATE"));
        let skipped = scan(&windowed).unwrap();
        assert_eq!(skipped.coverage.skipped_lines, 2);
        assert_eq!(skipped.coverage.skipped_files, 1);
    }

    #[test]
    fn earlier_prompts_are_context_and_earlier_tool_results_never_fail() {
        let w = Workspace::new();
        let user = |time: &str, content: Value| {
            json!({
                "type": "user",
                "sessionId": "s",
                "uuid": format!("u-{time}"),
                "timestamp": time,
                "message": { "role": "user", "content": content },
            })
        };
        write(
            w.claude.join("projects/project/main.jsonl"),
            jsonl(&[
                user("2025-12-31T00:00:00Z", json!("SYNTHETIC_PRIVATE_PROMPT")),
                user(
                    "2025-12-31T00:01:00Z",
                    json!([{ "type": "tool_result", "tool_use_id": 7 }]),
                ),
                user("2026-01-02T00:00:00Z", json!("SYNTHETIC_PRIVATE_PROMPT")),
            ]),
        );
        let data = scan(&since(options(&w), "2026-01-01T00:00:00Z")).unwrap();
        assert_eq!(data.cache_context.prompts.len(), 1);
        assert_eq!(data.cache_context.prompts[0].kind, EventKind::TurnStart);
        assert_eq!(data.events.len(), 1);
        assert!(!private(&data));
    }

    #[test]
    fn legacy_counters_use_last_usage_ignore_repeated_totals_and_mark_resets_unknown() {
        let w = Workspace::new();
        let mut records = vec![];
        let u = |n: i64| {
            json!({
                "input_tokens": n,
                "cached_input_tokens": 0,
                "output_tokens": n,
                "reasoning_output_tokens": 0,
            })
        };
        for (minute, total, last) in [
            (1, 100, Some(100)),
            (2, 100, Some(100)),
            (3, 300, Some(200)),
            (4, 10, None),
            (5, 30, None),
        ] {
            let mut info = json!({ "total_token_usage": u(total) });
            if let Some(last) = last {
                info["last_token_usage"] = u(last);
            }
            records.push(line(
                "event_msg",
                &format!("2026-11-01T00:0{minute}:00Z"),
                json!({ "type": "token_count", "info": info }),
            ));
        }
        let turn = json!({ "model": "gpt-5.4", "service_tier": "standard" });
        write(
            w.codex.join("sessions/legacy.jsonl"),
            codex_thread("legacy", turn, &records),
        );
        let data = scan(&options(&w)).unwrap();
        assert_eq!(data.requests.len(), 4);
        let inputs: Vec<_> = data
            .requests
            .iter()
            .map(|r| r.parts[0].usage.input)
            .collect();
        assert_eq!(inputs, [Some(100), Some(200), None, Some(20)]);
        assert!(!data.requests[2].issues.is_empty());
    }

    #[test]
    fn legacy_totals_before_the_window_start_the_first_delta_inside_it() {
        let w = Workspace::new();
        let u = |input: Value| json!({ "input_tokens": input, "cached_input_tokens": 0, "output_tokens": 1 });
        let total = |time: &str, input: Value| {
            line(
                "event_msg",
                time,
                json!({ "type": "token_count", "info": { "total_token_usage": u(input) } }),
            )
        };
        let inputs = |later: &[Value]| {
            let turn = json!({ "model": "gpt-5.4", "service_tier": "standard" });
            write(
                w.codex.join("sessions/legacy.jsonl"),
                codex_thread("legacy", turn, later),
            );
            let window = since(options(&w), "2026-11-01T00:02:00Z");
            let start = window.since.unwrap();
            [Reach::History, Reach::Replay].map(|reach| {
                let data = scan(&ScanOptions {
                    reach,
                    ..window.clone()
                })
                .unwrap();
                data.requests
                    .iter()
                    .filter(|r| r.time >= start)
                    .map(|r| r.parts[0].usage.input)
                    .collect::<Vec<_>>()
            })
        };
        let before = total("2026-11-01T00:01:00Z", json!(100));
        let first = total("2026-11-01T00:03:00Z", json!(250));
        let second = total("2026-11-01T00:04:00Z", json!(400));
        // The first request in the window bills only what it added to the earlier total.
        let both = |inputs: [Option<i64>; 2]| [inputs.to_vec(), inputs.to_vec()];
        let valid = both([Some(150), Some(150)]);
        assert_eq!(
            inputs(&[before.clone(), first.clone(), second.clone()]),
            valid
        );
        // A malformed total before the window leaves the next delta unknown, not the whole
        // total, and a replay bills nothing across it either.
        let malformed = total("2026-11-01T00:01:30Z", json!("bad"));
        assert_eq!(
            inputs(&[before.clone(), malformed, first.clone(), second.clone()]),
            both([None, Some(150)])
        );
        // A malformed request usage beside a valid total moves the baseline to that total.
        let mut last = total("2026-11-01T00:01:30Z", json!(200));
        last["payload"]["info"]["last_token_usage"] = u(json!("bad"));
        assert_eq!(
            inputs(&[before.clone(), last, first.clone(), second.clone()]),
            both([Some(50), Some(150)])
        );
        // A malformed record holding no usage keeps the total before it.
        let tool = line(
            "response_item",
            "2026-11-01T00:01:30Z",
            json!({ "type": "function_call", "call_id": "", "name": "shell" }),
        );
        assert_eq!(inputs(&[before, tool, first, second]), valid);
    }

    #[test]
    fn only_a_replay_reads_past_a_malformed_record_before_the_window() {
        let w = Workspace::new();
        let records = [
            line(
                "session_meta",
                "2026-11-01T00:00:00Z",
                json!({ "id": 5, "source": "cli", "model_provider": "openai" }),
            ),
            line(
                "turn_context",
                "2026-11-01T00:03:00Z",
                json!({ "model": "gpt-5.4", "service_tier": "standard" }),
            ),
        ];
        write(w.codex.join("sessions/bad.jsonl"), jsonl(&records));
        let window = since(options(&w), "2026-11-01T00:02:00Z");
        let reach = |reach| {
            scan(&ScanOptions {
                reach,
                ..window.clone()
            })
            .map(|_| ())
            .map_err(|e| e.message)
        };
        let failed = Err("missing request or session identity".to_string());
        assert_eq!(reach(Reach::Window), failed);
        assert_eq!(reach(Reach::History), failed);
        assert_eq!(reach(Reach::Replay), Ok(()));
    }

    #[test]
    fn a_replay_discovers_instructions_only_for_the_window() {
        let w = Workspace::new();
        let old = w.home.join("old");
        let new = w.home.join("new");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::create_dir_all(&new).unwrap();
        let path = |p: &Path| p.to_str().unwrap().to_string();
        let mut before = assistant("session", "a");
        before["cwd"] = json!(path(&old));
        let mut inside = assistant("session", "b");
        inside["cwd"] = json!(path(&new));
        inside["timestamp"] = json!("2026-11-01T00:03:00Z");
        write(
            w.claude.join("projects/project/session.jsonl"),
            jsonl(&[before, inside]),
        );
        let data = scan(&ScanOptions {
            reach: Reach::Replay,
            ..since(options(&w), "2026-11-01T00:02:00Z")
        })
        .unwrap();
        assert_eq!(data.requests.len(), 2);
        let memory = data
            .profiles
            .iter()
            .find_map(|p| p.memory.as_ref())
            .unwrap();
        assert_eq!(
            memory.instructed.keys().cloned().collect::<Vec<_>>(),
            [path(&new)]
        );
    }

    #[test]
    fn usage_validates_subset_invariants_and_keeps_missing_write_counters() {
        let codex = |v: Value| usage(&v, Harness::Codex).map_err(|e| e.message);
        let u = codex(json!({
            "input_tokens": 100,
            "output_tokens": 20,
            "cached_input_tokens": 30,
            "reasoning_output_tokens": 10,
        }))
        .unwrap();
        assert_eq!((u.write, u.output), (None, Some(20)));
        assert_eq!(
            codex(json!({ "input_tokens": 10, "cached_input_tokens": 11, "output_tokens": 1 })),
            Err("cache subsets exceed total input".into())
        );
        let negative = json!({ "input_tokens": 10, "output_tokens": -1 });
        assert!(usage(&negative, Harness::Claude).is_err());
        assert_eq!(
            codex(json!({ "input_tokens": 10, "output_tokens": 5, "reasoning_output_tokens": 6 })),
            Err("reasoning subset exceeds output".into())
        );
        let split = json!({
            "cache_creation_input_tokens": 3,
            "cache_creation": { "ephemeral_5m_input_tokens": 1, "ephemeral_1h_input_tokens": 1 },
        });
        assert_eq!(
            usage(&split, Harness::Claude).map_err(|e| e.message),
            Err("cache write lifetime counts disagree with total".into())
        );
        let unsplit = json!({
            "cache_creation_input_tokens": 3,
            "cache_creation": { "ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 0 },
        });
        let u = usage(&unsplit, Harness::Claude).unwrap();
        assert_eq!((u.write, u.write5m, u.write1h), (Some(3), None, None));
    }

    #[test]
    fn polling_loops_need_a_loop_and_a_sleep() {
        for command in [
            "while ! test -f done; do sleep 30; done",
            "until gh pr checks 1; do sleep 60; done",
            "for i in $(seq 10); do curl -s x && break; sleep 5; done",
        ] {
            assert!(polling_loop(command), "{command}");
        }
        for command in [
            "sleep 300",
            "cargo build && sleep 1",
            "for f in *.rs; do wc -l $f; done",
            "./sleeper --while",
        ] {
            assert!(!polling_loop(command), "{command}");
        }
    }

    #[test]
    fn separate_subagent_files_do_not_share_a_session_when_parent_ids_match() {
        let w = Workspace::new();
        for name in ["agent-a", "agent-b"] {
            write(
                w.claude
                    .join(format!("projects/project/main/subagents/{name}.jsonl")),
                jsonl(&[assistant("same-parent", name)]),
            );
        }
        let data = scan(&options(&w)).unwrap();
        assert_eq!(data.requests.len(), 2);
        assert_ne!(data.requests[0].session, data.requests[1].session);
        assert_eq!(data.requests[0].cwd.as_deref(), Some("/synthetic/project"));
    }

    #[test]
    fn unlinked_api_attempts_expose_missing_usage_instead_of_disappearing() {
        let w = Workspace::new();
        write(
            w.claude.join("projects/project/main.jsonl"),
            jsonl(&[json!({
                "type": "api-request",
                "id": "orphan",
                "isSidechain": true,
                "sessionId": "session",
                "timestamp": "2026-11-01T00:00:00Z",
                "querySource": "sdk",
                "params": {
                    "model": "claude-opus-5-5",
                    "max_tokens": 1234,
                    "service_tier": "standard",
                    "messages": [{ "content": "SYNTHETIC_PRIVATE_PROMPT" }],
                },
            })]),
        );
        let data = scan(&options(&w)).unwrap();
        assert_eq!(data.requests.len(), 1);
        assert_eq!(data.coverage.missing_usage, 1);
        let r = &data.requests[0];
        assert_eq!(r.attempt.as_ref().unwrap().max_output_tokens, Some(1234));
        assert_eq!(r.agent, Agent::Subagent);
        assert_eq!(r.parts[0].tier, None);
        let requested = r.requested_speed.as_ref().unwrap();
        assert_eq!(requested.tier.as_deref(), Some("standard"));
        assert!(!private(&data));
        assert_eq!(r.evidence, RequestEvidence::Unknown);
        assert!(r.issues.join(" ").contains("no linked assistant usage"));
    }

    #[test]
    fn nested_codex_settings_and_trigger_attribution_keep_only_whitelisted_metadata() {
        let w = Workspace::new();
        let file = w.codex.join("sessions/main.jsonl");
        w.fixture(&file, "codex.jsonl");
        let raw = std::fs::read_to_string(&file).unwrap();
        let mut lines: Vec<String> = raw.trim_end().split('\n').map(str::to_string).collect();
        let applied = line(
            "event_msg",
            "2026-11-01T00:00:00Z",
            json!({
                "type": "thread_settings_applied",
                "thread_settings": {
                    "service_tier": "fast",
                    "model_provider_id": "openai",
                    "model": "gpt-6.1-sol",
                    "developer_instructions": "SYNTHETIC_PRIVATE",
                },
            }),
        );
        // After the fixture's own settings, which it then overrides.
        lines.insert(4, applied.to_string());
        write(&file, lines.join("\n") + "\n");
        let data = scan(&options(&w)).unwrap();
        let r = &data.requests[0];
        assert_eq!(r.parts[0].tier, None);
        let requested = r.requested_speed.as_ref().unwrap();
        assert_eq!(requested.tier.as_deref(), Some("fast"));
        assert_eq!(r.source.as_deref(), Some("cli"));
        assert!(!private(&data));
    }

    #[test]
    fn large_utf8_records_span_chunks_and_a_shrunk_snapshot_fails() {
        let w = Workspace::new();
        let file = w.claude.join("projects/project/large.jsonl");
        // Longer than one read, so the record is assembled across chunks.
        let title = "😀".repeat(CHUNK / 4 + 40_000);
        let record = json!({ "type": "custom-title", "title": title });
        write(&file, record.to_string() + "\n");
        let mut discovery = discover(&options(&w).discovery).unwrap();
        let snapshot = &mut discovery.snapshots[0];
        let parsed = read_snapshot(snapshot).unwrap().map(Result::unwrap).count();
        assert_eq!((parsed, snapshot.skipped_lines), (1, 0));
        let mut original = discover(&options(&w).discovery).unwrap();
        write(&file, "{}\n");
        let error = read_snapshot(&mut original.snapshots[0]).err().unwrap();
        assert_eq!(
            error.message,
            "transcript changed identity or shrank after snapshot"
        );
        let mut absent = options(&w).discovery;
        absent.claude_dirs = vec![native_path(w.home.join("absent"))];
        assert!(discover(&absent).is_err());
    }

    #[test]
    fn copied_claude_boundaries_deduplicate_across_changed_session_ids() {
        let w = Workspace::new();
        let file = w.claude.join("projects/project/main.jsonl");
        w.fixture(&file, "claude.jsonl");
        let copy = std::fs::read_to_string(&file).unwrap();
        write(
            w.claude.join("projects/project/copy.jsonl"),
            copy.replace("session-a", "session-copy"),
        );
        let result = scan(&options(&w)).unwrap();
        assert_eq!(result.requests.len(), 2);
        let compactions: Vec<_> = result
            .events
            .iter()
            .filter(|e| e.kind == EventKind::Compaction)
            .collect();
        assert_eq!(compactions.len(), 1);
        let sessions: HashSet<_> = compactions[0].origins.iter().map(|o| &o.session).collect();
        assert_eq!(sessions.len(), 2);
    }

    #[test]
    fn legacy_codex_copied_turn_identities_deduplicate_across_fork_session_metadata() {
        let w = Workspace::new();
        let turn =
            json!({ "turn_id": "shared-turn", "model": "gpt-5.4", "service_tier": "standard" });
        let raw = codex_thread(
            "parent",
            turn,
            &[line(
                "event_msg",
                "2026-11-01T00:01:00Z",
                json!({
                    "type": "token_count",
                    "info": {
                        "total_token_usage": { "input_tokens": 100, "output_tokens": 10 },
                        "last_token_usage": { "input_tokens": 100, "output_tokens": 10 },
                    },
                }),
            )],
        );
        write(w.codex.join("sessions/parent.jsonl"), &raw);
        let fork = raw.replacen(
            "\"id\":\"parent\"",
            "\"id\":\"fork\",\"forked_from_id\":\"parent\"",
            1,
        );
        write(w.codex.join("sessions/fork.jsonl"), fork);
        let result = scan(&options(&w)).unwrap();
        assert_eq!(result.requests.len(), 1);
        assert_eq!(result.requests[0].locations.len(), 2);
    }

    #[test]
    fn an_advisor_iteration_keeps_only_its_own_model() {
        let usage = |model: Option<&str>| {
            let mut advisor = serde_json::json!({"type": "advisor_message", "input_tokens": 9, "output_tokens": 1});
            if let Some(m) = model {
                advisor["model"] = m.into();
            }
            serde_json::json!({
                "input_tokens": 5,
                "output_tokens": 1,
                "service_tier": "standard",
                "iterations": [{"type": "message", "input_tokens": 5, "output_tokens": 1}, advisor],
            })
        };
        let executor = Some(Text::from("claude-sonnet-5-5"));
        let parts = claude_parts(&usage(Some("claude-opus-5-5")), executor.clone()).unwrap();
        assert_eq!(parts[0].model.as_deref(), Some("claude-sonnet-5-5"));
        assert_eq!(parts[1].model.as_deref(), Some("claude-opus-5-5"));
        // Nor the executor's tier: Priority Tier is committed per model.
        assert_eq!(parts[1].tier, None);
        let parts = claude_parts(&usage(None), executor).unwrap();
        assert_eq!(parts[1].model, None);
    }

    #[test]
    fn a_codex_turn_end_carries_the_usable_window_recorded_before_it() {
        let w = Workspace::new();
        let end = |minute: u8, turn: &str| {
            line(
                "event_msg",
                &format!("2026-11-01T00:{minute:02}:00Z"),
                json!({ "type": "task_complete", "turn_id": turn }),
            )
        };
        let turn = json!({ "turn_id": "first", "model": "gpt-6.1-sol" });
        let raw = codex_thread(
            "thread",
            turn,
            &[
                end(1, "first"),
                line(
                    "event_msg",
                    "2026-11-01T00:02:00Z",
                    json!({
                        "type": "token_count",
                        "info": {
                            "total_token_usage": { "input_tokens": 100, "output_tokens": 10 },
                            "last_token_usage": { "input_tokens": 100, "output_tokens": 10 },
                            "model_context_window": 258400,
                        },
                    }),
                ),
                end(3, "second"),
                line(
                    "turn_context",
                    "2026-11-01T00:04:00Z",
                    json!({ "turn_id": "third", "model": "gpt-6.1-luna" }),
                ),
                end(5, "third"),
                line(
                    "event_msg",
                    "2026-11-01T00:06:00Z",
                    json!({
                        "type": "token_count",
                        "info": {
                            "last_token_usage": { "input_tokens": 100, "output_tokens": 10 },
                            "model_context_window": 380000,
                        },
                    }),
                ),
                end(7, "fourth"),
                line(
                    "event_msg",
                    "2026-11-01T00:08:00Z",
                    json!({
                        "type": "thread_settings_applied",
                        "thread_settings": { "model": "gpt-6.1-sol" },
                    }),
                ),
                line(
                    "turn_context",
                    "2026-11-01T00:09:00Z",
                    json!({ "turn_id": "fifth", "model": "gpt-6.1-sol" }),
                ),
                end(10, "fifth"),
            ],
        );
        write(w.codex.join("sessions/thread.jsonl"), &raw);
        let result = scan(&options(&w)).unwrap();
        let windows: Vec<Option<i64>> = result
            .events
            .iter()
            .filter(|e| e.kind == EventKind::TurnEnd)
            .map(|e| e.usable_window)
            .collect();
        // The window belongs to the model that recorded it, so a switch forgets it, whether
        // a turn's context or the thread's settings record the switch.
        assert_eq!(windows, [None, Some(258_400), None, Some(380_000), None]);
    }

    #[test]
    fn a_later_snapshot_of_a_reply_keeps_the_tier_a_boundary_is_priced_from() {
        let w = Workspace::new();
        let reply = |id: &str, tier: Option<&str>| {
            let mut record = assistant("session", id);
            let mut iteration = json!({"type": "message", "input_tokens": 1, "output_tokens": 2});
            if let Some(tier) = tier {
                iteration["service_tier"] = tier.into();
            }
            record["message"]["usage"]["iterations"] = json!([iteration]);
            record
        };
        let boundary = json!({
            "type": "system",
            "subtype": "compact_boundary",
            "sessionId": "session",
            "uuid": "boundary",
            "timestamp": "2026-11-01T00:00:01Z",
            "compactMetadata": { "trigger": "auto" },
        });
        let pricing = |records: &[Value]| {
            write(w.claude.join("projects/project/main.jsonl"), jsonl(records));
            let data = scan(&options(&w)).unwrap();
            let e = data
                .events
                .iter()
                .find(|e| e.kind == EventKind::Compaction)
                .expect("a boundary");
            e.pricing.clone().expect("preceding reply pricing")
        };
        let tier = |records: &[Value]| pricing(records).tier.as_deref().map(String::from);
        let first = reply("message", Some("priority"));
        let later = reply("message", None);
        assert_eq!(
            tier(&[first.clone(), later.clone(), boundary.clone()]),
            Some("priority".into())
        );
        let stream = |tier| {
            let mut record = reply("message", tier);
            let iterations = record["message"]["usage"]["iterations"]
                .as_array_mut()
                .unwrap();
            iterations.insert(
                0,
                json!({"type": "message", "service_tier": "standard", "input_tokens": 1}),
            );
            record
        };
        assert_eq!(
            tier(&[stream(Some("priority")), stream(None), boundary.clone()]),
            Some("priority".into())
        );
        let mut fast = stream(Some("standard"));
        fast["message"]["usage"]["iterations"][1]["speed"] = json!("fast");
        let after = stream(Some("standard"));
        let merged = pricing(&[fast, after, boundary.clone()]);
        assert_eq!(merged.speed.as_deref(), Some("fast"));

        let mut advisor = reply("advisor", None);
        advisor["message"]["usage"]["iterations"][0]["type"] = json!("advisor_message");
        let mut earlier = advisor.clone();
        earlier["message"]["usage"]["service_tier"] = json!("priority");
        assert_eq!(
            tier(&[earlier, advisor, boundary.clone()]),
            Some("priority".into())
        );

        let mut only_iteration_model = reply("iteration-model", None);
        only_iteration_model["message"]
            .as_object_mut()
            .unwrap()
            .remove("model");
        only_iteration_model["message"]["usage"]["iterations"][0]["model"] =
            json!("claude-opus-5-5");
        assert_eq!(
            pricing(&[only_iteration_model, boundary.clone()])
                .model
                .as_deref(),
            Some("claude-opus-5-5")
        );

        let mut unresolved = reply("unresolved", Some("priority"));
        unresolved["message"]
            .as_object_mut()
            .unwrap()
            .remove("model");
        let prior = reply("previous", Some("standard"));
        let check_unresolved = |record| {
            let merged = pricing(&[prior.clone(), record, boundary.clone()]);
            assert_eq!(merged.model, None);
            assert_eq!(merged.tier.as_deref(), Some("priority"));
        };
        check_unresolved(unresolved.clone());
        unresolved["message"]["usage"]["iterations"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type": "unrecognized", "model": "claude-opus-5-5"}));
        check_unresolved(unresolved);

        // Another reply records its own tier, or none.
        let other = reply("other", None);
        assert_eq!(tier(&[first, other, boundary.clone()]), None);
        // Snapshots without `message.id` are one reply by `requestId` or `requestRef`, as their
        // merged request is.
        for key in ["requestId", "requestRef"] {
            let without = |tier: Option<&str>, value: &str| {
                let mut record = reply("unused", tier);
                record["message"].as_object_mut().unwrap().remove("id");
                record[key] = value.into();
                record
            };
            assert_eq!(
                tier(&[
                    without(Some("priority"), "same"),
                    without(None, "same"),
                    boundary.clone()
                ]),
                Some("priority".into()),
                "{key}"
            );
            assert_eq!(
                tier(&[
                    without(Some("priority"), "one"),
                    without(None, "two"),
                    boundary.clone()
                ]),
                None,
                "{key}"
            );
        }
    }

    #[test]
    fn empty_claude_iterations_keep_top_level_usage() {
        let w = Workspace::new();
        w.fixture(
            w.claude.join("projects/project/main.jsonl"),
            "claude-empty-iterations.jsonl",
        );
        let result = scan(&options(&w)).unwrap();
        assert_eq!(result.requests.len(), 1);
        let part = &result.requests[0].parts[0];
        assert_eq!(part.usage.write5m, Some(1000));
        assert_eq!(part.usage.output, Some(10));
        assert_eq!(part.geo.as_deref(), Some("global"));
    }

    #[test]
    fn a_zeroed_carried_copy_keeps_its_original_usage_and_is_unpriced_alone() {
        let w = Workspace::new();
        let dir = w.claude.join("projects/project/carried-session/subagents");
        std::fs::create_dir_all(&dir).unwrap();
        w.fixture(dir.join("agent-copy.jsonl"), "claude-carried-copy.jsonl");
        let alone = scan(&options(&w)).unwrap();
        assert_eq!(alone.requests.len(), 1);
        assert_eq!(alone.requests[0].parts[0].usage, Usage::default());
        // Either file may be read first.
        for name in ["agent-a.jsonl", "agent-z.jsonl"] {
            w.fixture(dir.join(name), "claude-carried-original.jsonl");
            let result = scan(&options(&w)).unwrap();
            assert_eq!(result.requests.len(), 1);
            let usage = result.requests[0].parts[0].usage;
            assert_eq!((usage.output, usage.write1h), (Some(611), Some(2832)));
            std::fs::remove_file(dir.join(name)).unwrap();
        }
    }

    #[test]
    fn claude_usage_zeroed_only_in_part_still_fails() {
        let claude = |v: Value| usage(&v, Harness::Claude).map_err(|e| e.message);
        let zero = json!({
            "input_tokens": 0, "output_tokens": 0,
            "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0,
        });
        assert_eq!(claude(zero.clone()).unwrap().output, Some(0));
        let mut thinking = zero;
        thinking["output_tokens_details"] = json!({ "thinking_tokens": 5 });
        thinking["input_tokens"] = json!(1);
        assert_eq!(
            claude(thinking),
            Err("reasoning subset exceeds output".into())
        );
    }

    #[test]
    fn a_project_selects_its_own_claude_catalog() {
        let w = Workspace::new();
        let project = w.home.join("project");
        write(
            project.join(".claude/settings.json"),
            r#"{"env":{"CLAUDE_CODE_USE_VERTEX":"1"}}"#,
        );
        let mut cloud = assistant("cloud", "one");
        cloud["cwd"] = json!(project);
        write(
            w.claude.join("projects/project/main.jsonl"),
            jsonl(&[cloud, assistant("plain", "two")]),
        );
        let data = scan(&options(&w)).unwrap();
        assert_eq!(data.requests.len(), 2);
        for r in &data.requests {
            let expected = if r.cwd.as_deref() == project.to_str() {
                "google-vertex-anthropic"
            } else {
                "anthropic"
            };
            assert_eq!(r.provider.as_deref(), Some(expected));
        }
        // Unread T3 policy (including Windows) leaves the instance environment
        // unresolved. The project override still rules out a profile fallback.
        let mut profiles = data.profiles;
        let r = data
            .requests
            .iter()
            .find(|r| r.cwd.as_deref() == project.to_str())
            .unwrap();
        let p = profiles
            .iter_mut()
            .find(|p| r.profiles.contains(&p.id))
            .unwrap();
        p.t3 = crate::test_support::make_t3_profile("instance", &p.root).t3;
        p.t3.as_mut().unwrap().settings_unresolved = true;
        let projects =
            discover_claude_controls(&options(&w).discovery, &mut profiles, &data.requests)
                .unwrap();
        assert_eq!(
            agreed(&profiles, &r.profiles, r.cwd.as_deref(), &projects),
            None
        );
    }

    #[test]
    fn a_custom_base_url_proxy_is_priced_as_the_public_anthropic_api() {
        let w = Workspace::new();
        let settings = json!({ "env": { "ANTHROPIC_BASE_URL": "https://proxy.invalid" } });
        write(w.claude.join("settings.json"), settings.to_string());
        w.fixture(w.claude.join("projects/project/main.jsonl"), "claude.jsonl");
        let data = scan(&options(&w)).unwrap();
        assert_eq!(data.profiles[0].provider, None);
        assert!(!data.requests.is_empty());
        let anthropic = |r: &Request| r.provider.as_deref() == Some("anthropic");
        assert!(data.requests.iter().all(anthropic));
    }

    #[test]
    fn unreadable_lines_report_what_they_mention_and_the_results_missing_a_call() {
        let w = Workspace::new();
        let call = |id: &str, name: &str| {
            json!({"type": "assistant", "sessionId": "s", "uuid": id, "timestamp": "2026-01-01T00:00:00Z", "message": {"id": id, "usage": {"input_tokens": 1, "output_tokens": 1}, "content": [{"type": "tool_use", "id": id, "name": name}]}}).to_string()
        };
        let result = |id: &str| {
            json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": id}]}}).to_string()
        };
        let cut = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_cut","name":"Age"#;
        let project = w.claude.join("projects/project");
        // A cut call whose result was never written: nothing ran, so nothing is missing.
        write(
            project.join("never-ran.jsonl"),
            format!(
                "{}\n{}\n{cut}\n{}\n",
                call("a", "Bash"),
                result("a"),
                result("a")
            ),
        );
        // The same cut with the next record joined on, which is its own result.
        write(
            project.join("joined.jsonl"),
            format!(
                "{}\n{cut}{}\n{}\n",
                call("a", "Bash"),
                result("toolu_cut"),
                result("a")
            ),
        );
        // A result before the window's start still pairs with a call cut off elsewhere.
        write(
            project.join("orphan.jsonl"),
            format!("{}\n{cut}\n{}\n", call("a", "Bash"), result("toolu_lost")),
        );
        // An escaped name in a line that cannot parse, and no results at all.
        write(
            project.join("escaped.jsonl"),
            format!(
                "{}\n{{\"name\":\"\\u0041gent\", broken\n",
                call("a", "Bash")
            ),
        );
        let data = scan(&options(&w)).unwrap();
        let by = |name: &str| {
            data.snapshots
                .iter()
                .find(|s| s.file.ends_with(name))
                .unwrap()
        };
        let unmatched = |name: &str| {
            (
                by(name).skipped_lines,
                by(name).unreadable.unmatched_results,
            )
        };
        assert_eq!(unmatched("never-ran.jsonl"), (1, 0));
        assert_eq!(unmatched("joined.jsonl"), (1, 1));
        assert_eq!(unmatched("orphan.jsonl"), (1, 1));
        assert_eq!(unmatched("escaped.jsonl"), (1, 0));
        let mentions = |name: &str, tool: &str| {
            by(name)
                .unreadable
                .mentions(crate::model::ContextKind::Tool, tool)
        };
        assert!(mentions("escaped.jsonl", "Agent"));
        assert!(!mentions("never-ran.jsonl", "Agent"));
        assert!(!mentions("escaped.jsonl", "Bash"));
    }

    #[test]
    fn lines_decode_like_javascript() {
        let w = Workspace::new();
        let mut bytes = b"\xEF\xBB\xBF{\"type\":\"custom-title\"}\n".to_vec();
        bytes.extend_from_slice(br#"{"title":"\ud83d \\ud800 \udc00"}"#);
        bytes.extend_from_slice(b"\n");
        // A valid escaped pair, split so it stays escaped in this source.
        bytes.extend_from_slice([r#"{"title":"\ud83d"#, r#"\ude00"}"#].concat().as_bytes());
        bytes.extend_from_slice(b"\n{\"title\":\"\xff\"}\n\n42\n");
        write(w.claude.join("projects/project/main.jsonl"), bytes);
        let mut discovery = discover(&options(&w).discovery).unwrap();
        let snapshot = &mut discovery.snapshots[0];
        let titles: Vec<Option<String>> = read_snapshot(snapshot)
            .unwrap()
            .map(|r| string(&r.unwrap().0, "title").map(str::to_string))
            .collect();
        let expected = [
            None,
            Some("\u{fffd} \\ud800 \u{fffd}".to_string()),
            Some("😀".to_string()),
        ];
        assert_eq!(titles, expected);
        assert_eq!((snapshot.lines, snapshot.skipped_lines), (6, 3));
    }

    #[test]
    fn idle_notices_attribute_only_auto_boundaries_on_their_lineage() {
        let w = Workspace::new();
        let record = |mut value: Value| {
            value["sessionId"] = json!("native");
            value
        };
        let boundary = |uuid: &str, trigger: &str, second: u32| {
            record(json!({
                "type": "system",
                "subtype": "compact_boundary",
                "uuid": uuid,
                "timestamp": format!("2026-11-01T00:00:{second:02}Z"),
                "compactMetadata": { "trigger": trigger },
            }))
        };
        let notice = |uuid: &str, parent: &str| {
            record(json!({
                "type": "system",
                "subtype": "informational",
                "level": "notice",
                "uuid": uuid,
                "parentUuid": parent,
                "timestamp": "2026-11-01T00:00:30Z",
                "content": "Compacted using a summary written while you were away ·\u{a0} turn off with \"idleCompaction\": false in settings.json",
            }))
        };
        let user = |uuid: &str, parent: &str, summary: bool| {
            record(json!({
                "type": "user",
                "isCompactSummary": summary,
                "uuid": uuid,
                "parentUuid": parent,
                "timestamp": "2026-11-01T00:00:10Z",
                "message": { "content": "SYNTHETIC_PRIVATE_SUMMARY" },
            }))
        };
        write(
            w.claude.join("projects/project/main.jsonl"),
            jsonl(&[
                boundary("auto", "auto", 1),
                user("summary", "auto", true),
                notice("first", "summary"),
                boundary("manual", "manual", 2),
                notice("second", "manual"),
                // An ordinary message stops the walk before the boundary.
                boundary("orphan", "auto", 3),
                user("message", "orphan", false),
                notice("third", "message"),
            ]),
        );
        fn attribution(events: &[StructuralEvent]) -> Vec<(Option<&str>, IdleAttribution)> {
            events
                .iter()
                .filter(|e| e.kind == EventKind::Compaction)
                .map(|e| (e.trigger.as_deref(), e.idle_attribution))
                .collect()
        }
        let expected = [
            (Some("auto"), IdleAttribution::Notice),
            (Some("manual"), IdleAttribution::Unknown),
            (Some("auto"), IdleAttribution::Unknown),
        ];
        let data = scan(&options(&w)).unwrap();
        assert_eq!(attribution(&data.events), expected);
        assert!(!private(&data));
        // Notices before --since still mark their boundaries, which stay as cache context.
        let mut before = options(&w);
        before.since = Some(crate::safe::parse_instant("2026-11-01T00:01:00Z").unwrap());
        let data = scan(&before).unwrap();
        assert_eq!(attribution(&data.cache_context.boundaries), expected);
    }
}

#[cfg(test)]
pub(crate) mod cache_tests {
    use super::*;
    use crate::test_support::Workspace;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    /// Write `text` to `path` and date it `step` seconds after a fixed past instant, so the
    /// scan keeps it and each step's change has its own time.
    pub(super) fn put(path: &Path, text: &str, step: u64) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        date(path, step);
    }

    pub(crate) fn date(path: &Path, step: u64) {
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_000 + step))
            .unwrap();
    }

    /// The scan without its snapshot times, which differ between any two scans.
    pub(super) fn timeless(mut scan: Scan) -> Scan {
        scan.snapshot_started_at.clear();
        scan.snapshot_finished_at.clear();
        for state in &mut scan.t3 {
            state.snapshot_started_at = None;
            state.snapshot_finished_at = None;
        }
        scan
    }

    /// Scan with and without `cache`, twice with it, and require the same scan each time;
    /// returns how many transcripts the second cached scan reused.
    pub(crate) fn same(w: &Workspace, cache: &Path) -> u64 {
        let fresh = timeless(scan_with_limit(&w.scan_options(), 0).unwrap());
        let options = ScanOptions {
            cache: Some(cache.to_path_buf()),
            ..w.scan_options()
        };
        let first = timeless(scan(&options).unwrap());
        assert!(fresh == first, "the first cached scan differs");
        crate::evidence::HITS.with(|h| h.set(0));
        let second = timeless(scan(&options).unwrap());
        assert!(fresh == second, "the second cached scan differs");
        crate::evidence::HITS.with(|h| h.replace(0))
    }

    pub(super) fn lines(name: &str) -> String {
        std::fs::read_to_string(crate::test_support::fixture_path(name)).unwrap()
    }

    fn shape(tool: &str) -> String {
        format!(
            "{}\n",
            serde_json::json!({ "type": "api-request-shape", "shapeHash": "shape",
                "shape": { "system": [{ "type": "text", "text": "system" }],
                           "tools": [{ "name": tool, "description": "d", "input_schema": {} }] } })
        )
    }

    #[test]
    fn cached_scans_match_fresh_scans_as_transcripts_change() {
        let w = Workspace::new();
        let cache = w.home.join("cache");
        let project = w.claude.join("projects/project");
        let claude = project.join("main.jsonl");
        let codex = w.codex.join("sessions/main.jsonl");
        put(&claude, &lines("claude.jsonl"), 0);
        put(&codex, &lines("codex.jsonl"), 0);
        // A shape one transcript records and a later one's request uses.
        let shapes = project.join("a-shapes.jsonl");
        put(&shapes, &shape("Bash"), 0);
        let user = project.join("b-uses.jsonl");
        let uses = lines("claude.jsonl").replace(
            "\"params\":{\"model\":\"claude-opus-5-5\"}",
            "\"shapeHash\":\"shape\",\"keep\":0,\"params\":{\"model\":\"claude-opus-5-5\"}",
        );
        put(&user, &uses.replace("session-a", "session-b"), 0);
        // A reply one transcript records and a later one copies without its tier, which then
        // comes from the earlier copy and prices the later one's compaction.
        let fixture = lines("claude.jsonl");
        let reply = fixture
            .lines()
            .nth(3)
            .unwrap()
            .replace("message-b", "message-y");
        let boundary = fixture
            .lines()
            .nth(4)
            .unwrap()
            .replace("boundary-a", "boundary-d");
        let earlier = project.join("a-reply.jsonl");
        let tiered = |tier: &str| {
            let tier = format!("\"service_tier\":\"{tier}\"");
            let reply = reply.replace("session-a", "session-c");
            format!(
                "{}\n",
                reply.replace("\"service_tier\":\"standard\"", &tier)
            )
        };
        put(&earlier, &tiered("priority"), 0);
        let untiered = reply.replace("\"service_tier\":\"standard\",", "");
        let copy = format!("{untiered}\n{boundary}\n").replace("session-a", "session-d");
        put(&project.join("c-copy.jsonl"), &copy, 0);
        // A null tools map clears what the full world state listed but keeps the provided
        // tool it named again, which the entry's views must carry.
        let mut cleared: Vec<String> = lines("codex.jsonl")
            .replace("thread-a", "thread-n")
            .lines()
            .map(str::to_string)
            .collect();
        let usage = cleared[4].replace("response-a", "response-n");
        let at = "\"timestamp\":\"2026-11-01T00:00:01Z\"";
        cleared.splice(
            4..4,
            [
                format!(
                    r#"{{"type":"response_item",{at},"payload":{{"type":"additional_tools","tools":[{{"name":"mcp__kept","description":"d"}}]}}}}"#
                ),
                format!(
                    r#"{{"type":"world_state",{at},"payload":{{"full":true,"state":{{"tools":{{"mcp__a":"a","mcp__kept":"k"}}}}}}}}"#
                ),
            ],
        );
        cleared.extend([
            format!(r#"{{"type":"world_state",{at},"payload":{{"full":false,"state":{{"tools":null}}}}}}"#),
            usage,
        ]);
        put(
            &w.codex.join("sessions/null-tools.jsonl"),
            &(cleared.join("\n") + "\n"),
            0,
        );
        let data = scan(&w.scan_options()).unwrap();
        let after = data
            .exposure
            .requests
            .iter()
            .find(|e| *e.request == format!("codex:{}", identity("response-n")))
            .unwrap();
        let candidates: Vec<_> = after
            .view
            .candidates
            .iter()
            .map(|id| {
                data.exposure
                    .components
                    .iter()
                    .find(|c| c.id == *id)
                    .unwrap()
                    .name
                    .as_str()
            })
            .collect();
        assert_eq!(candidates, ["mcp__kept"]);
        let total = 7;
        assert_eq!(same(&w, &cache), total, "unchanged transcripts are reused");
        let entries = || -> Vec<PathBuf> {
            std::fs::read_dir(&cache)
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect()
        };
        for entry in entries() {
            let bytes = crate::evidence::contents(&std::fs::read(&entry).unwrap());
            assert!(
                !bytes.windows(17).any(|w| w == b"SYNTHETIC_PRIVATE"),
                "an entry holds no prompt or reply text"
            );
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&cache), 0o700, "other users can't list entries");
            assert!(entries().iter().all(|e| mode(e) == 0o600));
        }

        // An entry cut short anywhere is no entry.
        let smallest = entries()
            .into_iter()
            .min_by_key(|p| std::fs::metadata(p).unwrap().len())
            .unwrap();
        let whole = std::fs::read(&smallest).unwrap();
        let fresh = timeless(scan_with_limit(&w.scan_options(), 0).unwrap());
        let options = ScanOptions {
            cache: Some(cache.clone()),
            ..w.scan_options()
        };
        for length in (0..whole.len()).step_by(whole.len().div_ceil(300)) {
            std::fs::write(&smallest, &whole[..length]).unwrap();
            assert!(
                timeless(scan(&options).unwrap()) == fresh,
                "cut at {length}"
            );
        }

        // An append rereads only its transcript.
        let mut appended = lines("claude.jsonl");
        appended.push_str(&lines("claude.jsonl").replace("message-a", "message-z"));
        put(&claude, &appended, 1);
        assert_eq!(same(&w, &cache), total);

        // A record still being written is left for later, then read once complete.
        let record = lines("codex.jsonl")
            .lines()
            .last()
            .unwrap()
            .replace("turn-a", "turn-z");
        let (head, tail) = record.split_at(record.len() / 2);
        put(&codex, &format!("{}{head}", lines("codex.jsonl")), 2);
        assert_eq!(same(&w, &cache), total);
        put(
            &codex,
            &format!("{}{head}{tail}\n", lines("codex.jsonl")),
            3,
        );
        assert_eq!(same(&w, &cache), total);

        // A same-length rewrite is a change.
        let text = std::fs::read_to_string(&codex).unwrap();
        let rewritten = text.replacen("gpt-6.1-sol", "gpt-6.1-sun", 1);
        assert_eq!(rewritten.len(), text.len());
        put(&codex, &rewritten, 4);
        assert_eq!(same(&w, &cache), total);

        // A changed shape changes the request that used it in another transcript.
        put(&shapes, &shape("Read"), 5);
        assert_eq!(same(&w, &cache), total);

        // A changed reply changes what a later copy of it prices.
        put(&earlier, &tiered("flex"), 5);
        assert_eq!(same(&w, &cache), total);

        // A subagent transcript's metadata is part of what reading it derived.
        let agent = project.join("session-a/subagents/agent-x.jsonl");
        put(
            &agent,
            &lines("claude.jsonl").replace("message-a", "message-x"),
            6,
        );
        let meta = project.join("session-a/subagents/agent-x.meta.json");
        put(&meta, r#"{"agentType":"explore"}"#, 6);
        assert_eq!(same(&w, &cache), total + 1);
        put(&meta, r#"{"agentType":"review"}"#, 7);
        assert_eq!(same(&w, &cache), total + 1);

        // A removed transcript's entry goes, and an interrupted write and a damaged entry
        // are read as no entry. A file the cache didn't write stays.
        std::fs::remove_file(&agent).unwrap();
        let abandoned = cache.join(format!("{}.1.2.tmp", "0".repeat(64)));
        std::fs::write(&abandoned, "partial").unwrap();
        date(&abandoned, 0);
        // Another running scan's write, which it will rename into place.
        let running = cache.join(format!("{}.1.3.tmp", "0".repeat(64)));
        std::fs::write(&running, "partial").unwrap();
        let entries = || -> Vec<PathBuf> {
            std::fs::read_dir(&cache)
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect()
        };
        let damaged = entries()
            .into_iter()
            .find(|p| p.extension().is_none())
            .unwrap();
        let bytes = std::fs::read(&damaged).unwrap();
        std::fs::write(&damaged, &bytes[..bytes.len() / 2]).unwrap();
        let kept = cache.join("unrelated.txt");
        std::fs::write(&kept, "kept").unwrap();
        // Named like an entry, but no entry's.
        let digest = cache.join("f".repeat(64));
        std::fs::write(&digest, "not an entry").unwrap();
        assert_eq!(same(&w, &cache), total);
        std::fs::remove_file(&kept).expect("a file the cache didn't write stays");
        std::fs::remove_file(&digest).expect("a file named like an entry stays");
        std::fs::remove_file(&running).expect("another scan's write stays");
        assert_eq!(entries().len() as u64, total, "only live entries remain");

        // Scans sharing the cache at once each see a whole entry or none.
        put(&claude, &lines("claude.jsonl"), 8);
        let fresh = timeless(scan_with_limit(&w.scan_options(), 0).unwrap());
        std::thread::scope(|s| {
            let scans: Vec<_> = (0..4)
                .map(|_| {
                    s.spawn(|| {
                        timeless(
                            scan(&ScanOptions {
                                cache: Some(cache.clone()),
                                ..w.scan_options()
                            })
                            .unwrap(),
                        )
                    })
                })
                .collect();
            for scanned in scans {
                assert!(scanned.join().unwrap() == fresh);
            }
        });
        assert_eq!(same(&w, &cache), total);
    }
}

#[cfg(test)]
mod test;
