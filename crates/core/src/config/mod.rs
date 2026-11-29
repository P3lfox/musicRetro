//! User settings (`config.toml`) and per-user data locations.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const APP_DIR: &str = "reproductor-retro";

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid config file {path}: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },
    #[error("cannot serialize config: {0}")]
    Serialize(#[from] toml::ser::Error),
}

pub type Result<T> = std::result::Result<T, ConfigError>;

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub library: LibraryConfig,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LibraryConfig {
    /// Folders to index. Empty means "the OS music folder".
    pub folders: Vec<PathBuf>,
}

impl Config {
    /// Reads `path`; a missing file yields the defaults.
    pub fn load(path: &Path) -> Result<Self> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(source) => {
                return Err(ConfigError::Io {
                    path: path.to_path_buf(),
                    source,
                });
            }
        };
        toml::from_str(&text).map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            source,
        })
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let io_err = |source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(io_err)?;
        }
        std::fs::write(path, toml::to_string(self)?).map_err(io_err)
    }

    /// Configured folders, or `default` (normally [`dirs::audio_dir`])
    /// when none are set.
    pub fn library_folders(&self, default: Option<PathBuf>) -> Vec<PathBuf> {
        if self.library.folders.is_empty() {
            default.into_iter().collect()
        } else {
            self.library.folders.clone()
        }
    }
}

/// Where the app keeps its files on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    pub config_file: PathBuf,
    pub database: PathBuf,
    pub cover_cache: PathBuf,
}

impl AppPaths {
    /// Standard per-user locations (XDG on Linux, `%APPDATA%` /
    /// `%LOCALAPPDATA%` on Windows). `None` if the OS reports no home.
    pub fn detect() -> Option<Self> {
        Some(Self::under(
            &dirs::config_dir()?,
            &dirs::data_dir()?,
            &dirs::cache_dir()?,
        ))
    }

    pub fn under(config: &Path, data: &Path, cache: &Path) -> Self {
        Self {
            config_file: config.join(APP_DIR).join("config.toml"),
            database: data.join(APP_DIR).join("library.sqlite"),
            cover_cache: cache.join(APP_DIR).join("covers"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;

    #[test]
    fn missing_file_gives_defaults() {
        let dir = TempDir::new("cfg-missing");
        let cfg = Config::load(&dir.path().join("config.toml")).expect("load");
        assert_eq!(cfg, Config::default());
    }

    #[test]
    fn save_and_load_round_trip() {
        let dir = TempDir::new("cfg-roundtrip");
        let path = dir.path().join("nested/config.toml");
        let cfg = Config {
            library: LibraryConfig {
                folders: vec![PathBuf::from("/music/a"), PathBuf::from("/music/b")],
            },
        };
        cfg.save(&path).expect("save");
        assert_eq!(Config::load(&path).expect("load"), cfg);
    }

    #[test]
    fn hand_written_file_parses() {
        let dir = TempDir::new("cfg-hand");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[library]\nfolders = [\"/home/me/Music\"]\n").expect("write");
        let cfg = Config::load(&path).expect("load");
        assert_eq!(cfg.library.folders, [PathBuf::from("/home/me/Music")]);
    }

    #[test]
    fn invalid_file_is_a_parse_error() {
        let dir = TempDir::new("cfg-bad");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[library\nfolders = 3").expect("write");
        assert!(matches!(
            Config::load(&path),
            Err(ConfigError::Parse { .. })
        ));
    }

    #[test]
    fn empty_folder_list_falls_back_to_default() {
        let cfg = Config::default();
        let default = PathBuf::from("/home/me/Music");
        assert_eq!(cfg.library_folders(Some(default.clone())), [default]);
        assert!(cfg.library_folders(None).is_empty());

        let set = Config {
            library: LibraryConfig {
                folders: vec![PathBuf::from("/x")],
            },
        };
        assert_eq!(
            set.library_folders(Some(PathBuf::from("/y"))),
            [PathBuf::from("/x")]
        );
    }

    #[test]
    fn app_paths_live_under_an_app_folder() {
        let p = AppPaths::under(Path::new("/c"), Path::new("/d"), Path::new("/k"));
        assert_eq!(p.config_file, Path::new("/c/reproductor-retro/config.toml"));
        assert_eq!(p.database, Path::new("/d/reproductor-retro/library.sqlite"));
        assert_eq!(p.cover_cache, Path::new("/k/reproductor-retro/covers"));
    }
}
