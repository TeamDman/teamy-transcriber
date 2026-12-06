use super::CaptureProducer;
use super::POLL_INTERVAL;
use super::sample_duration;
use crate::capture::LiveAudioSource;
use chrono::TimeDelta;
use chrono::Utc;
use cpal::traits::DeviceTrait;
use cpal::traits::HostTrait;
use cpal::traits::StreamTrait;
use eyre::Context;
use eyre::Result;
use eyre::ensure;
use std::sync::mpsc;
use std::time::Duration;

pub(super) fn capture(endpoint_id: Option<&str>, producer: &CaptureProducer<'_>) -> Result<()> {
    let device = select_device(endpoint_id)?;
    let supported = device.default_input_config()?;
    let config = supported.config();
    ensure!(
        config.channels > 0 && config.sample_rate.0 > 0,
        "invalid microphone format"
    );
    let channels = usize::from(config.channels);
    let rate = config.sample_rate.0;
    report_connection(&device, &supported, &config, endpoint_id, producer);
    let (fail, errors) = mpsc::sync_channel(1);
    macro_rules! stream {
        ($sample:ty) => {{
            let queue = producer.packet_sender.clone();
            let mut clock_origin = None;
            device.build_input_stream(
                &config,
                move |data: &[$sample], info| {
                    let timestamps = info.timestamp();
                    let (qpc_at_origin, utc_at_origin) =
                        *clock_origin.get_or_insert_with(|| (timestamps.callback, Utc::now()));
                    let offset = timestamps
                        .capture
                        .duration_since(&qpc_at_origin)
                        .and_then(|elapsed| TimeDelta::from_std(elapsed).ok())
                        .or_else(|| {
                            qpc_at_origin
                                .duration_since(&timestamps.capture)
                                .and_then(|elapsed| TimeDelta::from_std(elapsed).ok())
                                .map(|elapsed| -elapsed)
                        });
                    let frames = u32::try_from(data.len() / channels).unwrap_or(u32::MAX);
                    // This backend reports the OS capture clock, but doesn't expose
                    // WASAPI's timestamp-error flag. Reject clearly invalid latencies.
                    let captured_at = if timestamps
                        .callback
                        .duration_since(&timestamps.capture)
                        .is_some_and(|age| age < Duration::from_secs(3))
                    {
                        offset.and_then(|offset| utc_at_origin.checked_add_signed(offset))
                    } else {
                        None
                    }
                    .unwrap_or_else(|| Utc::now() - sample_duration(frames, rate));
                    let mono = data
                        .chunks_exact(channels)
                        .map(|frame| {
                            frame
                                .iter()
                                .copied()
                                .map(<f32 as cpal::FromSample<$sample>>::from_sample_)
                                .sum::<f32>()
                                / f32::from(config.channels)
                        })
                        .collect();
                    queue.send(mono, rate, captured_at);
                },
                move |error| {
                    let _ = fail.try_send(error);
                },
                None,
            )?
        }};
    }
    let stream = match supported.sample_format() {
        cpal::SampleFormat::I8 => stream!(i8),
        cpal::SampleFormat::I16 => stream!(i16),
        cpal::SampleFormat::I32 => stream!(i32),
        cpal::SampleFormat::I64 => stream!(i64),
        cpal::SampleFormat::U8 => stream!(u8),
        cpal::SampleFormat::U16 => stream!(u16),
        cpal::SampleFormat::U32 => stream!(u32),
        cpal::SampleFormat::U64 => stream!(u64),
        cpal::SampleFormat::F32 => stream!(f32),
        cpal::SampleFormat::F64 => stream!(f64),
        format => {
            eyre::bail!("unsupported microphone sample format: {format}");
        }
    };
    stream.play().wrap_err("starting microphone capture")?;
    let mut running = producer.start(LiveAudioSource::Microphone, rate)?;
    while running() {
        match errors.recv_timeout(POLL_INTERVAL) {
            Ok(error) => return Err(error).wrap_err("microphone stream failed"),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                eyre::bail!("microphone stream disconnected");
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
    drop(stream);
    if let Ok(error) = errors.try_recv() {
        return Err(error).wrap_err("microphone stream failed");
    }
    Ok(())
}

fn report_connection(
    device: &cpal::Device,
    supported: &cpal::SupportedStreamConfig,
    config: &cpal::StreamConfig,
    endpoint_id: Option<&str>,
    producer: &CaptureProducer<'_>,
) {
    let rate = config.sample_rate.0;
    let device_name = device
        .name()
        .unwrap_or_else(|_| "Unknown microphone".to_string());
    producer.device_connected(
        LiveAudioSource::Microphone,
        &device_name,
        endpoint_id,
        rate,
        config.channels,
        format!(
            "{:?} {rate} Hz {} ch",
            supported.sample_format(),
            config.channels
        ),
    );
    tracing::info!(
        device_name = %device_name,
        endpoint_id = ?endpoint_id,
        sample_rate_hz = rate,
        channels = config.channels,
        sample_format = ?supported.sample_format(),
        "Connected to microphone input"
    );
}

fn select_device(endpoint_id: Option<&str>) -> Result<cpal::Device> {
    let host = cpal::default_host();
    if let Some(id) = endpoint_id {
        let name = crate::capture::list_audio_input_devices()?
            .into_iter()
            .find(|device| device.id == id)
            .ok_or_else(|| eyre::eyre!("selected microphone is unavailable"))?
            .name;
        let mut matches = host
            .input_devices()?
            .filter(|device| device.name().ok().as_ref() == Some(&name));
        let device = matches
            .next()
            .ok_or_else(|| eyre::eyre!("selected microphone is unavailable to CPAL"))?;
        ensure!(
            matches.next().is_none(),
            "multiple microphones share this friendly name"
        );
        Ok(device)
    } else {
        host.default_input_device()
            .ok_or_else(|| eyre::eyre!("no default microphone is available"))
    }
}
