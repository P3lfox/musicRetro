use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum MetadataError {
    #[error("cannot read tags of {path}: {source}")]
    Tags {
        path: PathBuf,
        #[source]
        source: lofty::error::FileParseError,
    },
    #[error("{0} has no embedded picture")]
    NoPicture(PathBuf),
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid cover image: {0}")]
    Image(#[from] image::ImageError),
}

pub type Result<T> = std::result::Result<T, MetadataError>;
