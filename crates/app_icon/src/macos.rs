use objc2::{AnyThread, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSImage};
use objc2_foundation::NSData;

use crate::Error;

pub fn set_dock_icon(image: Option<&[u8]>) -> Result<(), Error> {
    let main_thread = MainThreadMarker::new().ok_or(Error::NotMainThread)?;
    let image = image
        .map(|bytes| {
            NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(bytes)).ok_or(Error::Image)
        })
        .transpose()?;
    let app = NSApplication::sharedApplication(main_thread);
    unsafe { app.setApplicationIconImage(image.as_deref()) };
    Ok(())
}
