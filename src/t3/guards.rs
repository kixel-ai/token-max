//! T3's idle-timer guards for past gaps, rebuilt from its retained event log.
//!
//! Each V2 event holds a whole snapshot of one entity, so an entity's state at a time is its
//! latest event by then. T3 prunes events older than about a day; after the boundary every
//! event survives, so a state there is known once the entity has a retained event by then,
//! or has none at all, when its projection row still holds. An entity created after the
//! boundary did not exist before its first event.
//!
//! The guards mirror `super::SOURCE` where a named migration predates a server-clocked
//! completion. Otherwise each predicate must agree across all possible revisions.

pub(super) mod service;
use service::{Markers, Revision, Roster};

use std::sync::Arc;

use rusqlite::Transaction;
use rusqlite::types::ValueRef;

use super::{Unavailable, VALUE_BOUND, instant, integer_column, text_column};
use crate::collections::{HashMap, HashSet};
use crate::model::{Millis, T3Guard, T3Guards, T3IdleMode, T3Interruption, T3Return, T3Schedule};

/// T3 keeps at least this much of its event log (`RETAINED_EVENT_HISTORY`).
const RETAINED: Millis = 24 * 60 * 60_000;

const PRUNED: &str = "T3 pruned the event holding a lifecycle guard's state during this gap";
const OVERSIZED: &str = "a T3 event holding a lifecycle guard exceeds the 1 MiB read bound";
const UNSUPPORTED: &str =
    "T3 recorded an event this adapter does not support before or during this gap";
const STALE_USAGE: &str =
    "T3 had not yet recorded this run's last usage, so its timer would have used an earlier one";
const REORDERED: &str =
    "T3 dated an event before an earlier one, so their order around this gap's guards is unknown";

pub(crate) const DRIFTED: &str =
    "T3 revisions disagree and no migration proves which idle rule applied to this gap";
const MISSING: &str = "T3 is missing a record required to reconstruct this idle gap";
const COLLISION: &str = "T3 background items may share a task id with a tool";

/// Event types whose payload is a whole thread.
const THREAD: [&str; 25] = [
    "thread.created",
    "thread.archived",
    "thread.unarchived",
    "thread.deleted",
    "thread.settled",
    "thread.unsettled",
    "thread.snoozed",
    "thread.unsnoozed",
    "thread.pinned",
    "thread.auto-settle-set",
    "thread.unpinned",
    "thread.pin-reordered",
    "thread.active-reordered",
    "thread.tags-updated",
    "thread.visited",
    "thread.marked-unread",
    "thread.metadata-updated",
    "thread.pull-request-synced",
    "thread.issue-synced",
    "thread.tool-overrides-updated",
    "thread.runtime-mode-updated",
    "thread.interaction-mode-updated",
    "thread.model-selection-updated",
    "thread.provider-switched",
    "thread.guest-share-updated",
];
/// Event types whose payload is a whole guard entity other than the thread.
const ENTITIES: [(&str, Kind); 9] = [
    ("run.created", Kind::Run),
    ("run.updated", Kind::Run),
    ("run.background-work-cancelled", Kind::Cancellation),
    ("provider-thread.updated", Kind::ProviderThread),
    ("provider-turn.updated", Kind::Turn),
    ("runtime-request.updated", Kind::Request),
    ("context-transfer.created", Kind::Transfer),
    ("context-transfer.updated", Kind::Transfer),
    ("turn-item.updated", Kind::Item),
];
/// The other supported event types, none of which changes a field the guards read from events.
const IGNORED: [&str; 16] = [
    "thread.visit-recorded",
    "run.output-submitted",
    "thread.pull-request-link-updated",
    "run-attempt.created",
    "run-attempt.updated",
    "node.updated",
    "subagent.updated",
    "provider-session.attached",
    "provider-session.updated",
    "provider-session.detached",
    "message.updated",
    "plan.updated",
    "checkpoint-scope.created",
    "checkpoint.captured",
    "checkpoint.rollback-requested",
    "context-handoff.updated",
];
/// Turn items that hold background work.
const BACKGROUND: [&str; 3] = ["command_execution", "dynamic_tool", "subagent"];

/// The snapshot keys the guards read.
const KEYS: &str = "('id','status','type','ordinal','createdAt','requestedAt','startedAt',
 'completedAt','providerThreadId','providerInstanceId','driver','runId','targetThreadId',
 'appThreadId','deletedAt','archivedAt','settledAt','settledOverride','snoozedUntil','lineage',
 'activeProviderThreadId','tokenUsage','input','firstRunOrdinal','nativeThreadRef',
 'providerSessionId','pendingBackgroundTasks','runAttemptId','modelSelection',
 'restartCancelledBackgroundWork','origin','freshContext','restartContinuationOfRunId',
 'checkpointId','delegatedCompletion')";
/// Each key's value as an identifier, status, time, count or flag; nested values are reduced
/// in SQLite, so no text, tool input or task description leaves it.
///
/// `lineage` is 0 for an unlisted thread, 1 for a listed one, and 2 for a workflow step, which
/// only newer revisions leave out. `pendingBackgroundTasks` is 2 when a task holds the timer in
/// every revision, else 1 when one holds it in some. `restartCancelledBackgroundWork` is
/// whether the agent awaited any of it.
const VALUE: &str = "CASE j.key
 WHEN 'origin' THEN j.atom='app_owned'
 WHEN 'checkpointId' THEN j.type='text' AND length(j.atom)>0
 WHEN 'delegatedCompletion' THEN CASE WHEN j.type='object' THEN
   json_extract(j.value,'$.disposition')='open' AND json_type(j.value,'$.delivery')='object' END
 WHEN 'lineage' THEN CASE WHEN j.type='object' THEN
   CASE WHEN COALESCE(json_extract(j.value,'$.relationshipToParent'),'')='subagent'
     OR COALESCE(json_type(j.value,'$.sideChat'),'')='true' THEN 0
   WHEN COALESCE(json_type(j.value,'$.workflowStep'),'')='true' THEN 2 ELSE 1 END ELSE 0 END
 WHEN 'tokenUsage' THEN CASE WHEN j.type='object' THEN json_extract(j.value,'$.updatedAt') END
 WHEN 'input' THEN CASE WHEN j.type='object' THEN
   COALESCE(json_type(j.value,'$.persistent'),'')='true' ELSE 0 END
 WHEN 'pendingBackgroundTasks' THEN CASE WHEN j.type='array' THEN
   (SELECT max(CASE WHEN json_extract(k.value,'$.kind')='background_task'
      OR json_extract(k.value,'$.kind')='command'
        AND json_extract(k.value,'$.taskId') GLOB 'claude-session-cron:*' THEN 2 ELSE 1 END)
    FROM json_each(j.value) k
    WHERE CASE WHEN k.type='object' THEN length(json_extract(k.value,'$.taskId'))>0 END) END
 WHEN 'modelSelection' THEN CASE WHEN j.type='object' THEN json_extract(j.value,'$.model') END
 WHEN 'restartCancelledBackgroundWork' THEN CASE WHEN j.type='array' THEN
   EXISTS (SELECT 1 FROM json_each(j.value) k WHERE CASE WHEN k.type='object' THEN
     COALESCE(json_type(k.value,'$.awaited'),'')='true'
     OR COALESCE(json_extract(k.value,'$.kind'),'') NOT IN ('shell','monitor') ELSE 1 END) END
 WHEN 'nativeThreadRef' THEN j.type='null'
 ELSE j.atom END";

/// One thread's retained events after the boundary, one row per snapshot key. Payloads past
/// the value bound stay unread, and only guard entities' payloads are parsed. `likely` is
/// there for the same reason as in `SELECTIONS`.
pub(super) fn events_query() -> String {
    let parsed = THREAD
        .iter()
        .chain(ENTITIES.iter().map(|(t, _)| t))
        .map(|t| format!("'{t}'"))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "SELECT e.sequence, e.occurred_at, e.event_type,
 e.event_type IN ({parsed}) AND octet_length(e.payload_json)<=?3, j.key, {VALUE}
 FROM orchestration_events e
 LEFT JOIN json_each(CASE WHEN e.event_type IN ({parsed}) AND octet_length(e.payload_json)<=?3
   THEN e.payload_json END) j ON j.key IN {KEYS}
 WHERE likely(e.application_event_version=2) AND e.aggregate_kind='thread' AND e.stream_id=?1
   AND e.sequence>?2
 ORDER BY e.sequence"
    )
}

/// One thread's projection rows that can stand in for an entity with no retained event:
/// the thread, its runs, provider threads and turns, and whatever is still pending.
pub(super) fn projection_query() -> String {
    let sources = [
        (
            Kind::Thread,
            "orchestration_v2_projection_threads",
            "thread_id",
            "p.thread_id=?1",
        ),
        (
            Kind::Run,
            "orchestration_v2_projection_runs",
            "run_id",
            "p.thread_id=?1",
        ),
        (
            Kind::ProviderThread,
            "orchestration_v2_projection_provider_threads",
            "provider_thread_id",
            "p.thread_id=?1",
        ),
        (
            Kind::Turn,
            "orchestration_v2_projection_provider_turns",
            "provider_turn_id",
            "p.thread_id=?1",
        ),
        (
            Kind::Request,
            "orchestration_v2_projection_runtime_requests",
            "runtime_request_id",
            "p.thread_id=?1 AND p.status='pending'",
        ),
        (
            Kind::Transfer,
            "orchestration_v2_projection_context_transfers",
            "context_transfer_id",
            "p.target_thread_id=?1 AND p.status='pending' AND p.type='merge_back'",
        ),
        (
            Kind::Item,
            "orchestration_v2_projection_turn_items",
            "turn_item_id",
            "p.thread_id=?1 AND p.type IN ('command_execution','dynamic_tool','subagent')
   AND p.status IN ('pending','running','waiting')",
        ),
    ];
    let parts: Vec<String> = sources
        .iter()
        .map(|(kind, table, id, filter)| {
            format!(
                "SELECT {kind}, p.{id}, octet_length(p.payload_json)<=?2, j.key, {VALUE}
 FROM {table} p
 LEFT JOIN json_each(CASE WHEN octet_length(p.payload_json)<=?2 THEN p.payload_json END) j
   ON j.key IN {KEYS}
 WHERE {filter}",
                kind = *kind as u8
            )
        })
        .collect();
    format!("{} ORDER BY 1, 2", parts.join("\n UNION ALL "))
}

/// Where T3's event log becomes complete.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Boundary {
    /// T3 keeps every event after this sequence.
    sequence: i64,
    /// Every event from this time on is kept; None when T3 never pruned.
    pub(super) since: Option<Millis>,
}

pub(super) const BOUNDARY: &str =
    "SELECT last_sequence, updated_at FROM orchestration_v2_projection_metadata
 WHERE projection_name='event-log-pruned-through'";

/// T3's prune boundary. A pass prunes through the mark an earlier pass left at least
/// `RETAINED` before, and writes this row with its own time, so every pruned event occurred
/// before `updated_at - RETAINED`.
pub(super) fn boundary(tx: &Transaction<'_>) -> Result<Boundary, Unavailable> {
    let row = tx.query_row(BOUNDARY, [], |r| {
        Ok((integer_column(r, 0), instant(text_column(r, 1))))
    });
    match row {
        Ok((Some(sequence), Some(at))) => Ok(Boundary {
            sequence,
            since: Some(at - RETAINED),
        }),
        Ok(_) => Err(Unavailable::Schema(
            "malformed event-log-pruned-through metadata".into(),
        )),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(Boundary::default()),
        Err(e) => Err(e.into()),
    }
}

/// One thread's recorded idle-compaction runs, the same `/compact` runs the turn query marks
/// with an idle mode, and their attempts. Neither join reads an oversized message.
pub(super) const IDLE_RUNS: &str = concat!(
    "SELECT r.run_id, a.attempt_id, ",
    idle_mode!(),
    "
 FROM orchestration_v2_projection_runs r
 JOIN orchestration_v2_projection_messages msg
   ON msg.message_id=CASE WHEN octet_length(r.payload_json)<=?2
     THEN json_extract(r.payload_json,'$.userMessageId') END
   AND msg.thread_id=r.thread_id
 LEFT JOIN orchestration_v2_projection_run_attempts a
   ON a.thread_id=r.thread_id AND a.run_id=r.run_id
 WHERE r.thread_id=?1 AND octet_length(msg.payload_json)<=?2
   AND ",
    idle_mode!(),
    " IN ('beforeCacheExpires','onReturn')"
);

/// A joined provider turn whose run may arm T3's idle timer.
pub(super) struct Candidate<'a> {
    pub(super) thread: &'a str,
    pub(super) run: &'a str,
    /// When T3 last recorded the turn's usage, which must stay its provider thread's latest.
    pub(super) usage_at: Option<Millis>,
    /// Whether the run's user message exists and is not `/compact`.
    pub(super) compactable: Option<bool>,
    pub(super) scheduled_task: Option<&'a str>,
}

/// Statements shared by all threads in this snapshot.
pub(super) struct Reader<'a> {
    events: rusqlite::Statement<'a>,
    projection: rusqlite::Statement<'a>,
    idle: rusqlite::Statement<'a>,
    tasks: Option<rusqlite::Statement<'a>>,
    markers: Markers,
    boundary: Boundary,
    bound: Millis,
}

impl<'a> Reader<'a> {
    pub(super) fn new(
        tx: &'a Transaction<'_>,
        boundary: Boundary,
        bound: Millis,
    ) -> Result<Self, Unavailable> {
        Ok(Self {
            events: tx.prepare(&events_query())?,
            projection: tx.prepare(&projection_query())?,
            idle: tx.prepare(IDLE_RUNS)?,
            tasks: service::tasks(tx)?,
            markers: Markers::read(tx)?,
            boundary,
            bound,
        })
    }

    /// Rebuild the guards after each candidate turn's run, keyed by provider turn.
    pub(super) fn rebuild(
        &mut self,
        candidates: &HashMap<&str, Candidate<'_>>,
    ) -> Result<HashMap<String, Arc<T3Guards>>, Unavailable> {
        let boundary = self.boundary;
        let bound = self.bound;
        let mut threads: HashMap<&str, Vec<(&str, &Candidate<'_>)>> = HashMap::default();
        for (turn, c) in candidates {
            threads.entry(c.thread).or_default().push((turn, c));
        }
        let mut out = HashMap::default();
        for (thread, list) in threads {
            let mut log = Log::new(thread, boundary, &self.markers);
            for task in list.iter().filter_map(|(_, c)| c.scheduled_task) {
                if !log.rosters.contains_key(task) {
                    log.rosters
                        .insert(task, Roster::read(self.tasks.as_mut(), task, thread)?);
                }
            }
            let mut rows =
                self.events
                    .query(rusqlite::params![thread, boundary.sequence, VALUE_BOUND])?;
            let mut read: Vec<Event> = Vec::new();
            let mut last = None;
            while let Some(row) = rows.next()? {
                let sequence: i64 = row.get(0)?;
                if last != Some(sequence) {
                    last = Some(sequence);
                    let event_type = text_column(row, 2).unwrap_or_default();
                    read.push(Event {
                        at: text_column(row, 1)
                            .and_then(|s| s.parse::<jiff::Timestamp>().ok())
                            .map(|t| t.as_millisecond()),
                        updated: event_type == "run.updated",
                        idle: None,
                        kind: classify(&event_type),
                        snapshot: (integer_column(row, 3) == Some(1)).then(Snapshot::default),
                    });
                }
                if let (Some(snapshot), Some(key)) = (
                    read.last_mut().and_then(|e| e.snapshot.as_mut()),
                    text_column(row, 4),
                ) {
                    snapshot.set(&key, row.get_ref(5)?);
                }
            }
            let mut rows = self
                .projection
                .query(rusqlite::params![thread, VALUE_BOUND])?;
            let mut current: Vec<(Kind, String, Option<Snapshot>)> = Vec::new();
            while let Some(row) = rows.next()? {
                let (Some(kind), Some(id)) = (
                    integer_column(row, 0).and_then(Kind::from_code),
                    text_column(row, 1),
                ) else {
                    continue;
                };
                if current
                    .last()
                    .is_none_or(|(k, i, _)| (*k, i.as_str()) != (kind, &id))
                {
                    let readable = integer_column(row, 2) == Some(1);
                    current.push((kind, id, readable.then(Snapshot::default)));
                }
                if let (Some(snapshot), Some(key)) = (
                    current.last_mut().and_then(|c| c.2.as_mut()),
                    text_column(row, 3),
                ) {
                    snapshot.set(&key, row.get_ref(4)?);
                }
            }
            // Every scenario removes T3's recorded idle compactions, so their runs and turns
            // neither hold nor re-arm the timer the scenarios replay.
            let (mut runs, mut attempts) = (HashMap::default(), HashSet::default());
            let mut rows = self.idle.query(rusqlite::params![thread, VALUE_BOUND])?;
            while let Some(row) = rows.next()? {
                if let (Some(run), Some(mode)) =
                    (text_column(row, 0), super::mode(text_column(row, 2)))
                {
                    runs.insert(run, mode);
                }
                attempts.extend(text_column(row, 1));
            }
            let removed = |kind: Kind, s: &Snapshot| match kind {
                Kind::Run => s.id.as_ref().is_some_and(|id| runs.contains_key(id)),
                Kind::Turn => s.attempt.as_ref().is_some_and(|a| attempts.contains(a)),
                _ => false,
            };
            for e in &mut read {
                if let (Some(Some(kind)), Some(s)) = (e.kind, &e.snapshot)
                    && removed(kind, s)
                {
                    if kind == Kind::Run {
                        e.idle = s.id.as_ref().and_then(|id| runs.get(id)).copied();
                    }
                    e.kind = Some(None);
                }
            }
            current.retain(|(kind, id, s)| match kind {
                Kind::Run => !runs.contains_key(id),
                _ => !s.as_ref().is_some_and(|s| removed(*kind, s)),
            });
            log.load(&read, current);
            out.extend(log.sweep(&read, &list, bound));
        }
        Ok(out)
    }
}

/// The guard entities T3's idle predicate reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Kind {
    /// The thread's own flags: archived, deleted, settled, snoozed and listed.
    Thread,
    Run,
    ProviderThread,
    Turn,
    Request,
    Transfer,
    Item,
    /// The thread's active provider thread, which thread and provider-thread events both set.
    Active,
    /// A delta adding lost work to a run, not a whole run snapshot.
    Cancellation,
}

impl Kind {
    fn from_code(code: i64) -> Option<Self> {
        [
            Self::Thread,
            Self::Run,
            Self::ProviderThread,
            Self::Turn,
            Self::Request,
            Self::Transfer,
            Self::Item,
        ]
        .into_iter()
        .find(|k| *k as i64 == code)
    }
}

/// An event's entity kind: Some(None) for a type no guard reads, None for an unsupported one.
fn classify(event_type: &str) -> Option<Option<Kind>> {
    if THREAD.contains(&event_type) {
        Some(Some(Kind::Thread))
    } else if let Some((_, kind)) = ENTITIES.iter().find(|(t, _)| *t == event_type) {
        Some(Some(*kind))
    } else {
        IGNORED.contains(&event_type).then_some(None)
    }
}

/// The run an event records as completed, which arms T3's timer.
fn completed_run(e: &Event) -> Option<&str> {
    e.snapshot
        .as_ref()
        .filter(|_| e.updated && e.kind == Some(Some(Kind::Run)))
        .filter(|s| s.status.as_deref() == Some("completed"))
        .and_then(|s| s.id.as_deref())
}

/// One retained event.
struct Event {
    at: Option<Millis>,
    updated: bool,
    idle: Option<T3IdleMode>,
    kind: Option<Option<Kind>>,
    /// Its fields, or None when the payload exceeds the value bound or no guard reads it.
    snapshot: Option<Snapshot>,
}

/// Which T3 revisions a provider thread's pending background tasks hold the timer in.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Tasks {
    #[default]
    None,
    /// Only subagents, commands and monitors, which newer revisions compact over.
    Some,
    /// A `background_task` or a session cron.
    Every,
}

/// The allowlisted fields of one entity snapshot.
#[derive(Clone, Debug, Default)]
struct Snapshot {
    id: Option<String>,
    status: Option<String>,
    kind: Option<String>,
    ordinal: Option<i64>,
    created: Option<Millis>,
    requested: Option<Millis>,
    started: bool,
    started_at: Option<Millis>,
    completed: bool,
    completed_at: Option<Millis>,
    provider_thread: Option<String>,
    instance: Option<String>,
    driver: Option<String>,
    run: Option<String>,
    /// A provider turn's run attempt.
    attempt: Option<String>,
    target: Option<String>,
    app_thread: Option<String>,
    /// Archived, deleted or settled.
    closed: bool,
    snoozed_until: Option<Millis>,
    /// Neither a subagent nor a side chat.
    listed: bool,
    /// A listed workflow step, which newer T3 revisions no longer list.
    workflow_step: bool,
    /// The selected model of a thread or run.
    model: Option<String>,
    active_provider_thread: Option<String>,
    usage_at: Option<Millis>,
    persistent: bool,
    app_owned: bool,
    fresh: bool,
    checkpoint: bool,
    delivery: bool,
    retry_of: Option<String>,
    tasks: Tasks,
    /// A run's background work that a restart cancelled while the agent awaited it.
    lost: bool,
    first_run_null: bool,
    native_null: bool,
    session_null: bool,
}

impl Snapshot {
    fn set(&mut self, key: &str, value: ValueRef<'_>) {
        let text = || match value {
            ValueRef::Text(t) => std::str::from_utf8(t).ok().map(str::to_owned),
            _ => None,
        };
        let time = || instant(text());
        let null = matches!(value, ValueRef::Null);
        let flag = matches!(value, ValueRef::Integer(1));
        let integer = match value {
            ValueRef::Integer(n) => Some(n),
            _ => None,
        };
        match key {
            "id" => self.id = text(),
            "status" => self.status = text(),
            "type" => self.kind = text(),
            "ordinal" => self.ordinal = integer,
            "createdAt" => self.created = time(),
            "requestedAt" => self.requested = time(),
            "startedAt" => (self.started, self.started_at) = (!null, time()),
            "completedAt" => (self.completed, self.completed_at) = (!null, time()),
            "providerThreadId" => self.provider_thread = text(),
            "providerInstanceId" => self.instance = text(),
            "driver" => self.driver = text(),
            "runId" => self.run = text(),
            "runAttemptId" => self.attempt = text(),
            "targetThreadId" => self.target = text(),
            "appThreadId" => self.app_thread = text(),
            "deletedAt" | "archivedAt" | "settledAt" => self.closed |= !null,
            "settledOverride" => self.closed |= text().as_deref() == Some("settled"),
            "snoozedUntil" => self.snoozed_until = time(),
            "lineage" => {
                self.workflow_step = integer == Some(2);
                self.listed = flag || self.workflow_step;
            }
            "modelSelection" => self.model = text(),
            "restartCancelledBackgroundWork" => self.lost = flag,
            "activeProviderThreadId" => self.active_provider_thread = text(),
            "tokenUsage" => self.usage_at = time(),
            "input" => self.persistent = flag,
            "origin" => self.app_owned = flag,
            "freshContext" => self.fresh = flag,
            "checkpointId" => self.checkpoint = flag,
            "delegatedCompletion" => self.delivery = flag,
            "restartContinuationOfRunId" => self.retry_of = text(),
            "firstRunOrdinal" => self.first_run_null = null,
            "nativeThreadRef" => self.native_null = flag,
            "providerSessionId" => self.session_null = null,
            "pendingBackgroundTasks" => {
                self.tasks = match integer {
                    None | Some(0) => Tasks::None,
                    Some(2) => Tasks::Every,
                    Some(_) => Tasks::Some,
                }
            }
            _ => {}
        }
    }

    /// When the entity came to exist, as far as its snapshot says.
    fn created(&self, kind: Kind) -> Option<Millis> {
        match kind {
            Kind::Run => self.requested,
            Kind::Turn | Kind::Item => self.started_at,
            _ => self.created,
        }
    }

    /// A provider thread queued for a run that has not started, which leaves the thread's
    /// active provider thread alone.
    fn placeholder(&self) -> bool {
        self.status.as_deref() == Some("not_loaded")
            && self.first_run_null
            && self.native_null
            && self.session_null
    }

    /// A run that is preparing, starting or running.
    fn running(&self) -> bool {
        matches!(
            self.status.as_deref(),
            Some("preparing" | "starting" | "running")
        )
    }

    /// Background work still pending: a non-persistent background item that is active.
    fn working(&self) -> bool {
        matches!(
            self.status.as_deref(),
            Some("pending" | "running" | "waiting")
        ) && !(self.kind.as_deref() == Some("dynamic_tool") && self.persistent)
    }
}

/// An entity's state at the sweep's time.
#[derive(Clone, Debug)]
enum State {
    Known(Box<Snapshot>),
    Absent,
    Unknown(&'static str),
}

struct Entity {
    /// Its first known snapshot, for fields that never change, such as a run's ordinal.
    first: Snapshot,
    state: State,
}

/// Whether something blocks the timer, or why that is unknown.
type Tri = Result<bool, &'static str>;

fn or(a: Tri, b: Tri) -> Tri {
    match (a, b) {
        (Ok(true), _) | (_, Ok(true)) => Ok(true),
        (Err(e), _) | (_, Err(e)) => Err(e),
        _ => Ok(false),
    }
}

fn and(a: Tri, b: Tri) -> Tri {
    match (a, b) {
        (Ok(false), _) | (_, Ok(false)) => Ok(false),
        (Err(e), _) | (_, Err(e)) => Err(e),
        _ => Ok(true),
    }
}

/// A new hold is decisive only once its introducing revision is proven.
fn changed(hold: bool, proven: bool) -> Tri {
    if hold && !proven {
        Err(DRIFTED)
    } else {
        Ok(hold)
    }
}

static ABSENT: State = State::Absent;

/// How far we can date the projection's cumulative restart-loss record.
enum Loss {
    Oversized,
    ProjectionOnly,
    Retained,
}

/// One thread's guard entities as a sweep over its events reaches each time.
struct Log<'a> {
    thread: &'a str,
    boundary: Boundary,
    markers: &'a Markers,
    rosters: HashMap<&'a str, Roster>,
    cancelled: HashSet<String>,
    /// Each kind's entities by id.
    entities: HashMap<Kind, HashMap<String, Entity>>,
    /// Background items that are pending or unknown, the only ones that can block.
    live: HashSet<String>,
    /// Runs whose awaited background work a restart cancelled at some time, or why that is
    /// unknown. T3 only ever adds to that record, and copies it to later snapshots of the run
    /// itself, so its projection row holds it even once the events are pruned.
    lost: HashMap<String, Loss>,
    /// Kinds an unreadable event may have changed, so any of their entities may be wrong.
    poisoned: HashMap<Kind, &'static str>,
    /// An event this adapter cannot apply, which may have changed anything after it.
    unsupported: bool,
}

impl<'a> Log<'a> {
    fn new(thread: &'a str, boundary: Boundary, markers: &'a Markers) -> Self {
        Self {
            thread,
            boundary,
            markers,
            rosters: HashMap::default(),
            cancelled: HashSet::default(),
            entities: HashMap::default(),
            live: HashSet::default(),
            lost: HashMap::default(),
            poisoned: HashMap::default(),
            unsupported: false,
        }
    }

    /// The entities a readable event of `kind` sets.
    fn targets(&self, kind: Kind, s: &Snapshot) -> Vec<(Kind, String)> {
        let thread = || self.thread.to_string();
        match kind {
            Kind::Cancellation => vec![],
            Kind::Thread => vec![(Kind::Thread, thread()), (Kind::Active, thread())],
            Kind::Item if !BACKGROUND.contains(&s.kind.as_deref().unwrap_or_default()) => vec![],
            Kind::Transfer
                if s.kind.as_deref() != Some("merge_back")
                    || s.target.as_deref() != Some(self.thread) =>
            {
                vec![]
            }
            _ => {
                let mut out: Vec<_> = s.id.iter().map(|id| (kind, id.clone())).collect();
                if kind == Kind::ProviderThread
                    && s.app_thread.as_deref() == Some(self.thread)
                    && !s.placeholder()
                {
                    out.push((Kind::Active, thread()));
                }
                out
            }
        }
    }

    fn of(&self, kind: Kind) -> impl Iterator<Item = (&String, &Entity)> {
        self.entities.get(&kind).into_iter().flatten()
    }

    fn get(&self, kind: Kind, id: &str) -> Option<&Entity> {
        self.entities.get(&kind)?.get(id)
    }

    fn state(&self, kind: Kind, id: &str) -> &State {
        self.get(kind, id).map_or(&ABSENT, |e| &e.state)
    }

    /// Each entity's state before the first event: absent when created after the boundary,
    /// unknown when its retained events start later, else its projection row.
    fn load(&mut self, events: &[Event], current: Vec<(Kind, String, Option<Snapshot>)>) {
        let mut thread_created = None;
        let mut rows: Vec<((Kind, String), Option<Snapshot>)> = Vec::new();
        for (kind, id, snapshot) in current {
            if kind == Kind::Thread {
                thread_created = snapshot.as_ref().and_then(|s| s.created);
                rows.push(((Kind::Active, id.clone()), snapshot.clone()));
            }
            if kind == Kind::Run {
                match &snapshot {
                    Some(s) if s.lost => _ = self.lost.insert(id.clone(), Loss::ProjectionOnly),
                    Some(_) => {}
                    None => _ = self.lost.insert(id.clone(), Loss::Oversized),
                }
            }
            rows.push(((kind, id), snapshot));
        }
        let pruned = self.boundary.since;
        // An unreadable event may describe an entity that existed before the boundary, so
        // after pruning, the state its kind held before it is unknown.
        let (mut thread_unread, mut active_unread) = (false, false);
        for e in events {
            if pruned.is_some()
                && let (Some(Some(kind)), None) = (e.kind, &e.snapshot)
            {
                match kind {
                    Kind::Thread => thread_unread = true,
                    Kind::ProviderThread => {
                        active_unread = true;
                        self.poisoned.insert(kind, OVERSIZED);
                    }
                    _ => {
                        self.poisoned.insert(kind, OVERSIZED);
                    }
                }
            }
            let (Some(Some(kind)), Some(s)) = (e.kind, &e.snapshot) else {
                continue;
            };
            if kind == Kind::Cancellation
                && s.lost
                && e.at.is_some()
                && let Some(run) = &s.run
                && let Some(loss @ Loss::ProjectionOnly) = self.lost.get_mut(run)
            {
                *loss = Loss::Retained;
            }
            if kind == Kind::Thread && thread_created.is_none() {
                thread_created = s.created;
            }
            for (kind, id) in self.targets(kind, s) {
                let created = match kind {
                    Kind::Thread | Kind::Active => thread_created,
                    _ => s.created(kind),
                };
                // Without pruning, every event is retained.
                let absent = self
                    .boundary
                    .since
                    .is_none_or(|b| created.is_some_and(|c| c >= b));
                self.entities
                    .entry(kind)
                    .or_default()
                    .entry(id)
                    .or_insert_with(|| Entity {
                        first: s.clone(),
                        state: if absent {
                            State::Absent
                        } else {
                            State::Unknown(PRUNED)
                        },
                    });
            }
        }
        if pruned.is_some_and(|b| thread_created.is_none_or(|c| c < b)) {
            let unread = [
                (Kind::Thread, thread_unread),
                (Kind::Active, thread_unread || active_unread),
            ];
            for (kind, _) in unread.into_iter().filter(|(_, u)| *u) {
                let first = rows
                    .iter()
                    .find(|((k, _), _)| *k == kind)
                    .and_then(|(_, s)| s.clone())
                    .unwrap_or_default();
                self.entities
                    .entry(kind)
                    .or_default()
                    .entry(self.thread.to_string())
                    .or_insert(Entity {
                        first,
                        state: State::Unknown(OVERSIZED),
                    });
            }
        }
        for ((kind, id), snapshot) in rows {
            self.entities
                .entry(kind)
                .or_default()
                .entry(id)
                .or_insert_with(|| match snapshot {
                    Some(s) => Entity {
                        first: s.clone(),
                        state: State::Known(Box::new(s)),
                    },
                    None => Entity {
                        first: Snapshot::default(),
                        state: State::Unknown(OVERSIZED),
                    },
                });
        }
        let items: Vec<String> = self.of(Kind::Item).map(|(id, _)| id.clone()).collect();
        for id in items {
            self.relive(&id);
        }
    }

    /// Track whether a background item can block.
    fn relive(&mut self, id: &str) {
        let live = match self.state(Kind::Item, id) {
            State::Known(s) => s.working(),
            State::Unknown(_) => true,
            State::Absent => false,
        };
        if live {
            self.live.insert(id.to_string());
        } else {
            self.live.remove(id);
        }
    }

    fn apply(&mut self, e: &Event) {
        let Some(kind) = e.kind else {
            self.unsupported = true;
            return;
        };
        let Some(kind) = kind else {
            return;
        };
        let Some(s) = &e.snapshot else {
            // An unreadable payload names no entity, unless it is this thread's.
            let thread = self.thread.to_string();
            let mut unknown = |kind: Kind| {
                if let Some(e) = self
                    .entities
                    .get_mut(&kind)
                    .and_then(|m| m.get_mut(&thread))
                {
                    e.state = State::Unknown(OVERSIZED);
                }
            };
            match kind {
                Kind::Thread => {
                    unknown(Kind::Thread);
                    unknown(Kind::Active);
                }
                Kind::ProviderThread => {
                    unknown(Kind::Active);
                    self.poisoned.insert(kind, OVERSIZED);
                }
                _ => {
                    self.poisoned.insert(kind, OVERSIZED);
                }
            }
            return;
        };
        if kind == Kind::Cancellation && s.lost {
            self.cancelled.extend(s.run.iter().cloned());
        }
        for (target, id) in self.targets(kind, s) {
            let Some(entity) = self.entities.get_mut(&target).and_then(|m| m.get_mut(&id)) else {
                continue;
            };
            let next = match (target, &entity.state) {
                // A provider thread re-points the active one and leaves the thread's flags.
                (Kind::Active, State::Known(prior)) if kind == Kind::ProviderThread => Snapshot {
                    active_provider_thread: s.id.clone(),
                    ..Snapshot::clone(prior)
                },
                (Kind::Active, _) if kind == Kind::ProviderThread => Snapshot {
                    active_provider_thread: s.id.clone(),
                    ..Snapshot::default()
                },
                // An update without usage keeps the turn's last usage.
                (Kind::Turn, State::Known(prior)) if s.usage_at.is_none() => Snapshot {
                    usage_at: prior.usage_at,
                    ..s.clone()
                },
                (Kind::Turn, State::Unknown(_)) if s.usage_at.is_none() => continue,
                _ => s.clone(),
            };
            entity.state = State::Known(Box::new(next));
            if target == Kind::Item {
                self.relive(&id);
            }
        }
    }

    fn poison(&self, kind: Kind) -> Tri {
        if self.unsupported {
            return Err(UNSUPPORTED);
        }
        self.poisoned.get(&kind).map_or(Ok(false), |r| Err(*r))
    }

    /// Whether the run is completed now.
    fn completed(&self, run: &str) -> bool {
        matches!(self.state(Kind::Run, run),
            State::Known(s) if s.status.as_deref() == Some("completed"))
    }

    /// Whether a run after `run` has started, which ends its gap for good.
    fn superseded(&self, run: &str) -> bool {
        let Some(ordinal) = self.get(Kind::Run, run).and_then(|e| e.first.ordinal) else {
            return false;
        };
        self.of(Kind::Run).any(|(_, e)| {
            e.first.ordinal.is_some_and(|o| o > ordinal)
                && matches!(&e.state, State::Known(s) if s.started)
        })
    }

    /// When a snooze in effect at `at` ends, which changes the guards without an event.
    fn wake(&self, at: Millis) -> Option<Millis> {
        match self.state(Kind::Thread, self.thread) {
            State::Known(s) => s.snoozed_until.filter(|u| *u > at),
            _ => None,
        }
    }

    /// Only a Claude completion has a server clock we can use here. In particular
    /// a Codex turn held behind another write can supply a future completedAt.
    fn revision(&self, arm: &Snapshot, at: Millis) -> Revision {
        if let Some(pt) = &arm.provider_thread
            && matches!(self.state(Kind::ProviderThread, pt), State::Known(p)
                if p.driver.as_deref() == Some("claudeAgent"))
        {
            return self.markers.at(at, arm.started_at);
        }
        Revision::Legacy
    }

    /// Mirror idleCompactionWindow and the dispatch guards. The replay supplies
    /// the context size and expiry separately for each TTL. Scheduled sends
    /// require *all* native background work to have settled.
    fn blocked(&self, c: &Candidate<'_>, at: Millis, rev: Revision, immediate: bool) -> Tri {
        if self.unsupported {
            return Err(UNSUPPORTED);
        }
        let mut out = or(
            self.poison(Kind::Thread),
            c.compactable.map(|v| !v).ok_or(MISSING),
        );
        let thread = match self.state(Kind::Thread, self.thread) {
            State::Known(s) => {
                let snoozed = s.snoozed_until.is_some_and(|u| u > at);
                out = or(out, Ok(s.closed || !s.listed || snoozed));
                out = or(out, changed(s.workflow_step, rev >= Revision::Scheduled));
                Some(s)
            }
            State::Absent => return or(out, Err(MISSING)),
            State::Unknown(r) => {
                out = or(out, Err(r));
                None
            }
        };
        // The latest run that is not a never-started cancellation must be this completed one.
        let Some(entry) = self.get(Kind::Run, c.run) else {
            return Ok(true);
        };
        let run = match &entry.state {
            State::Known(s) if s.status.as_deref() == Some("completed") && s.completed => s,
            State::Known(_) | State::Absent => return Ok(true),
            State::Unknown(r) => return or(out, Err(r)),
        };
        out = or(out, self.poison(Kind::Run));
        // Newer revisions leave a run that lost awaited work to its restart continuation, and
        // never compact on a newly selected model.
        let lost = run.lost || self.cancelled.contains(c.run);
        let restart = if lost {
            changed(true, rev >= Revision::Reuse)
        } else {
            match self.lost.get(c.run) {
                Some(Loss::Oversized) => Err(OVERSIZED),
                Some(_) if rev < Revision::Reuse => Err(DRIFTED),
                Some(Loss::ProjectionOnly) => {
                    Err("T3 recorded lost background work without its cancellation time")
                }
                // A retained cancellation takes effect only as the sweep
                // reaches it. The projection also includes later events.
                Some(Loss::Retained) | None => self.poison(Kind::Cancellation),
            }
        };
        out = or(out, restart);
        if let Some(thread) = thread {
            out = or(
                out,
                match (&run.model, &thread.model) {
                    (Some(a), Some(b)) => changed(a != b, rev >= Revision::Model),
                    _ => Err(MISSING),
                },
            );
        }
        let mut running = self.poison(Kind::Run);
        for (id, e) in self.of(Kind::Run) {
            if matches!(&e.state, State::Known(s) if s.delivery) {
                out = or(
                    out,
                    Err("T3 recorded an open delegated delivery whose arrival is unresolved"),
                );
            }
            if id == c.run {
                continue;
            }
            let later = e
                .first
                .ordinal
                .zip(entry.first.ordinal)
                .is_none_or(|(o, r)| o > r);
            match &e.state {
                State::Known(s) => {
                    if later && (s.status.as_deref() != Some("cancelled") || s.started) {
                        return Ok(true);
                    }
                    running = or(running, Ok(s.running()));
                    out = or(
                        out,
                        changed(
                            s.running()
                                || matches!(s.status.as_deref(), Some("queued" | "waiting")),
                            rev >= Revision::Model,
                        ),
                    );
                }
                State::Absent => {}
                State::Unknown(r) => {
                    if later {
                        out = or(out, Err(r));
                    }
                    running = or(running, Err(r));
                }
            }
        }
        out = or(
            out,
            or(self.poison(Kind::Request), self.poison(Kind::Transfer)),
        );
        for (kind, e) in self
            .of(Kind::Request)
            .map(|(_, e)| (Kind::Request, e))
            .chain(self.of(Kind::Transfer).map(|(_, e)| (Kind::Transfer, e)))
        {
            out = or(
                out,
                match &e.state {
                    State::Known(s) => Ok(s.status.as_deref() == Some("pending")
                        && (kind == Kind::Request
                            || s.kind.as_deref() == Some("merge_back")
                                && s.target.as_deref() == Some(self.thread))),
                    State::Absent => Ok(false),
                    State::Unknown(r) => Err(r),
                },
            );
            if out == Ok(true) {
                return out;
            }
        }
        // The Claude session T3 would compact must still be this run's.
        let active = match self.state(Kind::Active, self.thread) {
            State::Known(s) => s.active_provider_thread.as_deref(),
            State::Absent => return or(out, Err(MISSING)),
            State::Unknown(r) => return or(out, Err(r)),
        };
        let Some(active) = active.filter(|a| Some(*a) == run.provider_thread.as_deref()) else {
            return Ok(true);
        };
        let mut unsure: Option<&'static str> = None;
        let tasks = match self.state(Kind::ProviderThread, active) {
            State::Known(p) => {
                if let Some(thread) = thread {
                    let claude = p.driver.as_deref() == Some("claudeAgent");
                    let same = thread.instance.is_some()
                        && p.instance == thread.instance
                        && run.instance == thread.instance;
                    if !claude || !same {
                        return Ok(true);
                    }
                }
                p.tasks
            }
            State::Absent => return or(out, Err(MISSING)),
            State::Unknown(r) => {
                unsure = Some(*r);
                Tasks::None
            }
        };
        // Background work reports into the next turn, unless another run is active. Newer
        // revisions wait only for the kind `background_task`, which T3 also gives a tool item
        // (`pendingTaskFromTurnItem`), and for session crons, not for subagents or commands.
        // They read a tool under the kind of any other work with its id, so a tool holds the
        // timer in every revision only when nothing else is pending.
        unsure = unsure
            .or(self.poison(Kind::ProviderThread).err())
            .or(self.poison(Kind::Item).err());
        let mut native = tasks == Tasks::Some;
        let mut tool = false;
        for id in &self.live {
            match self.state(Kind::Item, id) {
                State::Known(s) => match s.run.as_deref().map(|r| self.state(Kind::Run, r)) {
                    Some(State::Known(r)) if r.status.as_deref() == Some("rolled_back") => {}
                    Some(State::Unknown(r)) => unsure = unsure.or(Some(*r)),
                    _ if s.kind.as_deref() == Some("subagent") && s.app_owned => {
                        if rev < Revision::Scheduled {
                            unsure = unsure.or(Some(DRIFTED));
                        }
                    }
                    _ if s.kind.as_deref() == Some("dynamic_tool") => tool = true,
                    _ => native = true,
                },
                State::Unknown(r) => unsure = unsure.or(Some(*r)),
                State::Absent => {}
            }
        }
        let work = match unsure {
            _ if tasks == Tasks::Every => Ok(true),
            _ if immediate && (native || tool) => Ok(true),
            Some(r) => Err(r),
            None if native && rev < Revision::Reuse => Err(DRIFTED),
            None if native && tool => Err(COLLISION),
            None => Ok(tool),
        };
        out = or(out, and(running.map(|r| !r), work));
        // T3 times the window from its provider thread's latest usage, which must be this
        // run's last: a newer one belongs to another turn, and without any there is no
        // window. An older one times a window this check does not price.
        if let Some(usage) = c.usage_at {
            let mut newest: Option<Millis> = None;
            let mut unknown = self.poison(Kind::Turn).err();
            for (_, e) in self.of(Kind::Turn) {
                if e.first.provider_thread.as_deref() != Some(active) {
                    continue;
                }
                match &e.state {
                    State::Known(s) => newest = newest.max(s.usage_at),
                    State::Absent => {}
                    State::Unknown(r) => unknown = unknown.or(Some(*r)),
                }
            }
            out = or(
                out,
                match (newest, unknown) {
                    (Some(n), _) if n > usage => Ok(true),
                    (_, Some(r)) => Err(r),
                    (None, None) => Err(MISSING),
                    (Some(n), None) if n < usage => Err(STALE_USAGE),
                    _ => Ok(false),
                },
            );
        }
        out
    }

    fn schedule(
        &self,
        c: &Candidate<'_>,
        at: Millis,
        rev: Revision,
    ) -> Result<Option<T3Schedule>, &'static str> {
        let Some(id) = c.scheduled_task else {
            return Ok(None);
        };
        let blocked = self.blocked(c, at, rev, true);
        if blocked == Ok(true) {
            return Ok(None);
        }
        let State::Known(run) = self.state(Kind::Run, c.run) else {
            return Err(MISSING);
        };
        let schedule = self
            .rosters
            .get(id)
            .ok_or(service::MISSING)?
            .schedule(at, rev, run.fresh)?;
        if schedule.is_some() {
            blocked?;
        }
        Ok(schedule)
    }

    fn busy(&self, queued_only: bool) -> Tri {
        self.of(Kind::Run)
            .fold(self.poison(Kind::Run), |busy, (_, e)| {
                or(
                    busy,
                    match &e.state {
                        State::Known(s) => Ok(s.status.as_deref() == Some("queued")
                            || (!queued_only
                                && (s.running() || s.status.as_deref() == Some("waiting")))),
                        State::Unknown(reason) => Err(reason),
                        State::Absent => Ok(false),
                    },
                )
            })
    }

    /// isStaleReturnCompaction looks only at usage from the last started
    /// run's attempts on the active provider thread. The candidate turn has
    /// already joined one such attempt. A rewind invalidates that usage.
    fn returning(
        &self,
        next: &str,
        turn: &str,
        c: &Candidate<'_>,
        at: Millis,
        revision: Revision,
    ) -> T3Return {
        let latest_usage = match (
            self.state(Kind::Run, c.run),
            self.state(Kind::Active, self.thread),
            self.state(Kind::Turn, turn),
        ) {
            (State::Known(run), State::Known(active), State::Known(turn)) => {
                // runRanAfter compares end times before ordinals. A late
                // completion from an earlier run can change which usage wins.
                let order = |r: &Snapshot| (r.completed_at.unwrap_or(Millis::MAX), r.ordinal);
                let newer = self.of(Kind::Run).any(|(_,e)| matches!(&e.state, State::Known(r) if r.started && order(r)>order(run)));
                if newer {
                    Err(STALE_USAGE)
                } else if run.status.as_deref() == Some("rolled_back")
                    || turn.provider_thread != active.active_provider_thread
                {
                    Ok(false)
                } else if self.poison(Kind::Turn).is_err() || turn.usage_at != c.usage_at {
                    Err(STALE_USAGE)
                } else {
                    Ok(turn.usage_at.is_some())
                }
            }
            _ => Err(MISSING),
        };
        T3Return {
            run: crate::safe::digest(next),
            at,
            busy: self.busy(false),
            latest_usage,
            checks_staleness: revision >= Revision::Retry,
        }
    }

    /// Sweep the events in order, recording each candidate's guards from its run's
    /// completion until a later run starts.
    fn sweep(
        &mut self,
        events: &[Event],
        candidates: &[(&str, &Candidate<'_>)],
        bound: Millis,
    ) -> Vec<(String, Arc<T3Guards>)> {
        let mut trackers: Vec<Tracker> = candidates.iter().map(|_| Tracker::default()).collect();
        let mut by_run: HashMap<&str, Vec<usize>> = HashMap::default();
        for (i, (_, c)) in candidates.iter().enumerate() {
            by_run.entry(c.run).or_default().push(i);
        }
        let mut live: Vec<usize> = Vec::new();
        // T3 applies events in sequence order, but a few carry a client's time, so one can be
        // dated before an earlier event or past the bound with a later event within it. Read
        // through the last event dated within the bound, and the undated ones after it.
        let end = match events
            .iter()
            .rposition(|e| e.at.is_some_and(|t| t <= bound))
        {
            Some(k) => {
                k + 1
                    + events[k + 1..]
                        .iter()
                        .take_while(|e| e.at.is_none())
                        .count()
            }
            None => events.iter().take_while(|e| e.at.is_none()).count(),
        };
        // Trackers whose gap a later run ended, with when it ended, and each batch's placement.
        let mut retired: Vec<(usize, Millis)> = Vec::new();
        let mut placed: Vec<Millis> = Vec::new();
        let mut last = None;
        let mut i = 0;
        while i < end {
            let Some(dated) = events[i].at else {
                // An event with no time cannot be placed, so nothing after the last dated
                // one is known. A run it completes still arms the timer, at an unknown time.
                self.unsupported = true;
                let from = last.or(self.boundary.since).unwrap_or(0);
                let run = completed_run(&events[i]);
                if let Some(run) = run.filter(|r| !self.completed(r)) {
                    for &t in by_run.get(run).into_iter().flatten() {
                        trackers[t] = Tracker {
                            started: true,
                            ..Tracker::default()
                        };
                        retired.retain(|&(r, _)| r != t);
                        if !live.contains(&t) {
                            live.push(t);
                        }
                    }
                }
                self.apply(&events[i]);
                for &t in &live {
                    let arms = &mut trackers[t].guards.arms;
                    for (_, guard) in arms.iter_mut().filter(|(a, _)| *a >= from) {
                        *guard = Err(UNSUPPORTED);
                    }
                    if run.is_some() && arms.last() != Some(&(from, Err(UNSUPPORTED))) {
                        arms.push((from, Err(UNSUPPORTED)));
                    }
                    if candidates[t].1.scheduled_task.is_some() {
                        trackers[t].uncertain_schedule(from, UNSUPPORTED);
                    }
                    trackers[t].span(from, Err(UNSUPPORTED));
                    // A snooze may end before or after the undated event, so its end is
                    // unknown too, until the next dated event.
                    trackers[t].wake = None;
                }
                i += 1;
                continue;
            };
            // Each event takes effect no earlier than the one before it, nor after the bound.
            let at = last.map_or(dated, |l: Millis| l.max(dated)).min(bound);
            for &t in &live {
                if let Some(wake) = trackers[t].wake.filter(|w| *w < at) {
                    let _ = trackers[t].record(self, candidates[t].1, wake);
                }
            }
            // An event dated before the ones ahead of it was applied after them, so either
            // its date is early or theirs are late: every arm and guard from the batch placed
            // before the earliest of them through `at` is unknown.
            let disputed = (dated < at).then(|| {
                let k = placed.partition_point(|t| *t <= dated);
                k.checked_sub(1).map_or(dated, |k| placed[k])
            });
            placed.push(at);
            last = Some(at);
            // Events committed together are read together.
            let mut armed = None;
            let mut completed = Vec::new();
            while let Some(e) = events[..end].get(i).filter(|e| e.at == Some(dated)) {
                if let Some(run) = completed_run(e) {
                    armed = e.snapshot.as_ref();
                    if !self.completed(run) {
                        completed.push(run);
                    }
                }
                if let Some(s) = &e.snapshot {
                    for &t in &live {
                        let (turn, c) = candidates[t];
                        let tracker = &mut trackers[t];
                        if let Some(mode) = e.idle {
                            if s.status.as_deref() == Some("interrupted") {
                                tracker.interrupted_run = s.id.clone();
                                tracker.guards.interrupted = Some(T3Interruption {
                                    at,
                                    mode,
                                    queued: self.busy(true),
                                    checks_retry: tracker.revision >= Revision::Retry,
                                    retried: false,
                                });
                            } else if s.retry_of.is_some()
                                && s.retry_of == tracker.interrupted_run
                                && let Some(retry) = &mut tracker.guards.interrupted
                            {
                                retry.retried = true;
                            }
                        } else if e.kind == Some(Some(Kind::Run))
                            && !e.updated
                            && let Some(next) = &s.id
                            && s.ordinal
                                .zip(self.get(Kind::Run, c.run).and_then(|r| r.first.ordinal))
                                .is_some_and(|(new, old)| new > old)
                        {
                            tracker.guards.returning =
                                Some(self.returning(next, turn, c, at, tracker.revision));
                        }
                    }
                }
                self.apply(e);
                i += 1;
            }
            for run in completed {
                for &t in by_run.get(run).into_iter().flatten() {
                    trackers[t] = Tracker {
                        started: true,
                        ..Tracker::default()
                    };
                    retired.retain(|&(r, _)| r != t);
                    if !live.contains(&t) {
                        live.push(t);
                    }
                }
            }
            if let Some(from) = disputed {
                for &t in &live {
                    trackers[t].doubt(from, at);
                }
                // A gap a later run ended inside the span may have ended at any time in it.
                for (t, ended) in &mut retired {
                    if *ended > from {
                        trackers[*t].doubt(from, at);
                        trackers[*t].span(at, Ok(false));
                        *ended = at;
                    }
                }
            }
            live.retain(|&t| {
                let (_, c) = candidates[t];
                let tracker = &mut trackers[t];
                if let Some(arm) = armed {
                    tracker.revision = self.revision(arm, dated);
                    if arm.checkpoint && arm.id.as_deref() == Some(c.run) {
                        tracker.guards.checkpoint_at.get_or_insert(at);
                    }
                }
                let guard = tracker.record(self, c, at);
                if armed.is_some() {
                    // The arm itself falls somewhere in a disputed span.
                    let arm = disputed.map_or((at, guard), |from| (from, Err(REORDERED)));
                    let arms = &mut tracker.guards.arms;
                    if arms.last() != Some(&arm) {
                        arms.push(arm);
                    }
                    if c.scheduled_task.is_some() {
                        if let Some(from) = disputed {
                            tracker.uncertain_schedule(from, REORDERED);
                        } else if let Some(schedule) =
                            self.schedule(c, at, tracker.revision).transpose()
                        {
                            tracker.guards.scheduled.push((at, schedule));
                        }
                    }
                }
                if self.superseded(c.run) {
                    trackers[t].span(at, Ok(false));
                    retired.push((t, at));
                    return false;
                }
                true
            });
        }
        for &t in &live {
            if let Some(wake) = trackers[t].wake {
                let _ = trackers[t].record(self, candidates[t].1, wake);
            }
        }
        trackers
            .into_iter()
            .zip(candidates)
            .filter_map(|(t, (turn, c))| {
                // A run that never completed in the retained log armed no timer, while one
                // whose completion T3 pruned stays unknown.
                let never = !t.started
                    && matches!(self.state(Kind::Run, c.run),
                        State::Known(s) if s.status.as_deref() != Some("completed"));
                (t.started || never).then(|| (turn.to_string(), Arc::new(t.guards)))
            })
            .collect()
    }
}

/// One candidate's guards as the sweep records them.
#[derive(Default)]
struct Tracker {
    started: bool,
    revision: Revision,
    interrupted_run: Option<String>,
    guards: T3Guards,
    /// When a snooze ends before the next event.
    wake: Option<Millis>,
}

impl Tracker {
    /// Evaluate the guards at `at`, and note when a snooze in effect then ends.
    fn record(&mut self, log: &Log<'_>, c: &Candidate<'_>, at: Millis) -> T3Guard {
        let guard = log
            .blocked(c, at, self.revision, false)
            .map(|blocked| !blocked);
        self.span(at, guard);
        self.wake = log.wake(at);
        guard
    }

    fn uncertain_schedule(&mut self, from: Millis, reason: &'static str) {
        self.guards.scheduled.retain(|(t, _)| *t < from);
        self.guards.scheduled.push((from, Err(reason)));
    }

    /// Leave the guards from `from`, the last undisputed batch, until `to` unknown, and
    /// replace the arms after `from` with one unknown arm, since their order is disputed.
    fn doubt(&mut self, from: Millis, to: Millis) {
        debug_assert!(from <= to);
        let arms = &mut self.guards.arms;
        let k = arms.partition_point(|(a, _)| *a <= from);
        if k < arms.len() {
            arms.truncate(k);
            arms.push((from, Err(REORDERED)));
        }
        if self
            .guards
            .scheduled
            .last()
            .is_some_and(|(t, _)| *t >= from)
        {
            self.uncertain_schedule(from, REORDERED);
        }
        if let Some(ret) = &mut self.guards.returning
            && ret.at >= from
        {
            ret.busy = Err(REORDERED);
        }
        let spans = &mut self.guards.spans;
        spans.truncate(spans.partition_point(|(t, _)| *t < from));
        self.span(from, Err(REORDERED));
    }

    fn span(&mut self, at: Millis, guard: T3Guard) {
        let spans = &mut self.guards.spans;
        if spans.last().is_some_and(|(t, _)| *t == at) {
            spans.pop();
        }
        if spans.last().is_none_or(|(_, g)| *g != guard) {
            spans.push((at, guard));
        }
    }
}

#[cfg(test)]
mod tests {
    mod parity;

    use super::*;
    use rusqlite::Connection;
    use serde_json::{Value, json};

    const T0: Millis = 1_793_491_200_000;

    fn at(seconds: i64) -> Millis {
        T0 + seconds * 1000
    }

    fn iso(seconds: i64) -> String {
        crate::safe::iso(at(seconds))
    }

    fn with(mut base: Value, extra: Value) -> Value {
        for (k, v) in extra.as_object().unwrap() {
            base[k] = v.clone();
        }
        base
    }

    /// A listed thread on the Claude instance whose active provider thread is `pt`.
    fn thread(extra: Value) -> Value {
        with(
            json!({"id":"th","createdAt":iso(0),"providerInstanceId":"claude",
                "activeProviderThreadId":"pt","lineage":{"relationshipToParent":null},
                "modelSelection":{"instanceId":"claude","model":"claude-opus-5-6"},
                "settledAt":null,"archivedAt":null,"deletedAt":null,"snoozedUntil":null,
                "title":"PRIVATE_TITLE"}),
            extra,
        )
    }

    fn provider_thread(extra: Value) -> Value {
        with(
            json!({"id":"pt","appThreadId":"th","driver":"claudeAgent",
                "providerInstanceId":"claude","status":"ready","createdAt":iso(1),
                "pendingBackgroundTasks":[],"firstRunOrdinal":1,
                "nativeThreadRef":{"nativeId":"native"},"providerSessionId":"session"}),
            extra,
        )
    }

    fn run(id: &str, ordinal: i64, extra: Value) -> Value {
        with(
            json!({"id":id,"ordinal":ordinal,"status":"queued","requestedAt":iso(2),
                "startedAt":null,"completedAt":null,"providerThreadId":"pt",
                "providerInstanceId":"claude","userMessageId":"PRIVATE_MESSAGE",
                "modelSelection":{"instanceId":"claude","model":"claude-opus-5-6"}}),
            extra,
        )
    }

    fn turn(id: &str, extra: Value) -> Value {
        with(
            json!({"id":id,"providerThreadId":"pt","startedAt":iso(3),
                "tokenUsage":{"updatedAt":iso(4),"usedTokens":300_000}}),
            extra,
        )
    }

    fn item(id: &str, kind: &str, status: &str, extra: Value) -> Value {
        with(
            json!({"id":id,"type":kind,"status":status,"runId":"run1","startedAt":iso(20),
                "output":"PRIVATE_OUTPUT"}),
            extra,
        )
    }

    /// Thread `th` with run `run1` on provider thread `pt`, started and with usage, but not
    /// yet completed; nothing was pruned.
    struct Fixture {
        db: Connection,
        scheduled: bool,
        sequence: i64,
        /// When the projection last recorded the turn's usage, in seconds.
        usage: i64,
    }

    impl Fixture {
        fn new() -> Self {
            Self::schema(include_str!("../../test/fixtures/t3-schema.sql"))
        }

        fn schema(schema: &str) -> Self {
            let db = Connection::open_in_memory().unwrap();
            db.execute_batch(schema).unwrap();
            let mut f = Self {
                db,
                scheduled: false,
                sequence: 0,
                usage: 4,
            };
            f.event(
                0,
                "thread.created",
                thread(json!({"activeProviderThreadId":null})),
            )
            .event(1, "provider-thread.updated", provider_thread(json!({})))
            .event(2, "run.created", run("run1", 1, json!({})))
            .event(
                3,
                "run.updated",
                run("run1", 1, json!({"status":"running","startedAt":iso(3)})),
            )
            .event(4, "provider-turn.updated", turn("turn1", json!({})));
            f
        }

        /// The run's completion with everything before it pruned; the projection fills it in,
        /// with `current` as the thread's later changes.
        fn pruned(current: Value) -> Self {
            let mut f = Self::new();
            f.db.execute(
                "INSERT INTO orchestration_v2_projection_metadata VALUES('event-log-pruned-through',1,?1,?2)",
                rusqlite::params![f.sequence, crate::safe::iso(at(5) + RETAINED)],
            )
            .unwrap();
            let rows = [
                (
                    "INSERT INTO orchestration_v2_projection_threads VALUES('th','claude','pt',NULL,NULL,NULL,?1)",
                    thread(current),
                ),
                (
                    "INSERT INTO orchestration_v2_projection_provider_threads VALUES('pt','th','claudeAgent','claude',NULL,?1)",
                    provider_thread(json!({})),
                ),
                (
                    "INSERT INTO orchestration_v2_projection_provider_turns VALUES('turn1','th','pt',NULL,'completed',NULL,NULL,?1,1)",
                    turn("turn1", json!({})),
                ),
            ];
            for (sql, payload) in rows {
                f.db.execute(sql, [payload.to_string()]).unwrap();
            }
            f.complete();
            f
        }

        /// The run completes at 10s, arming the timer.
        fn complete(&mut self) -> &mut Self {
            self.event(
                10,
                "run.updated",
                run(
                    "run1",
                    1,
                    json!({"status":"completed","startedAt":iso(3),"completedAt":iso(10)}),
                ),
            )
        }

        fn event(&mut self, seconds: i64, event_type: &str, payload: Value) -> &mut Self {
            self.raw(&iso(seconds), event_type, &payload.to_string())
        }

        fn raw(&mut self, occurred: &str, event_type: &str, payload: &str) -> &mut Self {
            self.sequence += 1;
            self.db
                .execute(
                    "INSERT INTO orchestration_events VALUES(?1,'thread',2,'th',?2,?3,?4)",
                    rusqlite::params![self.sequence, event_type, occurred, payload],
                )
                .unwrap();
            self
        }

        /// The guards for each `(turn, run)`, read under T3's value bound with events
        /// through `bound` seconds.
        fn guards(&mut self, turns: &[(&str, &str)], bound: i64) -> HashMap<String, T3Guards> {
            self.db
                .set_limit(rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH, VALUE_BOUND)
                .unwrap();
            let tx = self.db.transaction().unwrap();
            let boundary = boundary(&tx).unwrap();
            let candidates = turns
                .iter()
                .map(|(turn, run)| {
                    let c = Candidate {
                        thread: "th",
                        run,
                        usage_at: Some(at(self.usage)),
                        compactable: Some(true),
                        scheduled_task: self.scheduled.then_some("sender"),
                    };
                    (*turn, c)
                })
                .collect();
            let out = Reader::new(&tx, boundary, at(bound))
                .unwrap()
                .rebuild(&candidates)
                .unwrap();
            let debug = format!("{out:?}");
            assert!(!debug.contains("PRIVATE"), "{debug}");
            out.into_iter()
                .map(|(k, v)| (k, Arc::unwrap_or_clone(v)))
                .collect()
        }

        fn run1(&mut self) -> T3Guards {
            self.guards(&[("turn1", "run1")], 3600)
                .remove("turn1")
                .unwrap()
        }
    }

    fn expect(arms: &[(i64, T3Guard)], spans: &[(i64, T3Guard)]) -> T3Guards {
        T3Guards {
            arms: arms.iter().map(|(t, g)| (at(*t), *g)).collect(),
            spans: spans.iter().map(|(t, g)| (at(*t), *g)).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn a_completed_run_arms_with_every_guard_clear() {
        let mut f = Fixture::new();
        f.complete();
        assert_eq!(f.run1(), expect(&[(10, Ok(true))], &[(10, Ok(true))]));
    }

    #[test]
    fn events_committed_together_are_read_together() {
        let mut f = Fixture::new();
        f.complete()
            .event(10, "thread.settled", thread(json!({"settledAt":iso(10)})));
        assert_eq!(f.run1(), expect(&[(10, Ok(false))], &[(10, Ok(false))]));
    }

    #[test]
    fn settled_and_snoozed_spells_hold_the_timer_until_they_end() {
        let mut f = Fixture::new();
        f.complete()
            .event(60, "thread.settled", thread(json!({"settledAt":iso(60)})))
            .event(120, "thread.unsettled", thread(json!({})))
            .event(
                180,
                "thread.snoozed",
                thread(json!({"snoozedUntil":iso(300)})),
            )
            .event(
                400,
                "thread.visited",
                thread(json!({"snoozedUntil":iso(300)})),
            )
            .event(
                500,
                "thread.snoozed",
                thread(json!({"snoozedUntil":iso(600)})),
            );
        // A snooze ends without an event, both before a later event and after the last one.
        assert_eq!(
            f.run1(),
            expect(
                &[(10, Ok(true))],
                &[
                    (10, Ok(true)),
                    (60, Ok(false)),
                    (120, Ok(true)),
                    (180, Ok(false)),
                    (300, Ok(true)),
                    (500, Ok(false)),
                    (600, Ok(true)),
                ]
            )
        );
    }

    #[test]
    fn pending_requests_and_merge_backs_hold_the_timer() {
        let mut f = Fixture::new();
        let request = |status| json!({"id":"req","status":status,"createdAt":iso(20)});
        let transfer = |kind, status| {
            json!({"id":kind,"type":kind,"targetThreadId":"th","status":status,
                "createdAt":iso(40)})
        };
        f.complete()
            .event(20, "runtime-request.updated", request("pending"))
            .event(30, "runtime-request.updated", request("resolved"))
            .event(40, "context-transfer.created", transfer("fork", "pending"))
            .event(
                50,
                "context-transfer.created",
                transfer("merge_back", "pending"),
            )
            .event(
                60,
                "context-transfer.updated",
                transfer("merge_back", "completed"),
            );
        assert_eq!(
            f.run1(),
            expect(
                &[(10, Ok(true))],
                &[
                    (10, Ok(true)),
                    (20, Ok(false)),
                    (30, Ok(true)),
                    (50, Ok(false)),
                    (60, Ok(true)),
                ]
            )
        );
    }

    #[test]
    fn active_background_work_holds_the_timer() {
        let mut f = Fixture::new();
        let tasks = |tasks: Value| provider_thread(json!({"pendingBackgroundTasks":tasks}));
        f.complete()
            // Neither a rolled-back run's item, a persistent tool, a message nor a task
            // without an id is pending background work.
            .event(
                15,
                "run.created",
                run(
                    "run0",
                    0,
                    json!({"status":"rolled_back","requestedAt":iso(0)}),
                ),
            )
            .event(
                20,
                "turn-item.updated",
                item(
                    "i0",
                    "command_execution",
                    "running",
                    json!({"runId":"run0"}),
                ),
            )
            .event(
                20,
                "turn-item.updated",
                item(
                    "i1",
                    "dynamic_tool",
                    "running",
                    json!({"input":{"persistent":true}}),
                ),
            )
            .event(
                20,
                "turn-item.updated",
                item("i2", "assistant_message", "running", json!({})),
            )
            .event(
                20,
                "provider-thread.updated",
                tasks(json!([{"taskId":""},{"description":"PRIVATE"}])),
            )
            .event(
                30,
                "turn-item.updated",
                item("i3", "dynamic_tool", "running", json!({})),
            )
            .event(
                40,
                "turn-item.updated",
                item("i3", "dynamic_tool", "completed", json!({})),
            )
            .event(
                50,
                "provider-thread.updated",
                tasks(json!([{"taskId":"task","kind":"background_task"}])),
            )
            .event(60, "provider-thread.updated", tasks(json!([])));
        assert_eq!(
            f.run1(),
            expect(
                &[(10, Ok(true))],
                &[
                    (10, Ok(true)),
                    (30, Ok(false)),
                    (40, Ok(true)),
                    (50, Ok(false)),
                    (60, Ok(true)),
                ]
            )
        );
    }

    /// T3 types added after c4ce7b0, with what each stores.
    fn newer_events() -> [(&'static str, Value); 4] {
        [
            (
                "thread.issue-synced",
                thread(json!({"issues":[{"url":"PRIVATE_URL"}]})),
            ),
            (
                "thread.tool-overrides-updated",
                thread(json!({"toolOverrides":{"mcpServers":{"PRIVATE":false}}})),
            ),
            (
                "thread.visit-recorded",
                json!({"lastVisitedAt":iso(20),"opens":["PRIVATE"]}),
            ),
            (
                "run.output-submitted",
                json!({"runId":"run1","output":{"value":"PRIVATE","submittedAt":iso(20)}}),
            ),
        ]
    }

    #[test]
    fn audited_event_types_keep_the_guards_known() {
        for (event_type, payload) in newer_events() {
            let mut f = Fixture::new();
            f.event(5, event_type, payload.clone())
                .complete()
                .event(20, event_type, payload)
                .event(30, "thread.settled", thread(json!({"settledAt":iso(30)})));
            assert_eq!(
                f.run1(),
                expect(&[(10, Ok(true))], &[(10, Ok(true)), (30, Ok(false))]),
                "{event_type}"
            );
        }
        // A whole-thread snapshot replaces the thread's flags; the partial ones leave them.
        for (event_type, payload) in newer_events() {
            let mut f = Fixture::new();
            f.complete()
                .event(15, "thread.settled", thread(json!({"settledAt":iso(15)})))
                .event(20, event_type, payload)
                .event(25, "thread.unsettled", thread(json!({})));
            let cleared = if THREAD.contains(&event_type) { 20 } else { 25 };
            assert_eq!(
                f.run1(),
                expect(
                    &[(10, Ok(true))],
                    &[(10, Ok(true)), (15, Ok(false)), (cleared, Ok(true))]
                ),
                "{event_type}"
            );
        }
        // An event on another thread changes nothing, whatever its type.
        let mut f = Fixture::new();
        f.complete();
        for (i, event_type) in ["thread.issue-synced", "thread.reticulated"]
            .into_iter()
            .enumerate()
        {
            f.db.execute(
                "INSERT INTO orchestration_events VALUES(?1,'other',2,'other',?2,?3,?4)",
                rusqlite::params![
                    100 + i as i64,
                    event_type,
                    iso(20),
                    thread(json!({"id":"other","settledAt":iso(20)})).to_string()
                ],
            )
            .unwrap();
        }
        assert_eq!(f.run1(), expect(&[(10, Ok(true))], &[(10, Ok(true))]));
    }

    #[test]
    fn only_a_whole_newer_snapshot_restores_a_pruned_thread() {
        for (event_type, payload) in newer_events() {
            // The thread's state before the boundary is pruned, and a later event moved it.
            let mut f = Fixture::pruned(json!({"settledAt":iso(60)}));
            f.event(20, event_type, payload).event(
                60,
                "thread.settled",
                thread(json!({"settledAt":iso(60)})),
            );
            let mut spans = vec![(10, Err(PRUNED)), (60, Ok(false))];
            if THREAD.contains(&event_type) {
                spans.insert(1, (20, Ok(true)));
            }
            assert_eq!(
                f.run1(),
                expect(&[(10, Err(PRUNED))], &spans),
                "{event_type}"
            );
        }
        // With no retained thread event but the partial one, the projection row still holds.
        let mut f = Fixture::pruned(json!({}));
        f.event(
            20,
            "thread.visit-recorded",
            json!({"lastVisitedAt":iso(20)}),
        );
        assert_eq!(f.run1(), expect(&[(10, Ok(true))], &[(10, Ok(true))]));
    }

    #[test]
    fn background_work_newer_revisions_compact_over_leaves_the_guard_unknown() {
        let drifted = Err(DRIFTED);
        let app_owned = json!({"origin":"app_owned","subagentId":"task"});
        let native = json!({"origin":"provider_native"});
        let task = |kind, id| {
            provider_thread(json!({"pendingBackgroundTasks":[{"taskId":id,"kind":kind}]}))
        };
        let tool = |status| item("tool", "dynamic_tool", status, json!({}));
        let cases = [
            (vec![item("i", "subagent", "running", app_owned)], drifted),
            (vec![item("i", "subagent", "running", native)], drifted),
            (
                vec![item("i", "command_execution", "waiting", json!({}))],
                drifted,
            ),
            (vec![tool("running")], Ok(false)),
            // Another task may share the tool's id and give it a kind that holds nothing.
            (
                vec![tool("running"), item("i", "subagent", "running", json!({}))],
                drifted,
            ),
            (vec![tool("running"), task("monitor", "tool")], drifted),
            (vec![task("subagent", "t")], drifted),
            (vec![task("command", "t")], drifted),
            (vec![task("invented", "t")], drifted),
            (vec![task("background_task", "t")], Ok(false)),
            (
                vec![task("command", "claude-session-cron:PRIVATE")],
                Ok(false),
            ),
            (
                vec![
                    task("background_task", "t"),
                    item("i", "subagent", "running", json!({})),
                ],
                Ok(false),
            ),
        ];
        for (work, guard) in cases {
            // With and without an event that only a newer T3 records: its absence proves no
            // version, so the guard is unknown either way.
            for newer in [true, false] {
                let mut f = Fixture::new();
                f.complete();
                if newer {
                    f.event(15, "thread.issue-synced", thread(json!({})));
                }
                for payload in &work {
                    let event_type = if payload["driver"].is_null() {
                        "turn-item.updated"
                    } else {
                        "provider-thread.updated"
                    };
                    f.event(20, event_type, payload.clone());
                }
                assert_eq!(
                    f.run1(),
                    expect(&[(10, Ok(true))], &[(10, Ok(true)), (20, guard)]),
                    "{work:?}"
                );
            }
        }
        // A hold every revision shares still decides a gap with drifted work.
        let mut f = Fixture::new();
        f.complete()
            .event(
                20,
                "turn-item.updated",
                item("i", "subagent", "running", json!({})),
            )
            .event(30, "thread.settled", thread(json!({"settledAt":iso(30)})));
        assert_eq!(
            f.run1(),
            expect(
                &[(10, Ok(true))],
                &[(10, Ok(true)), (20, drifted), (30, Ok(false))]
            )
        );
    }

    #[test]
    fn state_only_newer_revisions_hold_the_timer_for_leaves_the_guard_unknown() {
        let drifted = Err(DRIFTED);
        // A newly selected model, until it is selected back, and a workflow step.
        let model = json!({"modelSelection":{"instanceId":"claude","model":"claude-sonnet-5-6"}});
        let step = json!({"lineage":{"relationshipToParent":null,"workflowStep":true}});
        for (event_type, change) in [
            ("thread.model-selection-updated", model),
            ("thread.metadata-updated", step),
        ] {
            let mut f = Fixture::new();
            f.complete().event(20, event_type, thread(change)).event(
                30,
                event_type,
                thread(json!({})),
            );
            assert_eq!(
                f.run1(),
                expect(
                    &[(10, Ok(true))],
                    &[(10, Ok(true)), (20, drifted), (30, Ok(true))]
                ),
                "{event_type}"
            );
        }
        // Work a restart cancelled, which only the run's projection row is sure to hold.
        for (work, guard) in [
            (json!([]), Ok(true)),
            (json!([{"kind":"shell","label":"PRIVATE"}]), Ok(true)),
            (
                json!([{"kind":"monitor","label":"PRIVATE","awaited":true}]),
                drifted,
            ),
            (json!([{"kind":"subagent","label":"PRIVATE"}]), drifted),
        ] {
            let mut f = Fixture::new();
            let row = run(
                "run1",
                1,
                json!({"status":"completed","startedAt":iso(3),"completedAt":iso(10),
                    "restartCancelledBackgroundWork":work}),
            );
            f.complete()
                .event(
                    20,
                    "run.background-work-cancelled",
                    json!({"runId":"run1","restartCancelledBackgroundWork":work}),
                )
                .db
                .execute(
                    "INSERT INTO orchestration_v2_projection_runs VALUES('run1','th',1,'completed',?1)",
                    [row.to_string()],
                )
                .unwrap();
            assert_eq!(f.run1(), expect(&[(10, guard)], &[(10, guard)]), "{work}");
        }
    }

    #[test]
    fn the_session_and_usage_must_stay_the_runs() {
        // A queued provider thread leaves the active one alone; a loaded one replaces it.
        let mut f = Fixture::new();
        let placeholder = json!({"id":"pt2","status":"not_loaded","firstRunOrdinal":null,
            "nativeThreadRef":null,"providerSessionId":null});
        f.complete()
            .event(20, "provider-thread.updated", provider_thread(placeholder))
            .event(
                30,
                "provider-thread.updated",
                provider_thread(json!({"id":"pt2"})),
            );
        assert_eq!(
            f.run1(),
            expect(&[(10, Ok(true))], &[(10, Ok(true)), (30, Ok(false))])
        );

        // An update without usage keeps the turn's last; a newer usage on the session wins.
        let mut f = Fixture::new();
        f.complete()
            .event(
                20,
                "provider-turn.updated",
                turn("turn1", json!({"tokenUsage":null})),
            )
            .event(
                30,
                "provider-turn.updated",
                turn("turn2", json!({"tokenUsage":{"updatedAt":iso(30)}})),
            );
        assert_eq!(
            f.run1(),
            expect(&[(10, Ok(true))], &[(10, Ok(true)), (30, Ok(false))])
        );
    }

    #[test]
    fn a_later_run_holds_the_timer_and_starting_ends_the_gap() {
        let mut f = Fixture::new();
        f.complete()
            .event(
                20,
                "run.created",
                run("run2", 2, json!({"requestedAt":iso(20)})),
            )
            // A run cancelled before it started does not count as the latest.
            .event(
                30,
                "run.updated",
                run(
                    "run2",
                    2,
                    json!({"status":"cancelled","requestedAt":iso(20)}),
                ),
            )
            .event(
                40,
                "run.created",
                run("run3", 3, json!({"requestedAt":iso(40)})),
            )
            .event(
                50,
                "run.updated",
                run("run3", 3, json!({"status":"running","startedAt":iso(50)})),
            )
            .event(
                60,
                "run.updated",
                run(
                    "run3",
                    3,
                    json!({"status":"completed","startedAt":iso(50),"completedAt":iso(60)}),
                ),
            );
        let mut guards = f.guards(&[("turn1", "run1"), ("turn2", "run2")], 3600);
        assert_eq!(
            guards.get_mut("turn1").unwrap().returning.take(),
            Some(T3Return {
                run: crate::safe::digest("run3"),
                at: at(40),
                busy: Ok(false),
                latest_usage: Ok(true),
                checks_staleness: false
            })
        );
        assert_eq!(
            guards.remove("turn1").unwrap(),
            expect(
                &[(10, Ok(true))],
                &[
                    (10, Ok(true)),
                    (20, Ok(false)),
                    (30, Ok(true)),
                    (40, Ok(false))
                ]
            )
        );
        // A run that never completed armed nothing.
        assert_eq!(guards.remove("turn2").unwrap(), expect(&[], &[]));
    }

    #[test]
    fn recorded_idle_compactions_leave_the_replayed_timeline() {
        let mut f = Fixture::new();
        let message = |id: &str, created_by: &str| {
            json!({"role":"user","text":" /COMPACT ","createdBy":created_by,"creationSource":"server",
                "runId":id})
        };
        let record = |f: &mut Fixture, id: &str, ordinal: i64, created_by: &str| {
            let attempt = format!("{id}-attempt");
            let payload = run(id, ordinal, json!({"userMessageId":id}));
            f.db.execute(
                "INSERT INTO orchestration_v2_projection_runs VALUES(?1,'th',?2,'completed',?3)",
                rusqlite::params![id, ordinal, payload.to_string()],
            )
            .unwrap();
            f.db.execute(
                "INSERT INTO orchestration_v2_projection_messages VALUES(?1,'th',?2)",
                rusqlite::params![id, message(id, created_by).to_string()],
            )
            .unwrap();
            f.db.execute(
                "INSERT INTO orchestration_v2_projection_run_attempts VALUES(?1,'th','pt',?2,'claude','{}')",
                rusqlite::params![attempt, id],
            )
            .unwrap();
        };
        // T3's own `/compact` run and its smaller usage are gone from every scenario.
        record(&mut f, "idle", 2, "agent");
        let started = json!({"status":"running","startedAt":iso(200),"userMessageId":"idle"});
        f.complete()
            .event(200, "run.updated", run("idle", 2, started))
            .event(
                220,
                "provider-turn.updated",
                turn(
                    "idle-turn",
                    json!({"runAttemptId":"idle-attempt","tokenUsage":{"updatedAt":iso(220)}}),
                ),
            )
            .event(
                230,
                "run.updated",
                run(
                    "idle",
                    2,
                    json!({"status":"completed","completedAt":iso(230)}),
                ),
            );
        assert_eq!(f.run1(), expect(&[(10, Ok(true))], &[(10, Ok(true))]));
        // A `/compact` the user typed is a real later run.
        record(&mut f, "typed", 3, "user");
        let started = json!({"status":"running","startedAt":iso(300),"userMessageId":"typed"});
        f.event(300, "run.updated", run("typed", 3, started));
        assert_eq!(
            f.run1(),
            expect(&[(10, Ok(true))], &[(10, Ok(true)), (300, Ok(false))])
        );
    }

    #[test]
    fn events_after_the_native_snapshot_are_not_read() {
        let mut f = Fixture::new();
        f.complete()
            .event(60, "thread.settled", thread(json!({"settledAt":iso(60)})));
        let guards = f.guards(&[("turn1", "run1")], 50).remove("turn1").unwrap();
        assert_eq!(guards, expect(&[(10, Ok(true))], &[(10, Ok(true))]));
        let mut f = Fixture::new();
        assert!(
            f.guards(&[("turn1", "run1")], 3600)["turn1"]
                .arms
                .is_empty()
        );
    }

    #[test]
    fn pruned_state_is_unknown_until_a_retained_event_and_projection_rows_fill_the_rest() {
        let mut f = Fixture::new();
        // Everything so far is pruned: the boundary falls between the run's start and end.
        f.db.execute(
            "INSERT INTO orchestration_v2_projection_metadata VALUES('event-log-pruned-through',1,?1,?2)",
            rusqlite::params![f.sequence, crate::safe::iso(at(5) + RETAINED)],
        )
        .unwrap();
        let rows = [
            (
                "INSERT INTO orchestration_v2_projection_threads VALUES('th','claude','pt',NULL,NULL,NULL,?1)",
                thread(json!({"settledAt":iso(60)})),
            ),
            (
                "INSERT INTO orchestration_v2_projection_provider_threads VALUES('pt','th','claudeAgent','claude',NULL,?1)",
                provider_thread(json!({})),
            ),
            (
                "INSERT INTO orchestration_v2_projection_provider_turns VALUES('turn1','th','pt',NULL,'completed',NULL,NULL,?1,1)",
                turn("turn1", json!({})),
            ),
            (
                "INSERT INTO orchestration_v2_projection_runs VALUES('run1','th',1,'completed',?1)",
                run(
                    "run1",
                    1,
                    json!({"status":"completed","completedAt":iso(10)}),
                ),
            ),
            (
                "INSERT INTO orchestration_v2_projection_runs VALUES('run0','th',0,'completed',?1)",
                run(
                    "run0",
                    0,
                    json!({"status":"completed","completedAt":iso(1)}),
                ),
            ),
        ];
        for (sql, payload) in rows {
            f.db.execute(sql, [payload.to_string()]).unwrap();
        }
        f.complete()
            .event(60, "thread.settled", thread(json!({"settledAt":iso(60)})));
        let mut guards = f.guards(&[("turn1", "run1"), ("turn0", "run0")], 3600);
        assert_eq!(
            guards.remove("turn1").unwrap(),
            expect(&[(10, Err(PRUNED))], &[(10, Err(PRUNED)), (60, Ok(false))])
        );
        // A run whose completion T3 pruned cannot be rebuilt at all.
        assert_eq!(guards.remove("turn0"), None);
    }

    #[test]
    fn oversized_and_unsupported_events_leave_guards_unknown_without_failing_the_read() {
        let huge = |mut v: Value| {
            v["output"] = json!("PRIVATE".repeat(200_000));
            v.to_string()
        };
        // An oversized thread snapshot hides the thread until its next readable one.
        let mut f = Fixture::new();
        f.complete()
            .raw(
                &iso(20),
                "thread.metadata-updated",
                &huge(thread(json!({}))),
            )
            .event(30, "thread.visited", thread(json!({})));
        assert_eq!(
            f.run1(),
            expect(
                &[(10, Ok(true))],
                &[(10, Ok(true)), (20, Err(OVERSIZED)), (30, Ok(true))]
            )
        );
        // An oversized item names no entity, so every background item stays unknown.
        let mut f = Fixture::new();
        f.complete()
            .raw(
                &iso(20),
                "turn-item.updated",
                &huge(item("i1", "command_execution", "completed", json!({}))),
            )
            .event(30, "thread.visited", thread(json!({})));
        assert_eq!(
            f.run1(),
            expect(&[(10, Ok(true))], &[(10, Ok(true)), (20, Err(OVERSIZED))])
        );
        // So does an event type this adapter does not know, or one it cannot place in time.
        for (occurred, event_type, from) in [
            (iso(20), "thread.reticulated", 20),
            // It happened some time after the completion before it.
            ("never".into(), "thread.visited", 10),
        ] {
            let mut f = Fixture::new();
            f.complete()
                .raw(&occurred, event_type, &thread(json!({})).to_string())
                .event(30, "thread.visited", thread(json!({})));
            // An undated event may share the arm's instant, so the arm is unknown too.
            let expected = if from == 10 {
                expect(&[(10, Err(UNSUPPORTED))], &[(10, Err(UNSUPPORTED))])
            } else {
                expect(
                    &[(10, Ok(true))],
                    &[(10, Ok(true)), (from, Err(UNSUPPORTED))],
                )
            };
            assert_eq!(f.run1(), expected, "{event_type}");
        }
        // An undated completion still arms the timer, at an unknown time after the last
        // dated event, rather than reading as a run that never completed.
        let mut f = Fixture::new();
        let completed = run(
            "run1",
            1,
            json!({"status":"completed","startedAt":iso(3),"completedAt":iso(10)}),
        );
        f.raw("never", "run.updated", &completed.to_string()).event(
            30,
            "thread.visited",
            thread(json!({})),
        );
        let unsupported = Err(UNSUPPORTED);
        assert_eq!(f.run1(), expect(&[(4, unsupported)], &[(4, unsupported)]));
        // A snooze may end before or after an undated settle, so its end is not known clear.
        let mut f = Fixture::new();
        let settled = thread(json!({"settledAt":iso(250),"snoozedUntil":iso(100)}));
        f.complete()
            .event(
                20,
                "thread.snoozed",
                thread(json!({"snoozedUntil":iso(100)})),
            )
            .raw("never", "thread.settled", &settled.to_string());
        assert_eq!(
            f.run1(),
            expect(&[(10, Ok(true))], &[(10, Ok(true)), (20, unsupported)])
        );
    }

    #[test]
    fn the_timer_reads_the_provider_threads_latest_usage_when_it_checks() {
        // T3 recorded the run's last usage only after it completed, so the arm timed an
        // earlier usage's window, which the comparison does not price.
        let mut f = Fixture::new();
        f.usage = 20;
        let usage = json!({"tokenUsage":{"updatedAt":iso(20),"usedTokens":300_000}});
        f.complete()
            .event(20, "provider-turn.updated", turn("turn1", usage));
        let stale = Err(STALE_USAGE);
        assert_eq!(
            f.run1(),
            expect(&[(10, stale)], &[(10, stale), (20, Ok(true))])
        );
    }

    #[test]
    fn events_dated_out_of_order_apply_in_sequence_and_leave_the_disputed_span_unknown() {
        let settled = || thread(json!({"settledAt":iso(60)}));
        // A merge-back keeps its client's time, so it can be dated before the event ahead.
        // Either it is early or that event is late, so the guards are unknown from the
        // last batch before both, the completion, until the later date.
        let mut f = Fixture::new();
        f.complete().event(60, "thread.settled", settled()).event(
            40,
            "thread.unsettled",
            thread(json!({})),
        );
        let reordered = Err(REORDERED);
        assert_eq!(
            f.run1(),
            expect(&[(10, Ok(true))], &[(10, reordered), (60, Ok(true))])
        );
        // An arm after that batch may fall on either side of the later event.
        let mut f = Fixture::new();
        f.complete().event(20, "thread.settled", settled()).event(
            5,
            "thread.unsettled",
            thread(json!({})),
        );
        assert_eq!(
            f.run1(),
            expect(&[(4, reordered)], &[(4, reordered), (20, Ok(true))])
        );
        // An event dated past the bound is still read when a later one is dated within it.
        let mut f = Fixture::new();
        f.complete()
            .event(5000, "thread.settled", settled())
            .event(100, "thread.unsettled", thread(json!({})))
            .event(5000, "thread.settled", settled());
        assert_eq!(
            f.run1(),
            expect(&[(10, Ok(true))], &[(10, reordered), (3600, Ok(true))])
        );
        // So is a completion after one, and its arm is unknown rather than missing.
        let mut f = Fixture::new();
        let fork = json!({"id":"fork","type":"fork","targetThreadId":"th","status":"pending",
            "createdAt":iso(5000)});
        f.event(5000, "context-transfer.created", fork).complete();
        assert_eq!(
            f.run1(),
            expect(&[(4, reordered)], &[(4, reordered), (3600, Ok(true))])
        );
        // A gap a later run ended is disputed too.
        let mut f = Fixture::new();
        let merge = json!({"id":"merge","type":"merge_back","targetThreadId":"th",
            "status":"pending","createdAt":iso(200)});
        f.complete()
            .event(
                400,
                "run.updated",
                run("run2", 2, json!({"status":"running","startedAt":iso(400)})),
            )
            .event(200, "context-transfer.created", merge);
        assert_eq!(
            f.run1(),
            expect(&[(10, Ok(true))], &[(10, reordered), (400, Ok(false))])
        );
        // Even when the guards already held it before the later run started.
        let mut f = Fixture::new();
        f.complete()
            .event(60, "thread.settled", settled())
            .event(
                400,
                "run.updated",
                run("run2", 2, json!({"status":"running","startedAt":iso(400)})),
            )
            .event(200, "thread.unsettled", thread(json!({})));
        assert_eq!(
            f.run1(),
            expect(
                &[(10, Ok(true))],
                &[(10, Ok(true)), (60, reordered), (400, Ok(false))]
            )
        );
    }

    #[test]
    fn an_unreadable_retained_event_leaves_its_kind_unknown_from_the_boundary() {
        assert_eq!(
            Fixture::pruned(json!({})).run1(),
            expect(&[(10, Ok(true))], &[(10, Ok(true))])
        );
        let mut f = Fixture::pruned(json!({}));
        // A background item that started before the boundary may be running until this
        // unreadable completion, which the projection no longer lists.
        let mut huge = item("bg", "subagent", "completed", json!({}));
        huge["output"] = json!("PRIVATE".repeat(200_000));
        f.raw(&iso(20), "turn-item.updated", &huge.to_string());
        assert_eq!(
            f.run1(),
            expect(&[(10, Err(OVERSIZED))], &[(10, Err(OVERSIZED))])
        );
    }

    #[test]
    fn the_prune_boundary_trails_its_mark_by_the_retained_day() {
        let mut f = Fixture::new();
        let read = |f: &mut Fixture| {
            let tx = f.db.transaction().unwrap();
            boundary(&tx)
        };
        assert_eq!(read(&mut f).unwrap(), Boundary::default());
        f.db.execute(
            "INSERT INTO orchestration_v2_projection_metadata VALUES('event-log-pruned-through',1,7,?1)",
            [iso(100)],
        )
        .unwrap();
        assert_eq!(
            read(&mut f).unwrap(),
            Boundary {
                sequence: 7,
                since: Some(at(100) - RETAINED)
            }
        );
        f.db.execute(
            "UPDATE orchestration_v2_projection_metadata SET updated_at='never'",
            [],
        )
        .unwrap();
        assert!(matches!(read(&mut f), Err(Unavailable::Schema(_))));
    }
}
