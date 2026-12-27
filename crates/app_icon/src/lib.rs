#![cfg(any(target_os = "macos", target_os = "windows"))]

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod win32;

#[cfg(target_os = "macos")]
pub use macos::set_dock_icon;
#[cfg(target_os = "windows")]
pub use win32::{WindowIcon, reset_window_icon};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[cfg(target_os = "macos")]
    #[error("the Dock icon can be set only on the main thread")]
    NotMainThread,
    #[cfg(target_os = "macos")]
    #[error("the Dock icon image could not be read")]
    Image,
    #[cfg(target_os = "windows")]
    #[error("no Win32 window handle")]
    Handle,
    #[cfg(target_os = "windows")]
    #[error("icon resource: {0}")]
    Resource(#[from] ::windows::core::Error),
}
