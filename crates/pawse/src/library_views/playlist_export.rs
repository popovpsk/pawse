use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{App, AppContext, SharedString, Window};
use gpui_component::{WindowExt, notification::Notification};
use playlist_file::Entry;
use ui_resources::i18n::playlist_import_strings;

use crate::settings_store::SettingsStore;

static PICKING: AtomicBool = AtomicBool::new(false);

pub(crate) fn start(
    name: &str,
    tracks: &[Rc<music_library::Track>],
    artists: &HashMap<i64, SharedString>,
    window: &mut Window,
    cx: &mut App,
) {
    if PICKING.load(Ordering::Acquire) {
        return;
    }
    let strings = playlist_import_strings();
    let total = tracks.len();
    let entries = entries(tracks, artists);
    if entries.is_empty() {
        window.push_notification(Notification::warning(strings.export_nothing.clone()), cx);
        return;
    }
    let roots = cx.global::<SettingsStore>().music_folders().to_vec();
    let playlist_name = name.to_string();
    let file_name = format!("{}.m3u8", file_stem(name));
    PICKING.store(true, Ordering::Release);
    cx.spawn(async move |cx| {
        let picked = rfd::AsyncFileDialog::new()
            .set_file_name(&file_name)
            .add_filter("M3U8", &["m3u8"])
            .save_file()
            .await;
        PICKING.store(false, Ordering::Release);
        let Some(picked) = picked else {
            return;
        };
        let file: PathBuf = picked.path().to_path_buf();
        let result = cx
            .background_spawn(async move {
                playlist_file::write(&file, &playlist_name, &entries, &roots)
            })
            .await;
        cx.update(|cx| {
            let strings = playlist_import_strings();
            let notification = match result {
                Ok(written) if written == total => Notification::success(strings.exported(written)),
                Ok(written) => Notification::info(strings.exported_some(written, total)),
                Err(e) => {
                    log::warn!("Failed to export a playlist: {e}");
                    Notification::error(strings.export_failed(&e.to_string()))
                }
            };
            notify(notification, cx);
        });
    })
    .detach();
}

fn entries(
    tracks: &[Rc<music_library::Track>],
    artists: &HashMap<i64, SharedString>,
) -> Vec<Entry> {
    tracks
        .iter()
        .filter_map(|track| {
            let path = track.own_file()?;
            let title = match artists.get(&track.id).filter(|artist| !artist.is_empty()) {
                Some(artist) => format!("{artist} - {}", track.title),
                None => track.title.clone(),
            };
            Some(Entry {
                path: path.to_path_buf(),
                title,
                duration_secs: track
                    .duration_ms
                    .filter(|ms| *ms > 0)
                    .map(|ms| (ms as u64).div_ceil(1000)),
            })
        })
        .collect()
}

fn file_stem(name: &str) -> String {
    let stem: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let stem = stem.trim().trim_end_matches('.');
    if stem.is_empty() {
        "Playlist".to_string()
    } else {
        stem.to_string()
    }
}

fn notify(notification: Notification, cx: &mut App) {
    let Some(handle) = crate::main_window(cx) else {
        return;
    };
    let _ = handle.update(cx, |_, window, cx| {
        window.push_notification(notification, cx);
    });
}
