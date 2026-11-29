//! Playback queue: ordered tracks, current position, and repeat mode.

use std::path::{Path, PathBuf};

/// What happens when the queue runs out or a track finishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RepeatMode {
    /// Stop after the last track.
    #[default]
    Off,
    /// Wrap around to the first track.
    All,
    /// Replay the current track when it finishes naturally.
    One,
}

#[derive(Debug, Default, Clone)]
pub struct Queue {
    tracks: Vec<PathBuf>,
    /// Play order as indices into `tracks` (identity unless shuffled).
    order: Vec<usize>,
    /// Position in `order` of the current track.
    pos: Option<usize>,
    repeat: RepeatMode,
    shuffle: bool,
}

impl Queue {
    pub fn new(tracks: Vec<PathBuf>) -> Self {
        let pos = (!tracks.is_empty()).then_some(0);
        Self {
            order: (0..tracks.len()).collect(),
            tracks,
            pos,
            repeat: RepeatMode::Off,
            shuffle: false,
        }
    }

    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    pub fn repeat(&self) -> RepeatMode {
        self.repeat
    }

    pub fn set_repeat(&mut self, mode: RepeatMode) {
        self.repeat = mode;
    }

    pub fn shuffle(&self) -> bool {
        self.shuffle
    }

    /// Turns shuffle on or off without interrupting the current track.
    /// On: the current track stays current and the others follow in a
    /// random order derived from `seed`. Off: album order resumes from
    /// the current track.
    pub fn set_shuffle(&mut self, on: bool, seed: u64) {
        self.shuffle = on;
        let current = self.current_index();
        self.order = (0..self.tracks.len()).collect();
        match (on, current) {
            (true, Some(cur)) => {
                self.order.swap(0, cur);
                shuffle_in_place(&mut self.order[1..], seed);
                self.pos = Some(0);
            }
            (true, None) => shuffle_in_place(&mut self.order, seed),
            (false, cur) => self.pos = cur,
        }
    }

    /// Index into the original track list of the current track.
    pub fn current_index(&self) -> Option<usize> {
        self.pos.map(|p| self.order[p])
    }

    pub fn current(&self) -> Option<&Path> {
        self.current_index().map(|i| self.tracks[i].as_path())
    }

    /// User-requested skip forward. Returns `None` at the end of the queue
    /// (unless repeating all), keeping the last track as current.
    pub fn skip_next(&mut self) -> Option<&Path> {
        let p = self.pos?;
        let next = if p + 1 < self.order.len() {
            p + 1
        } else if self.repeat == RepeatMode::All {
            0
        } else {
            return None;
        };
        self.pos = Some(next);
        self.current()
    }

    /// User-requested skip back. Stays on the first track unless repeating all.
    pub fn skip_previous(&mut self) -> Option<&Path> {
        let p = self.pos?;
        let prev = match (p, self.repeat) {
            (0, RepeatMode::All) => self.order.len() - 1,
            (0, _) => 0,
            (p, _) => p - 1,
        };
        self.pos = Some(prev);
        self.current()
    }

    /// Called when the current track finished playing on its own.
    pub fn advance_after_finish(&mut self) -> Option<&Path> {
        match self.repeat {
            RepeatMode::One => self.current(),
            RepeatMode::Off | RepeatMode::All => self.skip_next(),
        }
    }
}

/// Fisher-Yates with a xorshift64* generator: no `rand` dependency, and a
/// fixed seed gives a reproducible order in tests.
fn shuffle_in_place(items: &mut [usize], seed: u64) {
    let mut state = seed | 1;
    let mut next = || {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        state.wrapping_mul(0x2545_f491_4f6c_dd1d)
    };
    for i in (1..items.len()).rev() {
        let j = (next() % (i as u64 + 1)) as usize;
        items.swap(i, j);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(n: usize) -> Queue {
        Queue::new((0..n).map(|i| PathBuf::from(format!("{i}.flac"))).collect())
    }

    fn name(p: Option<&Path>) -> Option<String> {
        p.map(|p| p.to_string_lossy().into_owned())
    }

    #[test]
    fn new_queue_starts_at_first_track() {
        let q = queue(3);
        assert_eq!(q.len(), 3);
        assert_eq!(q.current_index(), Some(0));
        assert_eq!(name(q.current()), Some("0.flac".into()));
    }

    #[test]
    fn empty_queue_has_no_current_track() {
        let mut q = queue(0);
        assert!(q.is_empty());
        assert_eq!(q.current(), None);
        assert_eq!(q.skip_next(), None);
        assert_eq!(q.skip_previous(), None);
        assert_eq!(q.advance_after_finish(), None);
    }

    #[test]
    fn next_advances_until_the_end_without_repeat() {
        let mut q = queue(2);
        assert_eq!(name(q.skip_next()), Some("1.flac".into()));
        assert_eq!(q.skip_next(), None);
        // Stays on the last track so the UI can still show it.
        assert_eq!(q.current_index(), Some(1));
    }

    #[test]
    fn next_wraps_with_repeat_all() {
        let mut q = queue(2);
        q.set_repeat(RepeatMode::All);
        q.skip_next();
        assert_eq!(name(q.skip_next()), Some("0.flac".into()));
    }

    #[test]
    fn previous_stops_at_first_track_without_repeat() {
        let mut q = queue(2);
        assert_eq!(name(q.skip_previous()), Some("0.flac".into()));
        assert_eq!(q.current_index(), Some(0));
    }

    #[test]
    fn previous_wraps_with_repeat_all() {
        let mut q = queue(3);
        q.set_repeat(RepeatMode::All);
        assert_eq!(name(q.skip_previous()), Some("2.flac".into()));
    }

    #[test]
    fn finish_with_repeat_one_replays_current_track() {
        let mut q = queue(3);
        q.set_repeat(RepeatMode::One);
        assert_eq!(name(q.advance_after_finish()), Some("0.flac".into()));
        assert_eq!(q.current_index(), Some(0));
    }

    #[test]
    fn user_next_with_repeat_one_still_skips() {
        let mut q = queue(3);
        q.set_repeat(RepeatMode::One);
        assert_eq!(name(q.skip_next()), Some("1.flac".into()));
    }

    #[test]
    fn finish_on_last_track_stops_without_repeat() {
        let mut q = queue(1);
        assert_eq!(q.advance_after_finish(), None);
    }

    fn play_order(q: &mut Queue) -> Vec<usize> {
        let mut order = vec![q.current_index().expect("current")];
        while q.skip_next().is_some() {
            order.push(q.current_index().expect("current"));
        }
        order
    }

    #[test]
    fn shuffle_keeps_current_track_and_plays_each_track_once() {
        let mut q = queue(8);
        q.skip_next();
        q.skip_next(); // on track 2
        q.set_shuffle(true, 42);
        assert!(q.shuffle());
        assert_eq!(q.current_index(), Some(2));
        let mut order = play_order(&mut q);
        assert_eq!(order[0], 2);
        assert_ne!(order, [2, 3, 4, 5, 6, 7, 0, 1], "order should be mixed");
        order.sort_unstable();
        assert_eq!(order, (0..8).collect::<Vec<_>>());
    }

    #[test]
    fn shuffle_is_deterministic_for_a_seed() {
        let (mut a, mut b) = (queue(10), queue(10));
        a.set_shuffle(true, 7);
        b.set_shuffle(true, 7);
        assert_eq!(play_order(&mut a), play_order(&mut b));
    }

    #[test]
    fn turning_shuffle_off_restores_album_order_from_current_track() {
        let mut q = queue(6);
        q.set_shuffle(true, 3);
        q.skip_next();
        let now = q.current_index().expect("current");
        q.set_shuffle(false, 0);
        assert!(!q.shuffle());
        assert_eq!(q.current_index(), Some(now));
        let rest = play_order(&mut q);
        assert_eq!(rest, (now..6).collect::<Vec<_>>());
    }

    #[test]
    fn shuffle_on_empty_queue_is_harmless() {
        let mut q = queue(0);
        q.set_shuffle(true, 1);
        assert_eq!(q.current(), None);
        assert_eq!(q.skip_next(), None);
    }

    #[test]
    fn finish_on_last_track_wraps_with_repeat_all() {
        let mut q = queue(2);
        q.set_repeat(RepeatMode::All);
        q.skip_next();
        assert_eq!(name(q.advance_after_finish()), Some("0.flac".into()));
    }
}
