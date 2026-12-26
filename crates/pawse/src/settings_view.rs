use std::path::PathBuf;

use gpui::{
    Anchor, App, ClipboardItem, Context, Entity, IntoElement, ParentElement, Render, SharedString,
    Styled, Window, actions, div, prelude::FluentBuilder, px,
};
use gpui_component::{
    Disableable, Icon, IconName, Selectable, Sizable, WindowExt,
    button::{Button, ButtonGroup, ButtonVariants},
    dialog::{Cancel, Confirm, DialogFooter},
    h_flex,
    input::{Input, InputState},
    notification::Notification,
    slider::{Slider, SliderState},
    switch::Switch,
    v_flex,
};

use ui_components::settings::{SettingField, SettingGroup, SettingItem, SettingPage, Settings};

use crate::cover_backdrop::{WINDOW_BLUR_AVAILABLE, window_blur_chosen};
use crate::localization::tr;
use crate::remote_settings::{COUNT_COLUMN, ICON_SIZE, row_colors};
use crate::services::Services;
use crate::settings_store::{
    BlurBackground, FontScale, FullScreenMode, NowPlayingDetails, SettingsStore, apply_font_scale,
    notify_save_error,
};
use crate::theme_colors::Colors;
use ui_resources::i18n::{
    active, artist_card_strings_for, cast_strings, normalization_strings, similar_strings,
};

actions!(settings, [OpenScrobblingSettings, OpenSleepTimerSettings]);

pub(crate) fn reveal_in_file_manager(path: &std::path::Path) {
    #[cfg(target_os = "macos")]
    let program = "open";
    #[cfg(target_os = "windows")]
    let program = "explorer";
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let program = "xdg-open";
    let _ = std::process::Command::new(program).arg(path).spawn();
}

#[derive(Clone)]
pub struct SettingsSliders {
    pub lyrics: Entity<SliderState>,
    pub blur_intensity: Entity<SliderState>,
    pub blur_interface_opacity: Entity<SliderState>,
    pub window_blur_opacity: Entity<SliderState>,
}

/// Build the list of `SettingPage`s for the Settings widget.
///
/// Built once and cached on `SettingsScreen`. `SettingPage` is `Clone` so the cache
/// is cloned into a fresh `Settings::new(...).pages(...)` shell on each render.
#[derive(Clone)]
pub struct LibraryPage {
    pub sources: Entity<crate::library_sources::LibrarySources>,
    pub subsonic_inputs: crate::remote_settings::ServerInputs,
    pub jellyfin_inputs: crate::remote_settings::ServerInputs,
    pub dlna_address: Entity<InputState>,
    pub torrent_magnet: Entity<InputState>,
}

#[allow(clippy::too_many_arguments)]
pub fn build_settings_pages(
    sliders: SettingsSliders,
    remote_port_input: Entity<InputState>,
    scrobble_ui: Entity<crate::scrobble_settings::ScrobbleUiState>,
    scrobble_inputs: crate::scrobble_settings::ScrobbleInputs,
    library_page: LibraryPage,
    sleep_timer_controls: Entity<crate::sleep_timer::controls::SleepTimerControls>,
    cx: &App,
) -> SettingsPages {
    let blur_mode = cx.global::<SettingsStore>().blur_background();
    let desktop = window_blur_chosen(cx);
    let show_hog_button = cx.global::<SettingsStore>().show_hog_button();
    let native_rate_mode = cx.global::<SettingsStore>().native_rate_mode();
    let mut pages = vec![
        SettingPage::new(tr().settings_appearance.clone())
            .group(appearance_group(
                blur_mode,
                desktop,
                sliders.blur_intensity,
                sliders.blur_interface_opacity,
                sliders.window_blur_opacity,
            ))
            .group(top_bar_group(show_hog_button, native_rate_mode))
            .group(now_playing_group())
            .group(features_group())
            .group(cover_view_group())
            .group(crate::spectrum_view::settings::settings_group())
            .group(queue_group())
            .group(lyrics_group(sliders.lyrics)),
    ];
    let general = SettingPage::new(tr().settings_general.clone())
        .group(general_group(remote_port_input))
        .group(similar_group())
        .group(streaming_group())
        .group(crate::sleep_timer::settings::settings_group(
            sleep_timer_controls,
        ));
    let general_ix = pages.len();
    pages.push(general.group(feedback_group()));
    let scrobbling = pages.len();
    pages.push(crate::scrobble_settings::scrobble_page(
        scrobble_ui,
        scrobble_inputs,
    ));
    let library = pages.len();
    pages.push(
        SettingPage::new(tr().settings_library.clone())
            .group(local_folders_group(library_page.sources.clone()))
            .group(crate::subsonic_settings::subsonic_group(
                library_page.sources.clone(),
                library_page.subsonic_inputs,
            ))
            .group(crate::jellyfin_settings::jellyfin_group(
                library_page.sources.clone(),
                library_page.jellyfin_inputs,
            ))
            .group(crate::dlna_settings::dlna_group(
                library_page.sources.clone(),
                library_page.dlna_address,
            ))
            .group(crate::torrent_settings::torrent_group(
                library_page.sources.clone(),
                library_page.torrent_magnet,
                cx.global::<SettingsStore>().torrents_enabled(),
            ))
            .group(crate::cache_settings::cache_group(library_page.sources)),
    );
    SettingsPages {
        pages,
        general: general_ix,
        library,
        scrobbling,
    }
}

#[derive(Clone)]
pub struct SettingsPages {
    pub pages: Vec<SettingPage>,
    pub general: usize,
    pub library: usize,
    pub scrobbling: usize,
}

pub struct SettingsScreen {
    pages: SettingsPages,
    page_ix: usize,
    anchor: Option<SharedString>,
    request: u64,
}

impl SettingsScreen {
    pub fn new(pages: SettingsPages) -> Self {
        Self {
            pages,
            page_ix: 0,
            anchor: None,
            request: 0,
        }
    }

    pub fn pages(&self) -> &SettingsPages {
        &self.pages
    }

    pub fn set_pages(&mut self, pages: SettingsPages) {
        self.pages = pages;
    }

    pub fn show(&mut self, page_ix: usize, anchor: Option<SharedString>) {
        self.page_ix = page_ix;
        self.anchor = anchor;
        self.request += 1;
    }

    pub fn page_ix(&self) -> usize {
        self.page_ix
    }
}

impl Render for SettingsScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(
            Settings::new("pawse-settings")
                .pages(self.pages.pages.clone())
                .initial_page(self.page_ix)
                .initial_anchor(self.anchor.clone())
                .page_request(self.request)
                .on_page_change(cx.listener(|this, page_ix: &usize, _, _| {
                    this.page_ix = *page_ix;
                })),
        )
    }
}

/// Open a native folder picker (async, on the main thread), then add the
/// chosen folder to `SettingsStore` and trigger a full clear+rescan over the
/// whole list. Shared between the Settings view and onboarding.
pub fn pick_and_add_folder(cx: &mut App) {
    cx.spawn(async move |cx| {
        if let Some(handle) = rfd::AsyncFileDialog::new().pick_folder().await {
            let path = handle.path().to_path_buf();
            cx.update(|cx| add_folder_and_rescan(path, cx));
        }
    })
    .detach();
}

/// Add a folder to settings (idempotent) and kick off a full rescan of all
/// configured folders. Surfaces save errors via `notify_save_error`.
pub fn add_folder_and_rescan(path: PathBuf, cx: &mut App) {
    let save_result = cx.global_mut::<SettingsStore>().add_music_folder(path);
    if let Err(e) = save_result {
        notify_save_error(cx, e);
    }
    let folders = cx.global::<SettingsStore>().music_folders().to_vec();
    cx.global::<Services>().library.clear_and_rescan(folders);
    crate::library_watcher::rebuild(cx);
}

pub fn force_rescan(cx: &mut App) {
    let folders = cx.global::<SettingsStore>().music_folders().to_vec();
    cx.global::<Services>()
        .library
        .request_rescan(folders, true, true);
}

pub fn confirm_remove_folder(path: PathBuf, window: &mut Window, cx: &mut App) {
    window.open_dialog(cx, move |dialog, _window, _cx| {
        let path = path.clone();
        dialog
            .overlay_closable(false)
            .close_button(false)
            .title(tr().remove_folder_confirm_title.clone())
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("cancel")
                            .label(tr().cancel.clone())
                            .on_click(|_, window, cx| window.dispatch_action(Box::new(Cancel), cx)),
                    )
                    .child(
                        Button::new("ok")
                            .label(tr().remove.clone())
                            .primary()
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(Confirm { secondary: false }), cx)
                            }),
                    ),
            )
            .on_ok(move |_, _, cx| {
                remove_folder_and_rescan(path.clone(), cx);
                true
            })
    });
}

/// Remove a folder from settings and rescan whatever remains (a clear+rescan
/// is the simplest way to keep the DB consistent with the configured list).
pub fn remove_folder_and_rescan(path: PathBuf, cx: &mut App) {
    let save_result = cx.global_mut::<SettingsStore>().remove_music_folder(&path);
    if let Err(e) = save_result {
        notify_save_error(cx, e);
    }
    let folders = cx.global::<SettingsStore>().music_folders().to_vec();
    cx.global::<Services>().library.clear_and_rescan(folders);
    crate::library_watcher::rebuild(cx);
}

fn appearance_group(
    blur_mode: BlurBackground,
    desktop: bool,
    blur_intensity_slider: Entity<SliderState>,
    blur_interface_opacity_slider: Entity<SliderState>,
    window_blur_opacity_slider: Entity<SliderState>,
) -> SettingGroup {
    let mut group = SettingGroup::new().item(
        SettingItem::new(
            tr().theme.clone(),
            SettingField::render(|_window, cx: &mut App| {
                crate::pickers::theme_dropdown("settings-theme", Anchor::TopRight, cx)
            }),
        )
        .description(tr().theme_desc.clone()),
    );

    group = group.item(
        SettingItem::new(
            tr().dynamic_theme.clone(),
            SettingField::render(|_window, cx: &mut App| {
                let enabled = cx.global::<SettingsStore>().dynamic_theme();
                h_flex().items_center().justify_end().child(
                    Switch::new("dynamic-theme-toggle")
                        .checked(enabled)
                        .on_click(|new_val, _, cx| {
                            if let Err(e) =
                                cx.global_mut::<SettingsStore>().set_dynamic_theme(*new_val)
                            {
                                notify_save_error(cx, e);
                            }
                        }),
                )
            }),
        )
        .description(tr().dynamic_theme_desc.clone()),
    );

    group = group.item(
        SettingItem::new(
            tr().font_size.clone(),
            SettingField::render(|_window, cx: &mut App| {
                let current = cx.global::<SettingsStore>().font_scale();
                h_flex().items_center().justify_end().child(
                    ButtonGroup::new("font-size-group")
                        .small()
                        .child(
                            Button::new("font-small")
                                .label(tr().font_size_small.clone())
                                .selected(current == FontScale::Small),
                        )
                        .child(
                            Button::new("font-medium")
                                .label(tr().font_size_medium.clone())
                                .selected(current == FontScale::Medium),
                        )
                        .child(
                            Button::new("font-large")
                                .label(tr().font_size_large.clone())
                                .selected(current == FontScale::Large),
                        )
                        .on_click(|clicks: &Vec<usize>, _, cx| {
                            let Some(&ix) = clicks.first() else {
                                return;
                            };
                            let scale = match ix {
                                0 => FontScale::Small,
                                2 => FontScale::Large,
                                _ => FontScale::Medium,
                            };
                            if let Err(e) = cx.global_mut::<SettingsStore>().set_font_scale(scale) {
                                notify_save_error(cx, e);
                            }
                            apply_font_scale(scale, cx);
                            cx.refresh_windows();
                        }),
                )
            }),
        )
        .description(tr().font_size_desc.clone()),
    );

    group = group.item(
        SettingItem::new(
            tr().blur_background.clone(),
            SettingField::render(|_window, cx: &mut App| {
                let desktop = window_blur_chosen(cx);
                let cover = (!desktop).then(|| cx.global::<SettingsStore>().blur_background());
                h_flex().items_center().justify_end().child(
                    ButtonGroup::new("blur-background-group")
                        .small()
                        .child(
                            Button::new("blur-off")
                                .label(tr().blur_background_off.clone())
                                .selected(cover == Some(BlurBackground::Off)),
                        )
                        .child(
                            Button::new("blur-cover")
                                .label(tr().blur_background_cover.clone())
                                .selected(cover == Some(BlurBackground::CoverView)),
                        )
                        .child(
                            Button::new("blur-all")
                                .label(tr().blur_background_all.clone())
                                .selected(cover == Some(BlurBackground::AllViews)),
                        )
                        .when(WINDOW_BLUR_AVAILABLE, |group| {
                            group.child(
                                Button::new("blur-desktop")
                                    .label(tr().blur_background_desktop.clone())
                                    .selected(desktop),
                            )
                        })
                        .on_click(|clicks: &Vec<usize>, _, cx| {
                            let Some(&ix) = clicks.first() else {
                                return;
                            };
                            let store = cx.global_mut::<SettingsStore>();
                            let saved = match ix {
                                0 => store.set_blur_background(BlurBackground::Off),
                                2 => store.set_blur_background(BlurBackground::AllViews),
                                3 => store.set_window_blur(),
                                _ => store.set_blur_background(BlurBackground::CoverView),
                            };
                            if let Err(e) = saved {
                                notify_save_error(cx, e);
                            }
                        }),
                )
            }),
        )
        .description(if desktop {
            tr().blur_background_desktop_desc.clone()
        } else {
            tr().blur_background_desc.clone()
        }),
    );

    if !desktop && blur_mode != BlurBackground::Off {
        group = group.item(
            SettingItem::new(
                tr().blur_intensity.clone(),
                SettingField::render(move |_window, _cx: &mut App| {
                    h_flex()
                        .items_center()
                        .justify_end()
                        .child(div().w(px(160.)).child(Slider::new(&blur_intensity_slider)))
                }),
            )
            .description(tr().blur_intensity_desc.clone()),
        );

        group = group.item(
            SettingItem::new(
                tr().blur_interface_opacity.clone(),
                SettingField::render(move |_window, _cx: &mut App| {
                    h_flex().items_center().justify_end().child(
                        div()
                            .w(px(160.))
                            .child(Slider::new(&blur_interface_opacity_slider)),
                    )
                }),
            )
            .description(tr().blur_interface_opacity_desc.clone()),
        );
    }

    if desktop {
        group = group.item(
            SettingItem::new(
                tr().window_blur_opacity.clone(),
                SettingField::render(move |_window, _cx: &mut App| {
                    h_flex().items_center().justify_end().child(
                        div()
                            .w(px(160.))
                            .child(Slider::new(&window_blur_opacity_slider)),
                    )
                }),
            )
            .description(tr().window_blur_opacity_desc.clone()),
        );
    }

    group
}

fn top_bar_group(show_hog_button: bool, native_rate_mode: bool) -> SettingGroup {
    let mut group = SettingGroup::new()
        .title(tr().settings_top_bar.clone())
        .item(
            SettingItem::new(
                tr().header_in_title_bar.clone(),
                SettingField::render(|_window, cx: &mut App| {
                    let enabled = cx.global::<SettingsStore>().header_in_title_bar();
                    h_flex().items_center().justify_end().child(
                        Switch::new("header-in-title-bar-toggle")
                            .checked(enabled)
                            .on_click(|new_val, _, cx| {
                                if let Err(e) = cx
                                    .global_mut::<SettingsStore>()
                                    .set_header_in_title_bar(*new_val)
                                {
                                    notify_save_error(cx, e);
                                }
                            }),
                    )
                }),
            )
            .description(tr().header_in_title_bar_desc.clone()),
        );

    // The untouched-signal-path toggle: exclusive or native sample rate on
    // macOS, exclusive on Windows, native sample rate on Linux. Hidden when the platform can't offer it at all
    // (Linux without a running PipeWire server).
    if audio_output::native_mode_available() {
        let native_rate =
            cfg!(target_os = "linux") || (cfg!(target_os = "macos") && native_rate_mode);
        let (label, description) = if native_rate {
            (
                tr().native_rate_button.clone(),
                tr().native_rate_button_desc.clone(),
            )
        } else {
            (
                tr().exclusive_mode_button.clone(),
                tr().exclusive_mode_button_desc.clone(),
            )
        };
        group = group.item(
            SettingItem::new(
                label,
                SettingField::render(|_window, cx: &mut App| {
                    let show = cx.global::<SettingsStore>().show_hog_button();
                    h_flex().items_center().justify_end().child(
                        Switch::new("exclusive-mode-toggle").checked(show).on_click(
                            |new_val, _, cx| {
                                if let Err(e) = cx
                                    .global_mut::<SettingsStore>()
                                    .set_show_hog_button(*new_val)
                                {
                                    notify_save_error(cx, e);
                                }
                            },
                        ),
                    )
                }),
            )
            .description(description),
        );
    }

    if cfg!(target_os = "macos") && show_hog_button {
        group = group.item(
            SettingItem::new(
                tr().output_mode.clone(),
                SettingField::render(|_window, cx: &mut App| {
                    let native_rate = cx.global::<SettingsStore>().native_rate_mode();
                    h_flex().items_center().justify_end().child(
                        ButtonGroup::new("output-mode-group")
                            .small()
                            .child(
                                Button::new("output-mode-exclusive")
                                    .label(tr().exclusive_mode_title.clone())
                                    .selected(!native_rate),
                            )
                            .child(
                                Button::new("output-mode-native-rate")
                                    .label(tr().native_rate_title.clone())
                                    .selected(native_rate),
                            )
                            .on_click(|clicks: &Vec<usize>, _, cx| {
                                let Some(&ix) = clicks.first() else {
                                    return;
                                };
                                let on = ix == 1;
                                if let Err(e) =
                                    cx.global_mut::<SettingsStore>().set_native_rate_mode(on)
                                {
                                    notify_save_error(cx, e);
                                }
                                cx.global::<Services>().output.set_native_rate(on);
                                crate::services::publish_remote_state(cx);
                                crate::media_bridge::republish_volume(cx);
                            }),
                    )
                }),
            )
            .description(tr().output_mode_desc.clone()),
        );
    }

    if audio_output::native_mode_available() && show_hog_button {
        group = group.item(
            SettingItem::new(
                tr().bit_perfect_indicator.clone(),
                SettingField::render(|_window, cx: &mut App| {
                    let show = cx.global::<SettingsStore>().show_bit_perfect_indicator();
                    h_flex().items_center().justify_end().child(
                        Switch::new("bit-perfect-indicator-toggle")
                            .checked(show)
                            .on_click(|new_val, _, cx| {
                                if let Err(e) = cx
                                    .global_mut::<SettingsStore>()
                                    .set_show_bit_perfect_indicator(*new_val)
                                {
                                    notify_save_error(cx, e);
                                }
                            }),
                    )
                }),
            )
            .description(tr().bit_perfect_indicator_desc.clone()),
        );
    }

    group.item(
        SettingItem::new(
            tr().device_picker_button.clone(),
            SettingField::render(|_window, cx: &mut App| {
                let show = cx.global::<SettingsStore>().show_device_picker();
                h_flex().items_center().justify_end().child(
                    Switch::new("device-picker-toggle")
                        .checked(show)
                        .on_click(|new_val, _, cx| {
                            if let Err(e) = cx
                                .global_mut::<SettingsStore>()
                                .set_show_device_picker(*new_val)
                            {
                                notify_save_error(cx, e);
                            }
                            let output = &cx.global::<Services>().output;
                            output.set_follow_default(!*new_val);
                            if !*new_val {
                                output.follow_system_default();
                            }
                        }),
                )
            }),
        )
        .description(tr().device_picker_button_desc.clone()),
    )
}

fn features_group() -> SettingGroup {
    SettingGroup::new()
        .title(tr().settings_features.clone())
        .item(
            SettingItem::new(
                tr().tab_genres.clone(),
                SettingField::render(|_window, cx: &mut App| {
                    let enabled = cx.global::<SettingsStore>().genres_enabled();
                    h_flex().items_center().justify_end().child(
                        Switch::new("genres-enabled-toggle")
                            .checked(enabled)
                            .on_click(|new_val, _, cx| {
                                if let Err(e) = cx
                                    .global_mut::<SettingsStore>()
                                    .set_genres_enabled(*new_val)
                                {
                                    notify_save_error(cx, e);
                                }
                            }),
                    )
                }),
            )
            .description(tr().genres_desc.clone()),
        )
        .item(
            SettingItem::new(
                tr().liked_tracks.clone(),
                SettingField::render(|_window, cx: &mut App| {
                    let enabled = cx.global::<SettingsStore>().liked_enabled();
                    h_flex().items_center().justify_end().child(
                        Switch::new("liked-enabled-toggle")
                            .checked(enabled)
                            .on_click(|new_val, _, cx| {
                                if let Err(e) =
                                    cx.global_mut::<SettingsStore>().set_liked_enabled(*new_val)
                                {
                                    notify_save_error(cx, e);
                                }
                            }),
                    )
                }),
            )
            .description(tr().liked_tracks_desc.clone()),
        )
        .item(
            SettingItem::new(
                tr().tab_playlists.clone(),
                SettingField::render(|_window, cx: &mut App| {
                    let enabled = cx.global::<SettingsStore>().playlists_enabled();
                    h_flex().items_center().justify_end().child(
                        Switch::new("playlists-enabled-toggle")
                            .checked(enabled)
                            .on_click(|new_val, _, cx| {
                                if let Err(e) = cx
                                    .global_mut::<SettingsStore>()
                                    .set_playlists_enabled(*new_val)
                                {
                                    notify_save_error(cx, e);
                                }
                            }),
                    )
                }),
            )
            .description(tr().playlists_desc.clone()),
        )
        .item(
            SettingItem::new(
                ui_resources::i18n::tools_strings().tools.clone(),
                SettingField::render(|_window, cx: &mut App| {
                    let enabled = cx.global::<SettingsStore>().tools_enabled();
                    h_flex().items_center().justify_end().child(
                        Switch::new("tools-enabled-toggle")
                            .checked(enabled)
                            .on_click(|new_val, _, cx| {
                                if let Err(e) =
                                    cx.global_mut::<SettingsStore>().set_tools_enabled(*new_val)
                                {
                                    notify_save_error(cx, e);
                                }
                            }),
                    )
                }),
            )
            .description(ui_resources::i18n::tools_strings().tools_desc.clone()),
        )
        .item(
            SettingItem::new(
                tr().tag_editor.clone(),
                SettingField::render(|_window, cx: &mut App| {
                    let enabled = cx.global::<SettingsStore>().tag_editor_enabled();
                    h_flex().items_center().justify_end().child(
                        Switch::new("tag-editor-toggle").checked(enabled).on_click(
                            |new_val, _, cx| {
                                if let Err(e) = cx
                                    .global_mut::<SettingsStore>()
                                    .set_tag_editor_enabled(*new_val)
                                {
                                    notify_save_error(cx, e);
                                }
                            },
                        ),
                    )
                }),
            )
            .description(tr().tag_editor_desc.clone()),
        )
}

fn similar_group() -> SettingGroup {
    let strings = similar_strings();
    SettingGroup::new()
        .title(strings.settings_title.clone())
        .item(
            SettingItem::new(
                tr().similar_tracks.clone(),
                SettingField::render(|_window, cx: &mut App| {
                    let missing = crate::similar_tracks::gpu_missing(cx);
                    let enabled = cx.global::<SettingsStore>().similar_tracks_enabled() && !missing;
                    h_flex()
                        .items_center()
                        .justify_end()
                        .gap_2()
                        .when(missing, |row| {
                            row.child(
                                div()
                                    .text_sm()
                                    .text_color(Colors::muted_foreground(cx))
                                    .child(similar_strings().no_gpu_short.clone()),
                            )
                        })
                        .when(crate::similar_tracks::is_running(cx), |row| {
                            row.child(
                                Button::new("similar-tracks-indexing")
                                    .small()
                                    .label(similar_strings().indexing.clone())
                                    .on_click(|_, window, cx| {
                                        crate::similar_tracks::open_indexing(window, cx)
                                    }),
                            )
                        })
                        .child(
                            Switch::new("similar-tracks-toggle")
                                .checked(enabled)
                                .disabled(missing)
                                .on_click(|new_val, _, cx| {
                                    if let Err(e) = cx
                                        .global_mut::<SettingsStore>()
                                        .set_similar_tracks_enabled(*new_val)
                                    {
                                        notify_save_error(cx, e);
                                    }
                                    crate::similar_tracks::set_enabled(*new_val, cx);
                                }),
                        )
                }),
            )
            .description(tr().similar_tracks_desc.clone()),
        )
        .item(
            SettingItem::new(
                strings.autoplay.clone(),
                SettingField::render(|_window, cx: &mut App| {
                    let settings = cx.global::<SettingsStore>();
                    let on = settings.similar_tracks_enabled()
                        && !crate::similar_tracks::gpu_missing(cx);
                    let autoplay = settings.similar_autoplay();
                    h_flex().items_center().justify_end().child(
                        Switch::new("similar-autoplay-toggle")
                            .checked(autoplay && on)
                            .disabled(!on)
                            .on_click(|new_val, _, cx| {
                                if let Err(e) = cx
                                    .global_mut::<SettingsStore>()
                                    .set_similar_autoplay(*new_val)
                                {
                                    notify_save_error(cx, e);
                                }
                            }),
                    )
                }),
            )
            .description(strings.autoplay_desc.clone()),
        )
        .item(
            SettingItem::new(
                strings.genres.clone(),
                SettingField::render(|_window, cx: &mut App| {
                    let settings = cx.global::<SettingsStore>();
                    let on = settings.similar_tracks_enabled()
                        && !crate::similar_tracks::gpu_missing(cx);
                    let shown = settings.sound_genres_shown();
                    h_flex().items_center().justify_end().child(
                        Switch::new("sound-genres-toggle")
                            .checked(shown && on)
                            .disabled(!on)
                            .on_click(|new_val, _, cx| {
                                if let Err(e) = cx
                                    .global_mut::<SettingsStore>()
                                    .set_sound_genres_shown(*new_val)
                                {
                                    notify_save_error(cx, e);
                                }
                            }),
                    )
                }),
            )
            .description(strings.genres_desc.clone()),
        )
}

fn general_group(remote_port_input: Entity<InputState>) -> SettingGroup {
    let mut group = SettingGroup::new().item(language_field());

    if updater::is_supported() {
        group = group.item(
            SettingItem::new(
                tr().automatic_updates.clone(),
                SettingField::render(|_window, cx: &mut App| {
                    let enabled = cx.global::<SettingsStore>().auto_update();
                    h_flex().items_center().justify_end().child(
                        Switch::new("auto-update-toggle").checked(enabled).on_click(
                            |new_val, _, cx| {
                                if let Err(e) =
                                    cx.global_mut::<SettingsStore>().set_auto_update(*new_val)
                                {
                                    notify_save_error(cx, e);
                                }
                                updater::set_enabled(cx, *new_val);
                            },
                        ),
                    )
                }),
            )
            .description(tr().automatic_updates_desc.clone()),
        );
    }

    #[cfg(not(target_os = "macos"))]
    {
        group = group.item(close_to_tray_item());
    }

    group = group.item(normalization_item());

    group = group.item(
        SettingItem::new(
            tr().lyrics_from_internet.clone(),
            SettingField::render(|_window, cx: &mut App| {
                let enabled = cx.global::<SettingsStore>().lyrics_from_internet();
                h_flex().items_center().justify_end().child(
                    Switch::new("lyrics-from-internet-toggle")
                        .checked(enabled)
                        .on_click(|new_val, _, cx| {
                            if let Err(e) = cx
                                .global_mut::<SettingsStore>()
                                .set_lyrics_from_internet(*new_val)
                            {
                                notify_save_error(cx, e);
                            }
                        }),
                )
            }),
        )
        .description(tr().lyrics_from_internet_desc.clone()),
    );

    group = group.item(
        SettingItem::new(
            tr().lyrics_prefer_web.clone(),
            SettingField::render(|_window, cx: &mut App| {
                let settings = cx.global::<SettingsStore>();
                let enabled = settings.lyrics_prefer_web_setting();
                let online = settings.lyrics_from_internet();
                h_flex().items_center().justify_end().child(
                    Switch::new("lyrics-prefer-web-toggle")
                        .checked(enabled && online)
                        .disabled(!online)
                        .on_click(|new_val, _, cx| {
                            if let Err(e) = cx
                                .global_mut::<SettingsStore>()
                                .set_lyrics_prefer_web(*new_val)
                            {
                                notify_save_error(cx, e);
                            }
                        }),
                )
            }),
        )
        .description(tr().lyrics_prefer_web_desc.clone()),
    );

    let artist_strings = artist_card_strings_for(active());
    group = group.item(
        SettingItem::new(
            artist_strings.setting.clone(),
            SettingField::render(|_window, cx: &mut App| {
                let enabled = cx.global::<SettingsStore>().artist_info_from_internet();
                h_flex().items_center().justify_end().child(
                    Switch::new("artist-info-from-internet-toggle")
                        .checked(enabled)
                        .on_click(|new_val, _, cx| {
                            if let Err(e) = cx
                                .global_mut::<SettingsStore>()
                                .set_artist_info_from_internet(*new_val)
                            {
                                notify_save_error(cx, e);
                            }
                        }),
                )
            }),
        )
        .description(artist_strings.setting_desc.clone()),
    );

    group = group.item(
        SettingItem::new(
            tr().remote_control.clone(),
            SettingField::render(|_window, cx: &mut App| {
                let enabled = cx.global::<SettingsStore>().remote_enabled();
                h_flex().items_center().justify_end().child(
                    Switch::new("remote-enabled-toggle")
                        .checked(enabled)
                        .on_click(|new_val, _, cx| {
                            if let Err(e) = cx
                                .global_mut::<SettingsStore>()
                                .set_remote_enabled(*new_val)
                            {
                                notify_save_error(cx, e);
                            }
                            crate::services::apply_remote_state(cx);
                        }),
                )
            }),
        )
        .description(tr().remote_control_desc.clone()),
    );

    group = group.item(
        SettingItem::new(
            tr().remote_port.clone(),
            SettingField::render(move |_window, cx: &mut App| {
                let enabled = cx.global::<SettingsStore>().remote_enabled();
                h_flex()
                    .items_center()
                    .gap_2()
                    .justify_end()
                    .child(
                        div()
                            .w(px(120.))
                            .child(Input::new(&remote_port_input).small()),
                    )
                    .child(
                        Button::new("open-web-player")
                            .small()
                            .disabled(!enabled)
                            .icon(Icon::default().path("icons/external-link.svg"))
                            .tooltip(tr().open_in_browser.clone())
                            .on_click(|_, _, cx| {
                                let port = cx.global::<SettingsStore>().remote_port();
                                cx.open_url(&format!("http://localhost:{port}"));
                            }),
                    )
            }),
        )
        .description(tr().remote_port_desc.clone()),
    );

    if discord::is_available() {
        group = group.item(discord_item());
    }

    group.item(SettingItem::new(
        tr().version.clone(),
        SettingField::render(|_window, cx: &mut App| {
            h_flex().items_center().justify_end().child(
                div()
                    .text_sm()
                    .text_color(Colors::muted_foreground(cx))
                    .child(env!("CARGO_PKG_VERSION")),
            )
        }),
    ))
}

const FEEDBACK_TELEGRAM: &str = concat!("t.me", "/", "popov", "psk");
const FEEDBACK_EMAIL: &str = concat!("popov", ".", "psk", "@", "gmail", ".", "com");
const FEEDBACK_GITHUB: &str = "github.com/popovpsk/pawse";

fn normalization_item() -> SettingItem {
    let strings = normalization_strings();
    SettingItem::new(
        strings.setting.clone(),
        SettingField::render(|_window, cx: &mut App| {
            let enabled = cx.global::<SettingsStore>().volume_normalization();
            h_flex().items_center().justify_end().child(
                Switch::new("volume-normalization-toggle")
                    .checked(enabled)
                    .on_click(|new_val, _, cx| {
                        if let Err(e) = cx
                            .global_mut::<SettingsStore>()
                            .set_volume_normalization(*new_val)
                        {
                            notify_save_error(cx, e);
                        }
                        crate::normalization::set_enabled(*new_val, cx);
                    }),
            )
        }),
    )
    .description(strings.setting_desc.clone())
}

fn feedback_group() -> SettingGroup {
    SettingGroup::new()
        .title(tr().feedback.clone())
        .description(tr().feedback_desc.clone())
        .item(SettingItem::new(
            SharedString::new_static("Telegram"),
            SettingField::render(|_window, cx: &mut App| {
                h_flex()
                    .items_center()
                    .gap_2()
                    .justify_end()
                    .child(
                        div()
                            .text_sm()
                            .text_color(Colors::muted_foreground(cx))
                            .child(SharedString::new_static(FEEDBACK_TELEGRAM)),
                    )
                    .child(
                        Button::new("feedback-telegram")
                            .small()
                            .icon(Icon::default().path("icons/external-link.svg"))
                            .tooltip(tr().open_in_browser.clone())
                            .on_click(|_, _, cx| {
                                cx.open_url(&format!("https://{FEEDBACK_TELEGRAM}"));
                            }),
                    )
            }),
        ))
        .item(SettingItem::new(
            tr().email.clone(),
            SettingField::render(|_window, cx: &mut App| {
                h_flex()
                    .items_center()
                    .gap_2()
                    .justify_end()
                    .child(
                        div()
                            .text_sm()
                            .text_color(Colors::muted_foreground(cx))
                            .child(SharedString::new_static(FEEDBACK_EMAIL)),
                    )
                    .child(
                        Button::new("feedback-email-copy")
                            .small()
                            .icon(Icon::default().path("icons/copy.svg"))
                            .tooltip(tr().copy.clone())
                            .on_click(|_, window, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    FEEDBACK_EMAIL.to_string(),
                                ));
                                window.push_notification(
                                    Notification::success(tr().copied_to_clipboard.clone()),
                                    cx,
                                );
                            }),
                    )
            }),
        ))
        .item(SettingItem::new(
            SharedString::new_static("GitHub"),
            SettingField::render(|_window, cx: &mut App| {
                h_flex()
                    .items_center()
                    .gap_2()
                    .justify_end()
                    .child(
                        div()
                            .text_sm()
                            .text_color(Colors::muted_foreground(cx))
                            .child(SharedString::new_static(FEEDBACK_GITHUB)),
                    )
                    .child(
                        Button::new("feedback-github")
                            .small()
                            .icon(Icon::default().path("icons/external-link.svg"))
                            .tooltip(tr().open_in_browser.clone())
                            .on_click(|_, _, cx| {
                                cx.open_url(&format!("https://{FEEDBACK_GITHUB}"));
                            }),
                    )
            }),
        ))
}

#[cfg(not(target_os = "macos"))]
fn close_to_tray_item() -> SettingItem {
    let strings = ui_resources::i18n::tray_strings();
    let description = if cfg!(target_os = "linux") {
        SharedString::from(format!(
            "{} {}",
            strings.close_to_tray_desc, strings.no_tray_hint
        ))
    } else {
        strings.close_to_tray_desc.clone()
    };
    SettingItem::new(
        strings.close_to_tray.clone(),
        SettingField::render(|_window, cx: &mut App| {
            let enabled = cx.global::<SettingsStore>().close_to_tray();
            h_flex().items_center().justify_end().child(
                Switch::new("close-to-tray-toggle")
                    .checked(enabled)
                    .on_click(|new_val, _, cx| {
                        if let Err(e) = cx.global_mut::<SettingsStore>().set_close_to_tray(*new_val)
                        {
                            notify_save_error(cx, e);
                        }
                    }),
            )
        }),
    )
    .description(description)
}

fn discord_item() -> SettingItem {
    SettingItem::new(
        tr().discord_share.clone(),
        SettingField::render(|_window, cx: &mut App| {
            let enabled = cx.global::<SettingsStore>().discord_enabled();
            h_flex().items_center().justify_end().child(
                Switch::new("discord-enabled-toggle")
                    .checked(enabled)
                    .on_click(|new_val, _, cx| {
                        if let Err(e) = cx
                            .global_mut::<SettingsStore>()
                            .set_discord_enabled(*new_val)
                        {
                            notify_save_error(cx, e);
                        }
                        crate::discord_bridge::set_enabled(cx, *new_val);
                    }),
            )
        }),
    )
    .description(tr().discord_share_desc.clone())
}

fn streaming_group() -> SettingGroup {
    let strings = cast_strings();
    SettingGroup::new()
        .title(strings.streaming.clone())
        .item(
            SettingItem::new(
                strings.cast_enabled.clone(),
                SettingField::render(|_window, cx: &mut App| {
                    let enabled = cx.global::<SettingsStore>().cast_enabled();
                    h_flex().items_center().justify_end().child(
                        Switch::new("cast-enabled-toggle")
                            .checked(enabled)
                            .on_click(|new_val, _, cx| {
                                if let Err(e) =
                                    cx.global_mut::<SettingsStore>().set_cast_enabled(*new_val)
                                {
                                    notify_save_error(cx, e);
                                }
                                crate::cast::set_enabled(*new_val, cx);
                            }),
                    )
                }),
            )
            .description(strings.cast_enabled_desc.clone()),
        )
        .item(
            SettingItem::new(
                strings.device_volume.clone(),
                SettingField::render(|_window, cx: &mut App| {
                    let settings = cx.global::<SettingsStore>();
                    let enabled = settings.cast_enabled();
                    h_flex().items_center().justify_end().child(
                        Switch::new("cast-device-volume-toggle")
                            .checked(enabled && settings.cast_device_volume())
                            .disabled(!enabled)
                            .on_click(|new_val, _, cx| {
                                if let Err(e) = cx
                                    .global_mut::<SettingsStore>()
                                    .set_cast_device_volume(*new_val)
                                {
                                    notify_save_error(cx, e);
                                }
                                crate::cast::volume_mode_changed(cx);
                            }),
                    )
                }),
            )
            .description(strings.device_volume_desc.clone()),
        )
}

fn now_playing_group() -> SettingGroup {
    SettingGroup::new()
        .title(tr().settings_now_playing.clone())
        .item(
            SettingItem::new(
                tr().now_playing_details.clone(),
                SettingField::render(|_window, cx: &mut App| {
                    let current = cx.global::<SettingsStore>().now_playing_details();
                    h_flex().items_center().justify_end().child(
                        ButtonGroup::new("now-playing-details-group")
                            .small()
                            .child(
                                Button::new("now-playing-details-specs")
                                    .label(tr().now_playing_details_specs.clone())
                                    .selected(current == NowPlayingDetails::Specs),
                            )
                            .child(
                                Button::new("now-playing-details-year")
                                    .label(tr().album_year.clone())
                                    .selected(current == NowPlayingDetails::Year),
                            )
                            .child(
                                Button::new("now-playing-details-album")
                                    .label(tr().now_playing_details_album.clone())
                                    .selected(current == NowPlayingDetails::Album),
                            )
                            .child(
                                Button::new("now-playing-details-hidden")
                                    .label(tr().albums_artist_hidden.clone())
                                    .selected(current == NowPlayingDetails::Hidden),
                            )
                            .on_click(|clicks: &Vec<usize>, _, cx| {
                                let Some(&ix) = clicks.first() else {
                                    return;
                                };
                                let details = match ix {
                                    1 => NowPlayingDetails::Year,
                                    2 => NowPlayingDetails::Album,
                                    3 => NowPlayingDetails::Hidden,
                                    _ => NowPlayingDetails::Specs,
                                };
                                if let Err(e) = cx
                                    .global_mut::<SettingsStore>()
                                    .set_now_playing_details(details)
                                {
                                    notify_save_error(cx, e);
                                }
                            }),
                    )
                }),
            )
            .description(tr().now_playing_details_desc.clone()),
        )
        .item(
            SettingItem::new(
                tr().repeat_shuffle.clone(),
                SettingField::render(|_window, cx: &mut App| {
                    let show = cx.global::<SettingsStore>().show_repeat_shuffle();
                    h_flex().items_center().justify_end().child(
                        Switch::new("repeat-shuffle-toggle").checked(show).on_click(
                            |new_val, _, cx| {
                                if let Err(e) = cx
                                    .global_mut::<SettingsStore>()
                                    .set_show_repeat_shuffle(*new_val)
                                {
                                    notify_save_error(cx, e);
                                }
                            },
                        ),
                    )
                }),
            )
            .description(tr().repeat_shuffle_desc.clone()),
        )
        .item(
            SettingItem::new(
                tr().time_labels.clone(),
                SettingField::render(|_window, cx: &mut App| {
                    let show = cx.global::<SettingsStore>().show_time_labels();
                    h_flex().items_center().justify_end().child(
                        Switch::new("time-labels-toggle").checked(show).on_click(
                            |new_val, _, cx| {
                                if let Err(e) = cx
                                    .global_mut::<SettingsStore>()
                                    .set_show_time_labels(*new_val)
                                {
                                    notify_save_error(cx, e);
                                }
                            },
                        ),
                    )
                }),
            )
            .description(tr().time_labels_desc.clone()),
        )
}

fn cover_view_group() -> SettingGroup {
    let group = SettingGroup::new()
        .title(tr().cover_mode.clone())
        .item(
            SettingItem::new(
                tr().artist_name.clone(),
                SettingField::render(|_window, cx: &mut App| {
                    let show = cx.global::<SettingsStore>().cover_show_artist();
                    h_flex().items_center().justify_end().child(
                        Switch::new("cover-artist-toggle").checked(show).on_click(
                            |new_val, _, cx| {
                                if let Err(e) = cx
                                    .global_mut::<SettingsStore>()
                                    .set_cover_show_artist(*new_val)
                                {
                                    notify_save_error(cx, e);
                                }
                            },
                        ),
                    )
                }),
            )
            .description(tr().cover_artist_desc.clone()),
        )
        .item(
            SettingItem::new(
                tr().cover_progress.clone(),
                SettingField::render(|_window, cx: &mut App| {
                    let show = cx.global::<SettingsStore>().cover_show_progress();
                    h_flex().items_center().justify_end().child(
                        Switch::new("cover-progress-toggle").checked(show).on_click(
                            |new_val, _, cx| {
                                if let Err(e) = cx
                                    .global_mut::<SettingsStore>()
                                    .set_cover_show_progress(*new_val)
                                {
                                    notify_save_error(cx, e);
                                }
                            },
                        ),
                    )
                }),
            )
            .description(tr().cover_progress_desc.clone()),
        )
        .item(
            SettingItem::new(
                tr().cover_controls.clone(),
                SettingField::render(|_window, cx: &mut App| {
                    let show = cx.global::<SettingsStore>().cover_show_controls();
                    h_flex().items_center().justify_end().child(
                        Switch::new("cover-controls-toggle").checked(show).on_click(
                            |new_val, _, cx| {
                                if let Err(e) = cx
                                    .global_mut::<SettingsStore>()
                                    .set_cover_show_controls(*new_val)
                                {
                                    notify_save_error(cx, e);
                                }
                            },
                        ),
                    )
                }),
            )
            .description(tr().cover_controls_desc.clone()),
        );
    if cfg!(target_os = "macos") {
        return group;
    }
    group.item(full_screen_mode_item())
}

fn full_screen_mode_item() -> SettingItem {
    SettingItem::new(
        tr().full_screen.clone(),
        SettingField::render(|_window, cx: &mut App| {
            let current = cx.global::<SettingsStore>().full_screen_mode();
            h_flex().items_center().justify_end().child(
                ButtonGroup::new("full-screen-mode-group")
                    .small()
                    .child(
                        Button::new("full-screen-system")
                            .label(tr().full_screen_system.clone())
                            .selected(current == FullScreenMode::System),
                    )
                    .child(
                        Button::new("full-screen-windowed")
                            .label(tr().full_screen_windowed.clone())
                            .selected(current == FullScreenMode::Windowed),
                    )
                    .on_click(|clicks: &Vec<usize>, _, cx| {
                        let Some(&ix) = clicks.first() else {
                            return;
                        };
                        let mode = match ix {
                            0 => FullScreenMode::System,
                            _ => FullScreenMode::Windowed,
                        };
                        if let Err(e) = cx.global_mut::<SettingsStore>().set_full_screen_mode(mode)
                        {
                            notify_save_error(cx, e);
                        }
                    }),
            )
        }),
    )
    .description(tr().full_screen_desc.clone())
}

fn queue_group() -> SettingGroup {
    SettingGroup::new()
        .title(tr().queue.clone())
        .item(
            SettingItem::new(
                tr().track_duration.clone(),
                SettingField::render(|_window, cx: &mut App| {
                    let show = cx.global::<SettingsStore>().show_track_duration();
                    h_flex().items_center().justify_end().child(
                        Switch::new("track-duration-toggle").checked(show).on_click(
                            |new_val, _, cx| {
                                if let Err(e) = cx
                                    .global_mut::<SettingsStore>()
                                    .set_show_track_duration(*new_val)
                                {
                                    notify_save_error(cx, e);
                                }
                            },
                        ),
                    )
                }),
            )
            .description(tr().track_duration_desc.clone()),
        )
        .item(
            SettingItem::new(
                tr().action_buttons.clone(),
                SettingField::render(|_window, cx: &mut App| {
                    let show = cx.global::<SettingsStore>().show_queue_actions();
                    h_flex().items_center().justify_end().child(
                        Switch::new("queue-actions-toggle").checked(show).on_click(
                            |new_val, _, cx| {
                                if let Err(e) = cx
                                    .global_mut::<SettingsStore>()
                                    .set_show_queue_actions(*new_val)
                                {
                                    notify_save_error(cx, e);
                                }
                            },
                        ),
                    )
                }),
            )
            .description(tr().action_buttons_desc.clone()),
        )
        .item(
            SettingItem::new(
                tr().artist_name.clone(),
                SettingField::render(|_window, cx: &mut App| {
                    let show = cx.global::<SettingsStore>().show_queue_artist();
                    h_flex().items_center().justify_end().child(
                        Switch::new("queue-artist-toggle").checked(show).on_click(
                            |new_val, _, cx| {
                                if let Err(e) = cx
                                    .global_mut::<SettingsStore>()
                                    .set_show_queue_artist(*new_val)
                                {
                                    notify_save_error(cx, e);
                                }
                            },
                        ),
                    )
                }),
            )
            .description(tr().artist_name_desc.clone()),
        )
        .item(
            SettingItem::new(
                tr().queue_deduplication.clone(),
                SettingField::render(|_window, cx: &mut App| {
                    let enabled = cx.global::<SettingsStore>().queue_deduplication();
                    h_flex().items_center().justify_end().child(
                        Switch::new("queue-dedup-toggle").checked(enabled).on_click(
                            |new_val, _, cx| {
                                if let Err(e) = cx
                                    .global_mut::<SettingsStore>()
                                    .set_queue_deduplication(*new_val)
                                {
                                    notify_save_error(cx, e);
                                }
                            },
                        ),
                    )
                }),
            )
            .description(tr().queue_deduplication_desc.clone()),
        )
}

fn lyrics_group(slider: Entity<SliderState>) -> SettingGroup {
    SettingGroup::new()
        .title(tr().lyrics.clone())
        .item(
            SettingItem::new(
                tr().lyrics_font.clone(),
                SettingField::render(move |_window, cx: &mut App| {
                    let settings = cx.global::<SettingsStore>();
                    let (bold, italic) = (settings.lyrics_bold(), settings.lyrics_italic());
                    let size = slider.read(cx).value().start();
                    h_flex()
                        .items_center()
                        .gap_3()
                        .child(
                            ButtonGroup::new("lyrics-style-group")
                                .small()
                                .multiple(true)
                                .child(
                                    Button::new("lyrics-bold")
                                        .icon(Icon::default().path("icons/bold.svg"))
                                        .tooltip(tr().lyrics_bold.clone())
                                        .selected(bold),
                                )
                                .child(
                                    Button::new("lyrics-italic")
                                        .icon(Icon::default().path("icons/italic.svg"))
                                        .tooltip(tr().lyrics_italic.clone())
                                        .selected(italic),
                                )
                                .on_click(|selected: &Vec<usize>, _, cx| {
                                    let bold = selected.contains(&0);
                                    let italic = selected.contains(&1);
                                    if let Err(e) = cx
                                        .global_mut::<SettingsStore>()
                                        .set_lyrics_style(bold, italic)
                                    {
                                        notify_save_error(cx, e);
                                    }
                                }),
                        )
                        .child(
                            div()
                                .w(px(38.))
                                .text_sm()
                                .text_color(Colors::muted_foreground(cx))
                                .child(format!("{} px", size as i32)),
                        )
                        .child(div().w(px(160.)).child(Slider::new(&slider)))
                }),
            )
            .description(tr().lyrics_font_desc.clone()),
        )
        .item(
            SettingItem::new(
                tr().lyrics_karaoke.clone(),
                SettingField::render(|_window, cx: &mut App| {
                    let enabled = cx.global::<SettingsStore>().lyrics_karaoke_fill();
                    h_flex().items_center().justify_end().child(
                        Switch::new("lyrics-karaoke-toggle")
                            .checked(enabled)
                            .on_click(|new_val, _, cx| {
                                if let Err(e) = cx
                                    .global_mut::<SettingsStore>()
                                    .set_lyrics_karaoke_fill(*new_val)
                                {
                                    notify_save_error(cx, e);
                                }
                            }),
                    )
                }),
            )
            .description(tr().lyrics_karaoke_desc.clone()),
        )
        .item(
            SettingItem::new(
                tr().lyrics_dim_inactive.clone(),
                SettingField::render(|_window, cx: &mut App| {
                    let enabled = cx.global::<SettingsStore>().lyrics_dim_inactive();
                    h_flex().items_center().justify_end().child(
                        Switch::new("lyrics-dim-inactive-toggle")
                            .checked(enabled)
                            .on_click(|new_val, _, cx| {
                                if let Err(e) = cx
                                    .global_mut::<SettingsStore>()
                                    .set_lyrics_dim_inactive(*new_val)
                                {
                                    notify_save_error(cx, e);
                                }
                            }),
                    )
                }),
            )
            .description(tr().lyrics_dim_inactive_desc.clone()),
        )
        .item(
            SettingItem::new(
                tr().lyrics_blur.clone(),
                SettingField::render(|_window, cx: &mut App| {
                    let enabled = cx.global::<SettingsStore>().lyrics_blur();
                    h_flex().items_center().justify_end().child(
                        Switch::new("lyrics-blur-toggle").checked(enabled).on_click(
                            |new_val, _, cx| {
                                if let Err(e) =
                                    cx.global_mut::<SettingsStore>().set_lyrics_blur(*new_val)
                                {
                                    notify_save_error(cx, e);
                                }
                            },
                        ),
                    )
                }),
            )
            .description(tr().lyrics_blur_desc.clone()),
        )
        .item(
            SettingItem::new(
                tr().lyrics_wave.clone(),
                SettingField::render(|_window, cx: &mut App| {
                    let enabled = cx.global::<SettingsStore>().lyrics_wave();
                    h_flex().items_center().justify_end().child(
                        Switch::new("lyrics-wave-toggle").checked(enabled).on_click(
                            |new_val, _, cx| {
                                if let Err(e) =
                                    cx.global_mut::<SettingsStore>().set_lyrics_wave(*new_val)
                                {
                                    notify_save_error(cx, e);
                                }
                            },
                        ),
                    )
                }),
            )
            .description(tr().lyrics_wave_desc.clone()),
        )
}

fn local_folders_group(sources: Entity<crate::library_sources::LibrarySources>) -> SettingGroup {
    SettingGroup::new()
        .title(tr().local_folders.clone())
        .item(SettingItem::unlabeled(SettingField::render(
            move |_window, cx: &mut App| {
                let state = sources.read(cx);
                let is_scanning = cx.global::<Services>().library.is_scanning();
                let muted_fg = Colors::muted_foreground(cx);

                let (row_bg, row_border) = row_colors(cx);
                let mut list = v_flex().gap_2().w_full();

                for folder in state.local() {
                    let path = &folder.row.path;
                    let path_for_finder = path.clone();
                    let path_for_remove = path.clone();
                    let finder_id = format!("show-{}", path.display());
                    let remove_id = format!("remove-{}", path.display());
                    let status_color = match folder.row.status {
                        crate::library_sources::SourceStatus::Online => Colors::primary(cx),
                        crate::library_sources::SourceStatus::Offline => Colors::danger(cx),
                        crate::library_sources::SourceStatus::Scanning => muted_fg,
                    };

                    list = list.child(
                        v_flex()
                            .gap_1()
                            .px_3()
                            .py_2()
                            .rounded(px(6.))
                            .bg(row_bg)
                            .border_1()
                            .border_color(row_border)
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        Icon::new(IconName::Folder)
                                            .with_size(px(ICON_SIZE))
                                            .flex_shrink_0()
                                            .text_color(muted_fg),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.))
                                            .text_sm()
                                            .text_color(Colors::foreground(cx))
                                            .child(folder.row.location.clone()),
                                    )
                                    .child(
                                        Button::new(SharedString::from(finder_id))
                                            .small()
                                            .label(tr().reveal_folder.clone())
                                            .on_click(move |_, _, _| {
                                                reveal_in_file_manager(&path_for_finder);
                                            }),
                                    )
                                    .child(
                                        Button::new(SharedString::from(remove_id))
                                            .small()
                                            .label(tr().remove.clone())
                                            .on_click(
                                                move |_, window: &mut Window, app_cx: &mut App| {
                                                    confirm_remove_folder(
                                                        path_for_remove.clone(),
                                                        window,
                                                        app_cx,
                                                    );
                                                },
                                            ),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .w_full()
                                    .pl(px(ICON_SIZE + 8.))
                                    .items_center()
                                    .text_sm()
                                    .text_color(muted_fg)
                                    .child(
                                        div()
                                            .min_w(px(0.))
                                            .w(px(COUNT_COLUMN))
                                            .child(folder.count_label.clone()),
                                    )
                                    .child(div().flex_1())
                                    .child(
                                        h_flex()
                                            .flex_shrink_0()
                                            .gap_1p5()
                                            .items_center()
                                            .child(
                                                div().size(px(8.)).rounded_full().bg(status_color),
                                            )
                                            .child(
                                                div()
                                                    .text_color(status_color)
                                                    .child(folder.status_label.clone()),
                                            ),
                                    ),
                            ),
                    );
                }

                let list = (!state.local().is_empty()).then_some(list);
                v_flex().gap_3().w_full().children(list).child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("add-folder")
                                .small()
                                .label(tr().add_folder.clone())
                                .on_click(|_, _, cx| pick_and_add_folder(cx)),
                        )
                        .child(
                            Button::new("rescan-library")
                                .small()
                                .disabled(is_scanning)
                                .label(tr().rescan_library.clone())
                                .on_click(|_, _, cx| force_rescan(cx)),
                        ),
                )
            },
        )))
}

fn language_field() -> SettingItem {
    SettingItem::new(
        tr().language.clone(),
        SettingField::render(|_window, cx: &mut App| {
            crate::pickers::language_dropdown("settings-language", Anchor::TopRight, cx)
        }),
    )
    .description(tr().language_desc.clone())
}
