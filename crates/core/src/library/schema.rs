//! SQLite schema. Bump [`VERSION`] and add a migration step when it changes.

use std::time::Duration;

use rusqlite::{Connection, ErrorCode};

use super::error::Result;

pub const VERSION: i64 = 1;

const V1: &str = "
CREATE TABLE albums (
    id            INTEGER PRIMARY KEY,
    artist        TEXT    NOT NULL,
    title         TEXT    NOT NULL,
    folder        TEXT    NOT NULL,
    year          INTEGER,
    explicit      INTEGER NOT NULL DEFAULT 0,
    cover_kind    TEXT,
    cover_path    TEXT,
    cover_key     INTEGER,
    cover_checked INTEGER NOT NULL DEFAULT 0,
    UNIQUE (artist, title)
);
CREATE TABLE tracks (
    id          INTEGER PRIMARY KEY,
    album_id    INTEGER NOT NULL REFERENCES albums (id),
    path        TEXT    NOT NULL UNIQUE,
    root        TEXT    NOT NULL,
    mtime_ns    INTEGER NOT NULL,
    size        INTEGER NOT NULL,
    title       TEXT    NOT NULL,
    artist      TEXT    NOT NULL,
    track_no    INTEGER,
    disc_no     INTEGER,
    year        INTEGER,
    duration_ms INTEGER NOT NULL,
    explicit    INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX tracks_album ON tracks (album_id);
CREATE INDEX tracks_root ON tracks (root);
";

/// How long a connection waits for another one holding the write lock.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Creates or upgrades the schema and sets connection pragmas.
pub fn init(conn: &Connection) -> Result<()> {
    conn.busy_timeout(BUSY_TIMEOUT)?;
    conn.pragma_update(None, "foreign_keys", true)?;

    // Several connections (UI, scan thread) may open a fresh database at
    // once; the write lock makes exactly one of them create the schema.
    conn.execute_batch("BEGIN IMMEDIATE")?;
    let migrated = migrate(conn);
    conn.execute_batch(if migrated.is_ok() {
        "COMMIT"
    } else {
        "ROLLBACK"
    })?;
    migrated?;

    enable_wal(conn)?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    Ok(())
}

/// Switches to WAL so the UI can read while a scan writes. Changing the
/// journal mode needs an exclusive lock and SQLite does not run the busy
/// handler for it, so contention (only possible on the very first open,
/// since the mode is persistent) is retried briefly.
fn enable_wal(conn: &Connection) -> Result<()> {
    const ATTEMPTS: u32 = 100;
    for attempt in 1.. {
        let mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
        // In-memory databases cannot use WAL and do not need it.
        if mode.eq_ignore_ascii_case("wal") || mode.eq_ignore_ascii_case("memory") {
            return Ok(());
        }
        match conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get::<_, String>(0)) {
            Ok(_) => return Ok(()),
            Err(e) if is_busy(&e) && attempt < ATTEMPTS => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn is_busy(e: &rusqlite::Error) -> bool {
    matches!(
        e.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

fn migrate(conn: &Connection) -> Result<()> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version < 1 {
        conn.execute_batch(V1)?;
    }
    conn.pragma_update(None, "user_version", VERSION)?;
    Ok(())
}
