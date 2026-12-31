use super::CaptureProducer;
use super::POLL_INTERVAL;
use super::playback_clock::PlaybackClock;
use super::sample_duration;
use crate::capture::LiveAudioSource;
use crate::capture::windows_capture::AudioCaptureFormat;
use crate::capture::windows_capture::ComApartment;
use crate::capture::windows_capture::MixFormat;
use crate::capture::windows_capture::audio_capture_format;
use crate::capture::windows_capture::capture_frames_as_mono;
use chrono::DateTime;
use chrono::TimeDelta;
use chrono::Utc;
use eyre::Context;
use eyre::Result;
use eyre::ensure;
use windows::Win32::Media::Audio::AUDCLNT_BUFFERFLAGS_SILENT;
use windows::Win32::Media::Audio::AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR;
use windows::Win32::Media::Audio::AUDCLNT_SHAREMODE_SHARED;
use windows::Win32::Media::Audio::AUDCLNT_STREAMFLAGS_LOOPBACK;
use windows::Win32::Media::Audio::DEVICE_STATE_ACTIVE;
use windows::Win32::Media::Audio::IAudioCaptureClient;
use windows::Win32::Media::Audio::IAudioClient;
use windows::Win32::Media::Audio::IMMDevice;
use windows::Win32::Media::Audio::IMMDeviceEnumerator;
use windows::Win32::Media::Audio::IMMEndpoint;
use windows::Win32::Media::Audio::MMDeviceEnumerator;
use windows::Win32::System::Com::CLSCTX_ALL;
use windows::Win32::System::Com::CLSCTX_INPROC_SERVER;
use windows::Win32::System::Com::CoCreateInstance;
use windows::core::Interface;
use windows::core::PCWSTR;

// Hold back synthetic silence briefly so real packets already in the engine can arrive first.
const SILENCE_HOLDBACK: TimeDelta = TimeDelta::milliseconds(200);

struct PlaybackPacket {
    samples: Vec<f32>,
    captured_at: Option<DateTime<Utc>>,
}

pub(super) fn capture(endpoint_id: Option<&str>, producer: &CaptureProducer<'_>) -> Result<()> {
    let _com = ComApartment::initialize()?;
    let device = select_device(endpoint_id)?;
    // Safety: the active render endpoint supplies a COM client on this apartment.
    let audio_client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
        .wrap_err("failed to activate the playback audio client")?;
    // Safety: the initialized COM client returns an owned format buffer.
    let mix_format = MixFormat(unsafe { audio_client.GetMixFormat() }?);
    ensure!(
        !mix_format.0.is_null(),
        "playback returned a null mix format"
    );
    // Safety: the mix format is backed by a non-null buffer from GetMixFormat.
    let format =
        unsafe { audio_capture_format(mix_format.0) }.wrap_err("invalid playback mix format")?;
    let device_name = crate::capture::device_friendly_name(&device)
        .unwrap_or_else(|| "Unknown playback device".to_string());
    producer.device_connected(
        LiveAudioSource::Playback,
        &device_name,
        endpoint_id,
        format.sample_rate_hz,
        format.channels,
        format.label(),
    );
    tracing::info!(
        device_name = %device_name,
        endpoint_id = ?endpoint_id,
        sample_rate_hz = format.sample_rate_hz,
        channels = format.channels,
        bits_per_sample = format.bits_per_sample,
        "Connected to playback loopback"
    );
    // Safety: the format buffer remains live throughout stream initialization. The client
    // uses the endpoint mix in shared mode, as required for WASAPI loopback.
    unsafe {
        audio_client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK,
            1_000_000,
            0,
            mix_format.0,
            None,
        )
    }
    .wrap_err("failed to initialize playback loopback")?;
    // Safety: the initialized loopback client exposes IAudioCaptureClient.
    let capture_client: IAudioCaptureClient = unsafe { audio_client.GetService() }?;
    let clock = PlaybackClock::new()?;
    // Safety: the loopback client has been initialized for capture and is not running yet.
    unsafe { audio_client.Start() }.wrap_err("failed to start playback loopback")?;
    let result = read_packets(&capture_client, format, &clock, producer);
    // Safety: the client was started on this same apartment.
    let stopped = unsafe { audio_client.Stop() }.wrap_err("failed to stop playback loopback");
    result.and(stopped)
}

fn read_packets(
    capture_client: &IAudioCaptureClient,
    format: AudioCaptureFormat,
    clock: &PlaybackClock,
    producer: &CaptureProducer<'_>,
) -> Result<()> {
    let rate = format.sample_rate_hz;
    let mut running = producer.start(LiveAudioSource::Playback, rate)?;
    let mut expected_at = clock.now();
    while running() {
        if let Some(PlaybackPacket {
            samples,
            captured_at: packet_time,
        }) = read_packet(capture_client, format, clock)?
        {
            if let Some(packet_time) = packet_time {
                send_missing_silence(producer, rate, &mut expected_at, packet_time);
            }
            let frames = u32::try_from(samples.len())?;
            let duration = sample_duration(frames, rate);
            let captured_at =
                packet_time.unwrap_or_else(|| expected_at.max(clock.now() - duration));
            expected_at = captured_at + duration;
            producer.packet_sender.send(samples, rate, captured_at);
        } else {
            send_missing_silence(
                producer,
                rate,
                &mut expected_at,
                clock.now() - SILENCE_HOLDBACK,
            );
            std::thread::sleep(POLL_INTERVAL);
        }
    }
    Ok(())
}

fn read_packet(
    capture_client: &IAudioCaptureClient,
    format: AudioCaptureFormat,
    clock: &PlaybackClock,
) -> Result<Option<PlaybackPacket>> {
    // Safety: the client is initialized and each preceding packet has been released.
    if unsafe { capture_client.GetNextPacketSize() }? == 0 {
        return Ok(None);
    }
    let mut data = std::ptr::null_mut();
    let mut frames = 0;
    let mut flags = 0;
    let mut position = 0;
    // Safety: the output pointers refer to live local variables.
    unsafe {
        capture_client.GetBuffer(
            &raw mut data,
            &raw mut frames,
            &raw mut flags,
            None,
            Some(&raw mut position),
        )
    }?;
    if frames == 0 {
        // Safety: release the zero-frame acquisition so WASAPI never stalls with AUDCLNT_E_OUT_OF_ORDER.
        let _ = unsafe { capture_client.ReleaseBuffer(0) };
        return Ok(None);
    }
    let samples = if flags & AUDCLNT_BUFFERFLAGS_SILENT.0.cast_unsigned() != 0 {
        usize::try_from(frames)
            .map(|frames| vec![0.0; frames])
            .map_err(Into::into)
    } else if data.is_null() {
        Err(eyre::eyre!(
            "playback returned an empty buffer for a packet containing audio"
        ))
    } else {
        // Safety: WASAPI holds this buffer with `frames` frames in the negotiated format
        // until ReleaseBuffer.
        Ok(unsafe { capture_frames_as_mono(data, frames, format) })
    };
    // Safety: a packet of exactly `frames` frames was acquired and has been read.
    unsafe { capture_client.ReleaseBuffer(frames) }?;
    let captured_at =
        if position != 0 && flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0.cast_unsigned() == 0 {
            clock.packet_time(position)
        } else {
            None
        };
    Ok(Some(PlaybackPacket {
        samples: samples?,
        captured_at,
    }))
}

fn send_missing_silence(
    producer: &CaptureProducer<'_>,
    rate: u32,
    expected_at: &mut DateTime<Utc>,
    until: DateTime<Utc>,
) {
    const MIN_SILENCE: TimeDelta = TimeDelta::milliseconds(30);
    const MAX_SILENCE: TimeDelta = TimeDelta::milliseconds(500);
    let gap = until - *expected_at;
    if gap < MIN_SILENCE {
        return;
    }
    // Limit allocation and avoid filling a long elapsed interval after the system sleeps.
    let from = (*expected_at).max(until - MAX_SILENCE);
    let frames = u32::try_from(
        i64::from(rate) * (until - from).num_microseconds().unwrap_or_default() / 1_000_000,
    )
    .unwrap_or_default();
    *expected_at = from + sample_duration(frames, rate);
    if let Ok(frames) = usize::try_from(frames)
        && frames > 0
    {
        producer.packet_sender.send(vec![0.0; frames], rate, from);
    }
}

fn select_device(endpoint_id: Option<&str>) -> Result<IMMDevice> {
    // Safety: the caller initialized COM on this thread before selecting the device.
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER) }
            .wrap_err("failed to create Core Audio enumerator")?;
    let source = LiveAudioSource::Playback;
    let Some(endpoint_id) = endpoint_id else {
        // Safety: this enumerator uses COM on the current thread.
        return unsafe { enumerator.GetDefaultAudioEndpoint(source.data_flow(), source.role()) }
            .wrap_err("no default playback endpoint is available");
    };
    ensure!(
        !endpoint_id.contains('\0'),
        "playback endpoint ID contains a NUL character"
    );
    let wide: Vec<u16> = endpoint_id.encode_utf16().chain([0]).collect();
    // Safety: wide is a live, NUL-terminated endpoint ID.
    let device = unsafe { enumerator.GetDevice(PCWSTR::from_raw(wide.as_ptr())) }
        .wrap_err("selected playback endpoint is unavailable")?;
    let endpoint: IMMEndpoint = device.cast()?;
    // Safety: both interfaces were acquired on this apartment and own a device reference.
    let flow = unsafe { endpoint.GetDataFlow() }?;
    // Safety: the device reference is still live on this apartment.
    let state = unsafe { device.GetState() }?;
    ensure!(
        flow == source.data_flow() && state == DEVICE_STATE_ACTIVE,
        "selected endpoint is not an active playback device"
    );
    Ok(device)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::live::PacketSender;
    use std::sync::Arc;
    use std::sync::OnceLock;
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;
    use teamy_cancellation::CancellationScope;

    #[test]
    fn fills_idle_playback_in_order_and_limits_long_gaps() {
        let (sender, packets) = mpsc::sync_channel(PacketSender::MAX_PACKETS);
        let (_stop, stop_requested) = mpsc::channel();
        let cancellation = CancellationScope::unbound();
        let producer = CaptureProducer {
            packet_sender: PacketSender {
                sender,
                pressure: Arc::default(),
                queued_samples: Arc::new(AtomicUsize::new(0)),
                queued_packets: Arc::default(),
            },
            stop_requested,
            cancellation: &cancellation,
            duration: None,
            telemetry: None,
            device_name: Arc::new(OnceLock::new()),
        };
        let first = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        let mut expected_at = first;

        send_missing_silence(
            &producer,
            8_000,
            &mut expected_at,
            first + TimeDelta::milliseconds(25),
        );
        assert!(packets.try_recv().is_err());
        let end = first + TimeDelta::milliseconds(50);
        send_missing_silence(&producer, 8_000, &mut expected_at, end);
        let packet = packets.try_recv().unwrap();
        assert_eq!(packet.captured_at, first);
        assert_eq!(packet.samples, vec![0.; 400]);
        assert_eq!(expected_at, end);

        let resumed = first + TimeDelta::minutes(10);
        send_missing_silence(&producer, 8_000, &mut expected_at, resumed);
        let packet = packets.try_recv().unwrap();
        assert_eq!(packet.captured_at, resumed - TimeDelta::milliseconds(500));
        assert_eq!(packet.samples, vec![0.; 4_000]);
        assert_eq!(expected_at, resumed);
    }
}
