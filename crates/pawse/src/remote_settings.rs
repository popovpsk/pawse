use gpui::{
    AnyElement, App, AppContext, Entity, Global, Hsla, IntoElement, ParentElement, SharedString,
    Styled, Window, div, prelude::FluentBuilder, px, svg,
};
use gpui_component::{
    Disableable, Icon, Sizable, WindowExt,
    button::{Button, ButtonVariants},
    dialog::{Cancel, Confirm, DialogFooter},
    h_flex,
    input::{Input, InputState},
    v_flex,
};
use ui_components::settings::{SettingField, SettingGroup, SettingItem};

use crate::library_service::LibraryService;
use crate::library_sources::{ConnectState, LibrarySources, ServerStatus};
use crate::localization::tr;
use std::collections::HashSet;
use std::sync::Arc;

use crate::remote_sync::Reconciled;
use crate::servers::torrent::TorrentHost;
use crate::servers::{RemoteConfig, RemoteServer, ServerKind};
use crate::services::Services;
use crate::settings_store::{
    DlnaServer, JellyfinServer, SettingsStore, SubsonicServer, TorrentSource, notify_save_error,
};
use crate::theme_colors::Colors;

const OFFLINE_RETRY: std::time::Duration = std::time::Duration::from_secs(60);
const RECONCILE_RETRY: std::time::Duration = std::time::Duration::from_secs(2);
pub(crate) const COUNT_COLUMN: f32 = 110.;
const PEERS_COLUMN: f32 = 120.;
pub(crate) const ICON_SIZE: f32 = 16.;
const ROW_BG_ALPHA: f32 = 0.4;
const ROW_BUTTON_MATCH: f32 = 0.05;

#[derive(Clone)]
pub struct ServerInputs {
    pub url: Entity<InputState>,
    pub username: Entity<InputState>,
    pub password: Entity<InputState>,
}

impl ServerInputs {
    pub fn new(window: &mut Window, cx: &mut App) -> Self {
        Self {
            url: cx.new(|cx| InputState::new(window, cx).placeholder(tr().server_url.clone())),
            username: cx
                .new(|cx| InputState::new(window, cx).placeholder(tr().server_username.clone())),
            password: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder(tr().server_password.clone())
            }),
        }
    }

    pub fn read(&self, cx: &App) -> Option<(String, String, String)> {
        let url = self.url.read(cx).value().trim().to_string();
        let username = self.username.read(cx).value().trim().to_string();
        let password = self.password.read(cx).value().to_string();
        if url.is_empty() || username.is_empty() {
            return None;
        }
        let url = if url.contains("://") {
            url
        } else {
            format!("http://{url}")
        };
        Some((url, username, password))
    }

    pub fn clear(&self, window: &mut Window, cx: &mut App) {
        for input in [&self.url, &self.username, &self.password] {
            input.update(cx, |state, cx| state.set_value("", window, cx));
        }
    }
}

pub type Connect = fn(Entity<LibrarySources>, ServerInputs, &mut Window, &mut App);

pub fn subsonic_remote(server: &SubsonicServer) -> RemoteServer {
    RemoteServer {
        uri: server.source_uri(),
        name: server.normalized_url(),
        config: RemoteConfig::Subsonic(server.config()),
    }
}

pub fn jellyfin_remote(server: &JellyfinServer) -> RemoteServer {
    RemoteServer {
        uri: server.source_uri(),
        name: server.normalized_url(),
        config: RemoteConfig::Jellyfin(server.config()),
    }
}

pub fn dlna_remote(server: &DlnaServer) -> RemoteServer {
    RemoteServer {
        uri: server.source_uri(),
        name: server.name.clone(),
        config: RemoteConfig::Dlna(server.config()),
    }
}

pub fn torrent_remote(source: &TorrentSource, host: &Arc<TorrentHost>) -> RemoteServer {
    RemoteServer {
        uri: source.source_uri(),
        name: source.name.clone(),
        config: RemoteConfig::Torrent(source.config(host)),
    }
}

pub fn configured_servers(
    subsonic: &[SubsonicServer],
    jellyfin: &[JellyfinServer],
    dlna: &[DlnaServer],
    torrents: &[TorrentSource],
    host: &Arc<TorrentHost>,
) -> Vec<RemoteServer> {
    subsonic
        .iter()
        .map(subsonic_remote)
        .chain(jellyfin.iter().map(jellyfin_remote))
        .chain(dlna.iter().map(dlna_remote))
        .chain(torrents.iter().map(|source| torrent_remote(source, host)))
        .collect()
}

pub fn has_servers(store: &SettingsStore) -> bool {
    !store.subsonic_servers().is_empty()
        || !store.jellyfin_servers().is_empty()
        || !store.dlna_servers().is_empty()
        || !store.torrent_sources().is_empty()
}

pub fn remote_servers(cx: &App) -> Vec<RemoteServer> {
    let store = cx.global::<SettingsStore>();
    configured_servers(
        store.subsonic_servers(),
        store.jellyfin_servers(),
        store.dlna_servers(),
        store.torrent_sources(),
        &cx.global::<Services>().torrents,
    )
}

pub fn reconcile_sources(cx: &mut App) {
    let servers = remote_servers(cx);
    let services = cx.global::<Services>();
    let reconciled = services.library.reconcile_remote(&servers);
    let queue = services.playback_queue.borrow().tracks_vec();
    let orphans = crate::remote_sync::orphaned_tracks(
        &*services.library.repo(),
        &reconciled,
        cx.global::<SettingsStore>().music_folders(),
        &queue,
    );
    if let Some(configs) = reconciled.configs {
        services.remote_media.set_servers(configs);
    }
    crate::services::drop_from_restored_queue(&orphans, cx);
}

#[derive(Default)]
struct SourceUpdate {
    running: bool,
    requested: bool,
    changed: bool,
    scrobbling: bool,
    sync: HashSet<String>,
}

impl Global for SourceUpdate {}

fn update_sources(sync: &[RemoteServer], scrobbling: bool, cx: &mut App) {
    let update = cx.default_global::<SourceUpdate>();
    update.requested = true;
    update.scrobbling |= scrobbling;
    update.sync.extend(sync.iter().map(RemoteServer::key));
    if std::mem::replace(&mut update.running, true) {
        return;
    }
    cx.spawn(async move |cx| {
        while let Some((library, servers)) = cx.update(next_source_update) {
            let reconciled = cx
                .background_executor()
                .spawn(async move { library.update_remote(&servers) })
                .await;
            if cx.update(|cx| finish_source_update(reconciled, cx)) {
                cx.background_executor().timer(RECONCILE_RETRY).await;
            }
        }
    })
    .detach();
}

fn next_source_update(cx: &mut App) -> Option<(Arc<LibraryService>, Vec<RemoteServer>)> {
    let update = cx.global_mut::<SourceUpdate>();
    if !std::mem::take(&mut update.requested) {
        update.running = false;
        return None;
    }
    let library = cx.global::<Services>().library.clone();
    Some((library, remote_servers(cx)))
}

fn finish_source_update(reconciled: Reconciled, cx: &mut App) -> bool {
    if let Some(configs) = reconciled.configs {
        cx.global::<Services>().remote_media.set_servers(configs);
    }
    let update = cx.global_mut::<SourceUpdate>();
    update.changed |= reconciled.changed;
    update.requested |= reconciled.failed;
    if update.requested {
        return reconciled.failed;
    }
    let changed = std::mem::take(&mut update.changed);
    let scrobbling = std::mem::take(&mut update.scrobbling);
    let sync = std::mem::take(&mut update.sync);
    if changed {
        cx.global::<Services>()
            .library
            .refresh_after_source_change();
    }
    if changed || scrobbling {
        crate::scrobble_bridge::apply_settings(cx);
    }
    let mut servers = remote_servers(cx);
    servers.retain(|server| sync.contains(&server.key()));
    cx.global::<Services>().library.sync_remote(servers);
    false
}

pub fn sync_all(cx: &mut App) {
    let servers = remote_servers(cx);
    update_sources(&servers, false, cx);
}

pub fn sync_offline(cx: &mut App) {
    let servers = remote_servers(cx);
    cx.global::<Services>().library.sync_offline_remote(servers);
}

pub fn watch_offline_servers(cx: &mut App) {
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(OFFLINE_RETRY).await;
            cx.update(sync_offline);
        }
    })
    .detach();
}

pub fn set_connecting(
    sources: &Entity<LibrarySources>,
    kind: ServerKind,
    state: ConnectState,
    cx: &mut App,
) {
    sources.update(cx, |sources, cx| {
        sources.set_connect_state(kind, state);
        cx.notify();
    });
}

pub fn server_moved(config: &RemoteConfig, cx: &mut App) {
    match cx.global_mut::<SettingsStore>().update_server(config) {
        Ok(true) => update_sources(&[], false, cx),
        Ok(false) => {}
        Err(e) => notify_save_error(cx, e),
    }
}

pub fn added(server: RemoteServer, cx: &mut App) {
    update_sources(&[server], true, cx);
}

fn remove_server(server: &RemoteServer, cx: &mut App) {
    let removed = cx
        .global_mut::<SettingsStore>()
        .remove_server(server.kind(), &server.uri);
    if let Err(e) = removed {
        notify_save_error(cx, e);
    }
    update_sources(&[], false, cx);
    crate::scrobble_bridge::apply_settings(cx);
    let client = server.config.client();
    net_runtime::handle().spawn_blocking(move || client.forget());
}

fn confirm_remove_server(server: RemoteServer, window: &mut Window, cx: &mut App) {
    window.open_dialog(cx, move |dialog, _window, _cx| {
        let server = server.clone();
        dialog
            .overlay_closable(false)
            .close_button(false)
            .title(tr().remove_server_confirm_title.clone())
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
                remove_server(&server, cx);
                true
            })
    });
}

struct Ids {
    browse: &'static str,
    sync: &'static str,
    scrobbling: &'static str,
    remove: &'static str,
    connect: &'static str,
}

fn ids(kind: ServerKind) -> Ids {
    match kind {
        ServerKind::Jellyfin => Ids {
            browse: "jellyfin-browse",
            sync: "jellyfin-sync",
            scrobbling: "jellyfin-scrobbling",
            remove: "jellyfin-remove",
            connect: "jellyfin-connect",
        },
        ServerKind::Subsonic => Ids {
            browse: "subsonic-browse",
            sync: "subsonic-sync",
            scrobbling: "subsonic-scrobbling",
            remove: "subsonic-remove",
            connect: "subsonic-connect",
        },
        ServerKind::Dlna => Ids {
            browse: "dlna-browse",
            sync: "dlna-sync",
            scrobbling: "dlna-scrobbling",
            remove: "dlna-remove",
            connect: "dlna-connect",
        },
        ServerKind::Torrent => Ids {
            browse: "torrent-browse",
            sync: "torrent-sync",
            scrobbling: "torrent-scrobbling",
            remove: "torrent-remove",
            connect: "torrent-add",
        },
    }
}

fn row_merges_with_buttons(cx: &App) -> bool {
    let row = Colors::background(cx).blend(Colors::muted(cx));
    Colors::distance(row, Colors::secondary(cx)) < ROW_BUTTON_MATCH
}

pub(crate) fn row_colors(cx: &App) -> (Hsla, Hsla) {
    let background = if row_merges_with_buttons(cx) {
        Colors::muted(cx).opacity(ROW_BG_ALPHA)
    } else {
        Colors::muted(cx)
    };
    (background, Colors::border(cx))
}

pub fn server_list(state: &LibrarySources, kind: ServerKind, cx: &App) -> Option<AnyElement> {
    let ids = ids(kind);
    let muted_fg = Colors::muted_foreground(cx);
    let (row_bg, row_border) = row_colors(cx);
    let mut list = v_flex().gap_2().w_full();
    let mut empty = true;
    for (ix, row) in state.remote(kind).enumerate() {
        empty = false;
        let status_color = match row.status {
            ServerStatus::Online => Colors::primary(cx),
            ServerStatus::Offline => Colors::danger(cx),
            ServerStatus::Syncing => muted_fg,
        };
        let syncing = row.status == ServerStatus::Syncing;
        let for_sync = row.server.clone();
        let for_remove = row.server.clone();
        let web_url = row.server.config.web_url().map(str::to_string);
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
                            svg()
                                .flex_shrink_0()
                                .path(match kind {
                                    ServerKind::Torrent => "icons/torrent.svg",
                                    ServerKind::Subsonic
                                    | ServerKind::Jellyfin
                                    | ServerKind::Dlna => "icons/devices.svg",
                                })
                                .size(px(ICON_SIZE))
                                .text_color(muted_fg),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .text_sm()
                                .text_color(Colors::foreground(cx))
                                .child(row.title.clone()),
                        )
                        .when_some(web_url, |row, url| {
                            row.child(
                                Button::new((ids.browse, ix))
                                    .small()
                                    .icon(Icon::default().path("icons/external-link.svg"))
                                    .tooltip(tr().open_in_browser.clone())
                                    .on_click(move |_, _, cx| cx.open_url(&url)),
                            )
                        })
                        .when(kind.manual_sync(), |row| {
                            row.child(
                                Button::new((ids.sync, ix))
                                    .small()
                                    .icon(Icon::default().path("icons/refresh.svg"))
                                    .tooltip(tr().server_sync.clone())
                                    .loading(syncing)
                                    .disabled(syncing)
                                    .on_click(move |_, _, cx| {
                                        update_sources(std::slice::from_ref(&for_sync), false, cx);
                                    }),
                            )
                        })
                        .when(kind.imports_favorites(), |row| {
                            row.child(
                                Button::new((ids.scrobbling, ix))
                                    .small()
                                    .label(tr().server_scrobbling_link.clone())
                                    .on_click(|_, window, cx| {
                                        window.dispatch_action(
                                            Box::new(crate::settings_view::OpenScrobblingSettings),
                                            cx,
                                        );
                                    }),
                            )
                        })
                        .child(
                            Button::new((ids.remove, ix))
                                .small()
                                .label(tr().remove.clone())
                                .on_click(move |_, window, cx| {
                                    confirm_remove_server(for_remove.clone(), window, cx);
                                }),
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
                                .child(row.count_label.clone()),
                        )
                        .when(kind.has_peers(), |line| {
                            line.child(
                                div()
                                    .min_w(px(0.))
                                    .w(px(PEERS_COLUMN))
                                    .children(row.peers_label.clone()),
                            )
                        })
                        .child(div().flex_1())
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .gap_1p5()
                                .items_center()
                                .child(div().size(px(8.)).rounded_full().bg(status_color))
                                .child(
                                    div()
                                        .text_color(status_color)
                                        .child(row.status_label.clone()),
                                ),
                        ),
                )
                .children(row.message.clone().map(|message| {
                    div()
                        .min_w(px(0.))
                        .max_w_full()
                        .text_xs()
                        .text_color(muted_fg)
                        .child(message)
                })),
        );
    }
    (!empty).then(|| list.into_any_element())
}

fn server_form(
    sources: &Entity<LibrarySources>,
    kind: ServerKind,
    inputs: &ServerInputs,
    connect: Connect,
    cx: &App,
) -> AnyElement {
    let state = sources.read(cx).connect_state(kind);
    let sources = sources.clone();
    let for_connect = inputs.clone();
    v_flex()
        .gap_2()
        .child(
            h_flex()
                .flex_wrap()
                .gap_2()
                .child(
                    div()
                        .flex_shrink_0()
                        .w(px(260.))
                        .child(Input::new(&inputs.url).small()),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .w(px(150.))
                        .child(Input::new(&inputs.username).small()),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .w(px(150.))
                        .child(Input::new(&inputs.password).small().mask_toggle()),
                )
                .child(
                    Button::new(ids(kind).connect)
                        .small()
                        .label(tr().server_connect.clone())
                        .loading(state.connecting)
                        .disabled(state.connecting)
                        .on_click(move |_, window, cx| {
                            connect(sources.clone(), for_connect.clone(), window, cx);
                        }),
                ),
        )
        .when_some(state.error, |form, error| {
            form.child(
                div()
                    .min_w(px(0.))
                    .max_w_full()
                    .text_xs()
                    .text_color(Colors::danger(cx))
                    .child(error),
            )
        })
        .into_any_element()
}

pub fn server_group(
    kind: ServerKind,
    description: Option<SharedString>,
    sources: Entity<LibrarySources>,
    inputs: ServerInputs,
    connect: Connect,
) -> SettingGroup {
    let item = SettingItem::unlabeled(SettingField::render(move |_window, cx: &mut App| {
        let list = server_list(sources.read(cx), kind, cx);
        let form = server_form(&sources, kind, &inputs, connect, cx);
        v_flex().gap_3().w_full().children(list).child(form)
    }));
    let item = match description {
        Some(description) => item.description(description),
        None => item,
    };
    SettingGroup::new()
        .title(SharedString::from(kind.title()))
        .item(item)
}
