# app_icon

Changes the icon of the running app: the Dock tile on macOS, a window's icon (taskbar,
Alt+Tab) on Windows. The installed icon, in the bundle or the executable, is never
touched, so a closed app always shows its normal one. Empty on Linux, where the icon
comes from the `.desktop` file. No GPUI, no pawse dependencies.

Not here: which icon and when (`pawse/src/doc.md`, "Seasonal icon"), the
notification-area icon (`system_tray/src/doc.md`).

## Files

- `lib.rs` — `Error` and the per-platform exports.
- `macos.rs` — `set_dock_icon`: `NSApplication.applicationIconImage`.
- `win32.rs` — `WindowIcon`, `reset_window_icon`: `WM_SETICON`.

## Rules

- `unsafe` is allowed in this crate only for that FFI.
- Call on the UI thread; off the main thread macOS returns `NotMainThread`.
- `set_dock_icon(None)` brings the bundle's icon back: the property is null-resettable.
- `reset_window_icon` sends null icons, after which Windows falls back to the window
  class icon, which gpui registers from resource 1 of the executable.
- `WindowIcon` loads without `LR_SHARED`: the shared cache matches a resource by name
  whatever its size, so the small icon would be the big one scaled. Its handles are never
  destroyed, because windows go on using them: load it once per process.
