//! Track tags (`lofty`), cover lookup, and the thumbnail cache.

pub mod cover;
mod error;
pub mod tags;

pub use cover::{CoverCache, CoverSource, THUMB_LARGE, THUMB_SMALL, find_cover};
pub use error::{MetadataError, Result};
pub use tags::{TrackTags, is_audio_file, read_tags};
