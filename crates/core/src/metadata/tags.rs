//! Track tags read with `lofty`, with fallbacks for untagged files.

use std::path::Path;
use std::time::Duration;

use lofty::config::ParseOptions;
use lofty::prelude::*;
use lofty::probe::Probe;
use lofty::tag::Tag;

use super::error::{MetadataError, Result};

/// File extensions the library indexes (lowercase).
pub const AUDIO_EXTENSIONS: &[&str] = &["flac", "mp3", "m4a", "aac", "ogg", "oga", "wav"];

pub const UNKNOWN_ARTIST: &str = "Unknown Artist";

/// True when `path` has an extension the player can decode.
pub fn is_audio_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| AUDIO_EXTENSIONS.iter().any(|a| e.eq_ignore_ascii_case(a)))
}

/// Tags of one track, with every display field already filled in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackTags {
    pub title: String,
    pub artist: String,
    pub album: String,
    /// Album artist, falling back to the track artist.
    pub album_artist: String,
    pub track_no: Option<u32>,
    pub disc_no: Option<u32>,
    pub year: Option<u16>,
    pub duration: Duration,
    pub explicit: bool,
}

/// Tag values as found in the file, before fallbacks.
#[derive(Debug, Default, Clone)]
pub struct RawTags {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub track_no: Option<u32>,
    pub disc_no: Option<u32>,
    pub year: Option<u16>,
    pub duration: Duration,
    /// iTunes-style advisory (`ITUNESADVISORY`, `rtng`): 1 = explicit.
    pub advisory: Option<String>,
    /// Free-form `RATING` comment some stores write ("Explicit"/"Clean").
    pub rating: Option<String>,
}

/// Reads tags and duration without loading embedded pictures.
pub fn read_tags(path: &Path) -> Result<TrackTags> {
    let file = Probe::open(path)
        .and_then(|p| p.options(ParseOptions::new().read_cover_art(false)).read())
        .map_err(|source| MetadataError::Tags {
            path: path.to_path_buf(),
            source,
        })?;

    let mut raw = RawTags {
        duration: file.properties().duration(),
        ..RawTags::default()
    };
    if let Some(tag) = file.primary_tag().or_else(|| file.first_tag()) {
        fill_raw(&mut raw, tag);
    }
    Ok(resolve(raw, path))
}

fn fill_raw(raw: &mut RawTags, tag: &Tag) {
    let text = |s: Option<std::borrow::Cow<'_, str>>| s.map(|s| s.trim().to_owned());
    raw.title = text(tag.title());
    raw.artist = text(tag.artist());
    raw.album = text(tag.album());
    raw.album_artist = tag
        .get_string(ItemKey::AlbumArtist)
        .map(|s| s.trim().to_owned());
    raw.track_no = tag.track();
    raw.disc_no = tag.disk();
    raw.year = tag.date().map(|d| d.year);
    raw.advisory = tag.get_string(ItemKey::ParentalAdvisory).map(str::to_owned);
    // Vorbis `RATING` is mapped to the popularimeter key by lofty.
    raw.rating = tag.get_string(ItemKey::Popularimeter).map(str::to_owned);
}

/// Applies display fallbacks: file name for the title, folder name for
/// the album, and the track artist for a missing album artist.
pub fn resolve(raw: RawTags, path: &Path) -> TrackTags {
    let non_empty = |s: Option<String>| s.filter(|s| !s.is_empty());

    let title = non_empty(raw.title).unwrap_or_else(|| {
        path.file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    let artist = non_empty(raw.artist).unwrap_or_else(|| UNKNOWN_ARTIST.to_owned());
    let album = non_empty(raw.album).unwrap_or_else(|| {
        path.parent()
            .and_then(|p| p.file_name())
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    let album_artist = non_empty(raw.album_artist).unwrap_or_else(|| artist.clone());
    let explicit = is_explicit(raw.advisory.as_deref(), raw.rating.as_deref());

    TrackTags {
        title,
        artist,
        album,
        album_artist,
        track_no: raw.track_no,
        disc_no: raw.disc_no,
        year: raw.year,
        duration: raw.duration,
        explicit,
    }
}

/// Explicit-content flag from the advisory code or a textual rating.
pub fn is_explicit(advisory: Option<&str>, rating: Option<&str>) -> bool {
    // iTunes advisory: 1 or 4 = explicit, 2 = clean, 0 = none.
    let by_code = advisory.is_some_and(|a| matches!(a.trim(), "1" | "4"));
    let by_text = rating.is_some_and(|r| r.trim().eq_ignore_ascii_case("explicit"));
    by_code || by_text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{TempDir, write_wav};
    use lofty::config::WriteOptions;
    use lofty::tag::TagType;
    use std::path::PathBuf;

    #[test]
    fn recognises_audio_extensions_case_insensitively() {
        assert!(is_audio_file(Path::new("a/01 Song.FLAC")));
        assert!(is_audio_file(Path::new("song.mp3")));
        assert!(!is_audio_file(Path::new("cover.jpg")));
        assert!(!is_audio_file(Path::new("01. Song.lrc")));
        assert!(!is_audio_file(Path::new("no_extension")));
    }

    #[test]
    fn untagged_file_falls_back_to_file_and_folder_names() {
        let path = PathBuf::from("/music/My Album/03. Track.flac");
        let tags = resolve(RawTags::default(), &path);
        assert_eq!(tags.title, "03. Track");
        assert_eq!(tags.album, "My Album");
        assert_eq!(tags.artist, UNKNOWN_ARTIST);
        assert_eq!(tags.album_artist, UNKNOWN_ARTIST);
        assert!(!tags.explicit);
    }

    #[test]
    fn empty_tags_count_as_missing() {
        let raw = RawTags {
            title: Some(String::new()),
            artist: Some("Band".into()),
            album_artist: Some(String::new()),
            ..RawTags::default()
        };
        let tags = resolve(raw, Path::new("/m/A/x.flac"));
        assert_eq!(tags.title, "x");
        assert_eq!(tags.album_artist, "Band");
    }

    #[test]
    fn album_artist_overrides_track_artist() {
        let raw = RawTags {
            artist: Some("Daddy Yankee feat. Randy".into()),
            album_artist: Some("Daddy Yankee".into()),
            ..RawTags::default()
        };
        let tags = resolve(raw, Path::new("/m/A/x.flac"));
        assert_eq!(tags.artist, "Daddy Yankee feat. Randy");
        assert_eq!(tags.album_artist, "Daddy Yankee");
    }

    #[test]
    fn explicit_flag_from_advisory_or_rating() {
        assert!(is_explicit(Some("1"), None));
        assert!(is_explicit(Some("4"), None));
        assert!(!is_explicit(Some("2"), None));
        assert!(is_explicit(None, Some("Explicit")));
        assert!(is_explicit(None, Some(" explicit ")));
        assert!(!is_explicit(None, Some("Clean")));
        assert!(!is_explicit(None, None));
    }

    #[test]
    fn reads_tags_written_to_a_file() {
        let dir = TempDir::new("tags");
        let path = dir.path().join("Album/song.wav");
        write_wav(&path, 44_100);

        let mut tag = Tag::new(TagType::Id3v2);
        tag.set_title("Song".into());
        tag.set_artist("Artist".into());
        tag.set_album("Album Title".into());
        tag.set_track(7);
        tag.insert_text(ItemKey::ParentalAdvisory, "1".into());
        tag.save_to_path(&path, WriteOptions::default())
            .expect("write tag");

        let tags = read_tags(&path).expect("read tags");
        assert_eq!(tags.title, "Song");
        assert_eq!(tags.artist, "Artist");
        assert_eq!(tags.album, "Album Title");
        assert_eq!(tags.track_no, Some(7));
        assert!(tags.explicit);
        let secs = tags.duration.as_secs_f64();
        assert!((secs - 1.0).abs() < 0.05, "duration was {secs}");
    }

    #[test]
    fn unreadable_file_is_an_error() {
        let dir = TempDir::new("tags-bad");
        let path = dir.path().join("broken.flac");
        std::fs::write(&path, b"not audio").expect("write");
        assert!(matches!(read_tags(&path), Err(MetadataError::Tags { .. })));
    }
}
