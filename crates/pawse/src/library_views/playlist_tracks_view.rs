use std::rc::Rc;

use audio_engine::EngineEvent;
use gpui::prelude::FluentBuilder;
use gpui::{
    AppContext, Context, ElementId, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Pixels, Render, SharedString, Size, StatefulInteractiveElement, Styled, Subscription, Window,
    div, px, rems, size, svg,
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
    remove_from_playlist_button, track_duration,
};
use nucleo_matcher::{Config, Matcher};
use ui_components::cover_thumb::cover_thumb;
use ui_resources::i18n::playlist_import_strings;

use crate::fuzzy::fuzzy_sorted;
use crate::library_service::{LibraryEvent, LibraryService};
use crate::library_views::albums_view::no_matches;
use crate::library_views::playlist_export;
use crate::library_views::track_row::{
    CoverTrackRow, TITLE_MIN_WIDTH, TrackListPrefs, TrackNames, build_haystacks_with_lyrics,
    track_columns, unavailable_label,
};
use crate::localization::{LangChanged, tr};
use crate::playback_queue::QueueSource;
use crate::services::Services;
use crate::settings_store::SettingsStore;

const TOP_PADDING: f32 = 12.;
const TRACK_ROW_HEIGHT: f32 = 44.;
const COVER_SIZE: f32 = 32.;
const HEADER_HEIGHT: f32 = 56.;

#[derive(Clone)]
struct DraggedPlaylistTrack {
    from_pos: usize,
    title: SharedString,
}

impl Render for DraggedPlaylistTrack {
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
enum Item {
    TopPadding,
    Header,
    Track(usize),
}

pub struct PlaylistTracksView {
    name: SharedString,
    source: QueueSource,
    editable: bool,
    tracks_all: Vec<Rc<music_library::Track>>,
    row_data: Vec<CoverTrackRow>,
    names: TrackNames,
    haystacks: Vec<String>,
    search_lyrics: bool,
    prefs: TrackListPrefs,
    unavailable: Option<SharedString>,
    items: Vec<Item>,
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

impl PlaylistTracksView {
    pub fn new(
        name: SharedString,
        source: QueueSource,
        editable: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let services = cx.global::<Services>();
        let library = services.library.clone();
        let library_event_bus = services.library_event_bus.clone();
        let engine_event_bus = services.engine_event_bus.clone();

        let tracks_all = load_tracks(source, &library);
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
            move |this, _, event: &LibraryEvent, cx| match event {
                LibraryEvent::PlaylistTracksChanged { playlist_id: pid }
                    if source == QueueSource::Playlist(*pid) =>
                {
                    this.reload_tracks(cx);
                }
                LibraryEvent::CatalogChanged => {
                    this.reload_tracks(cx);
                }
                LibraryEvent::TrackLikedChanged { .. } | LibraryEvent::LikesImported { .. } => {
                    let Some((ids, liked)) = event.liked_update() else {
                        return;
                    };
                    let mut changed = false;
                    for t in this.tracks_all.iter_mut() {
                        if ids.contains(&t.id) && t.liked != liked {
                            Rc::make_mut(t).liked = liked;
                            changed = true;
                        }
                    }
                    for r in this.row_data.iter_mut() {
                        if ids.contains(&r.base.id) && r.base.liked != liked {
                            r.base.liked = liked;
                        }
                    }
                    if changed {
                        cx.notify();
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
            name,
            source,
            editable,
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

    fn reload_tracks(&mut self, cx: &mut Context<Self>) {
        let library = cx.global::<Services>().library.clone();
        self.tracks_all = load_tracks(self.source, &library);
        self.names = TrackNames::load(&library, &self.tracks_all);
        self.haystacks = build_haystacks_with_lyrics(
            &self.tracks_all,
            &self.names.artists,
            &library,
            self.search_lyrics,
        );
        self.unavailable = unavailable_label(&self.tracks_all, self.prefs.unavailable);
        self.recompute_visible(cx);
        cx.notify();
    }

    fn build_items(count: usize) -> (Vec<Item>, Vec<Size<Pixels>>) {
        let mut items = vec![Item::TopPadding, Item::Header];
        let mut sizes = vec![
            size(px(300.), px(TOP_PADDING)),
            size(px(300.), px(HEADER_HEIGHT + 1.)),
        ];
        for ix in 0..count {
            items.push(Item::Track(ix));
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

impl Render for PlaylistTracksView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border = Colors::border(cx);
        let list_hover = Colors::list_hover(cx);
        let muted = Colors::muted(cx);
        let muted_fg = Colors::muted_foreground(cx);
        let foreground = Colors::foreground(cx);
        let liked_enabled = cx.global::<SettingsStore>().liked_enabled();
        let playlists_enabled = cx.global::<SettingsStore>().playlists_enabled();

        let header = div().px_4().pt_3().pb_2().child(
            div()
                .text_xl()
                .font_weight(FontWeight::SEMIBOLD)
                .child(self.name.clone()),
        );

        if self.row_data.is_empty() {
            if !self.tracks_all.is_empty() && !self.filter.is_empty() {
                return v_flex()
                    .size_full()
                    .child(header)
                    .child(no_matches(tr().no_tracks_match.clone()));
            }
            let message = if self.tracks_all.is_empty() {
                tr().playlist_is_empty.clone()
            } else {
                self.unavailable
                    .clone()
                    .unwrap_or_else(|| tr().no_tracks_match.clone())
            };
            return v_flex()
                .size_full()
                .child(header)
                .child(div().px_4().text_color(muted_fg).child(message));
        }

        let p = PlaylistTrackRowParams {
            source: self.source,
            editable: self.editable,
            exportable: self.editable && matches!(self.source, QueueSource::Playlist(_)),
            border,
            list_hover,
            muted,
            muted_fg,
            foreground,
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
                v_virtual_list(
                    cx.entity().clone(),
                    "playlist_tracks_list",
                    item_sizes,
                    move |view, visible_range, _window, cx| {
                        visible_range
                            .map(|ix| match view.items[ix] {
                                Item::TopPadding => {
                                    div().w_full().h(px(TOP_PADDING)).into_any_element()
                                }
                                Item::Header => div()
                                    .w_full()
                                    .h(px(HEADER_HEIGHT))
                                    .px_4()
                                    .flex()
                                    .items_center()
                                    .gap_3()
                                    .child(
                                        div()
                                            .text_xl()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(view.name.clone()),
                                    )
                                    .children(view.unavailable.clone().map(|label| {
                                        div().text_sm().text_color(muted_fg).child(label)
                                    }))
                                    .when(p.exportable, |header| {
                                        header.child(div().flex_1()).child(export_button(cx))
                                    })
                                    .into_any_element(),
                                Item::Track(track_ix) => playlist_track_row(view, track_ix, &p, cx),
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

fn export_button(cx: &mut Context<PlaylistTracksView>) -> Button {
    Button::new("playlist-export")
        .ghost()
        .rounded_full()
        .icon(Icon::default().path("icons/export.svg"))
        .tooltip(playlist_import_strings().export_tooltip.clone())
        .on_click(cx.listener(|this, _, window, cx| {
            playlist_export::start(
                &this.name,
                &this.tracks_all,
                &this.names.artists,
                window,
                cx,
            );
        }))
}

fn load_tracks(source: QueueSource, library: &LibraryService) -> Vec<Rc<music_library::Track>> {
    let tracks = match source {
        QueueSource::AllTracks => library.all_tracks(),
        QueueSource::Playlist(id) => library.tracks_for_playlist(id),
        QueueSource::Unknown => Vec::new(),
    };
    tracks.into_iter().map(Rc::new).collect()
}

struct PlaylistTrackRowParams {
    source: QueueSource,
    editable: bool,
    exportable: bool,
    border: gpui::Hsla,
    list_hover: gpui::Hsla,
    muted: gpui::Hsla,
    muted_fg: gpui::Hsla,
    foreground: gpui::Hsla,
    liked_enabled: bool,
    playlists_enabled: bool,
    prefs: TrackListPrefs,
    buttons: RowButtonColors,
}

fn playlist_track_row(
    view: &mut PlaylistTracksView,
    track_ix: usize,
    p: &PlaylistTrackRowParams,
    cx: &mut Context<PlaylistTracksView>,
) -> gpui::AnyElement {
    let row = &view.row_data[track_ix];
    let track_id = row.base.id;
    let track_all_ix = row.track_all_ix;
    let is_current = Some(track_id) == view.current_track_id;
    let available = row.base.available;
    let is_playing = view.is_playing;
    let track_for_queue = view.tracks_all[row.track_all_ix].clone();
    let remove_playlist_id = match p.source {
        QueueSource::Playlist(id) if p.editable => Some(id),
        _ => None,
    };
    let can_reorder = remove_playlist_id.is_some() && view.filter.is_empty();
    let drag_title = row.base.title.clone();

    let cover_el = cover_thumb(row.cover.as_ref(), COVER_SIZE, 3., p.muted, p.muted_fg);

    let leading: gpui::AnyElement = if is_current {
        let icon = if is_playing {
            "icons/play.svg"
        } else {
            "icons/pause.svg"
        };
        div()
            .size(px(COVER_SIZE))
            .flex()
            .items_center()
            .justify_center()
            .child(svg().path(icon).size(px(12.)).text_color(p.foreground))
            .into_any_element()
    } else {
        cover_el
    };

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
        .child(leading)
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
        .when_some(remove_playlist_id, |el, pid| {
            el.child(remove_from_playlist_button(track_id, pid, &p.buttons))
        })
        .child(track_duration(cx, row.base.duration.clone()))
        .child(add_to_queue_button(track_for_queue, 26., 16., &p.buttons))
        .id(ElementId::Integer(track_id as u64))
        .on_click(cx.listener(move |this, _, window, cx| {
            crate::track_list::play_replacing_queue(
                this.tracks_all.clone(),
                track_all_ix,
                this.source,
                window,
                cx,
            );
        }))
        .when(can_reorder, |row| {
            row.on_drag(
                DraggedPlaylistTrack {
                    from_pos: track_all_ix,
                    title: drag_title,
                },
                |drag, _, _, cx| {
                    cx.stop_propagation();
                    cx.new(|_| drag.clone())
                },
            )
            .drag_over::<DraggedPlaylistTrack>(move |style, drag, _, cx| {
                let style = if drag.from_pos < track_all_ix {
                    style.border_b_2()
                } else {
                    style.border_t_2().border_b(px(0.))
                };
                style.border_color(Colors::drag_border(cx))
            })
            .on_drop(
                cx.listener(move |_this, drag: &DraggedPlaylistTrack, _, cx| {
                    if drag.from_pos == track_all_ix {
                        return;
                    }
                    let Some(pid) = remove_playlist_id else {
                        return;
                    };
                    cx.global::<Services>().library.move_track_in_playlist(
                        pid,
                        drag.from_pos,
                        track_all_ix,
                    );
                }),
            )
        })
        .into_any_element()
}
