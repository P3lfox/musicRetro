//! OS media integration via `souvlaki`: hardware media keys and the
//! system's "now playing" overlay (SMTC on Windows, MPRIS on Linux).
//!
//! Events arrive on a backend thread and go straight to the player
//! controller; the UI learns about the result from normal player events.

use std::path::Path;
use std::time::Duration;

use retro_core::player::{Command, PlayerController};
use souvlaki::{
    MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig,
    SeekDirection,
};

use crate::AppWindow;

/// Step for "seek forward/backward" requests that carry no amount.
const SEEK_STEP: Duration = Duration::from_secs(10);

pub struct MediaKeys {
    controls: MediaControls,
}

impl MediaKeys {
    /// Registers with the OS. Must run after the window is shown (Windows
    /// needs its native handle). Returns `None` if the platform refuses.
    pub fn new(window: &AppWindow, controller: PlayerController) -> Option<Self> {
        let config = PlatformConfig {
            display_name: "Reproductor Retro",
            dbus_name: "reproductor_retro",
            hwnd: native_window_handle(window),
        };
        let mut controls = match MediaControls::new(config) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("media keys unavailable: {e:?}");
                return None;
            }
        };
        let attached = controls.attach(move |event| {
            if let Some(command) = command_for(&event, controller.position())
                && controller.send(command).is_err()
            {
                eprintln!("media keys: player stopped");
            }
        });
        if let Err(e) = attached {
            eprintln!("media keys unavailable: {e:?}");
            return None;
        }
        Some(Self { controls })
    }

    pub fn set_track(
        &mut self,
        title: &str,
        artist: &str,
        album: &str,
        cover: Option<&Path>,
        duration: Option<Duration>,
    ) {
        let cover_url = cover.map(|p| format!("file://{}", p.display()));
        let result = self.controls.set_metadata(MediaMetadata {
            title: Some(title),
            artist: Some(artist),
            album: Some(album),
            cover_url: cover_url.as_deref(),
            duration,
        });
        if let Err(e) = result {
            eprintln!("media keys: cannot publish metadata: {e:?}");
        }
    }

    pub fn set_state(&mut self, playing: Option<bool>, position: Duration) {
        let progress = Some(MediaPosition(position));
        let playback = match playing {
            Some(true) => MediaPlayback::Playing { progress },
            Some(false) => MediaPlayback::Paused { progress },
            None => MediaPlayback::Stopped,
        };
        if let Err(e) = self.controls.set_playback(playback) {
            eprintln!("media keys: cannot publish state: {e:?}");
        }
    }
}

/// Maps an OS media request to a player command.
fn command_for(event: &MediaControlEvent, position: Duration) -> Option<Command> {
    let seek = |dir: &SeekDirection, by: Duration| {
        Command::Seek(match dir {
            SeekDirection::Forward => position + by,
            SeekDirection::Backward => position.saturating_sub(by),
        })
    };
    Some(match event {
        MediaControlEvent::Play => Command::Play,
        MediaControlEvent::Pause => Command::Pause,
        MediaControlEvent::Toggle => Command::TogglePause,
        MediaControlEvent::Next => Command::Next,
        MediaControlEvent::Previous => Command::Previous,
        MediaControlEvent::Stop => Command::Stop,
        MediaControlEvent::Seek(dir) => seek(dir, SEEK_STEP),
        MediaControlEvent::SeekBy(dir, by) => seek(dir, *by),
        MediaControlEvent::SetPosition(MediaPosition(to)) => Command::Seek(*to),
        _ => return None,
    })
}

#[cfg(windows)]
fn native_window_handle(window: &AppWindow) -> Option<*mut std::ffi::c_void> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use slint::ComponentHandle;

    let handle = window.window().window_handle();
    match handle.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get() as *mut std::ffi::c_void),
        _ => None,
    }
}

#[cfg(not(windows))]
fn native_window_handle(_window: &AppWindow) -> Option<*mut std::ffi::c_void> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: Duration = Duration::from_secs(30);

    #[test]
    fn transport_events_map_to_commands() {
        assert!(matches!(
            command_for(&MediaControlEvent::Toggle, AT),
            Some(Command::TogglePause)
        ));
        assert!(matches!(
            command_for(&MediaControlEvent::Next, AT),
            Some(Command::Next)
        ));
        assert!(matches!(
            command_for(&MediaControlEvent::Previous, AT),
            Some(Command::Previous)
        ));
        assert!(matches!(
            command_for(&MediaControlEvent::Play, AT),
            Some(Command::Play)
        ));
        assert!(matches!(
            command_for(&MediaControlEvent::Pause, AT),
            Some(Command::Pause)
        ));
    }

    #[test]
    fn seeks_are_relative_to_position_and_never_negative() {
        let fwd = command_for(&MediaControlEvent::Seek(SeekDirection::Forward), AT);
        assert!(matches!(fwd, Some(Command::Seek(d)) if d == Duration::from_secs(40)));
        let back = command_for(
            &MediaControlEvent::SeekBy(SeekDirection::Backward, Duration::from_secs(90)),
            AT,
        );
        assert!(matches!(back, Some(Command::Seek(d)) if d == Duration::ZERO));
        let to = command_for(
            &MediaControlEvent::SetPosition(MediaPosition(Duration::from_secs(5))),
            AT,
        );
        assert!(matches!(to, Some(Command::Seek(d)) if d == Duration::from_secs(5)));
    }

    #[test]
    fn unsupported_requests_are_ignored() {
        assert!(command_for(&MediaControlEvent::SetVolume(0.5), AT).is_none());
        assert!(command_for(&MediaControlEvent::Raise, AT).is_none());
    }
}
