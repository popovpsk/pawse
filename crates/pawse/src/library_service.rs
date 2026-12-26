use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use music_indexer::{PreparedTrack, ScanEvent};
use music_library::{
    ArtistGrouping, LibraryRepository, NewTrack, ScanTrack, ScanWrite, SqliteLibrary,
};

use crate::library_views::view_order::{self, AlbumKey, ArtistKey};
use crate::playlist_files::FilesOutcome;
use crate::settings_store::{AlbumsSort, ArtistsSort};

/// The album-level fields of a tag edit, applied to every track of one album.
/// Kept separate from [`tag_writer::TrackTagEdits`] because these describe a
/// shared `albums` row: writing them into a single file would leave the album's
/// other files disagreeing, and the next full rescan would undo the edit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlbumTagEdits {
    pub album: Option<String>,
    pub album_artists: Vec<String>,
    pub year: Option<Option<i32>>,
    pub release_year: Option<Option<i32>>,
    pub genres: Vec<String>,
    /// Applied to every file of the album, since the cover is what the album screens
    /// show and one file disagreeing would surface as art that changes on rescan.
    pub cover: tag_writer::CoverEdit,
}

const SCAN_DEBOUNCE: Duration = Duration::from_secs(2);
const WATCH_QUIET: Duration = Duration::from_secs(10);
const WATCH_COOLDOWN: Duration = Duration::from_secs(60);

#[derive(Default)]
struct ScanState {
    scanning: AtomicBool,
    pending: AtomicBool,
    outdated: AtomicBool,
    manual: AtomicBool,
    warned_unavailable: AtomicBool,
    debounce_gen: AtomicU64,
    folders: Mutex<Vec<PathBuf>>,
    holds: AtomicUsize,
    watch_pending: AtomicBool,
    last_change: Mutex<Option<Instant>>,
    last_finished: Mutex<Option<Instant>>,
    reported_scan_errors: Mutex<HashSet<(PathBuf, String)>>,
    folder_playlists: AtomicBool,
    playlist_walk: Mutex<Option<PlaylistWalk>>,
    folder_sync: Mutex<()>,
}

impl ScanState {
    fn flag_outdated(&self) {
        self.outdated.store(true, Ordering::Release);
    }

    fn mark_outdated(&self, repo: &dyn LibraryRepository) {
        self.flag_outdated();
        if let Err(e) = repo.invalidate_scan_fingerprint() {
            log::error!("Failed to invalidate scan fingerprint: {e}");
        }
    }

    fn is_up_to_date(
        &self,
        repo: &dyn LibraryRepository,
        fingerprint: &str,
        folders_key: &str,
    ) -> bool {
        if self.outdated.load(Ordering::Acquire) {
            self.mark_outdated(repo);
            return false;
        }
        matches!(repo.scan_fingerprint(), Ok(Some(fp)) if fp == fingerprint)
            && matches!(repo.scan_folders(), Ok(Some(f)) if f == folders_key)
            && matches!(repo.has_unplaced_media(), Ok(false))
    }

    fn has_stale_catalog(&self, repo: &dyn LibraryRepository) -> bool {
        repo.has_tracks().unwrap_or(false)
            || self.outdated.load(Ordering::Acquire)
            || (matches!(repo.scan_fingerprint(), Ok(None))
                && matches!(repo.scan_folders(), Ok(Some(_))))
    }
}

#[derive(Clone)]
struct PlaylistWalk {
    files: Vec<music_indexer::StampedFile>,
    offline: Vec<PathBuf>,
}

pub struct RescanHold(Arc<ScanState>);

impl Drop for RescanHold {
    fn drop(&mut self) {
        self.0.holds.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Clone, Debug)]
pub enum LibraryEvent {
    ScanStarted,
    ScanProgress {
        scanned: usize,
    },
    ScanComplete,
    CatalogChanged,
    SoundGenresChanged,
    TagsSaved,
    ScanUpToDate,
    ScanIdle,
    ScanSucceeded,
    ScanFailed,
    ScanFolderUnavailable {
        folder: String,
    },
    RemoteSyncStarted {
        key: String,
    },
    RemoteSyncProgress {
        key: String,
        done: usize,
        total: usize,
    },
    RemoteMoved {
        config: crate::servers::RemoteConfig,
    },
    RemoteSyncFinished {
        key: String,
        outcome: Result<music_library::RemoteSyncReport, crate::servers::RemoteError>,
    },
    RemoteStarsImported {
        key: String,
        outcome: Result<(usize, usize), crate::servers::RemoteError>,
    },
    RemotePlaylistsImported {
        key: String,
        outcome: Result<crate::remote_sync::PlaylistImport, crate::servers::RemoteError>,
    },
    PlaylistFilesImported {
        outcome: FilesOutcome,
    },
    TrackLikedChanged {
        track_id: i64,
        liked: bool,
    },
    LikesImported {
        track_ids: Arc<Vec<i64>>,
    },
    PlaylistsChanged,
    PlaylistTracksChanged {
        playlist_id: i64,
    },
    QueueChanged,
    PlaybackModeChanged,
    LyricsChanged {
        track_id: i64,
    },
}

impl LibraryEvent {
    pub fn liked_update(&self) -> Option<(HashSet<i64>, bool)> {
        match self {
            LibraryEvent::TrackLikedChanged { track_id, liked } => {
                Some((HashSet::from([*track_id]), *liked))
            }
            LibraryEvent::LikesImported { track_ids } => {
                Some((track_ids.iter().copied().collect(), true))
            }
            _ => None,
        }
    }
}

struct Claim<'a>(&'a Mutex<HashSet<String>>, String);

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.1);
    }
}

#[derive(Default)]
struct RemoteSyncState {
    running: AtomicBool,
    queued: Mutex<Vec<(crate::servers::RemoteServer, bool)>>,
    torrents: Mutex<HashSet<String>>,
    active: Mutex<HashSet<String>>,
    playlist_imports: Mutex<()>,
}

pub struct LibraryService {
    remote_sync: Arc<RemoteSyncState>,
    repo: Arc<dyn LibraryRepository>,
    event_tx: flume::Sender<LibraryEvent>,
    lyrics_fetch_gate: Arc<FetchGate>,
    executor: gpui::BackgroundExecutor,
    scan_state: Arc<ScanState>,
    artists_grouping: Arc<AtomicU8>,
    lyrics_prefs: Arc<LyricsPrefs>,
}

fn grouping_to_u8(grouping: ArtistGrouping) -> u8 {
    match grouping {
        ArtistGrouping::TrackArtist => 0,
        ArtistGrouping::AlbumArtist => 1,
    }
}

fn load_grouping(cell: &AtomicU8) -> ArtistGrouping {
    match cell.load(Ordering::Relaxed) {
        1 => ArtistGrouping::AlbumArtist,
        _ => ArtistGrouping::TrackArtist,
    }
}

/// A cloneable handle bundling the repo + event sender, so the lyrics view can run
/// its DB reads/writes on a background thread instead of blocking the render thread.
#[derive(Clone)]
pub struct LyricsAccess {
    repo: Arc<dyn LibraryRepository>,
    event_tx: flume::Sender<LibraryEvent>,
    fetch_gate: Arc<FetchGate>,
}

#[derive(Default)]
struct FetchGate {
    epoch: AtomicU64,
    writes: Mutex<()>,
    searching: Mutex<HashSet<i64>>,
}

pub struct SearchGuard {
    gate: Arc<FetchGate>,
    track_id: i64,
}

impl Drop for SearchGuard {
    fn drop(&mut self) {
        self.gate.searching.lock().unwrap().remove(&self.track_id);
    }
}

#[derive(Default)]
struct LyricsPrefs {
    online: AtomicBool,
    prefer_web: AtomicBool,
}

#[derive(Clone)]
pub struct LibraryAccess {
    repo: Arc<dyn LibraryRepository>,
    artists_grouping: Arc<AtomicU8>,
    lyrics_prefs: Arc<LyricsPrefs>,
    fetch_gate: Arc<FetchGate>,
    media: Option<crate::remote_media::RemoteMedia>,
}

fn read_lyrics_variants(
    repo: &dyn LibraryRepository,
    track_id: i64,
) -> Vec<music_library::StoredLyrics> {
    repo.lyrics_variants(track_id).unwrap_or_else(|e| {
        log::error!("Failed to read lyrics for track {track_id}: {e}");
        Vec::new()
    })
}

impl LibraryAccess {
    pub fn cover_large(&self, id: i64) -> Option<Vec<u8>> {
        self.repo.get_cover_art_large(id).ok().flatten()
    }

    pub fn with_remote_media(mut self, media: crate::remote_media::RemoteMedia) -> Self {
        self.media = Some(media);
        self
    }

    fn server_lyrics(&self, track_id: i64) -> Option<String> {
        let media = self.media.as_ref()?;
        let track = self.repo.track(track_id).ok().flatten()?;
        if !track.is_remote() {
            return None;
        }
        match media.lyrics(&track.path) {
            Ok(found) => found.map(|found| lyrics::to_lrc(&found)),
            Err(e) => {
                log::warn!("server lyrics for track {track_id} failed: {e:?}");
                None
            }
        }
    }
}

impl pawse_remote::LibraryReader for LibraryAccess {
    fn cover(&self, id: i64, size: pawse_remote::CoverSize) -> Option<Vec<u8>> {
        let result = match size {
            pawse_remote::CoverSize::Small => self.repo.get_cover_art_small(id),
            pawse_remote::CoverSize::Large => self.repo.get_cover_art_large(id),
        };
        result.ok().flatten()
    }

    fn cover_original(&self, id: i64) -> Option<(Vec<u8>, String)> {
        let source = self.repo.get_cover_art_source(id).ok().flatten();
        let track_path = self.repo.get_track_path_for_cover(id).ok().flatten();
        match music_indexer::metadata::load_cover_from_source(source, track_path.as_deref()) {
            Some(bytes) => Some(transcode_web_cover(bytes)),
            None => self
                .repo
                .get_cover_art_large(id)
                .ok()
                .flatten()
                .map(|bytes| (bytes, "image/jpeg".to_string())),
        }
    }

    fn artists(
        &self,
        sort: pawse_remote::ArtistSort,
        desc: bool,
    ) -> Vec<pawse_remote::ArtistEntry> {
        let grouping = load_grouping(&self.artists_grouping);
        let covers = self.repo.artist_album_covers(grouping).unwrap_or_default();
        let artists = self.repo.artists(grouping).unwrap_or_default();
        let keys: Vec<ArtistKey> = artists.iter().map(ArtistKey::of).collect();
        let sort = match sort {
            pawse_remote::ArtistSort::Name => ArtistsSort::Name,
            pawse_remote::ArtistSort::Tracks => ArtistsSort::Tracks,
        };
        let order = view_order::order_artists(&keys, sort, desc);
        in_order(artists, &order)
            .into_iter()
            .map(|artist| pawse_remote::ArtistEntry {
                id: artist.id,
                name: artist.name,
                track_count: artist.track_count,
                cover_ids: covers
                    .get(&artist.id)
                    .into_iter()
                    .flatten()
                    .take(4)
                    .copied()
                    .collect(),
            })
            .collect()
    }

    fn artist_detail(&self, artist_id: i64, full: bool) -> Option<pawse_remote::ArtistDetail> {
        let name = if artist_id == music_library::NO_METADATA_ARTIST_ID {
            String::new()
        } else {
            self.repo.artist_name(artist_id).ok().flatten()?
        };
        let grouping = load_grouping(&self.artists_grouping);
        let base = self
            .repo
            .tracks_by_artist(artist_id, grouping)
            .unwrap_or_default();
        let partial = artist_partial_albums(&*self.repo, &base);
        let tracks = if full {
            expand_partial_albums(&*self.repo, base, &partial)
        } else {
            base
        };
        Some(pawse_remote::ArtistDetail {
            id: artist_id,
            name,
            has_partial: !partial.is_empty(),
            albums: group_artist_albums(&*self.repo, &tracks, &partial),
        })
    }

    fn albums(&self, sort: pawse_remote::AlbumSort, desc: bool) -> Vec<pawse_remote::AlbumEntry> {
        let albums = self.repo.albums().unwrap_or_default();
        let keys: Vec<AlbumKey> = albums.iter().map(AlbumKey::of).collect();
        let sort = match sort {
            pawse_remote::AlbumSort::Artist => AlbumsSort::Artist,
            pawse_remote::AlbumSort::Title => AlbumsSort::Title,
            pawse_remote::AlbumSort::Year => AlbumsSort::Year,
        };
        let order = view_order::order_albums(&keys, sort, desc);
        in_order(albums, &order)
            .into_iter()
            .map(|album| pawse_remote::AlbumEntry {
                id: album.id,
                title: album.title,
                artist: album.artist_name,
                year: album.year.filter(|y| *y > 0),
                cover_id: album.cover_art_id,
            })
            .collect()
    }

    fn album_detail(&self, album_id: i64) -> Option<pawse_remote::AlbumDetail> {
        let album = self
            .repo
            .albums()
            .unwrap_or_default()
            .into_iter()
            .find(|a| a.id == album_id)?;
        let tracks = self.repo.tracks_for_album(album_id).unwrap_or_default();
        Some(pawse_remote::AlbumDetail {
            id: album.id,
            title: album.title,
            artist: album.artist_name,
            year: album.year.filter(|y| *y > 0),
            cover_id: album.cover_art_id,
            tracks: tracks.iter().map(to_album_track).collect(),
        })
    }

    fn playlists(&self) -> Vec<pawse_remote::PlaylistEntry> {
        self.repo
            .playlists()
            .unwrap_or_default()
            .into_iter()
            .map(|p| pawse_remote::PlaylistEntry {
                id: p.id,
                name: p.name,
                track_count: p.track_count,
            })
            .collect()
    }

    fn playlist_detail(&self, playlist_id: i64) -> Option<pawse_remote::PlaylistDetail> {
        let name = self
            .repo
            .playlists()
            .unwrap_or_default()
            .into_iter()
            .find(|p| p.id == playlist_id)?
            .name;
        let tracks = self
            .repo
            .tracks_for_playlist(playlist_id)
            .unwrap_or_default();
        Some(pawse_remote::PlaylistDetail {
            id: playlist_id,
            name,
            tracks: to_playlist_tracks(&*self.repo, tracks),
        })
    }

    fn liked(&self) -> Vec<pawse_remote::PlaylistTrack> {
        let tracks = self.repo.liked_tracks().unwrap_or_default();
        to_playlist_tracks(&*self.repo, tracks)
    }

    fn lyrics(&self, track_id: i64) -> pawse_remote::TrackLyrics {
        use music_library::lyrics_source;
        let online = self.lyrics_prefs.online.load(Ordering::Relaxed);
        let prefer_web = self.lyrics_prefs.prefer_web.load(Ordering::Relaxed);
        let mut variants = read_lyrics_variants(&*self.repo, track_id);
        if !online {
            variants.retain(|v| v.source != lyrics_source::WEB);
        }
        let web_unknown = !variants.iter().any(|v| v.source == lyrics_source::WEB);
        let stored = lyrics_source::choices(&variants, prefer_web)
            .first()
            .map(|v| (v.text.clone(), lyrics_source::rank(&v.source, prefer_web)));
        let server_rank = lyrics_source::rank(lyrics_source::SERVER, prefer_web);
        let from_server = stored
            .as_ref()
            .is_none_or(|(_, rank)| *rank > server_rank)
            .then(|| self.server_lyrics(track_id))
            .flatten();
        let text = from_server.or(stored.map(|(text, _)| text));
        let searchable = online && web_unknown && (text.is_none() || prefer_web);
        let searching = self
            .fetch_gate
            .searching
            .lock()
            .unwrap()
            .contains(&track_id);
        pawse_remote::TrackLyrics {
            text,
            searchable,
            searching,
        }
    }
}

fn in_order<T>(items: Vec<T>, order: &[usize]) -> Vec<T> {
    let mut slots: Vec<Option<T>> = items.into_iter().map(Some).collect();
    order.iter().filter_map(|&ix| slots[ix].take()).collect()
}

fn to_album_track(track: &music_library::Track) -> pawse_remote::AlbumTrack {
    pawse_remote::AlbumTrack {
        id: track.id,
        title: track.title.clone(),
        track_number: track.track_number,
        disc_number: track.disc_number,
        duration_ms: track.duration_ms.unwrap_or(0).max(0) as u64,
    }
}

fn to_playlist_tracks(
    repo: &dyn LibraryRepository,
    tracks: Vec<music_library::Track>,
) -> Vec<pawse_remote::PlaylistTrack> {
    let ids: Vec<i64> = tracks.iter().map(|t| t.id).collect();
    let artists = repo.track_artists_map(&ids).unwrap_or_default();
    tracks
        .into_iter()
        .map(|t| pawse_remote::PlaylistTrack {
            id: t.id,
            title: t.title,
            artist: artists.get(&t.id).and_then(|a| a.first().cloned()),
            cover_id: t.cover_art_id,
            duration_ms: t.duration_ms.unwrap_or(0).max(0) as u64,
        })
        .collect()
}

fn artist_partial_albums(
    repo: &dyn LibraryRepository,
    tracks: &[music_library::Track],
) -> HashSet<i64> {
    let totals = repo.album_track_counts().unwrap_or_default();
    let mut counts: HashMap<i64, i64> = HashMap::new();
    for track in tracks {
        if let Some(album_id) = track.album_id {
            *counts.entry(album_id).or_default() += 1;
        }
    }
    counts
        .into_iter()
        .filter(|(album_id, mine)| totals.get(album_id).copied().unwrap_or(0) > *mine)
        .map(|(album_id, _)| album_id)
        .collect()
}

fn expand_partial_albums(
    repo: &dyn LibraryRepository,
    tracks: Vec<music_library::Track>,
    partial: &HashSet<i64>,
) -> Vec<music_library::Track> {
    if partial.is_empty() {
        return tracks;
    }
    let mut combined = Vec::new();
    let mut i = 0;
    while i < tracks.len() {
        let album_id = tracks[i].album_id;
        let mut j = i;
        while j < tracks.len() && tracks[j].album_id == album_id {
            j += 1;
        }
        match album_id {
            Some(aid) if partial.contains(&aid) => {
                combined.extend(repo.tracks_for_album(aid).unwrap_or_default())
            }
            _ => combined.extend_from_slice(&tracks[i..j]),
        }
        i = j;
    }
    combined
}

pub fn artist_display_tracks(
    repo: &dyn LibraryRepository,
    artist_id: i64,
    full: bool,
    grouping: ArtistGrouping,
) -> Vec<music_library::Track> {
    let base = repo
        .tracks_by_artist(artist_id, grouping)
        .unwrap_or_default();
    if !full {
        return base;
    }
    let partial = artist_partial_albums(repo, &base);
    expand_partial_albums(repo, base, &partial)
}

fn group_artist_albums(
    repo: &dyn LibraryRepository,
    tracks: &[music_library::Track],
    partial: &HashSet<i64>,
) -> Vec<pawse_remote::ArtistAlbum> {
    let mut albums: Vec<pawse_remote::ArtistAlbum> = Vec::new();
    for track in tracks {
        let item = to_album_track(track);
        if let Some(last) = albums.last_mut()
            && last.album_id == track.album_id
        {
            last.tracks.push(item);
            continue;
        }
        let title = track
            .album_id
            .and_then(|id| repo.album_title(id).ok().flatten())
            .unwrap_or_default();
        albums.push(pawse_remote::ArtistAlbum {
            album_id: track.album_id,
            title,
            year: track.year,
            cover_id: track.cover_art_id,
            partial: track
                .album_id
                .map(|id| partial.contains(&id))
                .unwrap_or(false),
            tracks: vec![item],
        });
    }
    albums
}

impl LyricsAccess {
    pub fn variants(&self, track_id: i64) -> Vec<music_library::StoredLyrics> {
        read_lyrics_variants(&*self.repo, track_id)
    }

    pub fn first_artist(&self, track_id: i64) -> Option<String> {
        self.repo
            .track_artists(track_id)
            .unwrap_or_default()
            .into_iter()
            .next()
    }

    pub fn album_title(&self, album_id: i64) -> Option<String> {
        self.repo.album_title(album_id).ok().flatten()
    }

    pub fn fetch_epoch(&self) -> u64 {
        self.fetch_gate.epoch.load(Ordering::SeqCst)
    }

    pub fn begin_search(&self, track_id: i64) -> Option<SearchGuard> {
        self.fetch_gate
            .searching
            .lock()
            .unwrap()
            .insert(track_id)
            .then(|| SearchGuard {
                gate: self.fetch_gate.clone(),
                track_id,
            })
    }

    pub fn look_up(
        &self,
        track_id: i64,
        title: String,
        album_id: Option<i64>,
        duration_secs: Option<u64>,
        epoch: u64,
    ) -> bool {
        let query = lyrics::LyricsQuery {
            artist: self.first_artist(track_id).unwrap_or_default(),
            title,
            album: album_id.and_then(|id| self.album_title(id)),
            duration_secs,
        };
        match lyrics::fetch(&query) {
            Ok(Some(found)) => {
                log::info!("lyrics for track {track_id} from {}", found.provider);
                self.save_fetched(track_id, &found.text, epoch)
            }
            Ok(None) => self.mark_not_found(track_id, epoch),
            Err(e) => {
                log::warn!("lyrics fetch failed for track {}: {}", track_id, e);
                false
            }
        }
    }

    pub fn forget_fetched(&self, executor: &gpui::BackgroundExecutor) {
        self.void_fetches();
        let access = self.clone();
        executor
            .spawn(async move { access.delete_fetched() })
            .detach();
    }

    fn void_fetches(&self) {
        self.fetch_gate.epoch.fetch_add(1, Ordering::SeqCst);
    }

    fn delete_fetched(&self) {
        let _writes = self.fetch_gate.writes.lock().unwrap();
        match self
            .repo
            .delete_lyrics_source(music_library::lyrics_source::WEB)
        {
            Ok(0) => {}
            Ok(n) => log::info!("Forgot {n} web lyrics rows"),
            Err(e) => log::error!("Failed to forget web lyrics: {e}"),
        }
    }

    /// Returns whether the row was written and a `LyricsChanged` emitted, so the
    /// caller knows a reload will render (vs. a write failure it must handle).
    pub fn save_fetched(&self, track_id: i64, text: &str, epoch: u64) -> bool {
        let _writes = self.fetch_gate.writes.lock().unwrap();
        if self.fetch_epoch() != epoch {
            return false;
        }
        if let Err(e) =
            self.repo
                .upsert_lyrics(track_id, text, music_library::lyrics_source::WEB, false)
        {
            log::error!("Failed to save lyrics for track {}: {}", track_id, e);
            return false;
        }
        let _ = self.event_tx.send(LibraryEvent::LyricsChanged { track_id });
        true
    }

    pub fn mark_not_found(&self, track_id: i64, epoch: u64) -> bool {
        let _writes = self.fetch_gate.writes.lock().unwrap();
        if self.fetch_epoch() != epoch {
            return false;
        }
        if self
            .variants(track_id)
            .iter()
            .any(|v| v.source == music_library::lyrics_source::WEB && !v.not_found)
        {
            return true;
        }
        if let Err(e) =
            self.repo
                .upsert_lyrics(track_id, "", music_library::lyrics_source::WEB, true)
        {
            log::error!(
                "Failed to mark lyrics not-found for track {}: {}",
                track_id,
                e
            );
            return false;
        }
        let _ = self.event_tx.send(LibraryEvent::LyricsChanged { track_id });
        true
    }
}

impl LibraryService {
    pub fn new(
        event_tx: flume::Sender<LibraryEvent>,
        executor: gpui::BackgroundExecutor,
        artists_grouping: ArtistGrouping,
        folder_playlists: bool,
    ) -> Self {
        let repo = Arc::new(SqliteLibrary::open().expect("open library db"));
        let scan_state = ScanState {
            folder_playlists: AtomicBool::new(folder_playlists),
            ..ScanState::default()
        };
        Self {
            remote_sync: Arc::new(RemoteSyncState::default()),
            repo,
            event_tx,
            lyrics_fetch_gate: Arc::default(),
            executor,
            scan_state: Arc::new(scan_state),
            artists_grouping: Arc::new(AtomicU8::new(grouping_to_u8(artists_grouping))),
            lyrics_prefs: Arc::default(),
        }
    }

    pub fn repo(&self) -> Arc<dyn LibraryRepository> {
        self.repo.clone()
    }

    pub fn artists_grouping(&self) -> ArtistGrouping {
        load_grouping(&self.artists_grouping)
    }

    pub fn set_artists_grouping(&self, grouping: ArtistGrouping) {
        self.artists_grouping
            .store(grouping_to_u8(grouping), Ordering::Relaxed);
    }

    pub fn set_lyrics_prefs(&self, online: bool, prefer_web: bool) -> bool {
        let was_online = self.lyrics_prefs.online.swap(online, Ordering::Relaxed);
        let preferred = self
            .lyrics_prefs
            .prefer_web
            .swap(prefer_web, Ordering::Relaxed);
        was_online != online || preferred != prefer_web
    }

    pub fn albums(&self) -> Vec<music_library::AlbumSummary> {
        self.repo.albums().unwrap_or_default()
    }

    pub fn tracks_for_album(&self, album_id: i64) -> Vec<music_library::Track> {
        self.repo.tracks_for_album(album_id).unwrap_or_default()
    }

    pub fn album_track_counts(&self) -> HashMap<i64, i64> {
        self.repo.album_track_counts().unwrap_or_default()
    }

    pub fn sources(&self) -> Vec<music_library::SourceSummary> {
        self.repo.sources().unwrap_or_default()
    }

    pub fn has_tracks(&self) -> bool {
        self.repo.has_tracks().unwrap_or(false)
    }

    pub fn has_stale_catalog(&self) -> bool {
        self.scan_state.has_stale_catalog(&*self.repo)
    }

    pub fn album_search_entries(&self) -> Vec<music_library::AlbumSearchEntry> {
        self.repo.album_search_entries().unwrap_or_default()
    }

    pub fn track_artists(&self, track_id: i64) -> Vec<String> {
        self.repo.track_artists(track_id).unwrap_or_default()
    }

    pub fn track_artists_with_ids(&self, track_id: i64) -> Vec<(i64, String)> {
        self.repo
            .track_artists_with_ids(track_id)
            .unwrap_or_default()
    }

    pub fn unique_track_artists(&self, track_id: i64) -> Vec<(i64, String)> {
        let mut seen = std::collections::HashSet::new();
        self.track_artists_with_ids(track_id)
            .into_iter()
            .filter(|(id, _)| seen.insert(*id))
            .collect()
    }

    pub fn remote_file_sizes(&self, source_id: i64, keys: &[String]) -> HashMap<String, i64> {
        self.repo
            .remote_file_sizes(source_id, keys)
            .unwrap_or_default()
    }

    pub fn playback_locators(&self, track_id: i64) -> Vec<(String, i64)> {
        self.repo.playback_locators(track_id).unwrap_or_default()
    }

    pub fn track_artists_map(&self, track_ids: &[i64]) -> HashMap<i64, Vec<String>> {
        self.repo.track_artists_map(track_ids).unwrap_or_default()
    }

    pub fn artists(&self, grouping: ArtistGrouping) -> Vec<music_library::ArtistSummary> {
        self.repo.artists(grouping).unwrap_or_default()
    }

    pub fn artist_summary(
        &self,
        artist_id: i64,
        grouping: ArtistGrouping,
    ) -> Option<music_library::ArtistSummary> {
        self.repo
            .artist_summary(artist_id, grouping)
            .unwrap_or_default()
    }

    pub fn listed_artist_for_credit(
        &self,
        track_id: i64,
        credited_artist_id: i64,
        grouping: ArtistGrouping,
    ) -> Option<i64> {
        self.repo
            .listed_artist_for_credit(track_id, credited_artist_id, grouping)
            .unwrap_or_default()
    }

    pub fn artist_search_haystacks(&self, grouping: ArtistGrouping) -> HashMap<i64, String> {
        self.repo
            .artist_search_haystacks(grouping)
            .unwrap_or_default()
    }

    pub fn artist_album_covers(&self, grouping: ArtistGrouping) -> HashMap<i64, Vec<i64>> {
        self.repo.artist_album_covers(grouping).unwrap_or_default()
    }

    pub fn tracks_by_artist(
        &self,
        artist_id: i64,
        grouping: ArtistGrouping,
    ) -> Vec<music_library::Track> {
        self.repo
            .tracks_by_artist(artist_id, grouping)
            .unwrap_or_default()
    }

    pub fn genres(
        &self,
        sound: Option<&music_library::SoundGenres>,
    ) -> Vec<music_library::GenreSummary> {
        self.repo.genres(sound).unwrap_or_default()
    }

    pub fn genre_album_covers(
        &self,
        sound: Option<&music_library::SoundGenres>,
    ) -> HashMap<String, Vec<i64>> {
        self.repo.genre_album_covers(sound).unwrap_or_default()
    }

    pub fn tracks_by_genre(
        &self,
        key: &str,
        sort: music_library::GenreSort,
        desc: bool,
        sound: Option<&music_library::SoundGenres>,
    ) -> Vec<music_library::Track> {
        self.repo
            .tracks_by_genre(key, sort, desc, sound)
            .unwrap_or_default()
    }

    pub fn liked_tracks(&self) -> Vec<music_library::Track> {
        self.repo.liked_tracks().unwrap_or_default()
    }

    pub fn track(&self, id: i64) -> Option<music_library::Track> {
        self.repo.track(id).unwrap_or_default()
    }

    pub fn all_tracks(&self) -> Vec<music_library::Track> {
        self.repo.all_tracks().unwrap_or_default()
    }

    pub fn track_count(&self) -> i64 {
        self.repo.track_count().unwrap_or(0)
    }

    pub fn set_liked(&self, track_id: i64, liked: bool) {
        if let Err(e) = self.repo.set_liked(track_id, liked) {
            log::error!("Failed to set liked for track {}: {}", track_id, e);
            return;
        }
        let _ = self
            .event_tx
            .send(LibraryEvent::TrackLikedChanged { track_id, liked });
    }

    pub fn like_many(&self, track_ids: Vec<i64>) -> music_library::Result<()> {
        if track_ids.is_empty() {
            return Ok(());
        }
        if let Err(e) = self.repo.like_many(&track_ids) {
            log::error!("Failed to like {} track(s): {}", track_ids.len(), e);
            return Err(e);
        }
        let _ = self.event_tx.send(LibraryEvent::LikesImported {
            track_ids: Arc::new(track_ids),
        });
        Ok(())
    }

    pub fn lyrics_access(&self) -> LyricsAccess {
        LyricsAccess {
            repo: self.repo.clone(),
            event_tx: self.event_tx.clone(),
            fetch_gate: self.lyrics_fetch_gate.clone(),
        }
    }

    pub fn library_access(&self) -> LibraryAccess {
        LibraryAccess {
            repo: self.repo.clone(),
            artists_grouping: self.artists_grouping.clone(),
            lyrics_prefs: self.lyrics_prefs.clone(),
            fetch_gate: self.lyrics_fetch_gate.clone(),
            media: None,
        }
    }

    pub fn artist_display_tracks(&self, artist_id: i64, full: bool) -> Vec<music_library::Track> {
        artist_display_tracks(&*self.repo, artist_id, full, self.artists_grouping())
    }

    pub fn save_lyrics_file(
        &self,
        track_id: i64,
        audio_path: PathBuf,
        text: String,
        folders: Vec<PathBuf>,
    ) {
        let repo = self.repo.clone();
        let event_tx = self.event_tx.clone();
        let scan_state = self.scan_state.clone();
        self.executor
            .spawn(async move {
                let baseline = ScanBaseline::capture(&*repo, &scan_state, &folders);

                let lrc_path = audio_path.with_extension("lrc");
                if let Err(e) = std::fs::write(&lrc_path, &text) {
                    log::error!("Failed to write lyrics file {:?}: {}", lrc_path, e);
                    return;
                }
                if let Err(e) =
                    repo.upsert_lyrics(track_id, &text, music_library::lyrics_source::LRC, false)
                {
                    log::error!(
                        "Failed to update lyrics after export for {}: {}",
                        track_id,
                        e
                    );
                } else {
                    let _ = event_tx.send(LibraryEvent::LyricsChanged { track_id });
                }

                baseline.rebaseline(&*repo, &scan_state);
            })
            .detach();
    }

    pub fn update_track_tags(
        &self,
        track_id: i64,
        edits: tag_writer::TrackTagEdits,
        folders: Vec<PathBuf>,
    ) {
        let repo = self.repo.clone();
        let event_tx = self.event_tx.clone();
        let executor = self.executor.clone();
        let scan_state = self.scan_state.clone();
        self.executor
            .spawn(async move {
                let Ok(Some(track)) = repo.track(track_id) else {
                    log::error!("Tag edit requested for unknown track {}", track_id);
                    return;
                };
                let baseline = ScanBaseline::capture(&*repo, &scan_state, &folders);
                let path = PathBuf::from(&track.path);

                match apply_track_tags(&*repo, track_id, &path, &edits) {
                    Ok(()) => {}
                    Err(TagEditFailure::Refused(reason)) => {
                        log::error!("Refusing to write tags for {}: {}", track.path, reason);
                        return;
                    }
                    Err(TagEditFailure::Write(e)) => {
                        report_tag_error(&track.path, &e);
                        return;
                    }
                    Err(TagEditFailure::Reindex(e)) => {
                        log::error!("Failed to re-index {} after tag write: {}", track.path, e);
                        force_rescan(repo, event_tx, executor, scan_state, folders);
                        return;
                    }
                }

                let _ = event_tx.send(LibraryEvent::TagsSaved);
                let _ = event_tx.send(LibraryEvent::CatalogChanged);
                baseline.rebaseline(&*repo, &scan_state);
            })
            .detach();
    }

    pub fn update_album_tags(&self, album_id: i64, edits: AlbumTagEdits, folders: Vec<PathBuf>) {
        let repo = self.repo.clone();
        let event_tx = self.event_tx.clone();
        let executor = self.executor.clone();
        let scan_state = self.scan_state.clone();
        self.executor
            .spawn(async move {
                let tracks: Vec<music_library::Track> = repo
                    .tracks_for_album(album_id)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|t| t.own_file().is_some())
                    .collect();
                if tracks.is_empty() {
                    log::error!("Album tag edit for {} has no editable tracks", album_id);
                    return;
                }

                let baseline = ScanBaseline::capture(&*repo, &scan_state, &folders);
                let written = match apply_album_tags(&*repo, &tracks, &edits) {
                    Ok(written) => written,
                    Err((path, e)) => {
                        log::error!("Failed to update tags for {}: {}", path, e);
                        report_tag_error(&path, &e);
                        force_rescan(repo, event_tx, executor, scan_state, folders);
                        return;
                    }
                };

                log::info!("Album {} retagged, {} files written", album_id, written);
                let _ = event_tx.send(LibraryEvent::TagsSaved);
                let _ = event_tx.send(LibraryEvent::CatalogChanged);
                if written > 0 {
                    baseline.rebaseline(&*repo, &scan_state);
                }
            })
            .detach();
    }

    pub fn playlists(&self) -> Vec<music_library::PlaylistSummary> {
        self.repo.playlists().unwrap_or_default()
    }

    pub fn tracks_for_playlist(&self, playlist_id: i64) -> Vec<music_library::Track> {
        self.repo
            .tracks_for_playlist(playlist_id)
            .unwrap_or_default()
    }

    pub fn playlists_containing_track(&self, track_id: i64) -> Vec<i64> {
        self.repo
            .playlists_containing_track(track_id)
            .unwrap_or_default()
    }

    pub fn tracks_by_keys(&self, keys: &[(String, i32)]) -> Vec<music_library::Track> {
        self.repo.tracks_by_keys(keys).unwrap_or_default()
    }

    pub fn create_playlist(&self, name: &str) -> Option<i64> {
        match self.repo.create_playlist(name) {
            Ok(id) => {
                let _ = self.event_tx.send(LibraryEvent::PlaylistsChanged);
                Some(id)
            }
            Err(e) => {
                log::error!("Failed to create playlist: {}", e);
                None
            }
        }
    }

    pub fn delete_playlist(&self, playlist_id: i64) {
        if let Err(e) = self.repo.delete_playlist(playlist_id) {
            log::error!("Failed to delete playlist {}: {}", playlist_id, e);
            return;
        }
        let _ = self.event_tx.send(LibraryEvent::PlaylistsChanged);
    }

    pub fn rename_playlist(&self, playlist_id: i64, name: &str) {
        if let Err(e) = self.repo.rename_playlist(playlist_id, name) {
            log::error!("Failed to rename playlist {}: {}", playlist_id, e);
            return;
        }
        let _ = self.event_tx.send(LibraryEvent::PlaylistsChanged);
    }

    pub fn add_tracks_to_playlist(&self, playlist_id: i64, track_ids: &[i64]) {
        if track_ids.is_empty() {
            return;
        }
        if let Err(e) = self.repo.add_tracks_to_playlist(playlist_id, track_ids) {
            log::error!(
                "Failed to add {} track(s) to playlist {}: {}",
                track_ids.len(),
                playlist_id,
                e
            );
            return;
        }
        let _ = self.event_tx.send(LibraryEvent::PlaylistsChanged);
        let _ = self
            .event_tx
            .send(LibraryEvent::PlaylistTracksChanged { playlist_id });
    }

    pub fn remove_track_from_playlist(&self, playlist_id: i64, track_id: i64) {
        if let Err(e) = self.repo.remove_track_from_playlist(playlist_id, track_id) {
            log::error!(
                "Failed to remove track {} from playlist {}: {}",
                track_id,
                playlist_id,
                e
            );
            return;
        }
        let _ = self.event_tx.send(LibraryEvent::PlaylistsChanged);
        let _ = self
            .event_tx
            .send(LibraryEvent::PlaylistTracksChanged { playlist_id });
    }

    pub fn move_track_in_playlist(&self, playlist_id: i64, from: usize, to: usize) {
        if let Err(e) = self.repo.move_track_in_playlist(playlist_id, from, to) {
            log::error!(
                "Failed to move track from {} to {} in playlist {}: {}",
                from,
                to,
                playlist_id,
                e
            );
            return;
        }
        let _ = self
            .event_tx
            .send(LibraryEvent::PlaylistTracksChanged { playlist_id });
    }

    pub fn move_liked_track(&self, from: usize, to: usize) {
        if let Err(e) = self.repo.move_liked_track(from, to) {
            log::error!(
                "Failed to reorder liked track from {} to {}: {}",
                from,
                to,
                e
            );
        }
    }

    pub fn album_title(&self, album_id: i64) -> Option<String> {
        self.repo.album_title(album_id).ok().flatten()
    }

    pub fn album_release_years(&self, album_id: i64) -> Option<(i32, i32)> {
        self.repo.album_release_years(album_id).ok().flatten()
    }

    pub fn track_albums_map(&self, track_ids: &[i64]) -> HashMap<i64, String> {
        self.repo.track_albums_map(track_ids).unwrap_or_default()
    }

    pub fn album_artists(&self, album_id: i64) -> Vec<String> {
        self.repo.album_artists(album_id).unwrap_or_default()
    }

    pub fn known_album_artists_map(&self, album_ids: &[i64]) -> HashMap<i64, Vec<String>> {
        self.repo
            .known_album_artists_map(album_ids)
            .unwrap_or_default()
    }

    pub fn artists_without_info(&self) -> Vec<(i64, String)> {
        self.repo.artists_without_info().unwrap_or_default()
    }

    pub fn artists_pending_photo(&self) -> Vec<(i64, String, music_library::ArtistInfoRow)> {
        self.repo.artists_pending_photo().unwrap_or_default()
    }

    pub fn artist_titles(&self, artist_id: i64) -> music_library::ArtistTitles {
        self.repo.artist_titles(artist_id).unwrap_or_default()
    }

    pub fn artist_info(&self, name: &str) -> Option<music_library::ArtistInfoRow> {
        self.repo.artist_info(name).ok().flatten()
    }

    pub fn save_artist_info(&self, name: &str, row: &music_library::ArtistInfoRow) {
        if let Err(e) = self.repo.save_artist_info(name, row) {
            log::warn!("artist info: saving {name} failed: {e}");
        }
    }

    pub fn album_genres(&self, album_id: i64) -> Vec<String> {
        self.repo.album_genres(album_id).unwrap_or_default()
    }

    pub fn album_genres_map(&self) -> std::collections::HashMap<i64, Vec<String>> {
        self.repo.album_genres_map().unwrap_or_default()
    }

    pub fn get_cover_art_small(&self, id: i64) -> Option<Vec<u8>> {
        self.repo.get_cover_art_small(id).ok().flatten()
    }

    pub fn get_cover_art_large(&self, id: i64) -> Option<Vec<u8>> {
        self.repo.get_cover_art_large(id).ok().flatten()
    }

    pub fn get_cover_art_source(&self, id: i64) -> Option<(String, bool)> {
        self.repo.get_cover_art_source(id).ok().flatten()
    }

    pub fn get_cover_art_path_for_media(&self, id: i64) -> Option<std::path::PathBuf> {
        let bytes = self.repo.get_cover_art_large(id).ok()??;
        let dir = dirs::cache_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("pawse")
            .join("artwork");
        std::fs::create_dir_all(&dir).ok()?;
        let path = dir.join(format!("{}.jpg", id));
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p != path && p.extension().and_then(|e| e.to_str()) == Some("jpg") {
                    let _ = std::fs::remove_file(&p);
                }
            }
        }
        std::fs::write(&path, &bytes).ok()?;
        Some(path)
    }

    pub fn reconcile_remote(
        &self,
        servers: &[crate::servers::RemoteServer],
    ) -> crate::remote_sync::Reconciled {
        let reconciled = crate::remote_sync::reconcile(&*self.repo, servers);
        if reconciled.changed {
            self.scan_state.flag_outdated();
        }
        reconciled
    }

    pub fn update_remote(
        &self,
        servers: &[crate::servers::RemoteServer],
    ) -> crate::remote_sync::Reconciled {
        let reconciled = self.reconcile_remote(servers);
        if reconciled.changed {
            self.scan_state.mark_outdated(&*self.repo);
        }
        reconciled
    }

    pub fn remote_syncing(&self) -> HashSet<String> {
        self.remote_sync.active.lock().unwrap().clone()
    }

    pub fn sync_remote(&self, servers: Vec<crate::servers::RemoteServer>) {
        self.enqueue_remote(servers, false);
    }

    fn enqueue_remote(&self, servers: Vec<crate::servers::RemoteServer>, probe: bool) {
        let (torrents, servers): (Vec<_>, Vec<_>) = servers
            .into_iter()
            .partition(|server| server.kind().syncs_alone());
        for torrent in torrents {
            self.sync_torrent(torrent, probe);
        }
        if servers.is_empty() {
            return;
        }
        {
            let mut queued = self.remote_sync.queued.lock().unwrap();
            for server in servers {
                if probe
                    && queued
                        .iter()
                        .any(|(existing, _)| existing.key() == server.key())
                {
                    continue;
                }
                queued.retain(|(existing, _)| existing.key() != server.key());
                queued.push((server, probe));
            }
        }
        if self.remote_sync.running.swap(true, Ordering::AcqRel) {
            return;
        }
        let repo = self.repo.clone();
        let event_tx = self.event_tx.clone();
        let rescan = self.rescanner();
        let remote_sync = self.remote_sync.clone();
        let scan_state = self.scan_state.clone();
        net_runtime::handle().spawn_blocking(move || {
            let mut changed = false;
            loop {
                let batch = std::mem::take(&mut *remote_sync.queued.lock().unwrap());
                if batch.is_empty() {
                    remote_sync.running.store(false, Ordering::Release);
                    let late = !remote_sync.queued.lock().unwrap().is_empty();
                    if late && !remote_sync.running.swap(true, Ordering::AcqRel) {
                        continue;
                    }
                    break;
                }
                for (server, probe) in batch {
                    changed = Self::sync_one(
                        &*repo,
                        &event_tx,
                        &remote_sync,
                        &server,
                        probe,
                        changed,
                        &rescan,
                    );
                    if changed {
                        scan_state.mark_outdated(&*repo);
                    }
                }
            }
            if changed {
                rescan();
            }
        });
    }

    fn sync_torrent(&self, server: crate::servers::RemoteServer, probe: bool) {
        let key = server.key();
        if !self
            .remote_sync
            .torrents
            .lock()
            .unwrap()
            .insert(key.clone())
        {
            return;
        }
        let repo = self.repo.clone();
        let event_tx = self.event_tx.clone();
        let rescan = self.rescanner();
        let remote_sync = self.remote_sync.clone();
        net_runtime::handle().spawn_blocking(move || {
            let claim = Claim(&remote_sync.torrents, key);
            let changed = Self::sync_one(
                &*repo,
                &event_tx,
                &remote_sync,
                &server,
                probe,
                false,
                &rescan,
            );
            drop(claim);
            if changed {
                rescan();
            }
        });
    }

    fn sync_one(
        repo: &dyn LibraryRepository,
        event_tx: &flume::Sender<LibraryEvent>,
        remote_sync: &RemoteSyncState,
        server: &crate::servers::RemoteServer,
        probe: bool,
        changed_before: bool,
        rescan: &dyn Fn(),
    ) -> bool {
        let key = server.key();
        let Some(&source_id) = crate::remote_sync::source_ids(repo).get(&key) else {
            return changed_before;
        };
        if probe && server.config.client().ping().is_err() {
            return changed_before;
        }
        remote_sync.active.lock().unwrap().insert(key.clone());
        let claim = Claim(&remote_sync.active, key.clone());
        let _ = event_tx.send(LibraryEvent::RemoteSyncStarted { key: key.clone() });
        let mut outcome = crate::remote_sync::sync_server(repo, source_id, &server.config);
        match &outcome.result {
            Ok(report) => log::info!(
                "{} {}: {} songs, {} new, {} matched, {} gone, {} updated",
                server.kind().title(),
                server.uri,
                report.total,
                report.added,
                report.adopted,
                report.retired,
                report.updated
            ),
            Err(e) => {
                log::warn!(
                    "{} {} sync failed: {e:?}",
                    server.kind().title(),
                    server.uri
                )
            }
        }
        let mut changed = changed_before || outcome.changed;
        if let Some(covers) = outcome.covers.take() {
            if changed {
                rescan();
            }
            let progress = |done, total| {
                let _ = event_tx.send(LibraryEvent::RemoteSyncProgress {
                    key: key.clone(),
                    done,
                    total,
                });
            };
            changed = crate::remote_sync::fetch_covers(repo, covers, &progress);
        }
        drop(claim);
        if let Some(config) = outcome.moved {
            let _ = event_tx.send(LibraryEvent::RemoteMoved { config });
        }
        let _ = event_tx.send(LibraryEvent::RemoteSyncFinished {
            key,
            outcome: outcome.result,
        });
        changed
    }

    fn rescanner(&self) -> impl Fn() + Send + 'static {
        let repo = self.repo.clone();
        let event_tx = self.event_tx.clone();
        let executor = self.executor.clone();
        let scan_state = self.scan_state.clone();
        move || {
            Self::rescan_after_sync(
                repo.clone(),
                event_tx.clone(),
                executor.clone(),
                scan_state.clone(),
            )
        }
    }

    fn rescan_after_sync(
        repo: Arc<dyn LibraryRepository>,
        event_tx: flume::Sender<LibraryEvent>,
        executor: gpui::BackgroundExecutor,
        scan_state: Arc<ScanState>,
    ) {
        scan_state.mark_outdated(&*repo);
        Self::spawn_scan(repo, event_tx, executor, scan_state);
    }

    pub fn sync_offline_remote(&self, servers: Vec<crate::servers::RemoteServer>) {
        if self.remote_sync.running.load(Ordering::Acquire) {
            return;
        }
        self.enqueue_remote(
            crate::remote_sync::offline_servers(&self.sources(), servers),
            true,
        );
    }

    pub fn mark_source_offline(&self, source_id: i64) {
        match self.repo.set_source_available(source_id, false) {
            Ok(true) => self.refresh_after_source_change(),
            Ok(false) => {}
            Err(e) => log::error!("Failed to mark source {source_id} unavailable: {e}"),
        }
    }

    pub fn refresh_after_source_change(&self) {
        self.scan_state.flag_outdated();
        Self::spawn_scan(
            self.repo.clone(),
            self.event_tx.clone(),
            self.executor.clone(),
            self.scan_state.clone(),
        );
    }

    pub fn import_remote_stars(&self, server: crate::servers::RemoteServer) {
        let repo = self.repo.clone();
        let event_tx = self.event_tx.clone();
        net_runtime::handle().spawn_blocking(move || {
            let outcome = synced_source(&*repo, &server).and_then(|source_id| {
                crate::remote_sync::import_stars(&*repo, source_id, &server.config)
            });
            let outcome = outcome.and_then(|(items, total)| {
                repo.like_many(&items)?;
                let found = items.len();
                let _ = event_tx.send(LibraryEvent::LikesImported {
                    track_ids: Arc::new(items),
                });
                Ok((found, total))
            });
            let _ = event_tx.send(LibraryEvent::RemoteStarsImported {
                key: server.key(),
                outcome,
            });
        });
    }

    pub fn import_playlist_files(&self, paths: Vec<PathBuf>) {
        let repo = self.repo.clone();
        let event_tx = self.event_tx.clone();
        let state = self.remote_sync.clone();
        net_runtime::handle().spawn_blocking(move || {
            let outcome = {
                let _one_at_a_time = state
                    .playlist_imports
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                crate::playlist_files::import_files(&*repo, &paths)
            };
            let outcome = match outcome {
                Ok((outcome, touched)) => {
                    if matches!(outcome, FilesOutcome::Imported(_)) {
                        let _ = event_tx.send(LibraryEvent::PlaylistsChanged);
                    }
                    for playlist_id in touched {
                        let _ = event_tx.send(LibraryEvent::PlaylistTracksChanged { playlist_id });
                    }
                    outcome
                }
                Err(e) => {
                    log::error!("Failed to import playlist files: {e}");
                    FilesOutcome::Failed
                }
            };
            let _ = event_tx.send(LibraryEvent::PlaylistFilesImported { outcome });
        });
    }

    pub fn set_folder_playlists(&self, enabled: bool) {
        self.scan_state
            .folder_playlists
            .store(enabled, Ordering::Release);
        let repo = self.repo.clone();
        let event_tx = self.event_tx.clone();
        let state = self.scan_state.clone();
        self.executor
            .spawn(async move {
                Self::sync_folder_playlists(&*repo, &event_tx, &state, true);
            })
            .detach();
    }

    fn sync_folder_playlists(
        repo: &dyn LibraryRepository,
        event_tx: &flume::Sender<LibraryEvent>,
        state: &ScanState,
        full: bool,
    ) {
        let _one_at_a_time = state
            .folder_sync
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let changes = if state.folder_playlists.load(Ordering::Acquire) {
            let Some(walk) = state.playlist_walk.lock().unwrap().clone() else {
                return;
            };
            crate::playlist_files::sync_folder(repo, &walk.files, &walk.offline, full)
        } else {
            repo.clear_file_playlists()
                .map(|listing| music_library::FilePlaylistChanges {
                    listing,
                    tracks: Vec::new(),
                })
        };
        match changes {
            Ok(changes) => {
                if changes.listing {
                    let _ = event_tx.send(LibraryEvent::PlaylistsChanged);
                }
                for playlist_id in changes.tracks {
                    let _ = event_tx.send(LibraryEvent::PlaylistTracksChanged { playlist_id });
                }
            }
            Err(e) => log::error!("Failed to sync playlists from music folders: {e}"),
        }
    }

    pub fn import_remote_playlists(
        &self,
        server: crate::servers::RemoteServer,
        scope: crate::servers::PlaylistScope,
    ) {
        let repo = self.repo.clone();
        let event_tx = self.event_tx.clone();
        let state = self.remote_sync.clone();
        net_runtime::handle().spawn_blocking(move || {
            let outcome = import_playlists_unless_syncing(&*repo, &state, &server, scope);
            let _ = event_tx.send(LibraryEvent::PlaylistsChanged);
            let outcome = outcome.map(|(report, touched)| {
                for playlist_id in touched {
                    let _ = event_tx.send(LibraryEvent::PlaylistTracksChanged { playlist_id });
                }
                report
            });
            let _ = event_tx.send(LibraryEvent::RemotePlaylistsImported {
                key: server.key(),
                outcome,
            });
        });
    }

    pub fn is_scanning(&self) -> bool {
        self.scan_state.scanning.load(Ordering::Acquire)
    }

    pub fn clear_and_rescan(&self, paths: Vec<PathBuf>) {
        self.request_rescan(paths, true, false);
    }

    pub fn hold_rescans(&self) -> RescanHold {
        self.scan_state.holds.fetch_add(1, Ordering::AcqRel);
        RescanHold(self.scan_state.clone())
    }

    pub fn watched_change(&self, folders: Vec<PathBuf>) {
        let state = self.scan_state.clone();
        if state.holds.load(Ordering::Acquire) > 0 {
            return;
        }
        *state.folders.lock().unwrap() = folders;
        *state.last_change.lock().unwrap() = Some(Instant::now());
        if state.watch_pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let repo = self.repo.clone();
        let event_tx = self.event_tx.clone();
        let executor = self.executor.clone();
        self.executor
            .spawn(async move {
                loop {
                    let now = Instant::now();
                    let quiet = state.last_change.lock().unwrap().unwrap_or(now) + WATCH_QUIET;
                    let ready_at = match *state.last_finished.lock().unwrap() {
                        Some(finished) => quiet.max(finished + WATCH_COOLDOWN),
                        None => quiet,
                    };
                    if now >= ready_at {
                        break;
                    }
                    executor.timer(ready_at - now).await;
                }
                state.watch_pending.store(false, Ordering::Release);
                if state.holds.load(Ordering::Acquire) > 0 {
                    return;
                }
                Self::spawn_scan(repo, event_tx, executor.clone(), state);
            })
            .detach();
    }

    pub fn request_rescan(&self, folders: Vec<PathBuf>, force: bool, manual: bool) {
        if !force && !manual && self.scan_state.holds.load(Ordering::Acquire) > 0 {
            return;
        }
        *self.scan_state.folders.lock().unwrap() = folders;
        if manual {
            self.scan_state.manual.store(true, Ordering::Release);
        }
        let generation = self.scan_state.debounce_gen.fetch_add(1, Ordering::AcqRel) + 1;

        if force {
            Self::spawn_scan(
                self.repo.clone(),
                self.event_tx.clone(),
                self.executor.clone(),
                self.scan_state.clone(),
            );
            return;
        }

        let state = self.scan_state.clone();
        let repo = self.repo.clone();
        let event_tx = self.event_tx.clone();
        let executor = self.executor.clone();
        self.executor
            .spawn(async move {
                executor.timer(SCAN_DEBOUNCE).await;
                if state.debounce_gen.load(Ordering::Acquire) != generation {
                    return;
                }
                Self::spawn_scan(repo, event_tx, executor.clone(), state);
            })
            .detach();
    }

    fn spawn_scan(
        repo: Arc<dyn LibraryRepository>,
        event_tx: flume::Sender<LibraryEvent>,
        executor: gpui::BackgroundExecutor,
        state: Arc<ScanState>,
    ) {
        if state.scanning.swap(true, Ordering::AcqRel) {
            state.pending.store(true, Ordering::Release);
            return;
        }

        let task_executor = executor.clone();
        executor
            .spawn(async move {
                loop {
                    let folders = state.folders.lock().unwrap().clone();
                    let manual = state.manual.swap(false, Ordering::AcqRel);
                    Self::run_scan(
                        repo.clone(),
                        event_tx.clone(),
                        task_executor.clone(),
                        state.clone(),
                        folders,
                        manual,
                    )
                    .await;
                    *state.last_finished.lock().unwrap() = Some(Instant::now());

                    if state.pending.swap(false, Ordering::AcqRel) {
                        continue;
                    }
                    state.scanning.store(false, Ordering::Release);
                    if state.pending.load(Ordering::Acquire)
                        && !state.scanning.swap(true, Ordering::AcqRel)
                    {
                        continue;
                    }
                    break;
                }
                let _ = event_tx.send(LibraryEvent::ScanIdle);
            })
            .detach();
    }

    async fn run_scan(
        repo: Arc<dyn LibraryRepository>,
        event_tx: flume::Sender<LibraryEvent>,
        inner_executor: gpui::BackgroundExecutor,
        state: Arc<ScanState>,
        paths: Vec<PathBuf>,
        manual: bool,
    ) {
        let scope = ScanScope::probe(&*repo, &paths);
        let warning = if scope.unavailable.is_empty() {
            state.warned_unavailable.store(false, Ordering::Release);
            None
        } else {
            let folder = scope
                .unavailable
                .iter()
                .map(|path| path.to_string_lossy())
                .collect::<Vec<_>>()
                .join(", ");
            log::warn!("Folder unavailable, its tracks stay hidden: {}", folder);
            let first = !state.warned_unavailable.swap(true, Ordering::AcqRel);
            (manual || first).then_some(folder)
        };
        Self::scan_available(
            repo,
            event_tx.clone(),
            inner_executor,
            scope,
            manual,
            &state,
        )
        .await;
        if let Some(folder) = warning {
            let _ = event_tx.send(LibraryEvent::ScanFolderUnavailable { folder });
        }
    }

    async fn scan_available(
        repo: Arc<dyn LibraryRepository>,
        event_tx: flume::Sender<LibraryEvent>,
        inner_executor: gpui::BackgroundExecutor,
        scope: ScanScope,
        manual: bool,
        state: &ScanState,
    ) {
        let reported_errors = &state.reported_scan_errors;
        // Cheap walk + fingerprint. Fast path: if nothing on disk changed
        // since the last successful scan, skip all DB work entirely. This
        // is what makes run-on-launch / background rescans viable.
        let mut sources = music_indexer::collect_sources(&scope.available);
        *state.playlist_walk.lock().unwrap() = Some(PlaylistWalk {
            files: std::mem::take(&mut sources.playlist_files),
            offline: scope.unavailable.clone(),
        });
        let folders_key = scope.folders_key();
        if state.is_up_to_date(&*repo, &sources.fingerprint, &folders_key) {
            let _ = event_tx.send(LibraryEvent::ScanComplete);
            if manual {
                let _ = event_tx.send(LibraryEvent::ScanUpToDate);
            }
            Self::sync_folder_playlists(&*repo, &event_tx, state, false);
            return;
        }

        let _ = event_tx.send(LibraryEvent::ScanStarted);
        let fingerprint = sources.fingerprint.clone();
        if manual {
            reported_errors.lock().unwrap().clear();
        }

        if let Err(e) = repo.reconcile_local_sources(&scope.local_folders()) {
            log::error!("Failed to reconcile library folders: {}", e);
            let _ = event_tx.send(LibraryEvent::ScanComplete);
            let _ = event_tx.send(LibraryEvent::ScanFailed);
            return;
        }

        // Covers survive clear(); hand the pipeline their hashes so it skips
        // regenerating thumbnails that already exist.
        let known_hashes: HashSet<String> = repo
            .cover_art_hashes()
            .map(|pairs| pairs.into_iter().map(|(hash, _)| hash).collect())
            .unwrap_or_default();

        let mut session = match repo.open_scan_session() {
            Ok(session) => session,
            Err(e) => {
                log::error!("Failed to open scan session: {}", e);
                let _ = event_tx.send(LibraryEvent::ScanComplete);
                let _ = event_tx.send(LibraryEvent::ScanFailed);
                return;
            }
        };
        if let Err(e) = session.clear() {
            log::error!("Failed to clear library: {}", e);
            let _ = event_tx.send(LibraryEvent::ScanComplete);
            let _ = event_tx.send(LibraryEvent::ScanFailed);
            return;
        }

        if scope.available.is_empty() {
            let ok = finish_scan(&*repo, state, session, &fingerprint, &folders_key);
            let _ = event_tx.send(LibraryEvent::CatalogChanged);
            let _ = event_tx.send(LibraryEvent::ScanComplete);
            let _ = event_tx.send(scan_outcome(ok));
            if ok {
                Self::sync_folder_playlists(&*repo, &event_tx, state, true);
            }
            return;
        }

        // Run the parallel pipeline on a background pool worker; consume
        // its events here and feed the batched writer. The bounded channel
        // applies backpressure so cover bytes don't pile up in memory.
        // (The pipeline's own parse workers are dedicated threads — the
        // indexer worker pool carve-out.)
        let (scan_tx, scan_rx) = flume::bounded(512);
        inner_executor
            .spawn(async move {
                music_indexer::run(sources, known_hashes, scan_tx);
            })
            .detach();

        let mut completed = false;
        loop {
            if scan_rx.is_empty()
                && let Err(e) = session.flush()
            {
                log::error!("Failed to commit scanned tracks: {}", e);
            }
            match scan_rx.recv_async().await {
                Ok(ScanEvent::Cover {
                    hash,
                    small,
                    large,
                    source_path,
                    embedded,
                }) => {
                    if let Err(e) = session.add_cover(&hash, small, large, &source_path, embedded) {
                        log::error!("Failed to insert cover art: {}", e);
                    }
                }
                Ok(ScanEvent::Track(track)) => {
                    if let Err(e) = session.add_track(to_scan_track(track)) {
                        log::error!("Failed to insert track: {}", e);
                    }
                }
                Ok(ScanEvent::Progress { scanned }) => {
                    let _ = event_tx.send(LibraryEvent::ScanProgress { scanned });
                }
                Ok(ScanEvent::Error { path, error }) => {
                    let mut reported = reported_errors.lock().unwrap();
                    let key = (path, error);
                    if !reported.contains(&key) {
                        log::warn!("Scan error for {}: {}", key.0.display(), key.1);
                        reported.insert(key);
                    }
                }
                Ok(ScanEvent::Complete) => {
                    completed = true;
                    break;
                }
                Err(_) => break,
            }
        }

        if !completed {
            log::error!("Scan pipeline stopped before completing; changes left unapplied");
            drop(session);
            let _ = event_tx.send(LibraryEvent::CatalogChanged);
            let _ = event_tx.send(LibraryEvent::ScanComplete);
            let _ = event_tx.send(LibraryEvent::ScanFailed);
            return;
        }

        let ok = finish_scan(&*repo, state, session, &fingerprint, &folders_key);
        let _ = event_tx.send(LibraryEvent::CatalogChanged);
        let _ = event_tx.send(LibraryEvent::ScanComplete);
        let _ = event_tx.send(scan_outcome(ok));
        if ok {
            Self::sync_folder_playlists(&*repo, &event_tx, state, true);
        }
    }
}

fn synced_source(
    repo: &dyn LibraryRepository,
    server: &crate::servers::RemoteServer,
) -> Result<i64, crate::servers::RemoteError> {
    crate::remote_sync::source_ids(repo)
        .get(&server.key())
        .copied()
        .ok_or(crate::servers::RemoteError::NotSynced)
}

fn import_playlists_unless_syncing(
    repo: &dyn LibraryRepository,
    state: &RemoteSyncState,
    server: &crate::servers::RemoteServer,
    scope: crate::servers::PlaylistScope,
) -> Result<(crate::remote_sync::PlaylistImport, Vec<i64>), crate::servers::RemoteError> {
    let _one_at_a_time = state
        .playlist_imports
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if state
        .active
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(&server.key())
    {
        return Err(crate::servers::RemoteError::Syncing);
    }
    synced_source(repo, server).and_then(|source_id| {
        crate::remote_sync::import_playlists(repo, source_id, &server.config, scope)
    })
}

fn folder_unavailable(path: &Path, had_media: impl Fn(&Path) -> bool) -> bool {
    match std::fs::read_dir(path) {
        Err(_) => true,
        Ok(mut entries) => match entries.next() {
            None => had_media(path),
            Some(entry) => entry.is_err(),
        },
    }
}

struct ScanScope {
    available: Vec<PathBuf>,
    unavailable: Vec<PathBuf>,
}

impl ScanScope {
    fn probe(repo: &dyn LibraryRepository, paths: &[PathBuf]) -> Self {
        let had_media = |root: &Path| {
            repo.has_media_under(&root.to_string_lossy())
                .unwrap_or(true)
        };
        let (unavailable, available) = paths
            .iter()
            .cloned()
            .partition(|path| folder_unavailable(path, had_media));
        Self {
            available,
            unavailable,
        }
    }

    fn folders_key(&self) -> String {
        let mut items: Vec<String> = self
            .available
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .chain(
                self.unavailable
                    .iter()
                    .map(|p| format!("?{}", p.to_string_lossy())),
            )
            .collect();
        items.sort();
        items.join("\n")
    }

    fn local_folders(&self) -> Vec<music_library::LocalFolder> {
        let folder = |path: &PathBuf, available: bool| music_library::LocalFolder {
            path: path.to_string_lossy().into_owned(),
            available,
        };
        self.available
            .iter()
            .map(|path| folder(path, true))
            .chain(self.unavailable.iter().map(|path| folder(path, false)))
            .collect()
    }
}

pub fn folders_scanned(repo: &dyn LibraryRepository, folders: &[PathBuf]) -> bool {
    let seen = |scanned: &str| {
        folders.iter().all(|folder| {
            let folder = folder.to_string_lossy();
            scanned.lines().any(|line| line == folder)
        })
    };
    matches!(repo.scan_fingerprint(), Ok(Some(_)))
        && matches!(repo.scan_folders(), Ok(Some(scanned)) if seen(&scanned))
}

fn scan_outcome(ok: bool) -> LibraryEvent {
    if ok {
        LibraryEvent::ScanSucceeded
    } else {
        LibraryEvent::ScanFailed
    }
}

/// Whether the library matched the disk *before* we wrote to it, captured so the
/// fingerprint is only advanced when our own write is the sole delta. Advancing it
/// otherwise would absorb an unrelated, not-yet-indexed change and the fast path
/// would then skip it forever.
struct ScanBaseline {
    up_to_date: bool,
    scope: ScanScope,
    folders_key: String,
}

impl ScanBaseline {
    fn capture(repo: &dyn LibraryRepository, state: &ScanState, folders: &[PathBuf]) -> Self {
        let scope = ScanScope::probe(repo, folders);
        let folders_key = scope.folders_key();
        let pre = music_indexer::collect_sources(&scope.available).fingerprint;
        let up_to_date = !state.outdated.load(Ordering::Acquire)
            && matches!(repo.scan_fingerprint(), Ok(Some(fp)) if fp == pre)
            && matches!(repo.scan_folders(), Ok(Some(f)) if f == folders_key);
        Self {
            up_to_date,
            scope,
            folders_key,
        }
    }

    fn rebaseline(&self, repo: &dyn LibraryRepository, state: &ScanState) {
        if !self.up_to_date
            || state.outdated.load(Ordering::Acquire)
            || !matches!(repo.scan_fingerprint(), Ok(Some(_)))
        {
            return;
        }
        let post = music_indexer::collect_sources(&self.scope.available).fingerprint;
        if !matches!(repo.scan_fingerprint(), Ok(Some(_))) {
            return;
        }
        store_fingerprint(repo, state, &post, &self.folders_key);
    }
}

/// Re-read one file and patch its rows in place. Going back through
/// `read_metadata` rather than mapping the edits straight into SQL is what keeps
/// the row identical to what a full rescan would produce — normalization
/// (genre splitting, year extraction, title fallback) stays in one place.
fn reindex_one(repo: &dyn LibraryRepository, track_id: i64, path: &Path) -> anyhow::Result<()> {
    let scanned = music_indexer::metadata::read_metadata(path)?;

    let artist_names = clean_artist_names(scanned.artist_names.clone());
    let album_artist_names = clean_artist_names(scanned.album_artist_names.clone());
    let artist_ids = resolve_artists(repo, &artist_names)?;
    let album_title = music_library::clean_album_title(scanned.album_title.clone());

    let album_id = match album_title.as_deref() {
        Some(title) => Some(repo.upsert_album(title, scanned.year, None)?),
        None => None,
    };

    let new_track = NewTrack {
        path: scanned.path.to_string_lossy().into_owned(),
        title: scanned.title.clone(),
        album_title,
        artist_names,
        track_number: scanned.track_number,
        disc_number: disc_number(scanned.disc_number, &scanned.path),
        year: scanned.year,
        release_id: scanned.release_id.clone(),
        release_year: scanned.release_year,
        duration_ms: scanned.duration_ms,
        cover_art_id: None,
        start_offset_ms: scanned.start_offset_ms,
        bitrate: scanned.bitrate,
    };

    let upserted = repo.upsert_track(&new_track, album_id, &artist_ids)?;
    let album_artist_ids = resolve_artists(repo, &album_artist_names)?;
    repo.set_track_album_artists(upserted, &album_artist_ids)?;
    if upserted != track_id {
        log::error!(
            "Tag write moved track {} to a different row ({}); content key changed unexpectedly",
            track_id,
            upserted
        );
    }
    repo.set_track_genres(upserted, &scanned.genres)?;
    repo.set_track_cover(upserted, resolve_cover(repo, &scanned)?)?;
    Ok(())
}

/// Store the cover the file now resolves to and hand back its id, or `None` when the
/// file has none. Reads whatever `read_metadata` decided, so an embedded picture and a
/// neighbouring image file are treated exactly as a scan would treat them.
fn resolve_cover(
    repo: &dyn LibraryRepository,
    scanned: &music_indexer::ScannedTrack,
) -> anyhow::Result<Option<i64>> {
    let Some(music_indexer::CoverArt::Bytes {
        data,
        source_path,
        embedded,
    }) = &scanned.cover_art
    else {
        return Ok(None);
    };
    Ok(Some(repo.save_cover_art(
        data,
        &source_path.to_string_lossy(),
        *embedded,
    )?))
}

/// How a track tag edit gave out. Each needs its own recovery: a refusal and a
/// failed write both leave the file and the DB untouched, while a failed re-index
/// means the file already moved on and only a full rescan can catch the DB up.
enum TagEditFailure {
    Refused(&'static str),
    Write(anyhow::Error),
    Reindex(anyhow::Error),
}

/// Everything one track tag edit does to disk and to the DB, in order. Lifted out
/// of the spawned task so tests exercise this sequence rather than a re-creation
/// of it; the task keeps the error handling, which needs its own context.
fn apply_track_tags(
    repo: &dyn LibraryRepository,
    track_id: i64,
    path: &Path,
    edits: &tag_writer::TrackTagEdits,
) -> std::result::Result<(), TagEditFailure> {
    match repo.track(track_id) {
        Ok(Some(track)) if track.is_cue => return Err(TagEditFailure::Refused("cue track")),
        Ok(Some(_)) => {}
        Ok(None) => return Err(TagEditFailure::Refused("unknown track")),
        Err(e) => return Err(TagEditFailure::Reindex(e.into())),
    }
    tag_writer::write_metadata(path, edits).map_err(TagEditFailure::Write)?;
    reindex_one(repo, track_id, path).map_err(TagEditFailure::Reindex)?;
    settle_derived_rows(repo, "tag edit");
    Ok(())
}

/// The same for a whole album: write the shared fields into every track, then settle
/// the `albums` row the new key landed on. Returns how many files
/// actually changed; the error carries the file it stopped on.
fn apply_album_tags(
    repo: &dyn LibraryRepository,
    tracks: &[music_library::Track],
    edits: &AlbumTagEdits,
) -> std::result::Result<usize, (String, anyhow::Error)> {
    let mut written = 0usize;
    for track in tracks {
        let path = PathBuf::from(&track.path);
        match write_album_fields(repo, track.id, &path, edits) {
            Ok(true) => written += 1,
            Ok(false) => {}
            Err(e) => return Err((track.path.clone(), e)),
        }
    }
    settle_derived_rows(repo, "album tag edit");
    Ok(written)
}

/// Bring derived rows in line with the tracks that now exist: settle every album's
/// cover by the deterministic rule, then drop what nothing references any more.
///
/// Both the scan and the point-update paths owe this, and they owe it *identically* —
/// the point update is only an optimisation over a rescan, so any step one takes and
/// the other skips shows up as a library that changes when it is re-indexed.
fn settle_derived_rows(repo: &dyn LibraryRepository, what: &str) {
    if let Err(e) = repo.regroup_albums() {
        log::error!("Failed to regroup albums after {}: {}", what, e);
    }
    if let Err(e) = repo.resolve_album_covers() {
        log::error!("Failed to resolve album covers after {}: {}", what, e);
    }
    if let Err(e) = repo.resolve_album_years() {
        log::error!("Failed to resolve album years after {}: {}", what, e);
    }
    if let Err(e) = repo.resolve_album_artists() {
        log::error!("Failed to resolve album artists after {}: {}", what, e);
    }
    if let Err(e) = repo.refresh_item_snapshots() {
        log::error!("Failed to refresh item snapshots after {}: {}", what, e);
    }
    if let Err(e) = repo.delete_orphaned_albums_and_artists() {
        log::error!("Failed to clean up after {}: {}", what, e);
    }
}

/// Whether the file's cover is already what the edit asks for, so that re-saving an
/// album without touching its art does not rewrite every one of its files.
///
/// Compares the *embedded* picture only. An album whose art comes from a neighbouring
/// image file reads back as `embedded: false`, and asking to `Replace` it has to write
/// even when the bytes match, or the picture would never move into the tag where it
/// takes priority.
fn cover_already_matches(
    current: &music_indexer::ScannedTrack,
    edit: &tag_writer::CoverEdit,
) -> bool {
    let embedded = match &current.cover_art {
        Some(music_indexer::CoverArt::Bytes {
            data,
            embedded: true,
            ..
        }) => Some(data.as_slice()),
        _ => None,
    };
    match edit {
        tag_writer::CoverEdit::Keep => true,
        tag_writer::CoverEdit::Remove => embedded.is_none(),
        tag_writer::CoverEdit::Replace { bytes } => embedded == Some(bytes.as_slice()),
    }
}

/// Overwrite only the album-level fields of one file, keeping its per-track tags
/// as they are on disk.
fn write_album_fields(
    repo: &dyn LibraryRepository,
    track_id: i64,
    path: &Path,
    edits: &AlbumTagEdits,
) -> anyhow::Result<bool> {
    let current = music_indexer::metadata::read_metadata(path)?;
    if current.album_title == edits.album
        && edits.year.is_none_or(|year| current.year == year)
        && edits
            .release_year
            .is_none_or(|year| current.release_year == year)
        && current.album_artist_names == edits.album_artists
        && current.genres == edits.genres
        && cover_already_matches(&current, &edits.cover)
    {
        return Ok(false);
    }
    let merged = tag_writer::TrackTagEdits {
        title: current.title,
        artists: current.artist_names,
        album: edits.album.clone(),
        album_artists: edits.album_artists.clone(),
        track_number: current.track_number,
        disc_number: current.disc_number,
        year: edits.year.unwrap_or(current.year),
        release_year: edits.release_year,
        genres: edits.genres.clone(),
        removed_tags: Vec::new(),
        added_tags: Vec::new(),
        cover: edits.cover.clone(),
    };
    tag_writer::write_metadata(path, &merged)?;
    reindex_one(repo, track_id, path)?;
    Ok(true)
}

fn resolve_artists(
    repo: &dyn LibraryRepository,
    names: &[String],
) -> anyhow::Result<Vec<(i64, i32)>> {
    let mut ids = Vec::with_capacity(names.len());
    for (position, name) in names.iter().enumerate() {
        ids.push((repo.upsert_artist(name)?, position as i32));
    }
    Ok(ids)
}

fn report_tag_error(path: &str, err: &anyhow::Error) {
    log::error!("Failed to write tags for {}: {}", path, err);
    let strings = crate::localization::tr();
    diagnostics::notify_error(
        strings.tag_write_failed_title.to_string(),
        strings.tags_save_failed(&err.to_string()),
    );
}

fn force_rescan(
    repo: Arc<dyn LibraryRepository>,
    event_tx: flume::Sender<LibraryEvent>,
    executor: gpui::BackgroundExecutor,
    scan_state: Arc<ScanState>,
    folders: Vec<PathBuf>,
) {
    *scan_state.folders.lock().unwrap() = folders;
    LibraryService::spawn_scan(repo, event_tx, executor, scan_state);
}

pub(crate) fn is_placeholder_artist(name: &str) -> bool {
    matches!(
        name.to_lowercase().as_str(),
        "" | "[no artist]"
            | "no artist"
            | "[unknown]"
            | "<unknown>"
            | "unknown"
            | "unknown artist"
            | "[unknown artist]"
            | "n/a"
            | "none"
    )
}

fn clean_artist_names(names: Vec<String>) -> Vec<String> {
    names
        .into_iter()
        .map(|name| name.trim().to_string())
        .filter(|name| !is_placeholder_artist(name))
        .collect()
}

pub(crate) fn disc_number(tagged: Option<u32>, path: &Path) -> Option<u32> {
    tagged.or_else(|| music_indexer::cue::folder_disc_number(path))
}

fn to_scan_track(track: PreparedTrack) -> ScanTrack {
    let file_size = std::fs::metadata(&track.path).ok().map(|meta| meta.len());
    ScanTrack {
        file_size,
        path: track.path.to_string_lossy().into_owned(),
        title: track.title,
        album_title: music_library::clean_album_title(track.album_title),
        artist_names: clean_artist_names(track.artist_names),
        album_artist_names: clean_artist_names(track.album_artist_names),
        track_number: track.track_number,
        disc_number: disc_number(track.disc_number, &track.path),
        year: track.year,
        release_id: track.release_id,
        release_year: track.release_year,
        genres: track.genres,
        duration_ms: track.duration_ms,
        cover_hash: track.cover_hash,
        start_offset_ms: track.start_offset_ms,
        bitrate: track.bitrate,
        is_cue: track.is_cue,
        lyrics: track
            .lyrics
            .into_iter()
            .map(|l| music_library::ScanLyrics {
                text: l.text,
                source: l.source.as_str().to_string(),
            })
            .collect(),
    }
}

fn finish_scan(
    repo: &dyn LibraryRepository,
    state: &ScanState,
    session: Box<dyn ScanWrite>,
    fingerprint: &str,
    folders_key: &str,
) -> bool {
    state.outdated.store(false, Ordering::Release);
    match session.finish() {
        Ok(()) => {
            finalize_rescan(repo, state, fingerprint, folders_key);
            true
        }
        Err(e) => {
            state.flag_outdated();
            log::error!("Failed to finish scan session: {}", e);
            false
        }
    }
}

/// Post-scan cleanup, run on the main connection after the writer connection is
/// dropped: drop orphaned albums/artists/covers, and record the fingerprint that
/// future fast-path checks compare to.
fn finalize_rescan(
    repo: &dyn LibraryRepository,
    state: &ScanState,
    fingerprint: &str,
    folders_key: &str,
) {
    settle_derived_rows(repo, "scan");
    store_fingerprint(repo, state, fingerprint, folders_key);
    if let Err(e) = repo.maintain_storage() {
        log::error!("Failed to maintain library storage: {}", e);
    }
}

fn store_fingerprint(
    repo: &dyn LibraryRepository,
    state: &ScanState,
    fingerprint: &str,
    folders_key: &str,
) {
    if state.outdated.load(Ordering::Acquire) {
        return;
    }
    if let Err(e) = repo.set_scan_meta(fingerprint, folders_key) {
        log::error!("Failed to store scan fingerprint: {}", e);
    }
    if state.outdated.load(Ordering::Acquire) {
        state.mark_outdated(repo);
    }
}

const WEB_COVER_MAX: u32 = 1440;
const WEB_COVER_QUALITY: u8 = 90;

fn transcode_web_cover(bytes: Vec<u8>) -> (Vec<u8>, String) {
    let original_type = cover_content_type(&bytes).to_string();
    let dims = image::ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format()
        .ok()
        .and_then(|r| r.into_dimensions().ok());

    if let Some((w, h)) = dims
        && w <= WEB_COVER_MAX
        && h <= WEB_COVER_MAX
    {
        return (bytes, original_type);
    }

    let Ok(img) = image::load_from_memory(&bytes) else {
        return (bytes, original_type);
    };
    let rgb = img
        .resize(
            WEB_COVER_MAX,
            WEB_COVER_MAX,
            image::imageops::FilterType::Lanczos3,
        )
        .into_rgb8();
    let mut out = std::io::Cursor::new(Vec::new());
    let ok = {
        let mut encoder =
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, WEB_COVER_QUALITY);
        encoder.encode_image(&rgb).is_ok()
    };
    if ok {
        (out.into_inner(), "image/jpeg".to_string())
    } else {
        (bytes, original_type)
    }
}

fn cover_content_type(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0xFF, 0xD8]) {
        "image/jpeg"
    } else if bytes.starts_with(b"\x89PNG") {
        "image/png"
    } else if bytes.len() > 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else if bytes.starts_with(b"GIF8") {
        "image/gif"
    } else if bytes.starts_with(b"BM") {
        "image/bmp"
    } else {
        "application/octet-stream"
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use music_library::SqliteLibrary;

    use super::*;

    struct Workspace {
        repo: SqliteLibrary,
        folder: PathBuf,
    }

    impl Workspace {
        fn new() -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let folder = std::env::temp_dir().join(format!(
                "pawse-tag-service-{}-{}",
                std::process::id(),
                n
            ));
            let _ = std::fs::remove_dir_all(&folder);
            std::fs::create_dir_all(&folder).unwrap();
            let repo = SqliteLibrary::open_at(folder.join("library.db")).unwrap();
            Self { repo, folder }
        }

        fn add_file(&self, name: &str, fixture: &str) -> PathBuf {
            let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap();
            let src = PathBuf::from(manifest).join("../../fixtures").join(fixture);
            let dst = self.folder.join(name);
            std::fs::copy(&src, &dst).unwrap();
            dst
        }

        fn folders(&self) -> Vec<PathBuf> {
            vec![self.folder.clone()]
        }

        /// Index the folder with the real pipeline, exactly as `run_scan` drives it —
        /// only the GPUI executor and the event bus are left out. A hand-rolled stand-in
        /// can only seed the state its author remembered to model, which is how the
        /// missing album cover went unnoticed.
        fn scan(&self) {
            let sources = music_indexer::collect_sources(&self.folders());
            let known_hashes: HashSet<String> = self
                .repo
                .cover_art_hashes()
                .map(|pairs| pairs.into_iter().map(|(hash, _)| hash).collect())
                .unwrap_or_default();
            let scope = ScanScope::probe(&self.repo, &self.folders());
            self.repo
                .reconcile_local_sources(&scope.local_folders())
                .unwrap();
            let mut session = self.repo.open_scan_session().unwrap();
            session.clear().unwrap();

            let (tx, rx) = flume::unbounded();
            let worker = std::thread::spawn(move || music_indexer::run(sources, known_hashes, tx));
            while let Ok(event) = rx.recv() {
                match event {
                    ScanEvent::Cover {
                        hash,
                        small,
                        large,
                        source_path,
                        embedded,
                    } => session
                        .add_cover(&hash, small, large, &source_path, embedded)
                        .unwrap(),
                    ScanEvent::Track(track) => session.add_track(to_scan_track(track)).unwrap(),
                    ScanEvent::Error { path, error } => panic!("scan failed on {path:?}: {error}"),
                    ScanEvent::Complete => break,
                    ScanEvent::Progress { .. } => {}
                }
            }
            worker.join().unwrap();
            session.finish().unwrap();
            settle_derived_rows(&self.repo, "scan");
        }

        /// Index one file as a cue track. Only the scanner ever sets that flag, and
        /// there is no cue fixture, so the row goes in through the same scan session
        /// the scanner writes through rather than a back door built for the test.
        fn add_cue_track(&self, path: &Path) -> i64 {
            let mut session = self.repo.open_scan_session().unwrap();
            session.clear().unwrap();
            session
                .add_track(ScanTrack {
                    path: path.to_string_lossy().into_owned(),
                    title: Some("Cue Track".into()),
                    album_title: Some("Cue Album".into()),
                    artist_names: vec!["Band".into()],
                    album_artist_names: vec!["Band".into()],
                    track_number: Some(1),
                    disc_number: Some(1),
                    year: Some(1999),
                    release_id: None,
                    release_year: None,
                    genres: vec!["Rock".into()],
                    duration_ms: Some(1000),
                    cover_hash: None,
                    start_offset_ms: Some(0),
                    bitrate: None,
                    is_cue: true,
                    lyrics: Vec::new(),
                    file_size: None,
                })
                .unwrap();
            session.finish().unwrap();
            self.track_id(path)
        }

        fn track_id(&self, path: &Path) -> i64 {
            let wanted = path.to_string_lossy();
            self.repo
                .all_tracks()
                .unwrap()
                .into_iter()
                .find(|t| t.path == wanted)
                .unwrap_or_else(|| panic!("{wanted} was not indexed"))
                .id
        }

        /// The library as the screens read it, rendered so two runs can be compared.
        /// Row ids are left out — a rescan mints new ones — but cover ids survive
        /// `clear()`, so those stay in.
        fn snapshot(&self) -> String {
            let mut out = String::new();
            let mut albums = self.repo.albums().unwrap();
            albums.sort_by(|a, b| (&a.title, a.year).cmp(&(&b.title, b.year)));
            for album in &albums {
                out += &format!(
                    "album {:?} year={:?} cover={:?} artists={:?} known={} genres={:?}\n",
                    album.title,
                    album.year,
                    album.cover_art_id,
                    self.repo.album_artists(album.id).unwrap(),
                    self.repo.album_artist_known(album.id).unwrap(),
                    self.repo.album_genres(album.id).unwrap(),
                );
                let mut tracks = self.repo.tracks_for_album(album.id).unwrap();
                tracks.sort_by(|a, b| a.path.cmp(&b.path));
                for track in tracks {
                    out += &format!(
                        "  {:?} title={:?} artists={:?} album_artists={:?} genres={:?} n={:?} disc={} \
                         year={:?} cover={:?}\n",
                        Path::new(&track.path).file_name().unwrap(),
                        track.title,
                        self.repo.track_artists(track.id).unwrap(),
                        self.repo.track_album_artists(track.id).unwrap(),
                        self.repo.track_genres(track.id).unwrap(),
                        track.track_number,
                        track.disc_number,
                        track.year,
                        track.cover_art_id,
                    );
                }
            }
            out
        }

        fn mark_in_sync(&self) {
            let fingerprint = music_indexer::collect_sources(&self.folders()).fingerprint;
            self.repo
                .set_scan_meta(
                    &fingerprint,
                    &ScanScope::probe(&self.repo, &self.folders()).folders_key(),
                )
                .unwrap();
        }

        fn disk_fingerprint(&self) -> String {
            music_indexer::collect_sources(&self.folders()).fingerprint
        }
    }

    impl Drop for Workspace {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.folder);
        }
    }

    fn cover_bytes() -> Vec<u8> {
        let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        std::fs::read(PathBuf::from(manifest).join("../../fixtures/cover_alternate.png")).unwrap()
    }

    fn edits_titled(title: &str) -> tag_writer::TrackTagEdits {
        tag_writer::TrackTagEdits {
            title: Some(title.to_string()),
            artists: vec!["Seed Artist".into()],
            album: Some("Seed Album".into()),
            year: Some(2001),
            ..Default::default()
        }
    }

    #[test]
    fn a_change_made_during_a_scan_is_rescanned_only_when_that_scan_could_miss_it() {
        let ws = Workspace::new();
        ws.add_file("one.flac", "tagged_basic.flac");
        ws.scan();
        let state = ScanState::default();
        let fingerprint = ws.disk_fingerprint();
        let folders_key = ScanScope::probe(&ws.repo, &ws.folders()).folders_key();
        let up_to_date = || state.is_up_to_date(&ws.repo, &fingerprint, &folders_key);
        let finish = || {
            let session = ws.repo.open_scan_session().unwrap();
            finish_scan(&ws.repo, &state, session, &fingerprint, &folders_key)
        };

        state.mark_outdated(&ws.repo);
        assert!(!up_to_date());
        assert!(finish());
        assert!(up_to_date());

        state.mark_outdated(&ws.repo);
        finalize_rescan(&ws.repo, &state, &fingerprint, &folders_key);
        assert_eq!(ws.repo.scan_fingerprint().unwrap(), None);

        ws.mark_in_sync();
        assert!(!up_to_date());
        assert_eq!(ws.repo.scan_fingerprint().unwrap(), None);
        assert!(finish());
        assert!(up_to_date());
    }

    #[test]
    fn a_change_made_while_the_fingerprint_is_being_stored_drops_it() {
        let ws = Workspace::new();
        let state = ScanState::default();
        store_fingerprint(&ws.repo, &state, "old", "folders");
        assert_eq!(ws.repo.scan_fingerprint().unwrap(), Some("old".into()));

        let mut busy = ws.repo.open_scan_session().unwrap();
        busy.clear().unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| store_fingerprint(&ws.repo, &state, "new", "folders"));
            std::thread::sleep(Duration::from_millis(200));
            state.flag_outdated();
            busy.flush().unwrap();
        });
        assert_eq!(ws.repo.scan_fingerprint().unwrap(), None);
    }

    #[test]
    fn a_tag_edit_does_not_bring_back_a_fingerprint_dropped_meanwhile() {
        let ws = Workspace::new();
        ws.add_file("one.flac", "tagged_basic.flac");
        ws.scan();
        ws.mark_in_sync();
        let state = ScanState::default();
        let baseline = ScanBaseline::capture(&ws.repo, &state, &ws.folders());
        state.mark_outdated(&ws.repo);
        baseline.rebaseline(&ws.repo, &state);
        assert_eq!(ws.repo.scan_fingerprint().unwrap(), None);
    }

    #[test]
    fn an_empty_catalog_with_a_dropped_fingerprint_still_needs_a_launch_scan() {
        let ws = Workspace::new();
        let state = ScanState::default();
        assert!(!state.has_stale_catalog(&ws.repo));

        ws.repo.set_scan_meta("empty", "").unwrap();
        assert!(!state.has_stale_catalog(&ws.repo));

        ws.repo.invalidate_scan_fingerprint().unwrap();
        assert!(state.has_stale_catalog(&ws.repo));

        ws.repo.set_scan_meta("empty", "").unwrap();
        state.flag_outdated();
        assert!(state.has_stale_catalog(&ws.repo));
    }

    #[test]
    fn a_missing_root_or_a_file_is_unavailable() {
        let ws = Workspace::new();
        let never = |_: &Path| false;
        assert!(folder_unavailable(&ws.folder.join("unmounted"), never));
        let file = ws.add_file("one.flac", "tagged_basic.flac");
        assert!(folder_unavailable(&file, never));
        assert!(!folder_unavailable(&ws.folder, never));
    }

    #[test]
    fn an_empty_root_is_unavailable_only_when_the_library_had_media_under_it() {
        let ws = Workspace::new();
        let empty = ws.folder.join("mountpoint");
        std::fs::create_dir(&empty).unwrap();

        assert!(!folder_unavailable(&empty, |_| false));
        assert!(folder_unavailable(&empty, |_| true));
    }

    #[test]
    fn the_folders_key_is_unchanged_while_everything_is_online_and_marks_offline_roots() {
        let scope = ScanScope {
            available: vec![PathBuf::from("/b"), PathBuf::from("/a")],
            unavailable: vec![],
        };
        assert_eq!(scope.folders_key(), "/a\n/b");
        let scope = ScanScope {
            available: vec![PathBuf::from("/b")],
            unavailable: vec![PathBuf::from("/a")],
        };
        assert_eq!(scope.folders_key(), "/b\n?/a");
    }

    #[cfg(unix)]
    #[test]
    fn a_root_that_cannot_be_listed_is_unavailable() {
        use std::os::unix::fs::PermissionsExt;
        let ws = Workspace::new();
        let locked = ws.folder.join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::write(locked.join("a.flac"), b"x").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();

        let result = folder_unavailable(&locked, |_| false);

        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(result);
    }

    #[test]
    fn has_media_under_matches_whole_path_components() {
        let ws = Workspace::new();
        ws.add_file("one.flac", "tagged_basic.flac");
        ws.scan();
        let root = ws.folder.to_string_lossy().into_owned();
        assert!(ws.repo.has_media_under(&root).unwrap());
        assert!(!ws.repo.has_media_under(&format!("{root}-sibling")).unwrap());
        assert!(!ws.repo.has_media_under(&format!("{root}/nested")).unwrap());
    }

    #[test]
    fn a_file_moved_on_disk_keeps_its_id_and_like() {
        let ws = Workspace::new();
        let path = ws.add_file("one.flac", "tagged_basic.flac");
        ws.scan();
        let track_id = ws.track_id(&path);
        ws.repo.set_liked(track_id, true).unwrap();

        let moved = ws.folder.join("sorted").join("renamed.flac");
        std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
        std::fs::rename(&path, &moved).unwrap();
        ws.scan();

        assert_eq!(ws.track_id(&moved), track_id);
        let liked = ws.repo.liked_tracks().unwrap();
        assert_eq!(liked.len(), 1);
        assert!(liked[0].available);
        assert_eq!(liked[0].path, moved.to_string_lossy());
    }

    #[test]
    fn a_tag_edit_keeps_the_track_id_its_like_and_its_playlist() {
        let ws = Workspace::new();
        let path = ws.add_file("one.flac", "tagged_basic.flac");
        ws.scan();
        let track_id = ws.track_id(&path);

        ws.repo.set_liked(track_id, true).unwrap();
        let playlist = ws.repo.create_playlist("Mix").unwrap();
        ws.repo.add_track_to_playlist(playlist, track_id).unwrap();

        tag_writer::write_metadata(&path, &edits_titled("Renamed")).unwrap();
        reindex_one(&ws.repo, track_id, &path).unwrap();

        let track = ws.repo.track(track_id).unwrap().expect("row kept its id");
        assert_eq!(track.title, "Renamed");
        assert!(track.liked, "a like is not part of the file");
        assert_eq!(
            ws.repo.tracks_for_playlist(playlist).unwrap().len(),
            1,
            "playlist membership hangs off the track id"
        );
    }

    #[test]
    fn an_untagged_album_is_grouped_under_the_artist_its_tracks_share() {
        let ws = Workspace::new();
        let plain = ws.add_file("01.flac", "tagged_basic.flac");
        let featuring = ws.add_file("02.flac", "tagged_basic.flac");
        let silence = ws.add_file("03.flac", "tagged_basic.flac");
        for (path, n, artist) in [
            (&plain, 1u32, "Band"),
            (&featuring, 2, "Band Feat. Guest"),
            (&silence, 3, "[no artist]"),
        ] {
            tag_writer::write_metadata(
                path,
                &tag_writer::TrackTagEdits {
                    title: Some(format!("Track {n}")),
                    artists: vec![artist.into()],
                    album: Some("Record".into()),
                    album_artists: Vec::new(),
                    track_number: Some(n),
                    year: Some(2020),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        ws.scan();

        let names = |grouping: ArtistGrouping| {
            let mut names: Vec<(String, i64)> = ws
                .repo
                .artists(grouping)
                .unwrap()
                .into_iter()
                .map(|a| (a.name, a.track_count))
                .collect();
            names.sort();
            names
        };
        assert_eq!(
            names(ArtistGrouping::AlbumArtist),
            vec![("Band".to_string(), 3)],
            "every track of the album, the placeholder-tagged one included, follows Band"
        );
        assert_eq!(
            names(ArtistGrouping::TrackArtist),
            vec![
                (String::new(), 1),
                ("Band".to_string(), 1),
                ("Band Feat. Guest".to_string(), 1)
            ],
            "[no artist] is no artist at all, so that track is 'no metadata' here"
        );
        let album_id = ws.repo.albums().unwrap()[0].id;
        assert_eq!(ws.repo.album_artists(album_id).unwrap(), ["Band"]);
        assert!(ws.repo.album_artist_known(album_id).unwrap());
        let before = ws.snapshot();
        ws.scan();
        assert_eq!(before, ws.snapshot());
    }

    #[test]
    fn a_various_artists_album_shows_up_as_partial_on_its_performers_page() {
        let ws = Workspace::new();
        let solo = ws.add_file("solo.flac", "tagged_basic.flac");
        let credited = ws.add_file("comp1.flac", "tagged_basic.flac");
        let other = ws.add_file("comp2.flac", "tagged_basic.flac");
        for (path, album, album_artist, artist, n) in [
            (&solo, "Old Blood", "Mick Gordon", "Mick Gordon", 1u32),
            (
                &credited,
                "New Colossus",
                "Various Artists",
                "Mick Gordon",
                1,
            ),
            (&other, "New Colossus", "Various Artists", "Other", 2),
        ] {
            tag_writer::write_metadata(
                path,
                &tag_writer::TrackTagEdits {
                    title: Some(format!("{album} {n}")),
                    artists: vec![artist.into()],
                    album: Some(album.into()),
                    album_artists: vec![album_artist.into()],
                    track_number: Some(n),
                    year: Some(2017),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        ws.scan();

        let listed = ws.repo.artists(ArtistGrouping::AlbumArtist).unwrap();
        let mut names: Vec<(String, i64)> = listed
            .iter()
            .map(|a| (a.name.clone(), a.track_count))
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec![
                ("Mick Gordon".to_string(), 2),
                ("Various Artists".to_string(), 2)
            ]
        );

        let mick = listed.iter().find(|a| a.name == "Mick Gordon").unwrap().id;
        let tracks = ws
            .repo
            .tracks_by_artist(mick, ArtistGrouping::AlbumArtist)
            .unwrap();
        assert_eq!(tracks.len(), 2);
        let comp_id = ws
            .repo
            .track(ws.track_id(&credited))
            .unwrap()
            .unwrap()
            .album_id
            .unwrap();
        assert_eq!(
            artist_partial_albums(&ws.repo, &tracks),
            HashSet::from([comp_id]),
            "the compilation is partial on his page, so the Full albums toggle applies"
        );
        assert_eq!(
            artist_display_tracks(&ws.repo, mick, true, ArtistGrouping::AlbumArtist).len(),
            3
        );
    }

    #[test]
    fn an_untagged_track_follows_the_album_artist_its_siblings_carry() {
        let ws = Workspace::new();
        let tagged = ws.add_file("01.flac", "tagged_basic.flac");
        let untagged = ws.add_file("02.mp3", "tagged_mp3.mp3");
        tag_writer::write_metadata(
            &tagged,
            &tag_writer::TrackTagEdits {
                title: Some("Opener".into()),
                artists: vec!["Opener".into()],
                album: Some("Same Album".into()),
                album_artists: vec!["Headliner".into()],
                track_number: Some(2),
                year: Some(2020),
                ..Default::default()
            },
        )
        .unwrap();
        tag_writer::write_metadata(
            &untagged,
            &tag_writer::TrackTagEdits {
                title: Some("Guest Spot".into()),
                artists: vec!["Guest".into()],
                album: Some("Same Album".into()),
                album_artists: Vec::new(),
                track_number: Some(1),
                year: Some(2020),
                ..Default::default()
            },
        )
        .unwrap();
        ws.scan();

        let names = |grouping: ArtistGrouping| {
            let mut names: Vec<(String, i64)> = ws
                .repo
                .artists(grouping)
                .unwrap()
                .into_iter()
                .map(|a| (a.name, a.track_count))
                .collect();
            names.sort();
            names
        };
        assert_eq!(
            names(ArtistGrouping::AlbumArtist),
            vec![("Headliner".to_string(), 2)],
            "the album's artist is known from the tagged track, so the untagged one follows it"
        );
        assert_eq!(
            names(ArtistGrouping::TrackArtist),
            vec![("Guest".to_string(), 1), ("Opener".to_string(), 1)]
        );

        let album_id = ws.repo.albums().unwrap()[0].id;
        assert_eq!(
            ws.repo.album_artists(album_id).unwrap(),
            ["Headliner"],
            "the track that carries the tag names the album, not the lower-numbered one"
        );
        let before = ws.snapshot();
        ws.scan();
        assert_eq!(before, ws.snapshot());
    }

    #[test]
    fn clearing_the_album_artists_falls_back_to_the_track_artists() {
        let ws = Workspace::new();
        let path = ws.add_file("one.flac", "tagged_basic.flac");
        tag_writer::write_metadata(
            &path,
            &tag_writer::TrackTagEdits {
                title: Some("One".into()),
                artists: vec!["Real Artist".into()],
                album: Some("Comp".into()),
                album_artists: vec!["Various Artists".into()],
                ..Default::default()
            },
        )
        .unwrap();
        ws.scan();
        let track_id = ws.track_id(&path);
        let album_id = ws.repo.track(track_id).unwrap().unwrap().album_id.unwrap();
        assert_eq!(
            ws.repo.album_artists(album_id).unwrap(),
            ["Various Artists"]
        );

        let edits = AlbumTagEdits {
            album: Some("Comp".into()),
            album_artists: Vec::new(),
            year: Some(None),
            release_year: None,
            genres: Vec::new(),
            cover: tag_writer::CoverEdit::Keep,
        };
        assert!(write_album_fields(&ws.repo, track_id, &path, &edits).unwrap());
        settle_derived_rows(&ws.repo, "album tag edit");

        let album_id = ws.repo.track(track_id).unwrap().unwrap().album_id.unwrap();
        assert_eq!(
            ws.repo.album_artists(album_id).unwrap(),
            ["Real Artist"],
            "the scanner credits an album with no ALBUMARTIST to its track artists"
        );
    }

    #[test]
    fn renaming_an_album_merges_it_into_the_one_it_now_matches() {
        let ws = Workspace::new();
        let keeper = ws.add_file("keeper.flac", "tagged_basic.flac");
        let stray = ws.add_file("stray.flac", "tagged_basic.flac");
        for (path, album) in [(&keeper, "Kid A"), (&stray, "Kid A (typo)")] {
            tag_writer::write_metadata(
                path,
                &tag_writer::TrackTagEdits {
                    title: Some("T".into()),
                    artists: vec!["A".into()],
                    album: Some(album.to_string()),
                    year: Some(2000),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        ws.scan();
        let stray_id = ws.track_id(&stray);
        assert_eq!(ws.repo.albums().unwrap().len(), 2);

        let edits = AlbumTagEdits {
            album: Some("Kid A".into()),
            album_artists: Vec::new(),
            year: Some(Some(2000)),
            release_year: None,
            genres: Vec::new(),
            cover: tag_writer::CoverEdit::Keep,
        };
        write_album_fields(&ws.repo, stray_id, &stray, &edits).unwrap();
        ws.repo.delete_orphaned_albums_and_artists().unwrap();

        let albums = ws.repo.albums().unwrap();
        assert_eq!(
            albums.len(),
            1,
            "the vacated row must not linger: {albums:?}"
        );
        assert_eq!(ws.repo.tracks_for_album(albums[0].id).unwrap().len(), 2);
    }

    #[test]
    fn a_per_track_year_edit_keeps_the_album_whole() {
        let ws = Workspace::new();
        let stay = ws.add_file("stay.flac", "tagged_basic.flac");
        let move_me = ws.add_file("move.flac", "tagged_basic.flac");
        let numbered = |number: u32| tag_writer::TrackTagEdits {
            track_number: Some(number),
            ..edits_titled("T")
        };
        tag_writer::write_metadata(&stay, &numbered(1)).unwrap();
        tag_writer::write_metadata(&move_me, &numbered(2)).unwrap();
        ws.scan();
        let moved_id = ws.track_id(&move_me);
        let before = ws.repo.albums().unwrap();
        assert_eq!(before.len(), 1);

        let mut edits = numbered(2);
        edits.year = Some(2030);
        tag_writer::write_metadata(&move_me, &edits).unwrap();
        reindex_one(&ws.repo, moved_id, &move_me).unwrap();
        settle_derived_rows(&ws.repo, "test");

        let after = ws.repo.albums().unwrap();
        assert_eq!(after.len(), 1, "{after:?}");
        assert_eq!(after[0].id, before[0].id);
        assert_eq!(after[0].year, Some(2030));
    }

    #[test]
    fn an_album_save_without_a_year_keeps_every_song_its_own_year() {
        let ws = Workspace::new();
        let early = ws.add_file("01.flac", "tagged_basic.flac");
        let late = ws.add_file("02.flac", "tagged_basic.flac");
        for (path, number, year) in [(&early, 1, 1972), (&late, 2, 1989)] {
            tag_writer::write_metadata(
                path,
                &tag_writer::TrackTagEdits {
                    track_number: Some(number),
                    year: Some(year),
                    ..edits_titled("Hits")
                },
            )
            .unwrap();
        }
        ws.scan();
        let albums = ws.repo.albums().unwrap();
        assert_eq!(albums.len(), 1, "{albums:?}");
        let tracks = ws.repo.tracks_for_album(albums[0].id).unwrap();

        let edits = AlbumTagEdits {
            album: Some("Seed Album".into()),
            album_artists: Vec::new(),
            year: None,
            release_year: None,
            genres: vec!["Disco".into()],
            cover: tag_writer::CoverEdit::Keep,
        };
        assert_eq!(apply_album_tags(&ws.repo, &tracks, &edits).unwrap(), 2);

        let year_of = |path: &Path| music_indexer::metadata::read_metadata(path).unwrap().year;
        assert_eq!(year_of(&early), Some(1972));
        assert_eq!(year_of(&late), Some(1989));
        assert_eq!(ws.repo.albums().unwrap()[0].year, Some(1989));
    }

    #[test]
    fn an_album_save_that_changes_nothing_rewrites_no_file() {
        let ws = Workspace::new();
        let path = ws.add_file("one.flac", "tagged_basic.flac");
        tag_writer::write_metadata(&path, &edits_titled("One")).unwrap();
        ws.scan();
        let track_id = ws.track_id(&path);
        let before = std::fs::metadata(&path).unwrap().modified().unwrap();

        let edits = AlbumTagEdits {
            album: Some("Seed Album".into()),
            album_artists: Vec::new(),
            year: Some(Some(2001)),
            release_year: None,
            genres: Vec::new(),
            cover: tag_writer::CoverEdit::Keep,
        };
        assert!(
            !write_album_fields(&ws.repo, track_id, &path, &edits).unwrap(),
            "nothing to change, so nothing to write"
        );
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            before,
            "an untouched mtime is what keeps the watcher quiet"
        );
    }

    /// The oracle the rest of these tests lean on. The point-update path exists only
    /// as an optimisation: it must leave the library exactly where a full rescan of the
    /// same files would. Comparing against a real rescan checks every column at once,
    /// including the ones nobody thought to assert — the missing album cover was found
    /// by hand precisely because no test asked this question.
    #[test]
    fn an_album_edit_lands_exactly_where_a_full_rescan_would() {
        let ws = Workspace::new();
        let with_art = ws.add_file("01.flac", "tagged_with_cover.flac");
        let plain = ws.add_file("02.flac", "tagged_basic.flac");
        for (path, n) in [(&with_art, 1u32), (&plain, 2)] {
            tag_writer::write_metadata(
                path,
                &tag_writer::TrackTagEdits {
                    title: Some(format!("Track {n}")),
                    artists: vec!["Band".into()],
                    album: Some("Original".into()),
                    album_artists: vec!["Band".into()],
                    track_number: Some(n),
                    year: Some(1999),
                    genres: vec!["Rock".into()],
                    ..Default::default()
                },
            )
            .unwrap();
        }
        ws.scan();
        let album_id = ws.repo.albums().unwrap()[0].id;

        let tracks = ws.repo.tracks_for_album(album_id).unwrap();
        let edits = AlbumTagEdits {
            album: Some("Renamed".into()),
            album_artists: vec!["Band & Friends".into()],
            year: Some(Some(2000)),
            release_year: None,
            genres: vec!["Post-Rock".into()],
            cover: tag_writer::CoverEdit::Keep,
        };
        assert_eq!(apply_album_tags(&ws.repo, &tracks, &edits).unwrap(), 2);
        let after_edit = ws.snapshot();

        ws.scan();
        assert_eq!(
            after_edit,
            ws.snapshot(),
            "the point update is only an optimisation — it has to agree with the scanner"
        );
    }

    #[test]
    fn a_track_edit_lands_exactly_where_a_full_rescan_would() {
        let ws = Workspace::new();
        let edited = ws.add_file("01.flac", "tagged_with_cover.flac");
        let sibling = ws.add_file("02.flac", "tagged_with_cover.flac");
        for (path, n) in [(&edited, 1u32), (&sibling, 2)] {
            tag_writer::write_metadata(
                path,
                &tag_writer::TrackTagEdits {
                    title: Some(format!("Track {n}")),
                    artists: vec!["Band".into()],
                    album: Some("Shared".into()),
                    album_artists: vec!["Band".into()],
                    track_number: Some(n),
                    year: Some(1999),
                    genres: vec!["Rock".into()],
                    ..Default::default()
                },
            )
            .unwrap();
        }
        ws.scan();

        let track_id = ws.track_id(&edited);
        let edits = tag_writer::TrackTagEdits {
            title: Some("Retitled".into()),
            artists: vec!["Soloist".into(), "Guest".into()],
            album: Some("Shared".into()),
            album_artists: vec!["Band".into()],
            track_number: Some(9),
            disc_number: Some(2),
            year: Some(1999),
            genres: vec!["Ambient".into(), "Drone".into()],
            ..Default::default()
        };
        assert!(apply_track_tags(&ws.repo, track_id, &edited, &edits).is_ok());
        let after_edit = ws.snapshot();

        ws.scan();
        assert_eq!(after_edit, ws.snapshot());
    }

    /// A cue album is N rows over one audio file whose fields come from the `.cue`
    /// text. Writing tags into that file would rewrite the wrong thing for every one
    /// of them, so the write path refuses regardless of what the UI allowed.
    #[test]
    fn a_cue_track_is_never_written_to() {
        let ws = Workspace::new();
        let path = ws.add_file("one.flac", "tagged_basic.flac");
        let track_id = ws.add_cue_track(&path);
        let before = std::fs::read(&path).unwrap();

        let failure = apply_track_tags(&ws.repo, track_id, &path, &edits_titled("Nope"));
        assert!(matches!(failure, Err(TagEditFailure::Refused("cue track"))));
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    /// The file the user picked may not be writable — a read-only mount, a locked
    /// file. The write has to fail before anything else runs, or the DB would start
    /// describing tags the file never got.
    #[test]
    fn a_file_that_cannot_be_written_leaves_the_library_alone() {
        let ws = Workspace::new();
        let path = ws.add_file("one.flac", "tagged_basic.flac");
        ws.scan();
        let track_id = ws.track_id(&path);
        let before = ws.snapshot();

        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&path, perms).unwrap();

        let failure = apply_track_tags(&ws.repo, track_id, &path, &edits_titled("Nope"));
        assert!(
            matches!(failure, Err(TagEditFailure::Write(_))),
            "a read-only file is a write failure, not a re-index one"
        );
        assert_eq!(
            ws.snapshot(),
            before,
            "nothing was written, so nothing moved"
        );
    }

    /// Three tracks, and the art goes on the middle one. The album has to end up
    /// showing the *first* track's art both after the point update and after a rescan —
    /// that is what makes per-track cover editing safe to offer at all.
    #[test]
    fn a_cover_set_on_one_track_settles_the_same_way_a_rescan_would() {
        let ws = Workspace::new();
        let paths: Vec<PathBuf> = (1..=3)
            .map(|n| {
                let path = ws.add_file(&format!("0{n}.flac"), "tagged_with_cover.flac");
                let mut edits = edits_titled(&format!("Track {n}"));
                edits.track_number = Some(n);
                tag_writer::write_metadata(&path, &edits).unwrap();
                path
            })
            .collect();
        ws.scan();
        let shared = ws.repo.albums().unwrap()[0]
            .cover_art_id
            .expect("all three start on the fixture's art");

        let middle = ws.track_id(&paths[1]);
        let mut edits = edits_titled("Track 2");
        edits.track_number = Some(2);
        edits.cover = tag_writer::CoverEdit::Replace {
            bytes: cover_bytes(),
        };
        assert!(apply_track_tags(&ws.repo, middle, &paths[1], &edits).is_ok());

        let after_edit = ws.snapshot();
        assert_ne!(
            ws.repo.track(middle).unwrap().unwrap().cover_art_id,
            Some(shared),
            "the edited track has to move to the new art"
        );
        assert_eq!(
            ws.repo.albums().unwrap()[0].cover_art_id,
            Some(shared),
            "the album follows its lowest-numbered track, which was not edited"
        );

        ws.scan();
        assert_eq!(after_edit, ws.snapshot());
    }

    /// The whole point of putting the picture in the tag: the tag outranks whatever the
    /// heuristic found lying next to the file, so this is how a user overrides art that
    /// was picked from the wrong image in the folder.
    #[test]
    fn a_cover_set_in_the_tag_wins_over_the_image_beside_the_file() {
        let ws = Workspace::new();
        let path = ws.add_file("one.flac", "tagged_basic.flac");
        let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        std::fs::copy(
            PathBuf::from(manifest).join("../../fixtures/cover_front.png"),
            ws.folder.join("cover.png"),
        )
        .unwrap();
        tag_writer::write_metadata(&path, &edits_titled("One")).unwrap();
        ws.scan();

        let track_id = ws.track_id(&path);
        let from_folder = ws
            .repo
            .track(track_id)
            .unwrap()
            .unwrap()
            .cover_art_id
            .expect("the scan picks up cover.png");
        assert!(
            !ws.repo
                .get_cover_art_source(from_folder)
                .unwrap()
                .unwrap()
                .1,
            "precondition: the art came from the folder, not from a tag"
        );

        let mut edits = edits_titled("One");
        edits.cover = tag_writer::CoverEdit::Replace {
            bytes: cover_bytes(),
        };
        assert!(apply_track_tags(&ws.repo, track_id, &path, &edits).is_ok());

        let now = ws
            .repo
            .track(track_id)
            .unwrap()
            .unwrap()
            .cover_art_id
            .unwrap();
        assert_ne!(now, from_folder, "the tag has to displace the folder image");
        assert!(
            ws.repo.get_cover_art_source(now).unwrap().unwrap().1,
            "and the new art has to be recorded as embedded"
        );

        let after_edit = ws.snapshot();
        ws.scan();
        assert_eq!(
            after_edit,
            ws.snapshot(),
            "cover.png is still on disk, and must stay outranked"
        );
    }

    #[test]
    fn removing_a_cover_clears_it_from_the_track_and_the_album() {
        let ws = Workspace::new();
        let path = ws.add_file("one.flac", "tagged_with_cover.flac");
        tag_writer::write_metadata(&path, &edits_titled("One")).unwrap();
        ws.scan();
        let track_id = ws.track_id(&path);
        let cover = ws.repo.albums().unwrap()[0].cover_art_id.unwrap();

        let mut edits = edits_titled("One");
        edits.cover = tag_writer::CoverEdit::Remove;
        assert!(apply_track_tags(&ws.repo, track_id, &path, &edits).is_ok());

        assert_eq!(ws.repo.track(track_id).unwrap().unwrap().cover_art_id, None);
        assert_eq!(ws.repo.albums().unwrap()[0].cover_art_id, None);
        assert!(
            ws.repo.get_cover_art(cover).unwrap().is_none(),
            "nothing references the old art any more, so it must be collected"
        );
        assert_eq!(ws.snapshot(), {
            ws.scan();
            ws.snapshot()
        });
    }

    #[test]
    fn an_album_save_that_keeps_the_cover_rewrites_no_file() {
        let ws = Workspace::new();
        let path = ws.add_file("one.flac", "tagged_with_cover.flac");
        tag_writer::write_metadata(&path, &edits_titled("One")).unwrap();
        ws.scan();
        let album_id = ws.repo.albums().unwrap()[0].id;
        let embedded = music_indexer::metadata::extract_embedded_cover(&path).unwrap();
        let before = std::fs::metadata(&path).unwrap().modified().unwrap();

        let tracks = ws.repo.tracks_for_album(album_id).unwrap();
        let edits = AlbumTagEdits {
            album: Some("Seed Album".into()),
            album_artists: Vec::new(),
            year: Some(Some(2001)),
            release_year: None,
            genres: Vec::new(),
            cover: tag_writer::CoverEdit::Replace { bytes: embedded },
        };
        assert_eq!(
            apply_album_tags(&ws.repo, &tracks, &edits).unwrap(),
            0,
            "the art it already carries is not a change"
        );
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            before,
            "an untouched mtime is what keeps the watcher quiet"
        );
    }

    /// An album edit replaces each file's genre list wholesale rather than merging, so
    /// whatever the dialog was pre-filled with is what survives on disk. That makes the
    /// pre-fill a correctness problem, not a cosmetic one: it has to be the aggregate the
    /// album screens show (`album_genres`), because a genre carried by only some tracks
    /// would otherwise be erased by a dialog that never displayed it.
    #[test]
    fn an_album_edit_overwrites_the_genres_of_every_track() {
        let ws = Workspace::new();
        let plain = ws.add_file("01.flac", "tagged_basic.flac");
        let extra = ws.add_file("02.flac", "tagged_basic.flac");
        for (path, n, genres) in [
            (&plain, 1u32, vec!["Rock".to_string()]),
            (&extra, 2, vec!["Rock".to_string(), "Jazz".to_string()]),
        ] {
            let mut edits = edits_titled(&format!("Track {n}"));
            edits.track_number = Some(n);
            edits.genres = genres;
            tag_writer::write_metadata(path, &edits).unwrap();
        }
        ws.scan();
        let album_id = ws.repo.albums().unwrap()[0].id;
        assert_eq!(
            ws.repo.album_genres(album_id).unwrap(),
            ["Rock", "Jazz"],
            "the album screens show the union, and so must the dialog"
        );

        let tracks = ws.repo.tracks_for_album(album_id).unwrap();
        let edits = AlbumTagEdits {
            album: Some("Seed Album".into()),
            album_artists: Vec::new(),
            year: Some(Some(2001)),
            release_year: None,
            genres: ws.repo.album_genres(album_id).unwrap(),
            cover: tag_writer::CoverEdit::Keep,
        };
        apply_album_tags(&ws.repo, &tracks, &edits).unwrap();

        for path in [&plain, &extra] {
            assert_eq!(
                music_indexer::metadata::read_metadata(path).unwrap().genres,
                ["Rock", "Jazz"],
                "{}",
                path.display()
            );
        }
    }

    #[test]
    fn a_renamed_album_keeps_the_cover_its_tracks_carry() {
        let ws = Workspace::new();
        let path = ws.add_file("one.flac", "tagged_with_cover.flac");
        tag_writer::write_metadata(&path, &edits_titled("One")).unwrap();
        ws.scan();
        let album_id = ws.repo.albums().unwrap()[0].id;
        let cover = ws.repo.albums().unwrap()[0]
            .cover_art_id
            .expect("the fixture carries embedded art");

        let edits = AlbumTagEdits {
            album: Some("Brand New Name".into()),
            album_artists: Vec::new(),
            year: Some(Some(2001)),
            release_year: None,
            genres: Vec::new(),
            cover: tag_writer::CoverEdit::Keep,
        };
        let tracks = ws.repo.tracks_for_album(album_id).unwrap();
        assert_eq!(apply_album_tags(&ws.repo, &tracks, &edits).unwrap(), 1);

        let albums = ws.repo.albums().unwrap();
        assert_eq!(albums.len(), 1);
        assert_eq!(
            albums[0].cover_art_id,
            Some(cover),
            "a rename moves the track to a row that is born coverless, so the cover has \
             to be carried over from the track"
        );
    }

    #[test]
    fn a_current_library_is_re_baselined_so_the_watcher_rescan_stays_cheap() {
        let ws = Workspace::new();
        let path = ws.add_file("one.flac", "tagged_basic.flac");
        ws.scan();
        let track_id = ws.track_id(&path);
        ws.mark_in_sync();

        let state = ScanState::default();
        let baseline = ScanBaseline::capture(&ws.repo, &state, &ws.folders());
        tag_writer::write_metadata(&path, &edits_titled("Renamed")).unwrap();
        reindex_one(&ws.repo, track_id, &path).unwrap();
        baseline.rebaseline(&ws.repo, &state);

        assert_eq!(
            ws.repo.scan_fingerprint().unwrap().as_deref(),
            Some(ws.disk_fingerprint().as_str()),
            "the write moved mtime, so the stored fingerprint has to move with it"
        );
    }

    #[test]
    fn a_stale_library_is_left_stale_instead_of_being_marked_current() {
        let ws = Workspace::new();
        let path = ws.add_file("one.flac", "tagged_basic.flac");
        ws.scan();
        let track_id = ws.track_id(&path);
        ws.repo
            .set_scan_meta("someone-else-changed-the-disk", "")
            .unwrap();

        let state = ScanState::default();
        let baseline = ScanBaseline::capture(&ws.repo, &state, &ws.folders());
        tag_writer::write_metadata(&path, &edits_titled("Renamed")).unwrap();
        reindex_one(&ws.repo, track_id, &path).unwrap();
        baseline.rebaseline(&ws.repo, &state);

        assert_eq!(
            ws.repo.scan_fingerprint().unwrap().as_deref(),
            Some("someone-else-changed-the-disk"),
            "re-baselining a library that was already out of date would suppress the \
             full rescan it still needs"
        );
    }

    #[test]
    fn placeholder_credits_are_dropped_on_the_way_into_the_library() {
        let prepared = PreparedTrack {
            path: PathBuf::from("/m/01.flac"),
            title: Some("Song".into()),
            artist_names: vec![
                "  Real Artist  ".into(),
                "[no artist]".into(),
                "Unknown Artist".into(),
                "".into(),
            ],
            album_artist_names: vec!["none".into(), " Various Artists ".into()],
            album_title: Some("Record".into()),
            track_number: Some(1),
            disc_number: Some(1),
            year: Some(2020),
            release_id: None,
            release_year: None,
            genres: Vec::new(),
            duration_ms: Some(1000),
            cover_hash: None,
            start_offset_ms: None,
            bitrate: None,
            is_cue: true,
            lyrics: Vec::new(),
        };

        let scanned = to_scan_track(prepared);

        assert_eq!(scanned.artist_names, vec!["Real Artist".to_string()]);
        assert_eq!(
            scanned.album_artist_names,
            vec!["Various Artists".to_string()],
            "a real credit survives; only the placeholders go"
        );
    }

    #[test]
    fn the_remote_grouping_mirror_round_trips() {
        for grouping in [ArtistGrouping::TrackArtist, ArtistGrouping::AlbumArtist] {
            let cell = AtomicU8::new(grouping_to_u8(grouping));
            assert_eq!(load_grouping(&cell), grouping);
        }
    }

    #[test]
    fn a_track_tag_edit_moves_it_between_artists_without_a_rescan() {
        let ws = Workspace::new();
        let moved = ws.add_file("01.flac", "tagged_basic.flac");
        let sibling = ws.add_file("02.flac", "tagged_basic.flac");
        for (path, n) in [(&moved, 1u32), (&sibling, 2)] {
            tag_writer::write_metadata(
                path,
                &tag_writer::TrackTagEdits {
                    title: Some(format!("Track {n}")),
                    artists: vec!["Performer".into()],
                    album: Some("Split".into()),
                    album_artists: vec!["Headliner".into()],
                    track_number: Some(n),
                    year: Some(2020),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        ws.scan();
        let track_id = ws.track_id(&moved);

        let listed = |ws: &Workspace| {
            let mut names: Vec<(String, i64)> = ws
                .repo
                .artists(ArtistGrouping::AlbumArtist)
                .unwrap()
                .into_iter()
                .map(|a| (a.name, a.track_count))
                .collect();
            names.sort();
            names
        };
        assert_eq!(listed(&ws), vec![("Headliner".to_string(), 2)]);

        assert!(
            apply_track_tags(
                &ws.repo,
                track_id,
                &moved,
                &tag_writer::TrackTagEdits {
                    title: Some("Track 1".into()),
                    artists: vec!["Performer".into()],
                    album: Some("Split".into()),
                    album_artists: vec!["Someone Else".into()],
                    track_number: Some(1),
                    year: Some(2020),
                    ..Default::default()
                },
            )
            .is_ok()
        );

        assert_eq!(
            listed(&ws),
            vec![
                ("Headliner".to_string(), 1),
                ("Someone Else".to_string(), 1)
            ],
            "the point update re-derives the grouping, so the tab moves with no scan"
        );
        assert_eq!(
            ws.repo.track_album_artists(track_id).unwrap(),
            ["Someone Else"]
        );

        let after_edit = ws.snapshot();
        ws.scan();
        assert_eq!(after_edit, ws.snapshot());
    }

    #[test]
    fn a_track_number_edit_merges_two_releases_back_without_a_rescan() {
        let ws = Workspace::new();
        let first = ws.add_file("01.flac", "tagged_basic.flac");
        let second = ws.add_file("02.flac", "tagged_basic.flac");
        let edits = |n: u32, year: i32| tag_writer::TrackTagEdits {
            title: Some(format!("Track {year}")),
            artists: vec!["Performer".into()],
            album: Some("Twice".into()),
            track_number: Some(n),
            year: Some(year),
            ..Default::default()
        };
        tag_writer::write_metadata(&first, &edits(1, 2001)).unwrap();
        tag_writer::write_metadata(&second, &edits(1, 2002)).unwrap();
        ws.scan();
        assert_eq!(ws.repo.albums().unwrap().len(), 2);

        let track_id = ws.track_id(&second);
        assert!(apply_track_tags(&ws.repo, track_id, &second, &edits(2, 2002)).is_ok());
        let albums = ws.repo.albums().unwrap();
        assert_eq!(albums.len(), 1, "{albums:?}");
        assert_eq!(albums[0].year, Some(2002));

        let after_edit = ws.snapshot();
        ws.scan();
        assert_eq!(after_edit, ws.snapshot());
    }

    #[test]
    fn an_album_title_with_stray_spaces_joins_its_album() {
        let ws = Workspace::new();
        for (name, title) in [("a", "Seed Album"), ("b", " Seed Album ")] {
            ws.add_file(&format!("{name}.wav"), "sine_440_16_44_mono.wav");
            std::fs::write(
                ws.folder.join(format!("{name}.cue")),
                format!(
                    "PERFORMER \"Band\"\nTITLE \"{title}\"\nFILE \"{name}.wav\" WAVE\n  \
                     TRACK 01 AUDIO\n    TITLE \"{name}\"\n    INDEX 01 00:00:00\n"
                ),
            )
            .unwrap();
        }
        ws.scan();
        let titles: Vec<String> = ws
            .repo
            .albums()
            .unwrap()
            .into_iter()
            .map(|album| album.title)
            .collect();
        assert_eq!(titles, vec!["Seed Album".to_string()]);
    }

    #[test]
    fn a_disc_folder_numbers_the_discs_its_files_do_not() {
        let ws = Workspace::new();
        for disc in ["CD1", "CD2"] {
            std::fs::create_dir_all(ws.folder.join("Hits").join(disc)).unwrap();
        }
        let first = ws.add_file("Hits/CD1/01.flac", "tagged_basic.flac");
        let second = ws.add_file("Hits/CD2/01.flac", "tagged_basic.flac");
        let numbered = |year: i32, title: &str| tag_writer::TrackTagEdits {
            track_number: Some(1),
            year: Some(year),
            ..edits_titled(title)
        };
        tag_writer::write_metadata(&first, &numbered(1972, "Early")).unwrap();
        tag_writer::write_metadata(&second, &numbered(1989, "Late")).unwrap();
        ws.scan();

        let albums = ws.repo.albums().unwrap();
        assert_eq!(albums.len(), 1, "{albums:?}");
        let mut tracks = ws.repo.tracks_for_album(albums[0].id).unwrap();
        tracks.sort_by(|a, b| a.path.cmp(&b.path));
        assert_eq!(
            tracks.iter().map(|t| t.disc_number).collect::<Vec<_>>(),
            vec![1, 2]
        );

        let track_id = ws.track_id(&second);
        assert!(apply_track_tags(&ws.repo, track_id, &second, &numbered(1989, "Renamed")).is_ok());
        let after_edit = ws.snapshot();
        ws.scan();
        assert_eq!(after_edit, ws.snapshot());
    }

    #[test]
    fn the_album_editor_year_moves_the_release_date_the_album_shows() {
        let ws = Workspace::new();
        for n in [1, 2] {
            let path = ws.add_file(&format!("0{n}.flac"), "tagged_basic.flac");
            tag_writer::write_metadata(
                &path,
                &tag_writer::TrackTagEdits {
                    track_number: Some(n),
                    year: Some(1977),
                    release_year: Some(Some(1990)),
                    ..edits_titled(&format!("Song {n}"))
                },
            )
            .unwrap();
        }
        ws.scan();
        let albums = ws.repo.albums().unwrap();
        assert_eq!(albums.len(), 1, "{albums:?}");
        assert_eq!(albums[0].year, Some(1990));
        assert_eq!(
            ws.repo.album_release_years(albums[0].id).unwrap(),
            Some((1990, 1990))
        );

        let tracks = ws.repo.tracks_for_album(albums[0].id).unwrap();
        let edits = AlbumTagEdits {
            album: Some("Seed Album".into()),
            album_artists: Vec::new(),
            year: None,
            release_year: Some(Some(1991)),
            genres: Vec::new(),
            cover: tag_writer::CoverEdit::Keep,
        };
        assert_eq!(apply_album_tags(&ws.repo, &tracks, &edits).unwrap(), 2);

        let albums = ws.repo.albums().unwrap();
        assert_eq!(albums.len(), 1, "{albums:?}");
        assert_eq!(albums[0].year, Some(1991));
        let years: Vec<Option<i32>> = ws
            .repo
            .tracks_for_album(albums[0].id)
            .unwrap()
            .iter()
            .map(|t| t.year)
            .collect();
        assert_eq!(years, vec![Some(1977), Some(1977)]);

        let after_edit = ws.snapshot();
        ws.scan();
        assert_eq!(after_edit, ws.snapshot());
    }

    #[test]
    fn the_remote_reader_follows_the_configured_grouping() {
        use pawse_remote::LibraryReader;

        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let folder = std::env::temp_dir().join(format!(
            "pawse-remote-grouping-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&folder).unwrap();
        let repo = SqliteLibrary::open_at(folder.join("library.db")).unwrap();

        let headliner = repo.upsert_artist("Headliner").unwrap();
        let guest = repo.upsert_artist("Guest").unwrap();
        let album = repo.upsert_album("Record", Some(2020), None).unwrap();
        let track = repo
            .upsert_track(
                &NewTrack {
                    path: "/m/01.flac".into(),
                    title: Some("Song".into()),
                    album_title: Some("Record".into()),
                    artist_names: vec!["Guest".into()],
                    track_number: Some(1),
                    disc_number: Some(1),
                    ..Default::default()
                },
                Some(album),
                &[(guest, 0)],
            )
            .unwrap();
        repo.set_track_album_artists(track, &[(headliner, 0)])
            .unwrap();
        repo.resolve_album_artists().unwrap();

        let access = LibraryAccess {
            repo: Arc::new(repo),
            artists_grouping: Arc::new(AtomicU8::new(grouping_to_u8(ArtistGrouping::AlbumArtist))),
            lyrics_prefs: Arc::default(),
            fetch_gate: Arc::default(),
            media: None,
        };
        let names = |access: &LibraryAccess| {
            let mut names: Vec<String> = access
                .artists(pawse_remote::ArtistSort::Name, false)
                .into_iter()
                .map(|a| a.name)
                .collect();
            names.sort();
            names
        };

        assert_eq!(names(&access), vec!["Headliner".to_string()]);
        assert_eq!(
            access.artist_detail(headliner, false).unwrap().albums.len(),
            1
        );

        access.artists_grouping.store(
            grouping_to_u8(ArtistGrouping::TrackArtist),
            Ordering::Relaxed,
        );
        assert_eq!(
            names(&access),
            vec!["Guest".to_string()],
            "flipping the setting re-points the remote without rebuilding it"
        );
        assert!(
            access
                .artist_detail(headliner, false)
                .unwrap()
                .albums
                .is_empty()
        );

        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn the_remote_reader_picks_lyrics_like_the_panel() {
        use music_library::lyrics_source;
        use pawse_remote::LibraryReader;

        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let folder = std::env::temp_dir().join(format!(
            "pawse-remote-lyrics-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&folder).unwrap();
        let repo = SqliteLibrary::open_at(folder.join("library.db")).unwrap();
        let track = |path: &str| {
            repo.upsert_track(
                &NewTrack {
                    path: path.into(),
                    title: Some("Song".into()),
                    ..Default::default()
                },
                None,
                &[],
            )
            .unwrap()
        };
        let own = track("/m/own.flac");
        let bare = track("/m/bare.flac");
        let missing = track("/m/missing.flac");
        repo.upsert_lyrics(own, "[00:01.00]from file", lyrics_source::LRC, false)
            .unwrap();
        repo.upsert_lyrics(own, "[00:01.00]from web", lyrics_source::WEB, false)
            .unwrap();
        repo.upsert_lyrics(missing, "", lyrics_source::WEB, true)
            .unwrap();

        let repo: Arc<dyn LibraryRepository> = Arc::new(repo);
        let gate: Arc<FetchGate> = Arc::default();
        let access = LibraryAccess {
            repo: repo.clone(),
            artists_grouping: Arc::new(AtomicU8::new(grouping_to_u8(ArtistGrouping::AlbumArtist))),
            lyrics_prefs: Arc::default(),
            fetch_gate: gate.clone(),
            media: None,
        };
        let (event_tx, _event_rx) = flume::unbounded();
        let searches = LyricsAccess {
            repo,
            event_tx,
            fetch_gate: gate,
        };
        let prefs = |online: bool, prefer_web: bool| {
            access.lyrics_prefs.online.store(online, Ordering::Relaxed);
            access
                .lyrics_prefs
                .prefer_web
                .store(prefer_web, Ordering::Relaxed);
        };
        let read = |id: i64| {
            let found = access.lyrics(id);
            (found.text, found.searchable)
        };

        prefs(true, false);
        assert_eq!(read(own), (Some("[00:01.00]from file".into()), false));
        assert_eq!(read(bare), (None, true));
        assert_eq!(read(missing), (None, false));

        prefs(true, true);
        assert_eq!(read(own), (Some("[00:01.00]from web".into()), false));

        prefs(false, false);
        assert_eq!(read(own), (Some("[00:01.00]from file".into()), false));
        assert_eq!(read(bare), (None, false));
        assert_eq!(read(missing), (None, false));

        let search = searches.begin_search(bare);
        assert!(access.lyrics(bare).searching);
        assert!(!access.lyrics(own).searching);
        drop(search);
        assert!(!access.lyrics(bare).searching);

        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn the_remote_reader_sorts_albums_like_the_albums_tab() {
        use pawse_remote::{AlbumSort, LibraryReader};

        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let folder = std::env::temp_dir().join(format!(
            "pawse-remote-albums-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&folder).unwrap();
        let repo = SqliteLibrary::open_at(folder.join("library.db")).unwrap();

        let older = repo.upsert_album("The Zebra", Some(1999), None).unwrap();
        let newer = repo.upsert_album("Apple", Some(2010), None).unwrap();
        for (album, album_title, title, path) in [
            (older, "The Zebra", "Stripes", "/m/z.flac"),
            (newer, "Apple", "Core", "/m/a.flac"),
        ] {
            repo.upsert_track(
                &NewTrack {
                    path: path.into(),
                    title: Some(title.into()),
                    album_title: Some(album_title.into()),
                    track_number: Some(1),
                    disc_number: Some(1),
                    ..Default::default()
                },
                Some(album),
                &[],
            )
            .unwrap();
        }

        let access = LibraryAccess {
            repo: Arc::new(repo),
            artists_grouping: Arc::new(AtomicU8::new(grouping_to_u8(ArtistGrouping::AlbumArtist))),
            lyrics_prefs: Arc::default(),
            fetch_gate: Arc::default(),
            media: None,
        };
        let titles = |sort: AlbumSort, desc: bool| -> Vec<String> {
            access
                .albums(sort, desc)
                .into_iter()
                .map(|a| a.title)
                .collect()
        };

        assert_eq!(titles(AlbumSort::Title, false), ["Apple", "The Zebra"]);
        assert_eq!(titles(AlbumSort::Title, true), ["The Zebra", "Apple"]);
        assert_eq!(titles(AlbumSort::Year, false), ["The Zebra", "Apple"]);
        assert_eq!(titles(AlbumSort::Year, true), ["Apple", "The Zebra"]);

        let detail = access.album_detail(older).unwrap();
        assert_eq!(detail.title, "The Zebra");
        assert_eq!(detail.year, Some(1999));
        let tracks: Vec<&str> = detail.tracks.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(tracks, ["Stripes"]);
        assert!(access.album_detail(older.max(newer) + 1).is_none());

        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_playlist_import_is_refused_until_the_server_is_synced_and_while_it_syncs() {
        let ws = Workspace::new();
        let url = "http://127.0.0.1:9";
        let server = crate::servers::RemoteServer {
            uri: format!("me@{url}"),
            name: url.to_string(),
            config: crate::servers::RemoteConfig::Subsonic(subsonic::Config {
                url: url.to_string(),
                username: "me".into(),
                password: "pw".into(),
            }),
        };
        let state = RemoteSyncState::default();
        let import = || {
            import_playlists_unless_syncing(
                &ws.repo,
                &state,
                &server,
                crate::servers::PlaylistScope::All,
            )
        };

        assert_eq!(import(), Err(crate::servers::RemoteError::NotSynced));

        crate::remote_sync::reconcile(&ws.repo, std::slice::from_ref(&server));
        state.active.lock().unwrap().insert(server.key());
        assert_eq!(import(), Err(crate::servers::RemoteError::Syncing));
        assert!(ws.repo.playlists().unwrap().is_empty());
    }

    #[test]
    fn forgetting_fetched_lyrics_voids_the_fetches_already_running() {
        let ws = Workspace::new();
        let repo: Arc<dyn LibraryRepository> =
            Arc::new(SqliteLibrary::open_at(ws.folder.join("lyrics.db")).unwrap());
        let track = |path: &str| {
            repo.upsert_track(
                &NewTrack {
                    path: path.into(),
                    title: Some(path.into()),
                    ..Default::default()
                },
                None,
                &[],
            )
            .unwrap()
        };
        let (a, b) = (track("/m/a.flac"), track("/m/b.flac"));
        let (event_tx, _event_rx) = flume::unbounded();
        let access = LyricsAccess {
            repo: repo.clone(),
            event_tx,
            fetch_gate: Arc::default(),
        };
        let fetched = |id: i64| {
            repo.lyrics_variants(id)
                .unwrap()
                .into_iter()
                .filter(|v| v.source == music_library::lyrics_source::WEB)
                .count()
        };

        let before = access.fetch_epoch();
        assert!(access.save_fetched(a, "la la", before));
        assert!(access.mark_not_found(b, before));
        access.void_fetches();
        access.delete_fetched();
        assert_eq!((fetched(a), fetched(b)), (0, 0));

        assert!(!access.save_fetched(a, "la la", before));
        assert!(!access.mark_not_found(b, before));
        assert_eq!((fetched(a), fetched(b)), (0, 0));

        assert!(access.save_fetched(a, "la la", access.fetch_epoch()));
        assert_eq!(fetched(a), 1);
        assert!(access.mark_not_found(a, access.fetch_epoch()));
        assert!(
            repo.lyrics_variants(a)
                .unwrap()
                .iter()
                .any(|v| v.source == music_library::lyrics_source::WEB && v.text == "la la"),
            "a search that found nothing never replaces one that found"
        );
    }
}
