use std::time::Duration;

use gpui::{App, Global};

use crate::snow::season;

const DATE_CHECK: Duration = Duration::from_secs(30 * 60);
#[cfg(not(target_os = "macos"))]
pub const WINTER_RESOURCE: u16 = 2;
#[cfg(target_os = "macos")]
const WINTER_DOCK_PNG: &[u8] =
    include_bytes!("../../ui_resources/assets/app-icon/winter/512x512.png");

#[derive(Default)]
struct SeasonalIcon {
    winter: bool,
    #[cfg(target_os = "windows")]
    window_icon: Option<app_icon::WindowIcon>,
}

impl Global for SeasonalIcon {}

pub fn setup(cx: &mut App) {
    cx.set_global(SeasonalIcon::default());
    #[cfg(target_os = "windows")]
    cx.observe_new::<gpui_component::Root>(|_, window, cx| {
        if let Some(window) = window
            && winter(cx)
        {
            apply_to_window(window, cx);
        }
    })
    .detach();
    refresh(cx);
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(DATE_CHECK).await;
            cx.update(refresh);
        }
    })
    .detach();
}

#[cfg(not(target_os = "macos"))]
pub fn winter(cx: &App) -> bool {
    cx.try_global::<SeasonalIcon>()
        .is_some_and(|icon| icon.winter)
}

fn refresh(cx: &mut App) {
    let winter = season::today();
    if cx.global::<SeasonalIcon>().winter == winter {
        return;
    }
    cx.global_mut::<SeasonalIcon>().winter = winter;
    #[cfg(target_os = "macos")]
    if let Err(err) = app_icon::set_dock_icon(winter.then_some(WINTER_DOCK_PNG)) {
        log::warn!("seasonal icon: {err}");
    }
    #[cfg(target_os = "windows")]
    refresh_windows(winter, cx);
    #[cfg(not(target_os = "macos"))]
    crate::tray_bridge::refresh_icon(cx);
}

#[cfg(target_os = "windows")]
fn refresh_windows(winter: bool, cx: &mut App) {
    if winter && cx.global::<SeasonalIcon>().window_icon.is_none() {
        match app_icon::WindowIcon::from_resource(WINTER_RESOURCE) {
            Ok(icon) => cx.global_mut::<SeasonalIcon>().window_icon = Some(icon),
            Err(err) => log::warn!("seasonal icon: {err}"),
        }
    }
    for handle in cx.windows() {
        let _ = handle.update(cx, |_, window, cx| apply_to_window(window, cx));
    }
}

#[cfg(target_os = "windows")]
fn apply_to_window(window: &gpui::Window, cx: &App) {
    let state = cx.global::<SeasonalIcon>();
    let result = match &state.window_icon {
        Some(icon) if state.winter => icon.apply(window),
        _ => app_icon::reset_window_icon(window),
    };
    if let Err(err) = result {
        log::warn!("seasonal icon: {err}");
    }
}
