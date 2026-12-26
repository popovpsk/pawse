use std::{
    cell::RefCell,
    collections::HashSet,
    io::Read,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    time::Duration,
};

use crate::playback_opener::AfterLoad;
use audio_engine::{AudioEngine, EngineEvent, EngineManager};
use audio_output::{AudioOutput, Output};
use gpui::{App, AppContext, AsyncApp, BorrowAppContext, Entity, EventEmitter, Global};
use gpui_component::WindowExt;
use gpui_component::notification::Notification;
use music_library::Track;

use crate::cover_art_cache::CoverArtCache;
use crate::library_service::{LibraryEvent, LibraryService};
use crate::playback_queue::QueueSource;

#[derive(Clone)]
pub struct Services {
    pub player: Rc<crate::cast::Player>,
    pub output: Arc<Output>,
    pub equalizer: Arc<equalizer::Control>,
    pub normalization: crate::normalization::Normalization,
    pub engine_event_bus: Entity<EngineEventsBus>,
    pub playback_status: Entity<crate::playback_status::PlaybackStatus>,
    pub library: Arc<LibraryService>,
    pub remote_media: crate::remote_media::RemoteMedia,
    pub cache_fill: Entity<crate::cache_fill::CacheFill>,
    pub artist_cards: Entity<crate::artist_card::ArtistCards>,
    pub torrents: Arc<crate::servers::torrent::TorrentHost>,
    pub album_export: Entity<crate::album_export::AlbumExport>,
    pub is_buffering: Arc<AtomicBool>,
    pub resume_at: Rc<std::cell::Cell<Option<(i64, u64)>>>,
    pub resume_playing: Rc<std::cell::Cell<bool>>,
    pub library_event_bus: Entity<LibraryEventsBus>,
    pub playback_queue: Rc<RefCell<crate::playback_queue::PlaybackQueue>>,
    pub cover_art_cache: Rc<RefCell<CoverArtCache>>,
    pub current_position_ms: Arc<AtomicU64>,
    pub current_duration_ms: Arc<AtomicU64>,
    /// Last-loaded track's DSD rate, cached outside the one-shot
    /// `EngineEvent::Loaded` event so it survives window teardown/rebuild
    /// (e.g. macOS close + dock-icon reopen, which recreates `NowPlaying`
    /// without reloading the track). 0 means "not DSD" — `dsd_rate` is
    /// never legitimately zero (`dsd::DsdSource::open` itself rejects it).
    pub current_dsd_rate: Arc<AtomicU32>,
    pub is_playing: Arc<AtomicBool>,
    pub playlist_popup_bus: Entity<crate::playlist_popup::PlaylistPopupBus>,
    pub lang_event_bus: Entity<crate::localization::LangEventBus>,
    pub library_watcher: Rc<RefCell<Option<crate::library_watcher::LibraryWatcher>>>,
    pub watcher_ping_tx: flume::Sender<()>,
    pub remote_handle: pawse_remote::StateHandle,
    pub remote_state_rx: pawse_remote::StateRx,
    pub remote_command_tx: pawse_remote::CommandSink,
    pub remote_server: Rc<RefCell<Option<pawse_remote::RemoteServer>>>,
    remote_queue_cache: Rc<RefCell<RemoteQueueCache>>,
    library_rev: Arc<AtomicU64>,
    lyrics_rev: Arc<AtomicU64>,
}

type RemoteQueueCache = Option<(u64, Arc<Vec<pawse_remote::QueueItem>>)>;

impl Services {
    pub fn initialize(cx: &mut App) -> Self {
        let output = Arc::new(Output::new());
        let torrents = crate::torrent_settings::torrent_host(
            cx.global::<crate::settings_store::SettingsStore>(),
        );
        let remote_media = crate::remote_media::RemoteMedia::default();
        remote_media.set_cache_limit(
            cx.global::<crate::settings_store::SettingsStore>()
                .network_cache_bytes(),
            cx.background_executor(),
        );
        let equalizer = Arc::new(equalizer::Control::new(
            cx.global::<crate::settings_store::SettingsStore>()
                .equalizer()
                .active_bands(),
        ));
        let normalization_switch = Arc::new(loudness::Switch::new(
            cx.global::<crate::settings_store::SettingsStore>()
                .volume_normalization(),
        ));
        let audio_engine = Rc::new(AudioEngine::with_resolver(
            output.clone(),
            remote_media.resolver(),
            equalizer.clone(),
            normalization_switch.clone(),
        ));
        let engine_manager = Rc::new(EngineManager::new(audio_engine).start(cx));
        let engine_event_bus = cx.new(|_| EngineEventsBus);
        let playback_status = crate::playback_status::PlaybackStatus::create(&engine_event_bus, cx);

        let (library_event_tx, library_event_rx) = flume::unbounded();
        let library = Arc::new(LibraryService::new(
            library_event_tx,
            cx.background_executor().clone(),
            cx.global::<crate::settings_store::SettingsStore>()
                .artists_grouping(),
            cx.global::<crate::settings_store::SettingsStore>()
                .folder_playlists(),
        ));
        {
            let settings = cx.global::<crate::settings_store::SettingsStore>();
            library.set_lyrics_prefs(
                settings.lyrics_from_internet(),
                settings.lyrics_prefer_web(),
            );
        }
        let executor = cx.background_executor().clone();
        let normalization = crate::normalization::Normalization::new(
            normalization_switch,
            library.repo(),
            remote_media.clone(),
            Arc::new(move |job| {
                executor
                    .spawn_with_priority(gpui::Priority::Low, async move { job() })
                    .detach();
            }),
        );
        let library_event_bus = cx.new(|_| LibraryEventsBus);
        let library_event_bus_clone = library_event_bus.clone();
        let album_export = crate::album_export::AlbumExport::create(&library_event_bus, cx);

        cx.spawn(async move |cx| {
            while let Ok(event) = library_event_rx.recv_async().await {
                cx.update(|cx| {
                    // If a playlist that's currently backing the playback
                    // queue has its track list changed, sync the queue first
                    // so subscribers (queue_view, etc.) see fresh state when
                    // they receive the emitted event below.
                    if let LibraryEvent::PlaylistTracksChanged { playlist_id } = &event {
                        sync_queue_with_playlist(*playlist_id, cx);
                    }
                    if matches!(&event, LibraryEvent::PlaylistsChanged) {
                        detach_queue_from_gone_playlist(cx);
                    }
                    if matches!(&event, LibraryEvent::CatalogChanged) {
                        remap_queue_after_rescan(cx);
                    }
                    if let LibraryEvent::RemoteMoved { config } = &event {
                        crate::remote_settings::server_moved(config, cx);
                    }
                    if matches!(&event, LibraryEvent::TagsSaved) {
                        let cache = cx.global::<Services>().cover_art_cache.clone();
                        cache.borrow_mut().clear(cx);
                    }
                    if let Some((ids, liked)) = event.liked_update() {
                        let queue = cx.global::<Services>().playback_queue.clone();
                        let mut queue = queue.borrow_mut();
                        for id in ids {
                            queue.set_track_liked(id, liked);
                        }
                    }
                    let library_changed = matches!(
                        &event,
                        LibraryEvent::TrackLikedChanged { .. }
                            | LibraryEvent::LikesImported { .. }
                            | LibraryEvent::PlaylistsChanged
                            | LibraryEvent::PlaylistTracksChanged { .. }
                            | LibraryEvent::CatalogChanged
                    );
                    if matches!(&event, LibraryEvent::CatalogChanged) {
                        cx.global::<Services>()
                            .lyrics_rev
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    if library_changed {
                        publish_remote_library_change(cx);
                    }
                    if let LibraryEvent::LyricsChanged { track_id } = &event
                        && current_track_id(cx) == Some(*track_id)
                    {
                        publish_remote_lyrics_change(cx);
                    }
                    notify_scan_event(&event, cx);
                    library_event_bus_clone.update(cx, |_, cx| cx.emit(event));
                });
            }
        })
        .detach();

        let (watcher_ping_tx, watcher_ping_rx) = flume::bounded::<()>(1);
        let watcher_library = library.clone();
        cx.spawn(async move |cx| {
            while watcher_ping_rx.recv_async().await.is_ok() {
                cx.update(|cx| {
                    let folders = cx
                        .global::<crate::settings_store::SettingsStore>()
                        .music_folders()
                        .to_vec();
                    watcher_library.watched_change(folders);
                });
            }
        })
        .detach();

        let player = crate::cast::Player::new(
            engine_manager,
            output.signal_tap(),
            Arc::new(crate::playback_opener::LibraryBackend {
                media: remote_media.clone(),
                library: library.clone(),
                normalization: normalization.clone(),
            }),
            library.clone(),
            remote_media.resolver(),
            cx,
        );

        let playlist_popup_bus = cx.new(|_| crate::playlist_popup::PlaylistPopupBus);
        let lang_event_bus = cx.new(|_| crate::localization::LangEventBus);

        let (remote_handle, remote_state_rx) = pawse_remote::channel();
        let (remote_command_tx, remote_command_rx) = pawse_remote::commands();

        cx.spawn(async move |cx| {
            while let Ok(command) = remote_command_rx.recv_async().await {
                cx.update(|cx| apply_remote_command(cx, command));
            }
        })
        .detach();

        let artist_cards = crate::artist_card::ArtistCards::create(
            library.clone(),
            &library_event_bus,
            &lang_event_bus,
            cx,
        );

        Services {
            output,
            equalizer,
            normalization,
            player,
            engine_event_bus,
            playback_status,
            library,
            library_event_bus,
            playback_queue: Rc::new(RefCell::new(crate::playback_queue::PlaybackQueue::new())),
            cover_art_cache: Rc::new(RefCell::new(CoverArtCache::new())),
            current_position_ms: Arc::new(AtomicU64::new(0)),
            current_duration_ms: Arc::new(AtomicU64::new(0)),
            current_dsd_rate: Arc::new(AtomicU32::new(0)),
            is_playing: Arc::new(AtomicBool::new(false)),
            playlist_popup_bus,
            lang_event_bus,
            library_watcher: Rc::new(RefCell::new(None)),
            watcher_ping_tx,
            remote_handle,
            remote_state_rx,
            remote_command_tx,
            remote_server: Rc::new(RefCell::new(None)),
            remote_queue_cache: Rc::new(RefCell::new(None)),
            library_rev: Arc::new(AtomicU64::new(0)),
            lyrics_rev: Arc::new(AtomicU64::new(0)),
            remote_media,
            cache_fill: cx.new(|_| crate::cache_fill::CacheFill::default()),
            artist_cards,
            album_export,
            torrents,
            is_buffering: Arc::new(AtomicBool::new(false)),
            resume_at: Rc::new(std::cell::Cell::new(None)),
            resume_playing: Rc::new(std::cell::Cell::new(false)),
        }
    }

    pub fn play_track(&self, track: &Track) {
        self.start_track(track, AfterLoad::Play);
    }

    /// Like `play_track` but skips the 300ms fade-in for gapless transitions.
    pub fn play_track_gapless(&self, track: &Track) {
        self.start_track(track, AfterLoad::PlayGapless);
    }

    /// Load a track into the engine without starting playback. Fires
    /// `EngineEvent::Loaded` so subscribers (now-playing, queue view) update,
    /// but leaves the engine paused at position 0.
    pub fn load_track(&self, track: &Track) {
        self.start_track(track, AfterLoad::Stay);
    }

    pub fn stop_playback(&self) {
        self.player.stop();
    }

    fn start_track(&self, track: &Track, after: AfterLoad) {
        self.current_position_ms.store(0, Ordering::Relaxed);
        self.player.start(track, after);
    }

    pub fn volume_locked(&self) -> bool {
        if self.player.is_casting() {
            self.player.leaves_volume_to_device()
        } else {
            self.output.volume_locked()
        }
    }
}

impl Services {
    pub fn shutdown(&self) {
        self.normalization.shutdown();
        self.output.shutdown();
        self.player.shutdown();
    }

    pub fn snapshot_playback(&self) -> crate::settings_store::PlaybackState {
        let queue = self.playback_queue.borrow();
        // The queue holds `Rc<Track>` for cheap cloning during scroll/clicks;
        // persistence needs owned `Track`, so deep-clone here (rare: app quit /
        // track change).
        crate::settings_store::PlaybackState {
            queue: queue.tracks_vec().iter().map(|t| (**t).clone()).collect(),
            original_queue: queue
                .original_order_vec()
                .map(|v| v.iter().map(|t| (**t).clone()).collect()),
            current_index: queue.current_index(),
            position_ms: self.current_position_ms.load(Ordering::Relaxed),
            shuffle: queue.shuffle(),
            repeat: queue.repeat().into(),
            source: queue.source().into(),
            custom: queue.is_custom(),
        }
    }
}

fn notify_scan_event(event: &LibraryEvent, cx: &mut App) {
    let notification = match event {
        LibraryEvent::ScanFailed => {
            Notification::error(crate::localization::tr().library_update_failed.clone())
        }
        LibraryEvent::ScanFolderUnavailable { folder } => {
            Notification::warning(crate::localization::tr().library_folder_unavailable(folder))
        }
        LibraryEvent::TagsSaved => {
            Notification::success(crate::localization::tr().tags_saved.clone())
        }
        _ => return,
    };
    let Some(handle) = crate::main_window(cx) else {
        return;
    };
    let _ = handle.update(cx, |_, window, cx| {
        window.push_notification(notification, cx);
    });
}

/// If the active playback queue is backed by the given playlist, replace its
/// track list with a fresh copy from the library, preserving the currently-
/// playing track by id. Also snapshots the new queue into the settings store
/// so the on-disk `playback` block doesn't reference a track that was just
/// removed. No-op otherwise.
fn sync_queue_with_playlist(playlist_id: i64, cx: &mut App) {
    let services = cx.global::<Services>();
    let matches = matches!(
        services.playback_queue.borrow().source(),
        crate::playback_queue::QueueSource::Playlist(id) if id == playlist_id,
    );
    if !matches {
        return;
    }
    let new_tracks = services.library.tracks_for_playlist(playlist_id);
    services
        .playback_queue
        .borrow_mut()
        .refresh_keeping_current(new_tracks.into_iter().map(Rc::new).collect());
    save_playback(cx);
}

fn detach_queue_from_gone_playlist(cx: &mut App) {
    let services = cx.global::<Services>();
    let crate::playback_queue::QueueSource::Playlist(playlist_id) =
        services.playback_queue.borrow().source()
    else {
        return;
    };
    if services
        .library
        .playlists()
        .iter()
        .any(|playlist| playlist.id == playlist_id)
    {
        return;
    }
    services
        .playback_queue
        .borrow_mut()
        .set_source(crate::playback_queue::QueueSource::Unknown);
    save_playback(cx);
}

fn advance_on_track_end(cx: &mut App) {
    let timer_stop = crate::sleep_timer::stop_at_track_end(cx);
    let services = cx.global::<Services>();
    let stop = timer_stop
        || services.playback_queue.borrow().repeat()
            == crate::playback_queue::RepeatMode::StopAfterTrack;
    let last = services
        .playback_queue
        .borrow()
        .current_track()
        .map(|t| t.id);
    let next = services.playback_queue.borrow_mut().next_track().cloned();
    match next {
        Some(track) => {
            if stop {
                services.load_track(&track);
            } else {
                services.play_track_gapless(&track);
            }
            save_playback(cx);
        }
        None if !stop => {
            if let Some(last) = last {
                crate::similar_tracks::continue_ended_queue(last, cx);
            }
        }
        None => {}
    }
}

fn remap_queue_after_rescan(cx: &mut App) {
    let services = cx.global::<Services>().clone();
    let keys: Vec<(String, i32)> = {
        let queue = services.playback_queue.borrow();
        if queue.is_empty() {
            return;
        }
        let mut keys: Vec<(String, i32)> = queue
            .tracks_vec()
            .iter()
            .map(|t| (t.path.clone(), t.start_offset_ms))
            .collect();
        if let Some(orig) = queue.original_order_vec() {
            keys.extend(orig.iter().map(|t| (t.path.clone(), t.start_offset_ms)));
        }
        keys
    };

    let fresh: std::collections::HashMap<(String, i32), Rc<Track>> = services
        .library
        .tracks_by_keys(&keys)
        .into_iter()
        .map(|t| ((t.path.clone(), t.start_offset_ms), Rc::new(t)))
        .collect();

    if fresh.is_empty() {
        return;
    }

    services
        .playback_queue
        .borrow_mut()
        .remap_to_fresh_tracks(&fresh);
    save_playback(cx);
}

pub fn drop_from_restored_queue(gone: &HashSet<i64>, cx: &mut App) {
    if gone.is_empty() {
        return;
    }
    let restored = current_track_id(cx);
    let services = cx.global::<Services>();
    services.playback_queue.borrow_mut().drop_tracks(gone);
    let mut state = services.snapshot_playback();
    if current_track_id(cx) == restored {
        state.position_ms = cx
            .global::<crate::settings_store::SettingsStore>()
            .playback()
            .position_ms;
    }
    store_playback(state, cx);
    publish_remote_state(cx);
}

pub fn save_playback(cx: &mut App) {
    let state = cx.global::<Services>().snapshot_playback();
    store_playback(state, cx);
}

fn store_playback(state: crate::settings_store::PlaybackState, cx: &mut App) {
    if let Err(e) = cx
        .global_mut::<crate::settings_store::SettingsStore>()
        .set_playback(state)
    {
        crate::settings_store::notify_save_error(cx, e);
    }
}

pub fn apply_remote_state(cx: &mut App) {
    let store = cx.global::<crate::settings_store::SettingsStore>();
    let enabled = store.remote_enabled();
    let port = store.remote_port();
    let services = cx.global::<Services>().clone();

    let ready = {
        let mut slot = services.remote_server.borrow_mut();
        *slot = None;
        if enabled {
            let (server, ready) = pawse_remote::spawn(
                std::net::SocketAddr::from(([0, 0, 0, 0], port)),
                services.remote_state_rx.clone(),
                services.remote_command_tx.clone(),
                Arc::new(
                    services
                        .library
                        .library_access()
                        .with_remote_media(services.remote_media.clone()),
                ),
            );
            *slot = Some(server);
            Some(ready)
        } else {
            None
        }
    };

    if enabled {
        force_publish_remote_state(cx);
    } else {
        services
            .remote_handle
            .publish(pawse_remote::PlayerState::idle());
    }

    if let Some(ready) = ready {
        cx.spawn(async move |cx| {
            if let Ok(Err(err)) = ready.await {
                cx.update(|cx| notify_remote_error(cx, port, &err));
            }
        })
        .detach();
    }
}

fn notify_remote_error(cx: &mut App, port: u16, err: &str) {
    let s = crate::localization::tr();
    let Some(handle) = crate::main_window(cx) else {
        return;
    };
    let message = s.remote_start_failed(port, err);
    let title = s.settings.clone();
    let _ = handle.update(cx, |_, window, cx| {
        window.push_notification(Notification::error(message).title(title), cx);
    });
}

pub fn toggle_play_pause(cx: &mut App) -> Option<bool> {
    let services = cx.global::<Services>();
    let current = services.playback_queue.borrow().current_track().cloned()?;
    let was_playing = services.is_playing.fetch_xor(true, Ordering::Relaxed);
    if was_playing {
        services.player.pause();
    } else {
        resume_or_load(services, &current);
    }
    Some(!was_playing)
}

pub fn play(cx: &mut App) {
    let services = cx.global::<Services>();
    let Some(current) = services.playback_queue.borrow().current_track().cloned() else {
        return;
    };
    services.is_playing.store(true, Ordering::Relaxed);
    resume_or_load(services, &current);
}

fn resume_or_load(services: &Services, current: &Track) {
    if services.current_duration_ms.load(Ordering::Relaxed) == 0 {
        services.play_track(current);
    } else {
        services.player.play();
    }
}

pub fn pause(cx: &mut App) {
    let services = cx.global::<Services>();
    services.is_playing.store(false, Ordering::Relaxed);
    services.player.pause();
}

pub fn play_next(cx: &mut App) {
    let services = cx.global::<Services>();
    let next = services.playback_queue.borrow_mut().skip_to_next().cloned();
    if let Some(track) = next {
        services.play_track(&track);
        save_playback(cx);
    }
}

pub fn play_previous(cx: &mut App) {
    let services = cx.global::<Services>();
    let position_secs = services.current_position_ms.load(Ordering::Relaxed) as f32 / 1000.0;
    let previous = {
        let mut queue = services.playback_queue.borrow_mut();
        match queue.previous(position_secs) {
            crate::playback_queue::PreviousAction::SeekToStart => None,
            crate::playback_queue::PreviousAction::PreviousTrack(track) => Some(track.clone()),
        }
    };
    match previous {
        None => {
            services.player.seek(0.0);
            services.player.play();
        }
        Some(track) => {
            services.play_track(&track);
            save_playback(cx);
        }
    }
}

pub fn seek_to_ms(cx: &mut App, position_ms: u64) {
    let services = cx.global::<Services>();
    if services.playback_queue.borrow().current_track().is_none() {
        return;
    }
    let duration = services.current_duration_ms.load(Ordering::Relaxed);
    if duration == 0 {
        return;
    }
    let clamped = position_ms.min(duration);
    let ratio = (clamped as f32 / duration as f32).clamp(0.0, 1.0);
    services
        .current_position_ms
        .store(clamped, Ordering::Relaxed);
    services.player.seek(ratio);
}

pub fn play_queue_index(cx: &mut App, index: usize) {
    let services = cx.global::<Services>();
    let track = services
        .playback_queue
        .borrow_mut()
        .play_track_at(index)
        .cloned();
    if let Some(track) = track {
        services.play_track(&track);
        save_playback(cx);
    }
}

fn remove_queue_index(cx: &mut App, index: usize) {
    let services = cx.global::<Services>();
    let outcome = services.playback_queue.borrow_mut().remove_track_at(index);
    match outcome {
        crate::playback_queue::RemoveOutcome::PlayNext(next) => {
            if services.is_playing.load(Ordering::Relaxed) {
                services.play_track(&next);
            } else {
                services.load_track(&next);
            }
        }
        crate::playback_queue::RemoveOutcome::Stopped => {
            services.current_position_ms.store(0, Ordering::Relaxed);
            services.stop_playback();
        }
        crate::playback_queue::RemoveOutcome::Unaffected => {}
    }
    queue_mutated(cx);
}

fn apply_remote_command(cx: &mut App, command: pawse_remote::Command) {
    match command {
        pawse_remote::Command::PlayPause => {
            toggle_play_pause(cx);
        }
        pawse_remote::Command::Next => play_next(cx),
        pawse_remote::Command::Prev => play_previous(cx),
        pawse_remote::Command::Seek { position_ms } => seek_to_ms(cx, position_ms),
        pawse_remote::Command::PlayAt { index } => play_queue_index(cx, index),
        pawse_remote::Command::RemoveAt { index } => remove_queue_index(cx, index),
        pawse_remote::Command::Refresh => force_publish_remote_state(cx),
        pawse_remote::Command::SetShuffle { on } => set_shuffle(cx, on),
        pawse_remote::Command::SetRepeat { mode } => set_repeat(cx, repeat_from_remote(mode)),
        pawse_remote::Command::SetVolume { volume } => set_volume(cx, volume),
        pawse_remote::Command::PlayArtistTrack {
            artist_id,
            track_id,
            full,
        } => {
            let tracks = library(cx).artist_display_tracks(artist_id, full);
            play_from(cx, tracks, track_id, QueueSource::Unknown);
        }
        pawse_remote::Command::QueueArtistTrack {
            artist_id,
            track_id,
            full,
        } => {
            let tracks = library(cx).artist_display_tracks(artist_id, full);
            queue_one(cx, tracks, track_id);
        }
        pawse_remote::Command::QueueArtistAlbum {
            artist_id,
            album_id,
            full,
        } => {
            let tracks = library(cx).artist_display_tracks(artist_id, full);
            queue_all(cx, tracks.into_iter().filter(|t| t.album_id == album_id));
        }
        pawse_remote::Command::PlayAlbumTrack { album_id, track_id } => {
            let tracks = library(cx).tracks_for_album(album_id);
            play_from(cx, tracks, track_id, QueueSource::Unknown);
        }
        pawse_remote::Command::QueueAlbumTrack { album_id, track_id } => {
            let tracks = library(cx).tracks_for_album(album_id);
            queue_one(cx, tracks, track_id);
        }
        pawse_remote::Command::QueueAlbum { album_id } => {
            let tracks = library(cx).tracks_for_album(album_id);
            queue_all(cx, tracks);
        }
        pawse_remote::Command::PlayPlaylistTrack {
            playlist_id,
            track_id,
        } => {
            let tracks = library(cx).tracks_for_playlist(playlist_id);
            play_from(cx, tracks, track_id, QueueSource::Playlist(playlist_id));
        }
        pawse_remote::Command::QueuePlaylistTrack {
            playlist_id,
            track_id,
        } => {
            let tracks = library(cx).tracks_for_playlist(playlist_id);
            queue_one(cx, tracks, track_id);
        }
        pawse_remote::Command::QueuePlaylist { playlist_id } => {
            let tracks = library(cx).tracks_for_playlist(playlist_id);
            queue_all(cx, tracks);
        }
        pawse_remote::Command::PlayLikedTrack { track_id } => {
            let tracks = library(cx).liked_tracks();
            play_from(cx, tracks, track_id, QueueSource::Unknown);
        }
        pawse_remote::Command::QueueLikedTrack { track_id } => {
            let tracks = library(cx).liked_tracks();
            queue_one(cx, tracks, track_id);
        }
        pawse_remote::Command::QueueLiked => {
            let tracks = library(cx).liked_tracks();
            queue_all(cx, tracks);
        }
        pawse_remote::Command::FindLyrics { track_id } => find_lyrics(cx, track_id),
    }
}

fn current_track_id(cx: &App) -> Option<i64> {
    cx.global::<Services>()
        .playback_queue
        .borrow()
        .current_track()
        .map(|t| t.id)
}

pub(crate) fn find_lyrics(cx: &mut App, track_id: i64) {
    let settings = cx.global::<crate::settings_store::SettingsStore>();
    let online = settings.lyrics_from_internet();
    let prefer_web = settings.lyrics_prefer_web();
    let services = cx.global::<Services>();
    let current = services.playback_queue.borrow().current_track().cloned();
    let Some(track) = current.filter(|t| online && t.id == track_id) else {
        publish_remote_lyrics_change(cx);
        return;
    };
    let access = services.library.lyrics_access();
    let Some(searching) = access.begin_search(track_id) else {
        return;
    };
    let epoch = access.fetch_epoch();
    cx.spawn(async move |cx| {
        let written = net_runtime::unblock(move || {
            let _searching = searching;
            let variants = access.variants(track_id);
            let searched = variants
                .iter()
                .any(|v| v.source == music_library::lyrics_source::WEB);
            let has_own = !music_library::lyrics_source::choices(&variants, prefer_web).is_empty();
            if searched || (has_own && !prefer_web) {
                return false;
            }
            let duration_secs = track.duration_ms.map(|ms| (ms / 1000) as u64);
            access.look_up(track.id, track.title, track.album_id, duration_secs, epoch)
        })
        .await;
        if !written {
            cx.update(publish_remote_lyrics_change);
        }
    })
    .detach();
}

fn library(cx: &App) -> &LibraryService {
    &cx.global::<Services>().library
}

fn play_from(cx: &mut App, tracks: Vec<Track>, track_id: i64, source: QueueSource) {
    let Some(index) = tracks.iter().position(|t| t.id == track_id) else {
        return;
    };
    let tracks: Vec<Rc<Track>> = tracks.into_iter().map(Rc::new).collect();
    crate::track_list::replace_queue_and_play(tracks, index, source, cx);
}

fn queue_one(cx: &mut App, tracks: Vec<Track>, track_id: i64) {
    if let Some(track) = tracks.into_iter().find(|t| t.id == track_id) {
        crate::track_list::append_tracks_to_queue(vec![Rc::new(track)], cx);
    }
}

fn queue_all(cx: &mut App, tracks: impl IntoIterator<Item = Track>) {
    let tracks: Vec<Rc<Track>> = tracks.into_iter().map(Rc::new).collect();
    crate::track_list::append_tracks_to_queue(tracks, cx);
}

pub fn toggle_shuffle(cx: &mut App) {
    let on = !cx.global::<Services>().playback_queue.borrow().shuffle();
    set_shuffle(cx, on);
}

pub fn set_shuffle(cx: &mut App, on: bool) {
    {
        let services = cx.global::<Services>();
        let mut queue = services.playback_queue.borrow_mut();
        if queue.shuffle() == on {
            return;
        }
        queue.set_shuffle(on);
    }
    playback_mode_changed(cx);
    queue_mutated(cx);
}

pub fn cycle_repeat(cx: &mut App) {
    let next = cx
        .global::<Services>()
        .playback_queue
        .borrow()
        .repeat()
        .cycle();
    set_repeat(cx, next);
}

pub fn set_repeat(cx: &mut App, mode: crate::playback_queue::RepeatMode) {
    {
        let services = cx.global::<Services>();
        let mut queue = services.playback_queue.borrow_mut();
        if queue.repeat() == mode {
            return;
        }
        queue.set_repeat(mode);
    }
    playback_mode_changed(cx);
    save_playback(cx);
    publish_remote_state(cx);
}

pub fn set_volume(cx: &mut App, volume: f32) {
    if !volume.is_finite() {
        return;
    }
    let services = cx.global::<Services>();
    let volume = volume.clamp(0.0, 1.0);
    if services.volume_locked() {
        return;
    }
    if services.player.set_device_volume(volume) {
        cx.update_global::<crate::cast::CastState, _>(|state, _| state.volume = Some(volume));
        publish_remote_state(cx);
        return;
    }
    services.output.set_volume(volume);
    services.player.set_app_volume(volume);
    if let Err(e) = cx
        .global_mut::<crate::settings_store::SettingsStore>()
        .set_volume(volume)
    {
        crate::settings_store::notify_save_error(cx, e);
    }
    publish_remote_state(cx);
}

pub fn effective_volume(cx: &App) -> f32 {
    let player = &cx.global::<Services>().player;
    cx.global::<crate::cast::CastState>()
        .volume
        .filter(|_| player.is_casting() && player.device_volume())
        .unwrap_or_else(|| cx.global::<crate::settings_store::SettingsStore>().volume())
}

fn playback_mode_changed(cx: &mut App) {
    let bus = cx.global::<Services>().library_event_bus.clone();
    bus.update(cx, |_, cx| cx.emit(LibraryEvent::PlaybackModeChanged));
}

fn repeat_to_remote(mode: crate::playback_queue::RepeatMode) -> pawse_remote::RepeatMode {
    match mode {
        crate::playback_queue::RepeatMode::Off => pawse_remote::RepeatMode::Off,
        crate::playback_queue::RepeatMode::All => pawse_remote::RepeatMode::All,
        crate::playback_queue::RepeatMode::One => pawse_remote::RepeatMode::One,
        crate::playback_queue::RepeatMode::StopAfterTrack => {
            pawse_remote::RepeatMode::StopAfterTrack
        }
    }
}

fn repeat_from_remote(mode: pawse_remote::RepeatMode) -> crate::playback_queue::RepeatMode {
    match mode {
        pawse_remote::RepeatMode::Off => crate::playback_queue::RepeatMode::Off,
        pawse_remote::RepeatMode::All => crate::playback_queue::RepeatMode::All,
        pawse_remote::RepeatMode::One => crate::playback_queue::RepeatMode::One,
        pawse_remote::RepeatMode::StopAfterTrack => {
            crate::playback_queue::RepeatMode::StopAfterTrack
        }
    }
}

pub fn queue_mutated(cx: &mut App) {
    let bus = cx.global::<Services>().library_event_bus.clone();
    bus.update(cx, |_, cx| cx.emit(LibraryEvent::QueueChanged));
    save_playback(cx);
    publish_remote_state(cx);
}

pub fn publish_remote_lyrics_change(cx: &mut App) {
    cx.global::<Services>()
        .lyrics_rev
        .fetch_add(1, Ordering::Relaxed);
    publish_remote_state(cx);
}

pub fn publish_remote_library_change(cx: &mut App) {
    cx.global::<Services>()
        .library_rev
        .fetch_add(1, Ordering::Relaxed);
    publish_remote_state(cx);
}

pub fn publish_remote_state(cx: &mut App) {
    if !cx.global::<Services>().remote_handle.is_serving() {
        return;
    }
    force_publish_remote_state(cx);
}

fn force_publish_remote_state(cx: &mut App) {
    let state = build_remote_state(cx);
    cx.global::<Services>().remote_handle.publish(state);
}

impl Global for Services {}

pub struct EngineEventsBus;

impl EngineEventsBus {}

impl EventEmitter<EngineEvent> for EngineEventsBus {}
impl Global for EngineEventsBus {}

pub struct LibraryEventsBus;

impl LibraryEventsBus {}

impl EventEmitter<LibraryEvent> for LibraryEventsBus {}
impl Global for LibraryEventsBus {}

#[allow(clippy::too_many_arguments)]
pub async fn run_engine_events_bus(
    cx: &mut AsyncApp,
    events: flume::Receiver<EngineEvent>,
    engine_event_bus: Entity<EngineEventsBus>,
    current_position_ms: Arc<AtomicU64>,
    current_duration_ms: Arc<AtomicU64>,
    current_dsd_rate: Arc<AtomicU32>,
    is_playing: Arc<AtomicBool>,
    remote: pawse_remote::StateHandle,
) {
    let mut current_duration: Option<Duration> = None;
    let mut prefetched = false;
    let mut loudness = crate::normalization::Tracker::default();
    while let Ok(event) = events.recv_async().await {
        match &event {
            EngineEvent::Preparing { duration } => {
                current_duration = None;
                current_position_ms.store(0, Ordering::Relaxed);
                current_duration_ms.store(
                    duration.map_or(0, |d| d.as_millis() as u64),
                    Ordering::Relaxed,
                );
                current_dsd_rate.store(0, Ordering::Relaxed);
                publish_now_playing(cx);
            }
            EngineEvent::Loaded { params, duration } => {
                current_duration = Some(*duration);
                current_duration_ms.store(duration.as_millis() as u64, Ordering::Relaxed);
                current_dsd_rate.store(params.dsd_rate.unwrap_or(0), Ordering::Relaxed);
                prefetched = false;
                let duration_ms = duration.as_millis() as u64;
                cx.update(|cx| {
                    resume_restored_position(cx, duration_ms);
                    loudness.loaded(cx);
                });
                publish_now_playing(cx);
            }
            EngineEvent::PositionChanged(dur) => {
                current_position_ms.store(dur.as_millis() as u64, Ordering::Relaxed);
                if remote.is_serving() {
                    remote.publish_position(
                        dur.as_millis() as u64,
                        is_playing.load(Ordering::Relaxed),
                    );
                }
                maybe_prefetch_next_track(cx, dur, current_duration, &mut prefetched);
                if loudness.wants_next(*dur, current_duration) {
                    cx.update(|cx| loudness.prepare_next(cx));
                }
            }
            EngineEvent::Playing => {
                is_playing.store(true, Ordering::Relaxed);
                publish_now_playing(cx);
            }
            EngineEvent::Paused => {
                is_playing.store(false, Ordering::Relaxed);
                publish_now_playing(cx);
            }
            EngineEvent::TrackEnded => {
                is_playing.store(false, Ordering::Relaxed);
                cx.update(advance_on_track_end);
                publish_now_playing(cx);
            }
            EngineEvent::Stopped => {
                is_playing.store(false, Ordering::Relaxed);
                current_position_ms.store(0, Ordering::Relaxed);
                current_duration_ms.store(0, Ordering::Relaxed);
                current_dsd_rate.store(0, Ordering::Relaxed);
                publish_now_playing(cx);
            }
            EngineEvent::Buffering(buffering) => {
                let buffering = *buffering;
                cx.update(|cx| {
                    cx.global::<Services>()
                        .is_buffering
                        .store(buffering, Ordering::Relaxed)
                });
                publish_now_playing(cx);
            }
            EngineEvent::Error(message) => {
                is_playing.store(false, Ordering::Relaxed);
                current_duration_ms.store(0, Ordering::Relaxed);
                let message = message.clone();
                cx.update(|cx| {
                    let Some(handle) = crate::main_window(cx) else {
                        log::warn!("playback failed: {message}");
                        return;
                    };
                    let _ = handle.update(cx, |_, window, cx| {
                        window.push_notification(
                            Notification::error(message)
                                .title(crate::localization::tr().playback_failed_title.clone()),
                            cx,
                        );
                    });
                });
                publish_now_playing(cx);
            }
        }
        cx.update(|cx| engine_event_bus.update(cx, |_, cx| cx.emit(event)));
    }
}

fn resume_restored_position(cx: &mut App, duration_ms: u64) {
    let services = cx.global::<Services>();
    let play = services.resume_playing.take();
    let Some((track_id, position_ms)) = services.resume_at.take() else {
        return;
    };
    let current = services
        .playback_queue
        .borrow()
        .current_track()
        .map(|t| t.id);
    if current != Some(track_id) || duration_ms == 0 || position_ms >= duration_ms {
        return;
    }
    services
        .current_position_ms
        .store(position_ms, Ordering::Relaxed);
    services
        .player
        .seek(position_ms as f32 / duration_ms as f32);
    if play {
        services.is_playing.store(true, Ordering::Relaxed);
        services.player.play();
    }
}

fn publish_now_playing(cx: &mut AsyncApp) {
    cx.update(publish_remote_state);
}

fn build_remote_state(cx: &mut App) -> pawse_remote::PlayerState {
    use std::hash::{Hash, Hasher};

    let services = cx.global::<Services>();
    let queue = services.playback_queue.borrow();
    let tracks = queue.tracks_vec();
    let queue_index = queue.current_index();
    let shuffle = queue.shuffle();
    let repeat = repeat_to_remote(queue.repeat());
    let current = queue.current_track().map(|t| {
        (
            t.id,
            t.title.clone(),
            t.album_id,
            t.cover_art_id,
            t.duration_ms.unwrap_or(0).max(0) as u64,
        )
    });
    drop(queue);
    let volume = effective_volume(cx);
    let volume_locked = services.volume_locked();

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for t in tracks.iter() {
        t.id.hash(&mut hasher);
        t.cover_art_id.hash(&mut hasher);
        t.title.hash(&mut hasher);
    }
    let queue_rev = hasher.finish();
    let library_rev = services.library_rev.load(Ordering::Relaxed);
    let lyrics_rev = services.lyrics_rev.load(Ordering::Relaxed);

    let cached = services
        .remote_queue_cache
        .borrow()
        .as_ref()
        .filter(|(rev, _)| *rev == queue_rev)
        .map(|(_, items)| items.clone());
    let queue_items = cached.unwrap_or_else(|| {
        let ids: Vec<i64> = tracks.iter().map(|t| t.id).collect();
        let artists = services.library.track_artists_map(&ids);
        let items: Arc<Vec<pawse_remote::QueueItem>> = Arc::new(
            tracks
                .iter()
                .map(|t| pawse_remote::QueueItem {
                    id: t.id,
                    title: t.title.clone(),
                    artist: artists.get(&t.id).and_then(|a| a.first().cloned()),
                    cover_id: t.cover_art_id,
                })
                .collect(),
        );
        *services.remote_queue_cache.borrow_mut() = Some((queue_rev, items.clone()));
        items
    });

    let Some((track_id, title, album_id, cover_id, duration_ms)) = current else {
        return pawse_remote::PlayerState {
            queue_index,
            queue_rev,
            library_rev,
            lyrics_rev,
            shuffle,
            repeat,
            volume,
            volume_locked,
            queue: queue_items,
            ..pawse_remote::PlayerState::idle()
        };
    };

    let artist = services.library.track_artists(track_id).into_iter().next();
    let album = album_id.and_then(|id| services.library.album_title(id));

    pawse_remote::PlayerState {
        v: pawse_remote::PROTOCOL_VERSION,
        has_track: true,
        track_id: Some(track_id),
        title: Some(title),
        artist,
        album,
        playing: services.is_playing.load(Ordering::Relaxed),
        buffering: services.is_buffering.load(Ordering::Relaxed),
        position_ms: services.current_position_ms.load(Ordering::Relaxed),
        duration_ms,
        cover_id,
        queue_index,
        queue_rev,
        library_rev,
        lyrics_rev,
        shuffle,
        repeat,
        volume,
        volume_locked,
        queue: queue_items,
    }
}

/// If the next track is known and we're within 5 seconds of the end of the
/// current one, warm the OS page cache by reading the first 64 KiB of the next
/// track's file. This eliminates decoder-open latency for gapless transitions,
/// especially on spinning disks.
const REMOTE_PREFETCH_LEAD: Duration = Duration::from_secs(60);

fn maybe_prefetch_next_track(
    cx: &AsyncApp,
    position: &Duration,
    track_duration: Option<Duration>,
    prefetched: &mut bool,
) {
    if *prefetched {
        return;
    }
    let next_is_remote = cx.update(|cx| {
        cx.global::<Services>()
            .playback_queue
            .borrow()
            .peek_next()
            .is_some_and(|t| t.is_remote())
    });
    let lead = if next_is_remote {
        REMOTE_PREFETCH_LEAD
    } else {
        Duration::from_secs(2)
    };
    let near_end = track_duration
        .map(|d| d.saturating_sub(*position) <= lead)
        .unwrap_or(false);
    if !near_end {
        return;
    }
    *prefetched = true;

    let Some(path) = cx.update(|cx| {
        cx.global::<Services>()
            .playback_queue
            .borrow()
            .peek_next()
            .map(|t| std::path::PathBuf::from(&t.path))
    }) else {
        return;
    };
    if next_is_remote {
        cx.update(|cx| {
            cx.global::<Services>()
                .remote_media
                .prefetch(&path.to_string_lossy())
        });
        return;
    }

    cx.background_spawn(async move {
        if let Ok(mut file) = std::fs::File::open(&path) {
            let mut buf = [0u8; 65536];
            let _ = file.read(&mut buf);
        }
    })
    .detach();
}
