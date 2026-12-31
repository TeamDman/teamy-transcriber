//! Inline WAV playback shared by the timeline, waveform, and recording views.

use eyre::Context;
use eyre::Result;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
#[cfg(windows)]
use std::time::Duration;

/// Snapshot of the current playback state for UI rendering.
#[derive(Clone, Debug, Default)]
pub struct PlaybackSnapshot {
    pub playing_path: Option<PathBuf>,
    pub position_secs: f32,
    pub duration_secs: f32,
    pub last_error: Option<String>,
}

/// Shared progress written by the output callback.
#[derive(Debug)]
struct PlaybackProgress {
    played_frames: AtomicU64,
    total_frames: AtomicU64,
    sample_rate: AtomicU32,
    playing: AtomicBool,
    path: Mutex<Option<PathBuf>>,
    error: Mutex<Option<String>>,
}

impl Default for PlaybackProgress {
    fn default() -> Self {
        Self {
            played_frames: AtomicU64::new(0),
            total_frames: AtomicU64::new(0),
            sample_rate: AtomicU32::new(48_000),
            playing: AtomicBool::new(false),
            path: Mutex::new(None),
            error: Mutex::new(None),
        }
    }
}

impl PlaybackProgress {
    fn set_error(&self, error: impl Into<String>) {
        if let Ok(mut slot) = self.error.lock() {
            *slot = Some(error.into());
        }
        self.playing.store(false, Ordering::Release);
    }
}

/// Self-contained WAV player with a background output stream.
#[derive(Debug)]
pub struct AudioPlayer {
    progress: Arc<PlaybackProgress>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Default for AudioPlayer {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioPlayer {
    /// Create an idle player.
    #[must_use]
    pub fn new() -> Self {
        Self {
            progress: Arc::new(PlaybackProgress::default()),
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
        }
    }

    /// Play a WAV file, stopping any previous playback first.
    pub fn play(&mut self, path: PathBuf) {
        self.stop();
        let stop = Arc::new(AtomicBool::new(false));
        let progress = Arc::clone(&self.progress);
        progress.played_frames.store(0, Ordering::Release);
        progress.total_frames.store(0, Ordering::Release);
        if let Ok(mut slot) = progress.error.lock() {
            *slot = None;
        }
        if let Ok(mut slot) = progress.path.lock() {
            *slot = Some(path.clone());
        }
        progress.playing.store(true, Ordering::Release);
        let thread_stop = Arc::clone(&stop);
        let thread_progress = Arc::clone(&progress);
        let spawn = std::thread::Builder::new()
            .name("studio-audio-playback".to_owned())
            .spawn(move || {
                if let Err(error) = play_file(&path, &thread_progress, &thread_stop) {
                    thread_progress.set_error(format!("{error:#}"));
                }
                thread_progress.playing.store(false, Ordering::Release);
            });
        match spawn {
            Ok(thread) => {
                self.stop = stop;
                self.thread = Some(thread);
            }
            Err(error) => {
                progress.set_error(format!("could not start playback thread: {error}"));
            }
        }
    }

    /// Stop playback and wait for the output stream to close.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        self.progress.playing.store(false, Ordering::Release);
        if let Ok(mut slot) = self.progress.path.lock() {
            *slot = None;
        }
    }

    /// Current playback state.
    #[must_use]
    pub fn state(&self) -> PlaybackSnapshot {
        let total = self.progress.total_frames.load(Ordering::Acquire);
        let played = self.progress.played_frames.load(Ordering::Acquire);
        let rate = self.progress.sample_rate.load(Ordering::Acquire);
        #[expect(
            clippy::cast_precision_loss,
            reason = "frame counters are displayed as seconds"
        )]
        let (position_secs, duration_secs) = if rate == 0 {
            (0.0, 0.0)
        } else {
            (played as f32 / rate as f32, total as f32 / rate as f32)
        };
        PlaybackSnapshot {
            playing_path: self.progress.path.lock().ok().and_then(|slot| slot.clone()),
            position_secs: position_secs.min(duration_secs),
            duration_secs,
            last_error: self
                .progress
                .error
                .lock()
                .ok()
                .and_then(|slot| slot.clone()),
        }
    }

    /// Whether a file is currently playing.
    #[must_use]
    pub fn is_playing(&self) -> bool {
        self.progress.playing.load(Ordering::Acquire)
    }

    /// Stop playback when the player is dropped.
    pub fn shutdown(&mut self) {
        self.stop();
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(windows)]
fn play_file(path: &Path, progress: &Arc<PlaybackProgress>, stop: &Arc<AtomicBool>) -> Result<()> {
    use cpal::traits::DeviceTrait;
    use cpal::traits::HostTrait;
    use cpal::traits::StreamTrait;

    // Hold a shared journal lease through playback. A prune in this or
    // another process must skip this recording until playback stops.
    let _lease = crate::recording_prune::playback_lease(path)?;
    let decoded = decode_wav(path)?;
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| eyre::eyre!("no default audio output device"))?;
    let supported = device
        .default_output_config()
        .wrap_err("could not read the default output format")?;
    let sample_format = supported.sample_format();
    let config = supported.config();
    let output_channels = usize::from(config.channels);
    let samples = Arc::new(adapt_channels_and_rate(
        &decoded.samples,
        decoded.channels,
        output_channels,
        decoded.sample_rate,
        config.sample_rate.0,
    ));
    let frames = samples.len() / output_channels.max(1);
    progress
        .total_frames
        .store(u64::try_from(frames).unwrap_or(u64::MAX), Ordering::Release);
    progress
        .sample_rate
        .store(config.sample_rate.0, Ordering::Release);
    let stream = build_output_stream(
        &device,
        &config,
        sample_format,
        Arc::clone(&samples),
        Arc::clone(progress),
        Arc::clone(stop),
        output_channels,
    )?;
    stream.play().wrap_err("could not start audio playback")?;
    let total = u64::try_from(frames).unwrap_or(u64::MAX);
    while !stop.load(Ordering::Acquire) && progress.played_frames.load(Ordering::Acquire) < total {
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(stream);
    Ok(())
}

#[cfg(not(windows))]
fn play_file(
    _path: &Path,
    _progress: &Arc<PlaybackProgress>,
    _stop: &Arc<AtomicBool>,
) -> Result<()> {
    eyre::bail!("inline playback is currently implemented for Windows only")
}

#[cfg(windows)]
fn build_output_stream(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    sample_format: cpal::SampleFormat,
    samples: Arc<Vec<f32>>,
    progress: Arc<PlaybackProgress>,
    stop: Arc<AtomicBool>,
    channels: usize,
) -> Result<cpal::Stream> {
    macro_rules! build {
        ($sample:ty) => {
            build_typed_stream::<$sample>(device, config, samples, progress, stop, channels)
        };
    }
    match sample_format {
        cpal::SampleFormat::I8 => build!(i8),
        cpal::SampleFormat::I16 => build!(i16),
        cpal::SampleFormat::I32 => build!(i32),
        cpal::SampleFormat::I64 => build!(i64),
        cpal::SampleFormat::U8 => build!(u8),
        cpal::SampleFormat::U16 => build!(u16),
        cpal::SampleFormat::U32 => build!(u32),
        cpal::SampleFormat::U64 => build!(u64),
        cpal::SampleFormat::F32 => build!(f32),
        cpal::SampleFormat::F64 => build!(f64),
        format => {
            eyre::bail!("unsupported output sample format {format}");
        }
    }
}

#[cfg(windows)]
fn build_typed_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    samples: Arc<Vec<f32>>,
    progress: Arc<PlaybackProgress>,
    stop: Arc<AtomicBool>,
    channels: usize,
) -> Result<cpal::Stream>
where
    T: cpal::SizedSample + cpal::FromSample<f32>,
{
    use cpal::traits::DeviceTrait;

    let channels = channels.max(1);
    let error_progress = Arc::clone(&progress);
    device
        .build_output_stream(
            config,
            move |data: &mut [T], _| {
                let frames = data.len() / channels;
                for frame in 0..frames {
                    let index =
                        usize::try_from(progress.played_frames.fetch_add(1, Ordering::AcqRel))
                            .unwrap_or(usize::MAX);
                    for channel in 0..channels {
                        let value = if stop.load(Ordering::Acquire) {
                            0.0
                        } else {
                            samples
                                .get(index.saturating_mul(channels).saturating_add(channel))
                                .copied()
                                .unwrap_or(0.0)
                        };
                        data[frame * channels + channel] =
                            <T as cpal::FromSample<f32>>::from_sample_(value);
                    }
                }
            },
            move |error| error_progress.set_error(format!("audio output error: {error}")),
            None,
        )
        .wrap_err("could not build the audio output stream")
}

struct DecodedWav {
    samples: Vec<f32>,
    channels: usize,
    sample_rate: u32,
}

#[expect(
    clippy::cast_precision_loss,
    reason = "PCM integers map onto normalized f32 samples"
)]
fn decode_wav(path: &Path) -> Result<DecodedWav> {
    let mut reader = hound::WavReader::open(path)
        .wrap_err_with(|| format!("could not open {}", path.display()))?;
    let spec = reader.spec();
    let samples = match (spec.sample_format, spec.bits_per_sample) {
        (hound::SampleFormat::Float, 32) => reader
            .samples::<f32>()
            .collect::<Result<Vec<_>, _>>()
            .wrap_err("could not decode float WAV samples")?,
        (hound::SampleFormat::Int, 8) => reader
            .samples::<i8>()
            .map(|sample| sample.map(|value| (f32::from(value.cast_unsigned()) - 128.0) / 128.0))
            .collect::<Result<Vec<_>, _>>()
            .wrap_err("could not decode 8-bit WAV samples")?,
        (hound::SampleFormat::Int, 16) => reader
            .samples::<i16>()
            .map(|sample| sample.map(|value| f32::from(value) / 32_768.0))
            .collect::<Result<Vec<_>, _>>()
            .wrap_err("could not decode 16-bit WAV samples")?,
        (hound::SampleFormat::Int, 24) => reader
            .samples::<i32>()
            .map(|sample| sample.map(|value| value as f32 / 8_388_608.0))
            .collect::<Result<Vec<_>, _>>()
            .wrap_err("could not decode 24-bit WAV samples")?,
        (hound::SampleFormat::Int, 32) => reader
            .samples::<i32>()
            .map(|sample| sample.map(|value| value as f32 / 2_147_483_648.0))
            .collect::<Result<Vec<_>, _>>()
            .wrap_err("could not decode 32-bit WAV samples")?,
        (format, bits) => {
            eyre::bail!("unsupported WAV format {format:?} with {bits} bits");
        }
    };
    eyre::ensure!(
        spec.channels > 0 && spec.sample_rate > 0,
        "invalid WAV channel or sample-rate metadata"
    );
    Ok(DecodedWav {
        samples,
        channels: usize::from(spec.channels),
        sample_rate: spec.sample_rate,
    })
}

#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "resampling converts bounded frame indices between audio rates"
)]
fn adapt_channels_and_rate(
    input: &[f32],
    input_channels: usize,
    output_channels: usize,
    input_rate: u32,
    output_rate: u32,
) -> Vec<f32> {
    if input.is_empty() || input_channels == 0 || output_channels == 0 || output_rate == 0 {
        return Vec::new();
    }
    let input_frames = input.len() / input_channels;
    if input_frames == 0 {
        return Vec::new();
    }
    let output_frames = (input_frames as u64 * u64::from(output_rate)
        / u64::from(input_rate.max(1)))
    .max(1) as usize;
    let mut output = Vec::with_capacity(output_frames * output_channels);
    for frame in 0..output_frames {
        let source = frame as f64 * f64::from(input_rate) / f64::from(output_rate);
        let lower = source.floor() as usize;
        let upper = (lower + 1).min(input_frames - 1);
        let fraction = (source - lower as f64) as f32;
        for channel in 0..output_channels {
            let a = source_channel(input, lower, input_channels, output_channels, channel);
            let b = source_channel(input, upper, input_channels, output_channels, channel);
            output.push(a + (b - a) * fraction);
        }
    }
    output
}

fn source_channel(
    input: &[f32],
    frame: usize,
    input_channels: usize,
    output_channels: usize,
    channel: usize,
) -> f32 {
    let base = frame * input_channels;
    if output_channels == 1 {
        let sum: f32 = (0..input_channels).map(|index| input[base + index]).sum();
        #[expect(clippy::cast_precision_loss, reason = "channel counts are tiny")]
        let count = input_channels as f32;
        sum / count
    } else if input_channels == 1 {
        input[base]
    } else {
        input[base + channel.min(input_channels - 1)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_adaptation_mixes_and_duplicates() {
        let stereo = [0.5, -0.5, 1.0, 0.0];
        let mono = adapt_channels_and_rate(&stereo, 2, 1, 48_000, 48_000);
        assert_eq!(mono, [0.0, 0.5]);
        let widened = adapt_channels_and_rate(&[0.25, -0.25], 1, 2, 48_000, 48_000);
        assert_eq!(widened, [0.25, 0.25, -0.25, -0.25]);
    }

    #[test]
    fn resampling_changes_frame_count() {
        let input = vec![0.1; 480];
        let output = adapt_channels_and_rate(&input, 1, 1, 48_000, 24_000);
        assert_eq!(output.len(), 240);
        let upsampled = adapt_channels_and_rate(&input, 1, 1, 24_000, 48_000);
        assert_eq!(upsampled.len(), 960);
    }
}
