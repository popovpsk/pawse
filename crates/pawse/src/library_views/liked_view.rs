use std::rc::Rc;

use audio_engine::EngineEvent;
use gpui::prelude::FluentBuilder;
use gpui::{
    AppContext, Context, ElementId, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Pixels, Render, SharedString, Size, StatefulInteractiveElement, Styled, Subscription, Window,
    div, px, rems, size,
};
use gpui_component::{
    Icon, VirtualListScrollHandle,
    button::{Button, ButtonVariants},
    h_flex,
    scroll::{ScrollableElement, ScrollbarAxis},
    v_flex, v_virtual_list,
};

use crate::theme_colors::Colors;
use crate::track_list::{
    LIKE_ROW_GROUP, RowButtonColors, add_to_playlist_button, add_to_queue_button, like_button,
    track_duration,
};
use nucleo_matcher::{Config, Matcher};
use ui_components::cover_thumb::cover_thumb;
use ui_resources::i18n::playlist_import_strings;

use crate::fuzzy::fuzzy_sorted;
use crate::library_service::LibraryEvent;
use crate::library_views::albums_view::no_matches;
use crate::library_views::playlist_export;
use crate::library_views::playlists_view::{ACTIONS_HEIGHT, ACTIONS_PADDING};
use crate::library_views::track_row::{
    CoverTrackRow, TITLE_MIN_WIDTH, TrackListPrefs, TrackNames, build_haystacks_with_lyrics,
    track_columns, unavailable_label,
};
use crate::localization::{LangChanged, tr};
use crate::services::Services;
use crate::settings_store::SettingsStore;

const TOP_PADDING: f32 = 12.;
const TRACK_ROW_HEIGHT: f32 = 44.;
const COVER_SIZE: f32 = 32.;

#[derive(Clone)]
struct DraggedLikedTrack {
    from_pos: usize,
    title: SharedString,
}

impl Render for DraggedLikedTrack {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_1()
            .rounded_md()
            .bg(Colors::popover(cx))
            .text_color(Colors::popover_foreground(cx))
            .border_1()
            .border_color(Colors::border(cx))
            .text_sm()
            .opacity(0.9)
            .child(self.title.clone())
    }
}

#[derive(Clone, Copy)]
enum LikedItem {
    TopPadding,
    Track(usize),
}

pub struct LikedView {
    tracks_all: Vec<Rc<music_library::Track>>,
    row_data: Vec<CoverTrackRow>,
    names: TrackNames,
    haystacks: Vec<String>,
    search_lyrics: bool,
    prefs: TrackListPrefs,
    unavailable: Option<SharedString>,
    items: Vec<LikedItem>,
    item_sizes: Rc<Vec<Size<Pixels>>>,
    filter: String,
    matcher: Matcher,
    current_track_id: Option<i64>,
    is_playing: bool,
    scroll_handle: VirtualListScrollHandle,
    _library_subscription: Subscription,
    _engine_subscription: Subscription,
    _status_subscription: Subscription,
    _lang_subscription: Subscription,
    _settings_observer: Subscription,
}

impl LikedView {
    pub fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let services = cx.global::<Services>();
        let library = services.library.clone();
        let library_event_bus = services.library_event_bus.clone();
        let engine_event_bus = services.engine_event_bus.clone();

        let tracks_all: Vec<Rc<_>> = library.liked_tracks().into_iter().map(Rc::new).collect();
        let names = TrackNames::load(&library, &tracks_all);
        let search_lyrics = cx.global::<SettingsStore>().search_lyrics();
        let haystacks =
            build_haystacks_with_lyrics(&tracks_all, &names.artists, &library, search_lyrics);
        let prefs = TrackListPrefs::read(cx.global::<SettingsStore>());

        let current_track_id = services
            .playback_queue
            .borrow()
            .current_track()
            .map(|t| t.id);
        let is_playing = services
            .is_playing
            .load(std::sync::atomic::Ordering::Relaxed);

        let library_subscription = cx.subscribe(
            &library_event_bus,
            |this, _, event: &LibraryEvent, cx| match event {
                LibraryEvent::CatalogChanged => {
                    this.reload(cx);
                }
                LibraryEvent::LikesImported { .. } => {
                    this.reload(cx);
                }
                LibraryEvent::TrackLikedChanged { track_id, liked } => {
                    if *liked {
                        if !this.tracks_all.iter().any(|t| t.id == *track_id) {
                            this.reload(cx);
                        }
                    } else {
                        let before = this.tracks_all.len();
                        this.tracks_all.retain(|t| t.id != *track_id);
                        if this.tracks_all.len() != before {
                            let library = cx.global::<Services>().library.clone();
                            this.haystacks = build_haystacks_with_lyrics(
                                &this.tracks_all,
                                &this.names.artists,
                                &library,
                                this.search_lyrics,
                            );
                            this.unavailable =
                                unavailable_label(&this.tracks_all, this.prefs.unavailable);
                            this.recompute_visible(cx);
                            cx.notify();
                        }
                    }
                }
                LibraryEvent::LyricsChanged { track_id }
                    if this.search_lyrics
                        && this.tracks_all.iter().any(|track| track.id == *track_id) =>
                {
                    let library = cx.global::<Services>().library.clone();
                    this.haystacks = build_haystacks_with_lyrics(
                        &this.tracks_all,
                        &this.names.artists,
                        &library,
                        true,
                    );
                    this.recompute_visible(cx);
                    cx.notify();
                }
                _ => {}
            },
        );

        let lang_event_bus = cx.global::<Services>().lang_event_bus.clone();
        let lang_subscription = cx.subscribe(&lang_event_bus, |this, _, _: &LangChanged, cx| {
            this.unavailable = unavailable_label(&this.tracks_all, this.prefs.unavailable);
            cx.notify();
        });

        let settings_observer = cx.observe_global::<SettingsStore>(|this, cx| {
            let prefs = TrackListPrefs::read(cx.global::<SettingsStore>());
            let search_lyrics = cx.global::<SettingsStore>().search_lyrics();
            if prefs == this.prefs && search_lyrics == this.search_lyrics {
                return;
            }
            let rows_changed = prefs.unavailable != this.prefs.unavailable;
            let lyrics_changed = search_lyrics != this.search_lyrics;
            this.prefs = prefs;
            this.search_lyrics = search_lyrics;
            if lyrics_changed {
                let library = cx.global::<Services>().library.clone();
                this.haystacks = build_haystacks_with_lyrics(
                    &this.tracks_all,
                    &this.names.artists,
                    &library,
                    search_lyrics,
                );
            }
            if rows_changed {
                this.unavailable = unavailable_label(&this.tracks_all, prefs.unavailable);
            }
            if rows_changed || lyrics_changed {
                this.recompute_visible(cx);
            }
            cx.notify();
        });

        let engine_subscription = cx.subscribe(
            &engine_event_bus,
            |this, _, event: &EngineEvent, cx| match event {
                EngineEvent::Playing if !this.is_playing => {
                    this.is_playing = true;
                    cx.notify();
                }
                EngineEvent::Paused if this.is_playing => {
                    this.is_playing = false;
                    cx.notify();
                }
                EngineEvent::TrackEnded if this.is_playing => {
                    this.is_playing = false;
                    cx.notify();
                }
                _ => {}
            },
        );

        let playback_status = cx.global::<Services>().playback_status.clone();
        let status_subscription = cx.subscribe(
            &playback_status,
            |this, status, _: &crate::playback_status::StatusChanged, cx| {
                let id = status.read(cx).track_id();
                if this.current_track_id != id {
                    this.current_track_id = id;
                    cx.notify();
                }
            },
        );

        let mut this = Self {
            unavailable: unavailable_label(&tracks_all, prefs.unavailable),
            tracks_all,
            row_data: Vec::new(),
            names,
            haystacks,
            search_lyrics,
            prefs,
            items: Vec::new(),
            item_sizes: Rc::new(Vec::new()),
            filter: String::new(),
            matcher: Matcher::new(Config::DEFAULT),
            current_track_id,
            is_playing,
            scroll_handle: VirtualListScrollHandle::new(),
            _library_subscription: library_subscription,
            _engine_subscription: engine_subscription,
            _status_subscription: status_subscription,
            _lang_subscription: lang_subscription,
            _settings_observer: settings_observer,
        };
        this.recompute_visible(cx);
        this
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let services = cx.global::<Services>();
        self.tracks_all = services
            .library
            .liked_tracks()
            .into_iter()
            .map(Rc::new)
            .collect();
        self.names = TrackNames::load(&services.library, &self.tracks_all);
        self.haystacks = build_haystacks_with_lyrics(
            &self.tracks_all,
            &self.names.artists,
            &services.library,
            self.search_lyrics,
        );
        self.unavailable = unavailable_label(&self.tracks_all, self.prefs.unavailable);
        self.recompute_visible(cx);
        cx.notify();
    }

    fn build_items(count: usize) -> (Vec<LikedItem>, Vec<Size<Pixels>>) {
        let mut items = vec![LikedItem::TopPadding];
        let mut sizes = vec![size(px(300.), px(TOP_PADDING))];
        for ix in 0..count {
            items.push(LikedItem::Track(ix));
            sizes.push(size(px(300.), px(TRACK_ROW_HEIGHT + 1.)));
        }
        (items, sizes)
    }

    pub fn set_filter(&mut self, query: &str, cx: &mut Context<Self>) {
        let trimmed = query.trim().to_string();
        if trimmed == self.filter {
            return;
        }
        self.filter = trimmed;
        self.recompute_visible(cx);
        self.scroll_handle
            .scroll_to_item(0, gpui::ScrollStrategy::Top);
        cx.notify();
    }

    fn recompute_visible(&mut self, cx: &mut Context<Self>) {
        let services = cx.global::<Services>();
        let mut cover_cache = services.cover_art_cache.borrow_mut();
        let library = &services.library;
        let show_unavailable = self.prefs.unavailable;
        if self.filter.is_empty() {
            self.row_data = self
                .tracks_all
                .iter()
                .enumerate()
                .filter(|(_, t)| show_unavailable || t.available)
                .map(|(ix, t)| {
                    CoverTrackRow::from_track(t, ix, &self.names, &mut cover_cache, library)
                })
                .collect();
        } else {
            let indices = fuzzy_sorted(
                &mut self.matcher,
                &self.filter,
                self.haystacks
                    .iter()
                    .enumerate()
                    .map(|(ix, h)| (ix, h.as_str())),
            );
            self.row_data = indices
                .into_iter()
                .filter(|&ix| show_unavailable || self.tracks_all[ix].available)
                .map(|ix| {
                    CoverTrackRow::from_track(
                        &self.tracks_all[ix],
                        ix,
                        &self.names,
                        &mut cover_cache,
                        library,
                    )
                })
                .collect();
        }
        let (items, sizes) = Self::build_items(self.row_data.len());
        self.items = items;
        self.item_sizes = Rc::new(sizes);
    }
}

impl Render for LikedView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border = Colors::border(cx);
        let list_hover = Colors::list_hover(cx);
        let muted = Colors::muted(cx);
        let muted_fg = Colors::muted_foreground(cx);
        let liked_enabled = cx.global::<SettingsStore>().liked_enabled();
        let playlists_enabled = cx.global::<SettingsStore>().playlists_enabled();

        if self.row_data.is_empty() {
            if !self.tracks_all.is_empty() && !self.filter.is_empty() {
                return v_flex()
                    .size_full()
                    .child(no_matches(tr().no_liked_match.clone()));
            }
            let message = if self.tracks_all.is_empty() {
                tr().no_liked_tracks.clone()
            } else {
                self.unavailable
                    .clone()
                    .unwrap_or_else(|| tr().no_liked_match.clone())
            };
            return v_flex()
                .size_full()
                .gap_3()
                .pt_2()
                .child(div().px_4().text_color(muted_fg).child(message));
        }

        let p = LikedTrackRowParams {
            border,
            list_hover,
            muted,
            muted_fg,
            liked_enabled,
            playlists_enabled,
            prefs: self.prefs,
            buttons: RowButtonColors::from_cx(cx),
        };
        let item_sizes = self.item_sizes.clone();
        v_flex()
            .size_full()
            .relative()
            .child(
                h_flex()
                    .w_full()
                    .h(px(ACTIONS_HEIGHT))
                    .flex_shrink_0()
                    .pl_4()
                    .pr(px(ACTIONS_PADDING))
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_sm()
                            .text_color(muted_fg)
                            .children(self.unavailable.clone()),
                    )
                    .child(
                        Button::new("liked-export")
                            .ghost()
                            .rounded_full()
                            .icon(Icon::default().path("icons/export.svg"))
                            .tooltip(playlist_import_strings().export_tooltip.clone())
                            .on_click(cx.listener(|this, _, window, cx| {
                                playlist_export::start(
                                    &tr().tab_liked,
                                    &this.tracks_all,
                                    &this.names.artists,
                                    window,
                                    cx,
                                );
                            })),
                    ),
            )
            .child(
                v_virtual_list(
                    cx.entity().clone(),
                    "liked_list",
                    item_sizes,
                    move |view, visible_range, _window, cx| {
                        visible_range
                            .map(|ix| match view.items[ix] {
                                LikedItem::TopPadding => {
                                    div().w_full().h(px(TOP_PADDING)).into_any_element()
                                }
                                LikedItem::Track(track_ix) => {
                                    liked_track_row(view, track_ix, &p, cx)
                                }
                            })
                            .collect::<Vec<_>>()
                    },
                )
                .track_scroll(&self.scroll_handle)
                .flex_1(),
            )
            .scrollbar(&self.scroll_handle, ScrollbarAxis::Vertical)
    }
}

struct LikedTrackRowParams {
    border: gpui::Hsla,
    list_hover: gpui::Hsla,
    muted: gpui::Hsla,
    muted_fg: gpui::Hsla,
    liked_enabled: bool,
    playlists_enabled: bool,
    prefs: TrackListPrefs,
    buttons: RowButtonColors,
}

fn liked_track_row(
    view: &mut LikedView,
    track_ix: usize,
    p: &LikedTrackRowParams,
    cx: &mut Context<LikedView>,
) -> gpui::AnyElement {
    let row = &view.row_data[track_ix];
    let track_id = row.base.id;
    let track_all_ix = row.track_all_ix;
    let is_current = Some(track_id) == view.current_track_id;
    let available = row.base.available;
    let track_for_queue = view.tracks_all[row.track_all_ix].clone();
    let can_reorder = view.filter.is_empty();
    let drag_title = row.base.title.clone();

    let cover_el = cover_thumb(row.cover.as_ref(), COVER_SIZE, 3., p.muted, p.muted_fg);

    let row_el = h_flex()
        .group(LIKE_ROW_GROUP)
        .w_full()
        .h(px(TRACK_ROW_HEIGHT))
        .pl_4()
        .pr_2()
        .gap_2()
        .items_center()
        .border_b(px(1.))
        .border_color(p.border)
        .when(is_current, |s| crate::track_list::current_row(s, cx))
        .when(!available, |s| s.opacity(0.45))
        .hover(|s| s.bg(p.list_hover))
        .child(cover_el)
        .child(
            div()
                .flex_1()
                .min_w(rems(TITLE_MIN_WIDTH))
                .overflow_hidden()
                .text_ellipsis()
                .text_sm()
                .when(is_current, |d| d.font_weight(FontWeight::SEMIBOLD))
                .child(row.base.title.clone()),
        );
    track_columns(row_el, row, p.prefs, p.muted_fg)
        .when(p.playlists_enabled, |el| {
            el.child(add_to_playlist_button(track_id, &p.buttons))
        })
        .when(p.liked_enabled, |el| {
            el.child(like_button(track_id, row.base.liked, &p.buttons))
        })
        .child(track_duration(cx, row.base.duration.clone()))
        .child(add_to_queue_button(track_for_queue, 26., 16., &p.buttons))
        .id(ElementId::Integer(track_id as u64))
        .on_click(cx.listener(move |this, _, window, cx| {
            crate::track_list::play_replacing_queue(
                this.tracks_all.clone(),
                track_all_ix,
                crate::playback_queue::QueueSource::Unknown,
                window,
                cx,
            );
        }))
        .when(can_reorder, |row| {
            row.on_drag(
                DraggedLikedTrack {
                    from_pos: track_all_ix,
                    title: drag_title,
                },
                |drag, _, _, cx| {
                    cx.stop_propagation();
                    cx.new(|_| drag.clone())
                },
            )
            .drag_over::<DraggedLikedTrack>(move |style, drag, _, cx| {
                let style = if drag.from_pos < track_all_ix {
                    style.border_b_2()
                } else {
                    style.border_t_2().border_b(px(0.))
                };
                style.border_color(Colors::drag_border(cx))
            })
            .on_drop(cx.listener(move |this, drag: &DraggedLikedTrack, _, cx| {
                if drag.from_pos == track_all_ix {
                    return;
                }
                cx.global::<Services>()
                    .library
                    .move_liked_track(drag.from_pos, track_all_ix);
                this.reload(cx);
            }))
        })
        .into_any_element()
}
