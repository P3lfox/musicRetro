//! Album cover lookup and the on-disk thumbnail cache.
//!
//! Covers come from the first track's embedded picture, then from an
//! image file in the album folder. Originals are decoded once to build
//! fixed-size JPEG thumbnails; the UI only ever loads thumbnails.

use std::fs;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use image::RgbaImage;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use lofty::config::ParseOptions;
use lofty::picture::PictureType;
use lofty::prelude::*;
use lofty::probe::Probe;

use super::error::{MetadataError, Result};

/// Thumbnail edge used by list views.
pub const THUMB_SMALL: u32 = 256;
/// Thumbnail edge used by large views (now playing, album stack).
pub const THUMB_LARGE: u32 = 512;

const JPEG_QUALITY: u8 = 88;

/// File names (without extension) recognised as album art, by priority.
const COVER_NAMES: &[&str] = &["cover", "folder", "front", "album"];
const COVER_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png"];

/// Where an album's cover image lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoverSource {
    /// Picture embedded in this audio file.
    Embedded(PathBuf),
    /// Standalone image file next to the tracks.
    File(PathBuf),
}

impl CoverSource {
    pub fn path(&self) -> &Path {
        match self {
            Self::Embedded(p) | Self::File(p) => p,
        }
    }

    /// Stable cache key from the source path, size, and modification
    /// time, so an edited cover gets new thumbnails.
    pub fn cache_key(&self) -> Result<u64> {
        let path = self.path();
        let meta = fs::metadata(path).map_err(|source| MetadataError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        let kind: &[u8] = match self {
            Self::Embedded(_) => b"e",
            Self::File(_) => b"f",
        };
        let mut h = Fnv1a::new();
        h.write(kind);
        h.write(path.as_os_str().as_encoded_bytes());
        h.write(&meta.len().to_le_bytes());
        h.write(&mtime.to_le_bytes());
        Ok(h.finish())
    }

    /// Reads the encoded image bytes.
    pub fn read_bytes(&self) -> Result<Vec<u8>> {
        match self {
            Self::File(p) => fs::read(p).map_err(|source| MetadataError::Io {
                path: p.clone(),
                source,
            }),
            Self::Embedded(p) => {
                embedded_picture(p)?.ok_or_else(|| MetadataError::NoPicture(p.clone()))
            }
        }
    }
}

/// Finds the cover for an album: the first track's embedded picture,
/// then a `cover`/`folder`/`front`/`album` image in `folder`.
pub fn find_cover(first_track: &Path, folder: &Path) -> Option<CoverSource> {
    if matches!(embedded_picture(first_track), Ok(Some(_))) {
        return Some(CoverSource::Embedded(first_track.to_path_buf()));
    }
    find_folder_image(folder).map(CoverSource::File)
}

/// Returns the front cover (or any picture) embedded in `track`.
fn embedded_picture(track: &Path) -> Result<Option<Vec<u8>>> {
    let file = Probe::open(track)
        .and_then(|p| p.options(ParseOptions::new().read_cover_art(true)).read())
        .map_err(|source| MetadataError::Tags {
            path: track.to_path_buf(),
            source,
        })?;
    let Some(tag) = file.primary_tag().or_else(|| file.first_tag()) else {
        return Ok(None);
    };
    let pictures = tag.pictures();
    let picture = pictures
        .iter()
        .find(|p| p.pic_type() == PictureType::CoverFront)
        .or_else(|| pictures.first());
    Ok(picture.map(|p| p.data().to_vec()))
}

fn find_folder_image(folder: &Path) -> Option<PathBuf> {
    let entries: Vec<PathBuf> = fs::read_dir(folder)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file())
        .collect();
    let matches = |p: &Path, name: &str| {
        let stem = p.file_stem().and_then(|s| s.to_str());
        let ext = p.extension().and_then(|s| s.to_str());
        stem.is_some_and(|s| s.eq_ignore_ascii_case(name))
            && ext.is_some_and(|e| COVER_EXTENSIONS.iter().any(|c| e.eq_ignore_ascii_case(c)))
    };
    COVER_NAMES
        .iter()
        .find_map(|name| entries.iter().find(|p| matches(p, name)).cloned())
}

/// Directory of square JPEG thumbnails named `<key>_<size>.jpg`.
#[derive(Debug, Clone)]
pub struct CoverCache {
    dir: PathBuf,
}

impl CoverCache {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn thumbnail_path(&self, key: u64, size: u32) -> PathBuf {
        self.dir.join(format!("{key:016x}_{size}.jpg"))
    }

    /// Builds any missing thumbnails of `sizes` for `source`, decoding the
    /// original at most once.
    pub fn ensure(&self, source: &CoverSource, key: u64, sizes: &[u32]) -> Result<()> {
        let missing: Vec<u32> = sizes
            .iter()
            .copied()
            .filter(|&s| !self.thumbnail_path(key, s).is_file())
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        fs::create_dir_all(&self.dir).map_err(|source| MetadataError::Io {
            path: self.dir.clone(),
            source,
        })?;
        let original = image::load_from_memory(&source.read_bytes()?)?;
        for size in missing {
            let thumb = original
                .resize_to_fill(size, size, FilterType::Triangle)
                .to_rgb8();
            self.write_atomically(&self.thumbnail_path(key, size), &thumb)?;
        }
        Ok(())
    }

    /// Loads a cached thumbnail as RGBA, or `None` if it was never built.
    pub fn load(&self, key: u64, size: u32) -> Result<Option<RgbaImage>> {
        let path = self.thumbnail_path(key, size);
        if !path.is_file() {
            return Ok(None);
        }
        Ok(Some(image::open(&path)?.to_rgba8()))
    }

    /// Writes to a temp file and renames, so a concurrent reader never
    /// sees a half-written thumbnail.
    fn write_atomically(&self, path: &Path, img: &image::RgbImage) -> Result<()> {
        let tmp = path.with_extension(format!("tmp{}", std::process::id()));
        let io_err = |source| MetadataError::Io {
            path: tmp.clone(),
            source,
        };
        let file = fs::File::create(&tmp).map_err(io_err)?;
        let encoder = JpegEncoder::new_with_quality(BufWriter::new(file), JPEG_QUALITY);
        img.write_with_encoder(encoder)?;
        fs::rename(&tmp, path).map_err(|source| MetadataError::Io {
            path: path.to_path_buf(),
            source,
        })
    }
}

/// 64-bit FNV-1a: tiny and stable across Rust versions (unlike
/// `DefaultHasher`), so cache file names survive toolchain upgrades.
struct Fnv1a(u64);

impl Fnv1a {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
        // Separator so ("ab","c") and ("a","bc") differ.
        self.0 ^= 0xff;
        self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{TempDir, png_bytes, write_jpeg, write_wav};
    use lofty::config::WriteOptions;
    use lofty::picture::{MimeType, Picture};
    use lofty::tag::{Tag, TagType};

    fn embed_picture(track: &Path, png: Vec<u8>) {
        let mut tag = Tag::new(TagType::Id3v2);
        tag.push_picture(
            Picture::unchecked(png)
                .pic_type(PictureType::CoverFront)
                .mime_type(MimeType::Png)
                .build(),
        );
        tag.save_to_path(track, WriteOptions::default())
            .expect("write picture");
    }

    #[test]
    fn fnv_is_stable_and_separates_fields() {
        let hash = |parts: &[&[u8]]| {
            let mut h = Fnv1a::new();
            parts.iter().for_each(|p| h.write(p));
            h.finish()
        };
        assert_eq!(hash(&[b"abc"]), hash(&[b"abc"]));
        assert_ne!(hash(&[b"ab", b"c"]), hash(&[b"a", b"bc"]));
    }

    #[test]
    fn folder_image_is_found_case_insensitively_by_priority() {
        let dir = TempDir::new("cover-folder");
        let track = dir.path().join("01.wav");
        write_wav(&track, 100);
        write_jpeg(&dir.path().join("Front.JPG"), 8, [0, 0, 255]);
        write_jpeg(&dir.path().join("folder.jpg"), 8, [0, 255, 0]);

        let found = find_cover(&track, dir.path());
        assert_eq!(
            found,
            Some(CoverSource::File(dir.path().join("folder.jpg")))
        );
    }

    #[test]
    fn embedded_picture_wins_over_folder_image() {
        let dir = TempDir::new("cover-embedded");
        let track = dir.path().join("01.wav");
        write_wav(&track, 100);
        embed_picture(&track, png_bytes(8, [255, 0, 0]));
        write_jpeg(&dir.path().join("cover.jpg"), 8, [0, 255, 0]);

        let found = find_cover(&track, dir.path()).expect("cover");
        assert_eq!(found, CoverSource::Embedded(track.clone()));
        let bytes = found.read_bytes().expect("bytes");
        let img = image::load_from_memory(&bytes).expect("decode").to_rgb8();
        assert_eq!(img.get_pixel(0, 0).0, [255, 0, 0]);
    }

    #[test]
    fn no_cover_when_nothing_is_available() {
        let dir = TempDir::new("cover-none");
        let track = dir.path().join("01.wav");
        write_wav(&track, 100);
        write_jpeg(&dir.path().join("back.jpg"), 8, [0, 0, 0]);
        assert_eq!(find_cover(&track, dir.path()), None);
    }

    #[test]
    fn thumbnails_are_square_cached_and_reused() {
        let dir = TempDir::new("cover-cache");
        let image = dir.path().join("cover.jpg");
        write_jpeg(&image, 600, [200, 100, 50]);
        let source = CoverSource::File(image);
        let key = source.cache_key().expect("key");
        let cache = CoverCache::new(dir.path().join("cache"));

        assert!(cache.load(key, THUMB_SMALL).expect("load").is_none());
        cache
            .ensure(&source, key, &[THUMB_SMALL, THUMB_LARGE])
            .expect("ensure");
        let small = cache.load(key, THUMB_SMALL).expect("load").expect("small");
        assert_eq!(small.dimensions(), (THUMB_SMALL, THUMB_SMALL));
        let large = cache.load(key, THUMB_LARGE).expect("load").expect("large");
        assert_eq!(large.dimensions(), (THUMB_LARGE, THUMB_LARGE));

        // A second ensure must not touch the existing files.
        let path = cache.thumbnail_path(key, THUMB_SMALL);
        let before = fs::metadata(&path)
            .and_then(|m| m.modified())
            .expect("mtime");
        cache
            .ensure(&source, key, &[THUMB_SMALL])
            .expect("ensure again");
        let after = fs::metadata(&path)
            .and_then(|m| m.modified())
            .expect("mtime");
        assert_eq!(before, after);
    }

    #[test]
    fn edited_cover_gets_a_new_key() {
        let dir = TempDir::new("cover-key");
        let image = dir.path().join("cover.jpg");
        write_jpeg(&image, 16, [1, 2, 3]);
        let source = CoverSource::File(image.clone());
        let first = source.cache_key().expect("key");
        write_jpeg(&image, 32, [1, 2, 3]);
        assert_ne!(first, source.cache_key().expect("key"));
    }
}
