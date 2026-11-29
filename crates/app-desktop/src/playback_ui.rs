//! Glue between the UI (PLAY? prompt, Now Playing screen, media keys) and
//! the core player.
//!
//! The `Player` lives on a `player-events` thread that forwards engine
//! events to the UI; the UI keeps a cloneable controller to send commands.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use retro_core::config::AppPaths;
use retro_core::library::{Album, Library, Track};
use retro_core::metadata::{CoverCache, THUMB_LARGE};
use retro_core::player::info::format_clock;
use retro_core::player::{
    Command, PlaybackState, Player, PlayerController, PlayerEvent, RepeatMode,
};
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer, Weak};

use crate::media_keys::MediaKeys;
use crate::{AppWindow, NowPlaying, StackPhase, library_ui};

struct State {
    controller: PlayerController,
    /// Read-only index connection, opened on first use.
    library: Option<Library>,
    paths: AppPaths,
    album: Option<Album>,
    /// Tracks of the loaded album by path.
    tracks: HashMap<PathBuf, Track>,
    duration: Option<Duration>,
    shuffle: bool,
    repeat: RepeatMode,
    media: Option<MediaKeys>,
    /// 512 px thumbnail of the current album, for the OS media overlay.
    cover_file: Option<PathBuf>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.borrow_mut().as_mut().map(f))
}

/// Spawns the player and wires playback callbacks. Returns the controller
/// so `main` can shut playback down on exit.
pub fn start(window: &AppWindow, paths: AppPaths) -> anyhow::Result<PlayerController> {
    let player = Player::spawn()?;
    let controller = player.controller();
    spawn_event_forwarder(window.as_weak(), player)?;

    STATE.with(|s| {
        *s.borrow_mut() = Some(State {
            controller: controller.clone(),
            library: None,
            paths,
            album: None,
            tracks: HashMap::new(),
            duration: None,
            shuffle: false,
            repeat: RepeatMode::Off,
            media: None,
            cover_file: None,
        });
    });

    let weak = window.as_weak();
    window.on_play_album(move |index| {
        let Some(window) = weak.upgrade() else { return };
        let album = usize::try_from(index).ok().and_then(library_ui::album_at);
        let result = match album {
            Some(album) => with_state(|st| st.play_album(&window, album)).unwrap_or(Ok(())),
            None => Err(anyhow::anyhow!("no album at index {index}")),
        };
        if let Err(e) = result {
            eprintln!("playback: {e}");
            window.set_stack_phase(StackPhase::Prompt);
        }
    });

    wire_now_playing(window);
    Ok(controller)
}

/// Registers OS media keys; call once the window is visible.
pub fn enable_media_keys(window: &AppWindow) {
    with_state(|st| st.media = MediaKeys::new(window, st.controller.clone()));
}

fn wire_now_playing(window: &AppWindow) {
    let np = window.global::<NowPlaying>();
    let send = |command: Command| {
        with_state(|st| {
            if st.controller.send(command).is_err() {
                eprintln!("playback: player stopped");
            }
        });
    };

    np.on_toggle_pause(move || send(Command::TogglePause));
    np.on_next(move || send(Command::Next));
    np.on_previous(move || send(Command::Previous));

    np.on_seek_to(move |fraction| {
        with_state(|st| {
            if let Some(total) = st.duration {
                let to = total.mul_f32(fraction.clamp(0.0, 1.0));
                let _ = st.controller.send(Command::Seek(to));
            }
        });
    });
    np.on_seek_by(move |delta_ms| {
        with_state(|st| {
            let now = st.controller.position();
            let by = Duration::from_millis(u64::from(delta_ms.unsigned_abs()));
            let to = if delta_ms >= 0 {
                now + by
            } else {
                now.saturating_sub(by)
            };
            let _ = st.controller.send(Command::Seek(to));
        });
    });

    let weak = window.as_weak();
    np.on_set_volume(move |volume| {
        let volume = volume.clamp(0.0, 1.0);
        send(Command::SetVolume(volume));
        if let Some(w) = weak.upgrade() {
            w.global::<NowPlaying>().set_volume(volume);
        }
    });

    let weak = window.as_weak();
    np.on_toggle_shuffle(move || {
        let on = with_state(|st| {
            st.shuffle = !st.shuffle;
            let _ = st.controller.send(Command::SetShuffle(st.shuffle));
            st.shuffle
        });
        if let (Some(on), Some(w)) = (on, weak.upgrade()) {
            w.global::<NowPlaying>().set_shuffle(on);
        }
    });

    let weak = window.as_weak();
    np.on_cycle_repeat(move || {
        let mode = with_state(|st| {
            st.repeat = next_repeat(st.repeat);
            let _ = st.controller.send(Command::SetRepeat(st.repeat));
            st.repeat
        });
        if let (Some(mode), Some(w)) = (mode, weak.upgrade()) {
            w.global::<NowPlaying>().set_repeat(repeat_code(mode));
        }
    });

    let weak = window.as_weak();
    np.on_tick(move || {
        if let Some(w) = weak.upgrade() {
            refresh_position(&w);
        }
    });
}

impl State {
    fn play_album(&mut self, window: &AppWindow, album: Album) -> anyhow::Result<()> {
        if self.library.is_none() {
            self.library = Some(Library::open(
                &self.paths.database,
                &self.paths.cover_cache,
            )?);
        }
        let library = self
            .library
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("library unavailable"))?;
        let tracks = library.tracks(album.id)?;
        anyhow::ensure!(!tracks.is_empty(), "album {} has no tracks", album.title);

        let paths: Vec<PathBuf> = tracks.iter().map(|t| t.path.clone()).collect();
        self.tracks = tracks.into_iter().map(|t| (t.path.clone(), t)).collect();
        self.controller.send(Command::Load(paths))?;

        let np = window.global::<NowPlaying>();
        np.set_album(album.title.as_str().into());
        np.set_cover(Image::default());
        self.cover_file = None;
        if let Some(cover) = album.cover.clone() {
            let cache = CoverCache::new(&self.paths.cover_cache);
            self.cover_file = Some(cache.thumbnail_path(cover.key, THUMB_LARGE));
            load_large_cover(window.as_weak(), cache, cover);
        }
        self.album = Some(album);
        Ok(())
    }
}

/// Decodes the 512 px thumbnail off the UI thread.
fn load_large_cover(
    weak: Weak<AppWindow>,
    cache: CoverCache,
    cover: retro_core::library::AlbumCover,
) {
    let spawned = thread::Builder::new()
        .name("cover-large".into())
        .spawn(move || {
            let loaded = cache
                .ensure(&cover.source, cover.key, &[THUMB_LARGE])
                .and_then(|()| cache.load(cover.key, THUMB_LARGE));
            match loaded {
                Ok(Some(img)) => {
                    let (w, h) = img.dimensions();
                    let buffer =
                        SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(img.as_raw(), w, h);
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(window) = weak.upgrade() {
                            window
                                .global::<NowPlaying>()
                                .set_cover(Image::from_rgba8(buffer));
                        }
                    });
                }
                Ok(None) => {}
                Err(e) => eprintln!("playback: cover: {e}"),
            }
        });
    if let Err(e) = spawned {
        eprintln!("playback: cannot start cover thread: {e}");
    }
}

fn spawn_event_forwarder(weak: Weak<AppWindow>, player: Player) -> anyhow::Result<()> {
    thread::Builder::new()
        .name("player-events".into())
        .spawn(move || {
            // Ends when the engine stops (Shutdown) and drops its sender;
            // dropping `player` then joins the engine thread.
            while let Ok(event) = player.events().recv() {
                let weak = weak.clone();
                let posted = slint::invoke_from_event_loop(move || {
                    if let Some(window) = weak.upgrade() {
                        on_event(&window, event);
                    }
                });
                if posted.is_err() {
                    break;
                }
            }
        })?;
    Ok(())
}

fn on_event(window: &AppWindow, event: PlayerEvent) {
    let np = window.global::<NowPlaying>();
    match event {
        PlayerEvent::TrackStarted { path, info, .. } => {
            let track = with_state(|st| {
                st.duration = info.duration;
                st.tracks.get(&path).cloned()
            })
            .flatten();
            let (title, artist) = match &track {
                Some(t) => (t.title.clone(), t.artist.clone()),
                None => (path.display().to_string(), String::new()),
            };
            np.set_title(title.as_str().into());
            np.set_artist(artist.as_str().into());
            np.set_tech(info.summary().into());
            np.set_total(info.duration.map_or("--:--".into(), format_clock).into());
            np.set_elapsed(format_clock(Duration::ZERO).into());
            np.set_progress(0.0);
            window.set_now_playing(format!("{title} — {artist}").into());

            with_state(|st| {
                let album = st
                    .album
                    .as_ref()
                    .map_or("", |a| a.title.as_str())
                    .to_owned();
                let cover = st.cover_file.clone();
                if let Some(media) = st.media.as_mut() {
                    media.set_track(&title, &artist, &album, cover.as_deref(), info.duration);
                }
            });

            if window.get_stack_phase() == StackPhase::Starting {
                window.invoke_show_now_playing();
            }
        }
        PlayerEvent::StateChanged(state) => {
            np.set_playing(state == PlaybackState::Playing);
            refresh_position(window);
            with_state(|st| {
                let position = st.controller.position();
                let playing = match state {
                    PlaybackState::Playing => Some(true),
                    PlaybackState::Paused => Some(false),
                    PlaybackState::Stopped => None,
                };
                if let Some(media) = st.media.as_mut() {
                    media.set_state(playing, position);
                }
            });
        }
        PlayerEvent::Seeked(_) => refresh_position(window),
        PlayerEvent::QueueEnded => {
            np.set_playing(false);
            window.set_now_playing("".into());
            if window.get_stack_phase() == StackPhase::Starting {
                // Nothing in the album could be played.
                window.set_stack_phase(StackPhase::Prompt);
            }
        }
        PlayerEvent::OutputLost { message } => {
            np.set_playing(false);
            np.set_tech(format!("output lost: {message}").into());
        }
        PlayerEvent::TrackError { path, message } => {
            eprintln!("playback: skipped {}: {message}", path.display());
        }
    }
}

/// Updates elapsed time and the progress bar from the device position.
fn refresh_position(window: &AppWindow) {
    let Some((position, duration)) = with_state(|st| (st.controller.position(), st.duration))
    else {
        return;
    };
    let np = window.global::<NowPlaying>();
    let elapsed = format_clock(position);
    if np.get_elapsed() != elapsed.as_str() {
        np.set_elapsed(elapsed.into());
    }
    np.set_progress(progress_fraction(position, duration));
}

fn progress_fraction(position: Duration, duration: Option<Duration>) -> f32 {
    match duration {
        Some(total) if !total.is_zero() => {
            (position.as_secs_f64() / total.as_secs_f64()).clamp(0.0, 1.0) as f32
        }
        _ => 0.0,
    }
}

/// Off → All → One → Off.
fn next_repeat(mode: RepeatMode) -> RepeatMode {
    match mode {
        RepeatMode::Off => RepeatMode::All,
        RepeatMode::All => RepeatMode::One,
        RepeatMode::One => RepeatMode::Off,
    }
}

/// Encoding used by the `NowPlaying.repeat` property.
fn repeat_code(mode: RepeatMode) -> i32 {
    match mode {
        RepeatMode::Off => 0,
        RepeatMode::All => 1,
        RepeatMode::One => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeat_cycles_off_all_one() {
        assert_eq!(next_repeat(RepeatMode::Off), RepeatMode::All);
        assert_eq!(next_repeat(RepeatMode::All), RepeatMode::One);
        assert_eq!(next_repeat(RepeatMode::One), RepeatMode::Off);
        assert_eq!(repeat_code(RepeatMode::One), 2);
    }

    #[test]
    fn progress_is_clamped_and_safe_without_duration() {
        let s = Duration::from_secs;
        assert_eq!(progress_fraction(s(30), Some(s(120))), 0.25);
        assert_eq!(progress_fraction(s(200), Some(s(120))), 1.0);
        assert_eq!(progress_fraction(s(5), None), 0.0);
        assert_eq!(progress_fraction(s(5), Some(Duration::ZERO)), 0.0);
    }
}
