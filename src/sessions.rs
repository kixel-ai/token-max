//! `token-max sessions`: each transcript session's usage at public API prices, for tools such
//! as moq-dev/quest that tie sessions to branches.
//!
//! The reader notes what every record says about its session; the export then prices the
//! session's deduplicated requests on the host that ran it. Native session IDs never reach the
//! report; over SSH they cross only in these session lines.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::collections::{HashMap, HashSet, IndexMap};
use crate::model::{Harness, Harnesses, Millis, Request, Scan, Text, UnpricedCode, Usd};
use crate::prices::{Catalog, add_costs, price_part, request_evidence, server_cost};
use crate::reader::CodexThread;
use crate::repository::{Address, Filter, Scope, Source};
use crate::safe::{ScanError, iso, label};

/// What one transcript record says about its session, taken from the record so the raw
/// record need not outlive its line.
#[derive(Serialize, Deserialize)]
pub(crate) struct Record {
    /// The reader's key for the record's session.
    #[serde(with = "crate::evidence::shared")]
    pub session: Text,
    /// Whether the file is a nested Claude subagent transcript.
    pub subagent: bool,
    #[serde(with = "crate::evidence::shared_option")]
    pub cwd: Option<Text>,
    pub time: Option<Millis>,
    /// Whether the record falls in the selected window.
    pub selected: bool,
    pub names: Names,
}

/// The native IDs and branch a record names.
#[derive(Serialize, Deserialize)]
pub(crate) enum Names {
    Claude {
        session: Option<String>,
        forked_from: Option<String>,
        agent: Option<String>,
        branch: Option<String>,
    },
    /// Codex names them only in its `session_meta`.
    Codex(Option<Box<CodexMeta>>),
}

/// What a Codex `session_meta` names.
#[derive(Serialize, Deserialize)]
pub(crate) struct CodexMeta {
    id: Option<String>,
    parent: Option<String>,
    forked_from: Option<String>,
    review: bool,
    repository: Option<Address>,
    branch: Option<String>,
}

impl Names {
    /// What `raw`, a record of `harness`, names.
    pub(crate) fn of(raw: &Map<String, Value>, harness: Harness) -> Self {
        match harness {
            Harness::Claude => Names::Claude {
                session: native(raw.get("sessionId")),
                forked_from: native(raw.get("forkedFrom").and_then(|f| f.get("sessionId"))),
                agent: native(raw.get("agentId")),
                branch: branch(raw.get("gitBranch")).map(str::to_string),
            },
            Harness::Codex => {
                if raw.get("type").and_then(Value::as_str) != Some("session_meta") {
                    return Names::Codex(None);
                }
                let Some(meta) = raw.get("payload").and_then(Value::as_object) else {
                    return Names::Codex(None);
                };
                let thread = CodexThread::parse(meta);
                let git = meta.get("git");
                Names::Codex(Some(Box::new(CodexMeta {
                    id: native(thread.id.map(Value::from).as_ref()),
                    parent: native(thread.parent.map(Value::from).as_ref()),
                    forked_from: native(meta.get("forked_from_id")),
                    review: thread
                        .spawn
                        .is_some_and(|s| s.native && s.kind.as_deref() == Some("review")),
                    repository: git
                        .and_then(|git| git.get("repository_url")?.as_str())
                        .and_then(Address::parse),
                    branch: branch(git.and_then(|git| git.get("branch"))).map(str::to_string),
                })))
            }
            Harness::OpenCode | Harness::Antigravity => {
                unreachable!("OpenCode and Antigravity sessions come from their own modules")
            }
        }
    }
}

/// A session a harness's own module read whole: its own ID, the session that spawned it,
/// where it ran and the harness version that created it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Native {
    /// The reader's key, an identity of `id`.
    pub key: Text,
    pub id: String,
    pub parent: Option<String>,
    pub cwd: Option<Text>,
    pub version: Option<Text>,
    pub created: Millis,
}

/// A Git branch a session's records name, from the first to the last that named it.
#[derive(Clone, Debug, PartialEq)]
struct Branch {
    name: String,
    first: Millis,
    last: Millis,
}

/// What a session's records name, without content.
#[derive(Clone, Debug, Default, PartialEq)]
struct Facts {
    /// When the session began: its first record, or for Codex its `session_meta`, since a
    /// fork's copied records keep their original times.
    created: Option<Millis>,
    id: Option<String>,
    /// The immediate source of a Claude or Codex fork.
    forked_from: Option<String>,
    parent: Option<String>,
    cwd: Option<Text>,
    /// The remote URL Codex recorded when the session started.
    repository: Option<Address>,
    /// Branches the selected records name.
    branches: Vec<Branch>,
    /// The last branch named before the window, listed when no selected record names one,
    /// since Codex names its branch only in `session_meta`.
    before_window: Option<Branch>,
    review: bool,
    files: Vec<Text>,
}

/// Every session's facts, by the reader's session key.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sessions {
    facts: IndexMap<Text, Facts>,
    // Only Claude requests copied or shared across sessions need more than Request.session.
    occurrences: HashMap<Text, IndexMap<Text, bool>>,
    // The reader's opaque key can be shared across harnesses. Native parent links cannot.
    lineage: HashMap<(Harness, String), Option<String>>,
    /// The last session observed, since consecutive records almost always share one.
    last: usize,
}

/// A recorded native ID, such as a UUID; anything else is not kept.
fn native(value: Option<&Value>) -> Option<String> {
    label(value?)
}

/// A name Git could have given a branch.
fn branch(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str).filter(|name| {
        (1..=255).contains(&name.len())
            && !name.chars().any(|c| c.is_control() || c.is_whitespace())
    })
}

/// The native ID of a Claude subagent transcript at `file` whose records name no `agentId`:
/// its file name without `agent-` and `.jsonl`. None for a file outside a `subagents`
/// directory.
pub(crate) fn subagent_file_id(file: &str) -> Option<String> {
    if !crate::exposure::is_subagent(file) {
        return None;
    }
    let name = file.rsplit(['/', '\\']).next()?;
    let stem = name.strip_suffix(".jsonl").unwrap_or(name);
    native(Some(&stem.strip_prefix("agent-").unwrap_or(stem).into()))
}

impl Sessions {
    /// The directory a session's first record names, where it started.
    pub(crate) fn cwd(&self, session: &str) -> Option<&Text> {
        self.facts.get(session)?.cwd.as_ref()
    }

    /// A session's native ID and the native ID of the session it was spawned from.
    pub(crate) fn native(&self, session: &str) -> (Option<&str>, Option<&str>) {
        let facts = self.facts.get(session);
        (
            facts.and_then(|f| f.id.as_deref()),
            facts.and_then(|f| f.parent.as_deref()),
        )
    }

    /// When a session began: its first record, or for Codex its `session_meta`.
    pub(crate) fn created(&self, session: &str) -> Option<Millis> {
        self.facts.get(session)?.created
    }

    /// Every session's key, in the order first observed.
    pub(crate) fn keys(&self) -> impl Iterator<Item = &Text> {
        self.facts.keys()
    }

    /// The transcript files a session's records came from.
    pub(crate) fn files(&self, session: &str) -> &[Text] {
        self.facts.get(session).map_or(&[], |f| &f.files)
    }

    /// The remote URL Codex recorded when the session started.
    pub(crate) fn recorded_repository(&self, session: &str) -> Option<&Address> {
        self.facts.get(session)?.repository.as_ref()
    }

    /// Note a session its harness's own module read whole, such as an OpenCode database row,
    /// which names everything a session's records would.
    pub(crate) fn recorded(&mut self, harness: Harness, session: &Native, file: &Text) {
        let facts = self.facts.entry(session.key.clone()).or_default();
        facts.created = Some(session.created);
        facts.id = native(Some(&Value::from(session.id.as_str())));
        facts.parent = session
            .parent
            .as_deref()
            .and_then(|p| native(Some(&Value::from(p))));
        if let Some(id) = &facts.id {
            self.lineage
                .insert((harness, id.clone()), facts.parent.clone());
        }
        facts.cwd = session.cwd.clone();
        if !facts.files.contains(file) {
            facts.files.push(file.clone());
        }
    }

    /// Retain links through conversations whose transcripts are no longer available.
    pub(crate) fn antigravity_links(&mut self, links: Vec<(String, Option<String>)>) {
        for (id, parent) in links {
            self.lineage.insert((Harness::Antigravity, id), parent);
        }
    }

    /// Save each holder before deduplication, with true for an original occurrence.
    pub(crate) fn occurrence(&mut self, r: &Request, copied: bool, prior: Option<&Request>) {
        if !copied
            && prior.is_none_or(|p| p.session == r.session)
            && !self.occurrences.contains_key(&r.id)
        {
            return;
        }
        let holders = self.occurrences.entry(r.id.clone()).or_insert_with(|| {
            let mut holders = IndexMap::default();
            // An earlier copy would already have created this entry.
            if let Some(p) = prior {
                holders.insert(p.session.clone(), true);
            }
            holders
        });
        *holders.entry(r.session.clone()).or_default() |= !copied;
    }

    /// Take in what one record of `file` says about its session.
    pub(crate) fn observe(&mut self, file: &Text, record: Record) {
        let index = match self.facts.get_index(self.last) {
            Some((key, _)) if *key == record.session => self.last,
            _ => {
                let entry = self.facts.entry(record.session);
                let index = entry.index();
                entry.or_default();
                index
            }
        };
        self.last = index;
        let facts = &mut self.facts[index];
        let new_file = facts.files.last() != Some(file) && !facts.files.contains(file);
        if new_file {
            facts.files.push(file.clone());
        }
        if facts.cwd.is_none() {
            facts.cwd = record.cwd;
        }
        let earliest = |created: Option<Millis>| match (created, record.time) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let name = match record.names {
            // A subagent's records carry its parent's session ID and its own agent ID.
            Names::Claude {
                session,
                forked_from,
                agent,
                branch,
            } => {
                facts.created = earliest(facts.created);
                facts.forked_from = facts.forked_from.take().or(forked_from);
                let update = facts.id.is_none() || (record.subagent && facts.parent.is_none());
                if update {
                    if record.subagent {
                        facts.parent = facts.parent.take().or(session);
                        facts.id = facts
                            .id
                            .take()
                            .or_else(|| agent.or_else(|| subagent_file_id(file)));
                    } else {
                        facts.id = session;
                    }
                }
                if (new_file || update)
                    && let Some(id) = &facts.id
                {
                    let parent = if record.subagent {
                        facts.parent.clone()
                    } else {
                        None
                    };
                    self.lineage.insert((Harness::Claude, id.clone()), parent);
                }
                branch
            }
            Names::Codex(None) => return,
            Names::Codex(Some(meta)) => {
                let CodexMeta {
                    id,
                    parent,
                    forked_from,
                    review,
                    repository,
                    branch,
                } = *meta;
                facts.created = earliest(facts.created);
                if let Some(id) = &id {
                    let link = self
                        .lineage
                        .entry((Harness::Codex, id.clone()))
                        .or_default();
                    if link.is_none() {
                        link.clone_from(&parent);
                    }
                }
                facts.id = facts.id.take().or(id);
                facts.parent = facts.parent.take().or(parent);
                facts.forked_from = facts.forked_from.take().or(forked_from);
                facts.review |= review;
                facts.repository = facts.repository.take().or(repository);
                branch
            }
        };
        let (Some(time), Some(name)) = (record.time, name) else {
            return;
        };
        let at = || Branch {
            name: name.clone(),
            first: time,
            last: time,
        };
        if !record.selected {
            if facts.before_window.as_ref().is_none_or(|b| b.last <= time) {
                facts.before_window = Some(at());
            }
        } else if let Some(b) = facts.branches.iter_mut().find(|b| b.name == name) {
            b.first = b.first.min(time);
            b.last = b.last.max(time);
        } else {
            facts.branches.push(at());
        }
    }
}

/// A branch as the export prints it.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct BranchSpan {
    pub name: String,
    pub first: String,
    pub last: String,
}

/// One model and effort's usage within a session.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelUsage {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub requests: u64,
    /// Input tokens that neither read nor wrote the cache.
    pub input_tokens: i64,
    pub cache_write_tokens: i64,
    pub cache_read_tokens: i64,
    pub output_tokens: i64,
    /// The priced cost; a lower bound unless `complete`.
    pub cost_usd: Usd,
    pub complete: bool,
    /// Why some charge in the row is unpriced, first seen first; empty when `complete`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unpriced_reasons: Vec<String>,
    /// The codes of `unpriced_reasons`, each once, first seen first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unpriced_codes: Vec<UnpricedCode>,
}

/// An older SSH peer can omit this marker.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Accounting {
    Incremental,
}

/// One session's priced usage: one line of `token-max sessions`.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    /// The SSH destination the session ran on, as given to `--ssh`, or None for this host.
    pub host: Option<String>,
    pub harness: Harness,
    pub session: Option<String>,
    /// The immediate source session for a Claude or Codex fork.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_from: Option<String>,
    /// Session totals contain only requests incremental to this transcript.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accounting: Option<Accounting>,
    /// The session a subagent or Codex review thread was spawned from.
    pub parent: Option<String>,
    /// Private SSH routing only. The nearest selected ancestor when a filter omitted
    /// the immediate parent's row. Removed before writing JSON lines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    pub review: bool,
    pub cwd: Option<String>,
    /// Remote URLs without userinfo, resolved on the session's host.
    pub repositories: Option<Vec<String>>,
    /// Where `repositories` came from; None exactly when it is.
    pub repositories_source: Option<Source>,
    pub branches: Vec<BranchSpan>,
    pub start: String,
    pub end: String,
    /// The catalog and pricing rules that priced the session (see [`Catalog::revision`]).
    pub catalog_revision: String,
    pub models: Vec<ModelUsage>,
    /// The exact total of the models' costs, which can differ in the last digit from adding
    /// their rounded values.
    pub cost_usd: Usd,
    /// False when any request could not be priced or a file had unreadable or unfinished lines.
    pub complete: bool,
    pub skipped_lines: u64,
    /// Bytes of unfinished trailing lines this snapshot left out, which the writer may
    /// finish before a consumer checks; false in `complete` while nonzero.
    pub deferred_bytes: u64,
    pub files: Vec<String>,
}

/// Which session owns each request.
pub(crate) struct Owners<'s> {
    facts: &'s IndexMap<Text, Facts>,
    occurrences: &'s HashMap<Text, IndexMap<Text, bool>>,
    /// The sessions whose files hold each file.
    held: HashMap<&'s str, Vec<&'s Text>>,
    ids: HashMap<&'s str, &'s Facts>,
}

impl<'s> Owners<'s> {
    pub(crate) fn new(sessions: &'s Sessions) -> Self {
        let facts = &sessions.facts;
        let mut held: HashMap<&str, Vec<&Text>> = HashMap::default();
        for (key, f) in facts {
            for file in &f.files {
                held.entry(file).or_default().push(key);
            }
        }
        let ids = facts
            .values()
            .filter_map(|f| Some((f.id.as_deref()?, f)))
            .collect();
        Self {
            facts,
            held,
            ids,
            occurrences: &sessions.occurrences,
        }
    }

    /// Codex ranks by time first and Claude by depth first. A Codex fork's `session_meta` is written when it is forked,
    /// after its source began, so time decides even when an intermediate fork's rollout is
    /// missing. For Codex, depth breaks only an exact tie: where the recorded chain connects two
    /// forks, the descendant's depth is greater.
    fn rank(&self, key: &Text) -> (Millis, usize) {
        let mut f = self.facts.get(key);
        let created = f.and_then(|f| f.created).unwrap_or(Millis::MAX);
        let mut depth = 0;
        // Bounded so a cycle in recorded lineage cannot loop.
        while depth < self.facts.len()
            && let Some(source) = f.and_then(|f| self.ids.get(f.forked_from.as_deref()?))
        {
            f = Some(source);
            depth += 1;
        }
        (created, depth)
    }

    /// The session among `keys` that owns what they share: the earliest source.
    pub(crate) fn first<'k>(&self, keys: impl IntoIterator<Item = &'k Text>) -> Option<&'k Text> {
        keys.into_iter().min_by_key(|key| self.rank(key))
    }

    /// Every session holding a copy of `r`, including prefixes replayed by audit.
    pub(crate) fn holding<'r>(&self, r: &'r Request) -> Vec<&'r Text>
    where
        's: 'r,
    {
        if let Some(holders) = self.occurrences.get(&r.id) {
            return holders.keys().collect();
        }
        let mut found = vec![&r.session];
        if r.harness == Harness::Codex {
            for key in r
                .locations
                .iter()
                .filter_map(|l| self.held.get(&*l.file))
                .flatten()
            {
                if !found.contains(key) {
                    found.push(key);
                }
            }
        }
        found
    }

    /// A marked Claude copy never owns a request, even if its source is missing.
    pub(crate) fn of<'r>(&self, r: &'r Request) -> Option<&'r Text>
    where
        's: 'r,
    {
        if let Some(holders) = self.occurrences.get(&r.id) {
            return holders
                .iter()
                .filter_map(|(key, &original)| original.then_some(key))
                .min_by_key(|&key| {
                    let (created, depth) = self.rank(key);
                    (
                        depth,
                        created,
                        self.facts.get(key).and_then(|f| f.id.as_deref()),
                        key,
                    )
                });
        }
        if r.harness != Harness::Codex || r.locations.len() < 2 {
            return Some(&r.session);
        }
        let own = self.rank(&r.session);
        Some(
            r.locations
                .iter()
                .filter_map(|l| self.held.get(&*l.file))
                .flatten()
                .map(|key| (self.rank(key), *key))
                .min_by_key(|(rank, _)| *rank)
                .filter(|(rank, _)| *rank < own)
                .map_or(&r.session, |(_, key)| key),
        )
    }
}

/// Follow each parent edge at most once, even for cyclic or overlapping trees.
pub(crate) fn closure<K: Copy + Eq + std::hash::Hash>(
    roots: impl IntoIterator<Item = K>,
    edges: impl IntoIterator<Item = (K, K)>,
) -> HashSet<K> {
    let mut children = HashMap::<K, Vec<K>>::default();
    for (parent, child) in edges {
        children.entry(parent).or_default().push(child);
    }
    let mut pending: Vec<_> = roots.into_iter().collect();
    let mut seen = HashSet::default();
    while let Some(key) = pending.pop() {
        if seen.insert(key)
            && let Some(next) = children.remove(&key)
        {
            pending.extend(next);
        }
    }
    seen
}

/// Select whole trees in start order, both on a single host and after merging hosts.
/// Without a limit a requested root can itself be outside the time window.
pub(crate) fn trees<'a>(
    rows: impl DoubleEndedIterator<Item = &'a Session> + Clone,
    ids: &[String],
    limit: Option<usize>,
) -> Vec<bool> {
    let key = |r: &'a Session, id: &'a str| (r.host.as_deref(), r.harness, id);
    let edges = rows.clone().filter_map(|r| {
        let parent = r.via.as_deref().or(r.parent.as_deref())?;
        Some((key(r, parent), key(r, r.session.as_deref()?)))
    });
    let roots = rows.clone().rev().filter_map(|r| {
        let id = r.session.as_deref()?;
        ids.iter().any(|s| s == id).then(|| key(r, id))
    });
    let selected = match limit {
        Some(n) => closure(roots.take(n), edges),
        None => closure(
            roots.chain(
                edges
                    .clone()
                    .map(|(parent, _)| parent)
                    .filter(|(_, _, id)| ids.iter().any(|s| s == id)),
            ),
            edges,
        ),
    };
    rows.map(|r| {
        r.session
            .as_deref()
            .is_some_and(|id| selected.contains(&key(r, id)))
    })
    .collect()
}

/// Apply the same newest-first cut to each host and to the merged stream.
pub(crate) fn limit<T>(
    rows: &mut Vec<(T, Session)>,
    limit: Option<usize>,
    roots: Option<&[String]>,
) {
    let Some(n) = limit else { return };
    if let Some(ids) = roots {
        let mut keep = trees(rows.iter().map(|(_, r)| r), ids, Some(n)).into_iter();
        rows.retain(|_| keep.next().expect("one selection per row"));
    } else {
        rows.drain(..rows.len().saturating_sub(n));
    }
}

/// Which sessions a host should export.
#[derive(Clone, Debug, Default)]
pub struct Options<'a> {
    /// The repository evidence available on this host.
    pub filter: Filter<'a>,
    /// Restrict the export to these harnesses.
    pub harnesses: Harnesses,
    /// Return the newest matching rows up to this limit, ordered by first request.
    pub limit: Option<usize>,
    /// Export only the sessions whose native ID is one of these, when set.
    pub sessions: Option<&'a [String]>,
    /// Follow parent links from the requested native IDs.
    pub descendants: bool,
}

/// Export matching sessions on this host, ordered by first request.
pub fn export(
    scan: &Scan,
    catalog: &Catalog,
    options: &Options<'_>,
) -> Result<Vec<Session>, ScanError> {
    struct Totals<'a> {
        harness: Harness,
        start: Millis,
        end: Millis,
        rows: IndexMap<(Option<&'a str>, Option<&'a str>), ModelUsage>,
    }
    let revision = catalog.revision();
    let facts = &scan.sessions.facts;
    // A filtered-out session can still connect two visible sessions.
    let mut parents = HashMap::default();
    let selected = options.sessions.filter(|_| options.descendants).map(|ids| {
        let mut roots = Vec::new();
        for ((harness, id), parent) in &scan.sessions.lineage {
            if !options.harnesses.has(*harness) {
                continue;
            }
            let key = (*harness, id.as_str());
            if ids.contains(id) {
                roots.push(key);
            }
            if let Some(parent) = parent {
                parents.insert(key, (*harness, parent.as_str()));
            }
        }
        closure(
            roots,
            parents.iter().map(|(&child, &parent)| (parent, child)),
        )
    });
    let owners = Owners::new(&scan.sessions);
    let mut sessions: IndexMap<&Text, Totals> = IndexMap::default();
    for r in scan
        .requests
        .iter()
        .filter(|r| options.harnesses.has(r.harness))
    {
        let Some(key) = owners.of(r) else { continue };
        // Exactly, so a session joined to a selected one, or a hash collision that read its
        // transcript, is never exported in its place.
        if let Some(ids) = options.sessions {
            let id = facts.get(key).and_then(|f| f.id.as_deref());
            if !id.is_some_and(|id| match &selected {
                Some(keys) => keys.contains(&(r.harness, id)),
                None => ids.iter().any(|t| t == id),
            }) {
                continue;
            }
        }
        let totals = sessions.entry(key).or_insert_with(|| Totals {
            harness: r.harness,
            start: r.time,
            end: r.end_time,
            rows: IndexMap::default(),
        });
        totals.start = totals.start.min(r.time);
        totals.end = totals.end.max(r.end_time);
        let costs: Vec<_> = r.parts.iter().map(|p| price_part(catalog, r, p)).collect();
        let server = server_cost(r);
        let evidence = request_evidence(r, add_costs(costs.iter().chain([&server])));
        for (index, (p, cost)) in r.parts.iter().zip(&costs).enumerate() {
            let key = (p.model.as_deref(), r.effort.as_deref());
            let row = totals.rows.entry(key).or_insert_with(|| ModelUsage {
                model: key.0.map(str::to_string),
                effort: key.1.map(str::to_string),
                requests: 0,
                input_tokens: 0,
                cache_write_tokens: 0,
                cache_read_tokens: 0,
                output_tokens: 0,
                cost_usd: Usd::ZERO,
                complete: true,
                unpriced_reasons: vec![],
                unpriced_codes: vec![],
            });
            let u = &p.usage;
            let read = u.read.unwrap_or(0);
            let write = u.write.unwrap_or(0);
            row.input_tokens += u.input.map_or(0, |input| input - read - write);
            row.cache_write_tokens += write;
            row.cache_read_tokens += read;
            row.output_tokens += u.output.unwrap_or(0);
            row.cost_usd += cost.known_usd;
            // A part, the server fee or the request's own record can leave the request
            // unpriced; every row it reaches says why.
            if evidence.total_usd.is_none() {
                row.complete = false;
                for unknown in &evidence.unknown {
                    let reason = unknown.reason();
                    if !row.unpriced_reasons.iter().any(|r| r == reason) {
                        row.unpriced_reasons.push(reason.to_string());
                    }
                    // Every gap pricing finds has a code; only a replay's counterfactual lacks one.
                    if let Some(code) = unknown.code()
                        && !row.unpriced_codes.contains(&code)
                    {
                        row.unpriced_codes.push(code);
                    }
                }
            }
            // A request counts once in each row its parts reach.
            if !r.parts[..index].iter().any(|q| q.model.as_deref() == key.0) {
                row.requests += 1;
            }
            // Server fees belong to the request, which its first part stands for.
            if index == 0 {
                row.cost_usd += server.known_usd;
            }
        }
    }
    let snapshots: HashMap<&str, _> = scan
        .snapshots
        .iter()
        .map(|s| (s.file.as_str(), s))
        .collect();
    let mut scope = Scope::new(options.filter);
    let mut result = Vec::new();
    for (key, totals) in sessions {
        let facts = facts.get(key);
        let cwd = facts.and_then(|f| f.cwd.as_deref());
        let recorded = facts.and_then(|f| f.repository.as_ref());
        if !scope.covers(cwd, recorded)? {
            continue;
        }
        let repositories = match (recorded, cwd) {
            (Some(recorded), _) => Some((vec![recorded.printed.clone()], Source::Recorded)),
            (None, Some(cwd)) => scope
                .checkout(cwd)?
                .filter(|found| !found.urls.is_empty())
                .map(|found| (found.urls.clone(), Source::Checkout)),
            (None, None) => None,
        };
        let files = facts.map_or(&[][..], |f| &f.files[..]);
        let (skipped_lines, deferred) = files
            .iter()
            .filter_map(|file| snapshots.get(&**file))
            .fold((0, 0), |(lines, bytes), s| {
                (lines + s.skipped_lines, bytes + s.deferred_bytes)
            });
        let models: Vec<ModelUsage> = totals.rows.into_values().collect();
        let session = Session {
            host: None,
            harness: totals.harness,
            session: facts.and_then(|f| f.id.clone()),
            forked_from: facts.and_then(|f| f.forked_from.clone()),
            accounting: Some(Accounting::Incremental),
            parent: facts.and_then(|f| f.parent.clone()),
            via: None,
            review: facts.is_some_and(|f| f.review),
            cwd: cwd.map(str::to_string),
            repositories_source: repositories.as_ref().map(|(_, source)| *source),
            repositories: repositories.map(|(urls, _)| urls),
            branches: facts
                .map(|f| match &f.before_window {
                    Some(before) if f.branches.is_empty() => std::slice::from_ref(before),
                    _ => &f.branches[..],
                })
                .unwrap_or_default()
                .iter()
                .map(|b| BranchSpan {
                    name: b.name.clone(),
                    first: iso(b.first),
                    last: iso(b.last),
                })
                .collect(),
            start: iso(totals.start),
            end: iso(totals.end),
            catalog_revision: revision.clone(),
            cost_usd: models.iter().map(|m| m.cost_usd).sum(),
            complete: models.iter().all(|m| m.complete) && skipped_lines == 0 && deferred == 0,
            models,
            skipped_lines,
            deferred_bytes: deferred,
            files: files.iter().map(|f| f.to_string()).collect(),
        };
        result.push((totals.start, session));
    }
    result.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.session.cmp(&b.1.session)));
    let roots = options.sessions.filter(|_| options.descendants);
    if let Some(ids) = roots {
        // Memoize the nearest visible ancestor through gaps left by --since or --repo.
        // Stop at requested IDs too when no limit requires a visible root.
        let mut nearest: HashMap<_, _> = result
            .iter()
            .filter_map(|(_, r)| {
                let id = r.session.as_deref()?;
                Some(((r.harness, id), id))
            })
            .collect();
        let mut routes = Vec::with_capacity(result.len());
        for (_, row) in &result {
            let mut path = Vec::new();
            let mut current = row.parent.as_deref();
            while let Some(id) = current {
                let key = (row.harness, id);
                if let Some(&anchor) = nearest.get(&key) {
                    current = Some(anchor);
                    break;
                }
                if options.limit.is_none() && ids.iter().any(|root| root == id) {
                    break;
                }
                // Removing the traversed edges also terminates a parent cycle.
                path.push(key);
                current = parents.remove(&key).map(|(_, parent)| parent);
            }
            if let Some(anchor) = current {
                nearest.extend(path.into_iter().map(|key| (key, anchor)));
            }
            routes.push(
                current
                    .filter(|id| Some(*id) != row.parent.as_deref())
                    .map(str::to_owned),
            );
        }
        for ((_, row), via) in result.iter_mut().zip(routes) {
            row.via = via;
        }
    }
    limit(&mut result, options.limit, roots);
    Ok(result.into_iter().map(|(_, session)| session).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reader::scan;
    use crate::test_support::{Workspace, prices};
    use serde_json::json;
    use std::path::Path;

    fn write(path: &Path, records: &[Value], tail: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut text: String = records.iter().map(|r| format!("{r}\n")).collect();
        text.push_str(tail);
        std::fs::write(path, text).unwrap();
    }

    /// A Claude reply billed 100 uncached, 1000 read, 500 written for 5m, and 50 output
    /// tokens: $0.0041 on the synthetic Opus prices.
    fn reply(session: &str, id: &str, time: &str, branch: &str, effort: &str) -> Value {
        json!({"type": "assistant", "uuid": format!("uuid-{id}"), "sessionId": session,
            "timestamp": time, "version": "2.1.322", "cwd": "/synthetic/project",
            "gitBranch": branch, "effort": effort,
            "message": {"id": format!("message-{id}"), "model": "claude-opus-5-5",
                "content": [{"type": "text", "text": "SYNTHETIC_PRIVATE_REPLY"}],
                "usage": {"input_tokens": 100, "output_tokens": 50,
                    "cache_read_input_tokens": 1000, "cache_creation_input_tokens": 500,
                    "cache_creation": {"ephemeral_5m_input_tokens": 500,
                        "ephemeral_1h_input_tokens": 0},
                    "service_tier": "standard", "speed": "standard",
                    "inference_geo": "global",
                    "server_tool_use": {"web_search_requests": 0}}}})
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-12
    }

    #[test]
    fn claude_subagents_and_copies_are_their_own_sessions_and_count_once() {
        let w = Workspace::new();
        let project = w.claude.join("projects/project");
        let first = reply("session-a", "a1", "2026-11-01T00:01:00Z", "main", "high");
        write(
            &project.join("session-a.jsonl"),
            &[
                // Before the window: neither its cost nor its branch counts.
                reply("session-a", "a0", "2026-10-31T00:00:00Z", "old", "high"),
                json!({"type": "user", "sessionId": "session-a", "gitBranch": "main",
                    "timestamp": "2026-11-01T00:00:00Z", "cwd": "/synthetic/project",
                    "message": {"role": "user", "content": "SYNTHETIC_PRIVATE_PROMPT"}}),
                first.clone(),
                reply("session-a", "a2", "2026-11-01T00:02:00Z", "feature", "low"),
            ],
            "{\"type\":\"assistant\",\"truncated\n",
        );
        let mut subagent = reply("session-a", "s1", "2026-11-01T00:03:00Z", "quest/a", "high");
        subagent["agentId"] = json!("x1");
        subagent["isSidechain"] = json!(true);
        write(
            &project.join("session-a/subagents/agent-x1.jsonl"),
            &[subagent],
            "",
        );
        // A fork copies the conversation so far, then continues as its own session.
        write(
            &project.join("session-b.jsonl"),
            &[
                first,
                reply("session-b", "b1", "2026-11-01T00:04:00Z", "main", "high"),
            ],
            "",
        );
        let mut options = w.scan_options();
        options.since = Some(1_793_491_200_000);
        let sessions = export(&scan(&options).unwrap(), &prices(), &Options::default()).unwrap();
        let ids: Vec<_> = sessions.iter().map(|s| s.session.as_deref()).collect();
        assert_eq!(ids, [Some("session-a"), Some("x1"), Some("session-b")]);

        let main = &sessions[0];
        assert_eq!(main.harness, Harness::Claude);
        assert_eq!(main.parent, None);
        assert_eq!(main.cwd.as_deref(), Some("/synthetic/project"));
        let span = |name: &str, first: &str, last: &str| BranchSpan {
            name: name.into(),
            first: format!("2026-11-01T00:{first}:00.000Z"),
            last: format!("2026-11-01T00:{last}:00.000Z"),
        };
        assert_eq!(
            main.branches,
            [span("main", "00", "01"), span("feature", "02", "02")]
        );
        assert_eq!(
            (&*main.start, &*main.end),
            ("2026-11-01T00:01:00.000Z", "2026-11-01T00:02:00.000Z")
        );
        let efforts: Vec<_> = main.models.iter().map(|m| m.effort.as_deref()).collect();
        assert_eq!(efforts, [Some("high"), Some("low")]);
        let high = &main.models[0];
        assert_eq!(high.model.as_deref(), Some("claude-opus-5-5"));
        let tokens = |m: &ModelUsage| {
            (
                m.requests,
                m.input_tokens,
                m.cache_read_tokens,
                m.cache_write_tokens,
                m.output_tokens,
            )
        };
        assert_eq!(tokens(high), (1, 100, 1000, 500, 50));
        assert!(high.complete && close(high.cost_usd.to_f64(), 0.0041));
        assert!(close(main.cost_usd.to_f64(), 0.0082));
        // The truncated line may have held usage, so the total is only a lower bound.
        assert_eq!(main.skipped_lines, 1);
        assert!(!main.complete);
        assert_eq!(
            main.files.len(),
            2,
            "the fork's copy is listed with the original"
        );

        let sub = &sessions[1];
        assert_eq!(sub.parent.as_deref(), Some("session-a"));
        assert_eq!(sub.branches[0].name, "quest/a");
        assert!(sub.complete && close(sub.cost_usd.to_f64(), 0.0041));

        let fork = &sessions[2];
        assert_eq!(
            fork.models[0].requests, 1,
            "the copied reply stays with session-a"
        );
        assert!(fork.complete && close(fork.cost_usd.to_f64(), 0.0041));
    }

    #[test]
    fn claude_forks_export_only_original_work_even_when_sources_disappear() {
        let w = Workspace::new();
        let project = w.claude.join("projects/project");
        let work = |session: &str, minute: u8| {
            reply(
                session,
                session,
                &format!("2026-11-01T00:0{minute}:00Z"),
                "main",
                "high",
            )
        };
        let copy = |mut record: Value, session: &str, source: &str| {
            record["sessionId"] = json!(session);
            record["forkedFrom"] = json!({"sessionId": source, "messageUuid": record["uuid"]});
            record
        };
        let leaf = project.join("a-leaf.jsonl");
        let fork = project.join("b-fork.jsonl");
        let root = project.join("c-root.jsonl");
        write(
            &leaf,
            &[
                copy(work("root", 1), "leaf", "fork"),
                copy(work("fork", 2), "leaf", "fork"),
                work("leaf", 3),
            ],
            "",
        );
        write(
            &fork,
            &[copy(work("root", 1), "fork", "root"), work("fork", 2)],
            "",
        );
        write(&root, &[work("root", 1)], "");
        let mut options = w.scan_options();
        let rows = export(&scan(&options).unwrap(), &prices(), &Options::default()).unwrap();
        assert_eq!(rows.len(), 3);
        for (i, (id, source)) in [
            ("root", None),
            ("fork", Some("root")),
            ("leaf", Some("fork")),
        ]
        .into_iter()
        .enumerate()
        {
            let row = &rows[i];
            assert_eq!(row.session.as_deref(), Some(id));
            assert_eq!(row.start, format!("2026-11-01T00:0{}:00.000Z", i + 1));
            assert_eq!(row.models[0].requests, 1);
            assert!(close(row.cost_usd.to_f64(), 0.0041));
            let wire = serde_json::to_value(row).unwrap();
            assert_eq!(wire["accounting"], "incremental");
            assert_eq!(wire.get("forkedFrom"), source.map(Value::from).as_ref());
            assert_eq!(
                targeted(&options, &[id], Harnesses::default(), None).0,
                std::slice::from_ref(row)
            );
        }
        options.since = Some(1_793_491_380_000);
        assert_eq!(
            window_agrees(options.clone()),
            ["a-leaf", "b-fork", "c-root"]
        );
        options.since = None;
        for (index, path) in [(1, root), (2, fork)] {
            std::fs::remove_file(path).unwrap();
            let history = scan(&options).unwrap();
            assert_eq!(history.requests.len(), 3);
            assert_eq!(
                export(&history, &prices(), &Options::default()).unwrap(),
                rows[index..]
            );
        }
    }

    #[test]
    fn claude_same_start_is_not_evidence_of_a_copy() {
        let w = Workspace::new();
        let project = w.claude.join("projects/project");
        for (file, id) in [
            ("a", "second"),
            ("b", "first"),
            ("c", "third"),
            ("d", "fourth"),
        ] {
            let mut records = vec![reply(id, id, "2026-11-01T00:01:00Z", "main", "high")];
            // Only the first pair shares a legacy request. Native ID breaks the tie.
            if matches!(id, "first" | "second") {
                records.push(reply(id, "shared", "2026-11-01T00:02:00Z", "main", "high"));
            }
            write(&project.join(format!("{file}.jsonl")), &records, "");
        }
        let rows = export(
            &scan(&w.scan_options()).unwrap(),
            &prices(),
            &Options::default(),
        )
        .unwrap();
        assert_eq!(
            rows.iter()
                .map(|r| (r.session.as_deref(), r.models[0].requests))
                .collect::<Vec<_>>(),
            [
                (Some("first"), 2),
                (Some("fourth"), 1),
                (Some("second"), 1),
                (Some("third"), 1)
            ]
        );
    }

    #[test]
    fn a_line_still_being_written_is_deferred_in_its_snapshot_whatever_the_writer_does_next() {
        let w = Workspace::new();
        let file = w.claude.join("projects/project/session-a.jsonl");
        let first = reply("session-a", "a1", "2026-11-01T00:01:00Z", "main", "high");
        let second = format!(
            "{}\n",
            reply("session-a", "a2", "2026-11-01T00:02:00Z", "main", "high")
        );
        let (head, tail) = second.split_at(second.len() / 2);
        write(&file, &[first], head);
        let options = w.scan_options();
        let snapshot = scan(&options).unwrap();
        let sessions = export(&snapshot, &prices(), &Options::default()).unwrap();
        assert_eq!(sessions[0].deferred_bytes, head.len() as u64);
        assert_eq!(sessions[0].skipped_lines, 0);
        assert_eq!(sessions[0].models[0].requests, 1);
        assert!(!sessions[0].complete);

        // The writer finishes the line after the snapshot: the snapshot still says it left
        // the line out.
        let mut text = std::fs::read_to_string(&file).unwrap();
        text.push_str(tail);
        std::fs::write(&file, text).unwrap();
        let again = export(&snapshot, &prices(), &Options::default()).unwrap();
        assert_eq!(again, sessions);

        // The next scan reads it whole.
        let next = export(&scan(&options).unwrap(), &prices(), &Options::default()).unwrap();
        assert_eq!((next[0].deferred_bytes, next[0].models[0].requests), (0, 2));
        assert!(next[0].complete);
    }

    #[test]
    fn an_unpriced_session_read_whole_defers_nothing() {
        let w = Workspace::new();
        let mut unknown = reply("session-a", "a1", "2026-11-01T00:01:00Z", "main", "high");
        unknown["message"]["model"] = json!("claude-unlisted-1");
        write(
            &w.claude.join("projects/project/session-a.jsonl"),
            &[unknown],
            "",
        );
        let sessions = export(
            &scan(&w.scan_options()).unwrap(),
            &prices(),
            &Options::default(),
        )
        .unwrap();
        assert!(
            !sessions[0].complete,
            "an unpriced request is a lower bound"
        );
        assert_eq!(sessions[0].deferred_bytes, 0);
    }

    /// Export with and without skipping transcripts, require the same requests and
    /// sessions, and return the names of the transcripts the window read.
    fn window_agrees(options: crate::reader::ScanOptions) -> Vec<String> {
        use crate::reader::Reach;
        let history = scan(&crate::reader::ScanOptions {
            reach: Reach::History,
            ..options.clone()
        })
        .unwrap();
        let reading = std::sync::Arc::new(crate::reader::Reading::default());
        let window = scan(&crate::reader::ScanOptions {
            reach: Reach::Window,
            reading: Some(reading.clone()),
            ..options
        })
        .unwrap();
        // The bar counts only the transcripts the window reads, and ends full.
        let bytes: u64 = window.snapshots.iter().map(|s| s.bytes).sum();
        let total = reading.total.load(std::sync::atomic::Ordering::Relaxed);
        let read = reading.read.load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!((total, read), (bytes, bytes));
        assert_eq!(window.requests, history.requests);
        assert_eq!(
            export(&window, &prices(), &Options::default()).unwrap(),
            export(&history, &prices(), &Options::default()).unwrap()
        );
        let mut read: Vec<_> = window
            .snapshots
            .iter()
            .map(|s| {
                let name = s.file.rsplit(['/', '\\']).next().unwrap();
                name.trim_end_matches(".jsonl").to_string()
            })
            .collect();
        read.sort();
        read
    }

    #[test]
    fn a_window_reads_transcripts_by_record_time_and_whatever_they_share_ids_with() {
        let w = Workspace::new();
        let project = w.claude.join("projects/project");
        let file = |name: &str, records: &[Value]| {
            write(&project.join(format!("{name}.jsonl")), records, "");
        };
        // A transcript's modification time can precede its records after a clock change
        // or a copy, so it decides nothing.
        file(
            "clock",
            &[reply("clock", "c1", "2026-11-01T00:01:00Z", "main", "high")],
        );
        let past = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        std::fs::File::options()
            .write(true)
            .open(project.join("clock.jsonl"))
            .unwrap()
            .set_modified(past)
            .unwrap();
        // A streamed reply's earliest copy, in a transcript otherwise before the window,
        // puts the whole request before it.
        file(
            "stream-old",
            &[reply(
                "stream-old",
                "s1",
                "2026-10-31T23:59:00Z",
                "main",
                "high",
            )],
        );
        file(
            "stream-new",
            &[
                reply("stream-new", "s1", "2026-11-01T00:01:00Z", "main", "high"),
                reply("stream-new", "s2", "2026-11-01T00:02:00Z", "main", "high"),
            ],
        );
        // A resumed session's earlier transcript names its branch and directory.
        let mut earlier = reply("resumed", "r0", "2026-10-31T00:00:00Z", "feature", "high");
        earlier["cwd"] = json!("/synthetic/earlier");
        file("resumed-old", &[earlier]);
        let mut later = reply("resumed", "r1", "2026-11-01T00:03:00Z", "main", "high");
        later.as_object_mut().unwrap().remove("gitBranch");
        later.as_object_mut().unwrap().remove("cwd");
        file("resumed-new", &[later]);
        // Neither in the window nor sharing an identifier with it.
        file(
            "unrelated",
            &[reply(
                "unrelated",
                "u1",
                "2026-10-31T00:00:00Z",
                "main",
                "high",
            )],
        );
        // A record without a time may be in the window, as the reader counts it, unless it
        // is one the reader never prices, such as a title.
        let mut untimed = reply("untimed", "t1", "2026-11-01T00:00:00Z", "main", "high");
        untimed.as_object_mut().unwrap().remove("timestamp");
        let title = json!({"type": "ai-title", "sessionId": "titled", "title": "SYNTHETIC"});
        file(
            "titled",
            &[
                reply("titled", "a1", "2026-10-31T00:00:00Z", "main", "high"),
                title,
            ],
        );
        let options = crate::reader::ScanOptions {
            since: Some(1_793_491_200_000),
            ..w.scan_options()
        };
        assert_eq!(
            window_agrees(options.clone()),
            [
                "clock",
                "resumed-new",
                "resumed-old",
                "stream-new",
                "stream-old"
            ]
        );
        let sessions = export(&scan(&options).unwrap(), &prices(), &Options::default()).unwrap();
        let resumed = sessions
            .iter()
            .find(|s| s.session.as_deref() == Some("resumed"))
            .unwrap();
        assert_eq!(resumed.cwd.as_deref(), Some("/synthetic/earlier"));
        assert_eq!(resumed.branches[0].name, "feature");
        assert_eq!(resumed.files.len(), 2);
        let stream = sessions
            .iter()
            .find(|s| s.session.as_deref() == Some("stream-new"))
            .unwrap();
        assert_eq!(stream.models[0].requests, 1);
        // The reader fails on a request without a time, wherever the window opens.
        file("untimed", &[untimed]);
        assert!(scan(&options).is_err());
        assert!(
            scan(&crate::reader::ScanOptions {
                reach: crate::reader::Reach::Window,
                ..options
            })
            .is_err()
        );
    }

    #[test]
    fn codex_review_threads_name_their_parent_and_effort() {
        let w = Workspace::new();
        let thread = |id: &str, source: Value, root: Option<&str>| {
            let mut meta = json!({"type": "session_meta", "timestamp": "2026-11-01T00:00:00Z",
                "payload": {"id": id, "cwd": "/synthetic/project", "source": source,
                    "model_provider": "openai", "git": {"branch": "quest/m0/a"}}});
            if let Some(root) = root {
                meta["payload"]["session_id"] = json!(root);
            }
            let context = json!({"type": "turn_context", "timestamp": "2026-11-01T00:00:01Z",
                "payload": {"turn_id": format!("turn-{id}"), "model": "gpt-6.1-sol",
                    "effort": "medium"}});
            let usage = json!({"type": "token_usage_record",
                "timestamp": "2026-11-01T00:00:02Z",
                "payload": {"response_id": format!("response-{id}"), "usage": {
                    "input_tokens": 1000, "cached_input_tokens": 200,
                    "cache_write_input_tokens": 0, "output_tokens": 100}}});
            write(
                &w.codex.join(format!("sessions/rollout-{id}.jsonl")),
                &[meta, context, usage],
                "",
            );
        };
        thread("root", json!("exec"), None);
        thread("review", json!({"subagent": "review"}), Some("root"));
        // The window opens after `session_meta`, the only record naming the branch.
        let mut options = w.scan_options();
        options.since = Some(1_793_491_200_500);
        let sessions = export(&scan(&options).unwrap(), &prices(), &Options::default()).unwrap();
        let found: Vec<_> = sessions
            .iter()
            .map(|s| (s.session.as_deref(), s.parent.as_deref(), s.review))
            .collect();
        assert_eq!(
            found,
            [
                (Some("review"), Some("root"), true),
                (Some("root"), None, false)
            ]
        );
        for s in &sessions {
            assert_eq!(s.harness, Harness::Codex);
            let at = "2026-11-01T00:00:00.000Z".to_string();
            let branch = BranchSpan {
                name: "quest/m0/a".into(),
                first: at.clone(),
                last: at,
            };
            assert_eq!(s.branches, [branch]);
            let m = &s.models[0];
            let found = (
                m.model.as_deref(),
                m.effort.as_deref(),
                m.input_tokens,
                m.cache_read_tokens,
                m.output_tokens,
            );
            assert_eq!(found, (Some("gpt-6.1-sol"), Some("medium"), 800, 200, 100));
            assert!(s.complete && s.cost_usd.to_f64() > 0.0);
        }
    }

    #[test]
    fn codex_requests_are_priced_on_the_model_their_record_names() {
        let w = Workspace::new();
        let meta = json!({"type": "session_meta", "timestamp": "2026-11-01T00:00:00Z",
            "payload": {"id": "switch", "source": "exec", "model_provider": "openai"}});
        let context = json!({"type": "turn_context", "timestamp": "2026-11-01T00:00:01Z",
            "payload": {"turn_id": "turn", "model": "gpt-6.2-sol"}});
        let usage = |n: u32, model: Option<&str>, input: i64| {
            let mut r = json!({"type": "token_usage_record",
                "timestamp": format!("2026-11-01T00:00:0{}Z", n + 1),
                "payload": {"response_id": format!("response-{n}"), "turn_id": "turn",
                    "usage": {"input_tokens": input, "cached_input_tokens": 0,
                    "cache_write_input_tokens": 0, "output_tokens": input / 10}}});
            if let Some(model) = model {
                r["payload"]["model"] = json!(model);
            }
            r
        };
        // A mid-turn switch to Astra, a compaction on the turn-start model, and a record
        // from before Codex named the model, which keeps the turn's.
        let records = [
            meta,
            context,
            usage(1, Some("gpt-6.2-sol"), 1000),
            usage(2, Some("gpt-6.2-astra"), 2000),
            usage(3, Some("gpt-6.2-sol"), 4000),
            usage(4, None, 8000),
        ];
        write(&w.codex.join("sessions/rollout-switch.jsonl"), &records, "");
        let catalog = crate::test_support::prices_with_gpt_6_2();
        let sessions = export(
            &scan(&w.scan_options()).unwrap(),
            &catalog,
            &Options::default(),
        )
        .unwrap();
        let [session] = &sessions[..] else {
            panic!("one session: {sessions:?}")
        };
        let mut found: Vec<_> = session
            .models
            .iter()
            .map(|m| {
                let cost = (m.cost_usd.to_f64() * 1e6).round();
                (
                    m.model.as_deref(),
                    m.requests,
                    m.input_tokens,
                    m.output_tokens,
                    cost,
                )
            })
            .collect();
        found.sort_by(|a, b| a.0.cmp(&b.0));
        // Sol is $2/$10 and Astra $8/$40 per million input/output tokens.
        assert_eq!(
            found,
            [
                (Some("gpt-6.2-astra"), 1, 2000, 200, 24_000.0),
                (Some("gpt-6.2-sol"), 3, 13_000, 1300, 39_000.0),
            ]
        );
        assert!(session.complete);
    }

    #[test]
    fn a_nested_codex_spawn_names_its_immediate_parent_not_the_root() {
        let w = Workspace::new();
        let thread = |id: &str, source: Value| {
            let meta = json!({"type": "session_meta", "timestamp": "2026-11-01T00:00:00Z",
                "payload": {"id": id, "session_id": "root", "source": source,
                    "model_provider": "openai"}});
            let usage = json!({"type": "token_usage_record",
                "timestamp": "2026-11-01T00:00:02Z",
                "payload": {"response_id": format!("response-{id}"), "turn_id": "turn",
                    "usage": {"input_tokens": 1000, "cached_input_tokens": 0,
                    "cache_write_input_tokens": 0, "output_tokens": 100}}});
            write(
                &w.codex.join(format!("sessions/rollout-{id}.jsonl")),
                &[meta, usage],
                "",
            );
        };
        let spawn = |parent: &str| json!({"subagent": {"thread_spawn": {"parent_thread_id": parent, "depth": 1}}});
        thread("root", json!("exec"));
        thread("mid", spawn("root"));
        thread("leaf", spawn("mid"));
        let scan = scan(&w.scan_options()).unwrap();
        let mut found: Vec<_> = export(&scan, &prices(), &Options::default())
            .unwrap()
            .into_iter()
            .map(|s| (s.session, s.parent))
            .collect();
        found.sort();
        let pair = |a: &str, b: Option<&str>| (Some(a.to_string()), b.map(String::from));
        assert_eq!(
            found,
            [
                pair("leaf", Some("mid")),
                pair("mid", Some("root")),
                pair("root", None)
            ]
        );
        // The report's Subagents attribution reads the same parent.
        let leaf = crate::safe::identity("leaf");
        let parent = scan.subagents.iter().find(|s| *s.session == *leaf).unwrap();
        assert_eq!(
            parent.parent.as_deref(),
            Some(crate::safe::identity("mid").as_str())
        );
    }

    #[test]
    fn a_codex_forks_copied_requests_stay_with_its_source_whichever_is_read_first() {
        let usage = |id: &str, time: &str| {
            json!({"type": "token_usage_record", "timestamp": time,
                "payload": {"response_id": id, "turn_id": "turn", "usage": {
                    "input_tokens": 1000, "cached_input_tokens": 0,
                    "cache_write_input_tokens": 0, "output_tokens": 100}}})
        };
        let context = json!({"type": "turn_context", "timestamp": "2026-11-01T00:00:00Z",
            "payload": {"turn_id": "turn", "model": "gpt-6.1-sol"}});
        let copied = usage("response-a", "2026-11-01T00:00:01Z");
        // A fork begins after its source, or records its lineage when the times tie. The
        // last case's fork came through a fork whose rollout is gone, while the source is
        // itself a recorded fork, so lineage depth alone would rank the fork first.
        for (forked_at, lineage, source_lineage, read) in [
            ("01:00", None, None, &["a-fork", "b-source"][..]),
            ("00:00", Some("source"), None, &["a-fork", "b-source"]),
            (
                "01:00",
                Some("gone"),
                Some("root"),
                &["a-fork", "b-source", "c-root"],
            ),
        ] {
            let w = Workspace::new();
            let meta = |id: &str, time: &str, source: Option<&str>| {
                json!({"type": "session_meta", "timestamp": format!("2026-11-01T{time}:00Z"),
                    "payload": {"id": id, "source": "exec", "model_provider": "openai",
                        "forked_from_id": source}})
            };
            // The fork's rollout sorts first, so the reader meets the copy before the original.
            write(
                &w.codex.join("sessions/a-fork.jsonl"),
                &[
                    meta("fork", forked_at, lineage),
                    context.clone(),
                    copied.clone(),
                    usage("response-b", "2026-11-01T01:00:01Z"),
                ],
                "",
            );
            write(
                &w.codex.join("sessions/b-source.jsonl"),
                &[
                    meta("source", "00:00", source_lineage),
                    context.clone(),
                    copied.clone(),
                ],
                "",
            );
            write(
                &w.codex.join("sessions/c-root.jsonl"),
                &[meta("root", "00:00", None)],
                "",
            );
            let sessions = export(
                &scan(&w.scan_options()).unwrap(),
                &prices(),
                &Options::default(),
            )
            .unwrap();
            assert_eq!(sessions[1].forked_from.as_deref(), lineage);
            // A window after the copy still reads the source sharing it, and the root its
            // lineage names, which rank the copy's owner.
            let window = crate::reader::ScanOptions {
                since: Some(1_793_494_801_000),
                ..w.scan_options()
            };
            assert_eq!(window_agrees(window), read, "{forked_at} {lineage:?}");
            let found: Vec<_> = sessions
                .iter()
                .map(|s| (s.session.as_deref(), s.models[0].requests, &*s.start))
                .collect();
            assert_eq!(
                found,
                [
                    (Some("source"), 1, "2026-11-01T00:00:01.000Z"),
                    (Some("fork"), 1, "2026-11-01T01:00:01.000Z"),
                ],
                "{forked_at} {lineage:?}"
            );
        }
    }

    #[test]
    fn a_claude_reply_takes_its_api_requests_effort_when_it_records_none() {
        let w = Workspace::new();
        let mut reply = reply("session", "r", "2026-11-01T00:00:01Z", "main", "unused");
        reply.as_object_mut().unwrap().remove("effort");
        reply["requestRef"] = json!("api-r");
        write(
            &w.claude.join("projects/project/session.jsonl"),
            &[
                json!({"type": "api-request", "id": "api-r", "sessionId": "session",
                    "timestamp": "2026-11-01T00:00:00Z",
                    "params": {"model": "claude-opus-5-5",
                        "output_config": {"effort": "max"}}}),
                reply,
            ],
            "",
        );
        let sessions = export(
            &scan(&w.scan_options()).unwrap(),
            &prices(),
            &Options::default(),
        )
        .unwrap();
        assert_eq!(sessions[0].models[0].effort.as_deref(), Some("max"));
    }

    #[test]
    fn a_request_counts_once_in_each_model_row_its_parts_reach() {
        let w = Workspace::new();
        let mut reply = reply("session", "r", "2026-11-01T00:00:01Z", "main", "high");
        let usage = reply["message"]["usage"].clone();
        let iteration = |kind: &str, model: Option<&str>| {
            let mut i = usage.clone();
            i["type"] = json!(kind);
            if let Some(model) = model {
                i["model"] = json!(model);
            }
            i
        };
        reply["message"]["usage"]["iterations"] = json!([
            iteration("message", None),
            iteration("message", None),
            iteration("advisor_message", Some("claude-haiku-5-5")),
        ]);
        write(
            &w.claude.join("projects/project/session.jsonl"),
            &[reply],
            "",
        );
        let sessions = export(
            &scan(&w.scan_options()).unwrap(),
            &prices(),
            &Options::default(),
        )
        .unwrap();
        let rows: Vec<_> = sessions[0]
            .models
            .iter()
            .map(|m| (m.model.as_deref(), m.requests, m.output_tokens))
            .collect();
        assert_eq!(
            rows,
            [
                (Some("claude-opus-5-5"), 1, 100),
                (Some("claude-haiku-5-5"), 1, 50)
            ]
        );
    }

    /// A row keeps the known cost of every request it reaches and says once why any of them,
    /// through another model's part or a server fee, is unpriced.
    #[test]
    fn a_row_names_each_reason_a_request_it_reaches_is_unpriced() {
        let w = Workspace::new();
        let at = |second: u32| format!("2026-11-01T00:00:{second:02}Z");
        let advised = |id: &str, second: u32| {
            let mut r = reply("session", id, &at(second), "main", "high");
            let usage = r["message"]["usage"].clone();
            let mut advisor = usage.clone();
            advisor["type"] = json!("advisor_message");
            advisor["model"] = json!("claude-unpriced");
            let mut message = usage;
            message["type"] = json!("message");
            r["message"]["usage"]["iterations"] = json!([message, advisor]);
            r
        };
        let mut fee = reply("session", "fee", &at(4), "main", "high");
        fee["message"]["usage"]["server_tool_use"] = json!({"code_execution_requests": 1});
        let records = [
            reply("session", "plain", &at(1), "main", "high"),
            advised("advised-a", 2),
            advised("advised-b", 3),
            fee,
        ];
        write(
            &w.claude.join("projects/project/session.jsonl"),
            &records,
            "",
        );
        let sessions = export(
            &scan(&w.scan_options()).unwrap(),
            &prices(),
            &Options::default(),
        )
        .unwrap();
        let rows: Vec<_> = sessions[0]
            .models
            .iter()
            .map(|m| {
                (
                    m.model.as_deref().unwrap(),
                    m.requests,
                    (m.cost_usd.to_f64() * 1e4).round() / 1e4,
                    m.complete,
                    m.unpriced_reasons.clone(),
                )
            })
            .collect();
        let part = "exact model/provider has no public catalog price".to_string();
        let server = "server-tool charge requires execution time, free allowance, tool version, or provider rate".to_string();
        assert_eq!(
            rows,
            [
                (
                    "claude-opus-5-5",
                    4,
                    0.0164,
                    false,
                    vec![part.clone(), server]
                ),
                ("claude-unpriced", 2, 0.0, false, vec![part]),
            ]
        );
        // The export names the reasons in camelCase.
        let json = serde_json::to_value(&sessions[0].models[1]).unwrap();
        assert_eq!(json["unpricedReasons"].as_array().unwrap().len(), 1);
    }

    /// A reply from a gateway that records no service tier anywhere still bills its executor and
    /// its advisor, at each model's standard rates on Anthropic's API.
    #[test]
    fn an_advisor_is_priced_when_the_reply_records_no_service_tier() {
        let w = Workspace::new();
        let mut reply = reply("session", "r", "2026-11-01T00:00:01Z", "main", "high");
        let usage = reply["message"]["usage"].clone();
        let iteration = |kind: &str, model: Option<&str>| {
            let mut i = usage.clone();
            i["type"] = json!(kind);
            if let Some(model) = model {
                i["model"] = json!(model);
            }
            i
        };
        reply["message"]["usage"]["iterations"] = json!([
            iteration("message", None),
            iteration("advisor_message", Some("claude-haiku-5-5")),
        ]);
        for iteration in reply["message"]["usage"]["iterations"]
            .as_array_mut()
            .unwrap()
        {
            iteration.as_object_mut().unwrap().remove("service_tier");
        }
        reply["message"]["usage"]
            .as_object_mut()
            .unwrap()
            .remove("service_tier");
        write(
            &w.claude.join("projects/project/session.jsonl"),
            &[reply],
            "",
        );
        let sessions = export(
            &scan(&w.scan_options()).unwrap(),
            &prices(),
            &Options::default(),
        )
        .unwrap();
        let advisor = sessions[0]
            .models
            .iter()
            .find(|m| m.model.as_deref() == Some("claude-haiku-5-5"))
            .unwrap();
        assert!(advisor.cost_usd > Usd::default(), "{advisor:?}");
        // So does its executor, at the executor model's standard rates.
        let executor = sessions[0]
            .models
            .iter()
            .find(|m| m.model.as_deref() != Some("claude-haiku-5-5"))
            .unwrap();
        assert!(executor.cost_usd > Usd::default(), "{executor:?}");
    }

    #[test]
    fn repositories_come_from_the_record_or_else_the_checkout_now_at_cwd() {
        let w = Workspace::new();
        let checkout = w.home.join("checkout");
        std::fs::create_dir_all(checkout.join(".git")).unwrap();
        std::fs::create_dir_all(checkout.join("sub")).unwrap();
        std::fs::write(
            checkout.join(".git/config"),
            "[remote \"origin\"]\n\turl = https://user:token@host/o/r.git\n",
        )
        .unwrap();
        let cwd = |path: &Path| json!(path.to_str().unwrap());
        let mut a = reply("claude-a", "a", "2026-11-01T00:00:01Z", "main", "high");
        a["cwd"] = cwd(&checkout.join("sub"));
        let mut b = reply("claude-b", "b", "2026-11-01T00:00:02Z", "main", "high");
        b["cwd"] = cwd(&w.home);
        write(&w.claude.join("projects/project/a.jsonl"), &[a], "");
        write(&w.claude.join("projects/project/b.jsonl"), &[b], "");
        // Codex's record wins over the checkout at its directory.
        let meta = json!({"type": "session_meta", "timestamp": "2026-11-01T00:00:00Z",
            "payload": {"id": "codex", "cwd": checkout, "source": "exec",
                "model_provider": "openai", "git": {"branch": "main",
                    "repository_url": "git@recorded:o/r.git"}}});
        let usage = json!({"type": "token_usage_record", "timestamp": "2026-11-01T00:00:03Z",
            "payload": {"response_id": "response", "turn_id": "turn", "usage": {
                "input_tokens": 1000, "cached_input_tokens": 0,
                "cache_write_input_tokens": 0, "output_tokens": 100}}});
        write(&w.codex.join("sessions/rollout.jsonl"), &[meta, usage], "");
        let scan = scan(&w.scan_options()).unwrap();
        let catalog = prices();
        let sessions = export(&scan, &catalog, &Options::default()).unwrap();
        let found: Vec<_> = sessions
            .iter()
            .map(|s| {
                (
                    s.session.as_deref(),
                    s.host.as_deref(),
                    s.repositories.clone(),
                    s.repositories_source,
                )
            })
            .collect();
        let urls = |url: &str| Some(vec![url.to_string()]);
        assert_eq!(
            found,
            [
                (
                    Some("claude-a"),
                    None,
                    urls("https://host/o/r.git"),
                    Some(Source::Checkout)
                ),
                (Some("claude-b"), None, None, None),
                (
                    Some("codex"),
                    None,
                    urls("recorded:o/r.git"),
                    Some(Source::Recorded)
                ),
            ]
        );
        let checkout = crate::repository::Checkout::select(checkout.to_str().unwrap())
            .unwrap()
            .unwrap();
        let options = Options {
            filter: Filter::Local(&checkout),
            ..Options::default()
        };
        let filtered = export(&scan, &catalog, &options).unwrap();
        assert_eq!(
            filtered.iter().collect::<Vec<_>>(),
            [&sessions[0], &sessions[2]]
        );
    }

    /// Export `ids` of `harnesses` from a scan reading only what they depend on, require what
    /// an unselected scan of every transcript exports for them, and return the rows and the
    /// names of the transcripts read.
    fn targeted(
        options: &crate::reader::ScanOptions,
        ids: &[&str],
        harnesses: Harnesses,
        descendants: Option<&[&str]>,
    ) -> (Vec<Session>, Vec<String>) {
        use crate::reader::{Reach, ScanOptions};
        let ids: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
        let mut options = options.clone();
        options.discovery.harnesses = harnesses;
        let every = scan(&ScanOptions {
            reach: Reach::History,
            ..options.clone()
        })
        .unwrap();
        let unselected = Options {
            harnesses,
            ..Options::default()
        };
        let mut expected = export(&every, &prices(), &unselected).unwrap();
        expected.retain(|row| {
            row.session.as_ref().is_some_and(|id| {
                ids.contains(id) || descendants.is_some_and(|extra| extra.contains(&id.as_str()))
            })
        });
        options.descendants = descendants.is_some();
        let selected = Options {
            sessions: Some(&ids),
            descendants: options.descendants,
            ..unselected
        };
        // The export alone drops every session not asked for, however it was read.
        assert_eq!(export(&every, &prices(), &selected).unwrap(), expected);
        let read = scan(&ScanOptions {
            reach: Reach::Window,
            sessions: Some(ids.clone()),
            ..options
        })
        .unwrap();
        let rows = export(&read, &prices(), &selected).unwrap();
        assert_eq!(rows, expected, "{ids:?}");
        let mut names: Vec<String> = read
            .snapshots
            .iter()
            .map(|s| {
                let mut parts = s.file.rsplit(['/', '\\']);
                let name = parts.next().unwrap().trim_end_matches(".jsonl");
                // An Antigravity transcript is named by its conversation's directory.
                match name {
                    "transcript" => crate::antigravity::conversation(&s.file).unwrap().into(),
                    name => name.to_string(),
                }
            })
            .collect();
        names.sort();
        (rows, names)
    }

    #[test]
    fn a_session_selection_reads_only_what_its_sessions_depend_on_and_exports_them_alone() {
        let w = Workspace::new();
        let project = w.claude.join("projects/project");
        let claude = |name: &str, records: &[Value]| {
            write(&project.join(format!("{name}.jsonl")), records, "");
        };
        claude(
            "parent",
            &[
                reply("parent", "p0", "2026-10-20T00:00:00Z", "main", "high"),
                reply("parent", "p1", "2026-11-01T00:01:00Z", "main", "high"),
            ],
        );
        // A subagent whose records name no agentId takes its ID from its file name.
        let mut sub = reply("parent", "s1", "2026-11-01T00:02:00Z", "quest/a", "high");
        sub["isSidechain"] = json!(true);
        claude("parent/subagents/agent-sub", &[sub]);
        // Sessions in the same directory, inside the window, sharing nothing with the rest.
        claude(
            "sibling",
            &[reply(
                "sibling",
                "b1",
                "2026-11-01T00:03:00Z",
                "main",
                "high",
            )],
        );
        claude(
            "dup",
            &[reply("dup", "d1", "2026-11-01T00:04:00Z", "main", "high")],
        );
        let codex = |name: &str, records: &[Value]| {
            write(&w.codex.join(format!("sessions/{name}.jsonl")), records, "");
        };
        let meta = |id: &str, time: &str, source: Option<&str>| {
            json!({"type": "session_meta", "timestamp": time,
                "payload": {"id": id, "source": "exec", "model_provider": "openai",
                    "forked_from_id": source}})
        };
        let turn = |turn: &str, response: &str, time: &str| {
            [
                json!({"type": "turn_context", "timestamp": time,
                    "payload": {"turn_id": turn, "model": "gpt-6.1-sol"}}),
                json!({"type": "token_usage_record", "timestamp": time,
                    "payload": {"response_id": response, "turn_id": turn, "usage": {
                        "input_tokens": 1000, "cached_input_tokens": 0,
                        "cache_write_input_tokens": 0, "output_tokens": 100}}}),
            ]
        };
        let copied = turn("turn-a", "response-a", "2026-11-01T00:05:00Z");
        codex(
            "source",
            &[&[meta("source", "2026-11-01T00:05:00Z", None)][..], &copied].concat(),
        );
        // A fork copies its source's request, which stays the source's.
        codex(
            "fork",
            &[
                &[meta("fork", "2026-11-01T01:00:00Z", Some("source"))][..],
                &copied,
                &turn("turn-b", "response-b", "2026-11-01T01:00:01Z"),
            ]
            .concat(),
        );
        for (id, parent) in [
            ("spawn", "source"),
            ("nested", "spawn"),
            ("review", "nested"),
        ] {
            let time = "2026-11-01T00:07:00Z";
            let mut record = meta(id, time, None);
            if id == "review" {
                record["payload"]["session_id"] = json!(parent);
                record["payload"]["source"] = json!({"subagent":"review"});
            } else {
                record["payload"]["source"] =
                    json!({"subagent":{"thread_spawn":{"parent_thread_id":parent,"depth":1}}});
            }
            codex(
                id,
                &[
                    &[record][..],
                    &turn(&format!("turn-{id}"), &format!("response-{id}"), time),
                ]
                .concat(),
            );
        }
        // A Codex thread whose ID a Claude session also has.
        codex(
            "dup-codex",
            &[
                &[meta("dup", "2026-11-01T00:06:00Z", None)][..],
                &turn("turn-d", "response-d", "2026-11-01T00:06:00Z"),
            ]
            .concat(),
        );
        crate::test_support::antigravity_root(
            &w.home.join(".gemini").join(crate::antigravity::CLI),
        );
        let claude_only: Harnesses = [Harness::Claude].into_iter().collect();
        let codex_only: Harnesses = [Harness::Codex].into_iter().collect();
        for since in [None, Some(1_793_491_200_000)] {
            let options = crate::reader::ScanOptions {
                since,
                ..w.scan_options()
            };
            let pick = |ids: &[&str], harnesses| {
                let (rows, read) = targeted(&options, ids, harnesses, None);
                let rows: Vec<_> = rows
                    .into_iter()
                    .map(|r| (r.harness, r.session.unwrap(), r.parent))
                    .collect();
                (rows, read)
            };
            let row = |harness, id: &str, parent: Option<&str>| {
                (harness, id.to_string(), parent.map(str::to_string))
            };
            // The parent's transcript, which the subagent's records name, is read for its
            // attribution, but only the subagent is exported.
            assert_eq!(
                pick(&["sub"], Harnesses::ALL),
                (
                    vec![row(Harness::Claude, "sub", Some("parent"))],
                    vec!["agent-sub".into(), "parent".into()]
                ),
                "{since:?}"
            );
            assert_eq!(
                pick(&["parent"], Harnesses::ALL),
                (
                    vec![row(Harness::Claude, "parent", None)],
                    vec!["agent-sub".into(), "parent".into()]
                ),
                "{since:?}"
            );
            let (rows, read) = pick(&["fork", "sibling"], Harnesses::ALL);
            assert_eq!(
                rows,
                [
                    row(Harness::Claude, "sibling", None),
                    row(Harness::Codex, "fork", None),
                ],
                "{since:?}"
            );
            assert_eq!(
                read,
                ["fork", "nested", "review", "sibling", "source", "spawn"],
                "{since:?}"
            );
            let (tree, read) = targeted(
                &options,
                &["source"],
                codex_only,
                Some(&["spawn", "nested", "review"]),
            );
            assert_eq!(read, ["fork", "nested", "review", "source", "spawn"]);
            assert_eq!(tree.len(), 4);
            assert_eq!(tree[0].models[0].requests, 1);
            assert!(tree.iter().any(|r| r.review));
            targeted(&options, &["dup"], Harnesses::ALL, Some(&[]));
            // An ID two harnesses share reads both, as an unselected scan does, and a
            // selected harness reads and exports its own alone.
            assert_eq!(pick(&["dup"], Harnesses::ALL).1, ["dup", "dup-codex"]);
            assert_eq!(
                pick(&["dup"], claude_only),
                (vec![row(Harness::Claude, "dup", None)], vec!["dup".into()]),
                "{since:?}"
            );
            assert_eq!(
                pick(&["dup"], codex_only),
                (
                    vec![row(Harness::Codex, "dup", None)],
                    vec!["dup-codex".into()]
                ),
                "{since:?}"
            );
            // An Antigravity subagent's conversation is read alone; its requests are before
            // the window.
            let antigravity = match since {
                None => vec![row(Harness::Antigravity, "sub-id", Some("main-id"))],
                Some(_) => vec![],
            };
            assert_eq!(
                pick(&["sub-id"], Harnesses::ALL),
                (antigravity, vec!["sub-id".into()]),
                "{since:?}"
            );
            // An ID no session has reads and prints nothing.
            assert_eq!(
                pick(&["missing"], Harnesses::ALL),
                (vec![], vec![]),
                "{since:?}"
            );
        }
    }

    #[test]
    fn descendants_follow_database_parents_and_stop_at_cycles() {
        let w = Workspace::new();
        let agy = w.home.join(".gemini").join(crate::antigravity::CLI);
        crate::test_support::antigravity_root(&agy);
        let logs = |id: &str| agy.join("brain").join(id).join(".system_generated/logs");
        for id in ["leaf", "other"] {
            std::fs::create_dir_all(logs(id)).unwrap();
            std::fs::copy(
                logs("sub-id").join("transcript.jsonl"),
                logs(id).join("transcript.jsonl"),
            )
            .unwrap();
        }
        rusqlite::Connection::open(agy.join("conversation_summaries.db")).unwrap().execute_batch(
            "INSERT INTO conversation_summaries VALUES ('leaf','','[]','','sub-id');
             UPDATE conversation_summaries SET parent_conversation_id='leaf' WHERE conversation_id='main-id';"
        ).unwrap();
        let db = crate::test_support::opencode_database(&w.home);
        rusqlite::Connection::open(db).unwrap().execute_batch(
            "INSERT INTO session_v2 SELECT 'ses_leaf','ses_sub',directory,version,time_created FROM session_v2 WHERE id='ses_sub';
             INSERT INTO session_message SELECT 'msg_leaf','ses_leaf',type,seq,time_created,data FROM session_message WHERE id='msg_4';"
        ).unwrap();
        let (tree, read) = targeted(
            &w.scan_options(),
            &["main-id", "ses_main"],
            Harnesses::ALL,
            Some(&["sub-id", "leaf", "ses_sub", "ses_leaf"]),
        );
        assert_eq!(tree.len(), 6);
        assert!(!read.iter().any(|name| name == "other"));
        // A retained summary still joins the leaf after the middle transcript disappears.
        std::fs::remove_file(logs("sub-id").join("transcript.jsonl")).unwrap();
        // The requested root also survives only in the database.
        rusqlite::Connection::open(agy.join("conversation_summaries.db")).unwrap().execute_batch(
            "INSERT INTO conversation_summaries VALUES ('root','','[]','','');
             UPDATE conversation_summaries SET parent_conversation_id='root' WHERE conversation_id='main-id';"
        ).unwrap();
        let mut options = w.scan_options();
        options.reach = crate::reader::Reach::Window;
        options.sessions = Some(vec!["root".into()]);
        options.descendants = true;
        let tree = export(
            &scan(&options).unwrap(),
            &prices(),
            &Options {
                sessions: options.sessions.as_deref(),
                descendants: true,
                ..Options::default()
            },
        )
        .unwrap();
        assert_eq!(tree.len(), 2);
        assert_eq!(tree[1].session.as_deref(), Some("leaf"));
        assert_eq!(tree[1].parent.as_deref(), Some("sub-id"));
    }
}
