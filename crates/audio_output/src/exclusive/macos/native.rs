use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use audio_common::{AudioBatch, AudioError};

use crate::cpal_stream::{AudioOutput, CpalOutputStream, OutputConfig, SelectedOutputDevice};
use crate::ring_buffer::AudioRingBuffer;

use super::super::{Backend, DeviceSnapshot, ExclusiveEvent};
use super::format::{read_nominal_sample_rate, set_and_wait_nominal_rate};
use super::hog::get_device_id_by_uid;
use super::listeners::{DeviceWatch, Listeners};
use super::sample_rate::{get_available_ranges, pick_nominal_rate};

struct RateRestore {
    device_id: u32,
    original_rate: f64,
    suppressed: AtomicBool,
}

impl Drop for RateRestore {
    fn drop(&mut self) {
        if self.suppressed.load(Ordering::SeqCst) {
            return;
        }
        if read_nominal_sample_rate(self.device_id)
            .is_some_and(|rate| (rate - self.original_rate).abs() > 0.5)
            && let Err(e) = set_and_wait_nominal_rate(self.device_id, self.original_rate)
        {
            log::warn!("coreaudio: can't restore the device sample rate: {e}");
        }
    }
}

pub(crate) struct NativeRateBackend {
    stream: CpalOutputStream,
    _listeners: Listeners,
    watch: Arc<DeviceWatch>,
    restore: RateRestore,
}

impl NativeRateBackend {
    pub(crate) fn new(
        buffer: Arc<AudioRingBuffer>,
        config: OutputConfig,
        device: SelectedOutputDevice,
        device_uid: &str,
        original_rate: Option<f64>,
    ) -> Result<Self, AudioError> {
        let device_id = get_device_id_by_uid(device_uid)?;
        let current = read_nominal_sample_rate(device_id);
        let original_rate = original_rate.or(current).unwrap_or(44100.0);
        let restore = RateRestore {
            device_id,
            original_rate,
            suppressed: AtomicBool::new(false),
        };

        let ranges = get_available_ranges(device_id).unwrap_or_default();
        let target = f64::from(pick_nominal_rate(config.sample_rate, &ranges));
        if let Err(e) = set_and_wait_nominal_rate(device_id, target) {
            log::warn!("coreaudio: native sample rate: {e}");
        }

        let watch = DeviceWatch::new(device_id);
        let listeners = Listeners::register(device_id, config.channels, &watch);
        let stream = CpalOutputStream::new(buffer, config, device)?;

        Ok(Self {
            stream,
            _listeners: listeners,
            watch,
            restore,
        })
    }
}

impl Backend for NativeRateBackend {
    fn write(&self, batch: &AudioBatch) -> usize {
        if !self.watch.is_alive() {
            return 0;
        }
        self.stream.write(batch)
    }

    fn clear(&self) {
        self.stream.clear();
    }

    fn pause(&self) {
        self.stream.pause();
    }

    fn resume(&self) {
        self.stream.resume();
    }

    fn release_paused(&self) {
        self.stream.release();
    }

    fn set_volume(&self, volume: f32) {
        self.stream.set_volume(volume);
    }

    fn applies_volume(&self) -> bool {
        true
    }

    fn is_playing(&self) -> bool {
        self.stream.is_playing()
    }

    fn begin_fade(&self, start: Option<f32>, target: f32, duration_ms: u32) {
        self.stream.begin_fade(start, target, duration_ms);
    }

    fn take_fade_event(&self) -> Option<crate::FadeEvent> {
        self.stream.take_fade_event()
    }

    fn reset_fade(&self) {
        self.stream.reset_fade();
    }

    fn is_alive(&self) -> bool {
        self.watch.is_alive()
    }

    fn take_event(&self) -> Option<ExclusiveEvent> {
        if self.stream.take_device_lost() {
            return Some(ExclusiveEvent::DeviceDisconnected);
        }
        self.watch.take_event()
    }

    fn original_rate(&self) -> f64 {
        self.restore.original_rate
    }

    fn suppress_cleanup(&self) {
        self.restore.suppressed.store(true, Ordering::SeqCst);
    }

    fn allow_cleanup(&self) {
        self.restore.suppressed.store(false, Ordering::SeqCst);
    }

    fn device_snapshot(&self) -> DeviceSnapshot {
        self.watch.snapshot()
    }
}
