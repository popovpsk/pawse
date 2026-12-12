mod render;

#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "linux")]
mod linux;

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
mod unsupported;

use std::sync::Arc;

use audio_common::{AudioBatch, AudioError};

use crate::cpal_stream::{AudioOutput, OutputConfig};
use crate::ring_buffer::AudioRingBuffer;

// ----- Event type ------------------------------------------------------------

/// Asynchronous events from the platform backend. Currently the only event
/// that needs caller action is `DeviceDisconnected` — everything else (e.g.
/// device sample-rate changes) is reflected in `DeviceSnapshot` atomics
/// directly and consumed via `bit_perfect_status()` without a queued event.
#[derive(Debug, Clone)]
pub enum ExclusiveEvent {
    DeviceDisconnected,
}

// ----- Backend trait (platform-specific implementations) ---------------------

#[derive(Debug, Clone, Copy)]
pub(crate) struct DeviceSnapshot {
    /// Hardware output volume scalar; 1.0 if no hardware volume control.
    pub hw_volume: f32,
    /// Hardware output mute state; false if no hardware mute control.
    pub hw_muted: bool,
    /// Device nominal sample rate in Hz; 0 if unknown.
    pub device_sample_rate: u32,
}

pub(crate) trait Backend: Send + Sync {
    fn write(&self, batch: &AudioBatch) -> usize;
    fn clear(&self);
    fn pause(&self);
    fn resume(&self);
    fn release_paused(&self) {}
    fn set_volume(&self, _: f32) {}
    fn applies_volume(&self) -> bool {
        false
    }
    fn is_playing(&self) -> bool;
    fn begin_fade(&self, start: Option<f32>, target: f32, duration_ms: u32);
    fn take_fade_event(&self) -> Option<crate::FadeEvent>;
    fn reset_fade(&self);
    fn is_alive(&self) -> bool;
    fn take_event(&self) -> Option<ExclusiveEvent>;
    fn original_rate(&self) -> f64;
    fn suppress_cleanup(&self);
    fn allow_cleanup(&self);
    fn device_snapshot(&self) -> DeviceSnapshot;
}

// ----- Public facade ---------------------------------------------------------

pub struct ExclusiveOutput {
    backend: Box<dyn Backend>,
    /// The output config this instance was created with.
    pub config: OutputConfig,
    /// Cached original rate (before exclusive mode changed the device).
    /// Exposed so Output can save it for recreate_stream calls.
    pub original_rate: f64,
    pub device_uid: String,
    pub follows_default: bool,
}

impl ExclusiveOutput {
    /// Creates a new exclusive output.
    ///
    /// `original_rate`: if `Some`, use this rate for final restoration (the "true" pre-exclusive
    /// rate). If `None`, read the device's current rate (first-time activation).
    pub fn new(
        buffer: Arc<AudioRingBuffer>,
        config: OutputConfig,
        device_uid: &str,
        original_rate: Option<f64>,
    ) -> Result<Self, AudioError> {
        #[cfg(target_os = "macos")]
        {
            let backend = macos::MacosBackend::new(buffer, config, device_uid, original_rate)?;
            let rate = backend.original_rate();
            Ok(ExclusiveOutput {
                backend: Box::new(backend),
                config,
                original_rate: rate,
                device_uid: device_uid.to_string(),
                follows_default: false,
            })
        }

        #[cfg(target_os = "windows")]
        {
            let backend = windows::WasapiBackend::new(buffer, config, device_uid, original_rate)?;
            let rate = backend.original_rate();
            Ok(ExclusiveOutput {
                backend: Box::new(backend),
                config,
                original_rate: rate,
                device_uid: device_uid.to_string(),
                follows_default: false,
            })
        }

        #[cfg(target_os = "linux")]
        {
            let backend = linux::PipewireBackend::new(buffer, config, device_uid, original_rate)?;
            let rate = backend.original_rate();
            Ok(ExclusiveOutput {
                backend: Box::new(backend),
                config,
                original_rate: rate,
                device_uid: device_uid.to_string(),
                follows_default: false,
            })
        }

        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            let _ = (buffer, config, device_uid, original_rate);
            Err(AudioError::UnsupportedFormat(
                "Exclusive mode is not supported on this platform".to_string(),
            ))
        }
    }

    #[cfg(target_os = "macos")]
    pub fn native_rate(
        buffer: Arc<AudioRingBuffer>,
        config: OutputConfig,
        device: crate::cpal_stream::SelectedOutputDevice,
        device_uid: &str,
        original_rate: Option<f64>,
    ) -> Result<Self, AudioError> {
        let backend = macos::native::NativeRateBackend::new(
            buffer,
            config,
            device,
            device_uid,
            original_rate,
        )?;
        let rate = backend.original_rate();
        Ok(ExclusiveOutput {
            backend: Box::new(backend),
            config,
            original_rate: rate,
            device_uid: device_uid.to_string(),
            follows_default: false,
        })
    }

    pub fn release_paused(&self) {
        self.backend.release_paused();
    }

    pub fn applies_volume(&self) -> bool {
        self.backend.applies_volume()
    }

    /// Whether the underlying device is still accessible.
    pub fn is_alive(&self) -> bool {
        self.backend.is_alive()
    }

    /// Polls the event queue. Called from `Output::write` / UI render tick.
    pub fn take_event(&self) -> Option<ExclusiveEvent> {
        self.backend.take_event()
    }

    /// Called before creating a replacement `ExclusiveOutput` to prevent
    /// hog-mode release and rate restoration when this instance drops.
    pub fn suppress_cleanup(&self) {
        self.backend.suppress_cleanup();
    }

    /// Reverts `suppress_cleanup` (used in error paths).
    pub fn allow_cleanup(&self) {
        self.backend.allow_cleanup();
    }

    /// Snapshot of device + app state for bit-perfect computation. Lock-free.
    pub(crate) fn device_snapshot(&self) -> DeviceSnapshot {
        self.backend.device_snapshot()
    }

    /// Starts a fade ramp (mirrors `CpalOutputStream::begin_fade`).
    pub fn begin_fade(&self, start: Option<f32>, target: f32, duration_ms: u32) {
        self.backend.begin_fade(start, target, duration_ms);
    }

    /// Returns and clears a pending fade-completion signal from the IOProc.
    pub fn take_fade_event(&self) -> Option<crate::FadeEvent> {
        self.backend.take_fade_event()
    }

    /// Cancels any active fade and restores full gain.
    pub fn reset_fade(&self) {
        self.backend.reset_fade();
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn output_latency(device_uid: Option<&str>) -> Option<std::time::Duration> {
    macos::latency::output_latency(device_uid)
}

/// Releases hog mode and restores the device sample rate after a failed exclusive
/// recreate where `suppress_cleanup` was set on the old output before it was dropped.
pub fn restore_device_state(device_uid: &str, original_rate: f64) {
    #[cfg(target_os = "macos")]
    macos::restore_device_state(device_uid, original_rate);
    // Windows (WASAPI exclusive) and Linux (ALSA hw:) do not persistently mutate
    // device configuration, so there is nothing to restore.
    #[cfg(not(target_os = "macos"))]
    let _ = (device_uid, original_rate);
}

impl AudioOutput for ExclusiveOutput {
    fn write(&self, batch: &AudioBatch) -> usize {
        self.backend.write(batch)
    }

    fn clear(&self) {
        self.backend.clear();
    }

    fn pause(&self) {
        self.backend.pause();
    }

    fn resume(&self) {
        self.backend.resume();
    }

    fn is_playing(&self) -> bool {
        self.backend.is_playing()
    }

    fn set_volume(&self, volume: f32) {
        self.backend.set_volume(volume);
    }
}
