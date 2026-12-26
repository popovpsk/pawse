use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use music_library::{
    LibraryRepository, RemoteCover, RemoteSong, RemoteSongCover, RemoteSource, RemoteSyncReport,
    SourceSummary, Track,
};

use crate::servers::{
    PlaylistScope, RemoteConfig, RemoteError, RemotePlaylist, RemoteServer, ServerClient,
    ServerKind, source_key,
};

pub struct Reconciled {
    pub configs: Option<HashMap<i64, RemoteConfig>>,
    pub changed: bool,
    pub failed: bool,
}

pub fn reconcile(repo: &dyn LibraryRepository, servers: &[RemoteServer]) -> Reconciled {
    let mut changed = false;
    let mut failed = false;
    for kind in ServerKind::ALL {
        let sources: Vec<RemoteSource> = servers
            .iter()
            .filter(|server| server.kind() == kind)
            .map(|server| RemoteSource {
                uri: server.uri.clone(),
                name: server.name.clone(),
            })
            .collect();
        match repo.reconcile_remote_sources(kind.as_str(), &sources) {
            Ok(kind_changed) => changed |= kind_changed,
            Err(e) => {
                log::error!("Failed to reconcile {} sources: {e}", kind.title());
                failed = true;
            }
        }
    }
    let configs = match enabled_source_ids(repo) {
        Ok(ids) => Some(
            servers
                .iter()
                .filter_map(|server| {
                    ids.get(&server.key())
                        .map(|id| (*id, server.config.clone()))
                })
                .collect(),
        ),
        Err(e) => {
            log::error!("Failed to read sources after reconcile: {e}");
            failed = true;
            None
        }
    };
    Reconciled {
        configs,
        changed,
        failed,
    }
}

fn enabled_source_ids(repo: &dyn LibraryRepository) -> music_library::Result<HashMap<String, i64>> {
    Ok(repo
        .sources()?
        .into_iter()
        .filter(|source| source.enabled)
        .filter_map(|source| {
            let kind = ServerKind::parse(&source.kind)?;
            Some((source_key(kind, &source.uri), source.id))
        })
        .collect())
}

pub fn source_ids(repo: &dyn LibraryRepository) -> HashMap<String, i64> {
    enabled_source_ids(repo).unwrap_or_default()
}

pub fn orphaned_tracks(
    repo: &dyn LibraryRepository,
    reconciled: &Reconciled,
    folders: &[PathBuf],
    tracks: &[Rc<Track>],
) -> HashSet<i64> {
    let Some(configs) = (!reconciled.failed)
        .then_some(reconciled.configs.as_ref())
        .flatten()
    else {
        return HashSet::new();
    };
    let removed: Vec<i64> = tracks
        .iter()
        .filter(|track| {
            track
                .remote()
                .is_some_and(|remote| !configs.contains_key(&remote.source_id))
        })
        .map(|track| track.id)
        .collect();
    let listed =
        |source: &SourceSummary| source.track_count > 0 || !configs.contains_key(&source.id);
    if removed.is_empty()
        || !crate::library_service::folders_scanned(repo, folders)
        || !repo
            .sources()
            .is_ok_and(|sources| sources.iter().all(listed))
    {
        return HashSet::new();
    }
    match repo.items_in_enabled_sources(&removed) {
        Ok(elsewhere) => removed
            .into_iter()
            .filter(|id| !elsewhere.contains(id))
            .collect(),
        Err(e) => {
            log::warn!("Looking for tracks of removed servers failed: {e}");
            HashSet::new()
        }
    }
}

fn is_enabled(repo: &dyn LibraryRepository, source_id: i64) -> bool {
    repo.source_enabled(source_id).unwrap_or(true)
}

fn has_unshown_covers(repo: &dyn LibraryRepository, source_id: i64) -> bool {
    repo.has_unshown_remote_covers(source_id)
        .unwrap_or_else(|e| {
            log::warn!("Server source {source_id}: looking for unshown covers failed: {e}");
            false
        })
}

pub fn offline_servers(
    summaries: &[music_library::SourceSummary],
    servers: Vec<RemoteServer>,
) -> Vec<RemoteServer> {
    servers
        .into_iter()
        .filter(|server| {
            summaries.iter().any(|s| {
                s.kind == server.kind().as_str() && s.enabled && !s.available && s.uri == server.uri
            })
        })
        .collect()
}

const APPLY_ATTEMPTS: usize = 4;
const COVER_APPLY_ATTEMPTS: usize = 20;
const APPLY_RETRY: Duration = Duration::from_secs(2);
const COVER_FETCHERS: usize = 4;
const COVER_BATCH: usize = 2_000;
const COVER_STORE_EVERY: Duration = Duration::from_secs(10);
const COVER_REMOVAL_CHECK_EVERY: Duration = Duration::from_secs(1);
const COVER_PROGRESS_EVERY: Duration = Duration::from_secs(1);
const COVER_UNREACHABLE_LIMIT: usize = 8;

struct CoverPace {
    batch: usize,
    store_every: Duration,
    check_every: Duration,
}

impl Default for CoverPace {
    fn default() -> Self {
        Self {
            batch: COVER_BATCH,
            store_every: COVER_STORE_EVERY,
            check_every: COVER_REMOVAL_CHECK_EVERY,
        }
    }
}

enum Failure {
    Source(RemoteError),
    Local(RemoteError),
}

fn stored<T>(
    source_id: i64,
    what: &str,
    attempts: usize,
    write: impl Fn() -> music_library::Result<T>,
) -> Result<T, Failure> {
    let mut last = String::new();
    for attempt in 0..attempts {
        if attempt > 0 {
            std::thread::sleep(APPLY_RETRY);
        }
        match write() {
            Ok(written) => return Ok(written),
            Err(music_library::LibraryError::InvalidData(message)) => {
                return Err(Failure::Source(RemoteError::Other(message)));
            }
            Err(error) => {
                log::warn!("Server source {source_id}: storing {what} failed: {error}");
                last = error.to_string();
            }
        }
    }
    Err(Failure::Local(RemoteError::Other(last)))
}

struct WantedCover {
    key: String,
    songs: Vec<(String, Option<i64>)>,
}

pub struct CoverWork {
    client: Arc<dyn ServerClient>,
    kind: ServerKind,
    source_id: i64,
    wanted: Vec<WantedCover>,
}

pub struct SyncOutcome {
    pub result: Result<RemoteSyncReport, RemoteError>,
    pub changed: bool,
    pub moved: Option<RemoteConfig>,
    pub covers: Option<CoverWork>,
}

fn wanted_covers(songs: &[RemoteSong], known: &HashMap<String, String>) -> Vec<WantedCover> {
    let mut wanted: Vec<WantedCover> = Vec::new();
    let mut places: HashMap<&str, usize> = HashMap::new();
    for song in songs {
        let Some(key) = song.cover_key.as_deref() else {
            continue;
        };
        if known.contains_key(key) {
            continue;
        }
        let place = *places.entry(key).or_insert_with(|| {
            wanted.push(WantedCover {
                key: key.to_string(),
                songs: Vec::new(),
            });
            wanted.len() - 1
        });
        wanted[place]
            .songs
            .push((song.key.clone(), song.start_offset_ms));
    }
    wanted
}

fn set_known_covers(
    songs: &mut [RemoteSong],
    known: &HashMap<String, String>,
    shown: &HashMap<String, String>,
) {
    for song in songs {
        song.cover_hash = match &song.cover_key {
            None => None,
            Some(key) => match known.get(key) {
                Some(hash) => Some(hash.clone()),
                None => {
                    song.cover_key = None;
                    shown.get(&song.key).cloned()
                }
            },
        };
    }
}

pub fn sync_server(
    repo: &dyn LibraryRepository,
    source_id: i64,
    config: &RemoteConfig,
) -> SyncOutcome {
    let client = config.client();
    let listed = client
        .ping()
        .and_then(|()| client.songs())
        .map_err(Failure::Source)
        .and_then(|mut songs| {
            let known = repo
                .remote_cover_hashes(source_id)
                .map_err(|e| Failure::Local(e.into()))?;
            let wanted = wanted_covers(&songs, &known);
            let shown = if wanted.is_empty() {
                HashMap::new()
            } else {
                repo.remote_song_cover_hashes(source_id)
                    .map_err(|e| Failure::Local(e.into()))?
            };
            set_known_covers(&mut songs, &known, &shown);
            stored(source_id, "the listing", APPLY_ATTEMPTS, || {
                repo.apply_remote_listing(source_id, &songs)
            })
            .map(|report| (report, wanted))
        });
    let moved = client.moved();
    match listed {
        Ok((report, wanted)) => SyncOutcome {
            changed: report.changed() || has_unshown_covers(repo, source_id),
            result: Ok(report),
            moved,
            covers: (!wanted.is_empty()).then(|| CoverWork {
                kind: config.kind(),
                client,
                source_id,
                wanted,
            }),
        },
        Err(Failure::Local(error)) => SyncOutcome {
            result: Err(error),
            changed: false,
            moved,
            covers: None,
        },
        Err(Failure::Source(error)) => {
            let changed = is_enabled(repo, source_id)
                && repo
                    .set_source_available(source_id, false)
                    .unwrap_or_else(|db| {
                        log::error!("Failed to mark source {source_id} unavailable: {db}");
                        false
                    });
            SyncOutcome {
                result: Err(error),
                changed,
                moved,
                covers: None,
            }
        }
    }
}

pub fn import_stars(
    repo: &dyn LibraryRepository,
    source_id: i64,
    config: &RemoteConfig,
) -> Result<(Vec<i64>, usize), RemoteError> {
    let keys = config.client().favorite_keys()?;
    let items = repo.items_for_remote_keys(source_id, &keys)?;
    Ok((items, keys.len()))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlaylistImport {
    pub playlists: usize,
    pub added: usize,
    pub found: usize,
    pub total: usize,
}

pub fn import_playlists(
    repo: &dyn LibraryRepository,
    source_id: i64,
    config: &RemoteConfig,
    scope: PlaylistScope,
) -> Result<(PlaylistImport, Vec<i64>), RemoteError> {
    let remote: Vec<RemotePlaylist> = config
        .client()
        .playlists(scope)?
        .into_iter()
        .filter(|playlist| !playlist.name.trim().is_empty())
        .collect();
    let keys: Vec<String> = remote
        .iter()
        .flat_map(|playlist| playlist.keys.iter().cloned())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let items = repo.items_by_remote_key(source_id, &keys)?;
    let found = remote
        .into_iter()
        .map(|playlist| {
            let mut seen = HashSet::new();
            let unique: Vec<&str> = playlist
                .keys
                .iter()
                .map(String::as_str)
                .filter(|key| seen.insert(*key))
                .collect();
            let found: Vec<i64> = unique
                .iter()
                .filter_map(|key| items.get(*key).copied())
                .collect();
            FoundPlaylist {
                name: playlist.name,
                found: found.len(),
                total: unique.len(),
                items: found,
            }
        })
        .collect();
    Ok(copy_into_playlists(repo, found)?)
}

pub struct FoundPlaylist {
    pub name: String,
    pub items: Vec<i64>,
    pub found: usize,
    pub total: usize,
}

pub fn copy_into_playlists(
    repo: &dyn LibraryRepository,
    found: Vec<FoundPlaylist>,
) -> music_library::Result<(PlaylistImport, Vec<i64>)> {
    let mut local: HashMap<String, i64> = HashMap::new();
    for playlist in repo.playlists()? {
        if playlist.file_path.is_none() {
            local.entry(playlist.name).or_insert(playlist.id);
        }
    }
    let mut report = PlaylistImport::default();
    let mut touched = Vec::new();
    for playlist in found {
        report.total += playlist.total;
        report.found += playlist.found;
        let name = playlist.name.trim();
        if playlist.items.is_empty() || name.is_empty() {
            continue;
        }
        let (id, created) = match local.get(name) {
            Some(&id) => (id, false),
            None => {
                let id = repo.create_playlist(name)?;
                local.insert(name.to_string(), id);
                (id, true)
            }
        };
        let added = repo.add_tracks_to_playlist(id, &playlist.items)?;
        report.added += added;
        if (created || added > 0) && !touched.contains(&id) {
            touched.push(id);
        }
    }
    report.playlists = touched.len();
    Ok((report, touched))
}

#[derive(Default)]
struct CoverBatch {
    covers: Vec<RemoteCover>,
    songs: Vec<RemoteSongCover>,
    keys: usize,
}

impl CoverBatch {
    fn add(&mut self, wanted: &WantedCover, hash: Option<String>) {
        self.keys += 1;
        self.songs.extend(
            wanted
                .songs
                .iter()
                .map(|(song_key, offset)| RemoteSongCover {
                    song_key: song_key.clone(),
                    start_offset_ms: *offset,
                    cover_key: wanted.key.clone(),
                    cover_hash: hash.clone(),
                }),
        );
    }

    fn store(self, repo: &dyn LibraryRepository, source_id: i64) -> Option<bool> {
        if self.keys == 0 {
            return Some(false);
        }
        if !is_enabled(repo, source_id) {
            return None;
        }
        match stored(source_id, "fetched covers", COVER_APPLY_ATTEMPTS, || {
            repo.apply_remote_covers(source_id, &self.covers, &self.songs)
        }) {
            Ok(changed) => Some(changed),
            Err(Failure::Source(error) | Failure::Local(error)) => {
                log::warn!(
                    "Server source {source_id}: {} covers left for the next sync: {error:?}",
                    self.keys
                );
                None
            }
        }
    }
}

pub fn fetch_covers(
    repo: &dyn LibraryRepository,
    work: CoverWork,
    progress: &dyn Fn(usize, usize),
) -> bool {
    fetch_covers_by(repo, work, CoverPace::default(), progress)
}

fn fetch_covers_by(
    repo: &dyn LibraryRepository,
    work: CoverWork,
    pace: CoverPace,
    progress: &dyn Fn(usize, usize),
) -> bool {
    let CoverWork {
        client,
        kind,
        source_id,
        wanted,
    } = work;
    let total = wanted.len();
    progress(0, total);
    let next = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    let (tx, rx) = flume::bounded::<(usize, Result<Vec<u8>, RemoteError>)>(COVER_FETCHERS * 2);
    let mut batch = CoverBatch::default();
    let mut changed = false;
    std::thread::scope(|scope| {
        for _ in 0..COVER_FETCHERS.min(total) {
            let (tx, next, stop, wanted, client) = (tx.clone(), &next, &stop, &wanted, &*client);
            let spawned = std::thread::Builder::new()
                .name("cover-fetch".into())
                .spawn_scoped(scope, move || {
                    while !stop.load(Ordering::Relaxed) {
                        let place = next.fetch_add(1, Ordering::Relaxed);
                        let Some(cover) = wanted.get(place) else {
                            break;
                        };
                        let result =
                            client.cover_art(&cover.key, music_library::thumbnail::LARGE_SIZE);
                        if tx.send((place, result)).is_err() {
                            break;
                        }
                    }
                });
            if let Err(e) = spawned {
                log::warn!("{} covers: a fetch thread did not start: {e}", kind.title());
            }
        }
        drop(tx);
        let mut thumbnailed: HashSet<String> = HashSet::new();
        let mut done = 0usize;
        let mut unreachable = 0usize;
        let mut reported = Instant::now();
        let mut checked = Instant::now();
        let mut last_store = Instant::now();
        loop {
            if checked.elapsed() >= pace.check_every {
                checked = Instant::now();
                if !is_enabled(repo, source_id) {
                    break;
                }
            }
            if batch.keys >= pace.batch {
                match std::mem::take(&mut batch).store(repo, source_id) {
                    Some(stored) => changed |= stored,
                    None => break,
                }
                last_store = Instant::now();
            } else if batch.keys > 0 && last_store.elapsed() >= pace.store_every {
                if !is_enabled(repo, source_id) {
                    break;
                }
                match repo.try_apply_remote_covers(source_id, &batch.covers, &batch.songs) {
                    Ok(stored) => {
                        changed |= stored;
                        batch = CoverBatch::default();
                    }
                    Err(e) => log::debug!(
                        "Server source {source_id}: {} fetched covers stay in memory for now: {e}",
                        batch.keys
                    ),
                }
                last_store = Instant::now();
            }
            let (place, result) = match rx.recv_timeout(pace.check_every) {
                Ok(answer) => answer,
                Err(flume::RecvTimeoutError::Timeout) => continue,
                Err(flume::RecvTimeoutError::Disconnected) => break,
            };
            done += 1;
            let key = &wanted[place].key;
            let hash = match result {
                Ok(bytes) if !bytes.is_empty() => {
                    unreachable = 0;
                    let hash = music_library::sha256_hex(&bytes);
                    if thumbnailed.contains(&hash) {
                        Some(hash)
                    } else {
                        match music_library::thumbnail::generate_thumbnails(&bytes) {
                            Ok(thumbs) => {
                                thumbnailed.insert(hash.clone());
                                batch.covers.push(RemoteCover {
                                    hash: hash.clone(),
                                    small: thumbs.small,
                                    large: thumbs.large,
                                    source_path: music_library::remote::cover_source(
                                        kind.as_str(),
                                        source_id,
                                        key,
                                    ),
                                });
                                Some(hash)
                            }
                            Err(e) => {
                                log::warn!("{} cover {key} not decoded: {e}", kind.title());
                                None
                            }
                        }
                    }
                }
                Ok(_) => {
                    unreachable = 0;
                    None
                }
                Err(e @ (RemoteError::Unreachable(_) | RemoteError::Auth)) => {
                    unreachable += 1;
                    log::warn!("{} cover {key} not fetched: {e:?}", kind.title());
                    if unreachable >= COVER_UNREACHABLE_LIMIT {
                        log::warn!(
                            "{} source {source_id}: the server stopped answering, {} covers left for the next sync",
                            kind.title(),
                            total - done
                        );
                        break;
                    }
                    continue;
                }
                Err(e) => {
                    unreachable = 0;
                    log::warn!("{} cover {key} not fetched: {e:?}", kind.title());
                    None
                }
            };
            batch.add(&wanted[place], hash);
            if reported.elapsed() >= COVER_PROGRESS_EVERY {
                reported = Instant::now();
                progress(done, total);
            }
        }
        stop.store(true, Ordering::Relaxed);
        drop(rx);
        progress(done, total);
    });
    changed |= batch.store(repo, source_id).unwrap_or(false);
    changed && is_enabled(repo, source_id)
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    use music_library::{LibraryRepository, LocalFolder, ScanTrack, SqliteLibrary};

    use super::*;

    fn png() -> Vec<u8> {
        let mut bytes = Vec::new();
        image::RgbImage::from_pixel(4, 4, image::Rgb([200, 10, 10]))
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        bytes
    }

    type CoverReply = (&'static str, &'static str, Vec<u8>);

    fn stub_server() -> String {
        let cover = png();
        subsonic_stub(
            || {
                serde_json::json!([
                    {"id": "s1", "title": "Local Too", "artist": "Artist", "album": "Album",
                     "duration": 180, "suffix": "flac", "path": "x/a.flac", "coverArt": "c1"},
                    {"id": "s2", "title": "Only Remote", "artist": "Artist", "album": "Album",
                     "duration": 200, "suffix": "mp3", "path": "x/b.mp3", "coverArt": "c1"}
                ])
            },
            move |_| ("200 OK", "image/png", cover.clone()),
        )
    }

    fn subsonic_stub(
        songs: impl Fn() -> serde_json::Value + Send + 'static,
        cover: impl Fn(&str) -> CoverReply + Send + 'static,
    ) -> String {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                let _ = reader.read_line(&mut line);
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).is_err()
                        || header == "\r\n"
                        || header.is_empty()
                    {
                        break;
                    }
                }
                let target = line.split_whitespace().nth(1).unwrap_or("").to_string();
                let method = target
                    .split('?')
                    .next()
                    .unwrap_or("")
                    .rsplit('/')
                    .next()
                    .unwrap_or("")
                    .to_string();
                let json = |body: serde_json::Value| {
                    let mut inner = serde_json::json!({"status": "ok", "version": "1.16.1"});
                    for (k, v) in body.as_object().unwrap() {
                        inner[k] = v.clone();
                    }
                    serde_json::to_vec(&serde_json::json!({"subsonic-response": inner})).unwrap()
                };
                let id = target
                    .split(['?', '&'])
                    .find_map(|pair| pair.strip_prefix("id="))
                    .unwrap_or("")
                    .replace("%3A", ":");
                let mut status = "200 OK";
                let (content_type, body) = match method.as_str() {
                    "ping" => ("application/json", json(serde_json::json!({}))),
                    "search3" if !target.contains("songOffset=0") => (
                        "application/json",
                        json(serde_json::json!({"searchResult3": {}})),
                    ),
                    "search3" => (
                        "application/json",
                        json(serde_json::json!({"searchResult3": {"song": songs()}})),
                    ),
                    "getCoverArt" => {
                        let (code, content_type, body) = cover(&id);
                        status = code;
                        (content_type, body)
                    }
                    "getStarred2" => (
                        "application/json",
                        json(serde_json::json!({"starred2": {"song": [
                            {"id": "s2", "title": "Only Remote"},
                            {"id": "not-synced", "title": "Unknown"}
                        ]}})),
                    ),
                    "getPlaylists" => (
                        "application/json",
                        json(serde_json::json!({"playlists": {"playlist": [
                            {"id": "p1", "name": "Road", "owner": "me"},
                            {"id": "p2", "name": "Dad's", "owner": "dad"},
                            {"id": "p3", "name": "Nothing here", "owner": "me"},
                            {"id": "p4", "name": "Road", "owner": "dad"}
                        ]}})),
                    ),
                    "getPlaylist" => {
                        let entries = match id.as_str() {
                            "p1" => serde_json::json!([
                                {"id": "s2"}, {"id": "s1"}, {"id": "s2"}, {"id": "not-synced"}
                            ]),
                            "p2" | "p4" => serde_json::json!([{"id": "s1"}]),
                            _ => serde_json::json!([{"id": "not-synced"}]),
                        };
                        (
                            "application/json",
                            json(serde_json::json!({"playlist": {"id": id, "entry": entries}})),
                        )
                    }
                    _ => ("application/json", json(serde_json::json!({}))),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
        url
    }

    fn sync(repo: &SqliteLibrary, source_id: i64, config: &RemoteConfig) -> SyncOutcome {
        let mut outcome = sync_server(repo, source_id, config);
        if let Some(covers) = outcome.covers.take() {
            outcome.changed |= fetch_covers(repo, covers, &|_, _| {});
        }
        outcome
    }

    fn wanted_keys(outcome: &SyncOutcome) -> Vec<&str> {
        let covers = outcome.covers.as_ref().unwrap();
        covers
            .wanted
            .iter()
            .map(|cover| cover.key.as_str())
            .collect()
    }

    fn temp_db(name: &str) -> SqliteLibrary {
        let path = std::env::temp_dir().join(format!(
            "pawse-remote-sync-{}-{name}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        SqliteLibrary::open_at(&path).unwrap()
    }

    fn scan_local(repo: &SqliteLibrary, tracks: Vec<ScanTrack>) {
        let mut session = repo.open_scan_session().unwrap();
        session.clear().unwrap();
        for track in tracks {
            session.add_track(track).unwrap();
        }
        session.finish().unwrap();
    }

    fn local_track() -> ScanTrack {
        ScanTrack {
            path: "/music/x/a.flac".into(),
            title: Some("Local Too".into()),
            album_title: Some("Album".into()),
            artist_names: vec!["Artist".into()],
            duration_ms: Some(180_000),
            ..Default::default()
        }
    }

    fn server(url: &str) -> RemoteServer {
        RemoteServer {
            uri: format!("me@{url}"),
            name: url.to_string(),
            config: RemoteConfig::Subsonic(subsonic::Config {
                url: url.to_string(),
                username: "me".into(),
                password: "pw".into(),
            }),
        }
    }

    #[test]
    fn a_sync_lists_the_server_matches_local_copies_and_brings_covers() {
        let repo = temp_db("sync");
        repo.reconcile_local_sources(&[LocalFolder {
            path: "/music".into(),
            available: true,
        }])
        .unwrap();
        scan_local(&repo, vec![local_track()]);
        let url = stub_server();
        let servers = vec![server(&url)];
        let configs = reconcile(&repo, &servers).configs.unwrap();
        let (&source_id, _) = configs.iter().next().unwrap();

        let outcome = sync(&repo, source_id, &servers[0].config);
        let changed = outcome.changed;
        let report = outcome.result.unwrap();
        assert!(changed);
        assert_eq!((report.total, report.added, report.adopted), (2, 1, 1));
        scan_local(&repo, vec![local_track()]);

        let again = sync_server(&repo, source_id, &servers[0].config);
        assert!(!again.changed);
        assert!(again.covers.is_none());
        let tracks = repo.all_tracks().unwrap();
        let mut paths: Vec<&str> = tracks.iter().map(|t| t.path.as_str()).collect();
        paths.sort();
        let remote_path = music_library::remote::locator(source_id, "s2", "mp3");
        assert_eq!(paths, vec!["/music/x/a.flac", remote_path.as_str()]);
        let remote_track = tracks.iter().find(|t| t.path == remote_path).unwrap();
        assert!(remote_track.cover_art_id.is_some());
        assert_eq!(remote_track.duration_ms, Some(200_000));

        let (items, total) = import_stars(&repo, source_id, &servers[0].config).unwrap();
        assert_eq!((items, total), (vec![remote_track.id], 2));
    }

    #[test]
    fn server_playlists_land_on_library_items_and_a_reimport_only_adds() {
        let repo = temp_db("playlists");
        repo.reconcile_local_sources(&[LocalFolder {
            path: "/music".into(),
            available: true,
        }])
        .unwrap();
        scan_local(&repo, vec![local_track()]);
        let url = stub_server();
        let servers = vec![server(&url)];
        let configs = reconcile(&repo, &servers).configs.unwrap();
        let (&source_id, _) = configs.iter().next().unwrap();
        sync(&repo, source_id, &servers[0].config).result.unwrap();
        scan_local(&repo, vec![local_track()]);
        let tracks = repo.all_tracks().unwrap();
        let id_of = |path: &str| tracks.iter().find(|t| t.path == path).unwrap().id;
        let local = id_of("/music/x/a.flac");
        let remote = id_of(&music_library::remote::locator(source_id, "s2", "mp3"));
        let entries = |playlist_id: i64| -> Vec<i64> {
            repo.tracks_for_playlist(playlist_id)
                .unwrap()
                .iter()
                .map(|t| t.id)
                .collect()
        };

        let (report, touched) =
            import_playlists(&repo, source_id, &servers[0].config, PlaylistScope::Mine).unwrap();
        assert_eq!(
            report,
            PlaylistImport {
                playlists: 1,
                added: 2,
                found: 2,
                total: 4
            }
        );
        let playlists = repo.playlists().unwrap();
        assert_eq!(playlists.len(), 1);
        let road = playlists[0].id;
        assert_eq!(playlists[0].name, "Road");
        assert_eq!(touched, vec![road]);
        assert_eq!(entries(road), vec![remote, local]);

        repo.remove_track_from_playlist(road, remote).unwrap();
        let (report, touched) =
            import_playlists(&repo, source_id, &servers[0].config, PlaylistScope::All).unwrap();
        assert_eq!(
            report,
            PlaylistImport {
                playlists: 2,
                added: 2,
                found: 4,
                total: 6
            }
        );
        let playlists = repo.playlists().unwrap();
        let names: Vec<&str> = playlists.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["Road", "Dad's"]);
        let dads = playlists[1].id;
        assert_eq!(touched, vec![road, dads]);
        assert_eq!(entries(road), vec![local, remote]);
        assert_eq!(entries(dads), vec![local]);

        let (report, touched) =
            import_playlists(&repo, source_id, &servers[0].config, PlaylistScope::All).unwrap();
        assert_eq!(
            report,
            PlaylistImport {
                playlists: 0,
                added: 0,
                found: 4,
                total: 6
            }
        );
        assert!(touched.is_empty());
        assert_eq!(repo.playlists().unwrap().len(), 2);
        assert_eq!(entries(road), vec![local, remote]);
        assert_eq!(entries(dads), vec![local]);
    }

    fn song_json(id: &str, cover: &str) -> serde_json::Value {
        serde_json::json!({"id": id, "title": format!("Song {id}"), "artist": "Artist",
            "album": "Album", "duration": 180, "suffix": "mp3", "coverArt": cover})
    }

    fn jpeg(seed: u8) -> Vec<u8> {
        let mut bytes = Vec::new();
        image::RgbImage::from_pixel(4, 4, image::Rgb([seed, 10, 10]))
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        bytes
    }

    fn subsonic_source(repo: &SqliteLibrary, url: &str) -> (i64, RemoteConfig) {
        let servers = vec![server(url)];
        let configs = reconcile(repo, &servers).configs.unwrap();
        let (&source_id, _) = configs.iter().next().unwrap();
        (source_id, servers[0].config.clone())
    }

    fn cover_of(repo: &SqliteLibrary, key: &str, source_id: i64) -> Option<i64> {
        let path = music_library::remote::locator(source_id, key, "mp3");
        repo.all_tracks()
            .unwrap()
            .into_iter()
            .find(|track| track.path == path)
            .and_then(|track| track.cover_art_id)
    }

    #[test]
    fn the_listing_lands_before_the_covers_and_every_cover_comes_through_the_fetch_threads() {
        let repo = temp_db("listing-first");
        let url = subsonic_stub(
            || {
                (0..40)
                    .map(|n| song_json(&format!("s{n}"), &format!("mf-{n}")))
                    .collect()
            },
            |id| {
                let seed: u8 = id.trim_start_matches("mf-").parse().unwrap();
                ("200 OK", "image/jpeg", jpeg(seed))
            },
        );
        let (source_id, config) = subsonic_source(&repo, &url);

        let mut outcome = sync_server(&repo, source_id, &config);
        assert!(outcome.changed);
        scan_local(&repo, vec![]);
        assert_eq!(repo.all_tracks().unwrap().len(), 40);
        assert_eq!(cover_of(&repo, "s7", source_id), None);

        let covers = outcome.covers.take().unwrap();
        let seen = std::sync::Mutex::new(Vec::new());
        assert!(fetch_covers(&repo, covers, &|done, total| seen
            .lock()
            .unwrap()
            .push((done, total))));
        let seen = seen.into_inner().unwrap();
        assert_eq!(seen.first(), Some(&(0, 40)));
        assert_eq!(seen.last(), Some(&(40, 40)));
        scan_local(&repo, vec![]);
        let tracks = repo.all_tracks().unwrap();
        assert!(tracks.iter().all(|track| track.cover_art_id.is_some()));
        assert_eq!(repo.remote_cover_hashes(source_id).unwrap().len(), 40);
        assert!(sync_server(&repo, source_id, &config).covers.is_none());
    }

    #[test]
    fn a_cover_without_a_picture_is_asked_for_again_and_does_not_hold_the_others_back() {
        let repo = temp_db("no-picture");
        let url = subsonic_stub(
            || serde_json::json!([song_json("s1", "dc-1:1"), song_json("s2", "al-2")]),
            |id| match id {
                "dc-1:1" => ("200 OK", "image/jpeg", b"not a picture".to_vec()),
                _ => ("200 OK", "image/jpeg", jpeg(1)),
            },
        );
        let (source_id, config) = subsonic_source(&repo, &url);
        sync(&repo, source_id, &config);
        scan_local(&repo, vec![]);
        assert_eq!(cover_of(&repo, "s1", source_id), None);
        assert!(cover_of(&repo, "s2", source_id).is_some());
        let again = sync_server(&repo, source_id, &config);
        assert_eq!(wanted_keys(&again), ["dc-1:1"]);
    }

    #[test]
    fn a_new_cover_key_keeps_the_old_cover_until_its_picture_arrives_even_across_a_restart() {
        let repo = temp_db("rekey");
        let key = std::sync::Arc::new(std::sync::Mutex::new("al-1_old".to_string()));
        let listed = key.clone();
        let url = subsonic_stub(
            move || serde_json::json!([song_json("s1", &listed.lock().unwrap())]),
            |id| match id {
                "al-1_old" => ("200 OK", "image/jpeg", jpeg(1)),
                _ => ("200 OK", "image/jpeg", jpeg(200)),
            },
        );
        let (source_id, config) = subsonic_source(&repo, &url);
        sync(&repo, source_id, &config);
        scan_local(&repo, vec![]);
        let old = cover_of(&repo, "s1", source_id).unwrap();

        *key.lock().unwrap() = "al-1_new".to_string();
        let interrupted = sync_server(&repo, source_id, &config);
        assert!(!interrupted.changed);
        scan_local(&repo, vec![]);
        assert_eq!(cover_of(&repo, "s1", source_id), Some(old));

        let mut outcome = sync_server(&repo, source_id, &config);
        assert_eq!(wanted_keys(&outcome), ["al-1_new"]);
        assert!(fetch_covers(
            &repo,
            outcome.covers.take().unwrap(),
            &|_, _| {}
        ));
        scan_local(&repo, vec![]);
        let new = cover_of(&repo, "s1", source_id).unwrap();
        assert_ne!(new, old);
        assert!(sync_server(&repo, source_id, &config).covers.is_none());
    }

    #[test]
    fn covers_stop_after_the_server_keeps_failing() {
        let repo = temp_db("cover-outage");
        let requests = std::sync::Arc::new(AtomicUsize::new(0));
        let counted = requests.clone();
        let url = subsonic_stub(
            || {
                (0..200)
                    .map(|n| song_json(&format!("s{n}"), &format!("mf-{n}")))
                    .collect()
            },
            move |_| {
                counted.fetch_add(1, Ordering::Relaxed);
                ("503 Service Unavailable", "text/plain", Vec::new())
            },
        );
        let (source_id, config) = subsonic_source(&repo, &url);
        let mut outcome = sync_server(&repo, source_id, &config);
        assert!(!fetch_covers(
            &repo,
            outcome.covers.take().unwrap(),
            &|_, _| {}
        ));
        assert!(requests.load(Ordering::Relaxed) < 50);
        assert_eq!(
            sync_server(&repo, source_id, &config)
                .covers
                .unwrap()
                .wanted
                .len(),
            200
        );
    }

    #[test]
    fn covers_stored_before_an_interruption_are_shown_and_not_fetched_again() {
        let repo = temp_db("cover-resume");
        let url = subsonic_stub(
            || {
                (0..40)
                    .map(|n| song_json(&format!("s{n}"), &format!("mf-{n}")))
                    .collect()
            },
            |id| match id.trim_start_matches("mf-").parse::<u8>().unwrap() {
                n if n < 25 => ("200 OK", "image/jpeg", jpeg(n * 10)),
                _ => ("503 Service Unavailable", "text/plain", Vec::new()),
            },
        );
        let (source_id, config) = subsonic_source(&repo, &url);
        let covers = sync_server(&repo, source_id, &config).covers.unwrap();
        scan_local(&repo, vec![]);
        let pace = CoverPace {
            batch: 10,
            ..Default::default()
        };
        assert!(fetch_covers_by(&repo, covers, pace, &|_, _| {}));
        let kept = repo.remote_cover_hashes(source_id).unwrap().len();
        assert!((10..=25).contains(&kept));

        let resumed = sync_server(&repo, source_id, &config);
        assert!(resumed.changed);
        assert_eq!(wanted_keys(&resumed).len(), 40 - kept);
        assert_eq!(cover_of(&repo, "s0", source_id), None);
        scan_local(&repo, vec![]);
        assert!(cover_of(&repo, "s0", source_id).is_some());
        assert!(!sync_server(&repo, source_id, &config).changed);
    }

    #[test]
    fn covers_are_stored_as_they_come_and_removing_the_server_ends_the_phase() {
        let repo = Arc::new(temp_db("cover-removed"));
        let requests = Arc::new(AtomicUsize::new(0));
        let (counted, library) = (requests.clone(), repo.clone());
        let url = subsonic_stub(
            || {
                (0..200)
                    .map(|n| song_json(&format!("s{n}"), &format!("mf-{n}")))
                    .collect()
            },
            move |id| {
                if counted.fetch_add(1, Ordering::Relaxed) == 40 {
                    while !source_ids(&*library).is_empty() {
                        reconcile(&*library, &[]);
                    }
                }
                let seed: u8 = id.trim_start_matches("mf-").parse().unwrap();
                ("200 OK", "image/jpeg", jpeg(seed))
            },
        );
        let (source_id, config) = subsonic_source(&repo, &url);
        let covers = sync_server(&*repo, source_id, &config).covers.unwrap();
        let pace = CoverPace {
            batch: 10,
            ..Default::default()
        };
        assert!(!fetch_covers_by(&*repo, covers, pace, &|_, _| {}));
        assert!(requests.load(Ordering::Relaxed) < 100);
        let kept = repo.remote_cover_hashes(source_id).unwrap().len();
        assert!((20..=50).contains(&kept) && kept.is_multiple_of(10));
    }

    #[test]
    fn a_removed_server_is_noticed_long_before_its_batch_fills_up() {
        let repo = Arc::new(temp_db("cover-removed-early"));
        let requests = Arc::new(AtomicUsize::new(0));
        let (counted, library) = (requests.clone(), repo.clone());
        let url = subsonic_stub(
            || {
                (0..200)
                    .map(|n| song_json(&format!("s{n}"), &format!("mf-{n}")))
                    .collect()
            },
            move |id| {
                match counted.fetch_add(1, Ordering::Relaxed) {
                    20 => {
                        while !source_ids(&*library).is_empty() {
                            reconcile(&*library, &[]);
                        }
                    }
                    n if n > 20 => std::thread::sleep(Duration::from_millis(20)),
                    _ => {}
                }
                let seed: u8 = id.trim_start_matches("mf-").parse().unwrap();
                ("200 OK", "image/jpeg", jpeg(seed))
            },
        );
        let (source_id, config) = subsonic_source(&repo, &url);
        let covers = sync_server(&*repo, source_id, &config).covers.unwrap();
        let pace = CoverPace {
            check_every: Duration::from_millis(20),
            ..Default::default()
        };
        assert!(!fetch_covers_by(&*repo, covers, pace, &|_, _| {}));
        assert!(requests.load(Ordering::Relaxed) < 100);
        assert!(repo.remote_cover_hashes(source_id).unwrap().is_empty());
    }

    #[test]
    fn covers_of_a_slow_server_are_stored_before_their_batch_fills_up() {
        let repo = Arc::new(temp_db("cover-slow"));
        let requests = AtomicUsize::new(0);
        let most = Arc::new(AtomicUsize::new(0));
        let (seen, library) = (most.clone(), repo.clone());
        let deadline = Instant::now() + Duration::from_secs(8);
        let url = subsonic_stub(
            || {
                (0..40)
                    .map(|n| song_json(&format!("s{n}"), &format!("mf-{n}")))
                    .collect()
            },
            move |id| {
                let silent = requests.fetch_add(1, Ordering::Relaxed) >= 20;
                while silent && seen.load(Ordering::Relaxed) == 0 && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(5));
                    for source_id in source_ids(&*library).into_values() {
                        let stored = library.remote_cover_hashes(source_id).unwrap().len();
                        seen.fetch_max(stored, Ordering::Relaxed);
                    }
                }
                let seed: u8 = id.trim_start_matches("mf-").parse().unwrap();
                ("200 OK", "image/jpeg", jpeg(seed))
            },
        );
        let (source_id, config) = subsonic_source(&repo, &url);
        let covers = sync_server(&*repo, source_id, &config).covers.unwrap();
        let pace = CoverPace {
            store_every: Duration::from_millis(40),
            check_every: Duration::from_millis(10),
            ..Default::default()
        };
        assert!(fetch_covers_by(&*repo, covers, pace, &|_, _| {}));
        assert!((1..40).contains(&most.load(Ordering::Relaxed)));
        assert_eq!(repo.remote_cover_hashes(source_id).unwrap().len(), 40);
    }

    #[test]
    fn a_scan_that_holds_the_database_does_not_hold_the_downloads() {
        let repo = temp_db("cover-busy");
        let requests = Arc::new(AtomicUsize::new(0));
        let counted = requests.clone();
        let url = subsonic_stub(
            || {
                (0..60)
                    .map(|n| song_json(&format!("s{n}"), &format!("mf-{n}")))
                    .collect()
            },
            move |id| {
                std::thread::sleep(Duration::from_millis(5));
                counted.fetch_add(1, Ordering::Relaxed);
                let seed: u8 = id.trim_start_matches("mf-").parse().unwrap();
                ("200 OK", "image/jpeg", jpeg(seed))
            },
        );
        let (source_id, config) = subsonic_source(&repo, &url);
        let covers = sync_server(&repo, source_id, &config).covers.unwrap();
        let pace = CoverPace {
            store_every: Duration::from_millis(20),
            ..Default::default()
        };
        let mut scan = repo.open_scan_session().unwrap();
        scan.clear().unwrap();
        std::thread::scope(|scope| {
            let phase = scope.spawn(|| fetch_covers_by(&repo, covers, pace, &|_, _| {}));
            let deadline = Instant::now() + Duration::from_secs(8);
            while requests.load(Ordering::Relaxed) < 60 && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            let asked_meanwhile = requests.load(Ordering::Relaxed);
            scan.finish().unwrap();
            assert!(phase.join().unwrap());
            assert_eq!(asked_meanwhile, 60);
        });
        assert_eq!(repo.remote_cover_hashes(source_id).unwrap().len(), 60);
    }

    #[test]
    fn only_tracks_with_no_copy_left_are_orphans_of_a_removed_server() {
        let repo = temp_db("orphans");
        repo.reconcile_local_sources(&[LocalFolder {
            path: "/music".into(),
            available: true,
        }])
        .unwrap();
        let servers = vec![server("http://old"), server("http://new")];
        reconcile(&repo, &servers);
        let ids = source_ids(&repo);
        let (old, new) = (ids[&servers[0].key()], ids[&servers[1].key()]);
        let song = |key: &str, title: &str| RemoteSong {
            key: key.into(),
            title: title.into(),
            artist: Some("Artist".into()),
            album: Some("Album".into()),
            duration_ms: Some(180_000),
            suffix: Some("mp3".into()),
            ..Default::default()
        };
        let on_old = [
            song("gone", "Gone"),
            song("moved", "Moved"),
            song("disk", "Local Too"),
        ];
        let on_new = [song("n1", "Moved"), song("n2", "Not listed now")];
        repo.apply_remote_listing(old, &on_old).unwrap();
        repo.apply_remote_listing(new, &on_new).unwrap();
        scan_local(&repo, vec![]);
        let queue: Vec<Rc<Track>> = repo
            .all_tracks()
            .unwrap()
            .into_iter()
            .map(Rc::new)
            .collect();
        let queued = |key: &str| {
            let path = music_library::remote::locator(old, key, "mp3");
            queue.iter().find(|track| track.path == path).unwrap().id
        };
        assert_eq!(queue.len(), 4);
        repo.apply_remote_listing(new, &on_new[..1]).unwrap();
        scan_local(&repo, vec![local_track()]);
        repo.set_source_available(new, false).unwrap();

        let music = [PathBuf::from("/music")];
        let orphans = |reconciled: &Reconciled, folders: &[PathBuf]| {
            orphaned_tracks(&repo, reconciled, folders, &queue)
        };
        let scanned = |folders: &str| repo.set_scan_meta("fingerprint", folders).unwrap();
        let gone = HashSet::from([queued("gone")]);

        let both = reconcile(&repo, &servers);
        scanned("/music");
        assert!(orphans(&both, &music).is_empty());

        let moving = [servers[1].clone(), server("http://moved")];
        let awaited = reconcile(&repo, &moving);
        scanned("/music");
        assert!(orphans(&awaited, &music).is_empty());

        let mut left = reconcile(&repo, &servers[1..]);
        assert!(orphans(&left, &music).is_empty());
        scanned("?/music");
        assert!(orphans(&left, &music).is_empty());
        scanned("/music");
        assert_eq!(orphans(&left, &music), gone);
        let added = ["/music", "/music/new"].map(PathBuf::from);
        assert!(orphans(&left, &added).is_empty());
        scanned("/music\n/music/new");
        assert_eq!(orphans(&left, &added), gone);
        left.failed = true;
        assert!(orphans(&left, &added).is_empty());
    }

    #[test]
    fn a_failed_sync_of_a_removed_source_changes_nothing() {
        let repo = temp_db("removed-failed");
        let dead = format!("http://127.0.0.1:{}", {
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            listener.local_addr().unwrap().port()
        });
        let servers = vec![server(&dead)];
        let configs = reconcile(&repo, &servers).configs.unwrap();
        let (&source_id, _) = configs.iter().next().unwrap();

        let live = sync(&repo, source_id, &servers[0].config);
        assert!(live.result.is_err());
        assert!(live.changed);

        repo.set_source_available(source_id, true).unwrap();
        reconcile(&repo, &[]);
        let removed = sync(&repo, source_id, &servers[0].config);
        assert!(removed.result.is_err());
        assert!(!removed.changed);
    }

    fn jellyfin_stub() -> String {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let cover = png();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                let _ = reader.read_line(&mut line);
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).is_err()
                        || header == "\r\n"
                        || header.is_empty()
                    {
                        break;
                    }
                }
                let target = line.split_whitespace().nth(1).unwrap_or("").to_string();
                let (path, query) = target.split_once('?').unwrap_or((&target, ""));
                let items = |items: serde_json::Value| {
                    let total = items.as_array().map_or(0, Vec::len);
                    serde_json::to_vec(
                        &serde_json::json!({"Items": items, "TotalRecordCount": total}),
                    )
                    .unwrap()
                };
                let song = |id: &str, title: &str, ticks: u64, file: &str| {
                    serde_json::json!({"Id": id, "Name": title, "Artists": ["Artist"],
                        "Album": "Album", "AlbumId": "al", "AlbumPrimaryImageTag": "t",
                        "RunTimeTicks": ticks, "Path": file})
                };
                let (content_type, body) = match path {
                    "/System/Info/Public" => ("application/json", br#"{"Id":"srv"}"#.to_vec()),
                    "/Users/Me" => ("application/json", br#"{"Id":"u1"}"#.to_vec()),
                    "/Items" if query.contains("Filters=IsFavorite") => (
                        "application/json",
                        items(serde_json::json!([
                            song("j2", "Only Remote", 2_000_000_000, "/m/b.opus"),
                            song("gone", "Unknown", 1, "/m/x.mp3")
                        ])),
                    ),
                    "/Items" if !query.contains("StartIndex=0") => {
                        ("application/json", items(serde_json::json!([])))
                    }
                    "/Items" => (
                        "application/json",
                        items(serde_json::json!([
                            song("j1", "Local Too", 1_800_000_000, "/m/a.flac"),
                            song("j2", "Only Remote", 2_000_000_000, "/m/b.opus")
                        ])),
                    ),
                    "/Items/al/Images/Primary" => ("image/png", cover.clone()),
                    _ => ("text/plain", Vec::new()),
                };
                let status = if content_type == "text/plain" {
                    "404 Not Found"
                } else {
                    "200 OK"
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
        url
    }

    #[test]
    fn a_jellyfin_sync_matches_local_copies_and_imports_favorites() {
        let repo = temp_db("jellyfin");
        repo.reconcile_local_sources(&[LocalFolder {
            path: "/music".into(),
            available: true,
        }])
        .unwrap();
        scan_local(&repo, vec![local_track()]);
        let url = jellyfin_stub();
        let servers = vec![
            server("http://subsonic.invalid"),
            RemoteServer {
                uri: format!("me@{url}"),
                name: url.clone(),
                config: RemoteConfig::Jellyfin(jellyfin::Config {
                    url: url.clone(),
                    user_id: "u1".into(),
                    token: "tok".into(),
                    device_id: "dev".into(),
                }),
            },
        ];
        let configs = reconcile(&repo, &servers).configs.unwrap();
        assert_eq!(configs.len(), 2);
        let (&source_id, config) = configs
            .iter()
            .find(|(_, config)| config.kind() == ServerKind::Jellyfin)
            .unwrap();

        let outcome = sync(&repo, source_id, config);
        let report = outcome.result.unwrap();
        assert_eq!((report.total, report.added, report.adopted), (2, 1, 1));
        scan_local(&repo, vec![local_track()]);
        let remote_path = music_library::remote::locator(source_id, "j2", "opus");
        let tracks = repo.all_tracks().unwrap();
        let mut paths: Vec<&str> = tracks.iter().map(|t| t.path.as_str()).collect();
        paths.sort();
        assert_eq!(paths, vec!["/music/x/a.flac", remote_path.as_str()]);
        let remote_track = tracks.iter().find(|t| t.path == remote_path).unwrap();
        assert!(remote_track.cover_art_id.is_some());
        assert_eq!(remote_track.duration_ms, Some(200_000));

        let (items, total) = import_stars(&repo, source_id, config).unwrap();
        assert_eq!((items, total), (vec![remote_track.id], 2));

        let ids = source_ids(&repo);
        assert_eq!(ids.len(), 2);
        assert_eq!(ids.get(&servers[1].key()), Some(&source_id));
        reconcile(&repo, &servers[..1]);
        assert_eq!(source_ids(&repo).len(), 1);
    }

    #[test]
    fn only_enabled_unavailable_servers_are_retried_in_the_background() {
        let summary =
            |uri: &str, kind: &str, enabled: bool, available: bool| music_library::SourceSummary {
                id: 0,
                kind: kind.into(),
                uri: uri.into(),
                enabled,
                available,
                track_count: 0,
            };
        let summaries = vec![
            summary("me@http://down", "subsonic", true, false),
            summary("me@http://up", "subsonic", true, true),
            summary("me@http://gone", "subsonic", false, false),
            summary("/music", "local", true, false),
        ];
        let named = |uri: &str| RemoteServer {
            uri: uri.into(),
            ..server("http://unused")
        };
        let jellyfin_at_down = RemoteServer {
            config: RemoteConfig::Jellyfin(jellyfin::Config {
                url: "http://down".into(),
                user_id: "u".into(),
                token: "t".into(),
                device_id: "d".into(),
            }),
            ..named("me@http://down")
        };
        let picked: Vec<String> = offline_servers(
            &summaries,
            ["me@http://down", "me@http://up", "me@http://gone", "/music"]
                .into_iter()
                .map(named)
                .chain(std::iter::once(jellyfin_at_down))
                .collect(),
        )
        .into_iter()
        .map(|server| server.key())
        .collect();
        assert_eq!(picked, vec!["subsonic:me@http://down".to_string()]);
    }

    #[test]
    fn an_unreachable_server_is_marked_unavailable_and_nothing_else_changes() {
        let repo = temp_db("down");
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        drop(listener);
        let servers = vec![server(&url)];
        let configs = reconcile(&repo, &servers).configs.unwrap();
        let (&source_id, _) = configs.iter().next().unwrap();

        let outcome = sync(&repo, source_id, &servers[0].config);
        assert!(matches!(outcome.result, Err(RemoteError::Unreachable(_))));
        assert!(outcome.changed);
        let source = repo
            .sources()
            .unwrap()
            .into_iter()
            .find(|s| s.id == source_id)
            .unwrap();
        assert!(!source.available);
    }
}
