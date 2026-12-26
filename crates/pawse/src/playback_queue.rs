use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use music_library::Track;
use rand::seq::SliceRandom;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RepeatMode {
    #[default]
    Off,
    All,
    One,
    StopAfterTrack,
}

/// Where the current queue came from. Used by the UI to decide whether
/// per-track "remove from playlist" controls should be visible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QueueSource {
    #[default]
    Unknown,
    Playlist(i64),
    AllTracks,
}

impl RepeatMode {
    pub fn cycle(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::StopAfterTrack,
            Self::StopAfterTrack => Self::Off,
        }
    }
}

pub struct PlaybackQueue {
    tracks: Vec<Rc<Track>>,
    original_order: Option<Vec<Rc<Track>>>,
    current_index: Option<usize>,
    shuffle: bool,
    repeat: RepeatMode,
    source: QueueSource,
    custom: bool,
    mixed: HashSet<i64>,
    heard: Vec<i64>,
}

const HEARD_KEPT: usize = 16;

pub struct MixPlan {
    pub basis: Vec<i64>,
    pub keep: Vec<i64>,
    pub anchors: usize,
    pub snapshot: QueueSnapshot,
}

pub struct QueueSnapshot {
    ids: Vec<i64>,
    current: Option<usize>,
    heard: Vec<i64>,
}

impl QueueSnapshot {
    pub fn ids(&self) -> &[i64] {
        &self.ids
    }

    pub fn played_tail(&self, count: usize) -> Vec<i64> {
        let mut tail: Vec<i64> = Vec::with_capacity(count);
        for &id in self.heard.iter().rev() {
            if tail.len() == count {
                break;
            }
            if !tail.contains(&id) {
                tail.push(id);
            }
        }
        tail.reverse();
        tail
    }
}

pub struct QueueRestore {
    pub tracks: Vec<Rc<Track>>,
    pub original_order: Option<Vec<Rc<Track>>>,
    pub current_index: Option<usize>,
    pub shuffle: bool,
    pub repeat: RepeatMode,
    pub source: QueueSource,
    pub custom: bool,
}

impl Default for PlaybackQueue {
    fn default() -> Self {
        Self::new()
    }
}

pub enum PreviousAction<'a> {
    SeekToStart,
    PreviousTrack(&'a Track),
}

/// Outcome of removing a queue entry so the caller can keep the audio engine
/// in sync when the currently-playing track is the one removed.
pub enum RemoveOutcome {
    /// A non-current track was removed (or index was out of range). The engine
    /// keeps playing untouched — only the view needs a refresh.
    Unaffected,
    /// The currently-playing track was removed; play this track, which has
    /// shifted into the same index.
    PlayNext(Rc<Track>),
    /// The currently-playing track was removed and nothing remains after it.
    Stopped,
}

impl PlaybackQueue {
    pub fn new() -> Self {
        Self {
            tracks: Vec::new(),
            original_order: None,
            current_index: None,
            shuffle: false,
            repeat: RepeatMode::Off,
            source: QueueSource::Unknown,
            custom: false,
            mixed: HashSet::new(),
            heard: Vec::new(),
        }
    }

    fn note_current(&mut self) {
        let Some(id) = self
            .current_index
            .and_then(|i| self.tracks.get(i))
            .map(|t| t.id)
        else {
            return;
        };
        if self.heard.last() != Some(&id) {
            self.heard.push(id);
            if self.heard.len() > HEARD_KEPT {
                self.heard.remove(0);
            }
        }
    }

    pub fn set_tracks(&mut self, tracks: Vec<Rc<Track>>) {
        self.set_tracks_with_source(tracks, QueueSource::Unknown);
    }

    pub fn set_tracks_with_source(&mut self, tracks: Vec<Rc<Track>>, source: QueueSource) {
        self.tracks = playable(tracks);
        self.original_order = None;
        self.current_index = None;
        self.source = source;
        self.custom = false;
        self.mixed.clear();
        self.heard.clear();
        if self.shuffle {
            self.apply_shuffle();
        }
    }

    pub fn clear(&mut self) {
        self.set_tracks(Vec::new());
    }

    /// Set tracks and immediately mark `index` as the current position,
    /// so that `apply_shuffle` anchors the clicked track to slot 0 when
    /// shuffle is enabled. Callers pass the index into the *natural* order.
    /// When `index` is in bounds, `current_track()` returns the intended
    /// track after this call; otherwise it returns `None`.
    pub fn set_tracks_and_play_at(
        &mut self,
        tracks: Vec<Rc<Track>>,
        index: usize,
        source: QueueSource,
    ) -> Option<&Rc<Track>> {
        self.original_order = None;
        self.source = source;
        self.custom = false;
        self.mixed.clear();
        self.heard.clear();
        self.current_index = tracks
            .get(index)
            .filter(|track| track.available)
            .map(|_| tracks[..index].iter().filter(|t| t.available).count());
        self.tracks = playable(tracks);
        if self.shuffle {
            self.apply_shuffle();
        }
        self.note_current();
        self.current_index.and_then(|i| self.tracks.get(i))
    }

    pub fn source(&self) -> QueueSource {
        self.source
    }

    pub fn is_custom(&self) -> bool {
        self.custom
    }

    pub fn set_source(&mut self, source: QueueSource) {
        self.source = source;
    }

    /// Replace the queue's track list with a fresh snapshot, preserving the
    /// currently-playing track by id. Used when the playlist backing the
    /// queue has new tracks added/reordered. When shuffle is on, the new
    /// snapshot becomes the new `original_order` and is reshuffled so
    /// `set_shuffle(false)` can still restore a meaningful order later.
    pub fn refresh_keeping_current(&mut self, new_tracks: Vec<Rc<Track>>) {
        let current_id = self.current_track().map(|t| t.id);
        self.tracks = playable(new_tracks);
        self.custom = false;
        self.mixed.clear();
        self.current_index = current_id.and_then(|id| self.tracks.iter().position(|t| t.id == id));
        if self.shuffle {
            self.apply_shuffle();
        } else {
            self.original_order = None;
        }
    }

    pub fn remap_to_fresh_tracks(
        &mut self,
        fresh: &std::collections::HashMap<(String, i32), Rc<Track>>,
    ) {
        let current_key = self
            .current_index
            .and_then(|i| self.tracks.get(i))
            .map(|t| (t.path.clone(), t.start_offset_ms));

        let remap = |list: &[Rc<Track>]| -> Vec<Rc<Track>> {
            list.iter()
                .filter_map(|old| {
                    let key = (old.path.clone(), old.start_offset_ms);
                    match fresh.get(&key) {
                        Some(new) => Some(new.clone()),
                        None if Some(&key) == current_key.as_ref() => Some(old.clone()),
                        None => None,
                    }
                })
                .collect()
        };

        self.tracks = remap(&self.tracks);
        if let Some(orig) = self.original_order.as_ref() {
            self.original_order = Some(remap(orig));
        }

        self.current_index = current_key.and_then(|(path, off)| {
            self.tracks
                .iter()
                .position(|t| t.path == path && t.start_offset_ms == off)
        });
    }

    pub fn drop_tracks(&mut self, gone: &HashSet<i64>) {
        let stays = |track: &Rc<Track>| !gone.contains(&track.id);
        let current = self
            .current_index
            .map(|index| self.tracks.iter().take(index).filter(|t| stays(t)).count());
        self.tracks.retain(stays);
        if self.tracks.is_empty() {
            self.clear();
            return;
        }
        if let Some(original) = self.original_order.as_mut() {
            original.retain(stays);
        }
        self.mixed.retain(|id| !gone.contains(id));
        self.current_index = current.map(|index| index.min(self.tracks.len() - 1));
        self.note_current();
    }

    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    pub fn play_track_at(&mut self, index: usize) -> Option<&Rc<Track>> {
        if index < self.tracks.len() {
            self.current_index = Some(index);
            self.note_current();
            self.tracks.get(index)
        } else {
            None
        }
    }

    pub fn next_track(&mut self) -> Option<&Rc<Track>> {
        let current = self.current_index?;

        if let RepeatMode::One = self.repeat {
            return self.tracks.get(current);
        }

        let next = current + 1;
        if next < self.tracks.len() {
            self.current_index = Some(next);
            self.note_current();
            return self.tracks.get(next);
        }

        match self.repeat {
            RepeatMode::All if !self.tracks.is_empty() => {
                self.current_index = Some(0);
                self.note_current();
                self.tracks.first()
            }
            _ => {
                self.current_index = None;
                None
            }
        }
    }

    pub fn skip_to_next(&mut self) -> Option<&Rc<Track>> {
        if !self.has_next() {
            return None;
        }
        self.next_track()
    }

    pub fn previous(&mut self, position_secs: f32) -> PreviousAction<'_> {
        if position_secs > 3.0 {
            return PreviousAction::SeekToStart;
        }

        match self.current_index {
            Some(current) if current > 0 => {
                self.current_index = Some(current - 1);
                self.note_current();
                PreviousAction::PreviousTrack(self.tracks.get(current - 1).unwrap().as_ref())
            }
            _ => PreviousAction::SeekToStart,
        }
    }

    pub fn current_track(&self) -> Option<&Track> {
        self.current_entry().map(|rc| rc.as_ref())
    }

    pub fn current_entry(&self) -> Option<&Rc<Track>> {
        self.current_index.and_then(|i| self.tracks.get(i))
    }

    pub fn has_next(&self) -> bool {
        match self.current_index {
            Some(current) => {
                current + 1 < self.tracks.len()
                    || matches!(self.repeat, RepeatMode::All | RepeatMode::One)
                        && !self.tracks.is_empty()
            }
            None => false,
        }
    }

    pub fn has_previous(&self) -> bool {
        self.current_index.is_some()
    }

    /// Like `next_track` but does NOT advance the index — pure peek.
    pub fn peek_next(&self) -> Option<&Rc<Track>> {
        let current = self.current_index?;

        if let RepeatMode::One = self.repeat {
            return self.tracks.get(current);
        }

        let next = current + 1;
        if next < self.tracks.len() {
            return self.tracks.get(next);
        }

        match self.repeat {
            RepeatMode::All if !self.tracks.is_empty() => self.tracks.first(),
            _ => None,
        }
    }

    pub fn current_index(&self) -> Option<usize> {
        self.current_index
    }

    pub fn tracks_vec(&self) -> Vec<Rc<Track>> {
        self.tracks.clone()
    }

    pub fn shuffle(&self) -> bool {
        self.shuffle
    }

    pub fn repeat(&self) -> RepeatMode {
        self.repeat
    }

    pub fn set_shuffle(&mut self, enabled: bool) {
        if self.shuffle == enabled {
            return;
        }
        self.shuffle = enabled;
        if enabled {
            self.apply_shuffle();
        } else {
            self.restore_original_order();
        }
    }

    pub fn set_repeat(&mut self, mode: RepeatMode) {
        self.repeat = mode;
    }

    pub fn original_order_vec(&self) -> Option<Vec<Rc<Track>>> {
        self.original_order.clone()
    }

    pub fn restore(&mut self, state: QueueRestore) {
        self.tracks = state.tracks;
        self.original_order = state.original_order;
        self.current_index = state.current_index;
        self.shuffle = state.shuffle;
        self.repeat = state.repeat;
        self.source = state.source;
        self.custom = state.custom;
        self.mixed.clear();
        self.heard.clear();
        self.note_current();
    }

    pub fn set_track_liked(&mut self, track_id: i64, liked: bool) {
        // `Rc::make_mut` clones on write only when the entry is shared (e.g. the
        // same `Rc` also lives in `original_order`); both lists are walked, so
        // each keeps its own up-to-date copy. Liking is rare, so the occasional
        // clone is cheaper than paying interior mutability on every entry.
        for t in self.tracks.iter_mut() {
            if t.id == track_id {
                Rc::make_mut(t).liked = liked;
            }
        }
        if let Some(orig) = self.original_order.as_mut() {
            for t in orig.iter_mut() {
                if t.id == track_id {
                    Rc::make_mut(t).liked = liked;
                }
            }
        }
    }

    pub fn append_track(&mut self, track: Rc<Track>, deduplicate: bool) {
        if !track.available || (deduplicate && self.tracks.iter().any(|t| t.id == track.id)) {
            return;
        }
        if let Some(ref mut original) = self.original_order {
            original.push(track.clone());
        }
        self.tracks.push(track);
        self.custom = true;
    }

    pub fn append_tracks(&mut self, tracks: Vec<Rc<Track>>, deduplicate: bool) {
        for track in tracks {
            self.append_track(track, deduplicate);
        }
    }

    pub fn remove_track_at(&mut self, index: usize) -> RemoveOutcome {
        if index >= self.tracks.len() {
            return RemoveOutcome::Unaffected;
        }
        let removed = self.tracks.remove(index);
        self.custom = !self.tracks.is_empty();
        self.mixed.remove(&removed.id);
        if let Some(ref mut original) = self.original_order
            && let Some(pos) = original.iter().position(|t| t.id == removed.id)
        {
            original.remove(pos);
        }
        match self.current_index {
            Some(cur) if index < cur => {
                self.current_index = Some(cur - 1);
                RemoveOutcome::Unaffected
            }
            Some(cur) if index > cur => RemoveOutcome::Unaffected,
            Some(_) => {
                // index == cur: removed the currently-playing track.
                if index < self.tracks.len() {
                    // The next track shifted into `index`; current_index stays.
                    self.note_current();
                    RemoveOutcome::PlayNext(self.tracks[index].clone())
                } else {
                    self.current_index = None;
                    RemoveOutcome::Stopped
                }
            }
            None => RemoveOutcome::Unaffected,
        }
    }

    /// Move the track at `from` to position `to`, shifting the rest. Keeps the
    /// currently-playing track pointed at the same track. Operates only on the
    /// visible order; the shuffle `original_order` is intentionally left untouched.
    pub fn move_track(&mut self, from: usize, to: usize) {
        let len = self.tracks.len();
        if from >= len || to >= len || from == to {
            return;
        }
        let track = self.tracks.remove(from);
        self.tracks.insert(to, track);
        self.custom = true;
        if let Some(cur) = self.current_index {
            self.current_index = Some(if cur == from {
                to
            } else if from < to && cur > from && cur <= to {
                cur - 1
            } else if from > to && cur >= to && cur < from {
                cur + 1
            } else {
                cur
            });
        }
    }

    pub fn mix_plan(&self) -> MixPlan {
        let start = self.current_index.unwrap_or(0);
        let first_upcoming = self.current_index.map_or(0, |current| current + 1);
        let mut plan = MixPlan {
            basis: Vec::new(),
            keep: Vec::new(),
            anchors: 0,
            snapshot: self.snapshot(),
        };
        for (ix, track) in self.tracks.iter().enumerate() {
            let mixed = self.mixed.contains(&track.id);
            if mixed && ix >= first_upcoming {
                continue;
            }
            plan.keep.push(track.id);
            if !mixed {
                plan.basis.push(track.id);
            }
            if ix >= start {
                plan.anchors += 1;
            }
        }
        plan
    }

    pub fn mix_in(
        &mut self,
        snapshot: &QueueSnapshot,
        picks: Vec<Rc<Track>>,
        gaps: &[usize],
    ) -> bool {
        if !self.matches(snapshot) {
            return false;
        }
        self.drop_upcoming_mixed();
        let start = self.current_index.unwrap_or(0).min(self.tracks.len());
        let anchors = self.tracks.split_off(start);
        let mut picks = playable(picks).into_iter();
        let mut after: HashMap<i64, Vec<Rc<Track>>> = HashMap::new();
        for (ix, anchor) in anchors.into_iter().enumerate() {
            let anchor_id = anchor.id;
            self.tracks.push(anchor);
            let block: Vec<Rc<Track>> = picks
                .by_ref()
                .take(gaps.get(ix).copied().unwrap_or(0))
                .collect();
            if block.is_empty() {
                continue;
            }
            self.mixed.extend(block.iter().map(|t| t.id));
            self.tracks.extend(block.iter().cloned());
            if self.original_order.is_some() {
                after.entry(anchor_id).or_default().extend(block);
            }
        }
        if let Some(original) = self.original_order.take() {
            let mut merged = Vec::with_capacity(self.tracks.len());
            for track in original {
                let id = track.id;
                merged.push(track);
                if let Some(block) = after.remove(&id) {
                    merged.extend(block);
                }
            }
            merged.extend(after.into_values().flatten());
            self.original_order = Some(merged);
        }
        self.source = QueueSource::Unknown;
        true
    }

    pub fn snapshot(&self) -> QueueSnapshot {
        QueueSnapshot {
            ids: self.tracks.iter().map(|t| t.id).collect(),
            current: self.current_index,
            heard: self.heard.clone(),
        }
    }

    pub fn continue_with(
        &mut self,
        snapshot: &QueueSnapshot,
        tracks: Vec<Rc<Track>>,
    ) -> Option<usize> {
        if !self.matches(snapshot) {
            return None;
        }
        let tracks = playable(tracks);
        if tracks.is_empty() {
            return None;
        }
        let first = self.tracks.len();
        if let Some(original) = self.original_order.as_mut() {
            original.extend(tracks.iter().cloned());
        }
        self.tracks.extend(tracks);
        self.source = QueueSource::Unknown;
        Some(first)
    }

    fn matches(&self, snapshot: &QueueSnapshot) -> bool {
        self.current_index == snapshot.current
            && self
                .tracks
                .iter()
                .map(|t| t.id)
                .eq(snapshot.ids.iter().copied())
    }

    fn drop_upcoming_mixed(&mut self) {
        if self.mixed.is_empty() {
            return;
        }
        let first_upcoming = self.current_index.map_or(0, |current| current + 1);
        let mut dropped = HashSet::new();
        let mut ix = 0;
        self.tracks.retain(|track| {
            let keep = ix < first_upcoming || !self.mixed.contains(&track.id);
            if !keep {
                dropped.insert(track.id);
            }
            ix += 1;
            keep
        });
        if let Some(original) = self.original_order.as_mut() {
            original.retain(|track| !dropped.contains(&track.id));
        }
        self.mixed.retain(|id| !dropped.contains(id));
    }

    fn apply_shuffle(&mut self) {
        if self.tracks.len() <= 1 {
            self.original_order = Some(self.tracks.clone());
            return;
        }
        self.original_order = Some(self.tracks.clone());

        let current_id = self
            .current_index
            .and_then(|i| self.tracks.get(i))
            .map(|t| t.id);

        let mut rng = rand::rng();
        self.tracks.shuffle(&mut rng);

        if let Some(id) = current_id
            && let Some(pos) = self.tracks.iter().position(|t| t.id == id)
        {
            self.tracks.swap(0, pos);
            self.current_index = Some(0);
        }
    }

    fn restore_original_order(&mut self) {
        let Some(original) = self.original_order.take() else {
            return;
        };
        let current_id = self
            .current_index
            .and_then(|i| self.tracks.get(i))
            .map(|t| t.id);
        self.tracks = original;
        self.current_index = current_id.and_then(|id| self.tracks.iter().position(|t| t.id == id));
    }
}

fn playable(tracks: Vec<Rc<Track>>) -> Vec<Rc<Track>> {
    tracks.into_iter().filter(|track| track.available).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use music_library::Track;

    fn heard_queue(len: i64) -> PlaybackQueue {
        let mut queue = PlaybackQueue::new();
        queue.set_tracks(
            (1..=len)
                .map(|id| track(id, &format!("/{id}.flac")))
                .collect(),
        );
        queue
    }

    #[test]
    fn the_played_tail_holds_only_tracks_that_were_current() {
        let mut queue = heard_queue(7);
        queue.play_track_at(6);
        assert_eq!(queue.snapshot().played_tail(5), vec![7]);

        let mut queue = heard_queue(7);
        queue.play_track_at(1);
        while queue.next_track().is_some() {}
        assert_eq!(queue.snapshot().played_tail(5), vec![3, 4, 5, 6, 7]);

        let mut queue = heard_queue(7);
        queue.play_track_at(0);
        queue.next_track();
        queue.play_track_at(5);
        assert_eq!(queue.snapshot().played_tail(5), vec![1, 2, 6]);
        queue.previous(0.0);
        queue.play_track_at(5);
        assert_eq!(queue.snapshot().played_tail(5), vec![1, 2, 5, 6]);
    }

    #[test]
    fn a_new_queue_forgets_what_the_old_one_played() {
        let mut queue = heard_queue(3);
        queue.play_track_at(0);
        queue.next_track();
        queue.set_tracks(vec![track(9, "/9.flac")]);
        assert!(queue.snapshot().played_tail(5).is_empty());
        queue.play_track_at(0);
        assert_eq!(queue.snapshot().played_tail(5), vec![9]);
    }

    #[test]
    fn clicking_a_track_of_a_new_list_starts_the_tail_from_it() {
        let mut queue = heard_queue(5);
        queue.play_track_at(2);
        queue.next_track();
        let list: Vec<Rc<Track>> = (20..23)
            .map(|id| track(id, &format!("/{id}.flac")))
            .collect();
        queue.set_tracks_and_play_at(list, 1, QueueSource::Unknown);
        assert_eq!(queue.snapshot().played_tail(5), vec![21]);
        queue.next_track();
        assert_eq!(queue.snapshot().played_tail(5), vec![21, 22]);
    }

    #[test]
    fn removing_the_current_track_counts_the_one_that_takes_its_place() {
        let mut queue = heard_queue(4);
        queue.play_track_at(1);
        queue.remove_track_at(1);
        assert_eq!(queue.snapshot().played_tail(5), vec![2, 3]);
    }

    fn track(id: i64, path: &str) -> Rc<Track> {
        Rc::new(Track {
            id,
            path: path.to_string(),
            title: format!("Track {}", id),
            album_id: None,
            track_number: Some(id as i32),
            disc_number: 0,
            duration_ms: Some(1000),
            year: None,
            cover_art_id: None,
            start_offset_ms: 0,
            liked: false,
            bitrate: None,
            is_cue: false,
            available: true,
        })
    }

    fn missing(id: i64, path: &str) -> Rc<Track> {
        let mut t = track(id, path);
        Rc::make_mut(&mut t).available = false;
        t
    }

    #[test]
    fn unavailable_tracks_never_enter_the_queue() {
        let mut q = PlaybackQueue::new();
        let list = vec![track(1, "/a"), missing(2, "/b"), track(3, "/c")];

        let playing = q
            .set_tracks_and_play_at(list.clone(), 2, QueueSource::Unknown)
            .map(|t| t.id);
        assert_eq!(playing, Some(3));
        let ids: Vec<i64> = q.tracks_vec().iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![1, 3]);

        assert!(
            q.set_tracks_and_play_at(list.clone(), 1, QueueSource::Unknown)
                .is_none()
        );

        q.set_tracks(Vec::new());
        q.append_track(missing(4, "/d"), false);
        assert!(q.is_empty());

        q.set_tracks_and_play_at(vec![track(1, "/a")], 0, QueueSource::Unknown);
        q.refresh_keeping_current(list);
        let ids: Vec<i64> = q.tracks_vec().iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![1, 3]);
        assert_eq!(q.current_track().map(|t| t.id), Some(1));
    }

    fn track_off(id: i64, path: &str, start_offset_ms: i32) -> Rc<Track> {
        let mut t = track(id, path);
        Rc::make_mut(&mut t).start_offset_ms = start_offset_ms;
        t
    }

    fn fresh_map(tracks: &[Rc<Track>]) -> std::collections::HashMap<(String, i32), Rc<Track>> {
        tracks
            .iter()
            .map(|t| ((t.path.clone(), t.start_offset_ms), t.clone()))
            .collect()
    }

    fn sample_tracks(n: usize) -> Vec<Rc<Track>> {
        (0..n)
            .map(|i| track(i as i64, &format!("/p/{}.flac", i)))
            .collect()
    }

    #[test]
    fn set_track_liked_updates_tracks_and_original_order() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(3));
        q.play_track_at(0);
        q.set_shuffle(true);

        q.set_track_liked(1, true);
        assert!(q.tracks_vec().iter().find(|t| t.id == 1).unwrap().liked);
        assert!(!q.tracks_vec().iter().find(|t| t.id == 0).unwrap().liked);

        let orig = q.original_order_vec().unwrap();
        assert!(orig.iter().find(|t| t.id == 1).unwrap().liked);
        assert!(!orig.iter().find(|t| t.id == 2).unwrap().liked);
    }

    #[test]
    fn shuffle_on_off_restores_original_order_and_current_track() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(20));
        q.play_track_at(5);

        q.set_shuffle(true);
        assert!(q.shuffle());
        assert_eq!(q.current_track().map(|t| t.id), Some(5));
        // After shuffling, current track is moved to index 0.
        assert_eq!(q.current_index(), Some(0));

        q.set_shuffle(false);
        assert!(!q.shuffle());
        // Original order restored.
        let restored: Vec<i64> = q.tracks_vec().iter().map(|t| t.id).collect();
        assert_eq!(restored, (0..20).collect::<Vec<_>>());
        // Current track preserved by path.
        assert_eq!(q.current_track().map(|t| t.id), Some(5));
        assert_eq!(q.current_index(), Some(5));
    }

    #[test]
    fn repeat_all_wraps_from_last_to_first() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(3));
        q.play_track_at(2);
        q.set_repeat(RepeatMode::All);

        let next = q.next_track().cloned();
        assert_eq!(next.map(|t| t.id), Some(0));
        assert_eq!(q.current_index(), Some(0));
    }

    #[test]
    fn repeat_one_returns_same_track() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(3));
        q.play_track_at(1);
        q.set_repeat(RepeatMode::One);

        let next = q.next_track().cloned();
        assert_eq!(next.map(|t| t.id), Some(1));
        assert_eq!(q.current_index(), Some(1));
    }

    #[test]
    fn stop_after_track_advances_without_wrapping() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(2));
        q.play_track_at(0);
        q.set_repeat(RepeatMode::StopAfterTrack);

        assert_eq!(q.peek_next().map(|t| t.id), Some(1));
        assert_eq!(q.next_track().map(|t| t.id), Some(1));
        assert!(q.next_track().is_none());
        assert_eq!(q.current_index(), None);
    }

    #[test]
    fn skipping_past_the_last_track_keeps_it_current() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(2));
        q.play_track_at(1);

        assert!(q.skip_to_next().is_none());
        assert_eq!(q.current_index(), Some(1));
        assert!(matches!(q.previous(0.0), PreviousAction::PreviousTrack(t) if t.id == 0));
    }

    #[test]
    fn repeat_off_stops_at_end() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(2));
        q.play_track_at(1);

        assert!(q.next_track().is_none());
        assert_eq!(q.current_index(), None);
    }

    #[test]
    fn refresh_keeping_current_preserves_shuffle_and_seeds_new_original_order() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(5));
        q.play_track_at(2);
        q.set_shuffle(true);
        assert!(q.shuffle());

        // Pretend the backing playlist gained tracks and we refresh.
        let refreshed: Vec<Rc<Track>> = (10..20)
            .map(|i| track(i, &format!("/r/{}.flac", i)))
            .collect();
        q.refresh_keeping_current(refreshed);

        // Shuffle stays on, original_order is set, set_shuffle(false) now
        // restores into the *new* set's order rather than no-opping.
        assert!(q.shuffle());
        assert!(q.original_order_vec().is_some());
        q.set_shuffle(false);
        let restored: Vec<i64> = q.tracks_vec().iter().map(|t| t.id).collect();
        assert_eq!(restored, (10..20).collect::<Vec<_>>());
    }

    #[test]
    fn remap_assigns_fresh_ids_and_preserves_order_and_current() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(4));
        q.play_track_at(2);
        let refreshed: Vec<Rc<Track>> = (0..4)
            .map(|i| track(100 + i, &format!("/p/{}.flac", i)))
            .collect();
        q.remap_to_fresh_tracks(&fresh_map(&refreshed));
        let ids: Vec<i64> = q.tracks_vec().iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![100, 101, 102, 103]);
        assert_eq!(q.current_track().map(|t| t.id), Some(102));
        assert_eq!(q.current_index(), Some(2));
    }

    #[test]
    fn remap_drops_non_current_tracks_whose_folder_was_removed() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(4));
        q.play_track_at(2);
        let refreshed = vec![track(102, "/p/2.flac"), track(103, "/p/3.flac")];
        q.remap_to_fresh_tracks(&fresh_map(&refreshed));
        let ids: Vec<i64> = q.tracks_vec().iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![102, 103]);
        assert_eq!(q.current_track().map(|t| t.id), Some(102));
        assert_eq!(q.current_index(), Some(0));
    }

    #[test]
    fn remap_keeps_current_track_when_its_folder_removed() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(3));
        q.play_track_at(1);
        let refreshed = vec![track(100, "/p/0.flac"), track(102, "/p/2.flac")];
        q.remap_to_fresh_tracks(&fresh_map(&refreshed));
        let ids: Vec<i64> = q.tracks_vec().iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![100, 1, 102]);
        assert_eq!(q.current_track().map(|t| t.id), Some(1));
        assert_eq!(q.current_index(), Some(1));
    }

    #[test]
    fn remap_with_shuffle_remaps_both_orders() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(6));
        q.play_track_at(0);
        q.set_shuffle(true);
        let refreshed: Vec<Rc<Track>> = (0..6)
            .map(|i| track(200 + i, &format!("/p/{}.flac", i)))
            .collect();
        q.remap_to_fresh_tracks(&fresh_map(&refreshed));
        assert!(q.tracks_vec().iter().all(|t| t.id >= 200));
        q.set_shuffle(false);
        let ids: Vec<i64> = q.tracks_vec().iter().map(|t| t.id).collect();
        assert_eq!(ids, (200..206).collect::<Vec<_>>());
    }

    #[test]
    fn dropping_tracks_hands_the_current_place_to_the_nearest_one_that_stays() {
        let queue = |current: Option<usize>| {
            let mut q = PlaybackQueue::new();
            q.set_tracks_with_source(sample_tracks(6), QueueSource::Playlist(3));
            q.current_index = current;
            q
        };
        for (current, gone, left, now) in [
            (Some(3), vec![0, 4], vec![1, 2, 3, 5], Some(3)),
            (Some(3), vec![0, 3, 4], vec![1, 2, 5], Some(5)),
            (Some(0), vec![0, 1], vec![2, 3, 4, 5], Some(2)),
            (Some(4), vec![4, 5], vec![0, 1, 2, 3], Some(3)),
            (Some(5), vec![1, 5], vec![0, 2, 3, 4], Some(4)),
            (None, vec![1], vec![0, 2, 3, 4, 5], None),
        ] {
            let mut q = queue(current);
            q.drop_tracks(&HashSet::from_iter(gone.iter().copied()));
            assert_eq!(ids(&q), left, "{current:?} {gone:?}");
            assert_eq!(q.current_track().map(|t| t.id), now, "{current:?} {gone:?}");
            assert_eq!(q.source(), QueueSource::Playlist(3));
        }
    }

    #[test]
    fn dropping_every_track_leaves_a_new_queue() {
        let mut q = PlaybackQueue::new();
        q.set_tracks_with_source(sample_tracks(3), QueueSource::Playlist(3));
        q.play_track_at(1);
        q.append_track(track(7, "/p/7.flac"), false);
        q.drop_tracks(&HashSet::from([0, 1, 2, 7]));
        assert!(q.is_empty() && !q.is_custom());
        assert_eq!(q.current_index(), None);
        assert_eq!(q.source(), QueueSource::Unknown);
    }

    #[test]
    fn dropped_tracks_leave_the_order_under_shuffle_and_the_mix() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(8));
        q.play_track_at(2);
        q.set_shuffle(true);
        q.mixed.extend([1, 5]);
        q.drop_tracks(&HashSet::from([1, 6]));
        assert_eq!(q.current_track().map(|t| t.id), Some(2));
        assert_eq!(q.mixed, HashSet::from([5]));
        q.set_shuffle(false);
        assert_eq!(ids(&q), vec![0, 2, 3, 4, 5, 7]);
        assert_eq!(q.current_index(), Some(1));
    }

    #[test]
    fn remap_empty_queue_is_noop() {
        let mut q = PlaybackQueue::new();
        q.remap_to_fresh_tracks(&fresh_map(&[]));
        assert!(q.is_empty());
        assert_eq!(q.current_index(), None);
    }

    #[test]
    fn remap_cue_tracks_sharing_path_match_by_offset() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(vec![
            track_off(1, "/album.flac", 0),
            track_off(2, "/album.flac", 5000),
        ]);
        q.play_track_at(1);
        let refreshed = vec![
            track_off(11, "/album.flac", 0),
            track_off(12, "/album.flac", 5000),
        ];
        q.remap_to_fresh_tracks(&fresh_map(&refreshed));
        let ids: Vec<i64> = q.tracks_vec().iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![11, 12]);
        assert_eq!(q.current_track().map(|t| t.id), Some(12));
    }

    #[test]
    fn set_tracks_while_shuffle_on_reshuffles_and_drops_prior_original() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(10));
        q.play_track_at(0);
        q.set_shuffle(true);

        // New tracks come in (e.g., user picks a new album with shuffle still on).
        let new_tracks: Vec<Rc<Track>> = (100..110)
            .map(|i| track(i, &format!("/np/{}.flac", i)))
            .collect();
        q.set_tracks(new_tracks);

        // Still shuffled — calling set_shuffle(false) must restore the *new* set's order.
        assert!(q.shuffle());
        q.play_track_at(0);
        q.set_shuffle(false);
        let restored: Vec<i64> = q.tracks_vec().iter().map(|t| t.id).collect();
        assert_eq!(restored, (100..110).collect::<Vec<_>>());
    }

    #[test]
    fn set_tracks_and_play_at_with_shuffle_plays_clicked_track() {
        let mut q = PlaybackQueue::new();
        q.set_shuffle(true);
        let tracks = sample_tracks(20);
        let clicked_id = tracks[5].id;
        let result = q
            .set_tracks_and_play_at(tracks, 5, QueueSource::Unknown)
            .cloned();
        assert_eq!(result.map(|t| t.id), Some(clicked_id));
        assert_eq!(q.current_track().map(|t| t.id), Some(clicked_id));
        assert_eq!(q.current_index(), Some(0));
    }

    #[test]
    fn set_tracks_and_play_at_without_shuffle_uses_index() {
        let mut q = PlaybackQueue::new();
        let tracks = sample_tracks(10);
        let clicked_id = tracks[3].id;
        let result = q
            .set_tracks_and_play_at(tracks, 3, QueueSource::Unknown)
            .cloned();
        assert_eq!(result.map(|t| t.id), Some(clicked_id));
        assert_eq!(q.current_index(), Some(3));
    }

    #[test]
    fn shuffle_anchors_correct_track_when_paths_collide() {
        // Multi-track files (e.g. CUE sheets) share one path but have distinct ids.
        let tracks = vec![
            track(1, "/album.flac"),
            track(2, "/album.flac"),
            track(3, "/album.flac"),
        ];
        let mut q = PlaybackQueue::new();
        q.set_shuffle(true);
        let clicked = q
            .set_tracks_and_play_at(tracks, 2, QueueSource::Unknown)
            .cloned();
        assert_eq!(clicked.map(|t| t.id), Some(3));
        assert_eq!(q.current_track().map(|t| t.id), Some(3));
        assert_eq!(q.current_index(), Some(0));
    }

    #[test]
    fn repeat_mode_cycle_order() {
        assert_eq!(RepeatMode::Off.cycle(), RepeatMode::All);
        assert_eq!(RepeatMode::All.cycle(), RepeatMode::One);
        assert_eq!(RepeatMode::One.cycle(), RepeatMode::StopAfterTrack);
        assert_eq!(RepeatMode::StopAfterTrack.cycle(), RepeatMode::Off);
    }

    #[test]
    fn remove_before_current_shifts_index() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(5));
        q.play_track_at(3);
        let outcome = q.remove_track_at(1);
        assert!(matches!(outcome, RemoveOutcome::Unaffected));
        assert_eq!(q.current_index(), Some(2));
        assert_eq!(q.current_track().map(|t| t.id), Some(3));
        assert_eq!(q.len(), 4);
    }

    #[test]
    fn remove_after_current_unchanged() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(5));
        q.play_track_at(2);
        let outcome = q.remove_track_at(4);
        assert!(matches!(outcome, RemoveOutcome::Unaffected));
        assert_eq!(q.current_index(), Some(2));
        assert_eq!(q.current_track().map(|t| t.id), Some(2));
    }

    #[test]
    fn remove_current_non_last_returns_play_next() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(5));
        q.play_track_at(2);
        let outcome = q.remove_track_at(2);
        if let RemoveOutcome::PlayNext(t) = outcome {
            assert_eq!(t.id, 3);
        } else {
            panic!("expected PlayNext");
        }
        assert_eq!(q.current_index(), Some(2));
        assert_eq!(q.current_track().map(|t| t.id), Some(3));
    }

    #[test]
    fn remove_current_last_returns_stopped() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(3));
        q.play_track_at(2);
        let outcome = q.remove_track_at(2);
        assert!(matches!(outcome, RemoveOutcome::Stopped));
        assert_eq!(q.current_index(), None);
        assert_eq!(q.len(), 2);
    }

    #[test]
    fn remove_out_of_range_is_noop() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(3));
        q.play_track_at(1);
        let outcome = q.remove_track_at(10);
        assert!(matches!(outcome, RemoveOutcome::Unaffected));
        assert_eq!(q.len(), 3);
        assert_eq!(q.current_index(), Some(1));
    }

    #[test]
    fn remove_with_shuffle_on_cleans_original_order() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(5));
        q.play_track_at(0);
        q.set_shuffle(true);
        // Remove the track at current shuffled index 1 (non-current).
        q.remove_track_at(1);
        assert_eq!(q.len(), 4);
        // original_order should also have one fewer entry.
        let orig = q.original_order_vec().unwrap();
        assert_eq!(orig.len(), 4);
        // Turning shuffle off should restore 4 tracks (not 5).
        q.set_shuffle(false);
        assert_eq!(q.tracks_vec().len(), 4);
    }

    #[test]
    fn move_track_down_shifts_intermediate_current_up() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(5));
        q.play_track_at(2);
        // Drag track 0 down to slot 3; the current (id 2) shifts left by one.
        q.move_track(0, 3);
        let ids: Vec<i64> = q.tracks_vec().iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![1, 2, 3, 0, 4]);
        assert_eq!(q.current_index(), Some(1));
        assert_eq!(q.current_track().map(|t| t.id), Some(2));
    }

    #[test]
    fn move_track_up_shifts_intermediate_current_down() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(5));
        q.play_track_at(2);
        // Drag track 4 up to slot 1; the current (id 2) shifts right by one.
        q.move_track(4, 1);
        let ids: Vec<i64> = q.tracks_vec().iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![0, 4, 1, 2, 3]);
        assert_eq!(q.current_index(), Some(3));
        assert_eq!(q.current_track().map(|t| t.id), Some(2));
    }

    #[test]
    fn move_current_track_follows() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(5));
        q.play_track_at(1);
        q.move_track(1, 4);
        assert_eq!(q.current_index(), Some(4));
        assert_eq!(q.current_track().map(|t| t.id), Some(1));
    }

    #[test]
    fn move_track_outside_current_range_leaves_index() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(6));
        q.play_track_at(1);
        // Both endpoints are after the current track — index unaffected.
        q.move_track(3, 5);
        assert_eq!(q.current_index(), Some(1));
        assert_eq!(q.current_track().map(|t| t.id), Some(1));
    }

    #[test]
    fn move_track_noop_cases() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(3));
        q.play_track_at(1);

        q.move_track(1, 1); // same index
        q.move_track(0, 10); // out of range
        q.move_track(10, 0); // out of range

        let ids: Vec<i64> = q.tracks_vec().iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![0, 1, 2]);
        assert_eq!(q.current_index(), Some(1));
    }

    #[test]
    fn has_next_respects_repeat_mode() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(2));
        q.play_track_at(1);
        assert!(!q.has_next());

        q.set_repeat(RepeatMode::All);
        assert!(q.has_next());

        q.set_repeat(RepeatMode::One);
        assert!(q.has_next());

        q.set_repeat(RepeatMode::StopAfterTrack);
        assert!(!q.has_next());
    }

    #[test]
    fn append_track_marks_queue_custom() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(3));
        assert!(!q.is_custom());
        q.append_track(track(10, "/p/10.flac"), false);
        assert!(q.is_custom());
    }

    #[test]
    fn append_track_skipped_by_dedup_keeps_queue_not_custom() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(3));
        q.append_track(track(1, "/p/1.flac"), true);
        assert!(!q.is_custom());
    }

    #[test]
    fn move_track_marks_queue_custom() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(3));
        q.move_track(0, 2);
        assert!(q.is_custom());
    }

    #[test]
    fn move_track_noop_keeps_queue_not_custom() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(3));
        q.move_track(1, 1);
        q.move_track(0, 10);
        assert!(!q.is_custom());
    }

    #[test]
    fn remove_track_marks_queue_custom() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(3));
        q.remove_track_at(1);
        assert!(q.is_custom());
    }

    #[test]
    fn remove_last_remaining_track_clears_custom() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(2));
        q.append_track(track(10, "/p/10.flac"), false);
        q.remove_track_at(2);
        q.remove_track_at(1);
        assert!(q.is_custom());
        q.remove_track_at(0);
        assert!(!q.is_custom());
    }

    #[test]
    fn remove_out_of_range_keeps_queue_not_custom() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(3));
        q.remove_track_at(10);
        assert!(!q.is_custom());
    }

    #[test]
    fn shuffle_does_not_mark_queue_custom() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(5));
        q.play_track_at(0);
        q.set_shuffle(true);
        assert!(!q.is_custom());
        q.set_shuffle(false);
        assert!(!q.is_custom());
    }

    #[test]
    fn replacing_tracks_resets_custom() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(3));
        q.append_track(track(10, "/p/10.flac"), false);
        assert!(q.is_custom());

        q.set_tracks_and_play_at(sample_tracks(4), 0, QueueSource::Unknown);
        assert!(!q.is_custom());

        q.append_track(track(11, "/p/11.flac"), false);
        assert!(q.is_custom());
        q.set_tracks(sample_tracks(2));
        assert!(!q.is_custom());

        q.append_track(track(12, "/p/12.flac"), false);
        q.refresh_keeping_current(sample_tracks(6));
        assert!(!q.is_custom());
    }

    #[test]
    fn restore_round_trips_custom() {
        let mut q = PlaybackQueue::new();
        q.restore(QueueRestore {
            tracks: sample_tracks(3),
            original_order: None,
            current_index: Some(1),
            shuffle: false,
            repeat: RepeatMode::Off,
            source: QueueSource::Unknown,
            custom: true,
        });
        assert!(q.is_custom());
    }

    #[test]
    fn append_track_dedup_true_skips_existing() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(3));
        q.append_track(track(1, "/p/1.flac"), true);
        assert_eq!(q.len(), 3);
    }

    #[test]
    fn append_track_dedup_false_allows_duplicate() {
        let mut q = PlaybackQueue::new();
        q.set_tracks(sample_tracks(3));
        q.append_track(track(1, "/p/1.flac"), false);
        assert_eq!(q.len(), 4);
        let ids: Vec<i64> = q.tracks_vec().iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![0, 1, 2, 1]);
    }

    fn ids(q: &PlaybackQueue) -> Vec<i64> {
        q.tracks_vec().iter().map(|t| t.id).collect()
    }

    fn picks(ids: std::ops::Range<i64>) -> Vec<Rc<Track>> {
        ids.map(|id| track(id, &format!("/mix/{id}"))).collect()
    }

    #[test]
    fn mixing_inserts_after_the_current_and_every_upcoming_track() {
        let mut q = PlaybackQueue::new();
        let list = (1..=4).map(|id| track(id, &format!("/{id}"))).collect();
        q.set_tracks_and_play_at(list, 1, QueueSource::Playlist(9));
        let plan = q.mix_plan();
        assert_eq!(plan.anchors, 3);
        assert_eq!(plan.basis, vec![1, 2, 3, 4]);

        assert!(q.mix_in(&plan.snapshot, picks(100..106), &[1, 3, 2]));
        assert_eq!(ids(&q), vec![1, 2, 100, 3, 101, 102, 103, 4, 104, 105]);
        assert_eq!(q.current_index(), Some(1));
        assert!(!q.is_custom());
        assert_eq!(q.source(), QueueSource::Unknown);
    }

    #[test]
    fn mixing_again_replaces_the_upcoming_mix_and_keeps_what_was_heard() {
        let mut q = PlaybackQueue::new();
        let list = (1..=3).map(|id| track(id, &format!("/{id}"))).collect();
        q.set_tracks_and_play_at(list, 0, QueueSource::Unknown);
        let plan = q.mix_plan();
        assert!(q.mix_in(&plan.snapshot, picks(100..103), &[1, 1, 1]));
        assert_eq!(ids(&q), vec![1, 100, 2, 101, 3, 102]);
        q.play_track_at(2);

        let plan = q.mix_plan();
        assert_eq!(plan.basis, vec![1, 2, 3]);
        assert_eq!(plan.keep, vec![1, 100, 2, 3]);
        assert_eq!(plan.anchors, 2);
        assert!(q.mix_in(&plan.snapshot, picks(200..204), &[2, 2]));
        assert_eq!(ids(&q), vec![1, 100, 2, 200, 201, 3, 202, 203]);
        assert_eq!(q.current_index(), Some(2));
    }

    #[test]
    fn a_short_mix_fills_the_first_gaps_only() {
        let mut q = PlaybackQueue::new();
        let list = (1..=3).map(|id| track(id, &format!("/{id}"))).collect();
        q.set_tracks_and_play_at(list, 0, QueueSource::Unknown);
        let plan = q.mix_plan();
        assert!(q.mix_in(&plan.snapshot, picks(100..103), &[2, 2, 2]));
        assert_eq!(ids(&q), vec![1, 100, 101, 2, 102, 3]);
    }

    #[test]
    fn a_stale_plan_changes_nothing() {
        let mut q = PlaybackQueue::new();
        let list = (1..=3).map(|id| track(id, &format!("/{id}"))).collect();
        q.set_tracks_and_play_at(list, 0, QueueSource::Unknown);
        let plan = q.mix_plan();
        q.remove_track_at(2);
        assert!(!q.mix_in(&plan.snapshot, picks(100..103), &[1, 1, 1]));
        assert_eq!(ids(&q), vec![1, 2]);

        let plan = q.mix_plan();
        q.next_track();
        assert!(!q.mix_in(&plan.snapshot, picks(100..103), &[1, 1]));
        assert_eq!(ids(&q), vec![1, 2]);
    }

    #[test]
    fn mixing_a_hand_built_queue_keeps_it_protected() {
        let mut q = PlaybackQueue::new();
        q.append_tracks(vec![track(1, "/1"), track(2, "/2")], false);
        q.play_track_at(0);
        let plan = q.mix_plan();
        assert!(q.mix_in(&plan.snapshot, picks(100..102), &[1, 1]));
        assert!(q.is_custom());
    }

    #[test]
    fn mixed_tracks_follow_their_anchor_when_shuffle_is_turned_off() {
        let mut q = PlaybackQueue::new();
        q.set_shuffle(true);
        let list = (1..=5).map(|id| track(id, &format!("/{id}"))).collect();
        q.set_tracks_and_play_at(list, 0, QueueSource::Unknown);
        let plan = q.mix_plan();
        assert!(q.mix_in(&plan.snapshot, picks(100..105), &[1, 1, 1, 1, 1]));
        let shuffled = ids(&q);
        for pair in shuffled.chunks(2) {
            assert!(pair[0] < 100 && pair[1] >= 100);
        }

        q.set_shuffle(false);
        let anchor_of = |mixed: i64| {
            let pos = shuffled.iter().position(|&id| id == mixed).unwrap();
            shuffled[pos - 1]
        };
        let restored = ids(&q);
        assert_eq!(restored.len(), 10);
        for pair in restored.chunks(2) {
            assert_eq!(anchor_of(pair[1]), pair[0]);
        }
        assert_eq!(
            restored
                .iter()
                .copied()
                .filter(|id| *id < 100)
                .collect::<Vec<_>>(),
            vec![1, 2, 3, 4, 5]
        );
    }

    #[test]
    fn a_new_queue_forgets_what_was_mixed_in() {
        let mut q = PlaybackQueue::new();
        let list = (1..=2).map(|id| track(id, &format!("/{id}"))).collect();
        q.set_tracks_and_play_at(list, 0, QueueSource::Unknown);
        let plan = q.mix_plan();
        assert!(q.mix_in(&plan.snapshot, picks(100..102), &[1, 1]));

        let mixed_queue: Vec<Rc<Track>> = q.tracks_vec();
        q.set_tracks_and_play_at(mixed_queue, 0, QueueSource::Unknown);
        assert_eq!(q.mix_plan().basis, vec![1, 100, 2, 101]);
    }

    #[test]
    fn a_continuation_goes_after_the_last_track_and_keeps_the_queue_generated() {
        let mut q = PlaybackQueue::new();
        let list = (1..=3).map(|id| track(id, &format!("/{id}"))).collect();
        q.set_tracks_and_play_at(list, 2, QueueSource::Playlist(9));
        let snapshot = q.snapshot();
        assert_eq!(snapshot.ids(), &[1, 2, 3]);

        let mut unavailable = (*track(101, "/gone")).clone();
        unavailable.available = false;
        let continuation = vec![track(100, "/100"), Rc::new(unavailable), track(102, "/102")];
        assert_eq!(q.continue_with(&snapshot, continuation), Some(3));
        assert_eq!(ids(&q), vec![1, 2, 3, 100, 102]);
        assert_eq!(q.current_index(), Some(2));
        assert!(!q.is_custom());
        assert_eq!(q.source(), QueueSource::Unknown);
    }

    #[test]
    fn a_continuation_is_dropped_when_the_queue_moved_on() {
        let mut q = PlaybackQueue::new();
        let list = (1..=2).map(|id| track(id, &format!("/{id}"))).collect();
        q.set_tracks_and_play_at(list, 1, QueueSource::Unknown);
        let snapshot = q.snapshot();
        q.append_track(track(5, "/5"), false);
        assert_eq!(q.continue_with(&snapshot, picks(100..102)), None);

        let snapshot = q.snapshot();
        assert!(q.next_track().is_some());
        assert_eq!(q.continue_with(&snapshot, picks(100..102)), None);
        let snapshot = q.snapshot();
        assert_eq!(q.continue_with(&snapshot, Vec::new()), None);
        assert_eq!(ids(&q), vec![1, 2, 5]);
    }

    #[test]
    fn a_queue_that_ended_continues_after_its_last_track() {
        let mut q = PlaybackQueue::new();
        let list = (1..=2).map(|id| track(id, &format!("/{id}"))).collect();
        q.set_tracks_and_play_at(list, 1, QueueSource::Unknown);
        assert!(q.next_track().is_none());
        let snapshot = q.snapshot();
        assert_eq!(q.continue_with(&snapshot, picks(100..102)), Some(2));
        assert_eq!(q.play_track_at(2).map(|t| t.id), Some(100));
    }

    #[test]
    fn a_continuation_of_a_shuffled_queue_also_ends_its_original_order() {
        let mut q = PlaybackQueue::new();
        q.set_shuffle(true);
        let list = (1..=4).map(|id| track(id, &format!("/{id}"))).collect();
        q.set_tracks_and_play_at(list, 0, QueueSource::Unknown);
        let last = q.len() - 1;
        q.play_track_at(last);
        let snapshot = q.snapshot();
        assert_eq!(q.continue_with(&snapshot, picks(100..102)), Some(4));
        assert_eq!(ids(&q)[4..], [100, 101]);

        q.set_shuffle(false);
        assert_eq!(ids(&q), vec![1, 2, 3, 4, 100, 101]);
    }
}
