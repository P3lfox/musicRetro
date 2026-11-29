//! Local music library: folder scanning and the SQLite index.
//!
//! Tracks are grouped into albums by (album artist, album title). A scan
//! only re-reads files whose size or modification time changed.

mod error;
mod scan;
mod schema;

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, Row, params};

use crate::metadata::{CoverCache, CoverSource};

pub use error::{LibraryError, Result};
pub use scan::ScanReport;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumCover {
    pub source: CoverSource,
    /// Thumbnail cache key (see [`CoverSource::cache_key`]).
    pub key: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Album {
    pub id: i64,
    pub title: String,
    pub artist: String,
    pub year: Option<u16>,
    /// True if any track is flagged explicit.
    pub explicit: bool,
    pub track_count: u32,
    pub cover: Option<AlbumCover>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Track {
    pub id: i64,
    pub path: PathBuf,
    pub title: String,
    pub artist: String,
    pub track_no: Option<u32>,
    pub disc_no: Option<u32>,
    pub duration: Duration,
    pub explicit: bool,
}

pub struct Library {
    conn: Connection,
    covers: CoverCache,
}

impl Library {
    /// Opens (creating if needed) the index at `db_path`; thumbnails are
    /// cached under `cover_dir`.
    pub fn open(db_path: &Path, cover_dir: impl Into<PathBuf>) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| LibraryError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        Self::with_connection(Connection::open(db_path)?, cover_dir)
    }

    /// A throwaway index, for tests and tools.
    pub fn open_in_memory(cover_dir: impl Into<PathBuf>) -> Result<Self> {
        Self::with_connection(Connection::open_in_memory()?, cover_dir)
    }

    fn with_connection(conn: Connection, cover_dir: impl Into<PathBuf>) -> Result<Self> {
        schema::init(&conn)?;
        Ok(Self {
            conn,
            covers: CoverCache::new(cover_dir),
        })
    }

    pub fn covers(&self) -> &CoverCache {
        &self.covers
    }

    /// All albums, sorted by artist, then year, then title.
    pub fn albums(&self) -> Result<Vec<Album>> {
        let mut stmt = self.conn.prepare(
            "SELECT a.id, a.title, a.artist, a.year, a.explicit,
                    a.cover_kind, a.cover_path, a.cover_key,
                    (SELECT COUNT(*) FROM tracks t WHERE t.album_id = a.id)
             FROM albums a
             ORDER BY a.artist COLLATE NOCASE, a.year, a.title COLLATE NOCASE",
        )?;
        let rows = stmt.query_map([], album_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Tracks of one album in disc/track order.
    pub fn tracks(&self, album_id: i64) -> Result<Vec<Track>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, path, title, artist, track_no, disc_no, duration_ms, explicit
             FROM tracks WHERE album_id = ?1
             ORDER BY COALESCE(disc_no, 1), track_no IS NULL, track_no, path",
        )?;
        let rows = stmt.query_map(params![album_id], |r| {
            Ok(Track {
                id: r.get(0)?,
                path: PathBuf::from(r.get::<_, String>(1)?),
                title: r.get(2)?,
                artist: r.get(3)?,
                track_no: r.get(4)?,
                disc_no: r.get(5)?,
                duration: Duration::from_millis(r.get::<_, i64>(6)?.max(0) as u64),
                explicit: r.get(7)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

fn album_from_row(r: &Row<'_>) -> rusqlite::Result<Album> {
    let kind: Option<String> = r.get(5)?;
    let path: Option<String> = r.get(6)?;
    let key: Option<i64> = r.get(7)?;
    let cover = match (kind.as_deref(), path, key) {
        (Some(kind), Some(path), Some(key)) => {
            let path = PathBuf::from(path);
            let source = if kind == scan::COVER_EMBEDDED {
                CoverSource::Embedded(path)
            } else {
                CoverSource::File(path)
            };
            // SQLite integers are signed; the key is stored bit-for-bit.
            Some(AlbumCover {
                source,
                key: key as u64,
            })
        }
        _ => None,
    };
    Ok(Album {
        id: r.get(0)?,
        title: r.get(1)?,
        artist: r.get(2)?,
        year: r.get(3)?,
        explicit: r.get(4)?,
        track_count: r.get(8)?,
        cover,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{TempDir, write_jpeg, write_wav};
    use lofty::config::WriteOptions;
    use lofty::prelude::*;
    use lofty::tag::{Tag, TagType};

    struct Song<'a> {
        title: &'a str,
        artist: &'a str,
        album: &'a str,
        track: u32,
        explicit: bool,
    }

    fn write_song(path: &Path, song: &Song<'_>) {
        write_wav(path, 4_410);
        let mut tag = Tag::new(TagType::Id3v2);
        tag.set_title(song.title.into());
        tag.set_artist(song.artist.into());
        tag.set_album(song.album.into());
        tag.set_track(song.track);
        if song.explicit {
            tag.insert_text(ItemKey::ParentalAdvisory, "1".into());
        }
        tag.save_to_path(path, WriteOptions::default())
            .expect("write tag");
    }

    /// Two albums: "Alpha" (2 tracks, folder cover, one explicit track)
    /// and "Beta" (1 track, no cover).
    fn fixture(root: &Path) {
        let a = root.join("Alpha");
        write_song(
            &a.join("02.wav"),
            &Song {
                title: "Two",
                artist: "Zed",
                album: "Alpha",
                track: 2,
                explicit: true,
            },
        );
        write_song(
            &a.join("01.wav"),
            &Song {
                title: "One",
                artist: "Zed",
                album: "Alpha",
                track: 1,
                explicit: false,
            },
        );
        write_jpeg(&a.join("cover.jpg"), 300, [10, 20, 30]);
        write_song(
            &root.join("Beta/01.wav"),
            &Song {
                title: "Solo",
                artist: "Ann",
                album: "Beta",
                track: 1,
                explicit: false,
            },
        );
    }

    fn open(dir: &TempDir) -> Library {
        Library::open(
            &dir.path().join("db/library.sqlite"),
            dir.path().join("covers"),
        )
        .expect("open library")
    }

    #[test]
    fn scan_indexes_albums_with_tracks_and_covers() {
        let dir = TempDir::new("lib-scan");
        let root = dir.path().join("music");
        fixture(&root);
        let mut lib = open(&dir);

        let report = lib.scan(std::slice::from_ref(&root)).expect("scan");
        assert_eq!(report.added, 3);
        assert!(report.failed.is_empty(), "{:?}", report.failed);

        let albums = lib.albums().expect("albums");
        let names: Vec<_> = albums
            .iter()
            .map(|a| (a.artist.as_str(), a.title.as_str()))
            .collect();
        // Sorted by artist.
        assert_eq!(names, [("Ann", "Beta"), ("Zed", "Alpha")]);

        let alpha = &albums[1];
        assert_eq!(alpha.track_count, 2);
        assert!(alpha.explicit);
        assert!(!albums[0].explicit);
        assert_eq!(albums[0].cover, None);

        let cover = alpha.cover.as_ref().expect("alpha cover");
        assert_eq!(
            cover.source,
            CoverSource::File(root.join("Alpha/cover.jpg"))
        );
        let thumb = lib
            .covers()
            .load(cover.key, crate::metadata::THUMB_SMALL)
            .expect("load");
        assert_eq!(thumb.map(|t| t.dimensions()), Some((256, 256)));

        let tracks = lib.tracks(alpha.id).expect("tracks");
        let titles: Vec<_> = tracks.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(titles, ["One", "Two"]);
        assert_eq!(tracks[0].path, root.join("Alpha/01.wav"));
        assert!(tracks[1].explicit);
    }

    #[test]
    fn rescan_without_changes_reads_nothing() {
        let dir = TempDir::new("lib-rescan");
        let root = dir.path().join("music");
        fixture(&root);
        let mut lib = open(&dir);
        lib.scan(std::slice::from_ref(&root)).expect("scan");

        let report = lib.scan(std::slice::from_ref(&root)).expect("rescan");
        assert_eq!(report.unchanged, 3);
        assert!(!report.changed());
    }

    #[test]
    fn concurrent_first_open_creates_the_schema_once() {
        let dir = TempDir::new("lib-concurrent");
        let db = dir.path().join("library.sqlite");
        let covers = dir.path().join("covers");
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let (db, covers) = (db.clone(), covers.clone());
                std::thread::spawn(move || Library::open(&db, covers).map(|_| ()))
            })
            .collect();
        for h in handles {
            h.join().expect("thread").expect("open");
        }
    }

    #[test]
    fn index_persists_across_reopen() {
        let dir = TempDir::new("lib-persist");
        let root = dir.path().join("music");
        fixture(&root);
        open(&dir).scan(std::slice::from_ref(&root)).expect("scan");

        let lib = open(&dir);
        assert_eq!(lib.albums().expect("albums").len(), 2);
    }

    #[test]
    fn rescan_picks_up_edits_and_deletions() {
        let dir = TempDir::new("lib-changes");
        let root = dir.path().join("music");
        fixture(&root);
        let mut lib = open(&dir);
        lib.scan(std::slice::from_ref(&root)).expect("scan");

        // Retag a track (size changes) and delete the only Beta track.
        write_song(
            &root.join("Alpha/01.wav"),
            &Song {
                title: "One (Remaster)",
                artist: "Zed",
                album: "Alpha",
                track: 1,
                explicit: false,
            },
        );
        std::fs::remove_file(root.join("Beta/01.wav")).expect("remove");

        let report = lib.scan(std::slice::from_ref(&root)).expect("rescan");
        assert_eq!(
            (report.updated, report.removed, report.unchanged),
            (1, 1, 1)
        );

        let albums = lib.albums().expect("albums");
        assert_eq!(albums.len(), 1, "empty album must be dropped");
        let titles: Vec<_> = lib
            .tracks(albums[0].id)
            .expect("tracks")
            .into_iter()
            .map(|t| t.title)
            .collect();
        assert_eq!(titles, ["One (Remaster)", "Two"]);
        assert!(albums[0].cover.is_some(), "cover survives a rescan");
    }

    #[test]
    fn removed_root_is_pruned() {
        let dir = TempDir::new("lib-prune");
        let root = dir.path().join("music");
        fixture(&root);
        let mut lib = open(&dir);
        lib.scan(std::slice::from_ref(&root)).expect("scan");

        let report = lib.scan(&[]).expect("scan no roots");
        assert_eq!(report.removed, 3);
        assert!(lib.albums().expect("albums").is_empty());
    }

    #[test]
    fn unreadable_files_are_reported_not_fatal() {
        let dir = TempDir::new("lib-broken");
        let root = dir.path().join("music");
        fixture(&root);
        std::fs::write(root.join("Beta/broken.flac"), b"garbage").expect("write");
        let mut lib = open(&dir);

        let report = lib.scan(std::slice::from_ref(&root)).expect("scan");
        assert_eq!(report.added, 3);
        assert_eq!(report.failed.len(), 1);
        assert_eq!(report.failed[0].0, root.join("Beta/broken.flac"));
    }

    #[test]
    fn untagged_files_group_by_folder_name() {
        let dir = TempDir::new("lib-untagged");
        let root = dir.path().join("music");
        write_wav(&root.join("Loose Folder/a.wav"), 100);
        write_wav(&root.join("Loose Folder/b.wav"), 100);
        let mut lib = open(&dir);
        lib.scan(std::slice::from_ref(&root)).expect("scan");

        let albums = lib.albums().expect("albums");
        assert_eq!(albums.len(), 1);
        assert_eq!(albums[0].title, "Loose Folder");
        assert_eq!(albums[0].artist, crate::metadata::tags::UNKNOWN_ARTIST);
        assert_eq!(albums[0].track_count, 2);
    }
}
