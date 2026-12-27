use std::cell::RefCell;
use std::path::{Path, PathBuf};

use gpui::{App, BackgroundExecutor, Global, Pixels, px};
use gpui_component::{
    WindowExt,
    notification::Notification,
    scroll::ScrollbarMode,
    theme::{Theme, ThemeRegistry},
};
use music_library::Track;
use serde::{Deserialize, Serialize};

use crate::localization::tr;
use crate::similar_tracks::Familiarity;

#[derive(Debug, Clone, PartialEq, Default)]
pub enum ThemeChoice {
    #[default]
    System,
    Named(String),
}

impl ThemeChoice {
    pub fn as_key(&self) -> String {
        match self {
            ThemeChoice::System => "system".to_string(),
            ThemeChoice::Named(name) => name.clone(),
        }
    }

    pub fn from_key(s: &str) -> Self {
        if s == "system" {
            Self::System
        } else {
            Self::Named(s.to_string())
        }
    }
}

impl From<ThemeChoice> for String {
    fn from(c: ThemeChoice) -> Self {
        c.as_key()
    }
}

impl From<String> for ThemeChoice {
    fn from(s: String) -> Self {
        ThemeChoice::from_key(&s)
    }
}

impl Serialize for ThemeChoice {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.as_key())
    }
}

impl<'de> Deserialize<'de> for ThemeChoice {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Ok(ThemeChoice::from_key(&s))
    }
}

/// UI language. `System` follows the OS locale; `Named` pins a specific
/// language by its short code (e.g. "ru"). Serialized as a plain string,
/// mirroring [`ThemeChoice`].
#[derive(Debug, Clone, PartialEq, Default)]
pub enum LangChoice {
    #[default]
    System,
    Named(String),
}

impl LangChoice {
    pub fn as_key(&self) -> String {
        match self {
            LangChoice::System => "system".to_string(),
            LangChoice::Named(code) => code.clone(),
        }
    }

    pub fn from_key(s: &str) -> Self {
        if s == "system" {
            Self::System
        } else {
            Self::Named(s.to_string())
        }
    }
}

impl From<LangChoice> for String {
    fn from(c: LangChoice) -> Self {
        c.as_key()
    }
}

impl From<String> for LangChoice {
    fn from(s: String) -> Self {
        LangChoice::from_key(&s)
    }
}

impl Serialize for LangChoice {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.as_key())
    }
}

impl<'de> Deserialize<'de> for LangChoice {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Ok(LangChoice::from_key(&s))
    }
}

fn default_list_layout() -> LibraryLayout {
    LibraryLayout::List
}

fn default_true() -> bool {
    true
}

fn default_volume() -> f32 {
    1.0
}

pub const UNLIMITED_CACHE_GB: u32 = 100 * 1024;
pub const NETWORK_CACHE_CHOICES_GB: [u32; 7] = [1, 2, 4, 8, 16, 32, UNLIMITED_CACHE_GB];

fn default_network_cache_gb() -> u32 {
    8
}

fn default_remote_port() -> u16 {
    pawse_remote::DEFAULT_PORT
}

pub const LYRICS_FONT_SIZE_MIN: f32 = 12.;
pub const LYRICS_FONT_SIZE_MAX: f32 = 32.;
pub const LYRICS_FONT_SIZE_DEFAULT: f32 = 16.;

fn default_lyrics_font_size() -> f32 {
    LYRICS_FONT_SIZE_DEFAULT
}

pub const BLUR_INTENSITY_MIN: f32 = 0.;
pub const BLUR_INTENSITY_MAX: f32 = 20.;
pub const BLUR_INTENSITY_DEFAULT: f32 = 10.;

fn default_blur_intensity() -> f32 {
    BLUR_INTENSITY_DEFAULT
}

pub const BLUR_INTERFACE_OPACITY_MIN: f32 = 0.;
pub const BLUR_INTERFACE_OPACITY_MAX: f32 = 200.;
pub const BLUR_INTERFACE_OPACITY_DEFAULT: f32 = 100.;

fn default_blur_interface_opacity() -> f32 {
    BLUR_INTERFACE_OPACITY_DEFAULT
}

pub const WINDOW_BLUR_OPACITY_MIN: f32 = 50.;
pub const WINDOW_BLUR_OPACITY_MAX: f32 = 95.;
pub const WINDOW_BLUR_OPACITY_DEFAULT: f32 = 75.;

fn default_window_blur_opacity() -> f32 {
    WINDOW_BLUR_OPACITY_DEFAULT
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RepeatModePersist {
    #[default]
    Off,
    All,
    One,
    StopAfterTrack,
}

impl From<crate::playback_queue::RepeatMode> for RepeatModePersist {
    fn from(mode: crate::playback_queue::RepeatMode) -> Self {
        match mode {
            crate::playback_queue::RepeatMode::Off => Self::Off,
            crate::playback_queue::RepeatMode::All => Self::All,
            crate::playback_queue::RepeatMode::One => Self::One,
            crate::playback_queue::RepeatMode::StopAfterTrack => Self::StopAfterTrack,
        }
    }
}

impl From<RepeatModePersist> for crate::playback_queue::RepeatMode {
    fn from(mode: RepeatModePersist) -> Self {
        match mode {
            RepeatModePersist::Off => Self::Off,
            RepeatModePersist::All => Self::All,
            RepeatModePersist::One => Self::One,
            RepeatModePersist::StopAfterTrack => Self::StopAfterTrack,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FontScale {
    #[default]
    Small,
    Medium,
    Large,
}

impl FontScale {
    pub fn px(self) -> Pixels {
        match self {
            FontScale::Small => px(16.),
            FontScale::Medium => px(19.),
            FontScale::Large => px(22.),
        }
    }

    pub fn ui_scale(self) -> f32 {
        match self {
            FontScale::Small => 1.0,
            FontScale::Medium => 1.1,
            FontScale::Large => 1.2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BlurBackground {
    Off,
    #[default]
    CoverView,
    AllViews,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FullScreenMode {
    System,
    #[default]
    Windowed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AlbumsArtistDisplay {
    #[default]
    Inline,
    Column,
    Hidden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SpectrumStyle {
    Cover,
    #[default]
    Silhouette,
    Zones,
    Analyzer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SpectrumTilt {
    Off,
    Gentle,
    #[default]
    Standard,
}

impl SpectrumTilt {
    pub fn db_per_octave(self) -> f32 {
        match self {
            SpectrumTilt::Off => 0.0,
            SpectrumTilt::Gentle => 3.0,
            SpectrumTilt::Standard => 4.5,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SpectrumFrameRate {
    HighRefresh,
    #[default]
    Smooth,
    Efficient,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SpectrumSmoothing {
    #[default]
    Auto,
    Third,
    Sixth,
    Twelfth,
}

impl SpectrumSmoothing {
    pub fn octaves(self, style: SpectrumStyle) -> f32 {
        match self {
            SpectrumSmoothing::Auto => match style {
                SpectrumStyle::Cover | SpectrumStyle::Silhouette => 1.0 / 3.0,
                SpectrumStyle::Zones | SpectrumStyle::Analyzer => 1.0 / 6.0,
            },
            SpectrumSmoothing::Third => 1.0 / 3.0,
            SpectrumSmoothing::Sixth => 1.0 / 6.0,
            SpectrumSmoothing::Twelfth => 1.0 / 12.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum NowPlayingDetails {
    #[default]
    Specs,
    Year,
    Album,
    Hidden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LibraryLayout {
    List,
    #[default]
    Grid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AlbumsSort {
    #[default]
    Artist,
    Title,
    Year,
}

impl AlbumsSort {
    pub const ALL: [AlbumsSort; 3] = [AlbumsSort::Artist, AlbumsSort::Title, AlbumsSort::Year];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ArtistsSort {
    #[default]
    Name,
    Tracks,
}

impl ArtistsSort {
    pub const ALL: [ArtistsSort; 2] = [ArtistsSort::Name, ArtistsSort::Tracks];

    pub fn default_desc(self) -> bool {
        self == ArtistsSort::Tracks
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ArtistPicture {
    Photo,
    #[default]
    Covers,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum QueueSourcePersist {
    #[default]
    Unknown,
    Playlist(i64),
    AllTracks,
}

impl From<crate::playback_queue::QueueSource> for QueueSourcePersist {
    fn from(s: crate::playback_queue::QueueSource) -> Self {
        match s {
            crate::playback_queue::QueueSource::Unknown => Self::Unknown,
            crate::playback_queue::QueueSource::Playlist(id) => Self::Playlist(id),
            crate::playback_queue::QueueSource::AllTracks => Self::AllTracks,
        }
    }
}

impl From<QueueSourcePersist> for crate::playback_queue::QueueSource {
    fn from(s: QueueSourcePersist) -> Self {
        match s {
            QueueSourcePersist::Unknown => Self::Unknown,
            QueueSourcePersist::Playlist(id) => Self::Playlist(id),
            QueueSourcePersist::AllTracks => Self::AllTracks,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PlaybackState {
    #[serde(default)]
    pub queue: Vec<Track>,
    #[serde(default)]
    pub original_queue: Option<Vec<Track>>,
    #[serde(default)]
    pub current_index: Option<usize>,
    #[serde(default)]
    pub position_ms: u64,
    #[serde(default)]
    pub shuffle: bool,
    #[serde(default)]
    pub repeat: RepeatModePersist,
    #[serde(default)]
    pub source: QueueSourcePersist,
    #[serde(default)]
    pub custom: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowPlacement {
    #[serde(default)]
    pub display: Option<String>,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    #[serde(default)]
    pub maximized: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SubsonicServer {
    pub url: String,
    pub username: String,
    #[serde(with = "secret_store::serde_string")]
    pub password: String,
}

impl SubsonicServer {
    pub fn normalized_url(&self) -> String {
        self.url.trim().trim_end_matches('/').to_string()
    }

    pub fn source_uri(&self) -> String {
        format!("{}@{}", self.username.trim(), self.normalized_url())
    }

    pub fn config(&self) -> subsonic::Config {
        subsonic::Config {
            url: self.normalized_url(),
            username: self.username.trim().to_string(),
            password: self.password.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct JellyfinServer {
    pub url: String,
    pub username: String,
    pub user_id: String,
    #[serde(with = "secret_store::serde_string")]
    pub token: String,
    pub device_id: String,
}

impl JellyfinServer {
    pub fn normalized_url(&self) -> String {
        self.url.trim().trim_end_matches('/').to_string()
    }

    pub fn source_uri(&self) -> String {
        format!("{}@{}", self.username.trim(), self.normalized_url())
    }

    pub fn config(&self) -> jellyfin::Config {
        jellyfin::Config {
            url: self.normalized_url(),
            user_id: self.user_id.clone(),
            token: self.token.clone(),
            device_id: self.device_id.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DlnaServer {
    pub udn: String,
    pub location: String,
    pub name: String,
}

impl DlnaServer {
    pub fn source_uri(&self) -> String {
        self.udn.trim().to_ascii_lowercase()
    }

    pub fn config(&self) -> dlna::Config {
        dlna::Config {
            udn: self.udn.clone(),
            location: self.location.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TorrentSource {
    pub info_hash: String,
    pub name: String,
}

impl TorrentSource {
    pub fn source_uri(&self) -> String {
        format!("btih:{}", self.info_hash)
    }

    pub fn config(
        &self,
        host: &std::sync::Arc<crate::servers::torrent::TorrentHost>,
    ) -> crate::servers::torrent::Config {
        crate::servers::torrent::Config {
            info_hash: self.info_hash.clone(),
            host: host.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TorrentUpload {
    #[default]
    WhileActive,
    Limited,
    Off,
}

pub const TORRENT_UPLOAD_LIMIT_KIB: u32 = 128;

impl TorrentUpload {
    pub const ALL: [TorrentUpload; 3] = [
        TorrentUpload::WhileActive,
        TorrentUpload::Limited,
        TorrentUpload::Off,
    ];

    pub fn engine(self) -> torrent::Upload {
        match self {
            TorrentUpload::WhileActive => torrent::Upload::WhileActive,
            TorrentUpload::Limited => torrent::Upload::Limited(
                std::num::NonZeroU32::new(TORRENT_UPLOAD_LIMIT_KIB).unwrap(),
            ),
            TorrentUpload::Off => torrent::Upload::Off,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserSettings {
    #[serde(default)]
    pub theme: ThemeChoice,
    #[serde(default)]
    pub dynamic_theme: bool,
    #[serde(default)]
    pub language: LangChoice,
    #[serde(default)]
    pub music_folders: Vec<PathBuf>,
    #[serde(default = "default_volume")]
    pub volume: f32,
    #[serde(default)]
    pub playback: PlaybackState,
    #[serde(default)]
    pub show_hog_button: bool,
    #[serde(default)]
    pub native_rate_mode: bool,
    #[serde(default = "default_true")]
    pub show_bit_perfect_indicator: bool,
    #[serde(default)]
    pub show_device_picker: bool,
    #[serde(default = "default_true")]
    pub show_repeat_shuffle: bool,
    #[serde(default = "default_true")]
    pub show_time_labels: bool,
    #[serde(default)]
    pub now_playing_details: NowPlayingDetails,
    #[serde(default = "default_true")]
    pub liked_enabled: bool,
    #[serde(default = "default_true")]
    pub playlists_enabled: bool,
    #[serde(default)]
    pub folder_playlists: bool,
    #[serde(default)]
    pub genres_enabled: bool,
    #[serde(default)]
    pub genres_sort: music_library::GenreSort,
    #[serde(default)]
    pub genres_sort_desc: bool,
    #[serde(default = "default_true")]
    pub playlists_show_artist: bool,
    #[serde(default)]
    pub playlists_show_album: bool,
    #[serde(default)]
    pub playlists_show_year: bool,
    #[serde(default = "default_true")]
    pub playlists_show_unavailable: bool,
    #[serde(default)]
    pub tools_enabled: bool,
    #[serde(default)]
    pub volume_normalization: bool,
    #[serde(default = "default_true")]
    pub show_track_duration: bool,
    #[serde(default = "default_true")]
    pub show_queue_actions: bool,
    #[serde(default = "default_true")]
    pub show_queue_artist: bool,
    #[serde(default = "default_true")]
    pub cover_show_artist: bool,
    #[serde(default = "default_true")]
    pub cover_show_progress: bool,
    #[serde(default = "default_true")]
    pub cover_show_controls: bool,
    #[serde(default)]
    pub full_screen_mode: FullScreenMode,
    #[serde(default)]
    pub spectrum_visible: bool,
    #[serde(default)]
    pub spectrum_style: SpectrumStyle,
    #[serde(default)]
    pub spectrum_tilt: SpectrumTilt,
    #[serde(default)]
    pub spectrum_smoothing: SpectrumSmoothing,
    #[serde(default)]
    pub spectrum_frame_rate: SpectrumFrameRate,
    #[serde(default = "default_true")]
    pub cover_snow: bool,
    #[serde(default = "default_true")]
    pub header_in_title_bar: bool,
    #[serde(default)]
    pub blur_background: BlurBackground,
    #[serde(default = "default_blur_intensity")]
    pub blur_intensity: f32,
    #[serde(default = "default_blur_interface_opacity")]
    pub blur_interface_opacity: f32,
    #[serde(default)]
    pub window_blur: bool,
    #[serde(default = "default_window_blur_opacity")]
    pub window_blur_opacity: f32,
    #[serde(default)]
    pub queue_deduplication: bool,
    #[serde(default)]
    pub tag_editor_enabled: bool,
    #[serde(default)]
    pub similar_tracks_enabled: bool,
    #[serde(default)]
    pub similar_familiarity: Familiarity,
    #[serde(default = "default_true")]
    pub similar_autoplay: bool,
    #[serde(default)]
    pub sound_genres_shown: bool,
    #[serde(default = "default_true")]
    pub albums_show_year: bool,
    #[serde(default = "default_true")]
    pub albums_show_genre: bool,
    #[serde(default)]
    pub albums_artist_display: AlbumsArtistDisplay,
    #[serde(default = "default_true")]
    pub albums_show_artist: bool,
    #[serde(default)]
    pub albums_layout: LibraryLayout,
    #[serde(default)]
    pub albums_sort: AlbumsSort,
    #[serde(default)]
    pub albums_sort_desc: bool,
    #[serde(default)]
    pub albums_grouped: bool,
    #[serde(default)]
    pub artists_grouping: music_library::ArtistGrouping,
    #[serde(default)]
    pub artists_sort: ArtistsSort,
    #[serde(default)]
    pub artists_sort_desc: bool,
    #[serde(default)]
    pub artists_grouped: bool,
    #[serde(default)]
    pub artists_picture: ArtistPicture,
    #[serde(default = "default_list_layout")]
    pub artists_layout: LibraryLayout,
    #[serde(default = "default_true")]
    pub auto_update: bool,
    #[serde(default)]
    pub close_to_tray: bool,
    #[serde(default = "default_true")]
    pub mini_player_on_top: bool,
    #[serde(default = "default_true")]
    pub lyrics_from_internet: bool,
    #[serde(default, alias = "lyrics_prefer_lrclib")]
    pub lyrics_prefer_web: bool,
    #[serde(default = "default_true")]
    pub artist_info_from_internet: bool,
    #[serde(default)]
    pub remote_enabled: bool,
    #[serde(default = "default_remote_port")]
    pub remote_port: u16,
    #[serde(default)]
    pub scrobble: ScrobbleSettings,
    #[serde(default)]
    pub subsonic_servers: Vec<SubsonicServer>,
    #[serde(default)]
    pub jellyfin_servers: Vec<JellyfinServer>,
    #[serde(default)]
    pub dlna_servers: Vec<DlnaServer>,
    #[serde(default)]
    pub torrent_sources: Vec<TorrentSource>,
    #[serde(default)]
    pub torrent_upload: TorrentUpload,
    #[serde(default)]
    pub torrents_enabled: bool,
    #[serde(default = "default_network_cache_gb")]
    pub network_cache_gb: u32,
    #[serde(default, rename = "lastfm_enabled", skip_serializing)]
    legacy_lastfm_enabled: Option<bool>,
    #[serde(default, rename = "lastfm_session", skip_serializing)]
    legacy_lastfm_session: Option<scrobble::Session>,
    #[serde(default)]
    pub discord_enabled: bool,
    #[serde(default = "default_true")]
    pub cast_enabled: bool,
    #[serde(default = "default_true")]
    pub cast_device_volume: bool,
    #[serde(default)]
    pub font_scale: FontScale,
    #[serde(default = "default_lyrics_font_size")]
    pub lyrics_font_size: f32,
    #[serde(default = "default_true")]
    pub lyrics_karaoke_fill: bool,
    #[serde(default = "default_true")]
    pub lyrics_dim_inactive: bool,
    #[serde(default)]
    pub lyrics_blur: bool,
    #[serde(default = "default_true")]
    pub lyrics_wave: bool,
    #[serde(default = "default_true")]
    pub lyrics_bold: bool,
    #[serde(default)]
    pub lyrics_italic: bool,
    #[serde(default)]
    pub onboarding_complete: bool,
    #[serde(default)]
    pub sleep_timer: SleepTimerSettings,
    #[serde(default)]
    pub equalizer: EqualizerSettings,
    #[serde(default)]
    window: RefCell<Option<WindowPlacement>>,
    #[serde(default)]
    mini_window: RefCell<Option<WindowPlacement>>,
}

impl Default for UserSettings {
    fn default() -> Self {
        Self {
            theme: ThemeChoice::default(),
            dynamic_theme: false,
            language: LangChoice::default(),
            music_folders: Vec::new(),
            volume: 1.0,
            playback: PlaybackState::default(),
            show_hog_button: false,
            native_rate_mode: false,
            show_bit_perfect_indicator: true,
            show_device_picker: false,
            show_repeat_shuffle: true,
            show_time_labels: true,
            now_playing_details: NowPlayingDetails::default(),
            liked_enabled: true,
            playlists_enabled: true,
            folder_playlists: false,
            genres_enabled: false,
            genres_sort: music_library::GenreSort::default(),
            genres_sort_desc: false,
            playlists_show_artist: true,
            playlists_show_album: false,
            playlists_show_year: false,
            playlists_show_unavailable: true,
            tools_enabled: true,
            volume_normalization: false,
            show_track_duration: true,
            show_queue_actions: true,
            show_queue_artist: true,
            cover_show_artist: true,
            cover_show_progress: true,
            cover_show_controls: true,
            full_screen_mode: FullScreenMode::default(),
            spectrum_visible: false,
            spectrum_style: SpectrumStyle::default(),
            spectrum_tilt: SpectrumTilt::default(),
            spectrum_smoothing: SpectrumSmoothing::default(),
            spectrum_frame_rate: SpectrumFrameRate::default(),
            cover_snow: true,
            header_in_title_bar: true,
            blur_background: BlurBackground::default(),
            blur_intensity: BLUR_INTENSITY_DEFAULT,
            blur_interface_opacity: BLUR_INTERFACE_OPACITY_DEFAULT,
            window_blur: false,
            window_blur_opacity: WINDOW_BLUR_OPACITY_DEFAULT,
            queue_deduplication: false,
            tag_editor_enabled: false,
            similar_tracks_enabled: false,
            similar_familiarity: Familiarity::default(),
            similar_autoplay: true,
            sound_genres_shown: false,
            albums_show_year: true,
            albums_show_genre: true,
            albums_artist_display: AlbumsArtistDisplay::default(),
            albums_show_artist: true,
            albums_layout: LibraryLayout::default(),
            albums_sort: AlbumsSort::default(),
            albums_sort_desc: false,
            albums_grouped: false,
            artists_grouping: music_library::ArtistGrouping::default(),
            artists_sort: ArtistsSort::default(),
            artists_sort_desc: false,
            artists_grouped: false,
            artists_picture: ArtistPicture::default(),
            artists_layout: LibraryLayout::List,
            auto_update: true,
            close_to_tray: false,
            mini_player_on_top: true,
            lyrics_from_internet: true,
            lyrics_prefer_web: false,
            artist_info_from_internet: true,
            remote_enabled: false,
            remote_port: pawse_remote::DEFAULT_PORT,
            scrobble: ScrobbleSettings::default(),
            subsonic_servers: Vec::new(),
            jellyfin_servers: Vec::new(),
            dlna_servers: Vec::new(),
            torrent_sources: Vec::new(),
            torrent_upload: TorrentUpload::default(),
            torrents_enabled: false,
            legacy_lastfm_enabled: None,
            legacy_lastfm_session: None,
            discord_enabled: false,
            cast_enabled: true,
            cast_device_volume: true,
            font_scale: FontScale::default(),
            lyrics_font_size: LYRICS_FONT_SIZE_DEFAULT,
            lyrics_karaoke_fill: true,
            lyrics_dim_inactive: true,
            lyrics_blur: false,
            lyrics_wave: true,
            lyrics_bold: true,
            lyrics_italic: false,
            onboarding_complete: false,
            network_cache_gb: default_network_cache_gb(),
            sleep_timer: SleepTimerSettings::default(),
            equalizer: EqualizerSettings::default(),
            window: RefCell::new(None),
            mini_window: RefCell::new(None),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EqualizerSettings {
    pub enabled: bool,
    pub bands: Vec<equalizer::Band>,
    pub source: Option<String>,
    pub profile: Option<String>,
}

impl EqualizerSettings {
    pub fn active_bands(&self) -> Option<Vec<equalizer::Band>> {
        self.enabled.then(|| self.bands.clone())
    }
}

pub const SLEEP_TIMER_DURATIONS: [u32; 6] = [15, 30, 45, 60, 90, 120];
pub const SLEEP_TIMER_MAX_MIN: u32 = 12 * 60;
pub const SLEEP_TIMER_FADE_STEPS: [u32; 26] = [
    5, 10, 15, 20, 25, 30, 40, 50, 60, 75, 90, 120, 180, 240, 300, 360, 480, 600, 720, 900, 1200,
    1500, 1800, 2400, 3000, 3600,
];

pub fn sleep_timer_fade_step(secs: u32) -> usize {
    SLEEP_TIMER_FADE_STEPS
        .iter()
        .enumerate()
        .min_by_key(|(_, step)| step.abs_diff(secs))
        .map_or(0, |(ix, _)| ix)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SleepTimerSettings {
    pub fade_out: bool,
    pub fade_secs: u32,
    pub auto: bool,
    pub auto_from_min: u16,
    pub auto_until_min: u16,
    pub auto_duration_min: u32,
}

impl Default for SleepTimerSettings {
    fn default() -> Self {
        Self {
            fade_out: true,
            fade_secs: 30,
            auto: false,
            auto_from_min: 23 * 60,
            auto_until_min: 6 * 60,
            auto_duration_min: 30,
        }
    }
}

impl SleepTimerSettings {
    fn sanitized(mut self) -> Self {
        let default = Self::default();
        if self.auto_from_min >= 24 * 60 {
            self.auto_from_min = default.auto_from_min;
        }
        if self.auto_until_min >= 24 * 60 {
            self.auto_until_min = default.auto_until_min;
        }
        if self.auto_duration_min == 0 {
            self.auto_duration_min = default.auto_duration_min;
        }
        self.auto_duration_min = self.auto_duration_min.min(SLEEP_TIMER_MAX_MIN);
        self.fade_secs = SLEEP_TIMER_FADE_STEPS[sleep_timer_fade_step(self.fade_secs)];
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceState {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, with = "sealed_session")]
    pub session: Option<scrobble::Session>,
    #[serde(default = "default_true")]
    pub send_loves: bool,
}

impl Default for ServiceState {
    fn default() -> Self {
        Self {
            enabled: true,
            session: None,
            send_loves: true,
        }
    }
}

mod sealed_session {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    struct Stored {
        #[serde(with = "secret_store::serde_string")]
        key: String,
        name: String,
    }

    pub fn serialize<S: Serializer>(
        session: &Option<scrobble::Session>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        session
            .as_ref()
            .map(|session| Stored {
                key: session.key.clone(),
                name: session.name.clone(),
            })
            .serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<scrobble::Session>, D::Error> {
        Ok(
            Option::<Stored>::deserialize(deserializer)?.map(|stored| scrobble::Session {
                key: stored.key,
                name: stored.name,
            }),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListenBrainzState {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, with = "secret_store::serde_string")]
    pub token: String,
    #[serde(default)]
    pub user: String,
    #[serde(default = "default_listenbrainz_root")]
    pub api_root: String,
}

impl Default for ListenBrainzState {
    fn default() -> Self {
        Self {
            enabled: true,
            token: String::new(),
            user: String::new(),
            api_root: default_listenbrainz_root(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CsvLogState {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrobbleSettings {
    #[serde(default)]
    pub lastfm: ServiceState,
    #[serde(default)]
    pub librefm: ServiceState,
    #[serde(default)]
    pub listenbrainz: ListenBrainzState,
    #[serde(default)]
    pub csv_log: CsvLogState,
    #[serde(default = "default_true")]
    pub first_artist_only: bool,
    #[serde(default)]
    pub servers: std::collections::BTreeMap<String, ServerReporting>,
    #[serde(default)]
    pub rewrite: scrobble::RewriteConfig,
}

impl Default for ScrobbleSettings {
    fn default() -> Self {
        Self {
            lastfm: ServiceState::default(),
            librefm: ServiceState::default(),
            listenbrainz: ListenBrainzState::default(),
            csv_log: CsvLogState::default(),
            first_artist_only: true,
            servers: std::collections::BTreeMap::new(),
            rewrite: scrobble::RewriteConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ServerReporting {
    #[serde(default)]
    pub plays: bool,
    #[serde(default)]
    pub likes: bool,
}

impl ScrobbleSettings {
    pub fn server(&self, key: &str) -> ServerReporting {
        self.servers.get(key).copied().unwrap_or_default()
    }

    pub fn server_mut(&mut self, key: &str) -> &mut ServerReporting {
        self.servers.entry(key.to_string()).or_default()
    }
}

fn default_listenbrainz_root() -> String {
    scrobble::LISTENBRAINZ_ROOT.to_string()
}

fn migrate_torrents(settings: &mut UserSettings) {
    if !settings.torrent_sources.is_empty() {
        settings.torrents_enabled = true;
    }
}

fn migrate_albums_artist(settings: &mut UserSettings) {
    if settings.albums_artist_display == AlbumsArtistDisplay::Hidden {
        settings.albums_artist_display = AlbumsArtistDisplay::Inline;
        settings.albums_show_artist = settings.albums_layout == LibraryLayout::Grid;
    }
}

fn migrate_scrobble(settings: &mut UserSettings) {
    let legacy_enabled = settings.legacy_lastfm_enabled.take();
    let legacy_session = settings.legacy_lastfm_session.take();
    if settings.scrobble.lastfm.session.is_some() {
        return;
    }
    if let Some(enabled) = legacy_enabled {
        settings.scrobble.lastfm.enabled = enabled;
    }
    settings.scrobble.lastfm.session = legacy_session;
}

pub struct SettingsStore {
    pub settings: UserSettings,
    path: PathBuf,
    save_tx: Option<flume::Sender<UserSettings>>,
}

impl Global for SettingsStore {}

fn parse_settings(text: &str) -> UserSettings {
    match serde_json::from_str(text) {
        Ok(settings) => settings,
        Err(e) => {
            log::warn!("settings: {e}; keeping the keys that read");
            salvage_settings(text)
        }
    }
}

fn salvage_settings(text: &str) -> UserSettings {
    let Ok(serde_json::Value::Object(file)) = serde_json::from_str(text) else {
        return UserSettings::default();
    };
    let mut kept = serde_json::Value::Object(serde_json::Map::new());
    for (key, value) in file {
        kept[key.as_str()] = value;
        if UserSettings::deserialize(&kept).is_err() {
            log::warn!("settings: `{key}` does not read, using its default");
            if let Some(map) = kept.as_object_mut() {
                map.remove(&key);
            }
        }
    }
    UserSettings::deserialize(&kept).unwrap_or_default()
}

fn write_settings(path: &Path, settings: &UserSettings) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(settings)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, &json)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

impl SettingsStore {
    pub fn load() -> Self {
        let secrets_dir = dirs::data_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("pawse");
        secret_store::init(&secrets_dir);
        Self::load_from(Self::default_path())
    }

    pub fn load_from(path: PathBuf) -> Self {
        let (mut settings, reseal) = match std::fs::read_to_string(&path) {
            Ok(text) => {
                match secret_store::watch_reseal(|| serde_json::from_str::<UserSettings>(&text)) {
                    (Ok(settings), reseal) => {
                        let legacy = settings.legacy_lastfm_session.is_some();
                        (settings, reseal || legacy)
                    }
                    (Err(_), _) => (parse_settings(&text), false),
                }
            }
            Err(_) => (UserSettings::default(), false),
        };
        migrate_scrobble(&mut settings);
        migrate_torrents(&mut settings);
        migrate_albums_artist(&mut settings);
        settings.equalizer.bands.truncate(equalizer::MAX_BANDS);
        if reseal && let Err(e) = write_settings(&path, &settings) {
            log::warn!("settings: could not seal the stored secrets: {e}");
        }
        Self {
            settings,
            path,
            save_tx: None,
        }
    }

    pub fn start_background_writer(&mut self, executor: BackgroundExecutor) {
        let (tx, rx) = flume::unbounded::<UserSettings>();
        self.save_tx = Some(tx);
        let path = self.path.clone();
        executor
            .spawn(async move {
                while let Ok(mut latest) = rx.recv_async().await {
                    while let Ok(newer) = rx.try_recv() {
                        latest = newer;
                    }
                    if let Err(e) = write_settings(&path, &latest) {
                        log::error!("settings: background save failed: {e}");
                    }
                }
            })
            .detach();
    }

    fn default_path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| {
                log::warn!("settings: config dir unavailable, using current directory");
                PathBuf::from(".")
            })
            .join("pawse")
            .join("settings.json")
    }

    pub fn save(&self) -> anyhow::Result<()> {
        match &self.save_tx {
            Some(tx) => {
                let _ = tx.send(self.settings.clone());
                Ok(())
            }
            None => write_settings(&self.path, &self.settings),
        }
    }

    pub fn save_playback_blocking(&mut self, playback: PlaybackState) -> anyhow::Result<()> {
        self.settings.playback = playback;
        self.save_tx = None;
        write_settings(&self.path, &self.settings)
    }

    pub fn theme(&self) -> ThemeChoice {
        self.settings.theme.clone()
    }

    pub fn set_theme(&mut self, theme: ThemeChoice) -> anyhow::Result<()> {
        self.settings.theme = theme;
        self.save()
    }

    pub fn dynamic_theme(&self) -> bool {
        self.settings.dynamic_theme
    }

    pub fn set_dynamic_theme(&mut self, enabled: bool) -> anyhow::Result<()> {
        self.settings.dynamic_theme = enabled;
        self.save()
    }

    pub fn language(&self) -> LangChoice {
        self.settings.language.clone()
    }

    pub fn set_language(&mut self, language: LangChoice) -> anyhow::Result<()> {
        self.settings.language = language;
        self.save()
    }

    pub fn music_folders(&self) -> &[PathBuf] {
        &self.settings.music_folders
    }

    pub fn add_music_folder(&mut self, path: PathBuf) -> anyhow::Result<()> {
        if self.settings.music_folders.iter().any(|p| p == &path) {
            return Ok(());
        }
        self.settings.music_folders.push(path);
        self.save()
    }

    pub fn remove_music_folder(&mut self, path: &Path) -> anyhow::Result<()> {
        let before = self.settings.music_folders.len();
        self.settings.music_folders.retain(|p| p.as_path() != path);
        if self.settings.music_folders.len() == before {
            return Ok(());
        }
        self.save()
    }

    pub fn network_cache_bytes(&self) -> u64 {
        u64::from(self.settings.network_cache_gb.max(1)) * 1024 * 1024 * 1024
    }

    pub fn network_cache_gb(&self) -> u32 {
        self.settings.network_cache_gb
    }

    pub fn set_network_cache_gb(&mut self, gb: u32) -> anyhow::Result<()> {
        self.settings.network_cache_gb = gb;
        self.save()
    }

    pub fn subsonic_servers(&self) -> &[SubsonicServer] {
        &self.settings.subsonic_servers
    }

    pub fn add_subsonic_server(&mut self, server: SubsonicServer) -> anyhow::Result<()> {
        let uri = server.source_uri();
        self.settings
            .subsonic_servers
            .retain(|existing| existing.source_uri() != uri);
        self.settings.subsonic_servers.push(server);
        self.save()
    }

    pub fn remove_subsonic_server(&mut self, uri: &str) -> anyhow::Result<()> {
        let before = self.settings.subsonic_servers.len();
        self.settings
            .subsonic_servers
            .retain(|server| server.source_uri() != uri);
        if self.settings.subsonic_servers.len() == before {
            return Ok(());
        }
        self.save()
    }

    pub fn jellyfin_servers(&self) -> &[JellyfinServer] {
        &self.settings.jellyfin_servers
    }

    pub fn add_jellyfin_server(&mut self, server: JellyfinServer) -> anyhow::Result<()> {
        let uri = server.source_uri();
        self.settings
            .jellyfin_servers
            .retain(|existing| existing.source_uri() != uri);
        self.settings.jellyfin_servers.push(server);
        self.save()
    }

    pub fn remove_jellyfin_server(&mut self, uri: &str) -> anyhow::Result<()> {
        let before = self.settings.jellyfin_servers.len();
        self.settings
            .jellyfin_servers
            .retain(|server| server.source_uri() != uri);
        if self.settings.jellyfin_servers.len() == before {
            return Ok(());
        }
        self.save()
    }

    pub fn dlna_servers(&self) -> &[DlnaServer] {
        &self.settings.dlna_servers
    }

    pub fn add_dlna_server(&mut self, server: DlnaServer) -> anyhow::Result<()> {
        let uri = server.source_uri();
        self.settings
            .dlna_servers
            .retain(|existing| existing.source_uri() != uri);
        self.settings.dlna_servers.push(server);
        self.save()
    }

    pub fn update_server(&mut self, config: &crate::servers::RemoteConfig) -> anyhow::Result<bool> {
        match config {
            crate::servers::RemoteConfig::Dlna(config) => {
                let Some(server) = self
                    .settings
                    .dlna_servers
                    .iter_mut()
                    .find(|server| server.udn.eq_ignore_ascii_case(&config.udn))
                else {
                    return Ok(false);
                };
                if server.location == config.location {
                    return Ok(false);
                }
                server.location = config.location.clone();
                self.save()?;
                Ok(true)
            }
            crate::servers::RemoteConfig::Subsonic(_)
            | crate::servers::RemoteConfig::Jellyfin(_)
            | crate::servers::RemoteConfig::Torrent(_) => Ok(false),
        }
    }

    pub fn remove_dlna_server(&mut self, uri: &str) -> anyhow::Result<()> {
        let before = self.settings.dlna_servers.len();
        self.settings
            .dlna_servers
            .retain(|server| server.source_uri() != uri);
        if self.settings.dlna_servers.len() == before {
            return Ok(());
        }
        self.save()
    }

    pub fn torrent_sources(&self) -> &[TorrentSource] {
        &self.settings.torrent_sources
    }

    pub fn add_torrent_source(&mut self, source: TorrentSource) -> anyhow::Result<()> {
        self.settings
            .torrent_sources
            .retain(|existing| existing.info_hash != source.info_hash);
        self.settings.torrent_sources.push(source);
        self.save()
    }

    pub fn remove_torrent_source(&mut self, uri: &str) -> anyhow::Result<()> {
        let before = self.settings.torrent_sources.len();
        self.settings
            .torrent_sources
            .retain(|source| source.source_uri() != uri);
        if self.settings.torrent_sources.len() == before {
            return Ok(());
        }
        self.save()
    }

    pub fn torrents_enabled(&self) -> bool {
        self.settings.torrents_enabled
    }

    pub fn enable_torrents(&mut self) -> anyhow::Result<()> {
        self.settings.torrents_enabled = true;
        self.save()
    }

    pub fn torrent_upload(&self) -> TorrentUpload {
        self.settings.torrent_upload
    }

    pub fn set_torrent_upload(&mut self, upload: TorrentUpload) -> anyhow::Result<()> {
        self.settings.torrent_upload = upload;
        self.save()
    }

    pub fn remove_server(
        &mut self,
        kind: crate::servers::ServerKind,
        uri: &str,
    ) -> anyhow::Result<()> {
        match kind {
            crate::servers::ServerKind::Subsonic => self.remove_subsonic_server(uri),
            crate::servers::ServerKind::Jellyfin => self.remove_jellyfin_server(uri),
            crate::servers::ServerKind::Dlna => self.remove_dlna_server(uri),
            crate::servers::ServerKind::Torrent => self.remove_torrent_source(uri),
        }
    }

    pub fn playback(&self) -> &PlaybackState {
        &self.settings.playback
    }

    pub fn set_playback(&mut self, state: PlaybackState) -> anyhow::Result<()> {
        self.settings.playback = state;
        self.save()
    }

    pub fn window_placement(&self) -> Option<WindowPlacement> {
        self.settings.window.borrow().clone()
    }

    pub fn remember_window_placement(&self, placement: WindowPlacement) {
        self.settings.window.replace(Some(placement));
    }

    pub fn mini_window_placement(&self) -> Option<WindowPlacement> {
        self.settings.mini_window.borrow().clone()
    }

    pub fn remember_mini_window_placement(&self, placement: WindowPlacement) {
        self.settings.mini_window.replace(Some(placement));
    }

    pub fn volume(&self) -> f32 {
        self.settings.volume
    }

    pub fn set_volume(&mut self, volume: f32) -> anyhow::Result<()> {
        self.settings.volume = volume;
        self.save()
    }

    pub fn show_hog_button(&self) -> bool {
        self.settings.show_hog_button
    }

    pub fn set_show_hog_button(&mut self, show: bool) -> anyhow::Result<()> {
        self.settings.show_hog_button = show;
        self.save()
    }

    pub fn native_rate_mode(&self) -> bool {
        self.settings.native_rate_mode
    }

    pub fn set_native_rate_mode(&mut self, on: bool) -> anyhow::Result<()> {
        self.settings.native_rate_mode = on;
        self.save()
    }

    pub fn show_bit_perfect_indicator(&self) -> bool {
        self.settings.show_bit_perfect_indicator
    }

    pub fn set_show_bit_perfect_indicator(&mut self, show: bool) -> anyhow::Result<()> {
        self.settings.show_bit_perfect_indicator = show;
        self.save()
    }

    pub fn show_device_picker(&self) -> bool {
        self.settings.show_device_picker
    }

    pub fn set_show_device_picker(&mut self, show: bool) -> anyhow::Result<()> {
        self.settings.show_device_picker = show;
        self.save()
    }

    pub fn auto_update(&self) -> bool {
        self.settings.auto_update
    }

    pub fn set_auto_update(&mut self, enabled: bool) -> anyhow::Result<()> {
        self.settings.auto_update = enabled;
        self.save()
    }

    pub fn close_to_tray(&self) -> bool {
        self.settings.close_to_tray
    }

    pub fn set_close_to_tray(&mut self, enabled: bool) -> anyhow::Result<()> {
        self.settings.close_to_tray = enabled;
        self.save()
    }

    pub fn mini_player_on_top(&self) -> bool {
        self.settings.mini_player_on_top
    }

    pub fn set_mini_player_on_top(&mut self, enabled: bool) -> anyhow::Result<()> {
        self.settings.mini_player_on_top = enabled;
        self.save()
    }

    pub fn lyrics_from_internet(&self) -> bool {
        self.settings.lyrics_from_internet
    }

    pub fn set_lyrics_from_internet(&mut self, enabled: bool) -> anyhow::Result<()> {
        self.settings.lyrics_from_internet = enabled;
        self.save()
    }

    pub fn artist_info_from_internet(&self) -> bool {
        self.settings.artist_info_from_internet
    }

    pub fn set_artist_info_from_internet(&mut self, enabled: bool) -> anyhow::Result<()> {
        self.settings.artist_info_from_internet = enabled;
        self.save()
    }

    pub fn lyrics_prefer_web(&self) -> bool {
        self.settings.lyrics_from_internet && self.settings.lyrics_prefer_web
    }

    pub fn lyrics_prefer_web_setting(&self) -> bool {
        self.settings.lyrics_prefer_web
    }

    pub fn set_lyrics_prefer_web(&mut self, enabled: bool) -> anyhow::Result<()> {
        self.settings.lyrics_prefer_web = enabled;
        self.save()
    }

    pub fn remote_enabled(&self) -> bool {
        self.settings.remote_enabled
    }

    pub fn set_remote_enabled(&mut self, enabled: bool) -> anyhow::Result<()> {
        self.settings.remote_enabled = enabled;
        self.save()
    }

    pub fn remote_port(&self) -> u16 {
        self.settings.remote_port
    }

    pub fn set_remote_port(&mut self, port: u16) -> anyhow::Result<()> {
        self.settings.remote_port = port;
        self.save()
    }

    pub fn scrobble(&self) -> &ScrobbleSettings {
        &self.settings.scrobble
    }

    pub fn update_scrobble(
        &mut self,
        edit: impl FnOnce(&mut ScrobbleSettings),
    ) -> anyhow::Result<()> {
        edit(&mut self.settings.scrobble);
        self.save()
    }

    pub fn discord_enabled(&self) -> bool {
        self.settings.discord_enabled
    }

    pub fn set_discord_enabled(&mut self, enabled: bool) -> anyhow::Result<()> {
        self.settings.discord_enabled = enabled;
        self.save()
    }

    pub fn cast_enabled(&self) -> bool {
        self.settings.cast_enabled
    }

    pub fn set_cast_enabled(&mut self, enabled: bool) -> anyhow::Result<()> {
        self.settings.cast_enabled = enabled;
        self.save()
    }

    pub fn cast_device_volume(&self) -> bool {
        self.settings.cast_device_volume
    }

    pub fn set_cast_device_volume(&mut self, enabled: bool) -> anyhow::Result<()> {
        self.settings.cast_device_volume = enabled;
        self.save()
    }

    pub fn show_repeat_shuffle(&self) -> bool {
        self.settings.show_repeat_shuffle
    }

    pub fn set_show_repeat_shuffle(&mut self, show: bool) -> anyhow::Result<()> {
        self.settings.show_repeat_shuffle = show;
        self.save()
    }

    pub fn show_time_labels(&self) -> bool {
        self.settings.show_time_labels
    }

    pub fn set_show_time_labels(&mut self, show: bool) -> anyhow::Result<()> {
        self.settings.show_time_labels = show;
        self.save()
    }

    pub fn liked_enabled(&self) -> bool {
        self.settings.liked_enabled
    }

    pub fn set_liked_enabled(&mut self, enabled: bool) -> anyhow::Result<()> {
        self.settings.liked_enabled = enabled;
        self.save()
    }

    pub fn playlists_enabled(&self) -> bool {
        self.settings.playlists_enabled
    }

    pub fn set_playlists_enabled(&mut self, enabled: bool) -> anyhow::Result<()> {
        self.settings.playlists_enabled = enabled;
        self.save()
    }

    pub fn folder_playlists(&self) -> bool {
        self.settings.folder_playlists
    }

    pub fn set_folder_playlists(&mut self, enabled: bool) -> anyhow::Result<()> {
        self.settings.folder_playlists = enabled;
        self.save()
    }

    pub fn genres_enabled(&self) -> bool {
        self.settings.genres_enabled
    }

    pub fn set_genres_enabled(&mut self, enabled: bool) -> anyhow::Result<()> {
        self.settings.genres_enabled = enabled;
        self.save()
    }

    pub fn genres_sort(&self) -> (music_library::GenreSort, bool) {
        (self.settings.genres_sort, self.settings.genres_sort_desc)
    }

    pub fn set_genres_sort(
        &mut self,
        sort: music_library::GenreSort,
        desc: bool,
    ) -> anyhow::Result<()> {
        self.settings.genres_sort = sort;
        self.settings.genres_sort_desc = desc;
        self.save()
    }

    pub fn playlists_show_artist(&self) -> bool {
        self.settings.playlists_show_artist
    }

    pub fn set_playlists_show_artist(&mut self, show: bool) -> anyhow::Result<()> {
        self.settings.playlists_show_artist = show;
        self.save()
    }

    pub fn playlists_show_album(&self) -> bool {
        self.settings.playlists_show_album
    }

    pub fn set_playlists_show_album(&mut self, show: bool) -> anyhow::Result<()> {
        self.settings.playlists_show_album = show;
        self.save()
    }

    pub fn playlists_show_year(&self) -> bool {
        self.settings.playlists_show_year
    }

    pub fn set_playlists_show_year(&mut self, show: bool) -> anyhow::Result<()> {
        self.settings.playlists_show_year = show;
        self.save()
    }

    pub fn playlists_show_unavailable(&self) -> bool {
        self.settings.playlists_show_unavailable
    }

    pub fn set_playlists_show_unavailable(&mut self, show: bool) -> anyhow::Result<()> {
        self.settings.playlists_show_unavailable = show;
        self.save()
    }

    pub fn sleep_timer(&self) -> SleepTimerSettings {
        self.settings.sleep_timer.sanitized()
    }

    pub fn equalizer(&self) -> &EqualizerSettings {
        &self.settings.equalizer
    }

    pub fn set_equalizer(&mut self, equalizer: EqualizerSettings) -> anyhow::Result<()> {
        self.settings.equalizer = equalizer;
        self.save()
    }

    pub fn set_sleep_timer(&mut self, settings: SleepTimerSettings) -> anyhow::Result<()> {
        self.settings.sleep_timer = settings;
        self.save()
    }

    pub fn tools_enabled(&self) -> bool {
        self.settings.tools_enabled
    }

    pub fn volume_normalization(&self) -> bool {
        self.settings.volume_normalization
    }

    pub fn set_volume_normalization(&mut self, enabled: bool) -> anyhow::Result<()> {
        self.settings.volume_normalization = enabled;
        self.save()
    }

    pub fn set_tools_enabled(&mut self, enabled: bool) -> anyhow::Result<()> {
        self.settings.tools_enabled = enabled;
        self.save()
    }

    pub fn show_track_duration(&self) -> bool {
        self.settings.show_track_duration
    }

    pub fn set_show_track_duration(&mut self, show: bool) -> anyhow::Result<()> {
        self.settings.show_track_duration = show;
        self.save()
    }

    pub fn show_queue_actions(&self) -> bool {
        self.settings.show_queue_actions
    }

    pub fn set_show_queue_actions(&mut self, show: bool) -> anyhow::Result<()> {
        self.settings.show_queue_actions = show;
        self.save()
    }

    pub fn show_queue_artist(&self) -> bool {
        self.settings.show_queue_artist
    }

    pub fn set_show_queue_artist(&mut self, show: bool) -> anyhow::Result<()> {
        self.settings.show_queue_artist = show;
        self.save()
    }

    pub fn cover_show_artist(&self) -> bool {
        self.settings.cover_show_artist
    }

    pub fn set_cover_show_artist(&mut self, show: bool) -> anyhow::Result<()> {
        self.settings.cover_show_artist = show;
        self.save()
    }

    pub fn cover_show_progress(&self) -> bool {
        self.settings.cover_show_progress
    }

    pub fn set_cover_show_progress(&mut self, show: bool) -> anyhow::Result<()> {
        self.settings.cover_show_progress = show;
        self.save()
    }

    pub fn cover_show_controls(&self) -> bool {
        self.settings.cover_show_controls
    }

    pub fn set_cover_show_controls(&mut self, show: bool) -> anyhow::Result<()> {
        self.settings.cover_show_controls = show;
        self.save()
    }

    pub fn full_screen_mode(&self) -> FullScreenMode {
        self.settings.full_screen_mode
    }

    pub fn set_full_screen_mode(&mut self, mode: FullScreenMode) -> anyhow::Result<()> {
        self.settings.full_screen_mode = mode;
        self.save()
    }

    pub fn spectrum_visible(&self) -> bool {
        self.settings.spectrum_visible
    }

    pub fn set_spectrum_visible(&mut self, visible: bool) -> anyhow::Result<()> {
        self.settings.spectrum_visible = visible;
        self.save()
    }

    pub fn cover_snow(&self) -> bool {
        self.settings.cover_snow
    }

    pub fn set_cover_snow(&mut self, on: bool) -> anyhow::Result<()> {
        self.settings.cover_snow = on;
        self.save()
    }

    pub fn spectrum_style(&self) -> SpectrumStyle {
        self.settings.spectrum_style
    }

    pub fn set_spectrum_style(&mut self, style: SpectrumStyle) -> anyhow::Result<()> {
        self.settings.spectrum_style = style;
        self.save()
    }

    pub fn spectrum_tilt(&self) -> SpectrumTilt {
        self.settings.spectrum_tilt
    }

    pub fn set_spectrum_tilt(&mut self, tilt: SpectrumTilt) -> anyhow::Result<()> {
        self.settings.spectrum_tilt = tilt;
        self.save()
    }

    pub fn spectrum_smoothing(&self) -> SpectrumSmoothing {
        self.settings.spectrum_smoothing
    }

    pub fn set_spectrum_smoothing(&mut self, smoothing: SpectrumSmoothing) -> anyhow::Result<()> {
        self.settings.spectrum_smoothing = smoothing;
        self.save()
    }

    pub fn spectrum_frame_rate(&self) -> SpectrumFrameRate {
        self.settings.spectrum_frame_rate
    }

    pub fn set_spectrum_frame_rate(&mut self, rate: SpectrumFrameRate) -> anyhow::Result<()> {
        self.settings.spectrum_frame_rate = rate;
        self.save()
    }

    pub fn header_in_title_bar(&self) -> bool {
        self.settings.header_in_title_bar
    }

    pub fn set_header_in_title_bar(&mut self, on: bool) -> anyhow::Result<()> {
        self.settings.header_in_title_bar = on;
        self.save()
    }

    pub fn blur_background(&self) -> BlurBackground {
        if self.settings.window_blur {
            BlurBackground::Off
        } else {
            self.settings.blur_background
        }
    }

    pub fn set_blur_background(&mut self, mode: BlurBackground) -> anyhow::Result<()> {
        self.settings.blur_background = mode;
        self.settings.window_blur = false;
        self.save()
    }

    pub fn blur_intensity(&self) -> f32 {
        self.settings
            .blur_intensity
            .clamp(BLUR_INTENSITY_MIN, BLUR_INTENSITY_MAX)
    }

    pub fn set_blur_intensity(&mut self, value: f32) -> anyhow::Result<()> {
        self.settings.blur_intensity = value.clamp(BLUR_INTENSITY_MIN, BLUR_INTENSITY_MAX);
        self.save()
    }

    pub fn blur_interface_opacity(&self) -> f32 {
        self.settings
            .blur_interface_opacity
            .clamp(BLUR_INTERFACE_OPACITY_MIN, BLUR_INTERFACE_OPACITY_MAX)
    }

    pub fn set_blur_interface_opacity(&mut self, value: f32) -> anyhow::Result<()> {
        self.settings.blur_interface_opacity =
            value.clamp(BLUR_INTERFACE_OPACITY_MIN, BLUR_INTERFACE_OPACITY_MAX);
        self.save()
    }

    pub fn window_blur(&self) -> bool {
        self.settings.window_blur
    }

    pub fn set_window_blur(&mut self) -> anyhow::Result<()> {
        self.settings.window_blur = true;
        self.save()
    }

    pub fn window_blur_opacity(&self) -> f32 {
        self.settings
            .window_blur_opacity
            .clamp(WINDOW_BLUR_OPACITY_MIN, WINDOW_BLUR_OPACITY_MAX)
    }

    pub fn set_window_blur_opacity(&mut self, value: f32) -> anyhow::Result<()> {
        self.settings.window_blur_opacity =
            value.clamp(WINDOW_BLUR_OPACITY_MIN, WINDOW_BLUR_OPACITY_MAX);
        self.save()
    }

    pub fn queue_deduplication(&self) -> bool {
        self.settings.queue_deduplication
    }

    pub fn set_queue_deduplication(&mut self, value: bool) -> anyhow::Result<()> {
        self.settings.queue_deduplication = value;
        self.save()
    }

    pub fn tag_editor_enabled(&self) -> bool {
        self.settings.tag_editor_enabled
    }

    pub fn set_tag_editor_enabled(&mut self, enabled: bool) -> anyhow::Result<()> {
        self.settings.tag_editor_enabled = enabled;
        self.save()
    }

    pub fn similar_tracks_enabled(&self) -> bool {
        self.settings.similar_tracks_enabled
    }

    pub fn set_similar_tracks_enabled(&mut self, enabled: bool) -> anyhow::Result<()> {
        self.settings.similar_tracks_enabled = enabled;
        self.save()
    }

    pub fn similar_autoplay(&self) -> bool {
        self.settings.similar_autoplay
    }

    pub fn set_similar_autoplay(&mut self, enabled: bool) -> anyhow::Result<()> {
        self.settings.similar_autoplay = enabled;
        self.save()
    }

    pub fn sound_genres_shown(&self) -> bool {
        self.settings.sound_genres_shown
    }

    pub fn set_sound_genres_shown(&mut self, shown: bool) -> anyhow::Result<()> {
        self.settings.sound_genres_shown = shown;
        self.save()
    }

    pub fn similar_familiarity(&self) -> Familiarity {
        self.settings.similar_familiarity
    }

    pub fn set_similar_familiarity(&mut self, familiarity: Familiarity) -> anyhow::Result<()> {
        self.settings.similar_familiarity = familiarity;
        self.save()
    }

    pub fn albums_show_year(&self) -> bool {
        self.settings.albums_show_year
    }

    pub fn set_albums_show_year(&mut self, show: bool) -> anyhow::Result<()> {
        self.settings.albums_show_year = show;
        self.save()
    }

    pub fn albums_show_genre(&self) -> bool {
        self.settings.albums_show_genre
    }

    pub fn set_albums_show_genre(&mut self, show: bool) -> anyhow::Result<()> {
        self.settings.albums_show_genre = show;
        self.save()
    }

    pub fn now_playing_details(&self) -> NowPlayingDetails {
        self.settings.now_playing_details
    }

    pub fn set_now_playing_details(&mut self, details: NowPlayingDetails) -> anyhow::Result<()> {
        self.settings.now_playing_details = details;
        self.save()
    }

    pub fn albums_artist_display(&self) -> AlbumsArtistDisplay {
        self.settings.albums_artist_display
    }

    pub fn set_albums_artist_display(
        &mut self,
        display: AlbumsArtistDisplay,
    ) -> anyhow::Result<()> {
        self.settings.albums_artist_display = display;
        self.save()
    }

    pub fn albums_show_artist(&self) -> bool {
        self.settings.albums_show_artist
    }

    pub fn set_albums_show_artist(&mut self, show: bool) -> anyhow::Result<()> {
        self.settings.albums_show_artist = show;
        self.save()
    }

    pub fn albums_layout(&self) -> LibraryLayout {
        self.settings.albums_layout
    }

    pub fn set_albums_layout(&mut self, layout: LibraryLayout) -> anyhow::Result<()> {
        self.settings.albums_layout = layout;
        self.save()
    }

    pub fn albums_sort(&self) -> (AlbumsSort, bool) {
        (self.settings.albums_sort, self.settings.albums_sort_desc)
    }

    pub fn set_albums_sort(&mut self, sort: AlbumsSort, desc: bool) -> anyhow::Result<()> {
        self.settings.albums_sort = sort;
        self.settings.albums_sort_desc = desc;
        self.save()
    }

    pub fn albums_grouped(&self) -> bool {
        self.settings.albums_grouped
    }

    pub fn set_albums_grouped(&mut self, grouped: bool) -> anyhow::Result<()> {
        self.settings.albums_grouped = grouped;
        self.save()
    }

    pub fn artists_grouping(&self) -> music_library::ArtistGrouping {
        self.settings.artists_grouping
    }

    pub fn set_artists_grouping(
        &mut self,
        grouping: music_library::ArtistGrouping,
    ) -> anyhow::Result<()> {
        self.settings.artists_grouping = grouping;
        self.save()
    }

    pub fn artists_sort(&self) -> (ArtistsSort, bool) {
        (self.settings.artists_sort, self.settings.artists_sort_desc)
    }

    pub fn set_artists_sort(&mut self, sort: ArtistsSort, desc: bool) -> anyhow::Result<()> {
        self.settings.artists_sort = sort;
        self.settings.artists_sort_desc = desc;
        self.save()
    }

    pub fn artists_grouped(&self) -> bool {
        self.settings.artists_grouped
    }

    pub fn set_artists_grouped(&mut self, grouped: bool) -> anyhow::Result<()> {
        self.settings.artists_grouped = grouped;
        self.save()
    }

    pub fn artists_picture(&self) -> ArtistPicture {
        self.settings.artists_picture
    }

    pub fn set_artists_picture(&mut self, picture: ArtistPicture) -> anyhow::Result<()> {
        self.settings.artists_picture = picture;
        self.save()
    }

    pub fn artists_layout(&self) -> LibraryLayout {
        self.settings.artists_layout
    }

    pub fn set_artists_layout(&mut self, layout: LibraryLayout) -> anyhow::Result<()> {
        self.settings.artists_layout = layout;
        self.save()
    }

    pub fn artists_show_photos(&self) -> bool {
        self.settings.artist_info_from_internet
            && self.settings.artists_picture == ArtistPicture::Photo
    }

    pub fn font_scale(&self) -> FontScale {
        self.settings.font_scale
    }

    pub fn set_font_scale(&mut self, scale: FontScale) -> anyhow::Result<()> {
        self.settings.font_scale = scale;
        self.save()
    }

    pub fn lyrics_font_size(&self) -> f32 {
        self.settings
            .lyrics_font_size
            .clamp(LYRICS_FONT_SIZE_MIN, LYRICS_FONT_SIZE_MAX)
    }

    pub fn set_lyrics_font_size(&mut self, size: f32) -> anyhow::Result<()> {
        self.settings.lyrics_font_size = size.clamp(LYRICS_FONT_SIZE_MIN, LYRICS_FONT_SIZE_MAX);
        self.save()
    }

    pub fn lyrics_karaoke_fill(&self) -> bool {
        self.settings.lyrics_karaoke_fill
    }

    pub fn set_lyrics_karaoke_fill(&mut self, enabled: bool) -> anyhow::Result<()> {
        self.settings.lyrics_karaoke_fill = enabled;
        self.save()
    }

    pub fn lyrics_dim_inactive(&self) -> bool {
        self.settings.lyrics_dim_inactive
    }

    pub fn set_lyrics_dim_inactive(&mut self, enabled: bool) -> anyhow::Result<()> {
        self.settings.lyrics_dim_inactive = enabled;
        self.save()
    }

    pub fn lyrics_blur(&self) -> bool {
        self.settings.lyrics_blur
    }

    pub fn set_lyrics_blur(&mut self, enabled: bool) -> anyhow::Result<()> {
        self.settings.lyrics_blur = enabled;
        self.save()
    }

    pub fn lyrics_wave(&self) -> bool {
        self.settings.lyrics_wave
    }

    pub fn set_lyrics_wave(&mut self, enabled: bool) -> anyhow::Result<()> {
        self.settings.lyrics_wave = enabled;
        self.save()
    }

    pub fn lyrics_bold(&self) -> bool {
        self.settings.lyrics_bold
    }

    pub fn lyrics_italic(&self) -> bool {
        self.settings.lyrics_italic
    }

    pub fn set_lyrics_style(&mut self, bold: bool, italic: bool) -> anyhow::Result<()> {
        self.settings.lyrics_bold = bold;
        self.settings.lyrics_italic = italic;
        self.save()
    }

    pub fn onboarding_complete(&self) -> bool {
        self.settings.onboarding_complete
    }

    pub fn set_onboarding_complete(&mut self, complete: bool) -> anyhow::Result<()> {
        self.settings.onboarding_complete = complete;
        self.save()
    }
}

/// Multiplier for chrome sized in raw pixels (bar heights, icon hitboxes,
/// cover art) so it tracks the [`FontScale`] the rem-relative text already follows.
pub fn ui_scale(cx: &App) -> f32 {
    cx.global::<SettingsStore>().font_scale().ui_scale()
}

/// Set the UI base font size (the rem unit) from a [`FontScale`]. `Root::render`
/// reapplies `cx.theme().font_size` as the window rem size every frame, so this
/// rescales every rem-relative text size across the app.
pub fn apply_font_scale(scale: FontScale, cx: &mut App) {
    Theme::global_mut(cx).font_size = scale.px();
}

fn reassert_font_scale(cx: &mut App) {
    if cx.has_global::<SettingsStore>() {
        apply_font_scale(cx.global::<SettingsStore>().font_scale(), cx);
    }
}

/// Apply a theme choice to the UI without saving to disk. Used for live preview.
pub fn apply_theme(choice: &ThemeChoice, cx: &mut App) {
    match choice {
        ThemeChoice::System => Theme::sync_system_appearance(None, cx),
        ThemeChoice::Named(name) => apply_named_theme(name, cx),
    }
    Theme::global_mut(cx).scrollbar_mode = ScrollbarMode::Scrolling;
    reassert_font_scale(cx);
}

pub fn apply_startup_theme(store: &SettingsStore, cx: &mut App) {
    let t = store.theme();
    apply_theme(&t, cx);
    apply_font_scale(store.font_scale(), cx);
}

/// Apply a theme by name from `ThemeRegistry`. No-op if the name is not yet registered
/// (e.g. bundled themes haven't finished loading). Called again in `on_loaded`.
pub fn apply_named_theme(name: &str, cx: &mut App) {
    let Some(config) = ThemeRegistry::global(cx).themes().get(name).cloned() else {
        return;
    };
    let mode = config.mode;
    let default_theme = Theme::default();
    let theme = cx.global_mut::<Theme>();
    if mode.is_dark() {
        theme.dark_theme = config;
    } else {
        theme.light_theme = config;
    }
    theme.radius = default_theme.radius;
    theme.radius_lg = default_theme.radius_lg;
    Theme::change(mode, None, cx);
    reassert_font_scale(cx);
}

/// Push a user-visible notification (and log) when saving settings fails.
/// Looks up the active main window — settings writes always happen in
/// response to UI actions; in the mini player the failure is only logged.
pub fn notify_save_error(cx: &mut App, err: anyhow::Error) {
    log::error!("settings: save failed: {err}");
    if let Some(handle) = crate::active_main_window(cx) {
        let _ = handle.update(cx, |_, window, cx| {
            let s = tr();
            window.push_notification(
                Notification::error(s.failed_save_settings(&err.to_string()))
                    .title(s.settings.clone()),
                cx,
            );
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;

    fn tmp_settings_path() -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "pawse-settings-test-{}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            // monotonically-ish unique per test invocation
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir.join("settings.json")
    }

    fn cleanup(path: &Path) {
        if let Some(parent) = path.parent() {
            let _ = fs::remove_dir_all(parent);
        }
    }

    #[test]
    fn load_returns_defaults_when_file_missing() {
        let path = tmp_settings_path();
        // Sanity: file doesn't exist yet.
        assert!(!path.exists());

        let store = SettingsStore::load_from(path.clone());
        assert_eq!(store.theme(), ThemeChoice::System);
        assert!(store.music_folders().is_empty());

        cleanup(&path);
    }

    #[test]
    fn a_moved_dlna_server_is_saved_under_its_udn_and_others_are_untouched() {
        let path = tmp_settings_path();
        let mut store = SettingsStore::load_from(path.clone());
        store
            .add_dlna_server(DlnaServer {
                udn: "uuid:ABC".into(),
                location: "http://10.0.0.5:8200/rootDesc.xml".into(),
                name: "NAS".into(),
            })
            .unwrap();
        let moved = crate::servers::RemoteConfig::Dlna(dlna::Config {
            udn: "uuid:abc".into(),
            location: "http://10.0.0.9:8200/rootDesc.xml".into(),
        });
        assert!(store.update_server(&moved).unwrap());
        assert!(!store.update_server(&moved).unwrap());
        let other = crate::servers::RemoteConfig::Dlna(dlna::Config {
            udn: "uuid:other".into(),
            location: "http://x/".into(),
        });
        assert!(!store.update_server(&other).unwrap());
        let reloaded = SettingsStore::load_from(path.clone());
        assert_eq!(
            reloaded.dlna_servers()[0].location,
            "http://10.0.0.9:8200/rootDesc.xml"
        );
        assert_eq!(reloaded.dlna_servers().len(), 1);
        cleanup(&path);
    }

    #[test]
    fn tools_are_on_for_a_new_install_but_not_for_a_file_without_the_key() {
        let path = tmp_settings_path();
        assert!(SettingsStore::load_from(path.clone()).tools_enabled());
        fs::write(&path, "{}").unwrap();
        assert!(!SettingsStore::load_from(path.clone()).tools_enabled());
        cleanup(&path);
    }

    #[test]
    fn equalizer_bands_are_capped_on_load() {
        let path = tmp_settings_path();
        let band = r#"{"kind":"peak","freq":1000.0,"gain":1.0,"q":1.0}"#;
        let bands = vec![band; equalizer::MAX_BANDS + 8].join(",");
        fs::write(&path, format!(r#"{{"equalizer":{{"bands":[{bands}]}}}}"#)).unwrap();
        let store = SettingsStore::load_from(path.clone());
        assert_eq!(store.equalizer().bands.len(), equalizer::MAX_BANDS);
        cleanup(&path);
    }

    const PLAIN_SECRETS: &str = r#"{
        "subsonic_servers": [{"url": "http://nd", "username": "u", "password": "sub-pass"}],
        "jellyfin_servers": [{"url": "http://jf", "username": "u", "user_id": "id", "token": "jf-token", "device_id": "dev"}],
        "scrobble": {
            "lastfm": {"session": {"key": "lfm-key", "name": "me"}},
            "listenbrainz": {"token": "lb-token"}
        }
    }"#;

    fn assert_plain_secrets(store: &SettingsStore) {
        assert_eq!(store.subsonic_servers()[0].password, "sub-pass");
        assert_eq!(store.jellyfin_servers()[0].token, "jf-token");
        let lastfm = store.scrobble().lastfm.session.as_ref().unwrap();
        assert_eq!(
            (lastfm.key.as_str(), lastfm.name.as_str()),
            ("lfm-key", "me")
        );
        assert_eq!(store.scrobble().listenbrainz.token, "lb-token");
    }

    #[test]
    fn plain_secrets_are_sealed_on_disk_at_load_and_read_back() {
        let path = tmp_settings_path();
        fs::write(&path, PLAIN_SECRETS).unwrap();
        let store = SettingsStore::load_from(path.clone());
        assert_plain_secrets(&store);
        let text = fs::read_to_string(&path).unwrap();
        for plain in ["sub-pass", "jf-token", "lfm-key", "lb-token"] {
            assert!(!text.contains(plain), "{plain} is still in the clear");
        }
        assert_eq!(text.matches("pawse:v1:").count(), 4);
        assert_plain_secrets(&SettingsStore::load_from(path.clone()));
        cleanup(&path);
    }

    #[test]
    fn a_secret_that_does_not_open_survives_a_save() {
        let path = tmp_settings_path();
        let foreign = "pawse:v1:00000000:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        fs::write(
            &path,
            format!(
                r#"{{"subsonic_servers":[{{"url":"http://nd","username":"u","password":"{foreign}"}}]}}"#
            ),
        )
        .unwrap();
        let mut store = SettingsStore::load_from(path.clone());
        assert_eq!(store.subsonic_servers()[0].password, foreign);
        store.set_volume(0.5).unwrap();
        assert!(fs::read_to_string(&path).unwrap().contains(foreign));
        cleanup(&path);
    }

    #[test]
    fn a_file_that_needs_salvage_is_not_rewritten_at_load() {
        let path = tmp_settings_path();
        let text = r#"{"subsonic_servers":[{"url":"http://nd","username":"u","password":"sub-pass"}],"volume":"loud"}"#;
        fs::write(&path, text).unwrap();
        let store = SettingsStore::load_from(path.clone());
        assert_eq!(store.subsonic_servers()[0].password, "sub-pass");
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        cleanup(&path);
    }

    #[test]
    fn a_legacy_lastfm_session_is_sealed_at_load() {
        let path = tmp_settings_path();
        fs::write(
            &path,
            r#"{"lastfm_session":{"key":"legacy-key","name":"me"}}"#,
        )
        .unwrap();
        let store = SettingsStore::load_from(path.clone());
        let session = store.scrobble().lastfm.session.as_ref().unwrap();
        assert_eq!(session.key, "legacy-key");
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("legacy-key"));
        assert!(!text.contains("lastfm_session"));
        cleanup(&path);
    }

    #[test]
    fn load_returns_defaults_when_file_corrupt() {
        let path = tmp_settings_path();
        fs::write(&path, "{ this is not valid json").unwrap();

        let store = SettingsStore::load_from(path.clone());
        assert_eq!(store.theme(), ThemeChoice::System);
        assert!(store.music_folders().is_empty());

        cleanup(&path);
    }

    #[test]
    fn a_value_that_does_not_read_costs_only_its_own_key() {
        let path = tmp_settings_path();
        fs::write(
            &path,
            r#"{
                "music_folders": ["/music"],
                "spectrum_style": "no_such_style",
                "volume": "loud",
                "lyrics_italic": true,
                "a_key_from_the_future": 1
            }"#,
        )
        .unwrap();

        let store = SettingsStore::load_from(path.clone());
        assert_eq!(store.music_folders(), &[PathBuf::from("/music")]);
        assert!(store.lyrics_italic());
        assert_eq!(store.spectrum_style(), SpectrumStyle::default());
        assert_eq!(store.settings.volume, UserSettings::default().volume);

        cleanup(&path);
    }

    #[test]
    fn the_window_blur_and_the_cover_blur_are_one_choice() {
        let path = tmp_settings_path();
        cleanup(&path);
        let mut store = SettingsStore::load_from(path.clone());
        assert!(!store.window_blur());

        store.set_blur_background(BlurBackground::AllViews).unwrap();
        store.set_window_blur().unwrap();
        assert!(store.window_blur());
        assert_eq!(store.blur_background(), BlurBackground::Off);

        store
            .set_blur_background(BlurBackground::CoverView)
            .unwrap();
        assert!(!store.window_blur());
        assert_eq!(store.blur_background(), BlurBackground::CoverView);
        cleanup(&path);
    }

    #[test]
    fn save_then_load_roundtrip() {
        let path = tmp_settings_path();
        let folder_a = PathBuf::from("/Users/test/Music");
        let folder_b = PathBuf::from("/Users/test/More Music");
        let dark = ThemeChoice::Named("Default Dark".into());

        {
            let mut store = SettingsStore::load_from(path.clone());
            store.set_theme(dark.clone()).unwrap();
            store.add_music_folder(folder_a.clone()).unwrap();
            store.add_music_folder(folder_b.clone()).unwrap();
        }

        let reloaded = SettingsStore::load_from(path.clone());
        assert_eq!(reloaded.theme(), dark);
        assert_eq!(reloaded.music_folders(), &[folder_a, folder_b]);

        cleanup(&path);
    }

    #[test]
    fn window_placement_is_written_by_the_next_save() {
        let path = tmp_settings_path();
        let placement = WindowPlacement {
            display: Some("display".into()),
            x: 120.,
            y: 80.,
            width: 1280.,
            height: 720.,
            maximized: true,
        };

        {
            let store = SettingsStore::load_from(path.clone());
            store.remember_window_placement(placement.clone());
            assert!(!path.exists());
            store.save().unwrap();
        }

        let reloaded = SettingsStore::load_from(path.clone());
        assert_eq!(reloaded.window_placement(), Some(placement));

        cleanup(&path);
    }

    #[test]
    fn add_music_folder_is_idempotent() {
        let path = tmp_settings_path();
        let folder = PathBuf::from("/Users/test/Music");

        let mut store = SettingsStore::load_from(path.clone());
        store.add_music_folder(folder.clone()).unwrap();
        store.add_music_folder(folder.clone()).unwrap();

        assert_eq!(store.music_folders(), &[folder]);

        cleanup(&path);
    }

    #[test]
    fn remove_music_folder_removes_matching_path() {
        let path = tmp_settings_path();
        let a = PathBuf::from("/a");
        let b = PathBuf::from("/b");
        let c = PathBuf::from("/c");

        let mut store = SettingsStore::load_from(path.clone());
        store.add_music_folder(a.clone()).unwrap();
        store.add_music_folder(b.clone()).unwrap();
        store.add_music_folder(c.clone()).unwrap();

        store.remove_music_folder(&b).unwrap();
        assert_eq!(store.music_folders(), &[a, c]);

        // Removing a non-existent path is a no-op.
        store.remove_music_folder(Path::new("/missing")).unwrap();

        cleanup(&path);
    }

    #[test]
    fn save_uses_atomic_rename_via_tmp_file() {
        let path = tmp_settings_path();
        let store = {
            let mut s = SettingsStore::load_from(path.clone());
            s.set_theme(ThemeChoice::Named("Solarized Light".into()))
                .unwrap();
            s
        };

        // The tmp file should be gone after a successful save (renamed onto target).
        let tmp = path.with_extension("json.tmp");
        assert!(!tmp.exists());
        assert!(path.exists());
        // And the JSON should be readable / well-formed.
        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.contains("\"theme\""));
        assert!(raw.contains("Solarized Light"));

        drop(store);
        cleanup(&path);
    }

    #[test]
    fn save_returns_error_when_parent_path_is_a_file() {
        // Force a save failure by making the parent of `settings.json` a file,
        // not a directory — `create_dir_all` will reject it.
        let dir = std::env::temp_dir().join(format!(
            "pawse-settings-test-fail-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        // `parent_as_file` is a regular file masquerading as a directory.
        let parent_as_file = dir.join("not_a_dir");
        fs::write(&parent_as_file, b"").unwrap();
        let path = parent_as_file.join("settings.json");

        let mut store = SettingsStore::load_from(path);
        let err = store.set_theme(ThemeChoice::Named("Default Dark".into()));
        assert!(err.is_err(), "expected save to fail when parent is a file");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn playback_state_roundtrip() {
        let track = music_library::Track {
            id: 1,
            path: "/music/song.flac".to_string(),
            title: "Song".to_string(),
            album_id: Some(2),
            track_number: Some(3),
            disc_number: 1,
            duration_ms: Some(240_000),
            year: Some(2020),
            cover_art_id: None,
            start_offset_ms: 0,
            liked: false,
            bitrate: None,
            is_cue: false,
            available: true,
        };
        let settings = UserSettings {
            theme: ThemeChoice::System,
            dynamic_theme: false,
            language: LangChoice::System,
            music_folders: vec![],
            volume: 0.42,
            playback: PlaybackState {
                queue: vec![track.clone()],
                original_queue: Some(vec![track.clone()]),
                current_index: Some(0),
                position_ms: 12_345,
                shuffle: true,
                repeat: RepeatModePersist::All,
                source: QueueSourcePersist::Playlist(7),
                custom: true,
            },
            show_hog_button: true,
            native_rate_mode: true,
            show_bit_perfect_indicator: false,
            show_device_picker: true,
            show_repeat_shuffle: true,
            show_time_labels: true,
            now_playing_details: NowPlayingDetails::Album,
            liked_enabled: true,
            playlists_enabled: true,
            folder_playlists: true,
            genres_enabled: true,
            genres_sort: music_library::GenreSort::Year,
            genres_sort_desc: true,
            playlists_show_artist: false,
            playlists_show_album: true,
            playlists_show_year: true,
            playlists_show_unavailable: false,
            tools_enabled: true,
            volume_normalization: false,
            show_track_duration: true,
            show_queue_actions: true,
            show_queue_artist: true,
            cover_show_artist: true,
            cover_show_progress: true,
            cover_show_controls: true,
            full_screen_mode: FullScreenMode::System,
            spectrum_visible: true,
            spectrum_style: SpectrumStyle::Analyzer,
            spectrum_tilt: SpectrumTilt::Gentle,
            spectrum_smoothing: SpectrumSmoothing::Twelfth,
            spectrum_frame_rate: SpectrumFrameRate::Efficient,
            cover_snow: false,
            header_in_title_bar: true,
            blur_background: BlurBackground::default(),
            blur_intensity: 12.5,
            blur_interface_opacity: 140.,
            window_blur: true,
            window_blur_opacity: 60.,
            queue_deduplication: false,
            tag_editor_enabled: false,
            similar_tracks_enabled: false,
            similar_familiarity: Familiarity::New,
            similar_autoplay: false,
            sound_genres_shown: true,
            albums_show_year: true,
            albums_show_genre: true,
            albums_artist_display: AlbumsArtistDisplay::Column,
            albums_show_artist: false,
            albums_layout: LibraryLayout::Grid,
            albums_sort: AlbumsSort::Year,
            albums_sort_desc: true,
            albums_grouped: true,
            artists_grouping: music_library::ArtistGrouping::TrackArtist,
            artists_sort: ArtistsSort::Tracks,
            artists_sort_desc: true,
            artists_grouped: true,
            artists_picture: ArtistPicture::Photo,
            artists_layout: LibraryLayout::Grid,
            auto_update: true,
            close_to_tray: true,
            mini_player_on_top: false,
            lyrics_from_internet: true,
            lyrics_prefer_web: false,
            artist_info_from_internet: true,
            remote_enabled: false,
            remote_port: pawse_remote::DEFAULT_PORT,
            scrobble: ScrobbleSettings::default(),
            subsonic_servers: Vec::new(),
            jellyfin_servers: Vec::new(),
            dlna_servers: Vec::new(),
            torrent_sources: Vec::new(),
            torrent_upload: TorrentUpload::default(),
            torrents_enabled: false,
            legacy_lastfm_enabled: None,
            legacy_lastfm_session: None,
            discord_enabled: false,
            cast_enabled: true,
            cast_device_volume: true,
            font_scale: FontScale::Large,
            lyrics_font_size: 20.,
            lyrics_karaoke_fill: true,
            lyrics_dim_inactive: true,
            lyrics_blur: false,
            lyrics_wave: false,
            lyrics_bold: false,
            lyrics_italic: false,
            onboarding_complete: false,
            network_cache_gb: 8,
            sleep_timer: SleepTimerSettings {
                fade_out: false,
                fade_secs: 75,
                auto: true,
                auto_from_min: 22 * 60 + 30,
                auto_until_min: 5 * 60,
                auto_duration_min: 45,
            },
            equalizer: EqualizerSettings {
                enabled: true,
                bands: vec![equalizer::Band::new(
                    equalizer::Kind::LowShelf,
                    105.,
                    6.5,
                    0.7,
                )],
                source: Some("Sennheiser HD 600".into()),
                profile: Some("HD 600 warm".into()),
            },
            window: RefCell::new(Some(WindowPlacement {
                display: None,
                x: -1600.,
                y: 40.,
                width: 1000.,
                height: 700.,
                maximized: false,
            })),
            mini_window: RefCell::new(Some(WindowPlacement {
                display: Some("display".into()),
                x: 1200.,
                y: 800.,
                width: 420.,
                height: 128.,
                maximized: false,
            })),
        };
        let json = serde_json::to_string(&settings).unwrap();
        let back: UserSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(back.window, settings.window);
        assert_eq!(back.mini_window, settings.mini_window);
        assert!(!back.mini_player_on_top);
        assert!((back.volume - 0.42).abs() < f32::EPSILON);
        assert_eq!(back.font_scale, FontScale::Large);
        assert_eq!(back.now_playing_details, NowPlayingDetails::Album);
        assert_eq!(back.albums_artist_display, AlbumsArtistDisplay::Column);
        assert_eq!(back.albums_layout, LibraryLayout::Grid);
        assert_eq!(back.similar_familiarity, Familiarity::New);
        assert!(!back.similar_autoplay);
        assert!(back.sound_genres_shown);
        assert!(back.close_to_tray);
        assert_eq!(back.full_screen_mode, FullScreenMode::System);
        assert!(!back.albums_show_artist);
        assert_eq!(back.albums_sort, AlbumsSort::Year);
        assert!(back.albums_sort_desc);
        assert!(back.albums_grouped);
        assert_eq!(back.artists_sort, ArtistsSort::Tracks);
        assert!(back.artists_sort_desc);
        assert!(back.artists_grouped);
        assert_eq!(back.artists_picture, ArtistPicture::Photo);
        assert_eq!(back.artists_layout, LibraryLayout::Grid);
        assert_eq!(back.network_cache_gb, 8);
        assert_eq!(back.equalizer, settings.equalizer);
        assert!(back.header_in_title_bar);
        assert!(!back.cover_snow);
        assert!(back.window_blur);
        assert_eq!(back.window_blur_opacity, 60.);
        assert!(!back.lyrics_wave);
        assert_eq!(
            back.artists_grouping,
            music_library::ArtistGrouping::TrackArtist
        );
        assert!(back.genres_enabled);
        assert_eq!(back.genres_sort, music_library::GenreSort::Year);
        assert!(back.genres_sort_desc);
        assert!(!back.playlists_show_artist);
        assert!(back.playlists_show_album);
        assert!(back.playlists_show_year);
        assert!(!back.playlists_show_unavailable);
        assert_eq!(back.playback.queue.len(), 1);
        assert_eq!(back.playback.queue[0], track);
        assert_eq!(back.playback.current_index, Some(0));
        assert_eq!(back.playback.position_ms, 12_345);
        assert!(back.playback.shuffle);
        assert_eq!(back.playback.repeat, RepeatModePersist::All);
        assert_eq!(back.playback.source, QueueSourcePersist::Playlist(7));
        assert!(back.playback.custom);
        assert_eq!(back.sleep_timer, settings.sleep_timer);
    }

    #[test]
    fn a_settings_file_from_before_the_queue_continuation_switch_keeps_it_on() {
        let settings: UserSettings =
            serde_json::from_str(r#"{"similar_tracks_enabled":true}"#).unwrap();
        assert!(settings.similar_tracks_enabled);
        assert!(settings.similar_autoplay);
        assert!(UserSettings::default().similar_autoplay);
        assert!(!UserSettings::default().similar_tracks_enabled);
        assert!(!settings.sound_genres_shown);
    }

    #[test]
    fn sleep_timer_defaults_and_partial_json() {
        let settings: UserSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.sleep_timer, SleepTimerSettings::default());
        let settings: UserSettings =
            serde_json::from_str(r#"{"sleep_timer":{"auto":true,"auto_from_min":9999}}"#).unwrap();
        assert!(settings.sleep_timer.auto);
        assert!(settings.sleep_timer.fade_out);
        assert_eq!(settings.sleep_timer.fade_secs, 30);
        assert_eq!(
            settings.sleep_timer.sanitized().auto_from_min,
            SleepTimerSettings::default().auto_from_min
        );
    }

    #[rstest::rstest]
    #[case::below_range(0, 5)]
    #[case::on_a_step(240, 240)]
    #[case::between_steps(35, 30)]
    #[case::closer_to_upper(110, 120)]
    #[case::above_range(9999, 3600)]
    fn sleep_timer_fade_snaps_to_a_slider_step(#[case] stored: u32, #[case] expected: u32) {
        let settings = SleepTimerSettings {
            fade_secs: stored,
            ..SleepTimerSettings::default()
        };
        assert_eq!(settings.sanitized().fade_secs, expected);
    }

    #[test]
    fn sleep_timer_fade_steps_grow() {
        assert!(SLEEP_TIMER_FADE_STEPS.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(SLEEP_TIMER_FADE_STEPS[0], 5);
        assert_eq!(
            SLEEP_TIMER_FADE_STEPS[SLEEP_TIMER_FADE_STEPS.len() - 1],
            3600
        );
        assert!(SLEEP_TIMER_FADE_STEPS.contains(&SleepTimerSettings::default().fade_secs));
    }

    #[test]
    fn sleep_timer_duration_is_clamped() {
        let settings: UserSettings =
            serde_json::from_str(r#"{"sleep_timer":{"auto_duration_min":100000}}"#).unwrap();
        assert_eq!(
            settings.sleep_timer.sanitized().auto_duration_min,
            SLEEP_TIMER_MAX_MIN
        );
    }

    #[test]
    fn queue_source_all_tracks_roundtrip() {
        use crate::playback_queue::QueueSource;
        let persisted: QueueSourcePersist = QueueSource::AllTracks.into();
        assert_eq!(persisted, QueueSourcePersist::AllTracks);
        let back: QueueSource = persisted.into();
        assert_eq!(back, QueueSource::AllTracks);
        let json = serde_json::to_string(&persisted).unwrap();
        let de: QueueSourcePersist = serde_json::from_str(&json).unwrap();
        assert_eq!(de, QueueSourcePersist::AllTracks);
    }

    #[test]
    fn old_settings_without_playback_field_gets_defaults() {
        let json = r#"{"theme":"system","music_folders":[]}"#;
        let settings: UserSettings = serde_json::from_str(json).unwrap();
        assert!((settings.volume - 1.0).abs() < f32::EPSILON);
        assert!(settings.playback.queue.is_empty());
        assert_eq!(settings.playback.current_index, None);
        assert_eq!(settings.playback.position_ms, 0);
        assert_eq!(settings.font_scale, FontScale::Small);
        assert!(settings.cast_enabled);
        assert!(settings.cast_device_volume);
    }

    #[test]
    fn theme_choice_serde_roundtrip() {
        for (choice, expected) in [
            (ThemeChoice::System, "\"system\""),
            (
                ThemeChoice::Named("Solarized Dark".into()),
                "\"Solarized Dark\"",
            ),
            (
                ThemeChoice::Named("Default Light".into()),
                "\"Default Light\"",
            ),
        ] {
            let s = serde_json::to_string(&choice).unwrap();
            assert_eq!(s, expected);
            let back: ThemeChoice = serde_json::from_str(&s).unwrap();
            assert_eq!(choice, back);
        }
    }

    #[test]
    fn legacy_lastfm_fields_move_into_the_scrobble_section() {
        let path = tmp_settings_path();
        fs::write(
            &path,
            r#"{"lastfm_enabled":false,"lastfm_session":{"key":"abc","name":"listener"}}"#,
        )
        .unwrap();

        let store = SettingsStore::load_from(path.clone());
        let lastfm = &store.scrobble().lastfm;
        assert_eq!(lastfm.session.as_ref().map(|s| s.key.as_str()), Some("abc"));
        assert_eq!(
            lastfm.session.as_ref().map(|s| s.name.as_str()),
            Some("listener")
        );
        assert!(!lastfm.enabled);
        assert!(store.scrobble().first_artist_only);
        cleanup(&path);
    }

    #[test]
    fn saving_drops_the_legacy_lastfm_keys() {
        let path = tmp_settings_path();
        fs::write(
            &path,
            r#"{"lastfm_session":{"key":"abc","name":"listener"}}"#,
        )
        .unwrap();

        let store = SettingsStore::load_from(path.clone());
        store.save().unwrap();

        let written = fs::read_to_string(&path).unwrap();
        assert!(!written.contains("lastfm_session"));
        assert!(!written.contains("lastfm_enabled"));
        assert!(written.contains("\"scrobble\""));

        let reloaded = SettingsStore::load_from(path.clone());
        assert_eq!(
            reloaded
                .scrobble()
                .lastfm
                .session
                .as_ref()
                .map(|s| s.key.as_str()),
            Some("abc")
        );
        cleanup(&path);
    }

    #[test]
    fn a_legacy_disable_survives_without_a_session() {
        let path = tmp_settings_path();
        fs::write(&path, r#"{"lastfm_enabled":false}"#).unwrap();

        let store = SettingsStore::load_from(path.clone());
        assert!(!store.scrobble().lastfm.enabled);
        assert!(store.scrobble().lastfm.session.is_none());
        cleanup(&path);
    }

    #[test]
    fn a_fresh_install_keeps_the_defaults() {
        let path = tmp_settings_path();
        fs::write(&path, "{}").unwrap();

        let store = SettingsStore::load_from(path.clone());
        assert!(!store.genres_enabled());
        assert_eq!(
            store.genres_sort(),
            (music_library::GenreSort::Artist, false)
        );
        assert!(store.playlists_show_artist());
        assert!(!store.playlists_show_album());
        assert!(!store.playlists_show_year());
        assert!(store.playlists_show_unavailable());
        assert!(store.scrobble().lastfm.enabled);
        assert!(store.scrobble().first_artist_only);
        assert!(!store.scrobble().csv_log.enabled);
        assert_eq!(
            store.scrobble().listenbrainz.api_root,
            scrobble::LISTENBRAINZ_ROOT
        );
        cleanup(&path);
    }

    #[test]
    fn rewrite_rules_default_to_off_and_survive_a_save() {
        let path = tmp_settings_path();
        fs::write(&path, r#"{"scrobble":{"first_artist_only":false}}"#).unwrap();

        let mut store = SettingsStore::load_from(path.clone());
        assert!(store.scrobble().rewrite.presets.is_empty());
        assert!(store.scrobble().rewrite.rules.is_empty());
        store
            .update_scrobble(|s| {
                s.rewrite.presets.insert("remastered".to_string());
                s.rewrite.rules.push(scrobble::rewrite::CustomRule {
                    pattern: "x".to_string(),
                    ..Default::default()
                });
            })
            .unwrap();

        let reloaded = SettingsStore::load_from(path.clone());
        assert!(reloaded.scrobble().rewrite.presets.contains("remastered"));
        assert_eq!(reloaded.scrobble().rewrite.rules.len(), 1);
        assert!(!reloaded.scrobble().first_artist_only);
        cleanup(&path);
    }

    #[test]
    fn the_scrobble_section_wins_over_stale_legacy_keys() {
        let path = tmp_settings_path();
        fs::write(
            &path,
            r#"{"lastfm_session":{"key":"old","name":"old"},"scrobble":{"lastfm":{"enabled":true,"session":{"key":"new","name":"new"}}}}"#,
        )
        .unwrap();

        let store = SettingsStore::load_from(path.clone());
        assert_eq!(
            store
                .scrobble()
                .lastfm
                .session
                .as_ref()
                .map(|s| s.key.as_str()),
            Some("new")
        );
        cleanup(&path);
    }
}
