use ::windows::Win32::Foundation::{HANDLE, HWND, LPARAM, WPARAM};
use ::windows::Win32::System::LibraryLoader::GetModuleHandleW;
use ::windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR, LoadImageW, SM_CXICON,
    SM_CXSMICON, SYSTEM_METRICS_INDEX, SendMessageW, WM_SETICON,
};
use ::windows::core::PCWSTR;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::Error;

pub struct WindowIcon {
    big: HANDLE,
    small: HANDLE,
}

impl WindowIcon {
    pub fn from_resource(id: u16) -> Result<Self, Error> {
        Ok(Self {
            big: load(id, SM_CXICON)?,
            small: load(id, SM_CXSMICON)?,
        })
    }

    pub fn apply(&self, window: &impl HasWindowHandle) -> Result<(), Error> {
        send(window, self.big, self.small)
    }
}

pub fn reset_window_icon(window: &impl HasWindowHandle) -> Result<(), Error> {
    send(window, HANDLE::default(), HANDLE::default())
}

fn load(id: u16, metric: SYSTEM_METRICS_INDEX) -> Result<HANDLE, Error> {
    let icon = unsafe {
        let module = GetModuleHandleW(None)?;
        let side = GetSystemMetrics(metric);
        LoadImageW(
            Some(module.into()),
            PCWSTR(usize::from(id) as *const u16),
            IMAGE_ICON,
            side,
            side,
            LR_DEFAULTCOLOR,
        )?
    };
    Ok(icon)
}

fn send(window: &impl HasWindowHandle, big: HANDLE, small: HANDLE) -> Result<(), Error> {
    let Ok(RawWindowHandle::Win32(handle)) = window.window_handle().map(|h| h.as_raw()) else {
        return Err(Error::Handle);
    };
    let hwnd = HWND(handle.hwnd.get() as *mut core::ffi::c_void);
    for (kind, icon) in [(ICON_BIG, big), (ICON_SMALL, small)] {
        unsafe {
            SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(kind as usize)),
                Some(LPARAM(icon.0 as isize)),
            )
        };
    }
    Ok(())
}
