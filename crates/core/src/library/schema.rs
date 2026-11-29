//! SQLite schema. Bump [`VERSION`] and add a migration step when it changes.

use rusqlite::Connection;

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

/// Creates or upgrades the schema and sets connection pragmas.
pub fn init(conn: &Connection) -> Result<()> {
    conn.pragma_update(None, "foreign_keys", true)?;
    // WAL lets the UI read while a scan writes on another connection.
    // In-memory databases report "memory"; the value is irrelevant there.
    let _mode: String = conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get(0))?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;

    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version < 1 {
        conn.execute_batch(V1)?;
    }
    conn.pragma_update(None, "user_version", VERSION)?;
    Ok(())
}
