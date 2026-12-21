use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, Context, Div, Entity, Hsla, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Render, StatefulInteractiveElement, StyleRefinement, Styled, WeakEntity, Window,
    div, px, svg,
};
use gpui_component::{
    Icon, Sizable, Size,
    button::{Button, ButtonVariants},
    input::{Input, InputState},
    tooltip::Tooltip,
};

use super::{MainView, TabColors};
use crate::audio_settings::AudioSettings;
use crate::cover_backdrop;
use crate::library_scan_indicator::LibraryScanIndicator;
use crate::library_views::library_view::LibraryRootTab;
use crate::library_views::view_menu::{self, ViewMenuTab, view_menu};
use crate::localization::tr;
use crate::settings_store::SettingsStore;
use crate::theme_colors::Colors;
use ui_components::tooltip::NativeTooltip;

pub(super) const HEIGHT: f32 = 44.;
pub(super) const TITLE_BAR_HEIGHT: f32 = 52.;
const SEARCH_WIDTH: f32 = 200.;
const VIEW_MENU_GAP: f32 = 6.;
const INDICATOR_GAP: f32 = 4.;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Placement {
    Below(Hsla),
    TitleBar,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct HeaderState {
    pub placement: Placement,
    pub colors: TabColors,
    pub title_bar: Hsla,
    pub veil: Option<cover_backdrop::Veil>,
    pub scale: f32,
    pub show_settings: bool,
    pub show_tools: bool,
    pub cover_mode: bool,
    pub is_drilled_in: bool,
    pub current_tab: LibraryRootTab,
    pub view_menu_tab: Option<ViewMenuTab>,
    pub update_ready: bool,
    pub lyric_engine_busy: bool,
}

pub(super) struct HeaderParts {
    pub audio_settings: Entity<AudioSettings>,
    pub search_input: Entity<InputState>,
    pub scan_indicator: Entity<LibraryScanIndicator>,
}

pub(super) struct HeaderHost {
    main_view: WeakEntity<MainView>,
    parts: HeaderParts,
    state: Option<HeaderState>,
    _app_events: crate::view_cache::AppEvents,
}

impl HeaderHost {
    pub(super) fn new(
        main_view: WeakEntity<MainView>,
        parts: HeaderParts,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            main_view,
            parts,
            state: None,
            _app_events: crate::view_cache::follow_app_events(cx),
        }
    }

    fn set_state(&mut self, state: HeaderState) -> bool {
        let changed = self.state != Some(state);
        self.state = Some(state);
        changed
    }
}

impl Render for HeaderHost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (Some(state), Some(main_view)) = (self.state, self.main_view.upgrade()) else {
            return div();
        };
        let parts = &self.parts;
        main_view.update(cx, |_, cx| render_header(state, parts, cx))
    }
}

fn guard(el: Div) -> Div {
    el.occlude()
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
}

impl MainView {
    pub(super) fn header_block(&self, state: HeaderState, cx: &mut Context<Self>) -> AnyElement {
        let changed = self.header.update(cx, |host, _| host.set_state(state));
        let slot = match state.placement {
            Placement::Below(_) => StyleRefinement::default()
                .w_full()
                .flex_shrink_0()
                .h(px(HEIGHT * state.scale)),
            Placement::TitleBar => StyleRefinement::default().flex_1().h_full(),
        };
        crate::view_cache::block(&self.header, slot, !changed)
    }
}

fn render_header(state: HeaderState, parts: &HeaderParts, cx: &mut Context<MainView>) -> Div {
    let HeaderState {
        placement,
        colors,
        title_bar,
        veil,
        scale,
        ..
    } = state;
    let in_title_bar = matches!(placement, Placement::TitleBar);
    let show_screen = state.show_settings || state.show_tools;
    let cover_mode = state.cover_mode;
    let has_back = !cover_mode && (show_screen || state.is_drilled_in);
    let active_tab = (!cover_mode).then_some(state.current_tab);
    let muted = Colors::muted(cx);
    let foreground = Colors::foreground(cx);
    let update_ready = state.update_ready;

    let settings = cx.global::<SettingsStore>();
    let liked_enabled = settings.liked_enabled();
    let playlists_enabled = settings.playlists_enabled();
    let genres_enabled = settings.genres_enabled();
    let tools_enabled = settings.tools_enabled();
    let view_menu = state
        .view_menu_tab
        .filter(|_| !show_screen && !cover_mode)
        .map(|tab| view_menu(tab, scale));

    let left_buttons = div()
        .flex()
        .items_center()
        .gap_1()
        .when(in_title_bar, guard)
        .when(has_back, |d| {
            d.child(back_button(foreground, muted, scale, cx))
        })
        .when(!has_back, |d| {
            d.child(tab_icon_button(
                "tab_albums",
                "icons/s1-albums.svg",
                active_tab == Some(LibraryRootTab::Albums),
                LibraryRootTab::Albums,
                colors,
                scale,
                cx,
            ))
            .child(tab_icon_button(
                "tab_artists",
                "icons/s1-artists.svg",
                active_tab == Some(LibraryRootTab::Artists),
                LibraryRootTab::Artists,
                colors,
                scale,
                cx,
            ))
            .when(genres_enabled, |d| {
                d.child(tab_icon_button(
                    "tab_genres",
                    "icons/s1-genres.svg",
                    active_tab == Some(LibraryRootTab::Genres),
                    LibraryRootTab::Genres,
                    colors,
                    scale,
                    cx,
                ))
            })
            .when(liked_enabled, |d| {
                d.child(tab_icon_button(
                    "tab_liked",
                    "icons/s1-heart.svg",
                    active_tab == Some(LibraryRootTab::Liked),
                    LibraryRootTab::Liked,
                    colors,
                    scale,
                    cx,
                ))
            })
            .when(playlists_enabled, |d| {
                d.child(tab_icon_button(
                    "tab_playlists",
                    "icons/s1-playlists.svg",
                    active_tab == Some(LibraryRootTab::Playlists),
                    LibraryRootTab::Playlists,
                    colors,
                    scale,
                    cx,
                ))
            })
            .child(cover_mode_button(cover_mode, colors, scale, cx))
            .when(!cover_mode, |d| {
                d.child(lyric_engine_button(
                    state.lyric_engine_busy,
                    colors,
                    scale,
                    cx,
                ))
            })
        });
    let left_group = div()
        .flex_1()
        .flex()
        .items_center()
        .h_full()
        .child(left_buttons);

    let right_buttons = div()
        .flex()
        .items_center()
        .gap_2()
        .when(in_title_bar, guard)
        .when(update_ready && !show_screen, |d| {
            d.child(update_button(scale, cx))
        })
        .when(!show_screen && tools_enabled, |d| {
            d.child(tools_button(scale, cx))
        })
        .when(!show_screen, |d| d.child(settings_gear_button(scale, cx)))
        .child(parts.audio_settings.clone());
    let right_group = div()
        .flex_1()
        .flex()
        .items_center()
        .justify_end()
        .h_full()
        .child(right_buttons);

    let root = div().flex().items_center().pl_2().pr_2();
    let root = match placement {
        Placement::Below(bg) => root.size_full().bg(bg),
        Placement::TitleBar => root.size_full(),
    };
    root.child(left_group)
        .when(!show_screen && !cover_mode, |d| {
            let menu_slot = px(VIEW_MENU_GAP + view_menu::TRIGGER_SIZE * scale);
            d.child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .when(view_menu.is_some(), |d| d.child(div().w(menu_slot)))
                    .child(
                        div()
                            .w(px(SEARCH_WIDTH))
                            .relative()
                            .when(in_title_bar, guard)
                            .child(
                                Input::new(&parts.search_input)
                                    .with_size(Size::Medium)
                                    .focus_bordered(false)
                                    .rounded_full()
                                    .bg(cover_backdrop::field_bg(title_bar, veil)),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .h_full()
                                    .left(px(-(INDICATOR_GAP
                                        + crate::library_scan_indicator::WIDTH * scale)))
                                    .flex()
                                    .items_center()
                                    .child(parts.scan_indicator.clone()),
                            ),
                    )
                    .when_some(view_menu, |d, menu| {
                        d.child(
                            div()
                                .w(menu_slot)
                                .flex()
                                .justify_end()
                                .when(in_title_bar, guard)
                                .child(menu),
                        )
                    }),
            )
        })
        .child(right_group)
}

fn settings_gear_button(scale: f32, cx: &mut Context<MainView>) -> impl IntoElement {
    Button::new("settings_button")
        .ghost()
        .compact()
        .rounded_full()
        .w(px(40. * scale))
        .h(px(40. * scale))
        .icon(
            Icon::default()
                .path("icons/settings.svg")
                .size(px(20. * scale)),
        )
        .native_tooltip(tr().settings.clone())
        .on_click(cx.listener(|this, _, window, cx| this.open_settings(0, window, cx)))
}

fn tools_button(scale: f32, cx: &mut Context<MainView>) -> impl IntoElement {
    Button::new("tools_button")
        .ghost()
        .compact()
        .rounded_full()
        .w(px(40. * scale))
        .h(px(40. * scale))
        .icon(
            Icon::default()
                .path("icons/tools.svg")
                .size(px(20. * scale)),
        )
        .native_tooltip(crate::tools::title())
        .on_click(cx.listener(|this, _, window, cx| this.open_tools_page(0, window, cx)))
}

fn update_button(scale: f32, cx: &mut Context<MainView>) -> impl IntoElement {
    Button::new("update_button")
        .ghost()
        .compact()
        .rounded_full()
        .w(px(40. * scale))
        .h(px(40. * scale))
        .icon(
            Icon::default()
                .path("icons/update.svg")
                .size(px(20. * scale)),
        )
        .native_tooltip(tr().restart_to_update.clone())
        .on_click(cx.listener(|_, _, _, cx| updater::apply_and_restart(cx)))
}

fn back_button(
    fg: Hsla,
    hover_bg: Hsla,
    scale: f32,
    cx: &mut Context<MainView>,
) -> impl IntoElement {
    div()
        .id("back_button")
        .size(px(36. * scale))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .hover(move |style| style.bg(hover_bg))
        .on_click(cx.listener(|this, _, window, cx| {
            this.leave_overlays(window, cx);
            if this.show_settings || this.show_tools {
                this.close_screens();
                cx.notify();
            } else {
                this.library_view.update(cx, |view, cx| view.go_back(cx));
            }
        }))
        .child(
            svg()
                .path("icons/back.svg")
                .size(px(22. * scale))
                .text_color(fg),
        )
}

fn tab_icon_button(
    id: &'static str,
    icon_path: &'static str,
    active: bool,
    tab: LibraryRootTab,
    colors: TabColors,
    scale: f32,
    cx: &mut Context<MainView>,
) -> impl IntoElement {
    let fg = if active {
        colors.primary
    } else {
        colors.foreground
    };
    let active_bg = colors.active_bg;
    let hover_bg = colors.hover_bg;

    div()
        .id(id)
        .size(px(36. * scale))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .when(active, move |d| d.bg(active_bg))
        .hover(move |s| s.bg(hover_bg))
        .tooltip(move |window, cx| {
            let label = match tab {
                LibraryRootTab::Albums => tr().tab_albums.clone(),
                LibraryRootTab::Artists => tr().tab_artists.clone(),
                LibraryRootTab::Genres => tr().tab_genres.clone(),
                LibraryRootTab::Liked => tr().tab_liked.clone(),
                LibraryRootTab::Playlists => tr().tab_playlists.clone(),
            };
            Tooltip::new(label).build(window, cx)
        })
        .on_click(cx.listener(move |this, _, window, cx| {
            this.leave_overlays(window, cx);
            this.library_view
                .update(cx, |view, cx| view.select_tab(tab, cx));
            cx.notify();
        }))
        .child(svg().path(icon_path).size(px(20. * scale)).text_color(fg))
}

fn cover_mode_button(
    active: bool,
    colors: TabColors,
    scale: f32,
    cx: &mut Context<MainView>,
) -> impl IntoElement {
    let fg = if active {
        colors.primary
    } else {
        colors.foreground
    };
    let active_bg = colors.active_bg;
    let hover_bg = colors.hover_bg;

    div()
        .id("tab_cover_mode")
        .size(px(36. * scale))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .when(active, move |d| d.bg(active_bg))
        .hover(move |s| s.bg(hover_bg))
        .tooltip(|window, cx| Tooltip::new(tr().cover_mode.clone()).build(window, cx))
        .on_click(cx.listener(move |this, _, window, cx| {
            this.toggle_cover_mode(window, cx);
        }))
        .child(
            svg()
                .path("icons/s1-cover.svg")
                .size(px(20. * scale))
                .text_color(fg),
        )
}

fn lyric_engine_button(
    busy: bool,
    colors: TabColors,
    scale: f32,
    cx: &mut Context<MainView>,
) -> impl IntoElement {
    let fg = if busy {
        colors.primary
    } else {
        colors.foreground
    };
    let active_bg = colors.active_bg;
    let hover_bg = colors.hover_bg;

    div()
        .id("lyric_engine")
        .size(px(36. * scale))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .when(busy, move |d| d.bg(active_bg))
        .hover(move |s| s.bg(hover_bg))
        .tooltip(|window, cx| Tooltip::new("Lyric Engine · upbeat mix").build(window, cx))
        .on_click(cx.listener(|this, _, _, cx| this.start_lyric_engine(cx)))
        .child(
            svg()
                .path("icons/sparkles.svg")
                .size(px(20. * scale))
                .text_color(fg),
        )
}
