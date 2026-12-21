use std::path::Path;

use audio_common::AudioSource;
use audio_decoder::Decoder;
use music_library::Track;

use crate::library_service::LibraryService;
use crate::remote_media::RemoteMedia;

const BPM_FLOOR: u16 = 100;
const ANALYSIS_SECONDS: usize = 24;
const ENERGY_WINDOW_MS: usize = 10;

pub fn upbeat_mix(library: &LibraryService, remote_media: &RemoteMedia) -> Vec<Track> {
    library
        .all_tracks()
        .into_iter()
        .filter(|track| track.available && !track.is_cue)
        .filter(|track| {
            let Some(lyrics) = library.lyrics_text(track.id) else {
                return false;
            };
            if !is_upbeat_lyrics(&lyrics) {
                return false;
            }
            let path = track
                .own_file()
                .map(std::path::PathBuf::from)
                .or_else(|| remote_media.cached(Path::new(&track.path)));
            let Some(path) = path else {
                return false;
            };
            match estimate_bpm(&path) {
                Ok(Some(bpm)) => meets_tempo_floor(bpm),
                Ok(None) => false,
                Err(error) => {
                    log::debug!(
                        "Lyric Engine skipped BPM analysis for track {}: {error}",
                        track.id
                    );
                    false
                }
            }
        })
        .collect()
}

fn meets_tempo_floor(bpm: u16) -> bool {
    bpm >= BPM_FLOOR
}

fn is_upbeat_lyrics(text: &str) -> bool {
    const UPBEAT: &[&str] = &[
        "alive", "dance", "dream", "free", "fun", "glad", "good", "happy", "joy", "laugh", "love",
        "party", "shine", "smile", "sun", "win",
    ];
    const SAD: &[&str] = &[
        "alone", "cry", "dark", "dead", "goodbye", "grief", "hurt", "lonely", "loss", "miss",
        "pain", "sad", "tears", "wish", "without",
    ];

    let words = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty());
    let (upbeat, sad) = words.fold((0, 0), |(upbeat, sad), word| {
        let word = word.to_ascii_lowercase();
        (
            upbeat + usize::from(UPBEAT.contains(&word.as_str())),
            sad + usize::from(SAD.contains(&word.as_str())),
        )
    });
    upbeat > sad && upbeat > 0
}

fn estimate_bpm(path: &Path) -> Result<Option<u16>, audio_common::AudioError> {
    let mut decoder = Decoder::open(path)?;
    let params = decoder.params();
    let rate = params.sample_rate as usize;
    let channels = params.channels_count() as usize;
    if rate == 0 || channels == 0 {
        return Ok(None);
    }

    let samples_per_window = (rate * ENERGY_WINDOW_MS / 1000).max(1) * channels;
    let mut energies = Vec::new();
    let mut sample_count = 0usize;
    let max_samples = rate * ANALYSIS_SECONDS * channels;
    let mut samples = Vec::new();

    while sample_count < max_samples {
        let batch = match decoder.next_buffer() {
            Ok(Some(batch)) => batch,
            Ok(None) => break,
            Err(error) => return Err(error),
        };
        batch.data.to_f32_into(&mut samples);
        let remaining = max_samples - sample_count;
        let take = samples.len().min(remaining);
        for frame in samples[..take].chunks_exact(channels) {
            let mono = frame.iter().map(|sample| sample.abs()).sum::<f32>() / channels as f32;
            if energies.is_empty() || sample_count % samples_per_window < channels {
                energies.push(mono);
            } else if let Some(energy) = energies.last_mut() {
                *energy += mono;
            }
            sample_count += channels;
        }
    }

    Ok(estimate_bpm_from_energies(&energies))
}

fn estimate_bpm_from_energies(energies: &[f32]) -> Option<u16> {
    if energies.len() < 300 {
        return None;
    }
    let onsets: Vec<f32> = energies
        .windows(2)
        .map(|pair| (pair[1] - pair[0]).max(0.))
        .collect();
    let min_lag = (60_000 / (200 * ENERGY_WINDOW_MS)) as usize;
    let max_lag = (60_000 / (50 * ENERGY_WINDOW_MS)) as usize;
    let best_lag = (min_lag..=max_lag.min(onsets.len() / 2))
        .map(|lag| {
            let score = onsets
                .iter()
                .skip(lag)
                .zip(onsets.iter())
                .map(|(later, earlier)| later * earlier)
                .sum::<f32>();
            (lag, score)
        })
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(lag, _)| lag)?;
    let bpm = (60_000 / (best_lag * ENERGY_WINDOW_MS)) as u16;
    Some(bpm)
}

#[cfg(test)]
mod tests {
    use super::{estimate_bpm_from_energies, is_upbeat_lyrics, meets_tempo_floor};

    #[test]
    fn upbeat_lyrics_must_outweigh_sad_lyrics() {
        assert!(is_upbeat_lyrics("I feel alive, let's dance and smile"));
        assert!(!is_upbeat_lyrics("I feel alone and cry, no smile"));
        assert!(!is_upbeat_lyrics("the road goes on forever"));
    }

    #[test]
    fn estimates_tempo_from_regular_onsets() {
        let energies: Vec<f32> = (0..2400)
            .map(|ix| if ix % 50 == 0 { 1. } else { 0. })
            .collect();
        assert_eq!(estimate_bpm_from_energies(&energies), Some(120));
    }

    #[test]
    fn excludes_tempo_below_the_upbeat_floor() {
        assert!(!meets_tempo_floor(99));
        assert!(meets_tempo_floor(100));
    }

    #[test]
    fn returns_no_tempo_for_short_audio() {
        assert_eq!(estimate_bpm_from_energies(&[0.1; 100]), None);
    }
}
