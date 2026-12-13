//! Read-only snapshots of live harness databases.

use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, ErrorCode, OpenFlags, Transaction, config::DbConfig, limits::Limit};

use crate::safe::ScanError;

/// Read one consistent snapshot. Transaction drop also rolls back on a reader error.
pub(crate) fn snapshot<T, E: From<rusqlite::Error>>(
    path: &Path,
    busy: Duration,
    bound: Option<i32>,
    read: impl FnOnce(&Transaction<'_>) -> Result<T, E>,
) -> Result<T, E> {
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(busy)?;
    if let Some(bound) = bound {
        db.set_limit(Limit::SQLITE_LIMIT_LENGTH, bound)?;
    }
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    db.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF;")?;
    let tx = db.transaction()?;
    let result = read(&tx)?;
    tx.rollback()?;
    Ok(result)
}

/// Require a stored table before querying a known schema.
pub(crate) fn has_table(tx: &Transaction<'_>, table: &str) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name=?1 AND type='table')",
        [table],
        |r| r.get(0),
    )
}

/// Native databases whose read failures stop the scan.
pub(crate) enum Store {
    OpenCode,
    Antigravity,
}

impl Store {
    /// Wait briefly for a writer, bounding even rows SQLite loads to extract a single field.
    pub(crate) fn read<T>(
        self,
        file: &str,
        read: impl FnOnce(&Transaction<'_>) -> rusqlite::Result<T>,
    ) -> Result<T, ScanError> {
        // OpenCode stores whole replies and tool output in a row. Real ones reach several MiB.
        const VALUE_BOUND: i32 = 256 << 20;
        snapshot(
            Path::new(file),
            Duration::from_secs(5),
            Some(VALUE_BOUND),
            read,
        )
        .map_err(|error| {
            // Never include database-controlled SQLite messages.
            let name = match self {
                Self::OpenCode => "OpenCode database",
                Self::Antigravity => "Antigravity conversation summaries",
            };
            let reason = match error.sqlite_error_code() {
                Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => match self {
                    Self::OpenCode => format!("{name} is locked"),
                    Self::Antigravity => format!("{name} are locked"),
                },
                Some(ErrorCode::TooBig) if matches!(self, Self::OpenCode) => {
                    format!("{name} holds a value over 256 MiB")
                }
                Some(ErrorCode::NotADatabase) if matches!(self, Self::OpenCode) => {
                    format!("{name} is not a SQLite database")
                }
                Some(_) => format!("cannot read {name}"),
                None if matches!(error, rusqlite::Error::InvalidQuery) => {
                    format!("cannot read {name}")
                }
                None => format!("unexpected {name} shape"),
            };
            crate::discovery::error(&reason, file, 0)
        })
    }
}
