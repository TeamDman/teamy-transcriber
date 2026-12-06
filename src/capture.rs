use facet::Facet;
use std::path::Path;
use std::time::Duration;
use teamy_cancellation::CancellationToken;
#[cfg(windows)]
use windows::Win32::Foundation::PROPERTYKEY;
#[cfg(windows)]
use windows::Win32::Media::Audio::IMMDevice;
#[cfg(windows)]
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;

mod audio_output_device;
pub(crate) mod live;
mod live_audio_source;

pub use audio_output_device::AudioOutputDevice;
pub use live_audio_source::LiveAudioSource;

#[derive(Clone, Debug, Eq, Facet, PartialEq)]
pub struct AudioInputDevice {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    pub state: String,
    pub sample_rate_hz: Option<u32>,
}

#[derive(Clone, Debug, Eq, Facet, PartialEq)]
pub struct AudioCaptureReport {
    pub output_path: String,
    pub sample_rate_hz: u32,
    pub frame_count: u64,
    pub duration_us: u64,
}

#[cfg(windows)]
#[expect(
    clippy::undocumented_unsafe_blocks,
    reason = "Windows Core Audio enumeration requires small, documented FFI calls"
)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "Core Audio endpoint metadata is exposed through several related FFI reads"
)]
fn list_audio_devices(source: LiveAudioSource) -> eyre::Result<Vec<AudioInputDevice>> {
    use self::windows_capture::ComApartment;
    use std::ffi::c_void;
    use windows::Win32::Devices::Properties;
    use windows::Win32::Media::Audio::DEVICE_STATE_ACTIVE;
    use windows::Win32::Media::Audio::IAudioClient;
    use windows::Win32::Media::Audio::IMMDeviceCollection;
    use windows::Win32::Media::Audio::IMMDeviceEnumerator;
    use windows::Win32::Media::Audio::MMDeviceEnumerator;
    use windows::Win32::System::Com::CLSCTX_ALL;
    use windows::Win32::System::Com::CLSCTX_INPROC_SERVER;
    use windows::Win32::System::Com::CoCreateInstance;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::System::Com::STGM_READ;

    let _com = ComApartment::initialize()?;
    let enumerator: IMMDeviceEnumerator = unsafe {
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER)
            .map_err(|error| eyre::eyre!("failed to create Core Audio enumerator: {error}"))?
    };
    let default_id =
        unsafe { enumerator.GetDefaultAudioEndpoint(source.data_flow(), source.role()) }
            .ok()
            .and_then(|device| endpoint_id(&device).ok());
    let collection: IMMDeviceCollection = unsafe {
        enumerator
            .EnumAudioEndpoints(source.data_flow(), DEVICE_STATE_ACTIVE)
            .map_err(|error| {
                eyre::eyre!(
                    "failed to enumerate active {} endpoints: {error}",
                    source.name()
                )
            })?
    };
    let count = unsafe { collection.GetCount()? };
    let mut devices = Vec::with_capacity(usize::try_from(count).unwrap_or_default());
    for index in 0..count {
        let device = unsafe { collection.Item(index)? };
        let id = endpoint_id(&device)?;
        let properties = unsafe { device.OpenPropertyStore(STGM_READ).ok() };
        let name = properties
            .as_ref()
            .and_then(|store| {
                let key = std::ptr::from_ref(&Properties::DEVPKEY_Device_FriendlyName)
                    .cast::<PROPERTYKEY>();
                property_store_string_value(store, key).ok()
            })
            .unwrap_or_else(|| format!("Unknown {}", source.name()));
        let sample_rate_hz = unsafe {
            device
                .Activate::<IAudioClient>(CLSCTX_ALL, None)
                .ok()
                .and_then(|client| client.GetMixFormat().ok())
                .and_then(|format| {
                    if format.is_null() {
                        return None;
                    }
                    let sample_rate = std::ptr::addr_of!((*format).nSamplesPerSec).read_unaligned();
                    CoTaskMemFree(Some(format.cast::<c_void>()));
                    Some(sample_rate)
                })
        };
        devices.push(AudioInputDevice {
            is_default: default_id.as_deref() == Some(id.as_str()),
            id,
            name,
            state: "active".to_string(),
            sample_rate_hz,
        });
    }
    Ok(devices)
}

/// Read the friendly endpoint name from a Core Audio device property store.
#[cfg(windows)]
#[expect(
    clippy::undocumented_unsafe_blocks,
    reason = "opening the endpoint property store is a single COM read"
)]
pub(crate) fn device_friendly_name(device: &IMMDevice) -> Option<String> {
    use windows::Win32::Devices::Properties;
    use windows::Win32::System::Com::STGM_READ;

    let properties = unsafe { device.OpenPropertyStore(STGM_READ).ok() }?;
    let key = std::ptr::from_ref(&Properties::DEVPKEY_Device_FriendlyName).cast::<PROPERTYKEY>();
    property_store_string_value(&properties, key).ok()
}

#[cfg(windows)]
#[expect(
    clippy::undocumented_unsafe_blocks,
    clippy::multiple_unsafe_ops_per_block,
    reason = "PROPVARIANT string extraction requires a bounded union read and cleanup"
)]
fn property_store_string_value(
    properties: &IPropertyStore,
    key: *const PROPERTYKEY,
) -> eyre::Result<String> {
    use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
    use windows::Win32::System::Variant::VT_LPWSTR;

    let mut value = unsafe { properties.GetValue(key)? };
    let variant_type = unsafe { value.Anonymous.Anonymous.vt };
    if variant_type != VT_LPWSTR {
        unsafe { PropVariantClear(&raw mut value)? };
        eyre::bail!("Core Audio property is not a UTF-16 string");
    }
    let pwstr = unsafe { value.Anonymous.Anonymous.Anonymous.pwszVal };
    let name = if pwstr.is_null() {
        Ok(String::new())
    } else {
        unsafe { pwstr.to_string() }
    };
    unsafe { PropVariantClear(&raw mut value)? };
    Ok(name?)
}

#[cfg(windows)]
fn endpoint_id(device: &IMMDevice) -> eyre::Result<String> {
    use windows::Win32::System::Com::CoTaskMemFree;

    // Safety: the caller holds this Core Audio device reference on an initialized thread.
    let id = unsafe { device.GetId()? };
    if id.is_null() {
        eyre::bail!("Core Audio returned a null endpoint ID");
    }
    // Safety: GetId returns a NUL-terminated allocation owned by the caller.
    let value = unsafe { id.to_string() };
    // Safety: the string has been copied and its COM task allocation has not been freed.
    unsafe { CoTaskMemFree(Some(id.0.cast())) };
    Ok(value?)
}

/// Enumerate active microphone endpoints without starting capture.
///
/// # Errors
///
/// Returns an error when the operating-system device inventory cannot be read.
pub fn list_audio_input_devices() -> eyre::Result<Vec<AudioInputDevice>> {
    #[cfg(not(windows))]
    eyre::bail!("microphone enumeration is currently implemented for Windows only");
    #[cfg(windows)]
    list_audio_devices(LiveAudioSource::Microphone)
}

/// Enumerate active playback endpoints without starting capture.
///
/// # Errors
///
/// Returns an error when the operating-system device inventory cannot be read.
pub fn list_audio_output_devices() -> eyre::Result<Vec<AudioOutputDevice>> {
    #[cfg(not(windows))]
    eyre::bail!("playback enumeration is currently implemented for Windows only");
    #[cfg(windows)]
    list_audio_devices(LiveAudioSource::Playback)
        .map(|devices| devices.into_iter().map(AudioOutputDevice::from).collect())
}

/// Capture one explicitly bounded microphone interval to a native-rate mono-f32 WAV.
///
/// # Errors
///
/// Returns an error when the selected endpoint cannot be opened or the output cannot be written.
#[cfg(windows)]
pub fn record_audio_input(
    endpoint_id: Option<&str>,
    output_path: &Path,
    duration: Duration,
) -> eyre::Result<AudioCaptureReport> {
    windows_capture::record_audio_input(endpoint_id, output_path, duration)
}

/// Capture microphone input until the caller requests cancellation.
///
/// # Errors
///
/// Returns an error when the selected endpoint cannot be opened, no frames are
/// captured, or the output cannot be written.
#[cfg(windows)]
pub fn record_audio_input_until_stopped(
    endpoint_id: Option<&str>,
    output_path: &Path,
    stop_requested: &CancellationToken,
) -> eyre::Result<AudioCaptureReport> {
    windows_capture::record_audio_input_until_stopped(endpoint_id, output_path, stop_requested)
}

/// Capture is not implemented outside Windows yet.
///
/// # Errors
///
/// Always returns an unsupported-platform diagnostic outside Windows.
#[cfg(not(windows))]
pub fn record_audio_input(
    _endpoint_id: Option<&str>,
    _output_path: &Path,
    _duration: Duration,
) -> eyre::Result<AudioCaptureReport> {
    eyre::bail!("microphone capture is currently implemented for Windows only")
}

/// Microphone cancellation is not implemented outside Windows yet.
///
/// # Errors
///
/// Always returns an unsupported-platform diagnostic outside Windows.
#[cfg(not(windows))]
pub fn record_audio_input_until_stopped(
    _endpoint_id: Option<&str>,
    _output_path: &Path,
    _stop_requested: &CancellationToken,
) -> eyre::Result<AudioCaptureReport> {
    eyre::bail!("microphone capture is currently implemented for Windows only")
}

#[cfg(windows)]
mod windows_capture {
    use super::AudioCaptureReport;
    use eyre::Context;
    use std::ffi::c_void;
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::thread;
    use std::time::Duration;
    use std::time::Instant;
    use teamy_cancellation::CancellationToken;
    use windows::Win32::Foundation::E_INVALIDARG;
    use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
    use windows::Win32::Media::Audio::AUDCLNT_SHAREMODE_EXCLUSIVE;
    use windows::Win32::Media::Audio::AUDCLNT_SHAREMODE_SHARED;
    use windows::Win32::Media::Audio::ERole;
    use windows::Win32::Media::Audio::IAudioCaptureClient;
    use windows::Win32::Media::Audio::IAudioClient;
    use windows::Win32::Media::Audio::IMMDevice;
    use windows::Win32::Media::Audio::IMMDeviceEnumerator;
    use windows::Win32::Media::Audio::MMDeviceEnumerator;
    use windows::Win32::Media::Audio::WAVEFORMATEX;
    use windows::Win32::Media::Audio::WAVEFORMATEXTENSIBLE;
    use windows::Win32::Media::Audio::eCapture;
    use windows::Win32::System::Com::CLSCTX_ALL;
    use windows::Win32::System::Com::CLSCTX_INPROC_SERVER;
    use windows::Win32::System::Com::COINIT_APARTMENTTHREADED;
    use windows::Win32::System::Com::CoCreateInstance;
    use windows::Win32::System::Com::CoInitializeEx;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::System::Com::CoUninitialize;
    use windows::core::GUID;
    use windows::core::HRESULT;
    use windows::core::PCWSTR;

    const AUDCLNT_BUFFERFLAGS_SILENT: u32 = 0x0000_0002;
    const WAVE_FORMAT_PCM: u16 = 0x0001;
    const WAVE_FORMAT_IEEE_FLOAT: u16 = 0x0003;
    const WAVE_FORMAT_EXTENSIBLE: u16 = 0xfffe;
    const KSDATAFORMAT_SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
    const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID =
        GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
    // A zero shared-mode buffer duration asks the audio engine to choose the
    // smallest valid shared period for the endpoint. This is more portable
    // than imposing a one-second buffer on devices with a constrained period.
    const WASAPI_SHARED_BUFFER_100NS: i64 = 0;

    pub(super) struct ComApartment {
        uninitialize_on_drop: bool,
    }

    impl ComApartment {
        #[expect(
            clippy::undocumented_unsafe_blocks,
            reason = "COM apartment initialization is a process API with no borrowed pointers"
        )]
        pub(super) fn initialize() -> eyre::Result<Self> {
            // Windows Core Audio documents the first IAudioClient activation as
            // requiring an STA thread on older systems; keeping capture on an
            // apartment-threaded worker is also safer for device-specific drivers.
            let result = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            if result.is_ok() {
                return Ok(Self {
                    uninitialize_on_drop: true,
                });
            }
            if result == RPC_E_CHANGED_MODE {
                return Ok(Self {
                    uninitialize_on_drop: false,
                });
            }
            eyre::bail!("failed to initialize COM for Windows audio: {result:?}");
        }
    }

    impl Drop for ComApartment {
        fn drop(&mut self) {
            if self.uninitialize_on_drop {
                // Safety: this thread initialized COM successfully in `initialize`.
                unsafe { CoUninitialize() };
            }
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum AudioSampleFormat {
        Float32,
        Pcm16,
        Pcm24,
        Pcm32,
    }

    #[derive(Clone, Copy, Debug)]
    pub(super) struct AudioCaptureFormat {
        pub(super) sample_rate_hz: u32,
        pub(super) channels: u16,
        pub(super) bits_per_sample: u16,
        block_align: u16,
        sample_format: AudioSampleFormat,
    }

    impl AudioCaptureFormat {
        pub(super) fn label(&self) -> String {
            format!(
                "{} Hz {} ch {} bit {:?}",
                self.sample_rate_hz, self.channels, self.bits_per_sample, self.sample_format
            )
        }
    }

    pub(super) struct MixFormat(pub(super) *mut WAVEFORMATEX);

    impl Drop for MixFormat {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // Safety: `GetMixFormat` allocates this buffer with COM task memory.
                unsafe { CoTaskMemFree(Some(self.0.cast::<c_void>())) };
            }
        }
    }

    pub fn record_audio_input(
        endpoint_id: Option<&str>,
        output_path: &Path,
        duration: Duration,
    ) -> eyre::Result<AudioCaptureReport> {
        if duration.is_zero() {
            eyre::bail!("capture duration must be greater than zero");
        }
        let stop_requested = CancellationToken::new();
        capture_with_recovery(
            endpoint_id,
            output_path,
            Some(Instant::now() + duration),
            &stop_requested,
        )
    }

    pub fn record_audio_input_until_stopped(
        endpoint_id: Option<&str>,
        output_path: &Path,
        stop_requested: &CancellationToken,
    ) -> eyre::Result<AudioCaptureReport> {
        capture_with_recovery(endpoint_id, output_path, None, stop_requested)
    }

    fn capture_with_recovery(
        endpoint_id: Option<&str>,
        output_path: &Path,
        stop_at: Option<Instant>,
        stop_requested: &CancellationToken,
    ) -> eyre::Result<AudioCaptureReport> {
        match record_audio_input_inner(endpoint_id, output_path, stop_at, stop_requested) {
            Ok(report) => Ok(report),
            Err(direct_error) => {
                let direct_message = format!("{direct_error:#}");
                record_audio_input_cpal(endpoint_id, output_path, stop_at, stop_requested)
                    .map_err(|cpal_error| {
                        eyre::eyre!(
                            "direct WASAPI capture failed: {direct_message}; CPAL recovery also failed: {cpal_error:#}"
                        )
                    })
            }
        }
    }

    #[expect(
        clippy::undocumented_unsafe_blocks,
        reason = "WASAPI capture setup reads the endpoint mix format and initializes a shared client"
    )]
    fn record_audio_input_inner(
        endpoint_id: Option<&str>,
        output_path: &Path,
        stop_at: Option<Instant>,
        stop_requested: &CancellationToken,
    ) -> eyre::Result<AudioCaptureReport> {
        let _com = ComApartment::initialize()?;
        let enumerator: IMMDeviceEnumerator = unsafe {
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER)
                .wrap_err("failed to create Core Audio enumerator")?
        };
        let device = if let Some(endpoint_id) = endpoint_id {
            let wide: Vec<u16> = endpoint_id.encode_utf16().chain(Some(0)).collect();
            let endpoint = PCWSTR::from_raw(wide.as_ptr());
            unsafe { enumerator.GetDevice(endpoint)? }
        } else {
            unsafe {
                enumerator
                    .GetDefaultAudioEndpoint(eCapture, ERole(1))
                    .wrap_err("failed to resolve the default microphone")?
            }
        };
        let audio_client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
            .wrap_err("failed to activate the microphone audio client")?;
        let mix_format = MixFormat(
            unsafe { audio_client.GetMixFormat() }
                .wrap_err("failed to read the microphone mix format")?,
        );
        if mix_format.0.is_null() {
            eyre::bail!("microphone returned a null mix format");
        }
        let capture_format = unsafe { audio_capture_format(mix_format.0) }
            .wrap_err("invalid microphone mix format")?;
        let initialize_format = mix_format.0;
        let wave_format = unsafe { mix_format.0.read_unaligned() };
        let format_tag = wave_format.wFormatTag;
        let bits_per_sample = wave_format.wBitsPerSample;
        let cb_size = wave_format.cbSize;
        let avg_bytes_per_sec = wave_format.nAvgBytesPerSec;
        let mut closest_format = std::ptr::null_mut();
        let format_support = unsafe {
            audio_client.IsFormatSupported(
                AUDCLNT_SHAREMODE_SHARED,
                initialize_format,
                Some(&raw mut closest_format),
            )
        };
        if !closest_format.is_null() {
            unsafe { CoTaskMemFree(Some(closest_format.cast::<c_void>())) };
        }
        if format_support.is_err() {
            eyre::bail!(
                "microphone mix format is not supported by the shared audio engine ({capture_format:?}, format_tag=0x{:04x}, bits_per_sample={}, cb_size={}, avg_bytes_per_sec={}): {format_support:?}",
                format_tag,
                bits_per_sample,
                cb_size,
                avg_bytes_per_sec,
            );
        }
        let audio_client = initialize_audio_client(
            &device,
            audio_client,
            initialize_format,
            format_support,
            capture_format,
        )?;
        let capture_client: IAudioCaptureClient = unsafe { audio_client.GetService() }
            .wrap_err("failed to acquire the microphone capture client")?;
        unsafe { audio_client.Start() }.wrap_err("failed to start the microphone stream")?;
        let capture_result =
            collect_samples(&capture_client, capture_format, stop_at, stop_requested);
        let _ = unsafe { audio_client.Stop() };
        let samples = capture_result?;
        if samples.is_empty() {
            eyre::bail!("microphone recording stopped before any audio frames were captured");
        }
        write_capture_wav(output_path, capture_format.sample_rate_hz, &samples)?;
        let frame_count = u64::try_from(samples.len()).unwrap_or(u64::MAX);
        let duration_us = frame_count
            .saturating_mul(1_000_000)
            .checked_div(u64::from(capture_format.sample_rate_hz))
            .unwrap_or(0);
        Ok(AudioCaptureReport {
            output_path: output_path.display().to_string(),
            sample_rate_hz: capture_format.sample_rate_hz,
            frame_count,
            duration_us,
        })
    }

    fn record_audio_input_cpal(
        endpoint_id: Option<&str>,
        output_path: &Path,
        stop_at: Option<Instant>,
        stop_requested: &CancellationToken,
    ) -> eyre::Result<AudioCaptureReport> {
        use cpal::traits::DeviceTrait;
        use cpal::traits::HostTrait;
        use cpal::traits::StreamTrait;

        let host = cpal::default_host();
        let desired_name = endpoint_id.and_then(|endpoint_id| {
            super::list_audio_input_devices()
                .ok()?
                .into_iter()
                .find(|device| device.id == endpoint_id)
                .map(|device| device.name)
        });
        let device = if let Some(desired_name) = desired_name {
            host.input_devices()
                .wrap_err("CPAL could not enumerate input devices")?
                .find(|device| device.name().is_ok_and(|name| name == desired_name))
                .ok_or_else(|| {
                    eyre::eyre!(
                        "CPAL could not find the selected microphone `{desired_name}` by friendly name"
                    )
                })?
        } else {
            host.default_input_device()
                .ok_or_else(|| eyre::eyre!("CPAL could not resolve a default input device"))?
        };
        let supported_config = device
            .default_input_config()
            .wrap_err("CPAL could not read the microphone input format")?;
        let config = supported_config.config();
        let sample_format = supported_config.sample_format();
        let sample_rate_hz = config.sample_rate.0;
        let channels = usize::from(config.channels).max(1);
        let samples = Arc::new(Mutex::new(Vec::new()));
        let stream_error = Arc::new(Mutex::new(None));
        let stream = build_cpal_input_stream(
            &device,
            &config,
            sample_format,
            channels,
            &samples,
            &stream_error,
        )?;
        stream
            .play()
            .wrap_err("CPAL could not start the microphone stream")?;

        while !stop_requested.is_cancelled()
            && stop_at.is_none_or(|deadline| Instant::now() < deadline)
        {
            if stream_error
                .lock()
                .ok()
                .and_then(|error| error.clone())
                .is_some()
            {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        drop(stream);

        if let Some(error) = stream_error.lock().ok().and_then(|error| error.clone()) {
            eyre::bail!("CPAL microphone stream reported an error: {error}");
        }
        let samples = samples
            .lock()
            .map_err(|error| eyre::eyre!("CPAL microphone samples were poisoned: {error}"))?
            .clone();
        if samples.is_empty() {
            eyre::bail!("CPAL microphone recording stopped before any audio frames were captured");
        }
        write_capture_wav(output_path, sample_rate_hz, &samples)?;
        let frame_count = u64::try_from(samples.len()).unwrap_or(u64::MAX);
        let duration_us = frame_count
            .saturating_mul(1_000_000)
            .checked_div(u64::from(sample_rate_hz))
            .unwrap_or(0);
        Ok(AudioCaptureReport {
            output_path: output_path.display().to_string(),
            sample_rate_hz,
            frame_count,
            duration_us,
        })
    }

    fn build_cpal_input_stream(
        device: &cpal::Device,
        config: &cpal::StreamConfig,
        sample_format: cpal::SampleFormat,
        channels: usize,
        samples: &Arc<Mutex<Vec<f32>>>,
        stream_error: &Arc<Mutex<Option<String>>>,
    ) -> eyre::Result<cpal::Stream> {
        use cpal::traits::DeviceTrait;

        macro_rules! build_stream {
            ($sample_type:ty) => {{
                let samples = Arc::clone(samples);
                device
                    .build_input_stream(
                        config,
                        move |data: &[$sample_type], _| {
                            append_cpal_samples(data, channels, &samples);
                        },
                        cpal_error_callback(Arc::clone(stream_error)),
                        None,
                    )
                    .wrap_err("CPAL could not build the microphone input stream")
            }};
        }

        match sample_format {
            cpal::SampleFormat::I8 => build_stream!(i8),
            cpal::SampleFormat::I16 => build_stream!(i16),
            cpal::SampleFormat::I32 => build_stream!(i32),
            cpal::SampleFormat::I64 => build_stream!(i64),
            cpal::SampleFormat::U8 => build_stream!(u8),
            cpal::SampleFormat::U16 => build_stream!(u16),
            cpal::SampleFormat::U32 => build_stream!(u32),
            cpal::SampleFormat::U64 => build_stream!(u64),
            cpal::SampleFormat::F32 => build_stream!(f32),
            cpal::SampleFormat::F64 => build_stream!(f64),
            format => {
                eyre::bail!("CPAL returned unsupported microphone sample format {format}");
            }
        }
    }

    fn cpal_error_callback(
        stream_error: Arc<Mutex<Option<String>>>,
    ) -> impl FnMut(cpal::StreamError) + Send + 'static {
        move |error| {
            if let Ok(mut slot) = stream_error.lock()
                && slot.is_none()
            {
                *slot = Some(error.to_string());
            }
        }
    }

    fn append_cpal_samples<T>(input: &[T], channels: usize, samples: &Arc<Mutex<Vec<f32>>>)
    where
        T: cpal::Sample,
        f32: cpal::FromSample<T>,
    {
        let Ok(mut output) = samples.lock() else {
            return;
        };
        for frame in input.chunks(channels.max(1)) {
            if frame.is_empty() {
                continue;
            }
            let sum = frame
                .iter()
                .copied()
                .map(<f32 as cpal::FromSample<T>>::from_sample_)
                .sum::<f32>();
            let frame_length = u16::try_from(frame.len()).unwrap_or(u16::MAX);
            output.push((sum / f32::from(frame_length)).clamp(-1.0, 1.0));
        }
    }

    #[expect(
        clippy::undocumented_unsafe_blocks,
        reason = "WASAPI initialization requires fresh COM audio-client interfaces after failure"
    )]
    fn initialize_audio_client(
        device: &IMMDevice,
        audio_client: IAudioClient,
        initialize_format: *const WAVEFORMATEX,
        format_support: HRESULT,
        capture_format: AudioCaptureFormat,
    ) -> eyre::Result<IAudioClient> {
        let initialize_result = unsafe {
            audio_client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                0,
                WASAPI_SHARED_BUFFER_100NS,
                0,
                initialize_format,
                None,
            )
        };
        match initialize_result {
            Ok(()) => Ok(audio_client),
            Err(shared_error) if shared_error.code() == E_INVALIDARG => {
                // Microsoft requires a fresh IAudioClient after Initialize fails;
                // retrying the same interface can leave it in an unusable state.
                drop(audio_client);
                let exclusive_client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
                    .wrap_err(
                    "failed to reactivate the microphone audio client for exclusive-mode recovery",
                )?;
                let mut default_period_100ns = 0_i64;
                let mut minimum_period_100ns = 0_i64;
                let period_result = unsafe {
                    exclusive_client.GetDevicePeriod(
                        Some(&raw mut default_period_100ns),
                        Some(&raw mut minimum_period_100ns),
                    )
                }
                .wrap_err(
                    "failed to read the microphone device period for exclusive-mode recovery",
                );
                period_result?;
                if default_period_100ns <= 0 {
                    eyre::bail!(
                        "microphone reported an invalid exclusive device period ({default_period_100ns} 100-ns units) after shared initialization failed ({shared_error:?})"
                    );
                }
                let mut exclusive_closest_format = std::ptr::null_mut();
                let exclusive_format_support = unsafe {
                    exclusive_client.IsFormatSupported(
                        AUDCLNT_SHAREMODE_EXCLUSIVE,
                        initialize_format,
                        Some(&raw mut exclusive_closest_format),
                    )
                };
                if !exclusive_closest_format.is_null() {
                    unsafe { CoTaskMemFree(Some(exclusive_closest_format.cast::<c_void>())) };
                }
                if exclusive_format_support.is_err() {
                    eyre::bail!(
                        "shared microphone initialization rejected the mix format ({shared_error:?}); exclusive-mode format probe also failed ({exclusive_format_support:?}, shared_format_support={format_support:?}, device_period_100ns={default_period_100ns}, minimum_period_100ns={minimum_period_100ns})"
                    );
                }
                let exclusive_initialize_result = unsafe {
                    exclusive_client
                        .Initialize(
                            AUDCLNT_SHAREMODE_EXCLUSIVE,
                            0,
                            default_period_100ns,
                            default_period_100ns,
                            initialize_format,
                            None,
                        )
                        .map_err(|exclusive_error| {
                            eyre::eyre!(
                                "failed to initialize microphone in shared mode ({shared_error:?}, buffer_100ns={WASAPI_SHARED_BUFFER_100NS}, format_support={format_support:?}) and exclusive mode ({exclusive_error:?}, format_support={exclusive_format_support:?}, device_period_100ns={default_period_100ns}, minimum_period_100ns={minimum_period_100ns}); check Windows microphone privacy access and whether another application has exclusive control of the device"
                            )
                        })
                };
                exclusive_initialize_result?;
                Ok(exclusive_client)
            }
            Err(error) => {
                eyre::bail!(
                    "failed to initialize shared microphone stream ({capture_format:?}, buffer_100ns={WASAPI_SHARED_BUFFER_100NS}, format_support={format_support:?}): {error}"
                );
            }
        }
    }

    #[expect(
        clippy::undocumented_unsafe_blocks,
        reason = "WASAPI packet access exposes borrowed raw buffers until ReleaseBuffer"
    )]
    fn collect_samples(
        capture_client: &IAudioCaptureClient,
        capture_format: AudioCaptureFormat,
        stop_at: Option<Instant>,
        stop_requested: &CancellationToken,
    ) -> eyre::Result<Vec<f32>> {
        let mut samples = Vec::new();
        while !stop_requested.is_cancelled()
            && stop_at.is_none_or(|deadline| Instant::now() < deadline)
        {
            let mut packet_frames = unsafe { capture_client.GetNextPacketSize()? };
            while packet_frames > 0 {
                let mut data = std::ptr::null_mut();
                let mut frames_to_read = 0;
                let mut flags = 0;
                let buffer_result = unsafe {
                    capture_client.GetBuffer(
                        &raw mut data,
                        &raw mut frames_to_read,
                        &raw mut flags,
                        None,
                        None,
                    )
                };
                buffer_result?;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT != 0 {
                    samples.extend(std::iter::repeat_n(
                        0.0,
                        usize::try_from(frames_to_read).unwrap_or_default(),
                    ));
                } else if !data.is_null() {
                    samples.extend(unsafe {
                        capture_frames_as_mono(data, frames_to_read, capture_format)
                    });
                }
                unsafe { capture_client.ReleaseBuffer(frames_to_read)? };
                packet_frames = unsafe { capture_client.GetNextPacketSize()? };
            }
            thread::sleep(Duration::from_millis(10));
        }
        Ok(samples)
    }

    #[expect(
        clippy::undocumented_unsafe_blocks,
        clippy::multiple_unsafe_ops_per_block,
        reason = "WAVEFORMATEX and WAVEFORMATEXTENSIBLE are packed Windows structs"
    )]
    pub(super) unsafe fn audio_capture_format(
        format: *const WAVEFORMATEX,
    ) -> eyre::Result<AudioCaptureFormat> {
        let wave_format = unsafe { format.read_unaligned() };
        let sample_format = if wave_format.wFormatTag == WAVE_FORMAT_EXTENSIBLE {
            eyre::ensure!(
                wave_format.cbSize >= 22,
                "truncated extensible audio mix format"
            );
            let extensible = format.cast::<WAVEFORMATEXTENSIBLE>();
            let sub_format =
                unsafe { std::ptr::addr_of!((*extensible).SubFormat).read_unaligned() };
            if sub_format == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT && wave_format.wBitsPerSample == 32 {
                AudioSampleFormat::Float32
            } else if sub_format == KSDATAFORMAT_SUBTYPE_PCM {
                pcm_sample_format(wave_format.wBitsPerSample)?
            } else {
                eyre::bail!("unsupported extensible audio sample format");
            }
        } else if wave_format.wFormatTag == WAVE_FORMAT_IEEE_FLOAT
            && wave_format.wBitsPerSample == 32
        {
            AudioSampleFormat::Float32
        } else if wave_format.wFormatTag == WAVE_FORMAT_PCM {
            pcm_sample_format(wave_format.wBitsPerSample)?
        } else {
            eyre::bail!("unsupported audio sample format tag");
        };
        let channels = wave_format.nChannels;
        let sample_rate_hz = wave_format.nSamplesPerSec;
        let block_align = wave_format.nBlockAlign;
        eyre::ensure!(
            channels > 0 && sample_rate_hz > 0,
            "invalid audio mix format"
        );
        eyre::ensure!(
            u32::from(block_align)
                == u32::from(channels) * u32::from(wave_format.wBitsPerSample / 8),
            "invalid audio mix format frame alignment"
        );
        Ok(AudioCaptureFormat {
            sample_rate_hz,
            channels,
            bits_per_sample: wave_format.wBitsPerSample,
            block_align,
            sample_format,
        })
    }

    fn pcm_sample_format(bits_per_sample: u16) -> eyre::Result<AudioSampleFormat> {
        match bits_per_sample {
            16 => Ok(AudioSampleFormat::Pcm16),
            24 => Ok(AudioSampleFormat::Pcm24),
            32 => Ok(AudioSampleFormat::Pcm32),
            _ => {
                eyre::bail!("unsupported audio PCM bit depth: {bits_per_sample}");
            }
        }
    }

    #[expect(
        clippy::undocumented_unsafe_blocks,
        reason = "capture packets contain packed native PCM bytes that must be normalized to f32"
    )]
    pub(super) unsafe fn capture_frames_as_mono(
        data: *const u8,
        frame_count: u32,
        capture_format: AudioCaptureFormat,
    ) -> Vec<f32> {
        let frame_count = usize::try_from(frame_count).unwrap_or_default();
        let channels = usize::from(capture_format.channels);
        let block_align = usize::from(capture_format.block_align);
        let bytes_per_sample = block_align / channels.max(1);
        let mut samples = Vec::with_capacity(frame_count);
        for frame_index in 0..frame_count {
            let frame_base = unsafe { data.add(frame_index * block_align) };
            let mut sum = 0.0;
            for channel_index in 0..channels {
                let sample_base = unsafe { frame_base.add(channel_index * bytes_per_sample) };
                sum += unsafe { read_capture_sample(sample_base, capture_format.sample_format) };
            }
            samples.push(sum / f32::from(capture_format.channels));
        }
        samples
    }

    #[expect(
        clippy::undocumented_unsafe_blocks,
        clippy::multiple_unsafe_ops_per_block,
        clippy::cast_lossless,
        clippy::cast_precision_loss,
        reason = "sample decoding reads packed PCM bytes and normalizes them to f32"
    )]
    unsafe fn read_capture_sample(sample_base: *const u8, sample_format: AudioSampleFormat) -> f32 {
        match sample_format {
            AudioSampleFormat::Float32 => {
                unsafe { sample_base.cast::<f32>().read_unaligned() }.clamp(-1.0, 1.0)
            }
            AudioSampleFormat::Pcm16 => {
                f32::from(unsafe { sample_base.cast::<i16>().read_unaligned() }) / 32768.0
            }
            AudioSampleFormat::Pcm24 => {
                let byte0 = unsafe { *sample_base.add(0) } as i32;
                let byte1 = unsafe { *sample_base.add(1) } as i32;
                let byte2 = unsafe { *sample_base.add(2) } as i32;
                let value = (byte0 | (byte1 << 8) | (byte2 << 16)) << 8 >> 8;
                value as f32 / 8_388_608.0
            }
            AudioSampleFormat::Pcm32 => {
                (unsafe { sample_base.cast::<i32>().read_unaligned() }) as f32 / 2_147_483_648.0
            }
        }
    }

    fn write_capture_wav(path: &Path, sample_rate_hz: u32, samples: &[f32]) -> eyre::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: sample_rate_hz,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut writer = hound::WavWriter::create(path, spec)?;
        for sample in samples.iter().copied() {
            writer.write_sample(sample)?;
        }
        writer.finalize()?;
        Ok(())
    }
}
