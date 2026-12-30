//! Durable inputs to IdleCompactionService. The schema dates a *lower bound*
//! on the server revision, never the age of the events still in the log.

use rusqlite::Transaction;

use super::{Millis, Unavailable, VALUE_BOUND, instant, integer_column, text_column};
use crate::model::T3Schedule;

pub(in crate::t3) const MIGRATIONS: &str = "SELECT migration_id, name, created_at
 FROM effect_sql_migrations WHERE migration_id IN (146,178,190,191) ORDER BY migration_id";

/// Milestones whose ancestry was checked in docs/t3.md.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Revision {
    #[default]
    Legacy,
    Scheduled,
    Model,
    Reuse,
    Retry,
}

#[derive(Default)]
pub(super) struct Markers(Vec<(Millis, Revision)>);

/// Treat optional storage without the audited columns like an absent table.
fn available(tx: &Transaction<'_>, table: &str, keys: &[&str]) -> rusqlite::Result<bool> {
    if !crate::sqlite::has_table(tx, table)? {
        return Ok(false);
    }
    let mut stmt = tx.prepare("SELECT name FROM pragma_table_info(?1)")?;
    let mut rows = stmt.query([table])?;
    let mut found = 0;
    while let Some(row) = rows.next()? {
        if text_column(row, 0).is_some_and(|name| keys.contains(&name.as_str())) {
            found += 1;
        }
    }
    Ok(found == keys.len())
}

impl Markers {
    pub(super) fn read(tx: &Transaction<'_>) -> Result<Self, Unavailable> {
        if !available(
            tx,
            "effect_sql_migrations",
            &["migration_id", "name", "created_at"],
        )? {
            return Ok(Self::default());
        }
        let mut stmt = tx.prepare(MIGRATIONS)?;
        let mut rows = stmt.query([])?;
        let mut marks = Vec::new();
        while let Some(row) = rows.next()? {
            let revision = match (integer_column(row, 0), text_column(row, 1).as_deref()) {
                (Some(146), Some("EffectOutboxPruneIndex")) => Revision::Scheduled,
                (Some(178), Some("ScheduledTaskCreatedFrom")) => Revision::Model,
                (Some(190), Some("LaunchNotices")) => Revision::Reuse,
                (Some(191), Some("SubagentThreadIndex")) => Revision::Retry,
                _ => return Ok(Self::default()),
            };
            // SQLite CURRENT_TIMESTAMP is UTC, never the host's local time.
            let Some(at) = text_column(row, 2)
                .filter(|s| s.len() == 19 && s.as_bytes()[10] == b' ')
                .and_then(|s| {
                    format!("{}Z", s.replace(' ', "T"))
                        .parse::<jiff::Timestamp>()
                        .ok()
                })
                .map(|t| t.as_millisecond())
            else {
                return Ok(Self::default());
            };
            if marks
                .last()
                .is_some_and(|&(last, prior)| last > at || prior >= revision)
            {
                return Ok(Self::default());
            }
            marks.push((at, revision));
        }
        Ok(Self(marks))
    }

    /// A run already in flight during the upgrade could belong to the old process.
    /// Never promote its timer just because its wake, or another event, is later.
    pub(super) fn at(&self, arm: Millis, started: Option<Millis>) -> Revision {
        self.0
            .iter()
            .rev()
            .find(|(migration, _)| {
                let after = |time: Millis| time.div_euclid(1000) > migration.div_euclid(1000);
                after(arm) && started.is_some_and(|s| s <= arm && after(s))
            })
            .map_or(Revision::Legacy, |(_, revision)| *revision)
    }
}

pub(super) const MISSING: &str =
    "T3 did not retain the scheduled task's settled state at this completion";
const CHANGED: &str = "a scheduled task on this T3 thread changed after the timer armed";
const RUNNING: &str = "T3 was waiting for the scheduled task to settle at this completion";

// The sending task's project also finds disabled or finished peers whose
// settings changed after the arm. Include due continuations across project
// moves. Neither SELECT returns prompt, schedule, credentials or task text.
pub(in crate::t3) const TASKS: &str = "SELECT task_id=?1, enabled, thread_id=?2,
 thread_mode='continue', created_at, updated_at, next_run_at, next_run_at IS NULL,
 last_run_status='running',
 CASE WHEN octet_length(schedule_json)<=?3 THEN CASE WHEN json_valid(schedule_json)
   THEN json_extract(schedule_json,'$.type')='once' END END
 FROM scheduled_tasks
 WHERE task_id=?1 OR (thread_id=?2 AND
  (project_id=(SELECT project_id FROM scheduled_tasks WHERE task_id=?1)
    OR (enabled=1 AND next_run_at IS NOT NULL)))";

pub(super) fn tasks<'a>(
    tx: &'a Transaction<'_>,
) -> Result<Option<rusqlite::Statement<'a>>, Unavailable> {
    if !available(
        tx,
        "scheduled_tasks",
        &[
            "task_id",
            "enabled",
            "thread_id",
            "thread_mode",
            "created_at",
            "updated_at",
            "next_run_at",
            "last_run_status",
            "schedule_json",
            "project_id",
        ],
    )? {
        return Ok(None);
    }
    Ok(Some(tx.prepare(TASKS)?))
}

struct Task {
    sender: bool,
    continues: bool,
    created: Millis,
    updated: Millis,
    next: Option<Millis>,
    running: bool,
    once: Option<bool>,
}

impl Task {
    fn read(row: &rusqlite::Row<'_>) -> Option<Self> {
        let flag = |i| match integer_column(row, i)? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        };
        let created = instant(text_column(row, 4))?;
        let updated = instant(text_column(row, 5))?;
        (updated >= created).then_some(())?;
        Some(Self {
            sender: flag(0)?,
            continues: flag(1)? && flag(2).unwrap_or(false) && flag(3)?,
            created,
            updated,
            next: if flag(7)? {
                None
            } else {
                Some(instant(text_column(row, 6))?)
            },
            running: flag(8)?,
            once: flag(9),
        })
    }
}

#[derive(Default)]
pub(super) struct Roster {
    tasks: Vec<Task>,
}

impl Roster {
    pub(super) fn read(
        stmt: Option<&mut rusqlite::Statement<'_>>,
        id: &str,
        thread: &str,
    ) -> Result<Self, Unavailable> {
        let mut roster = Self::default();
        if let Some(stmt) = stmt {
            let mut rows = stmt.query(rusqlite::params![id, thread, VALUE_BOUND])?;
            while let Some(row) = rows.next()? {
                let Some(task) = Task::read(row) else {
                    return Ok(Self::default());
                };
                roster.tasks.push(task);
            }
        }
        Ok(roster)
    }

    /// Reduce the roster to expiry cutoffs. Evaluate them later for both the
    /// captured TTL and the recommended TTL, never against the return time.
    pub(super) fn schedule(
        &self,
        at: Millis,
        rev: Revision,
        fresh: bool,
    ) -> Result<Option<T3Schedule>, &'static str> {
        if fresh && rev >= Revision::Reuse {
            return Ok(None);
        }
        let sender = self.tasks.iter().find(|t| t.sender).ok_or(MISSING)?;
        if sender.updated > at {
            return Err(CHANGED);
        }
        if sender.running {
            return Err(RUNNING);
        }
        if !sender.continues || (sender.next.is_none() && !sender.once.ok_or(MISSING)?) {
            return Ok(None);
        }
        let mut first = None;
        for task in self.tasks.iter().filter(|t| t.created <= at) {
            if task.updated > at {
                return Err(CHANGED);
            }
            if task.continues
                && let Some(next) = task.next
            {
                first = Some(first.map_or(next, |n: Millis| n.min(next)));
            }
        }
        let Some(first) = first else { return Ok(None) };
        if rev >= Revision::Reuse {
            return Ok(Some(T3Schedule {
                possible_before: first,
                certain_before: Some(first),
            }));
        }
        // Before 137283e, only a sender with its own next run could
        // compact. Before f4b9d9a, a warm peer did not stop it.
        Ok(Some(T3Schedule {
            possible_before: sender.next.unwrap_or(first),
            certain_before: (rev >= Revision::Scheduled && !fresh && sender.next.is_some())
                .then_some(first),
        }))
    }
}
