pub(super) mod cf;
pub(super) mod format;
pub(super) mod hog;
pub(super) mod ioproc;
pub(super) mod latency;
pub(super) mod listeners;
pub(super) mod native;
pub(super) mod sample_rate;
pub(super) mod sleep;

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use audio_common::{AudioBatch, AudioError};
use objc2_core_audio::AudioDeviceIOProcID;

use crate::cpal_stream::{OutputConfig, PlaybackState};
use crate::ring_buffer::AudioRingBuffer;

use super::render::{RenderCtx, STATE_IDLE, STATE_PLAYING};
use super::{Backend, DeviceSnapshot, ExclusiveEvent};
use format::{apply_format, read_device_format, set_and_wait_sample_rate};
use hog::{acquire_hog_mode, get_device_id_by_uid, get_hogging_pid, release_hog_mode};
use ioproc::{create_ioproc, destroy_ioproc, start_ioproc, stop_ioproc};
use listeners::{DeviceWatch, Listeners};
use sample_rate::get_available_samplerates;
use sleep::SleepPreventer;

// ----- Inner device state (protected by inner Mutex) -------------------------

struct MacosInner {
    device_id: u32,
    proc_id: AudioDeviceIOProcID,
    /// The "leaked" Arc<IoprocCtx> refcount held inside the IOProc registration.
    ioproc_ctx_raw: usize,
    original_rate: f64,
    hog_acquired: bool,
    playback_state: PlaybackState,
    listeners: Option<Listeners>,
    sleep: SleepPreventer,
    /// Suppresses rate restoration + hog release during format-change reinit
    /// on the same device (avoids racing another app for hog mode mid-swap).
    suppress_cleanup: bool,
}

struct MacosShared {
    watch: Arc<DeviceWatch>,
    inner: Mutex<MacosInner>,
    iopc_ctx: Arc<RenderCtx>,
}

// ----- Tear-down helper -------------------------------------------------------

fn tear_down_inner(inner: &mut MacosInner, shared: &MacosShared) {
    if inner.device_id == 0 {
        return;
    }

    stop_ioproc(inner.device_id, inner.proc_id);
    shared.iopc_ctx.playing.store(STATE_IDLE, Ordering::SeqCst);
    inner.sleep.allow();

    inner.listeners = None;

    destroy_ioproc(inner.device_id, inner.proc_id, inner.ioproc_ctx_raw);

    if !inner.suppress_cleanup {
        if let Ok(asbd) = read_device_format(inner.device_id)
            && (asbd.mSampleRate - inner.original_rate).abs() > 0.5
        {
            let _ = set_and_wait_sample_rate(inner.device_id, inner.original_rate);
        }
        // Check the actual hogging PID rather than relying on hog_acquired.
        // After recreate_exclusive the new instance has hog_acquired=false because
        // acquire_hog_mode saw our PID already held hog (the old instance skipped
        // release via suppress_cleanup). The flag is wrong in that path, so we
        // verify ownership directly.
        let self_pid = std::process::id() as i32;
        if get_hogging_pid(inner.device_id).ok() == Some(self_pid) {
            release_hog_mode(inner.device_id);
        }
        inner.hog_acquired = false;
    }

    inner.device_id = 0;
    inner.proc_id = None;
    inner.ioproc_ctx_raw = 0;
    inner.playback_state = PlaybackState::Idle;
}

// ----- Init helper (no listeners) ---------------------------------------------

fn init_inner_no_listener(
    device_id: u32,
    config: OutputConfig,
    original_rate: Option<f64>,
    iopc_ctx: &Arc<RenderCtx>,
) -> Result<MacosInner, AudioError> {
    let orig_rate = match original_rate {
        Some(r) => r,
        None => read_device_format(device_id)
            .map(|f| f.mSampleRate)
            .unwrap_or(44100.0),
    };

    let hog_acquired = acquire_hog_mode(device_id)?;

    let available_rates = get_available_samplerates(device_id).unwrap_or_default();

    if let Err(e) = apply_format(device_id, &config, &available_rates) {
        if hog_acquired {
            release_hog_mode(device_id);
        }
        return Err(e);
    }

    let (proc_id, ioproc_ctx_raw) = match create_ioproc(device_id, iopc_ctx.clone()) {
        Ok(pair) => pair,
        Err(e) => {
            if hog_acquired {
                release_hog_mode(device_id);
            }
            return Err(e);
        }
    };

    Ok(MacosInner {
        device_id,
        proc_id,
        ioproc_ctx_raw,
        original_rate: orig_rate,
        hog_acquired,
        playback_state: PlaybackState::Idle,
        listeners: None,
        sleep: SleepPreventer::new(),
        suppress_cleanup: false,
    })
}

// ----- MacosBackend -----------------------------------------------------------

pub(crate) struct MacosBackend {
    shared: Arc<MacosShared>,
}

impl MacosBackend {
    pub(crate) fn new(
        buffer: Arc<AudioRingBuffer>,
        config: OutputConfig,
        device_uid: &str,
        original_rate: Option<f64>,
    ) -> Result<Self, AudioError> {
        let device_id = get_device_id_by_uid(device_uid)?;

        let iopc_ctx = Arc::new(RenderCtx {
            buffer,
            playing: AtomicU8::new(STATE_IDLE),
            fade: crate::cpal_stream::FadeState::new(),
            sample_rate: config.sample_rate,
            channels: config.channels,
        });

        // Step 1: init device state (without listeners yet)
        let mut inner = init_inner_no_listener(device_id, config, original_rate, &iopc_ctx)?;

        let watch = DeviceWatch::new(device_id);
        inner.listeners = Some(Listeners::register(device_id, config.channels, &watch));
        let shared = Arc::new(MacosShared {
            watch,
            inner: Mutex::new(inner),
            iopc_ctx,
        });

        Ok(MacosBackend { shared })
    }
}

impl Drop for MacosBackend {
    fn drop(&mut self) {
        if let Ok(mut inner) = self.shared.inner.lock() {
            tear_down_inner(&mut inner, &self.shared);
        }
    }
}

impl Backend for MacosBackend {
    fn write(&self, batch: &AudioBatch) -> usize {
        if !self.shared.watch.alive.load(Ordering::Relaxed) {
            return 0;
        }
        if self.shared.iopc_ctx.playing.load(Ordering::Relaxed) != STATE_PLAYING {
            return 0;
        }
        self.shared
            .iopc_ctx
            .buffer
            .write_samples_blocking(&batch.data)
    }

    fn clear(&self) {
        self.shared.iopc_ctx.buffer.clear();
    }

    fn pause(&self) {
        if let Ok(mut inner) = self.shared.inner.lock() {
            if inner.playback_state != PlaybackState::Playing {
                return;
            }
            stop_ioproc(inner.device_id, inner.proc_id);
            inner.sleep.allow();
            inner.playback_state = PlaybackState::Paused;
        }
        self.shared
            .iopc_ctx
            .playing
            .store(STATE_IDLE, Ordering::SeqCst);
    }

    fn resume(&self) {
        let started = {
            let mut inner = match self.shared.inner.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            if inner.playback_state == PlaybackState::Playing {
                return;
            }
            match start_ioproc(inner.device_id, inner.proc_id) {
                Ok(()) => {
                    inner.playback_state = PlaybackState::Playing;
                    inner.sleep.prevent();
                    true
                }
                Err(e) => {
                    log::warn!("coreaudio: resume failed: {}", e);
                    false
                }
            }
        };
        if started {
            self.shared
                .iopc_ctx
                .playing
                .store(STATE_PLAYING, Ordering::SeqCst);
        }
    }

    fn is_playing(&self) -> bool {
        self.shared
            .inner
            .lock()
            .map(|g| g.playback_state == PlaybackState::Playing)
            .unwrap_or(false)
    }

    fn begin_fade(&self, start: Option<f32>, target: f32, duration_ms: u32) {
        let ctx = &self.shared.iopc_ctx;
        ctx.fade.begin(ctx.sample_rate, start, target, duration_ms);
    }

    fn take_fade_event(&self) -> Option<crate::FadeEvent> {
        self.shared.iopc_ctx.fade.take_event()
    }

    fn reset_fade(&self) {
        self.shared.iopc_ctx.fade.reset();
    }

    fn is_alive(&self) -> bool {
        self.shared.watch.is_alive()
    }

    fn take_event(&self) -> Option<ExclusiveEvent> {
        self.shared.watch.take_event()
    }

    fn original_rate(&self) -> f64 {
        self.shared
            .inner
            .lock()
            .map(|g| g.original_rate)
            .unwrap_or(0.0)
    }

    fn suppress_cleanup(&self) {
        if let Ok(mut g) = self.shared.inner.lock() {
            g.suppress_cleanup = true;
        }
    }

    fn allow_cleanup(&self) {
        if let Ok(mut g) = self.shared.inner.lock() {
            g.suppress_cleanup = false;
        }
    }

    fn device_snapshot(&self) -> DeviceSnapshot {
        self.shared.watch.snapshot()
    }
}

/// Releases hog mode and restores the device sample rate.
///
/// Called when `suppress_cleanup` was set on the old exclusive output before dropping
/// it and then the new exclusive setup fails. In that case the old Drop skipped hog
/// release and rate restoration, so we do it here.
pub(super) fn restore_device_state(uid: &str, orig_rate: f64) {
    if let Ok(device_id) = hog::get_device_id_by_uid(uid) {
        let _ = format::set_nominal_sample_rate(device_id, orig_rate);
        if get_hogging_pid(device_id).ok() == Some(std::process::id() as i32) {
            release_hog_mode(device_id);
        }
    }
}
