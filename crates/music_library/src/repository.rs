use std::collections::{HashMap, HashSet};

use crate::error::Result;
use crate::models::{
    AlbumSearchEntry, AlbumSummary, ArtistGrouping, ArtistInfoRow, ArtistSummary, ArtistTitles,
    CoverArt, DeliveryOutcome, FilePlaylist, FilePlaylistChanges, GenreSort, GenreSummary,
    LocalFolder, NewLove, NewPlay, NewTrack, PendingLove, PendingPlay, PlayStats, PlayTally,
    PlaylistSummary, RecentPlay, RemoteCover, RemoteSong, RemoteSongCover, RemoteSource,
    RemoteSyncReport, ScanTrack, ServerGain, SoundGenres, SourceSummary, StoredLoudness,
    StoredLyrics, Track, TrackAnalysis, TrackListing,
};

/// A batched, single-transaction sink for a full rescan. Implementations own a
/// dedicated DB connection (separate from the repository's read connection) so
/// the UI can keep reading while a scan writes. Covers and tracks arrive in any
/// order; a track whose cover hash has not been seen yet is buffered until the
/// matching [`add_cover`](ScanWrite::add_cover) (or inserted cover-less at
/// [`finish`](ScanWrite::finish)).
pub trait ScanWrite: Send {
    fn clear(&mut self) -> Result<()>;
    fn flush(&mut self) -> Result<()>;
    /// Register a freshly generated cover thumbnail by content hash.
    fn add_cover(
        &mut self,
        hash: &str,
        small: Vec<u8>,
        large: Vec<u8>,
        source_path: &str,
        embedded: bool,
    ) -> Result<()>;
    /// Insert one scanned track, resolving artists/album/cover from caches.
    fn add_track(&mut self, track: ScanTrack) -> Result<()>;
    /// Flush any buffered tracks and commit.
    fn finish(self: Box<Self>) -> Result<()>;
}

pub trait LibraryRepository: Send + Sync {
    fn upsert_artist(&self, name: &str) -> Result<i64>;
    fn upsert_album(
        &self,
        title: &str,
        year: Option<i32>,
        cover_art_id: Option<i64>,
    ) -> Result<i64>;
    fn set_album_artists(&self, album_id: i64, artist_ids: &[(i64, i32)]) -> Result<()>;
    fn set_track_album_artists(&self, track_id: i64, artist_ids: &[(i64, i32)]) -> Result<()>;
    fn track_album_artists(&self, track_id: i64) -> Result<Vec<String>>;
    fn upsert_track(
        &self,
        track: &NewTrack,
        album_id: Option<i64>,
        artist_ids: &[(i64, i32)],
    ) -> Result<i64>;
    fn albums(&self) -> Result<Vec<AlbumSummary>>;
    fn album_search_entries(&self) -> Result<Vec<AlbumSearchEntry>>;
    fn tracks_for_album(&self, album_id: i64) -> Result<Vec<Track>>;
    fn album_track_counts(&self) -> Result<HashMap<i64, i64>>;
    fn track_artists(&self, track_id: i64) -> Result<Vec<String>>;
    fn track_artists_with_ids(&self, track_id: i64) -> Result<Vec<(i64, String)>>;
    fn track_artists_map(&self, track_ids: &[i64]) -> Result<HashMap<i64, Vec<String>>>;
    fn album_title(&self, album_id: i64) -> Result<Option<String>>;
    fn album_release_years(&self, album_id: i64) -> Result<Option<(i32, i32)>>;
    fn track_albums_map(&self, track_ids: &[i64]) -> Result<HashMap<i64, String>>;
    fn album_genres(&self, album_id: i64) -> Result<Vec<String>>;
    /// The album's credited artists in `album_artists.position` order. Mirrors
    /// [`album_genres`](LibraryRepository::album_genres); needed where an album's
    /// artists must be shown without walking every album summary.
    fn album_artists(&self, album_id: i64) -> Result<Vec<String>>;
    fn known_album_artists_map(&self, album_ids: &[i64]) -> Result<HashMap<i64, Vec<String>>>;
    fn artists_without_info(&self) -> Result<Vec<(i64, String)>>;
    fn artists_pending_photo(&self) -> Result<Vec<(i64, String, ArtistInfoRow)>>;
    fn artist_titles(&self, artist_id: i64) -> Result<ArtistTitles>;
    fn artist_info(&self, name: &str) -> Result<Option<ArtistInfoRow>>;
    fn save_artist_info(&self, name: &str, row: &ArtistInfoRow) -> Result<()>;
    fn album_genres_map(&self) -> Result<HashMap<i64, Vec<String>>>;
    fn clear(&self) -> Result<()>;
    fn has_tracks(&self) -> Result<bool>;
    fn delete_orphaned_albums_and_artists(&self) -> Result<()>;
    /// Store a cover (deduplicated by content hash) along with where it came from, so
    /// the "open the original" paths can reach the full-size image later. Mirrors what
    /// [`ScanWrite::add_cover`] records, except the thumbnails are generated here —
    /// the point-update path has no pipeline to make them.
    fn save_cover_art(&self, data: &[u8], source_path: &str, embedded: bool) -> Result<i64>;
    /// Set or clear one track's cover. Needed because [`LibraryRepository::upsert_track`]
    /// `COALESCE`s the column, so passing `None` there keeps the old value instead of
    /// clearing it.
    fn set_track_cover(&self, track_id: i64, cover_art_id: Option<i64>) -> Result<()>;
    fn get_cover_art(&self, id: i64) -> Result<Option<CoverArt>>;
    fn get_cover_art_small(&self, id: i64) -> Result<Option<Vec<u8>>>;
    fn get_cover_art_large(&self, id: i64) -> Result<Option<Vec<u8>>>;
    fn get_cover_art_source(&self, id: i64) -> Result<Option<(String, bool)>>;
    fn get_track_path_for_cover(&self, id: i64) -> Result<Option<String>>;
    fn regroup_albums(&self) -> Result<()>;
    /// Point every album at the cover of its lowest-numbered track that carries one,
    /// and at nothing when none does. The order is fully specified, so a scan and a
    /// point update land on the same row no matter which track either happened to
    /// process first — without that, an album whose tracks hold different art would
    /// change its cover between rescans.
    fn resolve_album_covers(&self) -> Result<()>;
    fn resolve_album_years(&self) -> Result<()>;
    fn resolve_album_artists(&self) -> Result<()>;
    fn album_artist_known(&self, album_id: i64) -> Result<bool>;
    fn artists(&self, grouping: ArtistGrouping) -> Result<Vec<ArtistSummary>>;
    fn artist_summary(&self, id: i64, grouping: ArtistGrouping) -> Result<Option<ArtistSummary>>;
    fn listed_artist_for_credit(
        &self,
        track_id: i64,
        credited_artist_id: i64,
        grouping: ArtistGrouping,
    ) -> Result<Option<i64>>;
    fn artist_name(&self, id: i64) -> Result<Option<String>>;
    fn artist_search_haystacks(&self, grouping: ArtistGrouping) -> Result<HashMap<i64, String>>;
    fn artist_album_covers(&self, grouping: ArtistGrouping) -> Result<HashMap<i64, Vec<i64>>>;
    fn tracks_by_artist(&self, artist_id: i64, grouping: ArtistGrouping) -> Result<Vec<Track>>;
    fn genres(&self, sound: Option<&SoundGenres>) -> Result<Vec<GenreSummary>>;
    fn genre_album_covers(&self, sound: Option<&SoundGenres>) -> Result<HashMap<String, Vec<i64>>>;
    fn tracks_by_genre(
        &self,
        key: &str,
        sort: GenreSort,
        desc: bool,
        sound: Option<&SoundGenres>,
    ) -> Result<Vec<Track>>;
    fn album_sound_genres(
        &self,
        version: &str,
        min_score: f32,
        per_album: usize,
        album_id: Option<i64>,
    ) -> Result<HashMap<i64, Vec<u16>>>;
    fn track(&self, id: i64) -> Result<Option<Track>>;
    fn liked_tracks(&self) -> Result<Vec<Track>>;
    fn all_tracks(&self) -> Result<Vec<Track>>;
    fn track_count(&self) -> Result<i64>;
    fn set_liked(&self, track_id: i64, liked: bool) -> Result<()>;
    fn like_many(&self, track_ids: &[i64]) -> Result<()>;

    /// Replace a track's genre links with `genres`, in order. Names resolve
    /// case-insensitively through `genres.key`, exactly as a scan does, so an
    /// edit and a rescan converge on the same rows. Genres left without any
    /// track are dropped in the same transaction.
    fn set_track_genres(&self, track_id: i64, genres: &[String]) -> Result<()>;
    /// The track's genres in `track_genres.position` order — the read side of
    /// [`set_track_genres`](LibraryRepository::set_track_genres).
    fn track_genres(&self, track_id: i64) -> Result<Vec<String>>;

    fn create_playlist(&self, name: &str) -> Result<i64>;
    fn delete_playlist(&self, playlist_id: i64) -> Result<()>;
    fn rename_playlist(&self, playlist_id: i64, name: &str) -> Result<()>;
    fn playlists(&self) -> Result<Vec<PlaylistSummary>>;
    fn add_track_to_playlist(&self, playlist_id: i64, track_id: i64) -> Result<()>;
    fn add_tracks_to_playlist(&self, playlist_id: i64, track_ids: &[i64]) -> Result<usize>;
    fn remove_track_from_playlist(&self, playlist_id: i64, track_id: i64) -> Result<()>;
    fn move_track_in_playlist(&self, playlist_id: i64, from: usize, to: usize) -> Result<()>;
    fn move_liked_track(&self, from: usize, to: usize) -> Result<()>;
    fn tracks_for_playlist(&self, playlist_id: i64) -> Result<Vec<Track>>;
    fn playlists_containing_track(&self, track_id: i64) -> Result<Vec<i64>>;
    fn local_items_by_path(&self, paths: &[String]) -> Result<HashMap<String, Vec<i64>>>;
    fn local_paths(&self) -> Result<Vec<String>>;
    fn file_playlist_stamps(&self) -> Result<HashMap<String, (i64, i64)>>;
    fn apply_file_playlists(
        &self,
        upsert: &[FilePlaylist],
        remove: &[String],
    ) -> Result<FilePlaylistChanges>;
    fn clear_file_playlists(&self) -> Result<bool>;

    fn lyrics_variants(&self, track_id: i64) -> Result<Vec<StoredLyrics>>;
    fn upsert_lyrics(&self, track_id: i64, text: &str, source: &str, not_found: bool)
    -> Result<()>;
    fn delete_lyrics_source(&self, source: &str) -> Result<usize>;

    fn tracks_by_keys(&self, keys: &[(String, i32)]) -> Result<Vec<Track>>;

    /// All `(hash, id)` pairs in `cover_art`. Lets the scan pipeline skip
    /// thumbnail generation for covers that already exist (they survive
    /// `clear()`), which is why the 2nd scan is much faster than the 1st.
    fn cover_art_hashes(&self) -> Result<Vec<(String, i64)>>;

    fn reconcile_local_sources(&self, folders: &[LocalFolder]) -> Result<()>;
    fn has_media_under(&self, root: &str) -> Result<bool>;
    fn has_unplaced_media(&self) -> Result<bool>;
    fn sources(&self) -> Result<Vec<SourceSummary>>;
    fn source_enabled(&self, source_id: i64) -> Result<bool>;
    fn reconcile_remote_sources(&self, kind: &str, sources: &[RemoteSource]) -> Result<bool>;
    fn set_source_available(&self, source_id: i64, available: bool) -> Result<bool>;
    fn remote_cover_hashes(&self, source_id: i64) -> Result<HashMap<String, String>>;
    fn remote_song_cover_hashes(&self, source_id: i64) -> Result<HashMap<String, String>>;
    fn apply_remote_listing(
        &self,
        source_id: i64,
        songs: &[RemoteSong],
    ) -> Result<RemoteSyncReport>;
    fn apply_remote_covers(
        &self,
        source_id: i64,
        covers: &[RemoteCover],
        songs: &[RemoteSongCover],
    ) -> Result<bool>;
    fn try_apply_remote_covers(
        &self,
        source_id: i64,
        covers: &[RemoteCover],
        songs: &[RemoteSongCover],
    ) -> Result<bool>;
    fn has_unshown_remote_covers(&self, source_id: i64) -> Result<bool>;
    fn items_for_remote_keys(&self, source_id: i64, keys: &[String]) -> Result<Vec<i64>>;
    fn items_by_remote_key(&self, source_id: i64, keys: &[String]) -> Result<HashMap<String, i64>>;
    fn remote_key_for_item(&self, source_id: i64, item_id: i64) -> Result<Option<String>>;
    fn remote_file_sizes(&self, source_id: i64, keys: &[String]) -> Result<HashMap<String, i64>>;
    fn playback_locators(&self, item_id: i64) -> Result<Vec<(String, i64)>>;
    fn items_in_enabled_sources(&self, item_ids: &[i64]) -> Result<HashSet<i64>>;
    fn invalidate_scan_fingerprint(&self) -> Result<()>;
    fn refresh_item_snapshots(&self) -> Result<()>;

    /// Open a batched scan-write session on a dedicated connection.
    fn open_scan_session(&self) -> Result<Box<dyn ScanWrite>>;

    /// Fingerprint of the filesystem state captured at the last successful
    /// scan, or `None` if never scanned. See [`set_scan_meta`](LibraryRepository::set_scan_meta).
    fn scan_fingerprint(&self) -> Result<Option<String>>;
    /// Serialized folder set from the last successful scan.
    fn scan_folders(&self) -> Result<Option<String>>;
    /// Persist the fingerprint + folder set after a successful scan.
    fn set_scan_meta(&self, fingerprint: &str, folders: &str) -> Result<()>;

    fn maintain_storage(&self) -> Result<()>;

    fn record_play(&self, play: &NewPlay, targets: &[&str]) -> Result<i64>;
    fn record_love(&self, love: &NewLove, targets: &[&str]) -> Result<i64>;
    fn pending_plays(&self, target: &str, max: usize) -> Result<Vec<PendingPlay>>;
    fn pending_loves(&self, target: &str, max: usize) -> Result<Vec<PendingLove>>;
    fn settle_plays(&self, ids: &[i64], target: &str, outcome: &DeliveryOutcome) -> Result<()>;
    fn settle_loves(&self, ids: &[i64], target: &str, outcome: &DeliveryOutcome) -> Result<()>;
    fn pending_scrobble_count(&self, targets: &[&str]) -> Result<usize>;
    fn trim_pending_deliveries(&self, cap: usize) -> Result<usize>;

    fn play_tallies(&self, since: Option<u64>) -> Result<Vec<PlayTally>>;
    fn recent_plays(&self, limit: usize) -> Result<Vec<RecentPlay>>;
    fn track_listings(&self) -> Result<Vec<TrackListing>>;
    fn play_stats(&self, track_ids: &[i64]) -> Result<HashMap<i64, PlayStats>>;
    fn same_artist_track_ids(&self, track_ids: &[i64]) -> Result<Vec<i64>>;

    fn embedding_candidates(&self, version: &str) -> Result<Vec<Track>>;
    fn save_embeddings(&self, version: &str, rows: &[TrackAnalysis]) -> Result<usize>;
    fn embedding(&self, item_id: i64, version: &str) -> Result<Option<Vec<f32>>>;
    fn embedding_coverage(&self, version: &str) -> Result<(usize, usize)>;
    fn scan_embeddings(
        &self,
        version: &str,
        chunk: usize,
        f: &mut dyn FnMut(&[i64], &[f32]),
    ) -> Result<()>;
    fn prune_embeddings(&self, keep_version: &str) -> Result<usize>;

    fn loudness_values(&self, version: u32) -> Result<Vec<StoredLoudness>>;
    fn save_loudness(&self, version: u32, row: &StoredLoudness) -> Result<bool>;
    fn prune_loudness(&self, keep_version: u32) -> Result<usize>;
    fn server_gains(&self) -> Result<Vec<ServerGain>>;
}
