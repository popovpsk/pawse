#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![cfg_attr(debug_assertions, allow(linker_messages))]

use audio_output::AudioOutput;
use gpui::*;
use gpui_component::*;

use crate::{
    main_view::MainView,
    services::{Services, run_engine_events_bus},
};

pub mod album_export;
pub mod app_menu;
pub mod artist_card;
pub mod artist_photos;
pub mod audio_settings;
pub mod bit_perfect_info;
pub mod cache_fill;
pub mod cache_settings;
pub mod cast;
pub mod cover_art_cache;
pub mod cover_backdrop;
pub mod cover_mode_view;
pub mod cover_skin;
pub mod cover_volume;
pub mod discord_bridge;
pub mod dlna_settings;
pub mod error_bridge;
pub mod footer;
pub mod frame_grid;
pub mod fuzzy;
pub mod jellyfin_settings;
pub mod keyboard_shortcuts;
pub mod library_scan_indicator;
pub mod library_service;
pub mod library_sources;
pub mod library_views;
pub mod library_watcher;
pub mod localization;
pub mod lyrics_blur;
pub mod lyrics_fill;
pub mod lyrics_view;
pub mod lyrics_wave;
pub mod main_view;
pub mod media_bridge;
pub mod mini_player;
pub mod next_button;
pub mod normalization;
pub mod now_playing;
pub mod onboarding_view;
pub mod panel_header;
pub mod pickers;
pub mod pipewire_alsa_gate;
pub mod play_button;
pub mod playback_opener;
pub mod playback_queue;
pub mod playback_status;
pub mod playlist_files;
pub mod playlist_popup;
pub mod prev_button;
pub mod queue_view;
pub mod remote_media;
pub mod remote_settings;
pub mod remote_sync;
pub mod repeat_button;
pub mod scrobble_bridge;
mod scrobble_import;
mod scrobble_rules_settings;
mod scrobble_settings;
pub mod scrobble_store;
pub mod seasonal_icon;
pub mod server_scrobble;
pub mod servers;
pub mod services;
pub mod settings_store;
pub mod settings_view;
pub mod shuffle_button;
pub mod similar_tracks;
#[cfg(not(target_os = "macos"))]
pub mod single_instance;
pub mod sleep_timer;
pub mod snow;
pub mod spectrum_view;
pub mod subsonic_settings;
pub mod tag_editor_view;
pub mod theme_colors;
pub mod tools;
pub mod torrent_settings;
pub mod track_list;
pub mod track_progress_slider;
#[cfg(not(target_os = "macos"))]
pub mod tray_bridge;
pub mod view_cache;
pub mod volume;
pub mod window_placement;
pub mod window_title_bar;

fn restore_engine_state(cx: &mut App) {
    let stored_position_ms = cx
        .global::<crate::settings_store::SettingsStore>()
        .playback()
        .position_ms;
    let services = cx.global::<Services>();
    let queue = services.playback_queue.borrow();
    let Some(track) = queue.current_track().cloned() else {
        return;
    };
    drop(queue);

    let Some(path) = services
        .remote_media
        .cached(std::path::Path::new(&track.path))
    else {
        if stored_position_ms > 0 {
            services.resume_at.set(Some((track.id, stored_position_ms)));
            services
                .current_position_ms
                .store(stored_position_ms, std::sync::atomic::Ordering::Relaxed);
        }
        return;
    };
    let start_offset = if track.start_offset_ms > 0 {
        Some(std::time::Duration::from_millis(
            track.start_offset_ms as u64,
        ))
    } else {
        None
    };
    let duration = track
        .duration_ms
        .map(|ms| std::time::Duration::from_millis(ms as u64));
    let loudness = audio_engine::TrackLoudness {
        tags: crate::normalization::takes_file_tags(track.is_cue, i64::from(track.start_offset_ms)),
        known: services.normalization.known(track.id, &track.path),
    };
    services
        .player
        .local()
        .set_track_with_offset(path, start_offset, duration, loudness);
    if stored_position_ms > 0
        && let Some(dur_ms) = track.duration_ms
        && dur_ms > 0
    {
        let ratio = (stored_position_ms as f32 / dur_ms as f32).clamp(0.0, 1.0);
        services
            .current_position_ms
            .store(stored_position_ms, std::sync::atomic::Ordering::Relaxed);
        services.player.seek(ratio);
    }
}

pub(crate) fn build_window_options(cx: &mut App) -> WindowOptions {
    let bounds = Bounds::centered(None, size(px(900.0), px(600.0)), cx);
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(900.0), px(400.0))),
        titlebar: Some(TitlebarOptions {
            title: Some("Pawse".into()),
            ..TitleBar::title_bar_options()
        }),
        app_id: Some("pawse".into()),
        inactive_frame_interval: Some(std::time::Duration::from_nanos(1_000_000_000 / 60)),
        #[cfg(target_os = "linux")]
        window_background: WindowBackgroundAppearance::Transparent,
        #[cfg(target_os = "linux")]
        window_decorations: Some(WindowDecorations::Client),
        ..Default::default()
    }
}

fn open_main_window(
    cx: &mut App,
    run_startup_tasks: bool,
) -> Task<anyhow::Result<WindowHandle<Root>>> {
    if run_startup_tasks {
        crate::remote_settings::reconcile_sources(cx);
        crate::scrobble_bridge::apply_settings(cx);
        restore_engine_state(cx);
    }
    let mut options = build_window_options(cx);
    let window_blur = cover_backdrop::window_blur(cx);
    if window_blur {
        options.window_background = WindowBackgroundAppearance::Blurred;
    }
    crate::window_placement::restore(&mut options, crate::window_placement::Slot::Main, cx);
    cx.open_window(options, move |window, cx| {
        let view = cx.new(|cx| MainView::new(window, cx));
        let root = cx.new(|cx| {
            let mut root = Root::new(view, window, cx);
            cover_backdrop::clear_root(&mut root, window_blur);
            root
        });
        if run_startup_tasks {
            window.on_next_frame(|_window, cx| {
                let folders = cx
                    .global::<crate::settings_store::SettingsStore>()
                    .music_folders()
                    .to_vec();
                let has_servers = crate::remote_settings::has_servers(
                    cx.global::<crate::settings_store::SettingsStore>(),
                );
                let library = cx.global::<Services>().library.clone();
                if !folders.is_empty() || has_servers || library.has_stale_catalog() {
                    library.clear_and_rescan(folders);
                }
                crate::library_watcher::rebuild(cx);
                crate::remote_settings::sync_all(cx);
            });
        }
        root
    })
}

#[derive(Default)]
struct PendingWindow(std::rc::Rc<std::cell::Cell<bool>>);

impl Global for PendingWindow {}

pub(crate) struct WindowOpen(std::rc::Rc<std::cell::Cell<bool>>);

impl Drop for WindowOpen {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

pub(crate) fn begin_window_open(cx: &mut App) -> Option<WindowOpen> {
    let pending = cx.default_global::<PendingWindow>().0.clone();
    (!pending.replace(true)).then(|| WindowOpen(pending))
}

pub(crate) fn finish_window_open<V: 'static>(
    guard: WindowOpen,
    opened: Task<anyhow::Result<WindowHandle<V>>>,
    replaced: Vec<AnyWindowHandle>,
    quit_on_failure: bool,
    cx: &mut App,
    on_opened: impl FnOnce(&mut App) + 'static,
) -> Task<()> {
    cx.spawn(async move |cx| {
        let result = opened.await;
        if result.is_ok() && !replaced.is_empty() {
            yield_once().await;
        }
        cx.update(|cx| {
            drop(guard);
            match result {
                Ok(_) => {
                    on_opened(cx);
                    for handle in replaced {
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                    }
                }
                Err(err) => {
                    log::error!("could not open a window: {err:?}");
                    if quit_on_failure && cx.windows().is_empty() {
                        cx.quit();
                    }
                }
            }
        });
    })
}

async fn yield_once() {
    let mut yielded = false;
    std::future::poll_fn(|cx| {
        if yielded {
            std::task::Poll::Ready(())
        } else {
            yielded = true;
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        }
    })
    .await
}

fn open_onboarding(cx: &mut App, quit_on_failure: bool) -> Task<()> {
    let Some(guard) = begin_window_open(cx) else {
        return Task::ready(());
    };
    let options = build_window_options(cx);
    let opened = cx.open_window(options, move |window, cx| {
        let view = cx.new(|cx| crate::onboarding_view::OnboardingView::new(window, cx));
        cx.new(|cx| Root::new(view, window, cx))
    });
    finish_window_open(guard, opened, Vec::new(), quit_on_failure, cx, |_| {})
}

pub(crate) fn main_window(cx: &App) -> Option<AnyWindowHandle> {
    let mini = crate::mini_player::window(cx);
    cx.windows()
        .into_iter()
        .find(|handle| Some(*handle) != mini)
}

pub(crate) fn active_main_window(cx: &App) -> Option<AnyWindowHandle> {
    cx.active_window()
        .filter(|handle| Some(*handle) != crate::mini_player::window(cx))
}

fn open_initial_window(cx: &mut App, run_startup_tasks: bool) -> Task<()> {
    if !cx
        .global::<crate::settings_store::SettingsStore>()
        .onboarding_complete()
    {
        return open_onboarding(cx, run_startup_tasks);
    }
    if !run_startup_tasks && crate::mini_player::is_current(cx) {
        crate::mini_player::open(cx);
        return Task::ready(());
    }
    let Some(guard) = begin_window_open(cx) else {
        return Task::ready(());
    };
    let opened = open_main_window(cx, run_startup_tasks);
    finish_window_open(guard, opened, Vec::new(), run_startup_tasks, cx, |_| {})
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn raise_main_window(cx: &mut App) {
    cx.activate(true);
    if let Some(handle) = cx.windows().into_iter().next() {
        let _ = handle.update(cx, |_, window, _| window.activate_window());
    } else {
        open_initial_window(cx, false).detach();
    }
}

fn main() {
    #[cfg(not(target_os = "macos"))]
    let single_instance = match single_instance::acquire() {
        single_instance::Acquire::Duplicate => return,
        single_instance::Acquire::First(listener) => listener,
    };

    let platform = gpui_platform::current_platform(false);
    let glyph_raster = crate::lyrics_blur::GlyphRaster(platform.text_system());
    let app = Application::with_platform(platform).with_assets(ui_resources::assets::Assets);

    #[cfg(target_os = "macos")]
    app.on_reopen(|cx| {
        if cx.windows().is_empty() {
            open_initial_window(cx, false).detach();
        }
    });

    app.run(move |cx| {
        let log_dir = dirs::data_dir()
            .unwrap_or_else(|| std::path::PathBuf::from("."))
            .join("pawse")
            .join("logs");
        let notices = diagnostics::init(diagnostics::Config {
            log_dir,
            ..Default::default()
        });
        if let Err(err) = rlimit::increase_nofile_limit(u64::MAX) {
            log::warn!("could not raise open file limit: {err}");
        }

        gpui_component::init(cx);
        crate::playlist_popup::init(cx);
        crate::keyboard_shortcuts::init(cx);
        crate::error_bridge::spawn_notice_forwarder(cx, notices);

        let settings_store = crate::settings_store::SettingsStore::load();
        crate::settings_store::apply_startup_theme(&settings_store, cx);
        cx.set_global(settings_store);
        cx.set_global(glyph_raster);
        let save_executor = cx.background_executor().clone();
        cx.global_mut::<crate::settings_store::SettingsStore>()
            .start_background_writer(save_executor);
        crate::localization::sync_active_lang(cx);

        {
            let auto_update_enabled = cx
                .global::<crate::settings_store::SettingsStore>()
                .auto_update();
            updater::init(cx, env!("CARGO_PKG_VERSION"), auto_update_enabled);
            cx.set_global(updater::ToastWindow(crate::active_main_window));
        }

        ui_resources::themes::register_bundled_themes(cx, |cx| {
            let choice = cx.global::<crate::settings_store::SettingsStore>().theme();
            if let crate::settings_store::ThemeChoice::Named(name) = choice {
                crate::settings_store::apply_named_theme(&name, cx);
            }
        });

        if crate::pipewire_alsa_gate::should_block_startup() {
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            cx.activate(true);
            if let Some(guard) = begin_window_open(cx) {
                let opened = crate::pipewire_alsa_gate::open(cx);
                finish_window_open(guard, opened, Vec::new(), true, cx, |_| {}).detach();
            }
            #[cfg(not(target_os = "macos"))]
            single_instance::install(cx, single_instance);
            return;
        }

        let services = Services::initialize(cx);

        let engine_events = services.player.events();
        let engine_event_bus = services.engine_event_bus.clone();
        let current_position_ms = services.current_position_ms.clone();
        let current_duration_ms = services.current_duration_ms.clone();
        let current_dsd_rate = services.current_dsd_rate.clone();
        let is_playing = services.is_playing.clone();
        let remote_handle = services.remote_handle.clone();
        cx.set_global(services);
        crate::library_scan_indicator::setup(cx);
        crate::remote_settings::watch_offline_servers(cx);

        {
            let (stored, initial_volume, show_device_picker, native_rate_mode) = {
                let store = cx.global::<crate::settings_store::SettingsStore>();
                (
                    store.playback().clone(),
                    store.volume(),
                    store.show_device_picker(),
                    store.native_rate_mode(),
                )
            };
            let services = cx.global::<Services>();
            services.output.set_volume(initial_volume);
            services.output.set_follow_default(!show_device_picker);
            services.output.set_native_rate(native_rate_mode);
            {
                let mut queue = services.playback_queue.borrow_mut();
                queue.restore(crate::playback_queue::QueueRestore {
                    tracks: stored.queue.into_iter().map(std::rc::Rc::new).collect(),
                    original_order: stored
                        .original_queue
                        .map(|v| v.into_iter().map(std::rc::Rc::new).collect()),
                    current_index: stored.current_index,
                    shuffle: stored.shuffle,
                    repeat: stored.repeat.into(),
                    source: stored.source.into(),
                    custom: stored.custom,
                });
            }
        }

        crate::services::apply_remote_state(cx);

        #[cfg(not(target_os = "macos"))]
        cx.set_quit_mode(gpui::QuitMode::Explicit);
        #[cfg(not(target_os = "macos"))]
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() && !crate::tray_bridge::park(cx) {
                cx.quit();
            }
        })
        .detach();

        cx.on_app_quit(|cx| {
            #[cfg(not(target_os = "macos"))]
            crate::tray_bridge::shutdown(cx);
            let scrobble = crate::scrobble_bridge::finalize_on_quit(cx);
            crate::discord_bridge::finalize_on_quit(cx);
            crate::similar_tracks::shutdown(cx);
            let state = cx.global::<Services>().snapshot_playback();
            let _ = cx
                .global_mut::<crate::settings_store::SettingsStore>()
                .save_playback_blocking(state);
            cx.global::<Services>().shutdown();
            diagnostics::flush();
            async move {
                if let Some(scrobble) = scrobble {
                    scrobble.await;
                }
            }
        })
        .detach();

        cx.on_action(|_: &crate::app_menu::Quit, cx| {
            cx.quit();
        });

        #[cfg(target_os = "macos")]
        cx.on_action(|_: &crate::app_menu::Hide, cx| cx.hide());
        #[cfg(target_os = "macos")]
        cx.on_action(|_: &crate::app_menu::HideOthers, cx| cx.hide_other_apps());
        #[cfg(target_os = "macos")]
        cx.on_action(|_: &crate::app_menu::ShowAll, cx| cx.unhide_other_apps());

        #[cfg(target_os = "macos")]
        cx.on_action(|_: &crate::app_menu::Minimize, cx| {
            if let Some(w) = cx.active_window() {
                let _ = w.update(cx, |_, window, _| window.minimize_window());
            }
        });
        #[cfg(target_os = "macos")]
        cx.on_action(|_: &crate::app_menu::Zoom, cx| {
            if let Some(w) = cx.active_window() {
                let _ = w.update(cx, |_, window, _| window.zoom_window());
            }
        });
        cx.on_action(|_: &crate::app_menu::OpenRepository, cx| {
            cx.open_url(crate::app_menu::REPOSITORY_URL);
        });

        cx.on_action(|_: &updater::CheckForUpdates, cx| updater::check_now(cx));
        cx.on_action(|_: &crate::app_menu::ToggleMiniPlayer, cx| crate::mini_player::toggle(cx));

        cx.activate(true);
        crate::app_menu::set_menus(cx);

        crate::scrobble_bridge::setup(cx);
        crate::sleep_timer::setup(cx);
        crate::similar_tracks::setup(cx);
        crate::normalization::setup(cx);
        crate::seasonal_icon::setup(cx);
        #[cfg(not(target_os = "macos"))]
        crate::tray_bridge::setup(cx);

        let launch = open_initial_window(cx, true);

        #[cfg(not(target_os = "macos"))]
        single_instance::install(cx, single_instance);

        #[cfg(not(target_os = "windows"))]
        crate::media_bridge::setup(cx);

        crate::discord_bridge::setup(cx);

        cx.spawn(async move |cx| {
            launch.await;
            run_engine_events_bus(
                cx,
                engine_events,
                engine_event_bus,
                current_position_ms,
                current_duration_ms,
                current_dsd_rate,
                is_playing,
                remote_handle,
            )
            .await;
        })
        .detach();
    });
}
