//! Scans folders into a library index and prints the albums.
//!
//! ```text
//! cargo run --release -p retro-core --example scan -- <folder>...
//! ```
//!
//! Without folders, uses `config.toml` (or the OS music folder). The index
//! and thumbnails go to the app's normal data/cache locations.

use std::path::PathBuf;
use std::time::Instant;

use retro_core::config::{AppPaths, Config};
use retro_core::library::Library;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let paths = AppPaths::detect().ok_or("cannot locate the user's data folders")?;
    let args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let folders = if args.is_empty() {
        Config::load(&paths.config_file)?.library_folders(dirs::audio_dir())
    } else {
        args
    };

    let mut lib = Library::open(&paths.database, &paths.cover_cache)?;
    let started = Instant::now();
    let report = lib.scan(&folders)?;
    println!(
        "scanned {folders:?} in {:.2?}: +{} ~{} -{} ={}",
        started.elapsed(),
        report.added,
        report.updated,
        report.removed,
        report.unchanged
    );
    for (path, err) in &report.failed {
        println!("  ! {}: {err}", path.display());
    }
    for album in lib.albums()? {
        println!(
            "{} — {}{} ({}, {} tracks, cover: {})",
            album.artist,
            album.title,
            if album.explicit { " [E]" } else { "" },
            album.year.map_or("?".into(), |y| y.to_string()),
            album.track_count,
            album
                .cover
                .as_ref()
                .map_or("none".into(), |c| format!("{:?}", c.source)),
        );
    }
    Ok(())
}
