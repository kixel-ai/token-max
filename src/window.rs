//! Which transcripts a `--since` window or a `--session` selection depends on, so
//! `token-max sessions` can skip the rest.
//!
//! A transcript is read when it seeds the selection, or when it shares an identifier with a
//! transcript that is read: the reader joins records of different files only through such
//! identifiers, so the transcripts left out cannot change the selected requests or the facts
//! of their sessions. A window seeds with every transcript holding a record timed inside it;
//! record timestamps decide, never modification times, which a clock change or a copy can
//! leave earlier than the records inside. A session selection seeds with every transcript
//! naming one of the sessions.

use std::borrow::Cow;
use std::hash::BuildHasher;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use serde::de::{self, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Digest as _;

use crate::collections::HashSet;
use crate::evidence::Stat;
use crate::model::{Harness, Millis, Snapshot};
use crate::reader::read_lines;
use crate::safe::{ScanError, timestamp};

/// The most threads that summarize transcripts at once.
const THREADS: usize = 8;

/// Persist at most this many summaries at a time so an interrupted cold scan keeps its
/// progress even when transcripts are tiny.
const BATCH_FILES: usize = 4096;

/// Keep one persisted batch bounded when a few transcripts are very large. A single transcript
/// larger than this is still summarized so every input has a path to completion.
const BATCH_BYTES: u64 = 512 * 1024 * 1024;

/// Hashes identifiers the same way in every run of one build, so a cached summary's joins
/// match a freshly read one's. A cached summary is kept only for the build that wrote it,
/// whose fingerprint covers the hasher's version in the lockfile.
const HASHER: foldhash::fast::FixedState = foldhash::fast::FixedState::with_seed(0);

/// What one transcript holds that decides whether a window reads it, whatever the window.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Summary {
    /// The latest time among its records.
    max_time: Option<Millis>,
    /// Whether it holds a record without a time that the reader may price or fail on, which
    /// every window counts in.
    untimed_matters: bool,
    /// Hashes of the identifiers its records share with other transcripts. Two identifiers
    /// sharing a hash only make a transcript read that need not be.
    joins: Vec<u64>,
}

impl Summary {
    /// Whether a record is timed at or after `since`, or may be.
    fn reaches(&self, since: Millis) -> bool {
        self.untimed_matters || self.max_time.is_some_and(|time| time >= since)
    }
}

/// The transcripts a selection starts from, before those joined to them.
#[derive(Clone, Copy, Debug)]
pub enum Seed<'a> {
    /// Each transcript with a record timed at or after this instant, or that may have one.
    Since(Millis),
    /// Each transcript naming one of these native session IDs. The requests a later bound
    /// leaves out are the reader's to drop, so a session's transcripts from before it still
    /// join its parents and copies.
    Sessions(&'a [String]),
}

/// Whether each snapshot must be read for the requests `seed` selects. A transcript that
/// cannot be read fails the scan, since its joins are unknown. With a `cache` directory, a
/// transcript unchanged since an earlier scan summarized it is not read again.
pub fn reads(
    snapshots: &[Snapshot],
    seed: Seed<'_>,
    cache: Option<&Path>,
) -> Result<Vec<bool>, ScanError> {
    Ok(select(snapshots, seed, cache, SystemTime::now())?.0)
}

/// [`reads`] for a scan begun at `started`, and how many summaries came from the cache.
fn select(
    snapshots: &[Snapshot],
    seed: Seed<'_>,
    cache: Option<&Path>,
    started: SystemTime,
) -> Result<(Vec<bool>, usize), ScanError> {
    let mut store = cache.map(|dir| Store::load(dir, started));
    // Keep the decisions in snapshot order while settling the cache in batches. A cold scan
    // can be interrupted between batches and resume from the summaries already persisted.
    let mut hits = 0;
    let mut loose = vec![];
    let mut held = Vec::with_capacity(snapshots.len());
    let mut dirty = false;
    let mut start = 0;
    while start < snapshots.len() {
        let end = batch_end(snapshots, start);
        let summarized = summarize(&snapshots[start..end], store.as_ref())?;
        hits += summarized
            .iter()
            .filter(|s| matches!(s, Summarized::Cached(_)))
            .count();
        // Each summary the store keeps moves into it, and is read from there.
        held.extend(summarized.into_iter().map(|s| match (s, &mut store) {
            (Summarized::Cached(name), Some(store)) => {
                dirty |= store.used(&name);
                Ok(name)
            }
            (Summarized::Read(summary, Some((name, stat))), Some(store)) => {
                store.keep(name, stat, summary);
                dirty = true;
                Ok(name)
            }
            (Summarized::Read(summary, _), _) => {
                loose.push(summary);
                Err(loose.len() - 1)
            }
            (Summarized::Cached(_), None) => unreachable!("only a cache has cached summaries"),
        }));
        if dirty && let Some(store) = &mut store {
            store.save(false);
            dirty = false;
        }
        start = end;
    }
    if let Some(store) = &mut store {
        // Prune unused entries and stale build files once the selection is complete.
        store.save(true);
    }
    let summaries: Vec<&Summary> = held
        .iter()
        .map(|held| match held {
            Ok(name) => &store.as_ref().expect("a kept summary has a cache").entries[name].summary,
            Err(index) => &loose[*index],
        })
        .collect();
    let (read, joined) = match seed {
        Seed::Since(since) => (
            summaries.iter().map(|s| s.reaches(since)).collect(),
            HashSet::default(),
        ),
        // The IDs join like a transcript already read, so every transcript naming one is
        // read. A hash another identifier shares only reads a transcript that need not be;
        // the export matches IDs exactly.
        Seed::Sessions(ids) => (
            vec![false; snapshots.len()],
            ids.iter().map(|id| HASHER.hash_one(id.as_str())).collect(),
        ),
    };
    Ok((close(&summaries, read, joined), hits))
}

/// End of the next summary batch, bounded by both file count and input bytes.
fn batch_end(snapshots: &[Snapshot], start: usize) -> usize {
    let mut end = start;
    let mut bytes: u64 = 0;
    while end < snapshots.len() && end - start < BATCH_FILES {
        let next = snapshots[end].bytes;
        if end > start && bytes.saturating_add(next) > BATCH_BYTES {
            break;
        }
        bytes = bytes.saturating_add(next);
        end += 1;
    }
    // A single transcript may exceed the byte budget, but it must still be summarized.
    end.max(start + 1)
}

/// `read`, grown by every transcript sharing an identifier with `joined` or with one read.
fn close(summaries: &[&Summary], mut read: Vec<bool>, mut joined: HashSet<u64>) -> Vec<bool> {
    for (s, _) in summaries.iter().zip(&read).filter(|(_, read)| **read) {
        joined.extend(&s.joins);
    }
    // Each pass reads every transcript joined to one already read; a chain of joins, such
    // as a nested subagent's ancestors, takes one pass per link.
    loop {
        let mut grew = false;
        for (s, read) in summaries.iter().zip(&mut read) {
            if !*read && s.joins.iter().any(|j| joined.contains(j)) {
                *read = true;
                joined.extend(&s.joins);
                grew = true;
            }
        }
        if !grew {
            return read;
        }
    }
}

/// One transcript's summary, from the cache or read.
enum Summarized {
    /// The cache's entry of this name holds it.
    Cached(Name),
    /// Read now, with the entry name and stat to keep it under once settled and unchanged
    /// by the read.
    Read(Summary, Option<(Name, Stat)>),
}

/// Summarize every snapshot, one transcript per thread at a time.
fn summarize(snapshots: &[Snapshot], store: Option<&Store>) -> Result<Vec<Summarized>, ScanError> {
    let next = AtomicUsize::new(0);
    let done: Vec<Mutex<Option<Result<Summarized, ScanError>>>> =
        snapshots.iter().map(|_| Mutex::new(None)).collect();
    // Past eight threads, summaries finished no sooner on 32 cores, and each thread holds
    // several megabytes of allocator pages.
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(THREADS)
        .min(snapshots.len());
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                let mut reader = Summarizer {
                    buffer: vec![],
                    joins: HashSet::default(),
                };
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(snapshot) = snapshots.get(index) else {
                        return;
                    };
                    let summary = match store {
                        Some(store) => store.summary(snapshot, &mut reader),
                        None => reader
                            .summary(snapshot, false)
                            .map(|(summary, _)| Summarized::Read(summary, None)),
                    };
                    *done[index].lock().expect("no summary panics") = Some(summary);
                }
            });
        }
    });
    done.into_iter()
        .map(|s| {
            s.into_inner()
                .expect("no summary panics")
                .expect("every snapshot is summarized")
        })
        .collect()
}

/// One thread's summaries, reusing its buffers across transcripts.
struct Summarizer {
    buffer: Vec<u8>,
    /// A transcript repeats its session and turn on every record, so each is kept once.
    joins: HashSet<u64>,
}

impl Summarizer {
    /// Read one transcript's lines as the reader would, keeping only what decides its reach,
    /// and, when asked, the transcript's stat once read.
    fn summary(
        &mut self,
        snapshot: &Snapshot,
        stat: bool,
    ) -> Result<(Summary, Option<Stat>), ScanError> {
        let Self { buffer, joins } = self;
        let schema = match snapshot.harness {
            Harness::Claude => &CLAUDE,
            Harness::Codex => &CODEX,
            Harness::Antigravity => {
                unreachable!("Antigravity is read by its own module")
            }
        };
        joins.clear();
        // Nested children can name an agent whose own records carry only its parent's ID.
        if snapshot.harness == Harness::Claude
            && let Some(id) = crate::sessions::subagent_file_id(&snapshot.file)
        {
            joins.insert(HASHER.hash_one(id.as_str()));
        }
        // Reading counts lines on the snapshot; the reader counts them again on its own.
        let mut copy = snapshot.clone();
        let read = |line: &[u8]| {
            pick(line, snapshot.harness, schema, &mut |id: &str| {
                joins.insert(HASHER.hash_one(id));
            })
        };
        let mut lines = read_lines(&mut copy, read, std::mem::take(buffer))?;
        let mut max_time = None;
        let mut untimed_matters = false;
        for line in &mut lines {
            let found = line?.0;
            match found.time {
                Some(time) => max_time = max_time.max(Some(time)),
                // The reader counts a record without a time in the window, and fails on
                // such a request, so its transcript is read.
                None => untimed_matters |= found.untimed_matters,
            }
        }
        let read = stat
            .then(|| Stat::of_file(lines.handle(), snapshot))
            .flatten();
        *buffer = lines.into_buffer();
        let summary = Summary {
            max_time,
            untimed_matters,
            joins: joins.iter().copied().collect(),
        };
        Ok((summary, read))
    }
}

/// The first bytes of a cache file, naming its format.
const MAGIC: &[u8] = b"token-max window summaries 1\n";

/// The start of every cache file's name, which goes on with its build's analyzer
/// fingerprint, so builds run in turn keep their own files rather than replace each other's.
const PREFIX: &str = "summaries-";

/// How long an entry no scan used stays, and a file no scan wrote.
const UNUSED: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// How stale an entry's last use may grow before a scan that uses it records the use, so
/// an unchanged cache is not rewritten on every scan.
const REFRESH: Duration = Duration::from_secs(24 * 60 * 60);

/// An identifier whose hash a cache file records, so a file whose joins this build would
/// hash differently, as one built against another hasher release would, reads as empty.
const PROBE: &str = "token-max window probe";

/// An entry's name: a digest of its transcript's path and harness, so the cache holds no
/// path or session identifier.
type Name = [u8; 32];

/// One transcript's cached summary, with the stat it held for.
#[derive(Serialize, Deserialize)]
struct Entry {
    stat: Stat,
    /// When a scan last used it, in seconds since 1970.
    used: u64,
    summary: Summary,
}

/// The window's cache: every settled transcript's summary in one file per build, read whole
/// and replaced whole, since one file costs far less to write and read than one per
/// transcript. Removing it is always safe; the next scan reads every transcript again.
struct Store {
    dir: PathBuf,
    /// When the scan began, which a transcript must have last changed well before to be kept.
    started: SystemTime,
    /// The entries the cache held, by name.
    entries: crate::collections::HashMap<Name, Entry>,
    /// Whether the file differs from `entries`.
    changed: bool,
}

impl Store {
    /// This build's cache file.
    fn file() -> String {
        format!("{PREFIX}{}", crate::build_info::ANALYZER)
    }

    /// Whether `name` is a cache file of some build: [`PREFIX`] and an analyzer fingerprint's
    /// lowercase hex digits, so pruning touches no other file in the directory.
    fn build_file(name: &str) -> bool {
        name.strip_prefix(PREFIX).is_some_and(|build| {
            build.len() == crate::build_info::ANALYZER.len()
                && build
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
    }

    /// The cache in `dir`; empty when it is missing, damaged, or another build's.
    fn load(dir: &Path, started: SystemTime) -> Self {
        let entries = crate::safe::open_regular(dir.join(Self::file()))
            .and_then(|mut file| {
                let mut bytes = vec![];
                std::io::Read::read_to_end(&mut file, &mut bytes).map(|_| bytes)
            })
            .ok()
            .and_then(|bytes| {
                let (body, sum) = bytes.split_last_chunk::<8>()?;
                if crate::evidence::checksum(body) != u64::from_le_bytes(*sum) {
                    return None;
                }
                let (analyzer, probe, entries): (String, u64, Vec<(Name, Entry)>) =
                    postcard::from_bytes(body.strip_prefix(MAGIC)?).ok()?;
                (analyzer == crate::build_info::ANALYZER && probe == HASHER.hash_one(PROBE))
                    .then_some(entries)
            });
        Self {
            dir: dir.to_path_buf(),
            started,
            changed: entries.is_none(),
            entries: entries.unwrap_or_default().into_iter().collect(),
        }
    }

    /// The summary of `snapshot`, from its entry when the transcript is unchanged since the
    /// entry was written, else read, to keep once settled.
    fn summary(
        &self,
        snapshot: &Snapshot,
        reader: &mut Summarizer,
    ) -> Result<Summarized, ScanError> {
        let named =
            postcard::to_stdvec(&(&snapshot.file, snapshot.harness)).expect("a path serializes");
        let name: Name = sha2::Sha256::digest(&named).into();
        let stat = Stat::of(snapshot);
        if let (Some(entry), Some(stat)) = (self.entries.get(&name), &stat)
            && entry.stat == *stat
        {
            return Ok(Summarized::Cached(name));
        }
        let (summary, read) = reader.summary(snapshot, true)?;
        // Kept only when the transcript was the same file, unchanged, before and after reading.
        let keep = stat
            .filter(|stat| stat.settled(self.started) && read.as_ref() == Some(stat))
            .map(|stat| (name, stat));
        Ok(Summarized::Read(summary, keep))
    }

    fn now(&self) -> u64 {
        self.started
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    }

    /// Record a use of the entry `name`, when its last one is stale.
    fn used(&mut self, name: &Name) -> bool {
        let now = self.now();
        let entry = self.entries.get_mut(name).expect("a used entry is held");
        if now.saturating_sub(entry.used) > REFRESH.as_secs() {
            entry.used = now;
            self.changed = true;
            true
        } else {
            false
        }
    }

    /// Keep `summary`, of the transcript `name` as `stat` found it.
    fn keep(&mut self, name: Name, stat: Stat, summary: Summary) {
        let used = self.now();
        self.entries.insert(
            name,
            Entry {
                stat,
                used,
                summary,
            },
        );
        self.changed = true;
    }

    /// Persist the current entries, optionally dropping entries no scan used for [`UNUSED`]
    /// and other builds' files no scan wrote for [`UNUSED`]. A failure leaves the old file or
    /// none. Intermediate saves omit pruning so a later batch cannot remove work not visited
    /// by this scan yet.
    fn save(&mut self, prune: bool) {
        let now = self.now();
        let removed = if prune {
            let held = self.entries.len();
            self.entries
                .retain(|_, entry| now.saturating_sub(entry.used) <= UNUSED.as_secs());
            self.entries.len() != held
        } else {
            false
        };
        if self.changed || removed {
            let entries: Vec<(&Name, &Entry)> = self.entries.iter().collect();
            let header = (crate::build_info::ANALYZER, HASHER.hash_one(PROBE), entries);
            if let Ok(mut bytes) = postcard::to_extend(&header, MAGIC.to_vec()) {
                let sum = crate::evidence::checksum(&bytes);
                bytes.extend_from_slice(&sum.to_le_bytes());
                if crate::evidence::replace(&self.dir, &Self::file(), &bytes) {
                    self.changed = false;
                }
            }
        }
        if !prune {
            return;
        }
        let Ok(files) = std::fs::read_dir(&self.dir) else {
            return;
        };
        let file = Self::file();
        for found in files.flatten() {
            let Some(name) = found.file_name().to_str().map(str::to_string) else {
                continue;
            };
            let stale = || {
                found
                    .metadata()
                    .and_then(|m| m.modified())
                    .is_ok_and(|t| self.started.duration_since(t).is_ok_and(|age| age > UNUSED))
            };
            let gone = if Self::build_file(&name) {
                name != file && stale()
            } else {
                crate::evidence::leftover(&name, &found, Self::build_file)
            };
            if gone {
                let _ = std::fs::remove_file(found.path());
            }
        }
    }
}

/// The fields of a record that decide its reach, from its top level.
struct Found {
    time: Option<Millis>,
    /// Whether the record is one the reader may price or fail on when it has no time.
    /// Claude Code writes many untimed records the reader skips, such as titles and
    /// prompts. Codex metadata and tool events can also be untimed, while usage and
    /// compaction records may still be priced or fail the scan.
    untimed_matters: bool,
}

impl Found {
    fn new(_harness: Harness) -> Self {
        Self {
            time: None,
            // Most Codex records are metadata or tool events that the reader ignores when
            // untimed. Only the priced records below need to seed every window.
            untimed_matters: false,
        }
    }
}

/// Whether a Claude record of this type is one the reader may price or fail on.
fn priced(kind: &str) -> bool {
    matches!(kind, "assistant" | "api-request" | "system")
}

/// Where in a record the fields a window reads sit.
enum Node {
    /// An object, of which only these members are read.
    Object(&'static [(&'static str, Node)]),
    /// An array, each of whose items is read as this.
    Each(&'static Node),
    /// An identifier other records may share.
    Id,
    /// The record's time.
    Time,
    /// A Claude record's type.
    Kind,
    /// A Codex record or payload type that may require a timestamp.
    CodexKind,
}

const BLOCK: Node = Node::Object(&[("id", Node::Id), ("tool_use_id", Node::Id)]);

/// Every identifier the reader, the session export or the T3 join match across Claude
/// records: sessions and subagents, records and their parents, requests and the API records
/// they answer, and the tool and message keys T3 items name.
///
/// A join the reader adds on any other field must be listed here or in [`CODEX`], or a
/// window could leave out a transcript that changes it.
const CLAUDE: Node = Node::Object(&[
    ("timestamp", Node::Time),
    ("type", Node::Kind),
    ("sessionId", Node::Id),
    ("forkedFrom", Node::Object(&[("sessionId", Node::Id)])),
    ("agentId", Node::Id),
    ("uuid", Node::Id),
    ("parentUuid", Node::Id),
    ("id", Node::Id),
    ("requestId", Node::Id),
    ("requestRef", Node::Id),
    ("compactMetadata", Node::Object(&[("requestId", Node::Id)])),
    (
        "message",
        Node::Object(&[("id", Node::Id), ("content", Node::Each(&BLOCK))]),
    ),
]);

/// Every identifier matched across Codex records: threads, their parents and fork sources,
/// turns, responses, tool calls and compactions.
const CODEX: Node = Node::Object(&[
    ("timestamp", Node::Time),
    ("type", Node::CodexKind),
    (
        "payload",
        Node::Object(&[
            ("type", Node::CodexKind),
            ("id", Node::Id),
            ("session_id", Node::Id),
            ("parent_thread_id", Node::Id),
            ("forked_from_id", Node::Id),
            ("turn_id", Node::Id),
            ("response_id", Node::Id),
            ("call_id", Node::Id),
            ("compaction_response_id", Node::Id),
            ("window_id", Node::Id),
            (
                "source",
                Node::Object(&[(
                    "subagent",
                    Node::Object(&[(
                        "thread_spawn",
                        Node::Object(&[("parent_thread_id", Node::Id)]),
                    )]),
                )]),
            ),
        ]),
    ),
]);

/// Whether an untimed Codex record can produce a priced request or a scan error.
fn codex_priced(kind: &str) -> bool {
    matches!(kind, "token_usage_record" | "token_count" | "compacted")
}

/// Read one line's identifiers into `add` and return its time and type, or None when the
/// reader would find it unreadable.
///
/// Most lines are walked once without building them, skipping every other member. A line
/// that walk refuses, such as one with escaped lone surrogates, is parsed as the reader
/// parses it; identifiers the refused walk already added only make more transcripts read.
fn pick(line: &[u8], harness: Harness, schema: &Node, add: &mut dyn FnMut(&str)) -> Option<Found> {
    let mut found = Found::new(harness);
    let mut de =
        serde_json::Deserializer::from_slice(line.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(line));
    let walked = Walk {
        node: schema,
        found: &mut found,
        add,
    }
    .deserialize(&mut de)
    .and_then(|()| de.end());
    if walked.is_ok() {
        return Some(found);
    }
    let raw = Value::Object(crate::reader::parse(line)?);
    let mut found = Found::new(harness);
    walk(&raw, schema, &mut found, add);
    Some(found)
}

/// [`pick`]'s walk over a parsed record.
fn walk(value: &Value, node: &Node, found: &mut Found, add: &mut dyn FnMut(&str)) {
    match (node, value) {
        (Node::Object(members), Value::Object(map)) => {
            for (key, node) in *members {
                if let Some(value) = map.get(*key) {
                    walk(value, node, found, add);
                }
            }
        }
        (Node::Each(node), Value::Array(items)) => {
            for item in items {
                walk(item, node, found, add);
            }
        }
        (Node::Id, Value::String(id)) if !id.is_empty() => add(id),
        (Node::Time, value) => found.time = timestamp(value),
        (Node::Kind, value) => found.untimed_matters = value.as_str().is_some_and(priced),
        (Node::CodexKind, value) => {
            found.untimed_matters |= value.as_str().is_some_and(codex_priced)
        }
        _ => {}
    }
}

/// A walk of one value as `node` describes it, during deserialization.
struct Walk<'n, 'f, 'a> {
    node: &'n Node,
    found: &'f mut Found,
    add: &'a mut dyn FnMut(&str),
}

impl<'de> DeserializeSeed<'de> for Walk<'_, '_, '_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Walk<'_, '_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_str<E: de::Error>(self, text: &str) -> Result<(), E> {
        match self.node {
            Node::Id if !text.is_empty() => (self.add)(text),
            Node::Time => self.found.time = timestamp(&Value::from(text)),
            Node::Kind => self.found.untimed_matters = priced(text),
            Node::CodexKind => self.found.untimed_matters |= codex_priced(text),
            _ => {}
        }
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let members = match self.node {
            Node::Object(members) => *members,
            _ => &[],
        };
        while let Some(key) = map.next_key::<Cow<'de, str>>()? {
            match members.iter().find(|(name, _)| *name == key) {
                Some((_, node)) => map.next_value_seed(Walk {
                    node,
                    found: &mut *self.found,
                    add: &mut *self.add,
                })?,
                None => map.next_value::<IgnoredAny>().map(drop)?,
            }
        }
        self.clear_scalar();
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        match self.node {
            Node::Each(node) => {
                while seq
                    .next_element_seed(Walk {
                        node,
                        found: &mut *self.found,
                        add: &mut *self.add,
                    })?
                    .is_some()
                {}
            }
            _ => while seq.next_element::<IgnoredAny>()?.is_some() {},
        }
        self.clear_scalar();
        Ok(())
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> Result<(), E> {
        self.clear_scalar();
        Ok(())
    }

    fn visit_i64<E: de::Error>(self, _: i64) -> Result<(), E> {
        self.clear_scalar();
        Ok(())
    }

    fn visit_u64<E: de::Error>(self, _: u64) -> Result<(), E> {
        self.clear_scalar();
        Ok(())
    }

    fn visit_f64<E: de::Error>(self, _: f64) -> Result<(), E> {
        self.clear_scalar();
        Ok(())
    }

    fn visit_unit<E: de::Error>(self) -> Result<(), E> {
        self.clear_scalar();
        Ok(())
    }
}

impl Walk<'_, '_, '_> {
    /// A time or type that is not a string reads as none, and a later duplicate member
    /// replaces an earlier one, as in the parsed record.
    fn clear_scalar(self) {
        match self.node {
            Node::Time => self.found.time = None,
            Node::Kind | Node::CodexKind => self.found.untimed_matters = false,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a line yields read without building it, and read as the reader parses it.
    fn both(line: &str, harness: Harness) -> [(Option<Millis>, bool, Vec<String>); 2] {
        let schema = match harness {
            Harness::Claude => &CLAUDE,
            Harness::Codex => &CODEX,
            Harness::Antigravity => {
                unreachable!("Antigravity is read by its own module")
            }
        };
        let mut ids = vec![];
        let mut found = Found::new(harness);
        let mut de = serde_json::Deserializer::from_slice(line.as_bytes());
        Walk {
            node: schema,
            found: &mut found,
            add: &mut |id: &str| ids.push(id.to_string()),
        }
        .deserialize(&mut de)
        .and_then(|()| de.end())
        .unwrap();
        let streamed = (found.time, found.untimed_matters, ids);
        let mut ids = vec![];
        let raw = Value::Object(crate::reader::parse(line.as_bytes()).unwrap());
        let mut found = Found::new(harness);
        walk(&raw, schema, &mut found, &mut |id: &str| {
            ids.push(id.to_string())
        });
        [streamed, (found.time, found.untimed_matters, ids)]
    }

    #[test]
    fn reading_a_line_without_building_it_finds_what_parsing_it_does() {
        let at = |time: &str| timestamp(&Value::from(time));
        for (line, harness, time, untimed_matters, ids) in [
            (
                r#"{"type":"assistant","forkedFrom":{"sessionId":"source","messageUuid":"ignored"}}"#,
                Harness::Claude,
                None,
                true,
                &["source"][..],
            ),
            // A later duplicate replaces an earlier one, and a time that is not a string is
            // none; escaped names and identifiers read as the names they spell.
            (
                r#"{"timestamp":"2026-11-01T00:00:00Z","type":"assistant","timestamp":5,"session\u0049d":"s\u0031","message":"text"}"#,
                Harness::Claude,
                None,
                true,
                &["s1"][..],
            ),
            (
                r#"{"timestamp":{"nested":"2026-11-01T00:00:00Z"},"type":"system","timestamp":"2026-11-01T00:00:00Z","type":"ai-title","uuid":""}"#,
                Harness::Claude,
                at("2026-11-01T00:00:00Z"),
                false,
                &[],
            ),
            (
                r#"{"type":"assistant","message":{"id":"m","content":["text",{"type":"tool_use","id":"t","input":{"id":"inner"}},{"tool_use_id":"r","content":[{"id":"deeper"}]}]},"requestId":"q","parentUuid":null}"#,
                Harness::Claude,
                None,
                true,
                &["q", "m", "t", "r"],
            ),
            (
                r#"{"timestamp":"2026-11-01T00:00:00Z","payload":{"id":"a","session_id":"b","source":{"subagent":{"thread_spawn":{"parent_thread_id":"c"}}},"turn_id":"d","info":{"id":"skipped"}}}"#,
                Harness::Codex,
                at("2026-11-01T00:00:00Z"),
                false,
                &["a", "b", "d", "c"],
            ),
            (
                r#"{"type":"event_msg","payload":[{"id":"skipped"}]}"#,
                Harness::Codex,
                None,
                false,
                &[],
            ),
        ] {
            let [streamed, parsed] = both(line, harness);
            let mut want = (
                time,
                untimed_matters,
                ids.iter().map(|s| s.to_string()).collect(),
            );
            assert_eq!(streamed.0, want.0, "{line}");
            assert_eq!(streamed.1, want.1, "{line}");
            let sorted = |mut ids: Vec<String>| {
                ids.sort();
                ids
            };
            want.2 = sorted(want.2);
            assert_eq!(sorted(streamed.2), want.2, "{line}");
            assert_eq!((parsed.0, parsed.1, sorted(parsed.2)), want, "{line}");
        }
    }

    #[test]
    fn a_line_the_walk_refuses_is_parsed_as_the_reader_parses_it() {
        // JavaScript writers leave lone surrogates in truncated text, which only the
        // reader's parse accepts.
        let line = br#"{"timestamp":"2026-11-01T00:00:00Z","uuid":"u","sessionId":"s\ud800"}"#;
        let mut ids = vec![];
        let found = pick(line, Harness::Claude, &CLAUDE, &mut |id: &str| {
            ids.push(id.to_string())
        })
        .unwrap();
        assert_eq!(found.time, timestamp(&Value::from("2026-11-01T00:00:00Z")));
        assert!(ids.contains(&"s\u{FFFD}".to_string()), "{ids:?}");
        assert!(
            pick(
                b"{\"timestamp\":",
                Harness::Claude,
                &CLAUDE,
                &mut |_: &str| {}
            )
            .is_none()
        );
    }

    #[test]
    fn a_transcript_the_scan_cannot_read_fails_the_window() {
        let w = crate::test_support::Workspace::new();
        let path = w.claude.join("projects/project/session.jsonl");
        let line = r#"{"type":"user","sessionId":"s","timestamp":"2026-11-01T00:00:00Z"}"#;
        std::fs::write(&path, format!("{line}\n")).unwrap();
        let options = w.scan_options();
        let snapshots = crate::discovery::discover(&options.discovery)
            .unwrap()
            .snapshots;
        assert_eq!(reads(&snapshots, Seed::Since(0), None).unwrap(), [true]);
        // Replaced after discovery, so its identifiers are unknown. The replacement is written
        // while the original exists, so it cannot reuse the original's inode.
        let replacement = path.with_extension("new");
        std::fs::write(&replacement, format!("{line}\n")).unwrap();
        std::fs::rename(&replacement, &path).unwrap();
        assert!(reads(&snapshots, Seed::Since(0), None).is_err());
    }

    #[test]
    fn codex_metadata_without_time_does_not_seed_a_window_but_priced_records_do() {
        let w = crate::test_support::Workspace::new();
        let codex = |id: &str, time: Option<&str>, kind: &str| {
            let mut line = serde_json::json!({
                "type": kind,
                "payload": {"id": id, "usage": {"input_tokens": 1, "output_tokens": 1}}
            });
            if let Some(time) = time {
                line["timestamp"] = serde_json::Value::from(time);
            }
            line
        };
        put(
            &w.codex.join("sessions/old-meta.jsonl"),
            &[codex("old", None, "session_meta")],
        );
        put(
            &w.codex.join("sessions/untimed-usage.jsonl"),
            &[codex("untimed", None, "token_usage_record")],
        );
        put(
            &w.codex.join("sessions/recent-meta.jsonl"),
            &[codex(
                "recent",
                Some("2026-11-20T00:00:00Z"),
                "session_meta",
            )],
        );
        let snapshots = crate::discovery::discover(&w.scan_options().discovery)
            .unwrap()
            .snapshots;
        assert_eq!(
            chosen(&snapshots, "2026-11-01T00:00:00Z"),
            ["recent-meta.jsonl", "untimed-usage.jsonl"]
        );
        assert!(!chosen(&snapshots, "2026-11-01T00:00:00Z").contains(&"old-meta.jsonl".into()));
    }

    #[test]
    fn interrupted_summary_batches_are_kept_for_a_resumed_scan() {
        let w = crate::test_support::Workspace::new();
        let project = w.claude.join("projects/project");
        for index in 0..BATCH_FILES {
            put(
                &project.join(format!("{index:04}.jsonl")),
                &[claude(
                    &format!("session-{index}"),
                    "user",
                    Some("2026-11-01T00:00:00Z"),
                    &format!("uuid-{index}"),
                )],
            );
        }
        let broken = project.join("zzz.jsonl");
        std::fs::write(&broken, b"{\n").unwrap();
        settle(&broken);
        let snapshots = crate::discovery::discover(&w.scan_options().discovery)
            .unwrap()
            .snapshots;
        assert_eq!(snapshots.len(), BATCH_FILES + 1);
        let cache = w.home.join("window-cache");
        std::fs::remove_file(&broken).unwrap();
        std::fs::create_dir(&broken).unwrap();
        assert!(
            select(
                &snapshots,
                Seed::Since(at("2026-11-01T00:00:00Z")),
                Some(&cache),
                SystemTime::now(),
            )
            .is_err()
        );
        assert_eq!(
            Store::load(&cache, SystemTime::now()).entries.len(),
            BATCH_FILES
        );

        std::fs::remove_dir(&broken).unwrap();
        put(
            &broken,
            &[claude(
                "repaired",
                "user",
                Some("2026-11-20T00:00:00Z"),
                "repaired-uuid",
            )],
        );
        let resumed = crate::discovery::discover(&w.scan_options().discovery)
            .unwrap()
            .snapshots;
        let (read, hits) = select(
            &resumed,
            Seed::Since(at("2026-11-01T00:00:00Z")),
            Some(&cache),
            SystemTime::now(),
        )
        .unwrap();
        assert_eq!(hits, BATCH_FILES);
        assert_eq!(read.iter().filter(|read| **read).count(), BATCH_FILES + 1);
    }

    #[test]
    fn summary_batches_bound_bytes_before_the_file_limit() {
        let mut snapshots: Vec<_> = (0..BATCH_FILES)
            .map(|_| crate::test_support::make_snapshot("test", &[], 0))
            .collect();
        for snapshot in &mut snapshots {
            snapshot.bytes = 1 << 20;
        }
        assert_eq!(batch_end(&snapshots, 0), 512);

        snapshots[0].bytes = BATCH_BYTES + 1;
        assert_eq!(batch_end(&snapshots, 0), 1);
    }

    /// When a cached test transcript was last modified, long before any scan.
    const PAST: Duration = Duration::from_secs(1_700_000_000);

    /// Write `lines` to `path`, settled long before any scan.
    fn put(path: &Path, lines: &[serde_json::Value]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(path, text).unwrap();
        settle(path);
    }

    fn settle(path: &Path) {
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(SystemTime::UNIX_EPOCH + PAST).unwrap();
    }

    fn at(time: &str) -> Millis {
        timestamp(&Value::from(time)).unwrap()
    }

    /// The windows each check compares, from wider than the history to past its end.
    const WINDOWS: [&str; 5] = [
        "2026-01-01T00:00:00Z",
        "2026-10-10T00:00:00Z",
        "2026-11-05T00:00:00Z",
        "2026-11-15T00:00:00Z",
        "2026-12-01T00:00:00Z",
    ];

    /// For every window, require a scan begun at `started` to choose from the cache what
    /// fresh summaries choose; returns the snapshots and the fewest summaries a window took
    /// from the cache.
    fn check_at(
        w: &crate::test_support::Workspace,
        cache: &Path,
        started: SystemTime,
    ) -> (Vec<Snapshot>, usize) {
        let snapshots = crate::discovery::discover(&w.scan_options().discovery)
            .unwrap()
            .snapshots;
        let mut fewest = usize::MAX;
        for since in WINDOWS.map(at) {
            let fresh = select(&snapshots, Seed::Since(since), None, started).unwrap();
            assert_eq!(fresh.1, 0);
            let (cached, hits) =
                select(&snapshots, Seed::Since(since), Some(cache), started).unwrap();
            assert_eq!(cached, fresh.0, "since {since}");
            fewest = fewest.min(hits);
        }
        (snapshots, fewest)
    }

    fn check(w: &crate::test_support::Workspace, cache: &Path) -> (Vec<Snapshot>, usize) {
        check_at(w, cache, SystemTime::now())
    }

    /// Which of `snapshots` the window from `since` reads, by file name.
    fn chosen(snapshots: &[Snapshot], since: &str) -> Vec<String> {
        let read = reads(snapshots, Seed::Since(at(since)), None).unwrap();
        let mut names: Vec<String> = snapshots
            .iter()
            .zip(read)
            .filter(|(_, read)| *read)
            .map(|(s, _)| {
                Path::new(&s.file)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into()
            })
            .collect();
        names.sort();
        names
    }

    fn claude(session: &str, kind: &str, time: Option<&str>, uuid: &str) -> serde_json::Value {
        let mut record = serde_json::json!({"type": kind, "sessionId": session, "uuid": uuid});
        if let Some(time) = time {
            record["timestamp"] = Value::from(time);
        }
        record
    }

    #[test]
    fn cached_summaries_choose_what_fresh_ones_do_as_transcripts_change() {
        let w = crate::test_support::Workspace::new();
        let cache = w.home.join("cache");
        let project = w.claude.join("projects/project");
        let codex = |time: &str, payload: serde_json::Value| serde_json::json!({"timestamp": time, "type": "session_meta", "payload": payload});
        // A parent before most windows whose subagent is inside them, joined by session.
        put(
            &project.join("parent.jsonl"),
            &[claude(
                "synthetic-parent-session",
                "user",
                Some("2026-10-01T00:00:00Z"),
                "p1",
            )],
        );
        put(
            &project.join("synthetic-parent-session/subagents/agent-a.jsonl"),
            &[claude(
                "synthetic-parent-session",
                "assistant",
                Some("2026-11-10T00:00:00Z"),
                "s1",
            )],
        );
        // A request without a time, which every window reads.
        put(
            &project.join("untimed.jsonl"),
            &[
                claude("untimed", "user", Some("2026-09-01T00:00:00Z"), "u1"),
                claude("untimed", "assistant", None, "u2"),
            ],
        );
        put(
            &project.join("old.jsonl"),
            &[claude("old", "user", Some("2026-09-01T00:00:00Z"), "o1")],
        );
        // A Codex thread before the narrower windows and its child inside them.
        put(
            &w.codex.join("sessions/thread.jsonl"),
            &[codex(
                "2026-10-15T00:00:00Z",
                serde_json::json!({"id": "synthetic-thread"}),
            )],
        );
        put(
            &w.codex.join("sessions/child.jsonl"),
            &[codex(
                "2026-11-20T00:00:00Z",
                serde_json::json!({"id": "child", "parent_thread_id": "synthetic-thread"}),
            )],
        );
        let (snapshots, hits) = check(&w, &cache);
        let total = snapshots.len();
        assert_eq!((total, hits), (6, 0));
        // Not vacuous: the narrow window reads joined transcripts across the bound.
        assert_eq!(
            chosen(&snapshots, "2026-11-15T00:00:00Z"),
            ["child.jsonl", "thread.jsonl", "untimed.jsonl"]
        );
        assert_eq!(
            chosen(&snapshots, "2026-11-05T00:00:00Z"),
            [
                "agent-a.jsonl",
                "child.jsonl",
                "parent.jsonl",
                "thread.jsonl",
                "untimed.jsonl"
            ]
        );
        assert_eq!(check(&w, &cache).1, total);

        // The cache holds no path or identifier, only digests and numbers, in one private file.
        let files: Vec<_> = std::fs::read_dir(&cache).unwrap().flatten().collect();
        assert_eq!(files.len(), 1);
        let file = cache.join(Store::file());
        let bytes = std::fs::read(&file).unwrap();
        for secret in [&b"synthetic"[..], b"untimed", b"jsonl", b"project"] {
            assert!(!bytes.windows(secret.len()).any(|w| w == secret));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!((mode(&file), mode(&cache)), (0o600, 0o700));
        }

        // An append inside the narrow window, then a truncation and a replacement.
        let old = project.join("old.jsonl");
        let mut text = std::fs::read_to_string(&old).unwrap();
        let appended = claude("old", "assistant", Some("2026-11-30T00:00:00Z"), "o2");
        text.push_str(&format!("{appended}\n"));
        std::fs::write(&old, &text).unwrap();
        settle(&old);
        let (snapshots, hits) = check(&w, &cache);
        assert_eq!(hits, total - 1);
        assert!(chosen(&snapshots, "2026-11-15T00:00:00Z").contains(&"old.jsonl".into()));
        let untimed = project.join("untimed.jsonl");
        put(
            &untimed,
            &[claude(
                "untimed",
                "user",
                Some("2026-09-01T00:00:00Z"),
                "u1",
            )],
        );
        assert_eq!(check(&w, &cache).1, total - 1);
        let agent = project.join("synthetic-parent-session/subagents/agent-a.jsonl");
        let replacement = agent.with_extension("new");
        put(
            &replacement,
            &[claude(
                "synthetic-parent-session",
                "assistant",
                Some("2026-11-11T00:00:00Z"),
                "s1",
            )],
        );
        std::fs::rename(&replacement, &agent).unwrap();
        settle(&agent);
        assert_eq!(check(&w, &cache).1, total - 1);
        assert_eq!(check(&w, &cache).1, total);

        // A transcript written just now is read but not kept, since a later write in the
        // same clock tick could leave it looking unchanged.
        let fresh = project.join("fresh.jsonl");
        let record = claude("fresh", "user", Some("2026-11-20T00:00:00Z"), "f1");
        std::fs::write(&fresh, format!("{record}\n")).unwrap();
        let written = std::fs::metadata(&fresh).unwrap().modified().unwrap();
        let soon = written + Duration::from_secs(1);
        assert_eq!(check_at(&w, &cache, soon).1, total);
        assert_eq!(check_at(&w, &cache, soon).1, total);
        settle(&fresh);
        assert_eq!(check_at(&w, &cache, soon).1, total);
        let total = total + 1;
        assert_eq!(check(&w, &cache).1, total);

        // A same-length rewrite between discovery and reading is read but not kept, and the
        // next scan reads the transcript as it is.
        let late = project.join("late.jsonl");
        let record = |time| claude("late", "user", Some(time), "l1");
        put(&late, &[record("2026-11-20T00:00:00Z")]);
        let discovered = crate::discovery::discover(&w.scan_options().discovery)
            .unwrap()
            .snapshots;
        put(&late, &[record("2026-11-21T00:00:00Z")]);
        // A distinct modification time, since Windows records no change time.
        let handle = std::fs::File::options().write(true).open(&late).unwrap();
        handle
            .set_modified(SystemTime::UNIX_EPOCH + PAST + Duration::from_secs(1))
            .unwrap();
        drop(handle);
        let since = at(WINDOWS[0]);
        let (_, hits) = select(
            &discovered,
            Seed::Since(since),
            Some(&cache),
            SystemTime::now(),
        )
        .unwrap();
        assert_eq!(hits, total);
        assert_eq!(check(&w, &cache).1, total);
        let total = total + 1;
        assert_eq!(check(&w, &cache).1, total);

        // A damaged or cut file is read as none, and replaced.
        let mut bytes = std::fs::read(&file).unwrap();
        let middle = bytes.len() / 2;
        bytes[middle] ^= 1;
        std::fs::write(&file, &bytes).unwrap();
        assert_eq!(check(&w, &cache).1, 0);
        assert_eq!(check(&w, &cache).1, total);
        let bytes = std::fs::read(&file).unwrap();
        std::fs::write(&file, &bytes[..bytes.len() - 1]).unwrap();
        assert_eq!(check(&w, &cache).1, 0);
        assert_eq!(check(&w, &cache).1, total);
    }

    #[test]
    fn entries_no_scan_used_for_a_week_are_dropped() {
        let w = crate::test_support::Workspace::new();
        let cache = w.home.join("cache");
        let project = w.claude.join("projects/project");
        let kept = project.join("kept.jsonl");
        let gone = project.join("gone.jsonl");
        for (path, session) in [(&kept, "kept"), (&gone, "gone")] {
            put(
                path,
                &[claude(session, "user", Some("2026-11-01T00:00:00Z"), "u")],
            );
        }
        let now = SystemTime::now();
        let day = Duration::from_secs(24 * 60 * 60);
        let held = || Store::load(&cache, now).entries.len();
        assert_eq!(check_at(&w, &cache, now).1, 0);
        std::fs::remove_file(&gone).unwrap();
        // This cache's interrupted writes and the files of builds no scan ran for a week go;
        // every other file stays, including old ones whose names only resemble a build's.
        let pid = std::process::id();
        let file = Store::file();
        let build = |digit: &str| format!("{PREFIX}{}", digit.repeat(file.len() - PREFIX.len()));
        let (other, old, recent) = (build("0"), build("1"), build("2"));
        let leftovers = [
            (format!("{file}.{pid}.7.tmp"), 0, false),
            (format!("{file}.1.0.tmp"), 2, false),
            (format!("{other}.1.0.tmp"), 2, false),
            (old.clone(), 11, false),
            (recent, 2, true),
            (format!("{}.1.0.tmp", "0".repeat(64)), 2, true),
            ("notes.txt".to_string(), 11, true),
            (format!("{PREFIX}notes"), 11, true),
            (format!("{old}0"), 11, true),
            (build("A"), 11, true),
            (format!("{old}-backup"), 11, true),
            (format!("{PREFIX}notes.1.0.tmp"), 2, true),
        ];
        for (name, age, _) in &leftovers {
            let file = std::fs::File::create(cache.join(name)).unwrap();
            file.set_modified(now - *age * day).unwrap();
        }
        assert_eq!(check_at(&w, &cache, now + 3 * day).1, 1);
        assert_eq!(held(), 2);
        for (name, _, stays) in &leftovers {
            assert_eq!(cache.join(name).exists(), *stays, "{name}");
        }
        // The kept transcript's use three days on renewed its entry.
        assert_eq!(check_at(&w, &cache, now + 8 * day).1, 1);
        assert_eq!(held(), 1);
        assert_eq!(check_at(&w, &cache, now + 12 * day).1, 1);
        assert_eq!(held(), 1);
    }

    #[test]
    fn a_session_seeds_by_its_ids_hash_or_subagent_file_and_reads_what_joins_it() {
        let w = crate::test_support::Workspace::new();
        let cache = w.home.join("cache");
        let project = w.claude.join("projects/project");
        let time = Some("2026-11-01T00:00:00Z");
        put(
            &project.join("parent.jsonl"),
            &[claude("parent", "user", time, "p1")],
        );
        // Its records name only the parent; the subagent's own ID is its file's.
        put(
            &project.join("parent/subagents/agent-sub.jsonl"),
            &[claude("parent", "assistant", time, "s1")],
        );
        put(
            &project.join("other.jsonl"),
            &[claude("other", "user", time, "o1")],
        );
        let snapshots = crate::discovery::discover(&w.scan_options().discovery)
            .unwrap()
            .snapshots;
        let names = |read: &[bool]| {
            let mut names: Vec<&str> = snapshots
                .iter()
                .zip(read)
                .filter(|(_, read)| **read)
                .map(|(s, _)| s.file.rsplit(['/', '\\']).next().unwrap())
                .collect();
            names.sort();
            names
        };
        let ids = |ids: &[&str]| -> Vec<String> { ids.iter().map(|id| id.to_string()).collect() };
        let started = SystemTime::now();
        for wanted in [ids(&["sub"]), ids(&["parent"])] {
            let fresh = select(&snapshots, Seed::Sessions(&wanted), None, started).unwrap();
            assert_eq!(
                names(&fresh.0),
                ["agent-sub.jsonl", "parent.jsonl"],
                "{wanted:?}"
            );
            // The second scan with a cache reads no transcript to choose.
            select(&snapshots, Seed::Sessions(&wanted), Some(&cache), started).unwrap();
            let cached = select(&snapshots, Seed::Sessions(&wanted), Some(&cache), started);
            assert_eq!(cached.unwrap(), (fresh.0, snapshots.len()));
        }
        let none = select(
            &snapshots,
            Seed::Sessions(&ids(&["missing"])),
            None,
            started,
        );
        assert_eq!(none.unwrap().0, [false; 3]);

        // Another identifier sharing a wanted ID's hash only reads a transcript that need
        // not be, and what it joins.
        let mut reader = Summarizer {
            buffer: vec![],
            joins: HashSet::default(),
        };
        let mut summaries: Vec<Summary> = snapshots
            .iter()
            .map(|s| reader.summary(s, false).unwrap().0)
            .collect();
        let other = snapshots
            .iter()
            .position(|s| s.file.ends_with("other.jsonl"))
            .unwrap();
        summaries[other].joins.push(HASHER.hash_one("missing"));
        let joined = [HASHER.hash_one("missing")].into_iter().collect();
        let summaries: Vec<&Summary> = summaries.iter().collect();
        let read = close(&summaries, vec![false; 3], joined);
        assert_eq!(names(&read), ["other.jsonl"]);
    }
}
