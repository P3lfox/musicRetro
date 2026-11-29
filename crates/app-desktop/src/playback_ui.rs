//! Glue between the PLAY? prompt and the core player.
//!
//! The `Player` lives on a `player-events` thread that forwards engine
//! events to the UI; the UI keeps a cloneable controller to send commands.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::thread;

use retro_core::config::AppPaths;
use retro_core::library::{Library, Track};
use retro_core::player::{Command, Player, PlayerController, PlayerEvent};
use slint::{ComponentHandle, Weak};

use crate::{AppWindow, StackPhase, library_ui};

struct State {
    controller: PlayerController,
    /// Read-only index connection, opened on first use.
    library: Option<Library>,
    paths: AppPaths,
    /// "Title — Artist" for each path of the loaded queue.
    labels: HashMap<PathBuf, String>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// Spawns the player and wires the `play-album` callback. Returns the
/// controller so `main` can shut playback down on exit.
pub fn start(window: &AppWindow, paths: AppPaths) -> anyhow::Result<PlayerController> {
    let player = Player::spawn()?;
    let controller = player.controller();
    spawn_event_forwarder(window.as_weak(), player)?;

    STATE.with(|s| {
        *s.borrow_mut() = Some(State {
            controller: controller.clone(),
            library: None,
            paths,
            labels: HashMap::new(),
        });
    });

    let weak = window.as_weak();
    window.on_play_album(move |index| {
        let Some(window) = weak.upgrade() else { return };
        let started = usize::try_from(index)
            .ok()
            .and_then(library_ui::album_at)
            .map(|album| STATE.with(|s| s.borrow_mut().as_mut().map(|st| st.play_album(album.id))));
        match started {
            Some(Some(Ok(()))) => {}
            Some(Some(Err(e))) => {
                eprintln!("playback: {e}");
                window.set_stack_phase(StackPhase::Prompt);
            }
            _ => window.set_stack_phase(StackPhase::Prompt),
        }
    });
    Ok(controller)
}

impl State {
    fn play_album(&mut self, album_id: i64) -> anyhow::Result<()> {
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
        let tracks = library.tracks(album_id)?;
        anyhow::ensure!(!tracks.is_empty(), "album {album_id} has no tracks");
        self.labels = tracks
            .iter()
            .map(|t| (t.path.clone(), track_label(t)))
            .collect();
        let paths = tracks.into_iter().map(|t| t.path).collect();
        self.controller.send(Command::Load(paths))?;
        Ok(())
    }
}

fn track_label(track: &Track) -> String {
    format!("{} — {}", track.title, track.artist)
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
    match event {
        PlayerEvent::TrackStarted { path, info, .. } => {
            let label = STATE.with(|s| {
                s.borrow()
                    .as_ref()
                    .and_then(|st| st.labels.get(&path).cloned())
            });
            let label = label.unwrap_or_else(|| path.display().to_string());
            window.set_now_playing(format!("{label}   {}", info.summary()).into());
            if window.get_stack_phase() == StackPhase::Starting {
                window.invoke_show_library();
            }
        }
        PlayerEvent::QueueEnded => {
            window.set_now_playing("".into());
            if window.get_stack_phase() == StackPhase::Starting {
                // Nothing in the album could be played.
                window.set_stack_phase(StackPhase::Prompt);
            }
        }
        PlayerEvent::OutputLost { message } => {
            window.set_now_playing(format!("output lost: {message}").into());
        }
        PlayerEvent::TrackError { path, message } => {
            eprintln!("playback: skipped {}: {message}", path.display());
        }
        PlayerEvent::StateChanged(_) | PlayerEvent::Seeked(_) => {}
    }
}
