//! Incremental folder scan into the SQLite index.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use rusqlite::{OptionalExtension, Transaction, params};
use walkdir::WalkDir;

use super::Library;
use super::error::{LibraryError, Result};
use crate::metadata::{
    CoverSource, THUMB_LARGE, THUMB_SMALL, TrackTags, find_cover, is_audio_file, read_tags,
};

pub(super) const COVER_EMBEDDED: &str = "embedded";
const COVER_FILE: &str = "file";

/// What a scan changed. `failed` lists files or covers that could not be
/// read; they are skipped, never fatal.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ScanReport {
    pub added: usize,
    pub updated: usize,
    pub removed: usize,
    pub unchanged: usize,
    pub failed: Vec<(PathBuf, String)>,
}

impl ScanReport {
    /// True when the album list may differ from before the scan.
    pub fn changed(&self) -> bool {
        self.added + self.updated + self.removed > 0
    }
}

/// Size and modification time; a change in either means "re-read tags".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    mtime_ns: i64,
    size: i64,
}

impl Library {
    /// Scans `roots` recursively, updating the index. Tracks under roots
    /// no longer listed are dropped. Covers of new or changed albums are
    /// resolved and their thumbnails built.
    pub fn scan(&mut self, roots: &[PathBuf]) -> Result<ScanReport> {
        let mut report = ScanReport::default();
        let roots: Vec<String> = roots.iter().map(|r| utf8(r)).collect::<Result<_>>()?;

        let tx = self.conn.transaction()?;
        report.removed += prune_unlisted_roots(&tx, &roots)?;
        for root in &roots {
            scan_root(&tx, root, &mut report)?;
        }
        tx.execute(
            "DELETE FROM albums WHERE id NOT IN (SELECT DISTINCT album_id FROM tracks)",
            [],
        )?;
        tx.execute_batch(
            "UPDATE albums SET
                year = (SELECT MIN(t.year) FROM tracks t WHERE t.album_id = albums.id),
                explicit = EXISTS (SELECT 1 FROM tracks t WHERE t.album_id = albums.id AND t.explicit)
             WHERE cover_checked = 0;",
        )?;
        tx.commit()?;

        self.resolve_pending_covers(&mut report)?;
        Ok(report)
    }

    /// Finds covers for albums flagged by the scan and builds thumbnails.
    fn resolve_pending_covers(&mut self, report: &mut ScanReport) -> Result<()> {
        let pending: Vec<(i64, String, String)> = {
            let mut stmt = self.conn.prepare(
                "SELECT a.id, a.folder,
                        (SELECT t.path FROM tracks t WHERE t.album_id = a.id
                         ORDER BY COALESCE(t.disc_no, 1), t.track_no IS NULL, t.track_no, t.path
                         LIMIT 1)
                 FROM albums a WHERE a.cover_checked = 0",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };

        for (album_id, folder, first_track) in pending {
            let cover = find_cover(Path::new(&first_track), Path::new(&folder));
            let stored = match cover {
                Some(source) => match self.build_thumbnails(&source) {
                    Ok(key) => Some((source, key)),
                    Err(e) => {
                        report
                            .failed
                            .push((source.path().to_path_buf(), e.to_string()));
                        None
                    }
                },
                None => None,
            };
            let (kind, path, key) = match &stored {
                Some((CoverSource::Embedded(p), key)) => {
                    (Some(COVER_EMBEDDED), Some(utf8(p)?), Some(*key as i64))
                }
                Some((CoverSource::File(p), key)) => {
                    (Some(COVER_FILE), Some(utf8(p)?), Some(*key as i64))
                }
                None => (None, None, None),
            };
            self.conn.execute(
                "UPDATE albums SET cover_kind = ?2, cover_path = ?3, cover_key = ?4, cover_checked = 1
                 WHERE id = ?1",
                params![album_id, kind, path, key],
            )?;
        }
        Ok(())
    }

    fn build_thumbnails(&self, source: &CoverSource) -> crate::metadata::Result<u64> {
        let key = source.cache_key()?;
        self.covers
            .ensure(source, key, &[THUMB_SMALL, THUMB_LARGE])?;
        Ok(key)
    }
}

fn prune_unlisted_roots(tx: &Transaction<'_>, roots: &[String]) -> Result<usize> {
    let known: Vec<String> = {
        let mut stmt = tx.prepare("SELECT DISTINCT root FROM tracks")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let mut removed = 0;
    for root in known.iter().filter(|k| !roots.contains(k)) {
        removed += tx.execute("DELETE FROM tracks WHERE root = ?1", params![root])?;
    }
    Ok(removed)
}

fn scan_root(tx: &Transaction<'_>, root: &str, report: &mut ScanReport) -> Result<()> {
    // path -> (track id, album id, stamp) of what the index has today.
    let mut known: HashMap<String, (i64, i64, Stamp)> = {
        let mut stmt =
            tx.prepare("SELECT path, id, album_id, mtime_ns, size FROM tracks WHERE root = ?1")?;
        let rows = stmt.query_map(params![root], |r| {
            let stamp = Stamp {
                mtime_ns: r.get(3)?,
                size: r.get(4)?,
            };
            Ok((r.get::<_, String>(0)?, (r.get(1)?, r.get(2)?, stamp)))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };

    for entry in WalkDir::new(root).follow_links(true) {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                let path = e
                    .path()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| PathBuf::from(root));
                report.failed.push((path, e.to_string()));
                continue;
            }
        };
        if !entry.file_type().is_file() || !is_audio_file(entry.path()) {
            continue;
        }
        let path = entry.path();
        let Some(path_str) = path.to_str() else {
            report
                .failed
                .push((path.to_path_buf(), "path is not valid UTF-8".into()));
            continue;
        };
        let stamp = match stamp_of(path) {
            Ok(s) => s,
            Err(e) => {
                report.failed.push((path.to_path_buf(), e.to_string()));
                continue;
            }
        };

        let previous = known.remove(path_str);
        if let Some((_, _, old)) = previous
            && old == stamp
        {
            report.unchanged += 1;
            continue;
        }
        let tags = match read_tags(path) {
            Ok(t) => t,
            Err(e) => {
                report.failed.push((path.to_path_buf(), e.to_string()));
                // A file that became unreadable leaves the index.
                if let Some((id, album_id, _)) = previous {
                    delete_track(tx, id, album_id)?;
                    report.removed += 1;
                }
                continue;
            }
        };
        let folder = path.parent().map_or(root, |p| p.to_str().unwrap_or(root));
        let album_id = album_for(tx, &tags, folder)?;
        upsert_track(tx, path_str, root, stamp, &tags, album_id)?;
        if let Some((_, old_album, _)) = previous {
            mark_album_dirty(tx, old_album)?;
            report.updated += 1;
        } else {
            report.added += 1;
        }
    }

    // Whatever is still in `known` was not found on disk.
    for (id, album_id, _) in known.into_values() {
        delete_track(tx, id, album_id)?;
        report.removed += 1;
    }
    Ok(())
}

fn stamp_of(path: &Path) -> std::io::Result<Stamp> {
    let meta = std::fs::metadata(path)?;
    let mtime_ns = meta
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX));
    Ok(Stamp {
        mtime_ns,
        size: i64::try_from(meta.len()).unwrap_or(i64::MAX),
    })
}

/// Returns the album id for the track's (album artist, album), creating
/// it if needed, and flags it for cover/aggregate refresh.
fn album_for(tx: &Transaction<'_>, tags: &TrackTags, folder: &str) -> Result<i64> {
    let existing: Option<i64> = tx
        .query_row(
            "SELECT id FROM albums WHERE artist = ?1 AND title = ?2",
            params![tags.album_artist, tags.album],
            |r| r.get(0),
        )
        .optional()?;
    let id = match existing {
        Some(id) => id,
        None => {
            tx.execute(
                "INSERT INTO albums (artist, title, folder) VALUES (?1, ?2, ?3)",
                params![tags.album_artist, tags.album, folder],
            )?;
            tx.last_insert_rowid()
        }
    };
    tx.execute(
        "UPDATE albums SET cover_checked = 0, folder = ?2 WHERE id = ?1",
        params![id, folder],
    )?;
    Ok(id)
}

fn upsert_track(
    tx: &Transaction<'_>,
    path: &str,
    root: &str,
    stamp: Stamp,
    tags: &TrackTags,
    album_id: i64,
) -> Result<()> {
    let duration_ms = i64::try_from(tags.duration.as_millis()).unwrap_or(i64::MAX);
    tx.execute(
        "INSERT INTO tracks (album_id, path, root, mtime_ns, size, title, artist,
                             track_no, disc_no, year, duration_ms, explicit)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT (path) DO UPDATE SET
            album_id = excluded.album_id, root = excluded.root,
            mtime_ns = excluded.mtime_ns, size = excluded.size,
            title = excluded.title, artist = excluded.artist,
            track_no = excluded.track_no, disc_no = excluded.disc_no,
            year = excluded.year, duration_ms = excluded.duration_ms, explicit = excluded.explicit",
        params![
            album_id,
            path,
            root,
            stamp.mtime_ns,
            stamp.size,
            tags.title,
            tags.artist,
            tags.track_no,
            tags.disc_no,
            tags.year,
            duration_ms,
            tags.explicit
        ],
    )?;
    Ok(())
}

fn delete_track(tx: &Transaction<'_>, id: i64, album_id: i64) -> Result<()> {
    tx.execute("DELETE FROM tracks WHERE id = ?1", params![id])?;
    mark_album_dirty(tx, album_id)
}

fn mark_album_dirty(tx: &Transaction<'_>, album_id: i64) -> Result<()> {
    tx.execute(
        "UPDATE albums SET cover_checked = 0 WHERE id = ?1",
        params![album_id],
    )?;
    Ok(())
}

fn utf8(path: &Path) -> Result<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| LibraryError::NonUtf8Path(path.to_path_buf()))
}
