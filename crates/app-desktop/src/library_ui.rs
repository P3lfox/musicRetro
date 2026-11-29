//! Glue between the core library and the Library screen.
//!
//! - A `library-scan` thread opens the index, shows the cached albums
//!   right away, rescans the folders, and refreshes the list if anything
//!   changed.
//! - A `cover-loader` thread turns cached thumbnails into pixel buffers.
//!   Only covers near the selection are loaded; far ones are dropped again
//!   so memory stays flat no matter how big the library is.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use retro_core::config::AppPaths;
use retro_core::library::{Album, AlbumCover, Library};
use retro_core::metadata::{CoverCache, THUMB_SMALL};
use slint::{ComponentHandle, Image, Model, Rgba8Pixel, SharedPixelBuffer, VecModel, Weak};

use crate::{AlbumItem, AppWindow};

/// Covers kept loaded on each side of the selection.
const LOAD_RADIUS: usize = 10;
/// Loaded covers farther than this from the selection are released.
const KEEP_RADIUS: usize = 24;

struct CoverRequest {
    generation: u64,
    index: usize,
    cover: AlbumCover,
}

struct State {
    /// Bumped on every album list swap, so late covers for an old list
    /// are ignored.
    generation: u64,
    albums: Vec<Album>,
    model: Rc<VecModel<AlbumItem>>,
    /// Whether each row's cover was requested (and possibly delivered).
    requested: Vec<bool>,
    covers_tx: Sender<CoverRequest>,
    scanning: bool,
    folders: Vec<PathBuf>,
}

thread_local! {
    // Slint models are not `Send`; worker results reach this through
    // `invoke_from_event_loop`, which runs on the UI thread.
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// Starts scanning `folders` and wires the Library screen callbacks.
pub fn start(window: &AppWindow, paths: AppPaths, folders: Vec<PathBuf>) {
    let model = Rc::new(VecModel::<AlbumItem>::default());
    window.set_albums(model.clone().into());

    let (covers_tx, covers_rx) = mpsc::channel();
    spawn_cover_loader(
        window.as_weak(),
        CoverCache::new(&paths.cover_cache),
        covers_rx,
    );

    STATE.with(|s| {
        *s.borrow_mut() = Some(State {
            generation: 0,
            albums: Vec::new(),
            model,
            requested: Vec::new(),
            covers_tx,
            scanning: true,
            folders: folders.clone(),
        });
    });

    window.on_album_selection_changed(|index| {
        with_state(|state| state.load_covers_near(usize::try_from(index).unwrap_or(0)));
    });

    window.set_loading(true);
    update_empty_text(window, &folders, true);
    spawn_scan(window.as_weak(), paths, folders);
}

/// The album shown at `index` in the current list.
pub fn album_at(index: usize) -> Option<Album> {
    STATE.with(|s| {
        s.borrow()
            .as_ref()
            .and_then(|state| state.albums.get(index).cloned())
    })
}

fn with_state(f: impl FnOnce(&mut State)) {
    STATE.with(|s| {
        if let Some(state) = s.borrow_mut().as_mut() {
            f(state);
        }
    });
}

/// Runs `f` on the UI thread with the window and state, if both still exist.
fn post(weak: &Weak<AppWindow>, f: impl FnOnce(&AppWindow, &mut State) + Send + 'static) {
    let weak = weak.clone();
    let result = slint::invoke_from_event_loop(move || {
        let Some(window) = weak.upgrade() else { return };
        STATE.with(|s| {
            if let Some(state) = s.borrow_mut().as_mut() {
                f(&window, state);
            }
        });
    });
    if let Err(e) = result {
        eprintln!("library: UI event loop is gone: {e}");
    }
}

fn spawn_scan(weak: Weak<AppWindow>, paths: AppPaths, folders: Vec<PathBuf>) {
    let spawned = thread::Builder::new()
        .name("library-scan".into())
        .spawn(move || {
            let mut library = match Library::open(&paths.database, &paths.cover_cache) {
                Ok(lib) => lib,
                Err(e) => {
                    eprintln!("library: cannot open index: {e}");
                    post(&weak, |w, s| s.finish_scan(w));
                    return;
                }
            };
            // Show what the last run indexed before touching the disk.
            match library.albums() {
                Ok(albums) if !albums.is_empty() => {
                    post(&weak, move |w, s| s.set_albums(w, albums))
                }
                Ok(_) => {}
                Err(e) => eprintln!("library: cannot read index: {e}"),
            }

            match library.scan(&folders) {
                Ok(report) => {
                    for (path, err) in &report.failed {
                        eprintln!("library: skipped {}: {err}", path.display());
                    }
                    if report.changed() {
                        match library.albums() {
                            Ok(albums) => post(&weak, move |w, s| s.set_albums(w, albums)),
                            Err(e) => eprintln!("library: cannot read index: {e}"),
                        }
                    }
                }
                Err(e) => eprintln!("library: scan failed: {e}"),
            }
            post(&weak, |w, s| s.finish_scan(w));
        });
    if let Err(e) = spawned {
        eprintln!("library: cannot start scan thread: {e}");
    }
}

fn spawn_cover_loader(weak: Weak<AppWindow>, cache: CoverCache, rx: Receiver<CoverRequest>) {
    let spawned = thread::Builder::new()
        .name("cover-loader".into())
        .spawn(move || {
            for req in rx {
                let loaded = cache
                    .ensure(&req.cover.source, req.cover.key, &[THUMB_SMALL])
                    .and_then(|()| cache.load(req.cover.key, THUMB_SMALL));
                match loaded {
                    Ok(Some(img)) => {
                        let (w, h) = img.dimensions();
                        let buffer =
                            SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(img.as_raw(), w, h);
                        post(&weak, move |_, s| {
                            s.cover_loaded(req.generation, req.index, buffer)
                        });
                    }
                    Ok(None) => {}
                    Err(e) => eprintln!(
                        "library: cover for {}: {e}",
                        req.cover.source.path().display()
                    ),
                }
            }
        });
    if let Err(e) = spawned {
        eprintln!("library: cannot start cover thread: {e}");
    }
}

impl State {
    fn set_albums(&mut self, window: &AppWindow, albums: Vec<Album>) {
        // Keep the same album selected across a refresh when possible.
        let previous = usize::try_from(window.get_selected_album()).unwrap_or(0);
        let previous_id = self.albums.get(previous).map(|a| a.id);
        let selected = previous_id
            .and_then(|id| albums.iter().position(|a| a.id == id))
            .unwrap_or_else(|| previous.min(albums.len().saturating_sub(1)));

        self.generation += 1;
        self.requested = vec![false; albums.len()];
        self.model
            .set_vec(albums.iter().map(album_item).collect::<Vec<_>>());
        self.albums = albums;

        window.set_selected_album(i32::try_from(selected).unwrap_or(0));
        update_empty_text(window, &self.folders, self.scanning);
        self.load_covers_near(selected);
    }

    fn finish_scan(&mut self, window: &AppWindow) {
        self.scanning = false;
        window.set_loading(false);
        update_empty_text(window, &self.folders, false);
    }

    /// Requests covers around `selected` (nearest first) and releases
    /// covers that scrolled far away.
    fn load_covers_near(&mut self, selected: usize) {
        for (i, requested) in self.requested.iter_mut().enumerate() {
            if *requested && i.abs_diff(selected) > KEEP_RADIUS {
                *requested = false;
                if let Some(mut row) = self.model.row_data(i) {
                    row.cover = Image::default();
                    self.model.set_row_data(i, row);
                }
            }
        }

        for i in nearest_first(selected, LOAD_RADIUS, self.albums.len()) {
            if self.requested[i] {
                continue;
            }
            let Some(cover) = self.albums[i].cover.clone() else {
                continue;
            };
            self.requested[i] = true;
            let req = CoverRequest {
                generation: self.generation,
                index: i,
                cover,
            };
            if self.covers_tx.send(req).is_err() {
                eprintln!("library: cover loader stopped");
                return;
            }
        }
    }

    fn cover_loaded(
        &mut self,
        generation: u64,
        index: usize,
        buffer: SharedPixelBuffer<Rgba8Pixel>,
    ) {
        // Ignore covers for an old list or rows released meanwhile.
        if generation != self.generation || !self.requested.get(index).copied().unwrap_or(false) {
            return;
        }
        if let Some(mut row) = self.model.row_data(index) {
            row.cover = Image::from_rgba8(buffer);
            self.model.set_row_data(index, row);
        }
    }
}

fn update_empty_text(window: &AppWindow, folders: &[PathBuf], scanning: bool) {
    let text = if scanning {
        "Scanning library…".to_owned()
    } else if folders.is_empty() {
        "No music folder configured. Add one to config.toml.".to_owned()
    } else {
        let list: Vec<String> = folders.iter().map(|f| f.display().to_string()).collect();
        format!("No albums found in {}", list.join(", "))
    };
    window.set_library_empty_text(text.into());
}

fn album_item(album: &Album) -> AlbumItem {
    AlbumItem {
        title: album.title.as_str().into(),
        artist: album.artist.as_str().into(),
        details: album_details(album.year, album.track_count).into(),
        explicit: album.explicit,
        cover: Image::default(),
    }
}

/// "2001 · 15 TRACKS", "1 TRACK", ...
fn album_details(year: Option<u16>, tracks: u32) -> String {
    let count = if tracks == 1 {
        "1 TRACK".to_owned()
    } else {
        format!("{tracks} TRACKS")
    };
    match year {
        Some(y) => format!("{y} · {count}"),
        None => count,
    }
}

/// Indices within `radius` of `center` (clamped to `len`), closest first.
fn nearest_first(center: usize, radius: usize, len: usize) -> Vec<usize> {
    let mut out = Vec::new();
    if center < len {
        out.push(center);
    }
    for step in 1..=radius {
        if let Some(below) = center.checked_sub(step).filter(|&i| i < len) {
            out.push(below);
        }
        if center + step < len {
            out.push(center + step);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn details_include_year_when_known() {
        assert_eq!(album_details(Some(2001), 15), "2001 · 15 TRACKS");
        assert_eq!(album_details(None, 1), "1 TRACK");
    }

    #[test]
    fn nearest_first_alternates_outward_and_clamps() {
        assert_eq!(nearest_first(5, 2, 10), [5, 4, 6, 3, 7]);
        assert_eq!(nearest_first(0, 2, 10), [0, 1, 2]);
        assert_eq!(nearest_first(9, 2, 10), [9, 8, 7]);
        assert!(nearest_first(0, 3, 0).is_empty());
    }
}
